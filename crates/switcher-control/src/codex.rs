//! Official Codex app-server JSON-RPC client, profile env patch, and config.toml helpers.
use crate::{local_file, Error, Result};
use serde_json::{json, Value};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use switcher_core::launch::EnvPatch;
use switcher_core::{AccountId, Percent, PlanTier, Timestamp, UsageWindow, WindowKind};

const MAX_FRAME: u64 = 1024 * 1024;
const HEADER: &str = "[model_providers.switcher]";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RateLimits {
    pub account_id: Option<String>,
    pub plan: PlanTier,
    pub windows: Vec<UsageWindow>,
    pub available_credit: Option<String>,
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
    ReceiptUnknown,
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
            let item = if line.ends_with(b"\n") {
                serde_json::from_slice(&line).map_err(|_| CodexError::Protocol)
            } else {
                Err(CodexError::Protocol)
            };
            if tx.send(item).is_err() {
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
        server
            .requests
            .try_send(json!({"jsonrpc":"2.0","method":"initialized"}))
            .map_err(|_| CodexError::Disconnected)?;
        Ok(server)
    }

    fn call(&mut self, method: &str, params: Value) -> std::result::Result<Value, CodexError> {
        let id = self.next_id;
        self.next_id += 1;
        let start = Instant::now();
        self.requests
            .try_send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .map_err(|_| CodexError::Disconnected)?;
        let response = loop {
            let Some(left) = self.timeout.checked_sub(start.elapsed()) else {
                break Err(CodexError::Timeout);
            };
            let msg = match self.messages.recv_timeout(left) {
                Ok(Ok(m)) if m.is_object() && m.get("jsonrpc").is_none_or(|v| v == "2.0") => m,
                Ok(Ok(_)) => break Err(CodexError::Protocol),
                Ok(Err(e)) => break Err(e),
                Err(RecvTimeoutError::Disconnected) => break Err(CodexError::Disconnected),
                Err(RecvTimeoutError::Timeout) => break Err(CodexError::Timeout),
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
                break Err(error["code"]
                    .as_i64()
                    .map_or(CodexError::Protocol, CodexError::Rpc));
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

    pub(crate) fn identity_and_limits(&mut self) -> std::result::Result<RateLimits, CodexError> {
        let acct_res = self.call("account/read", json!({"refreshToken":false}))?;
        let acct = acct_res.get("account").ok_or(CodexError::Protocol)?;
        if acct.is_null() {
            return Err(CodexError::IdentityMismatch);
        }
        if !acct.is_object() {
            return Err(CodexError::Protocol);
        }
        let mut account_id = non_empty(&acct["accountId"])
            .or_else(|| non_empty(&acct["id"]))
            .or_else(|| non_empty(&acct_res["accountId"]));
        let mut plan = acct["planType"]
            .as_str()
            .map(PlanTier::from_label)
            .unwrap_or_default();

        let lim = self.call("account/rateLimits/read", json!({}))?;
        if !lim.is_object() {
            return Err(CodexError::Protocol);
        }
        let lim_id = non_empty(&lim["accountId"]);
        if account_id
            .as_ref()
            .zip(lim_id.as_ref())
            .is_some_and(|(a, b)| a != b)
        {
            return Err(CodexError::IdentityMismatch);
        }
        account_id = account_id.or(lim_id);
        if account_id.is_none()
            || (self.native_account_id.is_some() && self.native_account_id != account_id)
        {
            return Err(CodexError::IdentityMismatch);
        }

        let mut buckets: Vec<(String, Option<UsageWindow>, Option<UsageWindow>)> = Vec::new();
        let mut label = None;
        if let Some(map) = lim["rateLimitsByLimitId"].as_object() {
            for (id, b) in map {
                buckets.push(parse_bucket(b, id)?);
            }
            label = lim["rateLimitsByLimitId"]["codex"]["planType"].as_str();
        }
        let single = &lim["rateLimits"];
        if !single.is_null() {
            let id = single["limitId"].as_str().unwrap_or("codex");
            let (_, p, s) = parse_bucket(single, id)?;
            if let Some(known) = buckets.iter_mut().find(|(bid, _, _)| bid == id) {
                known.1 = known.1.take().or(p);
                known.2 = known.2.take().or(s);
            } else {
                buckets.push((id.into(), p, s));
            }
            label = label.or_else(|| single["planType"].as_str());
        }
        if let Some(l) = label {
            plan = PlanTier::from_label(l);
        }
        let windows = buckets
            .into_iter()
            .flat_map(|(_, p, s)| p.into_iter().chain(s))
            .collect();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let summary = &lim["rateLimitResetCredits"];
        let available_credit = if summary["availableCount"].as_u64() == Some(0) {
            None
        } else {
            summary["credits"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|row| {
                    row["status"] == "available"
                        && row["resetType"] == "codexRateLimits"
                        && row["expiresAt"].as_i64().is_none_or(|t| t > now)
                })
                .and_then(|row| non_empty(&row["id"]))
        };
        Ok(RateLimits {
            account_id,
            plan,
            windows,
            available_credit,
        })
    }

    pub(crate) fn consume_reset_credit(
        &mut self,
        native_account_id: &str,
        credit_id: &str,
        idempotency_key: &str,
    ) -> std::result::Result<ResetOutcome, CodexError> {
        if idempotency_key.trim().is_empty()
            || idempotency_key.len() > 256
            || credit_id.trim().is_empty()
            || self.native_account_id.as_deref() != Some(native_account_id)
        {
            return Err(CodexError::UnauthorizedReset);
        }
        let limits = self.identity_and_limits()?;
        if limits.account_id.as_deref() != Some(native_account_id) {
            return Err(CodexError::IdentityMismatch);
        }
        if limits.available_credit.as_deref() != Some(credit_id) {
            return Err(CodexError::UnauthorizedReset);
        }
        let reply = self
            .call(
                "account/rateLimitResetCredit/consume",
                json!({"idempotencyKey": idempotency_key, "creditId": credit_id}),
            )
            .map_err(|e| match e {
                CodexError::Rpc(-32601 | -32602) => e,
                _ => CodexError::ReceiptUnknown,
            })?;
        match reply["outcome"].as_str() {
            Some("reset") => Ok(ResetOutcome::Reset),
            Some("alreadyRedeemed") => Ok(ResetOutcome::AlreadyRedeemed),
            Some("noCredit") => Ok(ResetOutcome::NoCredit),
            Some("nothingToReset") => Ok(ResetOutcome::NothingToReset),
            _ => Err(CodexError::ReceiptUnknown),
        }
    }
}

fn non_empty(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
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

fn parse_bucket(
    v: &Value,
    id: &str,
) -> std::result::Result<(String, Option<UsageWindow>, Option<UsageWindow>), CodexError> {
    if !v.is_object() {
        return Err(CodexError::Protocol);
    }
    Ok((
        id.to_owned(),
        parse_window(&v["primary"], id, WindowKind::Session)?,
        parse_window(&v["secondary"], id, WindowKind::Weekly)?,
    ))
}

fn is_regular(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() && m.nlink() == 1 => Ok(true),
        Ok(_) => Err(CodexError::UnsafePath.into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn read_regular(path: &Path) -> Result<Option<String>> {
    Ok(if is_regular(path)? {
        Some(fs::read_to_string(path)?)
    } else {
        None
    })
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum HandBack {
    PreserveExisting,
    Eligible(AccountId),
    NoSelection,
    NoInstallation,
    Ineligible,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ConfigStatus {
    Clean,
    SwitcherConfigured,
    AlternateProviderSelected(String),
    LegacySwitcherPresent,
}

fn parse_root_kv(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            break;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        if k.trim().trim_matches(['"', '\'']) == key {
            let token = v.split('#').next()?.trim();
            let q = token.chars().next().filter(|c| matches!(c, '"' | '\''))?;
            return token[1..].strip_suffix(q).map(String::from);
        }
    }
    None
}

pub(crate) fn hand_back(home: &Path, selected: Option<&AccountId>) -> Result<HandBack> {
    if !home.try_exists()? {
        return Ok(HandBack::NoInstallation);
    }
    if is_regular(&home.join("auth.json"))? {
        return Ok(HandBack::PreserveExisting);
    }
    let text = read_regular(&home.join("config.toml"))?.unwrap_or_default();
    if parse_root_kv(&text, "cli_auth_credentials_store").is_some_and(|s| s != "file") {
        return Ok(HandBack::Ineligible);
    }
    Ok(selected
        .cloned()
        .map_or(HandBack::NoSelection, HandBack::Eligible))
}

pub(crate) fn inspect_config(home: &Path) -> Result<ConfigStatus> {
    let text = read_regular(&home.join("config.toml"))?.unwrap_or_default();
    if text.lines().any(|l| l.trim() == HEADER) {
        return Ok(ConfigStatus::LegacySwitcherPresent);
    }
    Ok(match parse_root_kv(&text, "model_provider").as_deref() {
        Some("switcher") => ConfigStatus::SwitcherConfigured,
        Some(other) => ConfigStatus::AlternateProviderSelected(other.to_owned()),
        None => ConfigStatus::Clean,
    })
}

pub(crate) fn restore_config(home: &Path) -> Result<()> {
    remove_config(home, false)
}

pub(crate) fn remove_legacy(home: &Path) -> Result<()> {
    remove_config(home, true)
}

fn remove_config(home: &Path, backup_legacy: bool) -> Result<()> {
    if !home.try_exists()? {
        return Ok(());
    }
    let lock = File::open(home)?;
    lock.lock()?;
    let path = home.join("config.toml");
    let Some(old) = read_regular(&path)? else {
        return Ok(());
    };
    let (mut out, mut in_switcher, mut in_root) = (String::new(), false, true);
    for line in old.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_root = false;
            in_switcher = trimmed.split('#').next().unwrap_or("").trim() == HEADER;
        }
        if in_switcher
            || trimmed.starts_with("# switcher-codex-v1 ")
            || (in_root
                && trimmed.starts_with("model_provider")
                && parse_root_kv(trimmed, "model_provider").as_deref() == Some("switcher"))
        {
            continue;
        }
        out.push_str(line);
    }
    if out == old {
        return Ok(());
    }
    if backup_legacy {
        let record = json!([old, out]).to_string();
        local_file::StagedFile::write(home, record.as_bytes(), 0o600)?
            .replace(&home.join(".switcher-legacy.json"))?;
    }
    local_file::StagedFile::write(home, out.as_bytes(), 0o600)?.replace(&path)?;
    Ok(())
}
