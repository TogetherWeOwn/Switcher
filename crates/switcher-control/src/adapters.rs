//! Pure env-patch rules, usage parsers, and OpenCode Go key staging for Claude,
//! Antigravity, Grok, OpenCode Go, Gemini, and Copilot.
use crate::{local_file, Error, Result};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use switcher_core::launch::EnvPatch;
use switcher_core::{
    AccountId, Observation, Percent, Provider, Timestamp, UsageWindow, WindowKind,
};

const XDG_DIRS: [(&str, &str); 4] = [
    ("XDG_CONFIG_HOME", "config"),
    ("XDG_DATA_HOME", "data"),
    ("XDG_STATE_HOME", "state"),
    ("XDG_CACHE_HOME", "cache"),
];

pub(crate) const CLAUDE_CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";
pub(crate) const OPENCODE_PROVIDER_ID: &str = "opencode-go";
const GEMINI_CONSUMER_CUTOFF: Timestamp = Timestamp(1_781_740_800); // 2026-06-18 UTC

// --- Environment patches ---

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
    for key in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    ] {
        env.unset(key);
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
    let (home_var, clear): (Option<&str>, &[&str]) = match p {
        Provider::Grok => (Some("GROK_HOME"), &["GROK_API_KEY", "XAI_API_KEY"]),
        Provider::OpenCode => (
            None,
            &[
                "OPENCODE_AUTH_CONTENT",
                "OPENCODE_GO_API_KEY",
                "OPENCODE_CONFIG",
                "OPENCODE_CONFIG_DIR",
                "OPENCODE_CONFIG_CONTENT",
                "OPENCODE_TEST_HOME",
            ],
        ),
        Provider::Gemini => (Some("GEMINI_CLI_HOME"), &[]),
        Provider::Copilot => (
            Some("COPILOT_HOME"),
            &["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"],
        ),
        _ => (None, &[]),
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
    for key in clear {
        env.unset(*key);
    }
    env
}

// --- Claude ---

#[derive(Debug, Default)]
pub(crate) struct ClaudeAuthStatus {
    pub logged_in: Option<bool>,
    pub account_id: Option<String>,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub config_directory: Option<PathBuf>,
}

pub(crate) fn parse_claude_auth(bytes: &[u8]) -> io::Result<ClaudeAuthStatus> {
    let v = serde_json::from_slice::<Value>(bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid Claude output"))?;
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
    let v = serde_json::from_slice::<Value>(bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid Claude output"))?;
    let limits = v.get("rate_limits").unwrap_or(&v);
    let win = |key: &str, kind| {
        let w = &limits[key];
        let pct = w["used_percentage"].as_f64()?;
        if !(0.0..=100.0).contains(&pct) {
            return None;
        }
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

// --- Antigravity ---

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
        if v["loggedIn"] == false
            || v["signedIn"] == false
            || v["authenticated"] == false
            || v["logged_in"] == false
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
    if lower.starts_with("not logged in")
        || lower.starts_with("not signed in")
        || lower.starts_with("signed out")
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
            let email = raw[prefix.len()..]
                .split_whitespace()
                .next()
                .ok_or_else(invalid_agy)?;
            if email.contains('@') {
                return account(email);
            }
        }
    }
    Err(invalid_agy())
}

#[derive(Clone, Debug)]
pub(crate) struct AgyQuota {
    pub used_percent: Percent,
    pub resets_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct AgyGroup {
    pub five_hour: Observation<AgyQuota>,
    pub weekly: Observation<AgyQuota>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct AgyUsage {
    pub gemini: AgyGroup,
    pub claude_gpt: AgyGroup,
    pub other: BTreeMap<String, Observation<AgyQuota>>,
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
        let data = if let Some(cmd) = root.get("command") {
            if cmd["name"] != "usage" || !cmd["data"].is_object() {
                return Err(invalid_agy());
            }
            &cmd["data"]
        } else {
            &root
        };
        let mut usage = Self::default();
        let mut add = |group: &str, id: &str, bucket: &Value| {
            let Some(value) = parse_agy_quota(bucket, at) else {
                return;
            };
            let obs = Observation::Current {
                value,
                observed_at: at,
            };
            let name = group.to_ascii_lowercase();
            let key = id.to_ascii_lowercase();
            let family = if name.is_empty() { &key } else { &name };
            let window = bucket["window"]
                .as_str()
                .unwrap_or_else(|| key.rsplit('-').next().unwrap_or_default());
            let known = if family.starts_with("gemini") {
                Some(&mut usage.gemini)
            } else if ["claude", "gpt", "3p", "third", "c/g"]
                .iter()
                .any(|p| family.starts_with(p))
            {
                Some(&mut usage.claude_gpt)
            } else {
                None
            };
            match (known, window) {
                (Some(g), "5h" | "five_hour") => g.five_hour = obs,
                (Some(g), "weekly" | "seven_day") => g.weekly = obs,
                _ if other_models && !id.is_empty() && !id.chars().any(char::is_control) => {
                    usage.other.insert(id.into(), obs);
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
        let fmt_w = |w: &Observation<AgyQuota>| match w.parts() {
            Some((q, _)) => format!("{}%", 100 - q.used_percent.get()),
            None => "Unknown".into(),
        };
        let mut fields = Vec::new();
        for (name, g) in [("Gemini", &self.gemini), ("Claude/GPT", &self.claude_gpt)] {
            fields.push(format!(
                "{name} 5h {} weekly {}",
                fmt_w(&g.five_hour),
                fmt_w(&g.weekly)
            ));
        }
        for (id, w) in &self.other {
            fields.push(format!("{id} {}", fmt_w(w)));
        }
        format!("Remaining | {}", fields.join(" | "))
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
        let rem = frac.as_f64()?;
        if !(0.0..=1.0).contains(&rem) {
            return None;
        }
        let rounded = ((1.0 - rem) * 100.0).round() as u8;
        if rem > 0.0 {
            rounded.min(99)
        } else {
            100
        }
    } else {
        let pct = bucket["used_percent"].as_f64()?;
        if !(0.0..=100.0).contains(&pct) {
            return None;
        }
        pct as u8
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
    Some(AgyQuota {
        used_percent: Percent::new(used).ok()?,
        resets_at,
    })
}

pub fn antigravity_statusline(
    input: &[u8],
    at: Timestamp,
    other_models: bool,
) -> io::Result<String> {
    Ok(AgyUsage::parse(input, at, other_models)?.status_line())
}

// --- Grok, OpenCode Go, Gemini, Copilot pure parsers + OpenCode key store ---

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

#[derive(Clone, Copy, Default)]
struct QuotaMeter {
    used_percent: Option<Percent>,
    resets_at: Option<Timestamp>,
}

impl QuotaMeter {
    fn window(self, kind: WindowKind) -> Option<UsageWindow> {
        Some(UsageWindow {
            kind,
            used_percent: self.used_percent?,
            resets_at: self.resets_at,
        })
    }

    fn parse(v: &Value) -> Result<Self> {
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
        Ok(Self {
            used_percent: used.or(rem_used),
            resets_at,
        })
    }
}

pub(crate) fn parse_provider_usage(
    p: Provider,
    bytes: &[u8],
    at: Timestamp,
) -> Result<(Option<String>, Vec<UsageWindow>)> {
    let root: Value = serde_json::from_slice(bytes).map_err(|_| bad_report("JSON"))?;
    let fields = obj(&root, "usage")?;
    let account = opt_text(fields, "account")?;
    let windows = match p {
        Provider::Grok => {
            let opt_ts = |k| -> Result<Option<Timestamp>> {
                match fields.get(k) {
                    None | Some(Value::Null) => Ok(None),
                    Some(v) => Ok(Some(Timestamp(v.as_i64().ok_or_else(|| bad_report(k))?))),
                }
            };
            let start = opt_ts("period_starts_at")?;
            let end = opt_ts("period_ends_at")?;
            if matches!(start.zip(end), Some((s, e)) if s >= e) {
                return Err(bad_report("period_ends_at"));
            }
            let mut meter = QuotaMeter::parse(&root)?;
            if matches!(meter.resets_at.zip(end), Some((r, e)) if r != e) {
                return Err(bad_report("resets_at"));
            }
            meter.resets_at = meter.resets_at.or(end);
            meter.window(WindowKind::Monthly).into_iter().collect()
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
            let mut out = Vec::new();
            if let Some(wins) = fields.get("windows").filter(|v| !v.is_null()) {
                for (name, meter) in obj(wins, "windows")? {
                    let kind = match name.as_str() {
                        "Go Session" => WindowKind::Session,
                        "Go Weekly" => WindowKind::Weekly,
                        "Go Monthly" => WindowKind::Monthly,
                        _ => continue,
                    };
                    if !meter.is_null() {
                        if let Some(w) = QuotaMeter::parse(meter)?.window(kind) {
                            out.push(w);
                        }
                    }
                }
            }
            out
        }
        Provider::Gemini => {
            if let Some(label) = opt_text(fields, "entitlement")? {
                let consumer = matches!(
                    label.as_str(),
                    "Consumer Individual" | "Google AI Pro" | "Google AI Ultra"
                );
                let valid =
                    consumer || matches!(label.as_str(), "Standard" | "Enterprise" | "API Key");
                if !valid {
                    return Err(bad_report("entitlement"));
                }
                if consumer && at >= GEMINI_CONSUMER_CUTOFF {
                    return Err(Error::new(
                        409,
                        "Gemini consumer sign-in is blocked for this tier",
                    ));
                }
            }
            let mut out = Vec::new();
            if let Some(groups) = fields.get("groups").filter(|v| !v.is_null()) {
                for (name, group) in obj(groups, "groups")? {
                    if name.trim().is_empty() {
                        return Err(bad_report("group name"));
                    }
                    if let Some(w) =
                        QuotaMeter::parse(group)?.window(WindowKind::ModelSpecific(name.clone()))
                    {
                        out.push(w);
                    }
                }
            }
            out
        }
        Provider::Copilot => {
            let mut out = Vec::new();
            if opt_text(fields, "billing_route")?.as_deref() == Some("subscription") {
                if let Some(sub) = fields.get("subscription").filter(|v| !v.is_null()) {
                    let sub = obj(sub, "subscription")?;
                    for name in ["Chat", "Completions", "Premium Requests"] {
                        if let Some(v) = sub.get(name).filter(|v| !v.is_null()) {
                            if let Some(w) =
                                QuotaMeter::parse(v)?.window(WindowKind::ModelSpecific(name.into()))
                            {
                                out.push(w);
                            }
                        }
                    }
                }
            }
            out
        }
        _ => Vec::new(),
    };
    Ok((account, windows))
}

pub(crate) fn enroll_opencode_key(root: &Path, id: &AccountId, key: &str) -> Result<String> {
    const MAX_KEY_BYTES: usize = 4096;
    let trimmed = key.trim();
    if key.len() > MAX_KEY_BYTES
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
    let lock = File::open(&dir)?;
    lock.lock()?;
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
    let staged = local_file::StagedFile::write(&dir, &bytes, 0o600)?;
    staged.replace(&path)?;
    Ok(format!("harness:opencode:{}", id.as_str()))
}
