//! Local harness usage archive (Codex, Claude, Grok JSONL) and quota forecasts.
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use switcher_domain::{AccountId, Percent, Provider, Timestamp, UsageWindow, WindowKind};
use switcher_state::sqlite::{Connection, Row};

const DAY: i64 = 86_400;
const MAX_LINE: usize = 8 * 1024 * 1024;
const BATCH_LINES: usize = 256;
const GUARD_BYTES: u64 = 256;
const APPLICATION_ID: u32 = 0x5357_5553;

const SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS usage_records (\
    computer TEXT NOT NULL, provider TEXT NOT NULL, record_key TEXT NOT NULL, session_key TEXT,\
    second INTEGER NOT NULL, model TEXT NOT NULL, input TEXT NOT NULL, cache_read TEXT NOT NULL,\
    cache_write TEXT NOT NULL, output TEXT NOT NULL, reasoning TEXT NOT NULL, reported_micros INTEGER,\
    PRIMARY KEY (computer, provider, record_key)\
) WITHOUT ROWID;\
CREATE INDEX IF NOT EXISTS usage_by_time ON usage_records(second);\
CREATE TABLE IF NOT EXISTS file_checkpoints (\
    computer TEXT NOT NULL, provider TEXT NOT NULL, device TEXT NOT NULL, inode TEXT NOT NULL,\
    stamp TEXT NOT NULL, size TEXT NOT NULL, offset TEXT NOT NULL, caught_up INTEGER NOT NULL,\
    head TEXT NOT NULL, tail TEXT NOT NULL, parser TEXT NOT NULL,\
    PRIMARY KEY (computer, provider, device, inode)\
) WITHOUT ROWID;\
CREATE TABLE IF NOT EXISTS quota_samples (\
    provider TEXT NOT NULL, window TEXT NOT NULL, account TEXT NOT NULL, observed_at INTEGER NOT NULL,\
    used INTEGER, resets_at INTEGER, PRIMARY KEY (provider, window, account, observed_at)\
) WITHOUT ROWID;\
CREATE TABLE IF NOT EXISTS quota_events (\
    event_key TEXT PRIMARY KEY NOT NULL, occurred_at INTEGER NOT NULL, provider TEXT NOT NULL,\
    account TEXT NOT NULL, kind TEXT NOT NULL, target TEXT, window TEXT\
) WITHOUT ROWID;\
CREATE INDEX IF NOT EXISTS event_by_time ON quota_events(occurred_at);\
PRAGMA user_version=1;";

pub(super) type UsageResult<T> = std::result::Result<T, String>;

fn val(v: impl ToString) -> Option<String> {
    Some(v.to_string())
}

fn digest(parts: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    format!("{:x}", hash.finalize())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Tokens {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
}

impl Tokens {
    pub(super) fn processed(self) -> u128 {
        u128::from(self.input)
            + u128::from(self.cache_read)
            + u128::from(self.cache_write)
            + u128::from(self.output)
    }

    fn merge(&mut self, other: Self) -> UsageResult<()> {
        let add = |a: &mut u64, b: u64| -> UsageResult<()> {
            *a = a.checked_add(b).ok_or("usage token overflow")?;
            Ok(())
        };
        add(&mut self.input, other.input)?;
        add(&mut self.cache_read, other.cache_read)?;
        add(&mut self.cache_write, other.cache_write)?;
        add(&mut self.output, other.output)?;
        add(&mut self.reasoning, other.reasoning)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct MicroUsd(pub i64);

impl MicroUsd {
    fn from_dollars(dollars: f64) -> Option<Self> {
        if !dollars.is_finite() || dollars < 0.0 {
            return None;
        }
        let micros = (dollars * 1_000_000.0).round();
        (micros >= 0.0 && micros <= i64::MAX as f64).then_some(Self(micros as i64))
    }

    fn add(self, other: Self) -> UsageResult<Self> {
        self.0
            .checked_add(other.0)
            .map(Self)
            .ok_or_else(|| "usage cost overflow".into())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct UsageTotals {
    pub tokens: Tokens,
    pub records: u64,
    pub unpriced_records: u64,
    pub known_cost: MicroUsd,
}

impl UsageTotals {
    pub(super) fn total_cost(&self) -> Option<MicroUsd> {
        (self.unpriced_records == 0).then_some(self.known_cost)
    }

    fn add(&mut self, tokens: Tokens, reported: Option<MicroUsd>) -> UsageResult<()> {
        self.tokens.merge(tokens)?;
        self.records += 1;
        match reported {
            Some(amount) => self.known_cost = self.known_cost.add(amount)?,
            None => self.unpriced_records += 1,
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Day(i64);

impl fmt::Display for Day {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tm = broken_down(self.0 * DAY, true).expect("supported civil date");
        write!(
            f,
            "{:04}-{:02}-{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday
        )
    }
}

fn civil_day(year: i32, month: i32, day: i32) -> Option<i64> {
    let month_days = match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if !(0..=9999).contains(&year) || !(1..=month_days).contains(&day) {
        return None;
    }
    // SAFETY: libc::tm is a C struct of integers and a nullable pointer.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = year - 1900;
    tm.tm_mon = month - 1;
    tm.tm_mday = day;
    // SAFETY: tm is initialized and exclusively borrowed.
    let seconds = unsafe { libc::timegm(&mut tm) };
    (tm.tm_year == year - 1900 && tm.tm_mon == month - 1 && tm.tm_mday == day)
        .then_some((seconds as i64).div_euclid(DAY))
}

fn broken_down(second: i64, utc: bool) -> Option<libc::tm> {
    #[allow(clippy::useless_conversion)]
    let time = libc::time_t::try_from(second).ok()?;
    let mut tm = std::mem::MaybeUninit::uninit();
    // SAFETY: time is initialized and libc writes to tm on success.
    unsafe {
        let res = if utc {
            libc::gmtime_r(&time, tm.as_mut_ptr())
        } else {
            libc::localtime_r(&time, tm.as_mut_ptr())
        };
        (!res.is_null()).then(|| tm.assume_init())
    }
}

fn local_time(second: i64) -> Option<(Day, u8, Timestamp)> {
    let tm = broken_down(second, false)?;
    let day = civil_day(tm.tm_year.checked_add(1900)?, tm.tm_mon + 1, tm.tm_mday).map(Day)?;
    let hour_start = second.checked_sub(i64::from(tm.tm_min * 60 + tm.tm_sec))?;
    Some((day, tm.tm_hour as u8, Timestamp(hour_start)))
}

#[derive(Clone, Copy)]
pub(super) enum Range {
    Today,
    Days7,
    Days30,
    Days90,
    Days365,
    All,
}

impl Range {
    fn days(self) -> Option<i64> {
        match self {
            Self::Today => Some(1),
            Self::Days7 => Some(7),
            Self::Days30 => Some(30),
            Self::Days90 => Some(90),
            Self::Days365 => Some(365),
            Self::All => None,
        }
    }
}

pub(super) struct Insights {
    pub totals: UsageTotals,
    pub by_day: BTreeMap<Day, UsageTotals>,
    pub by_day_provider: BTreeMap<(Day, &'static str), UsageTotals>,
    pub by_hour_of_day: [UsageTotals; 24],
    pub by_model: BTreeMap<(&'static str, String), UsageTotals>,
    pub by_provider: BTreeMap<&'static str, UsageTotals>,
    pub by_computer: BTreeMap<String, UsageTotals>,
    pub active_days: usize,
    pub sessions: usize,
    pub current_streak: u64,
    pub longest_streak: u64,
    pub busiest_day: Option<Day>,
    pub busiest_hour: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct QuotaKey {
    pub provider: Provider,
    pub account: AccountId,
    pub window: WindowKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum QuotaEventKind {
    Switch { to: AccountId },
    Limit { window: WindowKind },
    Reset { window: WindowKind },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct QuotaEvent {
    pub at: Timestamp,
    pub provider: Provider,
    pub account: AccountId,
    pub kind: QuotaEventKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Depletion {
    Unknown,
    At(Timestamp),
    BeyondHorizon,
}

pub(super) struct PoolForecast {
    pub provider: Provider,
    pub window: WindowKind,
    pub accounts: usize,
    pub remaining: Option<u64>,
    pub burn_per_hour: Option<f64>,
    pub depletion: Depletion,
    pub next_reported_reset: Option<Timestamp>,
}

#[derive(Clone, Copy)]
pub(super) struct QuotaSample {
    pub observed_at: Timestamp,
    pub used_percent: Option<Percent>,
    pub resets_at: Option<Timestamp>,
}

pub(super) struct QuotaHistory {
    pub key: QuotaKey,
    pub samples: Vec<QuotaSample>,
}

pub(super) struct Forecast {
    pub horizon: Timestamp,
    pub pools: Vec<PoolForecast>,
    pub events: Vec<QuotaEvent>,
    pub history: Vec<QuotaHistory>,
}

pub(super) struct Archive(Connection);

fn map_err<E: fmt::Display>(e: E) -> String {
    e.to_string()
}

impl Archive {
    pub(super) fn open(path: impl AsRef<Path>) -> UsageResult<Self> {
        let path = path.as_ref();
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(map_err)?;
        if !file.metadata().map_err(map_err)?.is_file() {
            return Err("usage archive must be a regular file".into());
        }
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(map_err)?;
        let mut db = Connection::open(path, false).map_err(map_err)?;
        db.transaction(true, |db| {
            let app = db.one("PRAGMA application_id", &[])?.number::<u32>(0)?;
            let ver = db.one("PRAGMA user_version", &[])?.number::<u32>(0)?;
            match (app, ver) {
                (APPLICATION_ID, 1) => return Ok(()),
                (0, 0) => (),
                _ => return Err(switcher_state::StateError::Invalid("unsupported schema")),
            }
            for sql in SCHEMA.split(';').filter(|s| !s.trim().is_empty()) {
                db.query(sql, &[])?;
            }
            db.query(&format!("PRAGMA application_id={APPLICATION_ID}"), &[])?;
            Ok(())
        })
        .map_err(map_err)?;
        if db
            .one("PRAGMA journal_mode=WAL", &[])
            .map_err(map_err)?
            .required(0)
            .map_err(map_err)?
            != "wal"
        {
            return Err("WAL unavailable".into());
        }
        Ok(Self(db))
    }

    pub(super) fn import_home(&mut self, computer: &str, home: &Path) -> UsageResult<usize> {
        if computer.is_empty() || computer.len() > 128 || computer.chars().any(char::is_control) {
            return Err("invalid computer identifier".into());
        }
        let sources = [
            (Provider::Codex, "CODEX_HOME", ".codex", "sessions"),
            (Provider::Claude, "CLAUDE_CONFIG_DIR", ".claude", "projects"),
            (Provider::Grok, "GROK_HOME", ".grok", "sessions"),
        ];
        let mut added = 0;
        for (provider, var, fallback, sub) in sources {
            let root = std::env::var_os(var)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(fallback))
                .join(sub);
            let mut dirs = vec![root];
            while let Some(dir) = dirs.pop() {
                let entries = match fs::read_dir(&dir) {
                    Ok(e) => e,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e.to_string()),
                };
                for entry in entries {
                    let entry = entry.map_err(map_err)?;
                    let kind = entry.file_type().map_err(map_err)?;
                    if kind.is_dir() {
                        dirs.push(entry.path());
                    } else if kind.is_file() {
                        let path = entry.path();
                        let accepted = if provider == Provider::Grok {
                            entry.file_name() == "updates.jsonl"
                        } else {
                            path.extension().is_some_and(|ext| ext == "jsonl")
                        };
                        if accepted {
                            added += self.import_file(computer, provider, &path)?;
                        }
                    }
                }
            }
        }
        Ok(added)
    }

    fn import_file(
        &mut self,
        computer: &str,
        provider: Provider,
        path: &Path,
    ) -> UsageResult<usize> {
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.to_string()),
        };
        if !file.metadata().map_err(map_err)?.is_file() {
            return Err("usage log must be a regular file".into());
        }
        let limit = file.metadata().map_err(map_err)?.len();
        let mut total_added = 0;
        loop {
            let (added, caught_up) = self.import_batch(computer, provider, &mut file, limit)?;
            total_added += added;
            if caught_up {
                return Ok(total_added);
            }
        }
    }

    fn import_batch(
        &mut self,
        computer: &str,
        provider: Provider,
        file: &mut File,
        limit: u64,
    ) -> UsageResult<(usize, bool)> {
        let mut out = (0, false);
        let mut err: Option<String> = None;
        let res = self.0.transaction(true, |db| {
            let res: UsageResult<(usize, bool)> = (|| {
                let meta = file.metadata().map_err(map_err)?;
                let limit = limit.min(meta.len());
                let modified = format!("{}:{}", meta.mtime(), meta.mtime_nsec());
                let stamp = format!("{modified}/{}:{}", meta.ctime(), meta.ctime_nsec());
                let key = [
                    val(computer),
                    val(provider.as_str()),
                    val(meta.dev()),
                    val(meta.ino()),
                ];
                let cached = db
                    .query(
                        "SELECT stamp,size,offset,caught_up,head,tail,parser FROM file_checkpoints \
                         WHERE computer=? AND provider=? AND device=? AND inode=?",
                        &key,
                    )
                    .map_err(map_err)?
                    .pop();
                let mut state = ScanState::default();
                let mut offset = 0;
                if let Some(row) = cached {
                    let saved_size: u64 = row.number(1).map_err(map_err)?;
                    let saved_offset: u64 = row.number(2).map_err(map_err)?;
                    let saved_stamp = row.required(0).map_err(map_err)?;
                    let unchanged = saved_stamp == stamp && saved_size == meta.len();
                    let same_mtime = saved_stamp
                        .split_once('/')
                        .is_some_and(|(m, _)| m == modified);
                    if unchanged && row.number::<u8>(3).map_err(map_err)? == 1 && saved_size == limit {
                        return Ok((0, true));
                    }
                    if saved_offset <= limit
                        && (same_mtime || meta.len() > saved_size)
                        && guards(file, saved_offset)?
                            == (
                                row.required(4).map_err(map_err)?.to_owned(),
                                row.required(5).map_err(map_err)?.to_owned(),
                            )
                    {
                        offset = saved_offset;
                        state = ScanState::from_json(row.required(6).map_err(map_err)?)?;
                    }
                }
                let mut scanned = 0;
                let mut added = 0;
                let mut caught_up = false;
                file.seek(SeekFrom::Start(offset)).map_err(map_err)?;
                let mut reader = BufReader::new((&mut *file).take(limit - offset));
                let mut line = Vec::new();
                while scanned < BATCH_LINES && offset < limit {
                    let (len, complete) = read_line(&mut reader, &mut line)?;
                    if !complete {
                        caught_up = true;
                        break;
                    }
                    offset += len;
                    scanned += 1;
                    for record in parse_log_line(&line, provider, &mut state) {
                        let t = record.tokens;
                        added += db
                            .execute(
                                "INSERT INTO usage_records VALUES(?,?,?,?,?,?,?,?,?,?,?,?) \
                                 ON CONFLICT(computer,provider,record_key) DO NOTHING",
                                &[
                                    val(computer),
                                    val(provider.as_str()),
                                    val(record.key),
                                    record.session,
                                    val(record.second),
                                    val(record.model),
                                    val(t.input),
                                    val(t.cache_read),
                                    val(t.cache_write),
                                    val(t.output),
                                    val(t.reasoning),
                                    record.reported.and_then(|m| val(m.0)),
                                ],
                            )
                            .map_err(map_err)?;
                    }
                }
                caught_up |= offset >= limit;
                let (head, tail) = guards(file, offset)?;
                let after = file.metadata().map_err(map_err)?;
                if after.len() < meta.len()
                    || (after.len() == meta.len()
                        && (after.mtime(), after.mtime_nsec()) != (meta.mtime(), meta.mtime_nsec()))
                {
                    return Err("log changed during import".into());
                }
                let mut params = key.to_vec();
                params.extend([
                    val(stamp),
                    val(meta.len()),
                    val(offset),
                    val(u8::from(caught_up && limit == meta.len())),
                    val(head),
                    val(tail),
                    val(state.to_json()),
                ]);
                db.execute(
                    "INSERT INTO file_checkpoints VALUES(?,?,?,?,?,?,?,?,?,?,?) \
                     ON CONFLICT(computer,provider,device,inode) DO UPDATE SET \
                     stamp=excluded.stamp,size=excluded.size,offset=excluded.offset,\
                     caught_up=excluded.caught_up,head=excluded.head,tail=excluded.tail,parser=excluded.parser",
                    &params,
                )
                .map_err(map_err)?;
                Ok((added, caught_up))
            })();
            match res {
                Ok(v) => {
                    out = v;
                    Ok(())
                }
                Err(e) => {
                    err = Some(e);
                    Err(switcher_state::StateError::Invalid("import failed"))
                }
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
        res.map_err(map_err)?;
        Ok(out)
    }

    pub(super) fn record_quota(
        &mut self,
        key: &QuotaKey,
        at: Timestamp,
        window: Option<&UsageWindow>,
    ) -> UsageResult<()> {
        if window.is_some_and(|w| w.kind != key.window) {
            return Err("quota window does not match key".into());
        }
        self.0
            .execute(
                "INSERT INTO quota_samples VALUES(?,?,?,?,?,?) \
                 ON CONFLICT(provider,window,account,observed_at) DO UPDATE SET \
                 used=excluded.used,resets_at=excluded.resets_at",
                &[
                    val(key.provider.as_str()),
                    val(window_id(&key.window)),
                    val(key.account.as_str()),
                    val(at.0),
                    window.and_then(|w| val(w.used_percent.get())),
                    window.and_then(|w| w.resets_at).and_then(|t| val(t.0)),
                ],
            )
            .map_err(map_err)?;
        Ok(())
    }

    pub(super) fn record_event(&mut self, event: &QuotaEvent) -> UsageResult<()> {
        let (kind, target, window) = match &event.kind {
            QuotaEventKind::Switch { to } => ("switch", Some(to.as_str()), None),
            QuotaEventKind::Limit { window } => ("limit", None, Some(window_id(window))),
            QuotaEventKind::Reset { window } => ("reset", None, Some(window_id(window))),
        };
        let key = digest(&[
            &event.at.0.to_be_bytes(),
            event.provider.as_str().as_bytes(),
            event.account.as_str().as_bytes(),
            kind.as_bytes(),
            target.unwrap_or("").as_bytes(),
            window.as_deref().unwrap_or("").as_bytes(),
        ]);
        self.0
            .execute(
                "INSERT INTO quota_events VALUES(?,?,?,?,?,?,?) ON CONFLICT(event_key) DO NOTHING",
                &[
                    val(key),
                    val(event.at.0),
                    val(event.provider.as_str()),
                    val(event.account.as_str()),
                    val(kind),
                    target.map(str::to_owned),
                    window,
                ],
            )
            .map_err(map_err)?;
        Ok(())
    }

    pub(super) fn events(
        &self,
        since: Timestamp,
        until: Timestamp,
    ) -> UsageResult<Vec<QuotaEvent>> {
        self.0
            .query(
                "SELECT occurred_at,provider,account,kind,target,window FROM quota_events \
                 WHERE occurred_at BETWEEN ? AND ? ORDER BY occurred_at,event_key",
                &[val(since.0), val(until.0)],
            )
            .map_err(map_err)?
            .into_iter()
            .map(parse_event)
            .collect()
    }

    pub(super) fn insights(&self, range: Range, now: Timestamp) -> UsageResult<Insights> {
        let (today, _, _) = local_time(now.0).ok_or("invalid report time")?;
        let since = range.days().map(|days| Day(today.0 - days + 1));
        let first = since.map_or(i64::MIN, |day| (day.0 - 2) * DAY);
        let rows = self
            .0
            .query(
                "SELECT computer,provider,session_key,second,model,input,cache_read,cache_write,\
                 output,reasoning,reported_micros FROM usage_records WHERE second BETWEEN ? AND ?",
                &[val(first), val(now.0)],
            )
            .map_err(map_err)?;
        let mut totals = UsageTotals::default();
        let mut by_day = BTreeMap::<Day, UsageTotals>::new();
        let mut by_day_provider = BTreeMap::<(Day, &'static str), UsageTotals>::new();
        let mut by_hour = BTreeMap::<Timestamp, UsageTotals>::new();
        let mut by_hour_of_day: [UsageTotals; 24] = Default::default();
        let mut by_model = BTreeMap::<(&'static str, String), UsageTotals>::new();
        let mut by_provider = BTreeMap::<&'static str, UsageTotals>::new();
        let mut by_computer = BTreeMap::<String, UsageTotals>::new();
        let mut sessions = BTreeSet::new();
        for row in rows {
            let Some((day, hour, hour_start)) = local_time(row.number(3).map_err(map_err)?) else {
                continue;
            };
            if since.is_some_and(|start| day < start) || day > today {
                continue;
            }
            let provider: Provider = row.required(1).map_err(map_err)?.parse().map_err(map_err)?;
            let model = row.required(4).map_err(map_err)?;
            let tokens = Tokens {
                input: row.number(5).map_err(map_err)?,
                cache_read: row.number(6).map_err(map_err)?,
                cache_write: row.number(7).map_err(map_err)?,
                output: row.number(8).map_err(map_err)?,
                reasoning: row.number(9).map_err(map_err)?,
            };
            let reported = row
                .optional(10, |r, i| r.number(i).map(MicroUsd))
                .map_err(map_err)?;
            let p = provider.as_str();
            let computer = row.required(0).map_err(map_err)?;
            if let Some(session) = row.text(2) {
                sessions.insert((p, session.to_owned()));
            }
            for bucket in [
                &mut totals,
                by_day.entry(day).or_default(),
                by_day_provider.entry((day, p)).or_default(),
                by_hour.entry(hour_start).or_default(),
                &mut by_hour_of_day[usize::from(hour)],
                by_model.entry((p, model.to_owned())).or_default(),
                by_provider.entry(p).or_default(),
                by_computer.entry(computer.to_owned()).or_default(),
            ] {
                bucket.add(tokens, reported)?;
            }
        }
        let mut active_days = 0;
        let mut longest_streak = 0;
        let mut current_streak = 0;
        let mut previous = None;
        let mut run = 0;
        for (&day, t) in &by_day {
            if t.tokens.processed() == 0 {
                continue;
            }
            active_days += 1;
            run = if previous == Some(Day(day.0 - 1)) {
                run + 1
            } else {
                1
            };
            longest_streak = longest_streak.max(run);
            previous = Some(day);
        }
        if previous.is_some_and(|day| day.0 >= today.0 - 1) {
            current_streak = run;
        }
        Ok(Insights {
            totals,
            busiest_day: peak(&by_day),
            busiest_hour: peak(&by_hour),
            by_day,
            by_day_provider,
            by_hour_of_day,
            by_model,
            by_provider,
            by_computer,
            active_days,
            sessions: sessions.len(),
            current_streak,
            longest_streak,
        })
    }

    pub(super) fn forecast(
        &mut self,
        now: Timestamp,
        days: i64,
        burn_hours: i64,
        members: &[QuotaKey],
    ) -> UsageResult<Forecast> {
        let span = days * DAY;
        let since = Timestamp(now.0.saturating_sub(span));
        let horizon = Timestamp(now.0.saturating_add(span));
        let burn_start = now.0.saturating_sub(burn_hours * 3600);
        let mut pools = BTreeMap::<(&'static str, String), (PoolForecast, u64, usize)>::new();
        let mut seen = BTreeSet::new();
        let mut history = Vec::new();
        for member in members {
            let wid = window_id(&member.window);
            let group = (member.provider.as_str(), wid.clone());
            if !seen.insert((group.clone(), member.account.as_str())) {
                continue;
            }
            let (pool, obs_rem, obs_cnt) = pools.entry(group).or_insert_with(|| {
                (
                    PoolForecast {
                        provider: member.provider,
                        window: member.window.clone(),
                        accounts: 0,
                        remaining: Some(0),
                        burn_per_hour: Some(0.0),
                        depletion: Depletion::Unknown,
                        next_reported_reset: None,
                    },
                    0,
                    0,
                )
            });
            let samples: Vec<QuotaSample> = self
                .0
                .query(
                    "SELECT observed_at,used,resets_at FROM quota_samples WHERE provider=?1 AND window=?2 \
                     AND account=?3 AND observed_at <= ?5 AND (observed_at > ?4 OR observed_at = (\
                       SELECT max(observed_at) FROM quota_samples WHERE provider=?1 AND window=?2 \
                       AND account=?3 AND observed_at <= ?4)) ORDER BY observed_at",
                    &[
                        val(member.provider.as_str()),
                        val(wid),
                        val(member.account.as_str()),
                        val(since.0),
                        val(now.0),
                    ],
                )
                .map_err(map_err)?
                .into_iter()
                .map(|row| -> UsageResult<QuotaSample> {
                    Ok(QuotaSample {
                        observed_at: Timestamp(row.number(0).map_err(map_err)?),
                        used_percent: row
                            .optional(1, |r, i| {
                                let n: u8 = r.number(i)?;
                                Percent::new(n).map_err(switcher_state::StateError::Invalid)
                            })
                            .map_err(map_err)?,
                        resets_at: row
                            .optional(2, |r, i| r.number(i).map(Timestamp))
                            .map_err(map_err)?,
                    })
                })
                .collect::<UsageResult<_>>()?;
            pool.accounts += 1;
            let sample = samples
                .last()
                .filter(|s| s.resets_at.is_none_or(|t| t > now));
            if let Some(used) = sample.and_then(|s| s.used_percent) {
                *obs_cnt += 1;
                *obs_rem += u64::from(100 - used.get());
            }
            if let Some(reset) = sample.and_then(|s| s.resets_at) {
                pool.next_reported_reset =
                    Some(pool.next_reported_reset.map_or(reset, |t| t.min(reset)));
            }
            let base = samples.partition_point(|s| s.observed_at.0 <= burn_start);
            pool.burn_per_hour = pool
                .burn_per_hour
                .zip(burn_rate(
                    &samples[base.saturating_sub(1)..],
                    burn_start,
                    burn_hours,
                ))
                .map(|(a, b)| a + b);
            history.push(QuotaHistory {
                key: member.clone(),
                samples: samples
                    .into_iter()
                    .filter(|s| s.observed_at >= since)
                    .collect(),
            });
        }
        let pools = pools
            .into_values()
            .map(|(mut pool, obs_rem, obs_cnt)| {
                pool.remaining = (pool.accounts == obs_cnt).then_some(obs_rem);
                if let Some((rem, rate)) =
                    pool.remaining.zip(pool.burn_per_hour.filter(|r| *r > 0.0))
                {
                    let secs = (rem as f64 / rate * 3600.0).ceil();
                    pool.depletion = if secs > span as f64 {
                        Depletion::BeyondHorizon
                    } else {
                        Depletion::At(Timestamp(now.0.saturating_add(secs as i64)))
                    };
                }
                pool
            })
            .collect();
        Ok(Forecast {
            horizon,
            pools,
            events: self.events(since, now)?,
            history,
        })
    }
}

fn peak<K: Copy + Ord>(buckets: &BTreeMap<K, UsageTotals>) -> Option<K> {
    buckets
        .iter()
        .filter(|(_, t)| t.tokens.processed() > 0)
        .max_by_key(|(k, t)| (t.tokens.processed(), Reverse(**k)))
        .map(|(&k, _)| k)
}

fn burn_rate(samples: &[QuotaSample], start: i64, hours: i64) -> Option<f64> {
    if samples.len() < 2 || samples.first()?.observed_at.0 > start {
        return None;
    }
    let mut consumed = 0.0;
    for pair in samples.windows(2) {
        let (before, after) = (&pair[0], &pair[1]);
        let (a, b) = (before.used_percent?.get(), after.used_percent?.get());
        if before.resets_at.is_some_and(|t| t <= after.observed_at) || b < a {
            return None;
        }
        let (begin, end) = (before.observed_at.0, after.observed_at.0);
        let share = end.saturating_sub(begin.max(start)) as f64 / end.saturating_sub(begin) as f64;
        consumed += f64::from(b - a) * share;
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

fn parse_event(row: Row) -> UsageResult<QuotaEvent> {
    let parse_win = |id: &str| -> UsageResult<WindowKind> {
        Ok(match id {
            "session" => WindowKind::Session,
            "weekly" => WindowKind::Weekly,
            "monthly" => WindowKind::Monthly,
            "fable" => WindowKind::Fable,
            _ => WindowKind::ModelSpecific(
                id.strip_prefix("model:")
                    .ok_or("unknown quota window")?
                    .to_owned(),
            ),
        })
    };
    let kind = match row.required(3).map_err(map_err)? {
        "switch" => QuotaEventKind::Switch {
            to: AccountId::new(row.required(4).map_err(map_err)?).map_err(map_err)?,
        },
        "limit" => QuotaEventKind::Limit {
            window: parse_win(row.required(5).map_err(map_err)?)?,
        },
        "reset" => QuotaEventKind::Reset {
            window: parse_win(row.required(5).map_err(map_err)?)?,
        },
        _ => return Err("unknown quota event".into()),
    };
    Ok(QuotaEvent {
        at: Timestamp(row.number(0).map_err(map_err)?),
        provider: row.required(1).map_err(map_err)?.parse().map_err(map_err)?,
        account: AccountId::new(row.required(2).map_err(map_err)?).map_err(map_err)?,
        kind,
    })
}

fn guards(file: &mut File, offset: u64) -> UsageResult<(String, String)> {
    let size = offset.min(GUARD_BYTES);
    let mut buf = vec![0; size as usize];
    file.seek(SeekFrom::Start(0)).map_err(map_err)?;
    file.read_exact(&mut buf).map_err(map_err)?;
    let head = digest(&[&buf]);
    file.seek(SeekFrom::Start(offset - size)).map_err(map_err)?;
    file.read_exact(&mut buf).map_err(map_err)?;
    Ok((head, digest(&[&buf])))
}

fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> UsageResult<(u64, bool)> {
    let mut length = 0;
    line.clear();
    loop {
        let buf = reader.fill_buf().map_err(map_err)?;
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
    saw_session_meta: bool,
    fork_anchor_ms: Option<i64>,
}

impl ScanState {
    fn to_json(&self) -> String {
        serde_json::json!({
            "model": self.model,
            "session": self.session,
            "saw_session_meta": self.saw_session_meta,
            "fork_anchor_ms": self.fork_anchor_ms,
        })
        .to_string()
    }

    fn from_json(s: &str) -> UsageResult<Self> {
        let v: serde_json::Value = serde_json::from_str(s).map_err(|_| "invalid parser state")?;
        Ok(Self {
            model: v["model"].as_str().map(String::from),
            session: v["session"].as_str().map(String::from),
            saw_session_meta: v["saw_session_meta"].as_bool().unwrap_or(false),
            fork_anchor_ms: v["fork_anchor_ms"].as_i64(),
        })
    }
}

struct Record {
    key: String,
    session: Option<String>,
    second: i64,
    model: String,
    tokens: Tokens,
    reported: Option<MicroUsd>,
}

impl Record {
    fn new(
        model: &str,
        second: i64,
        nanos: u32,
        tokens: Tokens,
        reported: Option<MicroUsd>,
        session: Option<&str>,
        identity: Option<&[&[u8]]>,
    ) -> Option<Self> {
        if (tokens.processed() == 0 && reported.is_none())
            || model.is_empty()
            || model.len() > 128
            || !model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:/<>[]@+".contains(&b))
        {
            return None;
        }
        let base_key = digest(&[
            &second.to_be_bytes(),
            &nanos.to_be_bytes(),
            model.as_bytes(),
            &tokens.input.to_be_bytes(),
            &tokens.cache_read.to_be_bytes(),
            &tokens.cache_write.to_be_bytes(),
            &tokens.output.to_be_bytes(),
            &tokens.reasoning.to_be_bytes(),
            &reported.map(|c| c.0).unwrap_or(-1).to_be_bytes(),
        ]);
        let key = match identity {
            Some(parts) => digest(parts),
            None => digest(&[session.unwrap_or("").as_bytes(), base_key.as_bytes()]),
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
    let mut zone = s.get(19..)?;
    let mut nanos = 0;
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
    let days = civil_day(y, m, d)?;
    Some((
        days * DAY + i64::from(h * 3600 + min * 60 + sec - offset),
        nanos,
    ))
}

fn non_empty(v: &serde_json::Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

fn u64_field(v: &serde_json::Value, key: &str) -> u64 {
    v[key].as_u64().unwrap_or(0)
}

fn parse_log_line(line: &[u8], provider: Provider, state: &mut ScanState) -> Vec<Record> {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else {
        return Vec::new();
    };
    match provider {
        Provider::Codex => parse_codex(&v, state).into_iter().collect(),
        Provider::Claude => parse_claude(&v).into_iter().collect(),
        Provider::Grok => parse_grok(&v).unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn codex_tokens(u: &serde_json::Value) -> Tokens {
    let input = u64_field(u, "input_tokens");
    let cached = u64_field(u, "cached_input_tokens");
    let cache_w = u64_field(u, "cache_write_input_tokens");
    let output = u64_field(u, "output_tokens");
    Tokens {
        input: input.saturating_sub(cached).saturating_sub(cache_w),
        cache_read: cached,
        cache_write: cache_w,
        output,
        reasoning: u64_field(u, "reasoning_output_tokens").min(output),
    }
}

fn parse_codex(v: &serde_json::Value, state: &mut ScanState) -> Option<Record> {
    let (sec, nanos) = iso_time(v["timestamp"].as_str()?)?;
    let ms = sec * 1000 + i64::from(nanos / 1_000_000);
    let payload = &v["payload"];
    match v["type"].as_str()? {
        "session_meta" if !state.saw_session_meta => {
            state.saw_session_meta = true;
            state.session = non_empty(&payload["id"])
                .or_else(|| non_empty(&payload["session_id"]))
                .map(|s| digest(&[s.as_bytes()]));
            let spawned =
                non_empty(&payload["source"]["subagent"]["thread_spawn"]["parent_thread_id"])
                    .is_some();
            if non_empty(&payload["forked_from_id"]).is_some() || spawned {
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
            let last = info.get("last_token_usage").filter(|x| x.is_object())?;
            if let Some(anchor) = state.fork_anchor_ms {
                if ms - anchor < 1000 {
                    state.fork_anchor_ms = Some(ms);
                    return None;
                }
                state.fork_anchor_ms = None;
            }
            let total = info.get("total_token_usage").filter(|x| x.is_object());
            let sig = total
                .filter(|t| u64_field(t, "total_tokens") != 0 || codex_tokens(t).processed() != 0)
                .map(|t| {
                    digest(&[
                        &u64_field(t, "input_tokens").to_be_bytes(),
                        &u64_field(t, "cached_input_tokens").to_be_bytes(),
                        &u64_field(t, "cache_write_input_tokens").to_be_bytes(),
                        &u64_field(t, "output_tokens").to_be_bytes(),
                        &u64_field(t, "reasoning_output_tokens").to_be_bytes(),
                        &u64_field(t, "total_tokens").to_be_bytes(),
                    ])
                });
            let id_parts = sig.as_ref().map(|s| [session.as_bytes(), s.as_bytes()]);
            Record::new(
                state.model.as_deref()?,
                sec,
                nanos,
                codex_tokens(last),
                None,
                Some(session),
                id_parts.as_ref().map(|p| p.as_slice()),
            )
        }
        _ => None,
    }
}

fn parse_claude(v: &serde_json::Value) -> Option<Record> {
    if v["type"] != "assistant" {
        return None;
    }
    let (sec, nanos) = iso_time(v["timestamp"].as_str()?)?;
    let msg = v.get("message").filter(|x| x.is_object())?;
    let usage = msg.get("usage").filter(|x| x.is_object())?;
    let session = non_empty(&v["sessionId"]).map(|s| digest(&[s.as_bytes()]));
    let cost = v["costUSD"]
        .as_f64()
        .filter(|n| *n >= 0.0)
        .and_then(MicroUsd::from_dollars);
    let tokens = Tokens {
        input: u64_field(usage, "input_tokens"),
        cache_read: u64_field(usage, "cache_read_input_tokens"),
        cache_write: u64_field(usage, "cache_creation_input_tokens"),
        output: u64_field(usage, "output_tokens"),
        reasoning: 0,
    };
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

fn grok_tokens(u: &serde_json::Value) -> Tokens {
    let input = u64_field(u, "inputTokens");
    let cached = u64_field(u, "cachedReadTokens");
    let cache_w = u64_field(u, "cacheCreationTokens");
    let output = u64_field(u, "outputTokens");
    Tokens {
        input: input.saturating_sub(cached).saturating_sub(cache_w),
        cache_read: cached,
        cache_write: cache_w,
        output,
        reasoning: u64_field(u, "reasoningTokens").min(output),
    }
}

fn parse_grok(v: &serde_json::Value) -> Option<Vec<Record>> {
    let params = v.get("params").filter(|x| x.is_object())?;
    let update = params.get("update").filter(|x| x.is_object())?;
    if update["sessionUpdate"] != "turn_completed" {
        return None;
    }
    let from_epoch = |val: f64, millis: bool| -> Option<(i64, u32)> {
        let s = if millis { val / 1000.0 } else { val };
        if !(0.0..253_402_300_800.0).contains(&s) {
            return None;
        }
        let base = s.trunc();
        let nanos = ((s - base) * 1_000_000_000.0).round() as u32;
        Some((
            base as i64 + i64::from(nanos / 1_000_000_000),
            nanos % 1_000_000_000,
        ))
    };
    let (sec, nanos) = params["_meta"]["agentTimestampMs"]
        .as_f64()
        .filter(|t| *t > 0.0)
        .and_then(|t| from_epoch(t, true))
        .or_else(|| {
            v["timestamp"]
                .as_f64()
                .filter(|t| *t > 0.0)
                .and_then(|t| from_epoch(t, t >= 1e12))
        })?;
    let session = non_empty(&params["sessionId"]).map(|s| digest(&[s.as_bytes()]));
    let prompt_id = non_empty(&update["prompt_id"]);
    let usage = update.get("usage").filter(|x| x.is_object())?;
    let to_micros = |ticks: u64| MicroUsd(((u128::from(ticks) + 5000) / 10_000) as i64);
    let make = |model: &str, tokens: Tokens, cost| {
        let id_parts = prompt_id
            .zip(session.as_deref())
            .map(|(p, s)| [s.as_bytes(), p.as_bytes(), model.as_bytes()]);
        Record::new(
            model,
            sec,
            nanos,
            tokens,
            cost,
            session.as_deref(),
            id_parts.as_ref().map(|p| p.as_slice()),
        )
    };
    let Some(models) = usage["modelUsage"].as_object().filter(|m| !m.is_empty()) else {
        return Some(
            make(
                "grok",
                grok_tokens(usage),
                usage["costUsdTicks"].as_u64().map(to_micros),
            )
            .into_iter()
            .collect(),
        );
    };
    let explicit: u64 = models.values().fold(0, |s, t| {
        s.saturating_add(t["costUsdTicks"].as_u64().unwrap_or(0))
    });
    let missing_weight: u128 = models
        .values()
        .filter(|t| t["costUsdTicks"].as_u64().is_none())
        .map(|t| u128::from(u64_field(t, "inputTokens")) + u128::from(u64_field(t, "outputTokens")))
        .sum();
    let pool = usage["costUsdTicks"]
        .as_u64()
        .filter(|&ticks| ticks >= explicit)
        .map(to_micros)
        .map(|cost| {
            i128::from(cost.0)
                - models
                    .values()
                    .filter_map(|t| t["costUsdTicks"].as_u64())
                    .map(|ticks| i128::from(to_micros(ticks).0))
                    .sum::<i128>()
        })
        .filter(|&rem| rem >= 0);
    let (mut weight, mut allocated) = (0u128, 0u128);
    Some(
        models
            .iter()
            .filter_map(|(model, t)| {
                let cost = t["costUsdTicks"].as_u64().map(to_micros).or_else(|| {
                    let pool = pool?;
                    if missing_weight == 0 {
                        return None;
                    }
                    weight += u128::from(u64_field(t, "inputTokens"))
                        + u128::from(u64_field(t, "outputTokens"));
                    let next = (pool as u128).checked_mul(weight)? / missing_weight;
                    let share = MicroUsd((next - allocated) as i64);
                    allocated = next;
                    Some(share)
                });
                make(model, grok_tokens(t), cost)
            })
            .collect(),
    )
}
