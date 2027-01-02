//! Local harness usage archive (Codex, Claude, Grok JSONL), insights, and quota forecasts.
use super::*;
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use switcher_core::sqlite::{Connection, Row};

const DAY: i64 = 86_400;
const MAX_LINE: usize = 8 * 1024 * 1024;
const APPLICATION_ID: u32 = 0x5357_5553;

const SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS usage_records (\
    computer TEXT NOT NULL, provider TEXT NOT NULL, record_key TEXT NOT NULL, session_key TEXT,\
    second INTEGER NOT NULL, model TEXT NOT NULL, input TEXT NOT NULL, cache_read TEXT NOT NULL,\
    cache_write TEXT NOT NULL, output TEXT NOT NULL, reasoning TEXT NOT NULL, reported_micros INTEGER,\
    PRIMARY KEY (computer, provider, record_key)) WITHOUT ROWID;\
CREATE INDEX IF NOT EXISTS usage_by_time ON usage_records(second);\
CREATE TABLE IF NOT EXISTS file_checkpoints (\
    computer TEXT NOT NULL, provider TEXT NOT NULL, device TEXT NOT NULL, inode TEXT NOT NULL,\
    stamp TEXT NOT NULL, size TEXT NOT NULL, offset TEXT NOT NULL, caught_up INTEGER NOT NULL,\
    head TEXT NOT NULL, tail TEXT NOT NULL, parser TEXT NOT NULL,\
    PRIMARY KEY (computer, provider, device, inode)) WITHOUT ROWID;\
CREATE TABLE IF NOT EXISTS quota_samples (\
    provider TEXT NOT NULL, window TEXT NOT NULL, account TEXT NOT NULL, observed_at INTEGER NOT NULL,\
    used INTEGER, resets_at INTEGER, PRIMARY KEY (provider, window, account, observed_at)) WITHOUT ROWID;\
CREATE TABLE IF NOT EXISTS quota_events (\
    event_key TEXT PRIMARY KEY NOT NULL, occurred_at INTEGER NOT NULL, provider TEXT NOT NULL,\
    account TEXT NOT NULL, kind TEXT NOT NULL, target TEXT, window TEXT) WITHOUT ROWID;\
CREATE INDEX IF NOT EXISTS event_by_time ON quota_events(occurred_at);\
PRAGMA user_version=1;";

fn val(v: impl ToString) -> Option<String> {
    Some(v.to_string())
}
fn err(msg: impl Into<String>) -> Error {
    Error::new(500, msg)
}
fn digest(parts: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    format!("{:x}", hash.finalize())
}

fn processed(t: [u64; 5]) -> u128 {
    u128::from(t[0]) + u128::from(t[1]) + u128::from(t[2]) + u128::from(t[3])
}

fn net_tokens(u: &Value, k: [&str; 5]) -> [u64; 5] {
    let (input, cached, cache_w, output) = (
        u64_f(u, k[0]),
        u64_f(u, k[1]),
        u64_f(u, k[2]),
        u64_f(u, k[3]),
    );
    [
        input.saturating_sub(cached).saturating_sub(cache_w),
        cached,
        cache_w,
        output,
        u64_f(u, k[4]).min(output),
    ]
}

#[derive(Clone, Default)]
struct Totals {
    processed: u128,
    records: u64,
    unpriced: u64,
    cost_micros: i64,
}

impl Totals {
    fn add(&mut self, tokens: [u64; 5], reported: Option<i64>) -> Result<()> {
        self.processed = self
            .processed
            .checked_add(processed(tokens))
            .ok_or_else(|| err("usage token overflow"))?;
        self.records += 1;
        match reported {
            Some(c) => {
                self.cost_micros = self
                    .cost_micros
                    .checked_add(c)
                    .ok_or_else(|| err("usage cost overflow"))?;
            }
            None => self.unpriced += 1,
        }
        Ok(())
    }

    fn json(&self) -> Value {
        let cost = (self.unpriced == 0).then_some(self.cost_micros as f64 / 1e6);
        json!({"records": self.records, "tokens": self.processed, "cost": cost, "unpriced": self.unpriced, "cache_savings": Value::Null})
    }
}

fn rows_json<'a>(key: &str, items: impl Iterator<Item = (String, &'a Totals)>) -> Vec<Value> {
    items
        .map(|(k, t)| {
            let mut row = t.json();
            row[key] = json!(k);
            row
        })
        .collect()
}

fn civil_day(year: i32, month: i32, day: i32) -> Option<i64> {
    let max_d = match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if !(0..=9999).contains(&year) || !(1..=max_d).contains(&day) {
        return None;
    }
    // SAFETY: libc::tm is a C struct of integers and a nullable pointer.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    (tm.tm_year, tm.tm_mon, tm.tm_mday) = (year - 1900, month - 1, day);
    // SAFETY: tm is initialized and exclusively borrowed.
    let secs = unsafe { libc::timegm(&mut tm) };
    (tm.tm_year == year - 1900 && tm.tm_mon == month - 1 && tm.tm_mday == day)
        .then_some((secs as i64).div_euclid(DAY))
}

fn broken_down(second: i64, utc: bool) -> Option<libc::tm> {
    #[allow(clippy::useless_conversion)]
    let time = libc::time_t::try_from(second).ok()?;
    let mut tm = std::mem::MaybeUninit::uninit();
    // SAFETY: time is initialized and libc writes into tm on success.
    unsafe {
        let p = if utc {
            libc::gmtime_r(&time, tm.as_mut_ptr())
        } else {
            libc::localtime_r(&time, tm.as_mut_ptr())
        };
        (!p.is_null()).then(|| tm.assume_init())
    }
}

fn day_str(day: i64) -> String {
    let tm = broken_down(day * DAY, true).expect("civil date");
    format!(
        "{:04}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday
    )
}

fn local_time(second: i64) -> Option<(i64, u8, i64)> {
    let tm = broken_down(second, false)?;
    let day = civil_day(tm.tm_year.checked_add(1900)?, tm.tm_mon + 1, tm.tm_mday)?;
    Some((
        day,
        tm.tm_hour as u8,
        second.checked_sub(i64::from(tm.tm_min * 60 + tm.tm_sec))?,
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct QuotaKey {
    pub provider: Provider,
    pub account: AccountId,
    pub window: WindowKind,
}

pub(super) struct Archive(Connection);

impl Archive {
    pub(super) fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(err("usage archive must be a regular file"));
        }
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        let mut db = Connection::open(path, false)?;
        db.transaction(true, |db| {
            let app = db.one("PRAGMA application_id", &[])?.number::<u32>(0)?;
            let ver = db.one("PRAGMA user_version", &[])?.number::<u32>(0)?;
            match (app, ver) {
                (APPLICATION_ID, 1) => return Ok(()),
                (0, 0) => (),
                _ => return Err(StateError::Invalid("unsupported schema")),
            }
            for sql in SCHEMA.split(';').filter(|s| !s.trim().is_empty()) {
                db.query(sql, &[])?;
            }
            db.query(&format!("PRAGMA application_id={APPLICATION_ID}"), &[])?;
            Ok(())
        })?;
        if db.one("PRAGMA journal_mode=WAL", &[])?.required(0)? != "wal" {
            return Err(err("WAL unavailable"));
        }
        Ok(Self(db))
    }

    pub(super) fn import_home(&mut self, computer: &str, home: &Path) -> Result<usize> {
        if computer.is_empty() || computer.len() > 128 || computer.chars().any(char::is_control) {
            return Err(err("invalid computer identifier"));
        }
        let mut added = 0;
        for (provider, var, fallback, sub) in [
            (Provider::Codex, "CODEX_HOME", ".codex", "sessions"),
            (Provider::Claude, "CLAUDE_CONFIG_DIR", ".claude", "projects"),
            (Provider::Grok, "GROK_HOME", ".grok", "sessions"),
        ] {
            let root = std::env::var_os(var)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(fallback))
                .join(sub);
            let mut dirs = vec![root];
            while let Some(dir) = dirs.pop() {
                let Ok(entries) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries {
                    let entry = entry?;
                    let kind = entry.file_type()?;
                    if kind.is_dir() {
                        dirs.push(entry.path());
                    } else if kind.is_file() {
                        let path = entry.path();
                        let ok = if provider == Provider::Grok {
                            entry.file_name() == "updates.jsonl"
                        } else {
                            path.extension().is_some_and(|e| e == "jsonl")
                        };
                        if ok {
                            added += self.import_file(computer, provider, &path)?;
                        }
                    }
                }
            }
        }
        Ok(added)
    }

    fn import_file(&mut self, computer: &str, provider: Provider, path: &Path) -> Result<usize> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.into()),
        };
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(err("usage log must be a regular file"));
        }
        let stamp = format!(
            "{}:{}/{}:{}",
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec()
        );
        let size = meta.len().to_string();
        let key = [
            val(computer),
            val(provider.as_str()),
            val(meta.dev()),
            val(meta.ino()),
        ];
        let mut added = 0;
        self.0.transaction(true, |db| {
            if let Some(row) = db
                .query(
                    "SELECT stamp,size,caught_up FROM file_checkpoints WHERE computer=? AND provider=? AND device=? AND inode=?",
                    &key,
                )?
                .pop()
            {
                if row.required(0)? == stamp && row.required(1)? == size && row.number::<u8>(2)? == 1 {
                    return Ok(());
                }
            }
            let mut state = ScanState::default();
            let mut reader = BufReader::new(&file);
            let mut line = Vec::new();
            let mut offset = 0u64;
            loop {
                let (len, complete) = read_line(&mut reader, &mut line)?;
                if !complete {
                    break;
                }
                offset += len;
                for r in parse_log_line(&line, provider, &mut state) {
                    let t = r.tokens;
                    added += db.execute(
                        "INSERT INTO usage_records VALUES(?,?,?,?,?,?,?,?,?,?,?,?) \
                         ON CONFLICT(computer,provider,record_key) DO NOTHING",
                        &[
                            val(computer), val(provider.as_str()), val(r.key), r.session, val(r.second),
                            val(r.model), val(t[0]), val(t[1]), val(t[2]),
                            val(t[3]), val(t[4]), r.reported.and_then(val),
                        ],
                    )?;
                }
            }
            let mut params = key.to_vec();
            params.extend([
                val(stamp),
                val(size),
                val(offset),
                val(u8::from(offset == meta.len())),
                val(""),
                val(""),
                val("{}"),
            ]);
            db.execute(
                "INSERT INTO file_checkpoints(computer,provider,device,inode,stamp,size,offset,caught_up,head,tail,parser) \
                 VALUES(?,?,?,?,?,?,?,?,?,?,?) \
                 ON CONFLICT(computer,provider,device,inode) DO UPDATE SET \
                 stamp=excluded.stamp,size=excluded.size,offset=excluded.offset,caught_up=excluded.caught_up,\
                 head=excluded.head,tail=excluded.tail,parser=excluded.parser",
                &params,
            )?;
            Ok(())
        })?;
        Ok(added)
    }

    pub(super) fn record_quota(
        &mut self,
        key: &QuotaKey,
        at: Timestamp,
        window: Option<&UsageWindow>,
    ) -> Result<()> {
        if window.is_some_and(|w| w.kind != key.window) {
            return Err(err("quota window does not match key"));
        }
        self.0.execute(
            "INSERT INTO quota_samples VALUES(?,?,?,?,?,?) \
             ON CONFLICT(provider,window,account,observed_at) DO UPDATE SET used=excluded.used,resets_at=excluded.resets_at",
            &[
                val(key.provider.as_str()),
                val(window_id(&key.window)),
                val(key.account.as_str()),
                val(at.0),
                window.and_then(|w| val(w.used_percent.get())),
                window.and_then(|w| w.resets_at).and_then(|t| val(t.0)),
            ],
        )?;
        Ok(())
    }

    pub(super) fn record_switch(
        &mut self,
        provider: Provider,
        from: &AccountId,
        to: &AccountId,
        at: Timestamp,
    ) -> Result<()> {
        let key = digest(&[
            &at.0.to_be_bytes(),
            provider.as_str().as_bytes(),
            from.as_str().as_bytes(),
            b"switch",
            to.as_str().as_bytes(),
            b"",
        ]);
        self.0.execute(
            "INSERT INTO quota_events VALUES(?,?,?,?,?,?,?) ON CONFLICT(event_key) DO NOTHING",
            &[
                val(key),
                val(at.0),
                val(provider.as_str()),
                val(from.as_str()),
                val("switch"),
                val(to.as_str()),
                None,
            ],
        )?;
        Ok(())
    }

    fn events_json(&self, since: Timestamp, until: Timestamp) -> Result<Vec<Value>> {
        self.0
            .query(
                "SELECT occurred_at,provider,account,kind,target,window FROM quota_events \
                 WHERE occurred_at BETWEEN ? AND ? ORDER BY occurred_at,event_key",
                &[val(since.0), val(until.0)],
            )?
            .into_iter()
            .map(row_event_json)
            .collect()
    }

    fn insights_json(
        &self,
        range_days: Option<i64>,
        at: Timestamp,
        path: &[&str],
    ) -> Result<Value> {
        let (today, _, _) = local_time(at.0).ok_or_else(|| err("invalid report time"))?;
        let since = range_days.map(|d| today - d + 1);
        let first = since.map_or(i64::MIN, |d| (d - 2) * DAY);
        let rows = self.0.query(
            "SELECT computer,provider,session_key,second,model,input,cache_read,cache_write,\
             output,reasoning,reported_micros FROM usage_records WHERE second BETWEEN ? AND ?",
            &[val(first), val(at.0)],
        )?;
        let (
            mut totals,
            mut by_day,
            mut by_day_p,
            mut by_hour,
            mut by_hod,
            mut by_model,
            mut by_p,
            mut by_c,
        ) = (
            Totals::default(),
            BTreeMap::<i64, Totals>::new(),
            BTreeMap::<(i64, &'static str), Totals>::new(),
            BTreeMap::<i64, Totals>::new(),
            std::array::from_fn::<Totals, 24, _>(|_| Totals::default()),
            BTreeMap::<(&'static str, String), Totals>::new(),
            BTreeMap::<&'static str, Totals>::new(),
            BTreeMap::<String, Totals>::new(),
        );
        let mut sessions = BTreeSet::new();
        for row in rows {
            let Some((day, hour, hour_start)) = local_time(row.number(3)?) else {
                continue;
            };
            if since.is_some_and(|s| day < s) || day > today {
                continue;
            }
            let p = row.required(1)?.parse::<Provider>()?.as_str();
            let model = row.required(4)?;
            let tokens = [
                row.number(5)?,
                row.number(6)?,
                row.number(7)?,
                row.number(8)?,
                row.number(9)?,
            ];
            let reported = row.optional(10, Row::number::<i64>)?;
            let comp = row.required(0)?;
            if let Some(s) = row.text(2) {
                sessions.insert((p, s.to_owned()));
            }
            for b in [
                &mut totals,
                by_day.entry(day).or_default(),
                by_day_p.entry((day, p)).or_default(),
                by_hour.entry(hour_start).or_default(),
                &mut by_hod[usize::from(hour)],
                by_model.entry((p, model.to_owned())).or_default(),
                by_p.entry(p).or_default(),
                by_c.entry(comp.to_owned()).or_default(),
            ] {
                b.add(tokens, reported)?;
            }
        }
        let daily = rows_json("date", by_day.iter().map(|(&d, t)| (day_str(d), t)));
        let computers = rows_json("computer", by_c.iter().map(|(c, t)| (c.clone(), t)));
        match path {
            ["tokens", "ledgers"] => Ok(json!({"ledgers": computers})),
            ["insights", "codex-days"] => Ok(json!({
                "days": rows_json("date", by_day_p.iter().filter(|((_, p), _)| *p == "codex").map(|((d, _), t)| (day_str(*d), t)))
            })),
            ["tokens"] => Ok(json!({
                "daily": daily, "totals": totals.json(), "computer": computers,
                "model": rows_json("model", by_model.iter().map(|((p, m), t)| (format!("{p}/{m}"), t))),
                "provider": rows_json("provider", by_p.iter().map(|(p, t)| ((*p).into(), t))),
                "pricing_source": Value::Null,
            })),
            _ => {
                let (mut active_days, mut longest, mut prev, mut run) = (0usize, 0u64, None, 0u64);
                for (&day, t) in &by_day {
                    if t.processed == 0 {
                        continue;
                    }
                    active_days += 1;
                    run = if prev == Some(day - 1) { run + 1 } else { 1 };
                    longest = longest.max(run);
                    prev = Some(day);
                }
                let current = if prev.is_some_and(|d| d >= today - 1) {
                    run
                } else {
                    0
                };
                let events = self.events_json(Timestamp(0), at)?;
                Ok(json!({
                    "totals": totals.json(), "daily": daily, "computers": computers,
                    "activity": {
                        "days": active_days, "sessions": sessions.len(),
                        "busiest_day": peak(&by_day).map(day_str), "busiest_hour": peak(&by_hour),
                    },
                    "streaks": {"current": current, "longest": longest},
                    "heatmap": by_day.iter().map(|(&d, t)| json!({"date": day_str(d), "count": t.records})).collect::<Vec<_>>(),
                    "hours": by_hod.iter().enumerate().map(|(h, t)| json!({"label": h, "value": t.processed})).collect::<Vec<_>>(),
                    "models": by_model.iter().map(|((p, m), t)| json!({"label": format!("{p}/{m}"), "value": t.processed})).collect::<Vec<_>>(),
                    "resets": events.iter().filter(|e| e["kind"] == "reset").collect::<Vec<_>>(),
                    "switches": events.iter().filter(|e| e["kind"] == "switch").collect::<Vec<_>>(),
                }))
            }
        }
    }

    fn forecast_json(
        &self,
        at: Timestamp,
        days: i64,
        burn_hours: i64,
        members: &[QuotaKey],
    ) -> Result<Value> {
        let span = days * DAY;
        let (since, horizon) = (
            Timestamp(at.0.saturating_sub(span)),
            Timestamp(at.0.saturating_add(span)),
        );
        let burn_start = at.0.saturating_sub(burn_hours * 3600);
        type Pool = (
            Provider,
            WindowKind,
            usize,
            usize,
            u64,
            Option<f64>,
            Option<Timestamp>,
        );
        let mut pools: BTreeMap<(&'static str, String), Pool> = BTreeMap::new();
        let (mut seen, mut history) = (BTreeSet::new(), Vec::new());
        for m in members {
            let wid = window_id(&m.window);
            let group = (m.provider.as_str(), wid.clone());
            if !seen.insert((group.clone(), m.account.as_str())) {
                continue;
            }
            let pool = pools
                .entry(group)
                .or_insert_with(|| (m.provider, m.window.clone(), 0, 0, 0, Some(0.0), None));
            let samples: Vec<(Timestamp, Option<u8>, Option<Timestamp>)> = self
                .0
                .query(
                    "SELECT observed_at,used,resets_at FROM quota_samples WHERE provider=?1 AND window=?2 \
                     AND account=?3 AND observed_at <= ?5 AND (observed_at > ?4 OR observed_at = (\
                       SELECT max(observed_at) FROM quota_samples WHERE provider=?1 AND window=?2 \
                       AND account=?3 AND observed_at <= ?4)) ORDER BY observed_at",
                    &[val(m.provider.as_str()), val(wid), val(m.account.as_str()), val(since.0), val(at.0)],
                )?
                .into_iter()
                .map(|r| -> std::result::Result<_, StateError> {
                    Ok((
                        Timestamp(r.number(0)?),
                        r.optional(1, |r, i| Percent::new(r.number::<u8>(i)?).map(Percent::get).map_err(StateError::Invalid))?,
                        r.optional(2, |r, i| r.number(i).map(Timestamp))?,
                    ))
                })
                .collect::<std::result::Result<_, _>>()?;
            pool.2 += 1;
            let last = samples.last().filter(|s| s.2.is_none_or(|t| t > at));
            if let Some(used) = last.and_then(|s| s.1) {
                pool.3 += 1;
                pool.4 += u64::from(100 - used);
            }
            if let Some(reset) = last.and_then(|s| s.2) {
                pool.6 = Some(pool.6.map_or(reset, |t| t.min(reset)));
            }
            let base = samples.partition_point(|s| s.0 .0 <= burn_start);
            pool.5 = pool
                .5
                .zip(burn_rate(
                    &samples[base.saturating_sub(1)..],
                    burn_start,
                    burn_hours,
                ))
                .map(|(a, b)| a + b);
            let pts: Vec<_> = samples
                .into_iter()
                .filter(|s| s.0 >= since)
                .map(|s| json!([s.0 .0, s.1]))
                .collect();
            history.push(json!({"account_id": m.account.as_str(), "window": format!("{:?}", m.window), "samples": pts}));
        }
        let pool_rows: Vec<Value> = pools
            .into_values()
            .map(|(provider, window, accounts, obs_cnt, obs_rem, burn, next_reset)| {
                let rem = (accounts == obs_cnt).then_some(obs_rem);
                let depl = match rem.zip(burn.filter(|r| *r > 0.0)) {
                    Some((r, rate)) => {
                        let secs = (r as f64 / rate * 3600.0).ceil();
                        if secs > span as f64 { json!("beyond horizon") } else { json!(at.0.saturating_add(secs as i64)) }
                    }
                    None => Value::Null,
                };
                json!({
                    "label": format!("{} {:?}", provider.as_str(), window), "provider": provider.as_str(),
                    "accounts": accounts, "remaining": rem, "burn_per_hour": burn,
                    "value": depl, "next_reset": next_reset.map(|t| t.0),
                })
            })
            .collect();
        Ok(json!({
            "forecast": pool_rows, "horizon": horizon.0, "history": history,
            "burn_rate": pool_rows.iter().map(|p| json!({"label": p["label"], "value": p["burn_per_hour"]})).collect::<Vec<_>>(),
            "drain": pool_rows.iter().map(|p| json!({"label": p["label"], "value": p["remaining"]})).collect::<Vec<_>>(),
            "events": self.events_json(since, at)?,
        }))
    }
}

impl Service {
    pub(super) fn archive(&mut self) -> Result<&mut Archive> {
        if self.archive.is_none() {
            self.archive = Some(Archive::open(
                self.store.path().with_added_extension("usage"),
            )?);
        }
        Ok(self.archive.as_mut().unwrap())
    }

    pub(super) fn device(&mut self, name: &str, body: &Value) -> Result<Value> {
        let id = string(body.get("name").unwrap_or(&body["device"]))?;
        if id.len() > 128 {
            return Err("invalid device name".into());
        }
        self.store.set_setting(name, id)?;
        Ok(json!({"device": id}))
    }

    pub(super) fn usage(
        &mut self,
        method: &str,
        path: &[&str],
        query: &str,
        body: &Value,
    ) -> Result<Value> {
        let params: HashMap<_, _> = query.split('&').filter_map(|s| s.split_once('=')).collect();
        let opt = |k, def| {
            params
                .get(k)
                .copied()
                .unwrap_or(def)
                .trim_end_matches(['d', 'h'])
        };
        let at = now();
        match (method, path) {
            ("PUT", ["tokens", "device"]) => self.device("tokens.device", body),
            ("POST", ["tokens", "refresh"]) => {
                let home = self.home()?;
                let device = self
                    .store
                    .get_settings()?
                    .remove("tokens.device")
                    .unwrap_or_else(|| "local".into());
                let records = self.archive()?.import_home(&device, &home)?;
                Ok(json!({"added_records": records, "device": device}))
            }
            ("GET", ["insights", "limits"]) => {
                let days = match opt("forecast", "7") {
                    "1" => 1,
                    "7" => 7,
                    "30" => 30,
                    _ => return Err("invalid forecast horizon".into()),
                };
                let burn = match opt("burn", "6") {
                    "1" => 1,
                    "3" => 3,
                    "6" => 6,
                    "24" => 24,
                    _ => return Err("invalid burn window".into()),
                };
                let mut keys = Vec::new();
                for p in Provider::ALL {
                    for a in self
                        .store
                        .load_provider_state(p)?
                        .accounts
                        .into_iter()
                        .filter(|a| !a.inactive && a.has_binding)
                    {
                        if let Some((windows, time)) = a.usage.parts() {
                            for w in windows {
                                let key = QuotaKey {
                                    provider: p,
                                    account: a.id.clone(),
                                    window: w.kind.clone(),
                                };
                                self.archive()?.record_quota(&key, time, Some(w))?;
                                if !keys.contains(&key) {
                                    keys.push(key);
                                }
                            }
                        }
                    }
                }
                self.archive()?.forecast_json(at, days, burn, &keys)
            }
            (
                "GET",
                ["tokens"] | ["tokens", "ledgers"] | ["insights"] | ["insights", "codex-days"],
            ) => {
                let range_days = match opt("range", if path.len() == 2 { "all" } else { "30" }) {
                    "today" => Some(1),
                    "7" => Some(7),
                    "30" => Some(30),
                    "90" => Some(90),
                    "365" => Some(365),
                    "all" => None,
                    _ => return Err("invalid range".into()),
                };
                self.archive()?.insights_json(range_days, at, path)
            }
            _ => Err(missing()),
        }
    }
}

fn peak<K: Copy + Ord>(buckets: &BTreeMap<K, Totals>) -> Option<K> {
    buckets
        .iter()
        .filter(|(_, t)| t.processed > 0)
        .max_by_key(|(k, t)| (t.processed, Reverse(**k)))
        .map(|(&k, _)| k)
}

fn burn_rate(
    samples: &[(Timestamp, Option<u8>, Option<Timestamp>)],
    start: i64,
    hours: i64,
) -> Option<f64> {
    if samples.len() < 2 || samples[0].0 .0 > start {
        return None;
    }
    let mut consumed = 0.0;
    for pair in samples.windows(2) {
        let (a, b) = (pair[0].1?, pair[1].1?);
        if pair[0].2.is_some_and(|t| t <= pair[1].0) || b < a {
            return None;
        }
        let (begin, end) = (pair[0].0 .0, pair[1].0 .0);
        consumed += f64::from(b - a)
            * (end.saturating_sub(begin.max(start)) as f64 / end.saturating_sub(begin) as f64);
    }
    Some(consumed / hours as f64)
}

fn window_id(kind: &WindowKind) -> String {
    match kind {
        WindowKind::Session => "session".into(),
        WindowKind::Weekly => "weekly".into(),
        WindowKind::Monthly => "monthly".into(),
        WindowKind::Fable => "fable".into(),
        WindowKind::ModelSpecific(m) => format!("model:{m}"),
    }
}

fn row_event_json(row: Row) -> Result<Value> {
    let kind = row.required(3)?;
    let value = match kind {
        "switch" => row.required(4)?.to_owned(),
        "limit" | "reset" => match row.required(5)? {
            "session" => "Session".into(),
            "weekly" => "Weekly".into(),
            "monthly" => "Monthly".into(),
            "fable" => "Fable".into(),
            s => format!("ModelSpecific({:?})", s.strip_prefix("model:").unwrap_or(s)),
        },
        _ => return Err(err("unknown quota event")),
    };
    Ok(
        json!({"date": row.number::<i64>(0)?, "provider": row.required(1)?, "account_id": row.required(2)?, "kind": kind, "value": value}),
    )
}

fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> switcher_core::Result<(u64, bool)> {
    let mut length = 0u64;
    line.clear();
    loop {
        let buf = reader.fill_buf().map_err(StateError::Io)?;
        if buf.is_empty() {
            return Ok((length, false));
        }
        let nl = buf.iter().position(|&b| b == b'\n');
        let consumed = nl.map_or(buf.len(), |i| i + 1);
        length += consumed as u64;
        if length <= MAX_LINE as u64 {
            line.extend_from_slice(&buf[..consumed]);
        } else {
            line.clear();
        }
        reader.consume(consumed);
        if nl.is_some() {
            return Ok((length, true));
        }
    }
}

#[derive(Default)]
struct ScanState {
    model: Option<String>,
    session: Option<String>,
    saw_meta: bool,
    fork_anchor_ms: Option<i64>,
}

struct Record {
    key: String,
    session: Option<String>,
    second: i64,
    model: String,
    tokens: [u64; 5],
    reported: Option<i64>,
}

impl Record {
    fn new(
        model: &str,
        second: i64,
        nanos: u32,
        tokens: [u64; 5],
        reported: Option<i64>,
        session: Option<&str>,
        identity: Option<&[&[u8]]>,
    ) -> Option<Self> {
        if (processed(tokens) == 0 && reported.is_none())
            || model.is_empty()
            || model.len() > 128
            || !model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:/<>[]@+".contains(&b))
        {
            return None;
        }
        let key = match identity {
            Some(parts) => digest(parts),
            None => {
                let base = digest(&[
                    &second.to_be_bytes(),
                    &nanos.to_be_bytes(),
                    model.as_bytes(),
                    &tokens[0].to_be_bytes(),
                    &tokens[1].to_be_bytes(),
                    &tokens[2].to_be_bytes(),
                    &tokens[3].to_be_bytes(),
                    &tokens[4].to_be_bytes(),
                    &reported.unwrap_or(-1).to_be_bytes(),
                ]);
                digest(&[session.unwrap_or("").as_bytes(), base.as_bytes()])
            }
        };
        Some(Self {
            key,
            session: session.map(str::to_owned),
            second,
            model: model.to_owned(),
            tokens,
            reported,
        })
    }
}

fn digits(s: &str) -> Option<i32> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

fn iso_time(s: &str) -> Option<(i64, u32)> {
    let s = s.trim();
    let num = |a, b| digits(s.get(a..b)?);
    let (y, m, d, h, min, sec) = (
        num(0, 4)?,
        num(5, 7)?,
        num(8, 10)?,
        num(11, 13)?,
        num(14, 16)?,
        num(17, 19)?,
    );
    if s.get(4..5)? != "-"
        || s.get(7..8)? != "-"
        || !matches!(s.get(10..11)?, "T" | "t")
        || s.get(13..14)? != ":"
        || s.get(16..17)? != ":"
        || h > 23
        || min > 59
        || sec > 59
    {
        return None;
    }
    let (mut zone, mut nanos) = (s.get(19..)?, 0);
    if let Some(frac) = zone.strip_prefix('.') {
        let len = frac.bytes().take_while(u8::is_ascii_digit).count();
        let prec = len.min(9);
        nanos = digits(&frac[..prec])? as u32 * 10u32.pow(9 - prec as u32);
        zone = &frac[len..];
    }
    let offset = match zone.as_bytes() {
        b"" | b"Z" | b"z" => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let (oh, om) = (digits(zone.get(1..3)?)?, digits(zone.get(4..6)?)?);
            if oh > 23 || om > 59 {
                return None;
            }
            (oh * 3600 + om * 60) * if *sign == b'+' { 1 } else { -1 }
        }
        _ => return None,
    };
    Some((
        civil_day(y, m, d)? * DAY + i64::from(h * 3600 + min * 60 + sec - offset),
        nanos,
    ))
}

fn non_empty(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}
fn u64_f(v: &Value, k: &str) -> u64 {
    v[k].as_u64().unwrap_or(0)
}

fn parse_log_line(line: &[u8], provider: Provider, state: &mut ScanState) -> Vec<Record> {
    let Ok(v) = serde_json::from_slice::<Value>(line) else {
        return Vec::new();
    };
    match provider {
        Provider::Codex => parse_codex(&v, state).into_iter().collect(),
        Provider::Claude => parse_claude(&v).into_iter().collect(),
        Provider::Grok => parse_grok(&v).unwrap_or_default(),
        _ => Vec::new(),
    }
}

const CODEX_KEYS: [&str; 5] = [
    "input_tokens",
    "cached_input_tokens",
    "cache_write_input_tokens",
    "output_tokens",
    "reasoning_output_tokens",
];
const GROK_KEYS: [&str; 5] = [
    "inputTokens",
    "cachedReadTokens",
    "cacheCreationTokens",
    "outputTokens",
    "reasoningTokens",
];

fn parse_codex(v: &Value, state: &mut ScanState) -> Option<Record> {
    let (sec, nanos) = iso_time(v["timestamp"].as_str()?)?;
    let ms = sec * 1000 + i64::from(nanos / 1_000_000);
    let payload = &v["payload"];
    match v["type"].as_str()? {
        "session_meta" if !state.saw_meta => {
            state.saw_meta = true;
            state.session = non_empty(&payload["id"])
                .or_else(|| non_empty(&payload["session_id"]))
                .map(|s| digest(&[s.as_bytes()]));
            if non_empty(&payload["forked_from_id"]).is_some()
                || non_empty(&payload["source"]["subagent"]["thread_spawn"]["parent_thread_id"])
                    .is_some()
            {
                state.fork_anchor_ms = Some(ms);
            }
            None
        }
        "turn_context" => {
            state.model = non_empty(&payload["model"]).map(str::to_owned);
            None
        }
        "event_msg" if payload["type"] == "token_count" => {
            let info = payload.get("info").filter(|x| x.is_object())?;
            let session = state.session.as_deref()?;
            let model = state.model.as_deref().filter(|m| !m.trim().is_empty())?;
            let tokens = net_tokens(
                info.get("last_token_usage").filter(|x| x.is_object())?,
                CODEX_KEYS,
            );
            if processed(tokens) == 0 {
                return None;
            }
            if let Some(anchor) = state.fork_anchor_ms {
                if ms - anchor < 1000 {
                    state.fork_anchor_ms = Some(ms);
                    return None;
                }
                state.fork_anchor_ms = None;
            }
            let sig = info
                .get("total_token_usage")
                .filter(|t| {
                    t.is_object()
                        && (u64_f(t, "total_tokens") != 0
                            || processed(net_tokens(t, CODEX_KEYS)) != 0)
                })
                .map(|t| {
                    digest(&[
                        &u64_f(t, CODEX_KEYS[0]).to_be_bytes(),
                        &u64_f(t, CODEX_KEYS[1]).to_be_bytes(),
                        &u64_f(t, CODEX_KEYS[2]).to_be_bytes(),
                        &u64_f(t, CODEX_KEYS[3]).to_be_bytes(),
                        &u64_f(t, CODEX_KEYS[4]).to_be_bytes(),
                        &u64_f(t, "total_tokens").to_be_bytes(),
                    ])
                });
            let id_parts = sig.as_ref().map(|s| [session.as_bytes(), s.as_bytes()]);
            Record::new(
                model,
                sec,
                nanos,
                tokens,
                None,
                Some(session),
                id_parts.as_ref().map(|p| p.as_slice()),
            )
        }
        _ => None,
    }
}

fn parse_claude(v: &Value) -> Option<Record> {
    if v["type"] != "assistant" {
        return None;
    }
    let (sec, nanos) = iso_time(v["timestamp"].as_str()?)?;
    let msg = v.get("message").filter(|x| x.is_object())?;
    let usage = msg.get("usage").filter(|x| x.is_object())?;
    let session = non_empty(&v["sessionId"]).map(|s| digest(&[s.as_bytes()]));
    let cost = v["costUSD"]
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .and_then(|d| {
            let m = (d * 1_000_000.0).round();
            (m >= 0.0 && m <= i64::MAX as f64).then_some(m as i64)
        });
    let tokens = [
        u64_f(usage, "input_tokens"),
        u64_f(usage, "cache_read_input_tokens"),
        u64_f(usage, "cache_creation_input_tokens"),
        u64_f(usage, "output_tokens"),
        0,
    ];
    let id_parts = non_empty(&msg["id"]).map(|m| {
        [
            m.as_bytes(),
            non_empty(&v["requestId"]).unwrap_or("").as_bytes(),
        ]
    });
    Record::new(
        msg["model"].as_str()?,
        sec,
        nanos,
        tokens,
        cost,
        session.as_deref(),
        id_parts.as_ref().map(|p| p.as_slice()),
    )
}

fn parse_grok(v: &Value) -> Option<Vec<Record>> {
    let params = v.get("params").filter(|x| x.is_object())?;
    let update = params.get("update").filter(|x| x.is_object())?;
    if update["sessionUpdate"] != "turn_completed" {
        return None;
    }
    let raw_ts = params["_meta"]["agentTimestampMs"]
        .as_f64()
        .filter(|t| *t > 0.0)
        .map(|t| t / 1000.0)
        .or_else(|| {
            v["timestamp"]
                .as_f64()
                .filter(|t| *t > 0.0)
                .map(|t| if t >= 1e12 { t / 1000.0 } else { t })
        })?;
    if !(0.0..253_402_300_800.0).contains(&raw_ts) {
        return None;
    }
    let (sec, nanos) = (
        raw_ts.trunc() as i64,
        ((raw_ts.fract()) * 1e9).round() as u32,
    );
    let session = non_empty(&params["sessionId"]).map(|s| digest(&[s.as_bytes()]));
    let prompt_id = non_empty(&update["prompt_id"]);
    let usage = update.get("usage").filter(|x| x.is_object())?;
    let to_micros = |ticks: u64| ((u128::from(ticks) + 5000) / 10_000) as i64;
    let make = |model: &str, u: &Value, cost: Option<i64>| {
        let id_parts = prompt_id
            .zip(session.as_deref())
            .map(|(p, s)| [s.as_bytes(), p.as_bytes(), model.as_bytes()]);
        Record::new(
            model,
            sec,
            nanos,
            net_tokens(u, GROK_KEYS),
            cost,
            session.as_deref(),
            id_parts.as_ref().map(|p| p.as_slice()),
        )
    };
    let Some(models) = usage["modelUsage"].as_object().filter(|m| !m.is_empty()) else {
        return Some(
            make("grok", usage, usage["costUsdTicks"].as_u64().map(to_micros))
                .into_iter()
                .collect(),
        );
    };
    let explicit: u64 = models.values().fold(0, |s, t| {
        s.saturating_add(t["costUsdTicks"].as_u64().unwrap_or(0))
    });
    let missing_w: u128 = models
        .values()
        .filter(|t| t["costUsdTicks"].as_u64().is_none())
        .map(|t| u128::from(u64_f(t, "inputTokens")) + u128::from(u64_f(t, "outputTokens")))
        .sum();
    let pool = usage["costUsdTicks"]
        .as_u64()
        .filter(|&ticks| ticks >= explicit)
        .map(to_micros)
        .map(|c| {
            i128::from(c)
                - models
                    .values()
                    .filter_map(|t| t["costUsdTicks"].as_u64())
                    .map(|t| i128::from(to_micros(t)))
                    .sum::<i128>()
        })
        .filter(|&rem| rem >= 0);
    let (mut w, mut alloc) = (0u128, 0u128);
    Some(
        models
            .iter()
            .filter_map(|(model, t)| {
                let cost = t["costUsdTicks"].as_u64().map(to_micros).or_else(|| {
                    let pool = pool?;
                    if missing_w == 0 {
                        return None;
                    }
                    w += u128::from(u64_f(t, "inputTokens")) + u128::from(u64_f(t, "outputTokens"));
                    let next = (pool as u128).checked_mul(w)? / missing_w;
                    let share = (next - alloc) as i64;
                    alloc = next;
                    Some(share)
                });
                make(model, t, cost)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY_V1_SCHEMA: &str = "\
        CREATE TABLE usage_records (\
            computer TEXT NOT NULL, provider TEXT NOT NULL, record_key TEXT NOT NULL, session_key TEXT,\
            second INTEGER NOT NULL, model TEXT NOT NULL, input TEXT NOT NULL, cache_read TEXT NOT NULL,\
            cache_write TEXT NOT NULL, output TEXT NOT NULL, reasoning TEXT NOT NULL, reported_micros INTEGER,\
            PRIMARY KEY (computer, provider, record_key)) WITHOUT ROWID;\
        CREATE INDEX usage_by_time ON usage_records(second);\
        CREATE TABLE file_checkpoints (\
            computer TEXT NOT NULL, provider TEXT NOT NULL, device TEXT NOT NULL, inode TEXT NOT NULL,\
            stamp TEXT NOT NULL, size TEXT NOT NULL, offset TEXT NOT NULL, caught_up INTEGER NOT NULL,\
            head TEXT NOT NULL, tail TEXT NOT NULL, parser TEXT NOT NULL,\
            PRIMARY KEY (computer, provider, device, inode)) WITHOUT ROWID;\
        CREATE TABLE quota_samples (\
            provider TEXT NOT NULL, window TEXT NOT NULL, account TEXT NOT NULL, observed_at INTEGER NOT NULL,\
            used INTEGER, resets_at INTEGER, PRIMARY KEY (provider, window, account, observed_at)) WITHOUT ROWID;\
        CREATE TABLE quota_events (\
            event_key TEXT PRIMARY KEY NOT NULL, occurred_at INTEGER NOT NULL, provider TEXT NOT NULL,\
            account TEXT NOT NULL, kind TEXT NOT NULL, target TEXT, window TEXT) WITHOUT ROWID;\
        CREATE INDEX event_by_time ON quota_events(occurred_at);\
        PRAGMA application_id=1398232403;\
        PRAGMA user_version=1;";

    #[test]
    fn legacy_checkpoint_schema_codex_dedup_and_grok_cost() {
        let dir = std::env::temp_dir().join(format!(
            "switcher-usage-reg-{}",
            switcher_core::fs_util::random_hex::<8>().unwrap()
        ));
        fs::create_dir_all(dir.join(".codex/sessions")).unwrap();
        fs::create_dir_all(dir.join(".grok/sessions/s1")).unwrap();
        let db_path = dir.join("state.usage");
        // Pre-populate an independently defined legacy 11-column archive BEFORE Archive::open.
        {
            fs::File::create(&db_path).unwrap();
            let conn = Connection::open(&db_path, false).unwrap();
            for sql in LEGACY_V1_SCHEMA.split(';').filter(|s| !s.trim().is_empty()) {
                conn.query(sql, &[]).unwrap();
            }
            conn.execute(
                "INSERT INTO file_checkpoints VALUES('old','codex','1','2','3','4','5',1,'h','t','{}')",
                &[],
            )
            .unwrap();
        }
        let mut archive = Archive::open(&db_path).unwrap();
        assert_eq!(
            archive
                .0
                .one(
                    "SELECT count(*) FROM file_checkpoints WHERE computer='old' AND caught_up=1",
                    &[]
                )
                .unwrap()
                .number::<i64>(0)
                .unwrap(),
            1
        );
        // Codex duplicate total_token_usage + fork replay + zero-token event at 900ms.
        let dup = concat!(
            r#"{"timestamp":"2026-03-01T10:00:00.000Z","type":"session_meta","payload":{"id":"s1"}}"#,
            "\n",
            r#"{"timestamp":"2026-03-01T10:00:01.000Z","type":"turn_context","payload":{"model":"gpt-5"}}"#,
            "\n",
            r#"{"timestamp":"2026-03-01T10:00:02.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"output_tokens":30},"total_token_usage":{"input_tokens":100,"output_tokens":30,"total_tokens":130}}}}"#,
            "\n",
            r#"{"timestamp":"2026-03-01T10:00:03.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"output_tokens":30},"total_token_usage":{"input_tokens":100,"output_tokens":30,"total_tokens":130}}}}"#,
            "\n",
            r#"{"timestamp":"2026-03-01T10:00:04.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":40,"output_tokens":15},"total_token_usage":{"input_tokens":140,"output_tokens":45,"total_tokens":185}}}}"#,
            "\n",
        );
        let fork = concat!(
            r#"{"timestamp":"2026-03-01T10:00:05.000Z","type":"session_meta","payload":{"id":"s2","forked_from_id":"s1"}}"#,
            "\n",
            r#"{"timestamp":"2026-03-01T10:00:05.100Z","type":"turn_context","payload":{"model":"gpt-5"}}"#,
            "\n",
            r#"{"timestamp":"2026-03-01T10:00:05.200Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"output_tokens":30},"total_token_usage":{"input_tokens":100,"output_tokens":30,"total_tokens":130}}}}"#,
            "\n",
            r#"{"timestamp":"2026-03-01T10:00:05.900Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":0,"output_tokens":0},"total_token_usage":{"input_tokens":100,"output_tokens":30,"total_tokens":130}}}}"#,
            "\n",
            r#"{"timestamp":"2026-03-01T10:00:06.500Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":150,"output_tokens":55},"total_token_usage":{"input_tokens":250,"output_tokens":85,"total_tokens":335}}}}"#,
            "\n",
        );
        let dup_p = dir.join(".codex/sessions/dup.jsonl");
        let fork_p = dir.join(".codex/sessions/fork.jsonl");
        let grok_p = dir.join(".grok/sessions/s1/updates.jsonl");
        fs::write(&dup_p, dup).unwrap();
        fs::write(&fork_p, fork).unwrap();
        let grok = concat!(
            r#"{"timestamp":1772359210,"params":{"sessionId":"g1","update":{"sessionUpdate":"turn_completed","prompt_id":"p1","usage":{"costUsdTicks":1000000,"modelUsage":{"m1":{"inputTokens":10,"outputTokens":10,"costUsdTicks":300000},"m2":{"inputTokens":30,"outputTokens":10}}}}}}"#,
            "\n",
        );
        fs::write(&grok_p, grok).unwrap();
        archive.import_file("box", Provider::Codex, &dup_p).unwrap();
        archive
            .import_file("box", Provider::Codex, &fork_p)
            .unwrap();
        archive.import_file("box", Provider::Grok, &grok_p).unwrap();
        let at = Timestamp(1_772_400_000);
        let codex = archive
            .insights_json(None, at, &["insights", "codex-days"])
            .unwrap();
        assert_eq!(codex["days"].as_array().unwrap().len(), 1);
        assert_eq!(codex["days"][0]["tokens"], 390);
        let tokens = archive.insights_json(None, at, &["tokens"]).unwrap();
        assert_eq!(tokens["totals"]["records"], 5);
        let grok_row = tokens["provider"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["provider"] == "grok")
            .unwrap();
        assert_eq!(grok_row["tokens"], 60);
        assert!((grok_row["cost"].as_f64().unwrap() - 0.0001).abs() < 1e-9);
        assert_eq!(grok_row["unpriced"], 0);
        let models = tokens["model"].as_array().unwrap();
        let m1 = models.iter().find(|r| r["model"] == "grok/m1").unwrap();
        let m2 = models.iter().find(|r| r["model"] == "grok/m2").unwrap();
        assert_eq!(m1["tokens"], 20);
        assert!((m1["cost"].as_f64().unwrap() - 0.00003).abs() < 1e-9);
        assert_eq!(m2["tokens"], 40);
        assert!((m2["cost"].as_f64().unwrap() - 0.00007).abs() < 1e-9);

        // Reopen and re-import must be idempotent (0 new records).
        drop(archive);
        let mut reopened = Archive::open(&db_path).unwrap();
        reopened
            .import_file("box", Provider::Codex, &dup_p)
            .unwrap();
        reopened
            .import_file("box", Provider::Codex, &fork_p)
            .unwrap();
        reopened
            .import_file("box", Provider::Grok, &grok_p)
            .unwrap();
        let after = reopened.insights_json(None, at, &["tokens"]).unwrap();
        assert_eq!(after["totals"]["records"], 5);
        fs::remove_dir_all(dir).unwrap();
    }

    // BUG-30: Codex zero-token events must not slide fork_anchor_ms, blank model names must be
    // skipped, duplicate total_token_usage counted once, Grok aggregate costUsdTicks allocated
    // proportionally to unpriced models, and >8 MiB lines rejected without OOM.
    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig {
            cases: 20,
            failure_persistence: None,
            ..proptest::prelude::ProptestConfig::default()
        })]

        #[test]
        fn prop_bug30_codex_fork_zero_token_blank_model_and_grok_cost(
            in1 in 10u64..500,
            out1 in 10u64..500,
            in2 in 10u64..500,
            out2 in 10u64..500,
            zero_events in 1usize..=4,
            m1_in in 1u64..200,
            m2_in in 1u64..200,
            m3_in in 1u64..200,
            m1_ticks in 10_000i64..200_000i64,
            rem_ticks in 10_000i64..800_000i64,
        ) {
            let dir = std::env::temp_dir().join(format!(
                "switcher-bug30-{}",
                switcher_core::fs_util::random_hex::<8>().unwrap()
            ));
            fs::create_dir_all(&dir).unwrap();
            let mut archive = Archive::open(dir.join("usage.db")).unwrap();

            // (a) Codex fork session: anchor at t=5.000s, fork replay at t=5.200s (suppressed),
            // 1..=4 zero-token events at 5.350s..5.950s (must NOT slide anchor), then a real turn
            // at t=6.200s (>= 1000ms after 5.000s anchor, < 1000ms after last zero-token event!).
            let tot1 = in1 + out1;
            let tot2 = tot1 + in2 + out2;
            let mut codex_lines = String::new();
            codex_lines.push_str(r#"{"timestamp":"2026-03-01T10:00:05.000Z","type":"session_meta","payload":{"id":"s2","forked_from_id":"s1"}}"#);
            codex_lines.push('\n');
            // Blank/whitespace model token event must be skipped before real model turns.
            codex_lines.push_str(r#"{"timestamp":"2026-03-01T10:00:05.050Z","type":"turn_context","payload":{"model":"   "}}"#);
            codex_lines.push('\n');
            codex_lines.push_str(r#"{"timestamp":"2026-03-01T10:00:05.075Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":777,"output_tokens":111},"total_token_usage":{"input_tokens":777,"output_tokens":111,"total_tokens":888}}}}"#);
            codex_lines.push('\n');
            codex_lines.push_str(r#"{"timestamp":"2026-03-01T10:00:05.100Z","type":"turn_context","payload":{"model":"gpt-5"}}"#);
            codex_lines.push('\n');
            // Fork replay within 1000ms of anchor -> suppressed.
            codex_lines.push_str(&format!(
                r#"{{"timestamp":"2026-03-01T10:00:05.200Z","type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":{in1},"output_tokens":{out1}}},"total_token_usage":{{"input_tokens":{in1},"output_tokens":{out1},"total_tokens":{tot1}}}}}}}}}"#
            ));
            codex_lines.push('\n');
            for z in 0..zero_events {
                let ms = 350 + z * 150;
                codex_lines.push_str(&format!(
                    r#"{{"timestamp":"2026-03-01T10:00:05.{ms:03}Z","type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":0,"output_tokens":0}},"total_token_usage":{{"input_tokens":{in1},"output_tokens":{out1},"total_tokens":{tot1}}}}}}}}}"#
                ));
                codex_lines.push('\n');
            }
            // Real turn at 6.200s (>= 1000ms after 5.000s anchor, but < 1000ms after zero-token events!).
            let real_turn = format!(
                r#"{{"timestamp":"2026-03-01T10:00:06.200Z","type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":{in2},"output_tokens":{out2}}},"total_token_usage":{{"input_tokens":{},"output_tokens":{},"total_tokens":{tot2}}}}}}}}}"#,
                in1 + in2,
                out1 + out2
            );
            codex_lines.push_str(&real_turn);
            codex_lines.push('\n');
            // Duplicate total_token_usage snapshot must be deduplicated.
            codex_lines.push_str(&real_turn.replace("06.200Z", "06.500Z"));
            codex_lines.push('\n');

            let codex_p = dir.join("fork.jsonl");
            fs::write(&codex_p, &codex_lines).unwrap();
            archive.import_file("box", Provider::Codex, &codex_p).unwrap();

            // (b) Grok aggregate costUsdTicks proportional allocation across priced + unpriced models.
            let total_ticks = m1_ticks + rem_ticks;
            let grok_line = format!(
                r#"{{"timestamp":1772359210,"params":{{"sessionId":"g1","update":{{"sessionUpdate":"turn_completed","prompt_id":"p1","usage":{{"costUsdTicks":{total_ticks},"modelUsage":{{"m1":{{"inputTokens":{m1_in},"outputTokens":0,"costUsdTicks":{m1_ticks}}},"m2":{{"inputTokens":{m2_in},"outputTokens":0}},"m3":{{"inputTokens":{m3_in},"outputTokens":0}}}}}}}}}}}}"#
            );
            let grok_p = dir.join("grok.jsonl");
            fs::write(&grok_p, format!("{grok_line}\n")).unwrap();
            archive.import_file("box", Provider::Grok, &grok_p).unwrap();

            let at = Timestamp(1_772_400_000);
            let codex_days = archive
                .insights_json(None, at, &["insights", "codex-days"])
                .unwrap();
            let tokens = archive.insights_json(None, at, &["tokens"]).unwrap();
            let _ = fs::remove_dir_all(&dir);

            // Real turn (in2 + out2) survives zero-token events; blank model and duplicates skipped.
            proptest::prop_assert_eq!(codex_days["days"][0]["tokens"].as_u64(), Some(in2 + out2));
            let grok_row = tokens["provider"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["provider"] == "grok")
                .unwrap();
            proptest::prop_assert_eq!(grok_row["unpriced"].as_u64(), Some(0));
            let expected_usd = total_ticks as f64 / 1e10;
            let got_usd = grok_row["cost"].as_f64().unwrap();
            proptest::prop_assert!(
                (got_usd - expected_usd).abs() < 2e-6,
                "got_usd={} expected_usd={}",
                got_usd,
                expected_usd
            );
            // Verify per-model proportional allocation across priced m1 and unpriced m2/m3.
            let models = tokens["model"].as_array().unwrap();
            let model_cost = |name: &str| -> f64 {
                models
                    .iter()
                    .find(|r| r["model"] == name)
                    .unwrap()["cost"]
                    .as_f64()
                    .unwrap()
            };
            let c1 = model_cost("grok/m1");
            let c2 = model_cost("grok/m2");
            let c3 = model_cost("grok/m3");
            let w_sum = (m2_in + m3_in) as f64;
            proptest::prop_assert!((c1 - m1_ticks as f64 / 1e10).abs() < 2e-6);
            proptest::prop_assert!((c2 - (rem_ticks as f64 * (m2_in as f64 / w_sum)) / 1e10).abs() < 2e-6);
            proptest::prop_assert!((c3 - (rem_ticks as f64 * (m3_in as f64 / w_sum)) / 1e10).abs() < 2e-6);
        }
    }

    // BUG-30b: Usage ingestion drops lines above the 8 MiB cap without losing surrounding events.
    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config {
            cases: 4,
            failure_persistence: None,
            .. proptest::test_runner::Config::default()
        })]

        #[test]
        fn prop_bug30b_usage_line_cap_rejects_oversized_lines(
            before_in in 10u64..1000,
            oversized_in in 500u64..5000,
            after_in in 10u64..1000,
            extra_pad in 64usize..4096,
        ) {
            let dir = std::env::temp_dir().join(format!(
                "switcher-usage-bug30b-{}",
                switcher_core::fs_util::random_hex::<8>().unwrap()
            ));
            fs::create_dir_all(&dir).unwrap();
            let mut archive = Archive::open(dir.join("usage.db")).unwrap();
            let log_p = dir.join("codex.jsonl");
            let pad = "a".repeat(8 * 1024 * 1024 + extra_pad);
            let content = format!(
                "{{\"timestamp\":\"2026-03-01T10:00:00.000Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"s1\"}}}}\n\
                 {{\"timestamp\":\"2026-03-01T10:00:01.000Z\",\"type\":\"turn_context\",\"payload\":{{\"model\":\"gpt-5\"}}}}\n\
                 {{\"timestamp\":\"2026-03-01T10:00:02.000Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"input_tokens\":{before_in},\"output_tokens\":0}},\"total_token_usage\":{{\"input_tokens\":{before_in},\"output_tokens\":0,\"total_tokens\":{before_in}}}}}}}}}\n\
                 {{\"timestamp\":\"2026-03-01T10:00:04.000Z\",\"type\":\"event_msg\",\"pad\":\"{pad}\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"input_tokens\":{oversized_in},\"output_tokens\":0}},\"total_token_usage\":{{\"input_tokens\":{mid_tot},\"output_tokens\":0,\"total_tokens\":{mid_tot}}}}}}}}}\n\
                 {{\"timestamp\":\"2026-03-01T10:00:06.000Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"input_tokens\":{after_in},\"output_tokens\":0}},\"total_token_usage\":{{\"input_tokens\":{end_tot},\"output_tokens\":0,\"total_tokens\":{end_tot}}}}}}}}}\n",
                mid_tot = before_in + oversized_in,
                end_tot = before_in + oversized_in + after_in,
            );
            fs::write(&log_p, content).unwrap();
            let imported = archive.import_file("dev", Provider::Codex, &log_p).unwrap();
            let at = Timestamp(1_772_400_000);
            let days = archive
                .insights_json(None, at, &["insights", "codex-days"])
                .unwrap();
            let _ = fs::remove_dir_all(&dir);

            proptest::prop_assert_eq!(imported, 2);
            proptest::prop_assert_eq!(days["days"][0]["tokens"].as_u64(), Some(before_in + after_in));
        }
    }

    #[test]
    fn expect_usage_tokens_report_breakdown() {
        let dir = std::env::temp_dir().join(format!(
            "switcher-usage-expect-{}",
            switcher_core::fs_util::random_hex::<8>().unwrap()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut archive = Archive::open(dir.join("usage.db")).unwrap();

        let codex_p = dir.join("codex.jsonl");
        fs::write(
            &codex_p,
            concat!(
                r#"{"timestamp":"2026-03-01T10:00:00.000Z","type":"session_meta","payload":{"id":"s1"}}"#,
                "\n",
                r#"{"timestamp":"2026-03-01T10:00:01.000Z","type":"turn_context","payload":{"model":"gpt-5"}}"#,
                "\n",
                r#"{"timestamp":"2026-03-01T10:00:02.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":120,"output_tokens":30},"total_token_usage":{"input_tokens":120,"output_tokens":30,"total_tokens":150}}}}"#,
                "\n",
            ),
        )
        .unwrap();
        let grok_p = dir.join("grok.jsonl");
        fs::write(
            &grok_p,
            concat!(
                r#"{"timestamp":1772359210,"params":{"sessionId":"g1","update":{"sessionUpdate":"turn_completed","prompt_id":"p1","usage":{"costUsdTicks":1000000,"modelUsage":{"m1":{"inputTokens":10,"outputTokens":10,"costUsdTicks":300000},"m2":{"inputTokens":30,"outputTokens":10}}}}}}"#,
                "\n",
            ),
        )
        .unwrap();

        archive
            .import_file("box", Provider::Codex, &codex_p)
            .unwrap();
        archive.import_file("box", Provider::Grok, &grok_p).unwrap();
        let report = archive
            .insights_json(None, Timestamp(1_772_400_000), &["tokens"])
            .unwrap();
        let _ = fs::remove_dir_all(&dir);

        let pretty = format!("{}\n", serde_json::to_string_pretty(&report).unwrap());
        expect_test::expect![[r#"
            {
              "computer": [
                {
                  "cache_savings": null,
                  "computer": "box",
                  "cost": null,
                  "records": 3,
                  "tokens": 210,
                  "unpriced": 1
                }
              ],
              "daily": [
                {
                  "cache_savings": null,
                  "cost": null,
                  "date": "2026-03-01",
                  "records": 3,
                  "tokens": 210,
                  "unpriced": 1
                }
              ],
              "model": [
                {
                  "cache_savings": null,
                  "cost": null,
                  "model": "codex/gpt-5",
                  "records": 1,
                  "tokens": 150,
                  "unpriced": 1
                },
                {
                  "cache_savings": null,
                  "cost": 0.00003,
                  "model": "grok/m1",
                  "records": 1,
                  "tokens": 20,
                  "unpriced": 0
                },
                {
                  "cache_savings": null,
                  "cost": 0.00007,
                  "model": "grok/m2",
                  "records": 1,
                  "tokens": 40,
                  "unpriced": 0
                }
              ],
              "pricing_source": null,
              "provider": [
                {
                  "cache_savings": null,
                  "cost": null,
                  "provider": "codex",
                  "records": 1,
                  "tokens": 150,
                  "unpriced": 1
                },
                {
                  "cache_savings": null,
                  "cost": 0.0001,
                  "provider": "grok",
                  "records": 2,
                  "tokens": 60,
                  "unpriced": 0
                }
              ],
              "totals": {
                "cache_savings": null,
                "cost": null,
                "records": 3,
                "tokens": 210,
                "unpriced": 1
              }
            }
        "#]]
        .assert_eq(&pretty);
    }
}
