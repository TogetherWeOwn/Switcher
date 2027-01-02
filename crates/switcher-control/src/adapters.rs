use crate::{Error, Result};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use switcher_core::fs_util::{FileLock, StagedFile};
use switcher_core::launch::EnvPatch;
use switcher_core::{AccountId, Percent, Provider, Timestamp, UsageWindow, WindowKind};

const XDG_DIRS: [(&str, &str); 4] = [
    ("XDG_CONFIG_HOME", "config"),
    ("XDG_DATA_HOME", "data"),
    ("XDG_STATE_HOME", "state"),
    ("XDG_CACHE_HOME", "cache"),
];

const fn utc_date_timestamp(year: i64, month: i64, day: i64) -> Timestamp {
    let adjusted_year = year - if month <= 2 { 1 } else { 0 };
    let era = adjusted_year.div_euclid(400);
    let year_of_era = adjusted_year - era * 400;
    let month_index = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days_since_epoch = era * 146_097 + day_of_era - 719_468;
    Timestamp(days_since_epoch * 86_400)
}

pub(crate) const CLAUDE_CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";
pub(crate) const OPENCODE_PROVIDER_ID: &str = "opencode-go";
const GEMINI_CONSUMER_CUTOFF: Timestamp = utc_date_timestamp(2026, 6, 18);

pub(crate) fn claude_env_patch(
    home: &Path,
    caller: Option<&OsStr>,
) -> std::result::Result<EnvPatch, String> {
    if !home.is_absolute() {
        return Err("expected absolute Claude config directory".into());
    }
    if caller.is_some_and(|p| Path::new(p) != home) {
        return Err("conflicting caller CLAUDE_CONFIG_DIR".into());
    }
    if std::env::var_os("CLAUDE_SECURESTORAGE_CONFIG_DIR").is_some_and(|p| Path::new(&p) != home) {
        return Err("split Claude credential storage".into());
    }
    let mut env = EnvPatch::default();
    env.set(CLAUDE_CONFIG_DIR, home);
    for key in Provider::Claude.spec().auth_env_overrides {
        env.unset(*key);
    }
    Ok(env)
}

pub(crate) fn agy_env_patch(home: &Path, args: &[OsString]) -> EnvPatch {
    let mut env = EnvPatch::default();
    let explicit = args.iter().take_while(|a| *a != "--").any(|a| {
        matches!(
            a.as_encoded_bytes().split(|b| *b == b'=').next(),
            Some(b"--gemini-dir" | b"--app-data-dir")
        )
    });
    if !explicit {
        env.set("HOME", home);
        env.set("GEMINI_HOME", home.join(".gemini"));
    }
    env
}

pub(crate) fn provider_env_patch(p: Provider, home: &Path) -> EnvPatch {
    let home_var: Option<&str> = match p {
        Provider::Grok => Some("GROK_HOME"),
        Provider::Gemini => Some("GEMINI_CLI_HOME"),
        Provider::Copilot => Some("COPILOT_HOME"),
        _ => None,
    };
    let mut env = EnvPatch::default();
    if let Some(key) = home_var {
        env.set(key, home);
    }
    for (key, name) in XDG_DIRS {
        env.set(key, home.join(name));
    }
    if p == Provider::OpenCode && home.ends_with(".local/share/opencode") {
        env.set("XDG_DATA_HOME", home.parent().unwrap());
    }
    for key in p.spec().auth_env_overrides {
        env.unset(*key);
    }
    env
}

#[derive(Debug, Default)]
pub(crate) struct ClaudeAuthStatus {
    pub logged_in: Option<bool>,
    pub account_id: Option<String>,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub config_directory: Option<PathBuf>,
}

fn parse_obj(bytes: &[u8], msg: &str) -> io::Result<Value> {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, msg))
}

pub(crate) fn parse_claude_auth(bytes: &[u8]) -> io::Result<ClaudeAuthStatus> {
    let v = parse_obj(bytes, "invalid Claude output")?;
    let field = |k: &str| {
        v[k].as_str()
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
    };
    Ok(ClaudeAuthStatus {
        logged_in: v["loggedIn"].as_bool(),
        account_id: field("accountId"),
        email: field("email"),
        plan: field("plan").or_else(|| field("subscriptionType")),
        config_directory: field("configDirectory").map(PathBuf::from),
    })
}

pub(crate) fn parse_claude_windows(bytes: &[u8]) -> io::Result<Vec<UsageWindow>> {
    let v = parse_obj(bytes, "invalid Claude output")?;
    let limits = v.get("rate_limits").unwrap_or(&v);
    let win = |key: &str, kind| {
        let w = &limits[key];
        let pct = w["used_percentage"]
            .as_f64()
            .filter(|p| (0.0..=100.0).contains(p))?;
        Some(UsageWindow {
            kind,
            used_percent: Percent::new(pct as u8).ok()?,
            resets_at: w["resets_at"].as_i64().map(Timestamp),
        })
    };
    Ok([
        win("five_hour", WindowKind::Session),
        win("seven_day", WindowKind::Weekly),
        win("fable", WindowKind::Fable).or_else(|| win("seven_day_fable", WindowKind::Fable)),
    ]
    .into_iter()
    .flatten()
    .collect())
}

fn invalid_agy() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid Antigravity observation",
    )
}

pub(crate) fn parse_agy_login(bytes: &[u8]) -> io::Result<Option<AccountId>> {
    let raw = std::str::from_utf8(bytes)
        .map_err(|_| invalid_agy())?
        .trim();
    let account = |s: &str| {
        AccountId::new(s.trim())
            .map(Some)
            .map_err(|_| invalid_agy())
    };
    if raw.starts_with('{') {
        let v: Value = serde_json::from_slice(bytes).map_err(|_| invalid_agy())?;
        if ["loggedIn", "signedIn", "authenticated", "logged_in"]
            .iter()
            .any(|k| v[*k] == false)
        {
            return Ok(None);
        }
        return account(
            v["email"]
                .as_str()
                .or_else(|| v["accountId"].as_str())
                .ok_or_else(invalid_agy)?,
        );
    }
    let lower = raw.to_ascii_lowercase();
    if ["not logged in", "not signed in", "signed out"]
        .iter()
        .any(|p| lower.starts_with(p))
    {
        return Ok(None);
    }
    for prefix in [
        "logged in as ",
        "logged in as: ",
        "signed in as ",
        "signed in as: ",
        "authenticated as ",
        "email: ",
    ] {
        if lower.starts_with(prefix) {
            if let Some(email) = raw[prefix.len()..]
                .split_whitespace()
                .next()
                .filter(|s| s.contains('@'))
            {
                return account(email);
            }
        }
    }
    Err(invalid_agy())
}

type AgyQuota = (Percent, Option<Timestamp>);

const AGY_SLOTS: [&str; 4] = [
    "Gemini 5h",
    "Gemini weekly",
    "Claude/GPT 5h",
    "Claude/GPT weekly",
];

#[derive(Default)]
pub(crate) struct AgyUsage {
    fixed: [Option<AgyQuota>; 4],
    other: BTreeMap<String, AgyQuota>,
}

impl AgyUsage {
    pub(crate) fn parse(bytes: &[u8], at: Timestamp, other_models: bool) -> io::Result<Self> {
        let root: Value = serde_json::from_slice(bytes).map_err(|_| invalid_agy())?;
        if !root.is_object()
            || root.get("status").is_some_and(|s| s != "SUCCESS")
            || root["product"]
                .as_str()
                .is_some_and(|s| !s.eq_ignore_ascii_case("antigravity"))
        {
            return Err(invalid_agy());
        }
        let data = match root.get("command") {
            Some(cmd) if cmd["name"] == "usage" && cmd["data"].is_object() => &cmd["data"],
            Some(_) => return Err(invalid_agy()),
            None => &root,
        };
        let mut usage = Self::default();
        let mut add = |group: &str, id: &str, bucket: &Value| {
            let Some(q) = parse_agy_quota(bucket, at) else {
                return;
            };
            let (name, key) = (group.to_ascii_lowercase(), id.to_ascii_lowercase());
            let family = if name.is_empty() { &key } else { &name };
            let window = bucket["window"]
                .as_str()
                .unwrap_or_else(|| key.rsplit('-').next().unwrap_or_default());
            let base = if family.starts_with("gemini") {
                Some(0)
            } else if ["claude", "gpt", "3p", "third", "c/g"]
                .iter()
                .any(|p| family.starts_with(p))
            {
                Some(2)
            } else {
                None
            };
            match (base, window) {
                (Some(b), "5h" | "five_hour") => usage.fixed[b] = Some(q),
                (Some(b), "weekly" | "seven_day") => usage.fixed[b + 1] = Some(q),
                _ if other_models && !id.is_empty() && !id.chars().any(char::is_control) => {
                    usage.other.insert(id.into(), q);
                }
                _ => (),
            }
        };
        if let Some(groups) = data.get("groups") {
            for group in groups.as_array().ok_or_else(invalid_agy)? {
                let name = group["name"]
                    .as_str()
                    .or_else(|| group["displayName"].as_str())
                    .unwrap_or_default();
                if let Some(buckets) = group.get("buckets") {
                    for b in buckets.as_array().ok_or_else(invalid_agy)? {
                        let id = b["id"]
                            .as_str()
                            .or_else(|| b["bucketId"].as_str())
                            .unwrap_or_default();
                        add(name, id, b);
                    }
                }
            }
        } else if let Some(map) = data.get("quota") {
            for (id, bucket) in map.as_object().ok_or_else(invalid_agy)? {
                add("", id, bucket);
            }
        }
        Ok(usage)
    }

    pub(crate) fn status_line(&self) -> String {
        let fmt_w = |w: Option<AgyQuota>| {
            w.map_or_else(|| "Unknown".into(), |(u, _)| format!("{}%", 100 - u.get()))
        };
        let mut fields = vec![
            format!(
                "Gemini 5h {} weekly {}",
                fmt_w(self.fixed[0]),
                fmt_w(self.fixed[1])
            ),
            format!(
                "Claude/GPT 5h {} weekly {}",
                fmt_w(self.fixed[2]),
                fmt_w(self.fixed[3])
            ),
        ];
        for (id, &w) in &self.other {
            fields.push(format!("{id} {}", fmt_w(Some(w))));
        }
        format!("Remaining | {}", fields.join(" | "))
    }

    pub(crate) fn into_windows(self) -> Vec<UsageWindow> {
        let mut out = Vec::new();
        for (name, slot) in AGY_SLOTS.into_iter().zip(self.fixed) {
            if let Some((used_percent, resets_at)) = slot {
                out.push(UsageWindow {
                    kind: WindowKind::ModelSpecific(name.into()),
                    used_percent,
                    resets_at,
                });
            }
        }
        for (name, (used_percent, resets_at)) in self.other {
            out.push(UsageWindow {
                kind: WindowKind::ModelSpecific(name),
                used_percent,
                resets_at,
            });
        }
        out
    }
}

fn parse_agy_quota(bucket: &Value, at: Timestamp) -> Option<AgyQuota> {
    if bucket["disabled"] == true {
        return None;
    }
    let used = if let Some(frac) = bucket
        .get("remaining_fraction")
        .or_else(|| bucket.get("remainingFraction"))
    {
        let rem = frac.as_f64().filter(|r| (0.0..=1.0).contains(r))?;
        let rounded = ((1.0 - rem) * 100.0).round() as u8;
        if rem > 0.0 {
            rounded.min(99)
        } else {
            100
        }
    } else {
        bucket["used_percent"]
            .as_f64()
            .filter(|p| (0.0..=100.0).contains(p))? as u8
    };
    let resets_at = bucket["resets_at"]
        .as_i64()
        .filter(|n| *n > 0)
        .or_else(|| {
            bucket["reset_in_seconds"]
                .as_i64()
                .filter(|n| *n > 0)
                .and_then(|n| at.0.checked_add(n))
        })
        .map(Timestamp);
    Some((Percent::new(used).ok()?, resets_at))
}

pub fn antigravity_statusline(
    input: &[u8],
    at: Timestamp,
    other_models: bool,
) -> io::Result<String> {
    Ok(AgyUsage::parse(input, at, other_models)?.status_line())
}

fn bad_report(field: &'static str) -> Error {
    Error::new(409, format!("invalid harness report field {field}"))
}

fn obj<'a>(v: &'a Value, field: &'static str) -> Result<&'a Map<String, Value>> {
    v.as_object().ok_or_else(|| bad_report(field))
}

fn opt_text(fields: &Map<String, Value>, name: &'static str) -> Result<Option<String>> {
    match fields.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|s| Some(s.to_owned()))
            .ok_or_else(|| bad_report(name)),
    }
}

fn parse_meter(v: &Value) -> Result<(Option<Percent>, Option<Timestamp>)> {
    let f = obj(v, "meter")?;
    let pct = |name| -> Result<Option<Percent>> {
        match f.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(x) => x
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .and_then(|p| Percent::new(p).ok())
                .map(Some)
                .ok_or_else(|| bad_report(name)),
        }
    };
    let used = pct("used_percent")?;
    let rem_used = pct("remaining_percent")?.map(|p| Percent::new(100 - p.get()).unwrap());
    if used.zip(rem_used).is_some_and(|(a, b)| a != b) {
        return Err(bad_report("used_percent"));
    }
    let resets_at = match f.get("resets_at") {
        None | Some(Value::Null) => None,
        Some(x) => Some(Timestamp(
            x.as_i64().ok_or_else(|| bad_report("resets_at"))?,
        )),
    };
    Ok((used.or(rem_used), resets_at))
}

fn push_meter(out: &mut Vec<UsageWindow>, v: &Value, kind: WindowKind) -> Result<()> {
    if !v.is_null() {
        let (used, resets_at) = parse_meter(v)?;
        if let Some(used_percent) = used {
            out.push(UsageWindow {
                kind,
                used_percent,
                resets_at,
            });
        }
    }
    Ok(())
}

pub(crate) fn parse_provider_usage(
    p: Provider,
    bytes: &[u8],
    at: Timestamp,
) -> Result<(Option<String>, Vec<UsageWindow>)> {
    let root: Value = serde_json::from_slice(bytes).map_err(|_| bad_report("JSON"))?;
    let fields = obj(&root, "usage")?;
    let account = opt_text(fields, "account")?;
    let mut out = Vec::new();
    match p {
        Provider::Grok => {
            let opt_ts = |k| -> Result<Option<Timestamp>> {
                match fields.get(k) {
                    None | Some(Value::Null) => Ok(None),
                    Some(v) => Ok(Some(Timestamp(v.as_i64().ok_or_else(|| bad_report(k))?))),
                }
            };
            let (start, end) = (opt_ts("period_starts_at")?, opt_ts("period_ends_at")?);
            if matches!(start.zip(end), Some((s, e)) if s >= e) {
                return Err(bad_report("period_ends_at"));
            }
            let (used, resets_at) = parse_meter(&root)?;
            if matches!(resets_at.zip(end), Some((r, e)) if r != e) {
                return Err(bad_report("resets_at"));
            }
            if let Some(used_percent) = used {
                out.push(UsageWindow {
                    kind: WindowKind::Monthly,
                    used_percent,
                    resets_at: resets_at.or(end),
                });
            }
        }
        Provider::OpenCode => {
            if opt_text(fields, "product")?.as_deref() != Some("OpenCode Go")
                || opt_text(fields, "provider_id")?.is_some_and(|id| id != OPENCODE_PROVIDER_ID)
            {
                return Err(Error::new(
                    409,
                    "official harness did not report OpenCode Go",
                ));
            }
            if let Some(wins) = fields.get("windows").filter(|v| !v.is_null()) {
                for (name, meter) in obj(wins, "windows")? {
                    let kind = match name.as_str() {
                        "Go Session" => WindowKind::Session,
                        "Go Weekly" => WindowKind::Weekly,
                        "Go Monthly" => WindowKind::Monthly,
                        _ => continue,
                    };
                    push_meter(&mut out, meter, kind)?;
                }
            }
        }
        Provider::Gemini => {
            if let Some(label) = opt_text(fields, "entitlement")? {
                let consumer = matches!(
                    label.as_str(),
                    "Consumer Individual" | "Google AI Pro" | "Google AI Ultra"
                );
                if !consumer && !matches!(label.as_str(), "Standard" | "Enterprise" | "API Key") {
                    return Err(bad_report("entitlement"));
                }
                if consumer && at >= GEMINI_CONSUMER_CUTOFF {
                    return Err(Error::new(
                        409,
                        "Gemini consumer sign-in is blocked for this tier",
                    ));
                }
            }
            if let Some(groups) = fields.get("groups").filter(|v| !v.is_null()) {
                for (name, group) in obj(groups, "groups")? {
                    if name.trim().is_empty() {
                        return Err(bad_report("group name"));
                    }
                    push_meter(&mut out, group, WindowKind::ModelSpecific(name.clone()))?;
                }
            }
        }
        Provider::Copilot
            if opt_text(fields, "billing_route")?.as_deref() == Some("subscription") =>
        {
            if let Some(sub) = fields.get("subscription").filter(|v| !v.is_null()) {
                let sub = obj(sub, "subscription")?;
                for name in ["Chat", "Completions", "Premium Requests"] {
                    if let Some(v) = sub.get(name) {
                        push_meter(&mut out, v, WindowKind::ModelSpecific(name.into()))?;
                    }
                }
            }
        }
        _ => (),
    }
    Ok((account, out))
}

pub(crate) fn enroll_opencode_key(root: &Path, id: &AccountId, key: &str) -> Result<String> {
    let trimmed = key.trim();
    if key.len() > 4096
        || trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::new(400, "invalid OpenCode Go key"));
    }
    let mut comps = Path::new(id.as_str()).components();
    if !matches!(comps.next(), Some(Component::Normal(n)) if n == id.as_str())
        || comps.next().is_some()
        || !root.is_absolute()
    {
        return Err(Error::new(409, "cannot create private OpenCode profile"));
    }
    let provider_root = root.canonicalize()?.join("opencode");
    let home = provider_root.join(id.as_str());
    let ensure_priv = |dir: &Path| -> Result<()> {
        match DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        let m = dir.symlink_metadata()?;
        if !m.is_dir() || m.permissions().mode() & 0o077 != 0 {
            return Err(Error::new(409, "unsafe harness profile directory"));
        }
        Ok(())
    };
    ensure_priv(&provider_root)?;
    ensure_priv(&home)?;
    for (_, sub) in XDG_DIRS {
        ensure_priv(&home.join(sub))?;
    }
    let dir = home.join("data/opencode");
    ensure_priv(&dir)?;
    let _lock = FileLock::lock_exclusive_dir(&dir)?;
    let path = dir.join("auth.json");
    let mut auth = match path.symlink_metadata() {
        Ok(m) if m.is_file() => serde_json::from_slice::<Value>(&fs::read(&path)?)?
            .as_object()
            .cloned()
            .ok_or_else(|| Error::new(409, "invalid OpenCode auth store"))?,
        Ok(_) => return Err(Error::new(409, "unsafe harness profile directory")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(e.into()),
    };
    auth.insert(
        OPENCODE_PROVIDER_ID.into(),
        json!({"type": "api", "key": trimmed}),
    );
    let mut bytes = serde_json::to_vec(&auth)?;
    bytes.push(b'\n');
    StagedFile::write(&dir, &bytes, 0o600)?.replace(&path)?;
    Ok(format!("harness:opencode:{}", id.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_consumer_cutoff_matches_june_18_2026_utc() {
        assert_eq!(GEMINI_CONSUMER_CUTOFF, Timestamp(1_781_740_800));
    }
}
