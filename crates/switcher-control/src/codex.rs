//! Official Codex app-server JSON-RPC client, profile env patch, and config.toml helpers.
use crate::{Error, Result};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::ops::Range;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use switcher_core::fs_util::{FileLock, StagedFile};
use switcher_core::launch::EnvPatch;
use switcher_core::{AccountId, Percent, PlanTier, Provider, Timestamp, UsageWindow, WindowKind};

const MAX_FRAME: u64 = 1024 * 1024;
const SELECT: &str = "model_provider = \"switcher\"\n";
const HEADER: &str = "[model_providers.switcher]";
const MARK: &str = "# switcher-codex-v1 ";
const LEGACY_BACKUP: &str = ".switcher-legacy.json";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RateLimits {
    pub account_id: Option<String>,
    pub plan: PlanTier,
    pub windows: Vec<UsageWindow>,
    pub available_credits: Vec<String>,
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
    for key in Provider::Codex.spec().auth_env_overrides {
        env.unset(*key);
    }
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
    stdin: ChildStdin,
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
        let mut cmd = Command::new(executable);
        cmd.arg("app-server")
            .env("CODEX_HOME", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for key in Provider::Codex.spec().auth_env_overrides {
            cmd.env_remove(key);
        }
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, messages) = sync_channel(8);
        let mut server = Self {
            child,
            stdin,
            messages,
            timeout,
            next_id: 1,
            native_account_id,
        };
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
        writeln!(
            server.stdin,
            r#"{{"jsonrpc":"2.0","method":"initialized"}}"#
        )
        .map_err(|_| CodexError::Disconnected)?;
        Ok(server)
    }

    fn call(&mut self, method: &str, params: Value) -> std::result::Result<Value, CodexError> {
        let id = self.next_id;
        self.next_id += 1;
        let start = Instant::now();
        writeln!(
            self.stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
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
        let available_credits = if summary["availableCount"].as_u64() == Some(0) {
            Vec::new()
        } else {
            summary["credits"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| {
                    row["status"] == "available"
                        && row["resetType"] == "codexRateLimits"
                        && row["expiresAt"].as_i64().is_none_or(|t| t > now)
                })
                .filter_map(|row| non_empty(&row["id"]))
                .collect()
        };
        Ok(RateLimits {
            account_id,
            plan,
            windows,
            available_credits,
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
        if !limits.available_credits.iter().any(|id| id == credit_id) {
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

fn is_regular(path: &Path) -> std::result::Result<bool, CodexError> {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() && m.nlink() == 1 => Ok(true),
        Ok(_) => Err(CodexError::UnsafePath),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn read_regular(path: &Path) -> std::result::Result<Option<String>, CodexError> {
    Ok(if is_regular(path)? {
        Some(fs::read_to_string(path)?)
    } else {
        None
    })
}

fn replace_file(
    path: &Path,
    old: Option<&str>,
    new: Option<&str>,
) -> std::result::Result<(), CodexError> {
    if old == new {
        return Ok(());
    }
    let dir = path.parent().ok_or(CodexError::UnsafePath)?;
    if let Some(data) = new {
        let staged = StagedFile::write(dir, data.as_bytes(), 0o600)?;
        if read_regular(path)?.as_deref() != old {
            return Err(CodexError::ConfigConflict);
        }
        staged.replace(path)?;
    } else {
        if read_regular(path)?.as_deref() != old {
            return Err(CodexError::ConfigConflict);
        }
        fs::remove_file(path)?;
        fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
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

pub(crate) fn hand_back(home: &Path, selected: Option<&AccountId>) -> Result<HandBack> {
    if !home.try_exists()? {
        return Ok(HandBack::NoInstallation);
    }
    if is_regular(&home.join("auth.json"))? {
        return Ok(HandBack::PreserveExisting);
    }
    let text = read_regular(&home.join("config.toml"))?.unwrap_or_default();
    if !Layout::parse(&text)?.file_store {
        return Ok(HandBack::Ineligible);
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

pub(crate) fn install_config(home: &Path) -> Result<()> {
    let _lock = FileLock::lock_exclusive_dir(home)?;
    let path = home.join("config.toml");
    let old = read_regular(&path)?;
    let mut text = old.clone().unwrap_or_default();
    let layout = Layout::parse(&text)?;
    if layout.block.is_some() {
        let _ = layout.backup.ok_or(CodexError::ConfigConflict)?;
        if layout
            .selector
            .clone()
            .is_some_and(|r| &text[r] == "\"switcher\"")
        {
            return Ok(());
        }
        return Err(CodexError::ConfigConflict.into());
    }
    let previous_selector = if let Some(range) = layout.selector {
        let token = text[range.clone()].to_owned();
        text.replace_range(range, "\"switcher\"");
        Some(token)
    } else {
        text.insert_str(0, SELECT);
        None
    };
    let backup = ConfigBackup {
        previous_selector,
        created_file: old.is_none(),
    };
    text.push('\n');
    text.push_str(&backup.marker());
    text.push_str(&provider_block(8787));
    Layout::parse(&text)?;
    replace_file(&path, old.as_deref(), Some(&text)).map_err(Into::into)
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
        let v: Value =
            serde_json::from_str(&line[MARK.len()..]).map_err(|_| CodexError::ConfigConflict)?;
        let backup = Self {
            previous_selector: v[0].as_str().map(String::from),
            created_file: v[1].as_bool().ok_or(CodexError::ConfigConflict)?,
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
    file_store: bool,
    block: Option<Range<usize>>,
    backup: Option<ConfigBackup>,
}

fn toml_literal(s: &str) -> std::result::Result<&str, CodexError> {
    let q = s
        .chars()
        .next()
        .filter(|c| matches!(c, '"' | '\''))
        .ok_or(CodexError::ConfigConflict)?;
    s[1..]
        .strip_suffix(q)
        .filter(|v| !v.contains([q, '\\', '\n', '\r']))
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
        let conflict = || CodexError::ConfigConflict;
        let mut layout = Self {
            selector: None,
            file_store: true,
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
                    return Err(conflict());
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
                        return Err(conflict());
                    }
                    table = Some(start);
                } else if header.contains("model_providers")
                    && (header.contains("switcher") || header.contains('\\'))
                {
                    return Err(conflict());
                }
                continue;
            }
            if !root {
                continue;
            }
            let (key, value) = line.split_once('=').ok_or_else(conflict)?;
            let key = key.trim();
            if key.contains('\\') || key.starts_with("model_providers") {
                return Err(conflict());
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
                    return Err(conflict());
                }
            } else {
                if store_seen {
                    return Err(conflict());
                }
                store_seen = true;
                layout.file_store = name == "file";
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
                .ok_or_else(conflict)?;
            let mut expected = provider_block(port);
            if block.starts_with(&format!("{HEADER}\r\n")) {
                expected = expected.replace('\n', "\r\n");
            }
            let tail = block.strip_prefix(&expected).ok_or_else(conflict)?;
            if tail
                .lines()
                .any(|s| !s.trim().is_empty() && !s.trim_start().starts_with('#'))
            {
                return Err(conflict());
            }
            range.end = range.start + expected.len();
            if let Some(at) = marker {
                if port != 8787
                    || at == 0
                    || at >= range.start
                    || !text[..at].ends_with('\n')
                    || text[at..range.start] != layout.backup.as_ref().unwrap().marker()
                {
                    return Err(conflict());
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
            return Err(conflict());
        }
        Ok(layout)
    }
}

fn remove_config(home: &Path, legacy: bool) -> std::result::Result<(), CodexError> {
    if !home.try_exists()? {
        return Ok(());
    }
    let _lock = FileLock::lock_exclusive_dir(home)?;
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
        if let Some(prev) = layout
            .backup
            .as_ref()
            .and_then(|b| b.previous_selector.as_ref())
        {
            text.replace_range(selector, prev);
        } else {
            let start = text[..selector.start].rfind('\n').map_or(0, |i| i + 1);
            let sel = if text[start..].starts_with(SELECT) {
                SELECT
            } else if legacy && text[start..].starts_with("model_provider = \"switcher\"\r\n") {
                "model_provider = \"switcher\"\r\n"
            } else {
                return Err(CodexError::ConfigConflict);
            };
            text.replace_range(start..start + sel.len(), "");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_toml_preserves_keyring_and_rejects_modified_provider() {
        let dir = std::env::temp_dir().join(format!(
            "switcher-codex-reg-{}",
            switcher_core::fs_util::random_hex::<8>().unwrap()
        ));
        fs::create_dir(&dir).unwrap();
        let cfg = "note = \"\"\"\n[model_providers.switcher]\n\"\"\"\ncli_auth_credentials_store = \"keyring\"\n";
        fs::write(dir.join("config.toml"), cfg).unwrap();
        assert_eq!(inspect_config(&dir).unwrap(), ConfigStatus::Clean);
        assert_eq!(
            hand_back(&dir, Some(&AccountId::new("a").unwrap())).unwrap(),
            HandBack::Ineligible
        );
        // Modified provider block must error instead of deleting user config.
        let modified = "[model_providers.switcher]\nname = \"Custom\"\n";
        fs::write(dir.join("config.toml"), modified).unwrap();
        assert!(restore_config(&dir).is_err());
        assert_eq!(
            fs::read_to_string(dir.join("config.toml")).unwrap(),
            modified
        );
        fs::remove_dir_all(dir).unwrap();
    }

    // BUG-24: Multiline TOML strings containing fake [model_providers.switcher] headers must not
    // mis-scope subsequent keyring settings, and user-modified switcher blocks must error without
    // modifying config.toml.
    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig {
            cases: 24,
            failure_persistence: None,
            ..proptest::prelude::ProptestConfig::default()
        })]

        #[test]
        fn prop_bug24_multiline_toml_keyring_and_modified_provider_conflict(
            prefix in "[a-z0-9 _-]{0,16}",
            fake_section in proptest::sample::select(vec![
                "[model_providers.switcher]",
                "[model_providers.other]",
                "[profiles.demo]",
            ]),
            custom_name in "[A-Za-z0-9_-]{1,16}",
            use_single_quotes in proptest::prelude::any::<bool>(),
        ) {
            let dir = std::env::temp_dir().join(format!(
                "switcher-bug24-{}",
                switcher_core::fs_util::random_hex::<8>().unwrap()
            ));
            fs::create_dir_all(&dir).unwrap();
            let delim = if use_single_quotes { "'''" } else { "\"\"\"" };
            let cfg = format!(
                "note = {delim}\n{prefix}\n{fake_section}\n{delim}\ncli_auth_credentials_store = \"keyring\"\n"
            );
            fs::write(dir.join("config.toml"), &cfg).unwrap();
            let inspected = inspect_config(&dir);
            let hb = hand_back(&dir, Some(&AccountId::new("a").unwrap()));
            let after_hb = fs::read_to_string(dir.join("config.toml")).unwrap();

            // User-modified switcher provider block (missing valid Switcher block/marker) must fail loudly.
            let modified = format!(
                "[model_providers.switcher]\nname = \"{custom_name}\"\nbase_url = \"http://127.0.0.1:9999\"\n"
            );
            fs::write(dir.join("config.toml"), &modified).unwrap();
            let restored = restore_config(&dir);
            let after_restore = fs::read_to_string(dir.join("config.toml")).unwrap();
            let _ = fs::remove_dir_all(&dir);

            proptest::prop_assert_eq!(inspected.unwrap(), ConfigStatus::Clean);
            proptest::prop_assert_eq!(hb.unwrap(), HandBack::Ineligible);
            proptest::prop_assert_eq!(after_hb, cfg);
            proptest::prop_assert!(restored.is_err());
            proptest::prop_assert_eq!(after_restore, modified);
        }
    }

    #[test]
    fn expect_codex_toml_install_and_restore_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "switcher-codex-expect-{}",
            switcher_core::fs_util::random_hex::<8>().unwrap()
        ));
        fs::create_dir_all(&dir).unwrap();
        let initial = "model = \"gpt-5\"\nmodel_provider = \"openai\"\n\n[projects.\"/demo\"]\ntrust_level = \"trusted\"\n";
        fs::write(dir.join("config.toml"), initial).unwrap();

        install_config(&dir).unwrap();
        let installed = fs::read_to_string(dir.join("config.toml")).unwrap();
        restore_config(&dir).unwrap();
        let restored = fs::read_to_string(dir.join("config.toml")).unwrap();
        let _ = fs::remove_dir_all(&dir);

        let actual = format!("=== installed ===\n{installed}\n=== restored ===\n{restored}");
        expect_test::expect![[r#"
            === installed ===
            model = "gpt-5"
            model_provider = "switcher"

            [projects."/demo"]
            trust_level = "trusted"

            # switcher-codex-v1 ["\"openai\"",false]
            [model_providers.switcher]
            name = "Switcher"
            base_url = "http://127.0.0.1:8787/codex/v1"
            wire_api = "responses"
            requires_openai_auth = true

            === restored ===
            model = "gpt-5"
            model_provider = "openai"

            [projects."/demo"]
            trust_level = "trusted"
        "#]]
        .assert_eq(&actual);
    }
}
