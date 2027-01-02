//! Official Codex app-server JSON-RPC client, profile env patch, and TOML setup.
use crate::{Error, Result};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::ops::Range;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use switcher_core::launch::EnvPatch;
use switcher_core::{AccountId, Percent, PlanTier, Timestamp, UsageWindow, WindowKind};

const MAX_FRAME: u64 = 1024 * 1024;
const RESET_JOURNAL: &str = ".switcher-resets.json";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ObservedAccount {
    pub id: Option<String>,
    pub plan: PlanTier,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RateLimitBucket {
    pub limit_id: String,
    pub primary: Option<UsageWindow>,
    pub secondary: Option<UsageWindow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResetCredit {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub expires_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ResetCreditState {
    pub available_count: Option<u64>,
    pub credits: Option<Vec<ResetCredit>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RateLimits {
    pub account_id: Option<String>,
    pub plan: Option<PlanTier>,
    pub buckets: Option<Vec<RateLimitBucket>>,
    pub resets: ResetCreditState,
}

impl RateLimits {
    pub(crate) fn windows(&self) -> impl Iterator<Item = &UsageWindow> {
        self.buckets
            .iter()
            .flatten()
            .flat_map(|b| b.primary.iter().chain(&b.secondary))
    }

    fn parse(v: &Value) -> std::result::Result<Self, CodexError> {
        if !v.is_object() {
            return Err(CodexError::Protocol);
        }
        let mut buckets = None;
        let mut label = None;
        if let Some(map) = v["rateLimitsByLimitId"].as_object() {
            buckets = Some(
                map.iter()
                    .map(|(id, b)| parse_bucket(b, id))
                    .collect::<std::result::Result<Vec<_>, _>>()?,
            );
            label = v["rateLimitsByLimitId"]["codex"]["planType"].as_str();
        }
        let single = &v["rateLimits"];
        if !single.is_null() {
            let id = single["limitId"].as_str().unwrap_or("codex");
            let list = buckets.get_or_insert_default();
            let legacy = parse_bucket(single, id)?;
            if let Some(known) = list.iter_mut().find(|b| b.limit_id == id) {
                known.primary = known.primary.take().or(legacy.primary);
                known.secondary = known.secondary.take().or(legacy.secondary);
            } else {
                list.push(legacy);
            }
            label = label.or_else(|| single["planType"].as_str());
        }
        let summary = &v["rateLimitResetCredits"];
        let credits = summary["credits"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .map(|row| {
                        Ok(ResetCredit {
                            id: non_empty(&row["id"]).ok_or(CodexError::Protocol)?,
                            kind: non_empty(&row["resetType"]).ok_or(CodexError::Protocol)?,
                            status: non_empty(&row["status"]).ok_or(CodexError::Protocol)?,
                            expires_at: row["expiresAt"].as_i64().map(Timestamp),
                        })
                    })
                    .collect::<std::result::Result<Vec<_>, CodexError>>()
            })
            .transpose()?;
        Ok(Self {
            account_id: non_empty(&v["accountId"]),
            plan: label.map(parse_plan),
            buckets,
            resets: ResetCreditState {
                available_count: summary["availableCount"].as_u64(),
                credits,
            },
        })
    }
}

#[derive(Debug)]
pub(crate) enum CodexError {
    Io(#[allow(dead_code)] io::Error),
    UnsafePath,
    Protocol,
    Timeout,
    Disconnected,
    Rpc(i64),
    IdentityMismatch,
    UnauthorizedReset,
    AttemptConflict,
    ReceiptUnknown,
    ConfigConflict,
}

impl From<io::Error> for CodexError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<CodexError> for Error {
    fn from(e: CodexError) -> Self {
        Self::new(409, format!("official Codex adapter: {e:?}"))
    }
}

pub(crate) fn env_patch(
    home: &Path,
    caller: Option<&Path>,
    native: &Path,
) -> std::result::Result<EnvPatch, String> {
    if caller.is_some_and(|p| p != home && p != native) {
        return Err("conflicting caller CODEX_HOME".into());
    }
    let mut env = EnvPatch::default();
    env.set("CODEX_HOME", home);
    Ok(env)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResetOutcome {
    Reset,
    AlreadyRedeemed,
    NoCredit,
    NothingToReset,
}

pub(crate) struct AppServer {
    child: Child,
    requests: SyncSender<Value>,
    messages: Receiver<std::result::Result<Value, CodexError>>,
    timeout: Duration,
    next_id: u64,
    home: PathBuf,
    native_account_id: Option<String>,
}

impl Drop for AppServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl AppServer {
    pub(crate) fn spawn(
        executable: &Path,
        home: PathBuf,
        native_account_id: Option<String>,
        timeout: Duration,
    ) -> std::result::Result<Self, CodexError> {
        if !executable.is_absolute() || !home.is_absolute() {
            return Err(CodexError::UnsafePath);
        }
        let mut child = Command::new(executable)
            .arg("app-server")
            .env("CODEX_HOME", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (requests, rx) = sync_channel::<Value>(2);
        let (tx, messages) = sync_channel(8);
        let mut server = Self {
            child,
            requests,
            messages,
            timeout,
            next_id: 1,
            home,
            native_account_id,
        };
        thread::Builder::new().spawn(move || {
            for message in rx {
                if writeln!(stdin, "{message}").is_err() {
                    break;
                }
            }
        })?;
        thread::Builder::new().spawn(move || loop {
            let mut line = Vec::new();
            let frame = stdout.by_ref().take(MAX_FRAME).read_until(b'\n', &mut line);
            if !matches!(frame, Ok(n) if n > 0) {
                break;
            }
            if !line.ends_with(b"\n") {
                let _ = tx.send(Err(CodexError::Protocol));
                break;
            }
            if tx
                .send(serde_json::from_slice(&line).map_err(|_| CodexError::Protocol))
                .is_err()
            {
                break;
            }
        })?;
        let init = server.call(
            "initialize",
            json!({"clientInfo":{"name":"switcher","version":env!("CARGO_PKG_VERSION")}}),
        )?;
        if !init.is_object() {
            return Err(CodexError::Protocol);
        }
        server.send(json!({"jsonrpc":"2.0","method":"initialized"}))?;
        Ok(server)
    }

    fn send(&self, msg: Value) -> std::result::Result<(), CodexError> {
        self.requests
            .try_send(msg)
            .map_err(|_| CodexError::Disconnected)
    }

    fn receive(&self, start: Instant) -> std::result::Result<Value, CodexError> {
        let left = self
            .timeout
            .checked_sub(start.elapsed())
            .ok_or(CodexError::Timeout)?;
        let msg = self.messages.recv_timeout(left).map_err(|e| match e {
            RecvTimeoutError::Disconnected => CodexError::Disconnected,
            RecvTimeoutError::Timeout => CodexError::Timeout,
        })??;
        if !msg.is_object() || msg.get("jsonrpc").is_some_and(|v| v != "2.0") {
            return Err(CodexError::Protocol);
        }
        Ok(msg)
    }

    fn call(&mut self, method: &str, params: Value) -> std::result::Result<Value, CodexError> {
        let id = self.next_id;
        self.next_id += 1;
        let start = Instant::now();
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        let response = loop {
            let msg = match self.receive(start) {
                Ok(m) => m,
                Err(e) => break Err(e),
            };
            if msg.get("id").is_none() {
                continue;
            }
            if msg["id"] != id
                || msg.get("method").is_some()
                || msg.get("error").is_some() == msg.get("result").is_some()
            {
                break Err(CodexError::Protocol);
            }
            if let Some(error) = msg.get("error") {
                break Err(match error["code"].as_i64() {
                    Some(c) => CodexError::Rpc(c),
                    None => CodexError::Protocol,
                });
            }
            break msg.get("result").cloned().ok_or(CodexError::Protocol);
        };
        if matches!(
            response,
            Err(CodexError::Protocol | CodexError::Timeout | CodexError::Disconnected)
        ) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        response
    }

    pub(crate) fn identity_and_limits(
        &mut self,
    ) -> std::result::Result<(Option<ObservedAccount>, RateLimits), CodexError> {
        let mut account =
            parse_account(&self.call("account/read", json!({"refreshToken":false}))?)?;
        let limits = RateLimits::parse(&self.call("account/rateLimits/read", json!({}))?)?;
        if let Some(a) = account.as_mut() {
            if a.id
                .as_ref()
                .zip(limits.account_id.as_ref())
                .is_some_and(|(x, y)| x != y)
            {
                return Err(CodexError::IdentityMismatch);
            }
            if a.id.is_none() {
                a.id.clone_from(&limits.account_id);
            }
            if let Some(tier) = &limits.plan {
                a.plan = tier.clone();
            }
        }
        Ok((account, limits))
    }

    pub(crate) fn consume_reset_credit(
        &mut self,
        native_account_id: &str,
        credit_id: &str,
        idempotency_key: &str,
    ) -> std::result::Result<ResetOutcome, CodexError> {
        let key = idempotency_key;
        if key.trim().is_empty()
            || key.len() > 256
            || credit_id.trim().is_empty()
            || self.native_account_id.as_deref() != Some(native_account_id)
        {
            return Err(CodexError::UnauthorizedReset);
        }
        let _guard = lock_dir(&self.home)?;
        let path = self.home.join(RESET_JOURNAL);
        let mut saved = read_regular(&path)?;
        let mut journal: Value = serde_json::from_str(saved.as_deref().unwrap_or("{}"))
            .map_err(|_| CodexError::AttemptConflict)?;
        let entries = journal.as_object().ok_or(CodexError::AttemptConflict)?;
        let retry = if let Some(entry) = entries.get(key) {
            if entry["account"] != native_account_id
                || entry["credit"] != credit_id
                || entry["kind"] != "codexRateLimits"
            {
                return Err(CodexError::AttemptConflict);
            }
            if !entry["outcome"].is_null() {
                return parse_outcome(&entry["outcome"]);
            }
            true
        } else {
            if entries.values().any(|e| {
                e["outcome"].is_null()
                    || (e["credit"] == credit_id
                        && matches!(e["outcome"].as_str(), Some("reset" | "alreadyRedeemed")))
            }) {
                return Err(CodexError::AttemptConflict);
            }
            false
        };
        let (account, limits) = self.identity_and_limits()?;
        if account.and_then(|a| a.id).as_deref() != Some(native_account_id) {
            return Err(CodexError::IdentityMismatch);
        }
        if !retry {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| CodexError::UnauthorizedReset)?
                .as_secs() as i64;
            if limits.resets.available_count == Some(0)
                || !limits.resets.credits.iter().flatten().any(|c| {
                    c.id == credit_id
                        && c.kind == "codexRateLimits"
                        && c.status == "available"
                        && c.expires_at.is_none_or(|t| t.0 > now)
                })
            {
                return Err(CodexError::UnauthorizedReset);
            }
            journal[key] = json!({
                "account": native_account_id,
                "credit": credit_id,
                "kind": "codexRateLimits",
                "outcome": null,
            });
            let pending = journal.to_string();
            replace_file(&path, saved.as_deref(), Some(&pending))?;
            saved = Some(pending);
        }
        let reply = match self.call(
            "account/rateLimitResetCredit/consume",
            json!({"idempotencyKey": key, "creditId": credit_id}),
        ) {
            Ok(reply) => reply,
            Err(e @ CodexError::Rpc(-32601 | -32602)) if !retry => {
                journal.as_object_mut().unwrap().remove(key);
                replace_file(&path, saved.as_deref(), Some(&journal.to_string()))?;
                return Err(e);
            }
            Err(_) => return Err(CodexError::ReceiptUnknown),
        };
        journal[key]["outcome"] = reply["outcome"].clone();
        let outcome = parse_outcome(&journal[key]["outcome"])?;
        replace_file(&path, saved.as_deref(), Some(&journal.to_string()))
            .map_err(|_| CodexError::ReceiptUnknown)?;
        Ok(outcome)
    }
}

fn parse_outcome(v: &Value) -> std::result::Result<ResetOutcome, CodexError> {
    match v.as_str() {
        Some("reset") => Ok(ResetOutcome::Reset),
        Some("alreadyRedeemed") => Ok(ResetOutcome::AlreadyRedeemed),
        Some("noCredit") => Ok(ResetOutcome::NoCredit),
        Some("nothingToReset") => Ok(ResetOutcome::NothingToReset),
        _ => Err(CodexError::ReceiptUnknown),
    }
}

fn non_empty(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
}

fn parse_plan(label: &str) -> PlanTier {
    match label.to_ascii_lowercase().as_str() {
        "free" => PlanTier::Free,
        "plus"
        | "pro"
        | "team"
        | "business"
        | "enterprise"
        | "edu"
        | "go"
        | "prolite"
        | "promax"
        | "self_serve_business_prolite"
        | "self_serve_business_usage_based"
        | "ent26"
        | "hc_consumption"
        | "law"
        | "finserv"
        | "enterprise_cbp_automation"
        | "enterprise_cbp_usage_based"
        | "edu_plus"
        | "edu_pro"
        | "sci"
        | "sci_plus" => PlanTier::Paid(label.to_owned()),
        _ => PlanTier::Unknown,
    }
}

fn parse_account(v: &Value) -> std::result::Result<Option<ObservedAccount>, CodexError> {
    let a = v.get("account").ok_or(CodexError::Protocol)?;
    if a.is_null() {
        return Ok(None);
    }
    if !a.is_object() {
        return Err(CodexError::Protocol);
    }
    Ok(Some(ObservedAccount {
        id: non_empty(&a["accountId"])
            .or_else(|| non_empty(&a["id"]))
            .or_else(|| non_empty(&v["accountId"])),
        plan: a["planType"].as_str().map(parse_plan).unwrap_or_default(),
    }))
}

fn parse_window(
    v: &Value,
    id: &str,
    fallback: WindowKind,
) -> std::result::Result<Option<UsageWindow>, CodexError> {
    if v.is_null() || v["usedPercent"].is_null() {
        return Ok(None);
    }
    let used_percent = v["usedPercent"]
        .as_u64()
        .and_then(|n| u8::try_from(n).ok())
        .and_then(|p| Percent::new(p).ok())
        .ok_or(CodexError::Protocol)?;
    let kind = if id != "codex" {
        WindowKind::ModelSpecific(id.to_owned())
    } else {
        match v["windowDurationMins"].as_i64() {
            Some(300) => WindowKind::Session,
            Some(10080) => WindowKind::Weekly,
            Some(40320..=44640) => WindowKind::Monthly,
            None => fallback,
            _ => return Ok(None),
        }
    };
    Ok(Some(UsageWindow {
        kind,
        used_percent,
        resets_at: v["resetsAt"].as_i64().map(Timestamp),
    }))
}

fn parse_bucket(v: &Value, id: &str) -> std::result::Result<RateLimitBucket, CodexError> {
    if !v.is_object() {
        return Err(CodexError::Protocol);
    }
    Ok(RateLimitBucket {
        limit_id: id.to_owned(),
        primary: parse_window(&v["primary"], id, WindowKind::Session)?,
        secondary: parse_window(&v["secondary"], id, WindowKind::Weekly)?,
    })
}

fn lock_dir(dir: &Path) -> std::result::Result<File, CodexError> {
    let f = File::open(dir)?;
    f.lock()?;
    Ok(f)
}

fn is_regular(path: &Path) -> std::result::Result<bool, CodexError> {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() && m.nlink() == 1 => Ok(true),
        Ok(_) => Err(CodexError::UnsafePath),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn read_regular(path: &Path) -> std::result::Result<Option<String>, CodexError> {
    if is_regular(path)? {
        Ok(Some(fs::read_to_string(path)?))
    } else {
        Ok(None)
    }
}

fn replace_file(
    path: &Path,
    old: Option<&str>,
    new: Option<&str>,
) -> std::result::Result<(), CodexError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if old == new {
        return Ok(());
    }
    let dir = path.parent().ok_or(CodexError::UnsafePath)?;
    if let Some(data) = new {
        let (temp, mut file) = loop {
            let name = dir.join(format!(
                ".switcher-{}-{}.tmp",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&name)
            {
                Ok(f) => break (name, f),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        };
        let commit = (|| -> std::result::Result<(), CodexError> {
            file.write_all(data.as_bytes())?;
            file.sync_all()?;
            if read_regular(path)?.as_deref() != old {
                return Err(CodexError::ConfigConflict);
            }
            fs::rename(&temp, path)?;
            Ok(())
        })();
        if let Err(e) = commit {
            let _ = fs::remove_file(temp);
            return Err(e);
        }
    } else {
        if read_regular(path)?.as_deref() != old {
            return Err(CodexError::ConfigConflict);
        }
        fs::remove_file(path)?;
    }
    File::open(dir)?.sync_all()?;
    Ok(())
}

// --- Native Codex config.toml inspection, legacy removal, restore, hand-back ---

const SELECT: &str = "model_provider = \"switcher\"\n";
const HEADER: &str = "[model_providers.switcher]";
const MARK: &str = "# switcher-codex-v1 ";
const LEGACY_BACKUP: &str = ".switcher-legacy.json";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AuthStore {
    File,
    Keyring,
    Auto,
    Unknown,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum HandBack {
    PreserveExisting,
    Eligible(AccountId),
    NoSelection,
    NoInstallation,
    Ineligible(AuthStore),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ConfigStatus {
    Clean,
    SwitcherConfigured,
    AlternateProviderSelected(String),
    LegacySwitcherPresent,
}

pub(crate) fn hand_back(home: &Path, selected: Option<&AccountId>) -> Result<HandBack> {
    if !home.try_exists()? {
        return Ok(HandBack::NoInstallation);
    }
    if is_regular(&home.join("auth.json"))? {
        return Ok(HandBack::PreserveExisting);
    }
    let text = read_regular(&home.join("config.toml"))?.unwrap_or_default();
    let store = Layout::parse(&text)?.store;
    if store != AuthStore::File {
        return Ok(HandBack::Ineligible(store));
    }
    Ok(selected
        .cloned()
        .map_or(HandBack::NoSelection, HandBack::Eligible))
}

pub(crate) fn inspect_config(home: &Path) -> Result<ConfigStatus> {
    let text = read_regular(&home.join("config.toml"))?.unwrap_or_default();
    let layout = Layout::parse(&text)?;
    if layout.block.is_some() && layout.backup.is_none() {
        return Ok(ConfigStatus::LegacySwitcherPresent);
    }
    Ok(match layout.selected(&text) {
        Some("switcher") => ConfigStatus::SwitcherConfigured,
        Some(p) => ConfigStatus::AlternateProviderSelected(p.to_owned()),
        None => ConfigStatus::Clean,
    })
}

pub(crate) fn restore_config(home: &Path) -> Result<()> {
    remove_config(home, false).map_err(Into::into)
}

pub(crate) fn remove_legacy(home: &Path) -> Result<()> {
    remove_config(home, true).map_err(Into::into)
}

fn provider_block(port: u16) -> String {
    format!("{HEADER}\nname = \"Switcher\"\nbase_url = \"http://127.0.0.1:{port}/codex/v1\"\nwire_api = \"responses\"\nrequires_openai_auth = true\n")
}

struct ConfigBackup {
    previous_selector: Option<String>,
    created_file: bool,
}

impl ConfigBackup {
    fn marker(&self) -> String {
        format!(
            "{MARK}{}\n",
            json!([self.previous_selector, self.created_file])
        )
    }

    fn parse(line: &str) -> std::result::Result<Self, CodexError> {
        let value: Value =
            serde_json::from_str(&line[MARK.len()..]).map_err(|_| CodexError::ConfigConflict)?;
        let backup = Self {
            previous_selector: value[0].as_str().map(String::from),
            created_file: value[1].as_bool().ok_or(CodexError::ConfigConflict)?,
        };
        if backup.marker() != line {
            return Err(CodexError::ConfigConflict);
        }
        if let Some(s) = &backup.previous_selector {
            toml_literal(s)?;
        }
        Ok(backup)
    }
}

struct Layout {
    selector: Option<Range<usize>>,
    store: AuthStore,
    block: Option<Range<usize>>,
    backup: Option<ConfigBackup>,
}

fn toml_literal(s: &str) -> std::result::Result<&str, CodexError> {
    let quote = s
        .chars()
        .next()
        .filter(|c| matches!(c, '"' | '\''))
        .ok_or(CodexError::ConfigConflict)?;
    s[1..]
        .strip_suffix(quote)
        .filter(|v| !v.contains([quote, '\\', '\n', '\r']))
        .ok_or(CodexError::ConfigConflict)
}

fn toml_statements(text: &str) -> std::result::Result<Vec<&str>, CodexError> {
    let (mut lines, mut start, mut brackets, mut quote, mut i) =
        (Vec::new(), 0, Vec::new(), None::<(u8, bool)>, 0);
    let bytes = text.as_bytes();
    while i < bytes.len() {
        let b = bytes[i];
        if let Some((delim, multi)) = quote {
            if delim == b'"' && b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'\n' && !multi {
                return Err(CodexError::ConfigConflict);
            }
            if b == delim {
                if !multi {
                    quote = None;
                } else if bytes[i..].starts_with(&[b; 3]) {
                    i += 2;
                    while bytes.get(i + 1) == Some(&b) {
                        i += 1;
                    }
                    quote = None;
                }
            }
        } else {
            match b {
                b'#' => {
                    i += bytes[i..]
                        .iter()
                        .position(|&x| x == b'\n')
                        .unwrap_or(bytes.len() - i);
                    continue;
                }
                b'"' | b'\'' => {
                    let triple = bytes[i..].starts_with(&[b; 3]);
                    if triple {
                        i += 2;
                    }
                    quote = Some((b, triple));
                }
                b'[' => brackets.push(b']'),
                b'{' => brackets.push(b'}'),
                b']' | b'}' if brackets.pop() != Some(b) => return Err(CodexError::ConfigConflict),
                b'\n' if brackets.is_empty() => {
                    lines.push(&text[start..=i]);
                    start = i + 1;
                }
                _ => (),
            }
        }
        i += 1;
    }
    if quote.is_some() || !brackets.is_empty() {
        return Err(CodexError::ConfigConflict);
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    Ok(lines)
}

impl Layout {
    fn selected<'a>(&self, text: &'a str) -> Option<&'a str> {
        self.selector.clone().map(|r| &text[r.start + 1..r.end - 1])
    }

    fn parse(text: &str) -> std::result::Result<Self, CodexError> {
        let conflict = CodexError::ConfigConflict;
        let mut layout = Self {
            selector: None,
            store: AuthStore::File,
            block: None,
            backup: None,
        };
        let (mut root, mut offset, mut marker, mut table, mut store_seen) =
            (true, 0, None, None, false);
        for line in toml_statements(text)? {
            let start = offset;
            offset += line.len();
            let trimmed = line.trim();
            if line.starts_with(MARK) {
                if marker.replace(start).is_some() {
                    return Err(conflict);
                }
                layout.backup = Some(ConfigBackup::parse(line)?);
            }
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with('[') {
                root = false;
                if let Some(at) = table.take() {
                    layout.block = Some(at..start);
                }
                let header = trimmed.split('#').next().unwrap().trim();
                if header == HEADER {
                    if layout.block.is_some() {
                        return Err(conflict);
                    }
                    table = Some(start);
                } else if header.contains("model_providers")
                    && (header.contains("switcher") || header.contains('\\'))
                {
                    return Err(conflict);
                }
                continue;
            }
            if !root {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(conflict);
            };
            let key = key.trim();
            if key.contains('\\') || key.starts_with("model_providers") {
                return Err(conflict);
            }
            let key = key.trim_matches(['"', '\'']);
            if !matches!(key, "model_provider" | "cli_auth_credentials_store") {
                continue;
            }
            let token = value.split('#').next().unwrap().trim();
            let name = toml_literal(token)?;
            if key == "model_provider" {
                let at = offset - value.trim_start().len();
                if layout.selector.replace(at..at + token.len()).is_some() {
                    return Err(conflict);
                }
            } else {
                if store_seen {
                    return Err(conflict);
                }
                store_seen = true;
                layout.store = match name {
                    "file" => AuthStore::File,
                    "keyring" => AuthStore::Keyring,
                    "auto" => AuthStore::Auto,
                    _ => AuthStore::Unknown,
                };
            }
        }
        if let Some(at) = table {
            layout.block = Some(at..offset);
        }
        if let Some(range) = &mut layout.block {
            let block = &text[range.clone()];
            let port = block
                .split_once("http://127.0.0.1:")
                .and_then(|(_, s)| s.split_once('/'))
                .and_then(|(p, _)| p.parse::<u16>().ok())
                .filter(|p| *p > 0)
                .ok_or(CodexError::ConfigConflict)?;
            let mut expected = provider_block(port);
            if block.starts_with(&format!("{HEADER}\r\n")) {
                expected = expected.replace('\n', "\r\n");
            }
            let tail = block
                .strip_prefix(&expected)
                .ok_or(CodexError::ConfigConflict)?;
            if tail
                .lines()
                .any(|s| !s.trim().is_empty() && !s.trim_start().starts_with('#'))
            {
                return Err(conflict);
            }
            range.end = range.start + expected.len();
            if let Some(at) = marker {
                if port != 8787
                    || at == 0
                    || at >= range.start
                    || !text[..at].ends_with('\n')
                    || text[at..range.start] != layout.backup.as_ref().unwrap().marker()
                {
                    return Err(conflict);
                }
                range.start = if !text[..at - 1].ends_with('\n')
                    && range.end < text.len()
                    && !text[range.end..].starts_with('\n')
                {
                    at
                } else {
                    at - 1
                };
            }
        } else if marker.is_some() || layout.selected(text) == Some("switcher") {
            return Err(conflict);
        }
        Ok(layout)
    }
}

fn remove_config(home: &Path, legacy: bool) -> std::result::Result<(), CodexError> {
    if !home.try_exists()? {
        return Ok(());
    }
    let _guard = lock_dir(home)?;
    let path = home.join("config.toml");
    let Some(old) = read_regular(&path)? else {
        return Ok(());
    };
    let layout = Layout::parse(&old)?;
    let Some(range) = layout.block.clone() else {
        return Ok(());
    };
    if legacy && layout.backup.is_some() {
        return Ok(());
    }
    if !legacy && layout.backup.is_none() {
        return Err(CodexError::ConfigConflict);
    }
    let mut text = old.clone();
    text.replace_range(range, "");
    if layout.selected(&old) == Some("switcher") {
        let selector = layout.selector.unwrap();
        if let Some(previous) = layout
            .backup
            .as_ref()
            .and_then(|b| b.previous_selector.as_ref())
        {
            text.replace_range(selector, previous);
        } else {
            let start = text[..selector.start].rfind('\n').map_or(0, |i| i + 1);
            let selection_line = if text[start..].starts_with(SELECT) {
                SELECT
            } else if legacy && text[start..].starts_with("model_provider = \"switcher\"\r\n") {
                "model_provider = \"switcher\"\r\n"
            } else {
                return Err(CodexError::ConfigConflict);
            };
            text.replace_range(start..start + selection_line.len(), "");
        }
    }
    Layout::parse(&text)?;
    if legacy {
        let backup = home.join(LEGACY_BACKUP);
        let saved = read_regular(&backup)?;
        let record = json!([old, text]).to_string();
        if saved.as_ref().is_some_and(|s| s != &record) {
            return Err(CodexError::ConfigConflict);
        }
        replace_file(&backup, saved.as_deref(), Some(&record))?;
    }
    let delete = text.is_empty() && layout.backup.is_some_and(|b| b.created_file);
    replace_file(&path, Some(&old), (!delete).then_some(text.as_str()))
}
