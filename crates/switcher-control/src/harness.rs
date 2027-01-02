use super::*;
use crate::usage::{QuotaEvent, QuotaEventKind, QuotaKey};
use std::env;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::{
    io::Read,
    process::Command,
    time::{Duration, Instant},
};
use switcher_harness_antigravity::observe as agy;
use switcher_harness_antigravity::{
    launch,
    local::{LocalMode, LocalModeState},
};
use switcher_harness_claude::{
    observe::{parse_auth_status, Windows},
    profile as claude,
};
use switcher_harness_codex::{
    app_server as rpc,
    profile::{self, CodexProfile},
    setup::AuthStore,
    CodexError,
};
use switcher_harness_providers::{
    copilot::Copilot, gemini::Gemini, grok::Grok, opencode::OpenCodeGo, HarnessAdapter,
};
use switcher_harness_providers::{
    copilot::{BillingRoute, CopilotUsage},
    gemini::{GeminiEligibility, GeminiUsage},
    grok::GrokUsage,
    opencode::GoUsage,
    AdapterError,
};
use switcher_launch::{EnvPatch, HarnessName, ResolvedTarget, TargetResolver};
use switcher_state::SnapshotReader;

pub(super) fn profile_root(db: &Path) -> PathBuf {
    env::var_os("SWITCHER_PROFILE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| db.parent().unwrap_or(Path::new(".")).join("profiles"))
}

fn directory(db: &Path, p: Provider, id: &AccountId, binding: &str) -> Option<PathBuf> {
    let path = if let Some(path) = binding.strip_prefix("profile:") {
        PathBuf::from(path)
    } else if binding == format!("harness:{}:{}", p.as_str(), id.as_str())
        && !matches!(id.as_str(), "." | "..")
        && !id.as_str().contains('/')
    {
        profile_root(db).join(p.as_str()).join(id.as_str())
    } else {
        return None;
    };
    checked_profile(path)
}

pub(super) fn checked_profile(path: PathBuf) -> Option<PathBuf> {
    let meta = path.symlink_metadata().ok()?;
    // SAFETY: geteuid takes no arguments.
    let uid = unsafe { libc::geteuid() };
    (path.is_absolute()
        && meta.is_dir()
        && meta.mode() & 0o500 == 0o500
        && meta.uid() == uid
        && meta.mode() & 0o022 == 0
        && path.canonicalize().ok()? == path)
        .then_some(path)
}

/// Read one committed selection. Never initialize a missing DB or create a profile on launch.
pub fn launch_env(
    db: &Path,
    name: HarnessName,
    args: &[OsString],
) -> std::result::Result<Option<EnvPatch>, String> {
    let p = match name {
        HarnessName::Codex => Provider::Codex,
        HarnessName::Claude => Provider::Claude,
        HarnessName::Grok => Provider::Grok,
        HarnessName::Antigravity => Provider::Antigravity,
        HarnessName::OpenCode => Provider::OpenCode,
        HarnessName::Gemini => Provider::Gemini,
        HarnessName::Copilot => Provider::Copilot,
    };
    match db.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot inspect Switcher database: {e}")),
        Ok(m) if !m.is_file() => return Err("invalid Switcher database file".into()),
        _ => (),
    }
    let invalid = |e: StateError| format!("cannot read Switcher selection: {e}");
    let mut reader = SnapshotReader::open(db).map_err(invalid)?;
    let setting = |key| reader.setting(key).map_err(invalid);
    if setting("handed_back")?.as_deref() == Some("true")
        || (p == Provider::Codex && setting("codex.managed")?.as_deref() == Some("false"))
        || (p == Provider::Antigravity && setting("agy.mode")?.as_deref() != Some("multi"))
    {
        return Ok(None);
    }
    let selection = reader.read_selection(p).map_err(invalid)?;
    let Some(id) = selection.active else {
        return Ok(None);
    };
    let binding = selection
        .binding_ref
        .ok_or("managed account is missing its profile binding")?;
    if binding.starts_with("local:") {
        return Err(
            "unverified local account, sign in with the official harness or import a profile"
                .into(),
        );
    }
    let home = directory(db, p, &id, &binding)
        .ok_or("managed profile directory is invalid, missing or unsafe")?;
    profile_patch(p, &home, args, true).map(Some)
}

fn profile_patch(
    p: Provider,
    home: &Path,
    args: &[OsString],
    caller: bool,
) -> std::result::Result<EnvPatch, String> {
    Ok(match p {
        Provider::Codex => profile::env_patch(
            home,
            if caller {
                env::var_os("CODEX_HOME")
            } else {
                None
            }
            .as_deref()
            .map(Path::new),
            home,
        )
        .map_err(|_| "conflicting caller CODEX_HOME")?,
        Provider::Claude => claude::Profile::Isolated(home.to_owned())
            .env_patch(
                claude::Mode::from_args(args),
                if caller {
                    env::var_os(claude::CONFIG_DIR)
                } else {
                    None
                }
                .as_deref(),
            )
            .map_err(|e| e.to_string())?,
        Provider::Antigravity => launch::env_patch(home, args),
        Provider::Grok => Grok::env_patch(home),
        Provider::Gemini => Gemini::env_patch(home),
        Provider::OpenCode => {
            let mut env = OpenCodeGo::env_patch(home);
            // OpenCode itself appends "opencode" to XDG_DATA_HOME.
            if home.ends_with(".local/share/opencode") {
                env.set("XDG_DATA_HOME", home.parent().unwrap());
            }
            env
        }
        Provider::Copilot => Copilot::env_patch(home),
    })
}

fn unavailable() -> Error {
    Error::new(
        409,
        "official harness binary and managed profile required for this operation",
    )
}

fn executable(p: Provider) -> Result<ResolvedTarget> {
    let configured = env::var_os(format!("SWITCHER_{}_BIN", p.as_str().to_ascii_uppercase()))
        .or_else(|| {
            if p == Provider::Antigravity {
                env::var_os("SWITCHER_AGY_BIN")
            } else {
                None
            }
        });
    let path = env::var_os("PATH");
    if configured.is_none() && path.is_none() {
        return Err(unavailable());
    }
    TargetResolver::for_current_process()
        .and_then(|r| {
            r.resolve_target(
                if p == Provider::Antigravity {
                    "agy"
                } else {
                    p.as_str()
                }
                .as_ref(),
                configured.as_deref().map(Path::new),
                path.as_deref(),
            )
        })
        .map_err(|_| unavailable())
}

impl From<CodexError> for Error {
    fn from(e: CodexError) -> Self {
        Self::new(409, format!("official Codex adapter: {e}"))
    }
}

struct Codex {
    profile: CodexProfile,
    server: rpc::AppServer,
}

impl Codex {
    fn open(db: &Path, a: &AccountRecord, binding: &str) -> Result<Self> {
        let home = directory(db, Provider::Codex, &a.id, binding).ok_or_else(unavailable)?;
        let profile = CodexProfile {
            home,
            account: a.id.clone(),
            native_account_id: a.native_account_id.clone(),
            revision: a.account_revision,
            auth_store: AuthStore::Unknown,
        };
        // RPC deadlines apply per call. Initialization, identity, limits
        // and (only on a confirmed reset) consumption share ten seconds.
        let server =
            rpc::AppServer::spawn(executable(Provider::Codex)?.path(), &profile, TIMEOUT / 4)?;
        Ok(Self { profile, server })
    }

    fn observe(&mut self) -> Result<(rpc::ObservedAccount, rpc::RateLimits)> {
        let (account, limits) = self.server.identity_and_limits()?;
        let account = account.ok_or(CodexError::IdentityMismatch)?;
        if account.id.is_none()
            || (self.profile.native_account_id.is_some()
                && self.profile.native_account_id != account.id)
        {
            return Err(CodexError::IdentityMismatch.into());
        }
        Ok((account, limits))
    }
}

impl Codex {
    fn consume_reset(&mut self, credit_id: &str, idempotency_key: &str) -> ResetReceipt {
        use rpc::ResetOutcome::*;
        let result = self.server.consume_reset_credit(rpc::ResetAttempt {
            native_account_id: self
                .profile
                .native_account_id
                .as_deref()
                .unwrap_or_default(),
            credit_id,
            kind: "codexRateLimits",
            idempotency_key,
            authorization: rpc::Authorization::Confirmed,
        });
        match result.map(|r| r.outcome) {
            Ok(Reset) => ResetReceipt::Redeemed,
            Ok(AlreadyRedeemed) => ResetReceipt::AlreadyRedeemed,
            Ok(NoCredit | NothingToReset)
            | Err(
                CodexError::UnauthorizedReset
                | CodexError::IdentityMismatch
                | CodexError::Rpc(-32601 | -32602),
            ) => ResetReceipt::Rejected,
            Err(_) => ResetReceipt::Unknown,
        }
    }
}

const RESET_JOURNAL: &str = "continuity.reset_attempts.v1";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResetReceipt {
    Unknown,
    Redeemed,
    AlreadyRedeemed,
    Rejected,
}

impl ResetReceipt {
    fn label(self) -> &'static str {
        match self {
            Self::Unknown => "pending",
            Self::Redeemed => "redeemed",
            Self::AlreadyRedeemed => "already_redeemed",
            Self::Rejected => "rejected",
        }
    }

    fn read(v: &Value) -> Result<Self> {
        match v["receipt"].as_str() {
            Some("pending") => Ok(Self::Unknown),
            Some("redeemed") => Ok(Self::Redeemed),
            Some("already_redeemed") => Ok(Self::AlreadyRedeemed),
            Some("rejected") => Ok(Self::Rejected),
            _ => Err("invalid reset receipt".into()),
        }
    }
}

fn read_reset_journal(store: &StateStore) -> Result<Vec<Value>> {
    let settings = store.get_settings()?;
    serde_json::from_str(settings.get(RESET_JOURNAL).map_or("[]", String::as_str))
        .map_err(|_| "invalid reset journal".into())
}

fn reserve_reset(
    store: &mut StateStore,
    binding: &Value,
    a: &AccountRecord,
    credit_id: &str,
    key: &str,
) -> Result<(ResetReceipt, bool)> {
    let mut entries = read_reset_journal(store)?;
    for entry in &entries {
        let b = &entry["binding"];
        let receipt = ResetReceipt::read(entry)?;
        if b == binding {
            return Ok((receipt, false));
        }
        if b["attempt"] == key || b["key"] == key {
            return Err("reset attempt or key conflict".into());
        }
        if b["provider"] == "codex"
            && b["account"] == a.id.as_str()
            && (receipt == ResetReceipt::Unknown
                || (receipt != ResetReceipt::Rejected && b["credit"] == credit_id))
        {
            return Err("pending reset or spent credit".into());
        }
    }
    let state = store.load_provider_state(Provider::Codex)?;
    let current = state.account(&a.id).ok_or("unknown account")?;
    if current.inactive
        || !current.has_binding
        || current.health.needs_relogin
        || current.account_revision != a.account_revision
        || current.quota_revision != a.quota_revision
        || current.reset_state.pending_reset
        || !current.reset_state.banked_reset_available
    {
        return Err("stale or ineligible reset".into());
    }
    entries
        .push(json!({"binding": binding, "receipt": ResetReceipt::Unknown.label(), "at": now().0}));
    store.set_setting(RESET_JOURNAL, Value::Array(entries))?;
    Ok((ResetReceipt::Unknown, true))
}

fn acknowledge_reset(
    store: &mut StateStore,
    binding: &Value,
    receipt: ResetReceipt,
) -> Result<ResetReceipt> {
    let mut entries = read_reset_journal(store)?;
    let entry = entries
        .iter_mut()
        .find(|e| &e["binding"] == binding)
        .ok_or("unmatched reset receipt")?;
    let existing = ResetReceipt::read(entry)?;
    if existing != ResetReceipt::Unknown || receipt == ResetReceipt::Unknown {
        return Ok(existing);
    }
    entry["receipt"] = json!(receipt.label());
    store.set_setting(RESET_JOURNAL, Value::Array(entries))?;
    Ok(receipt)
}

const TIMEOUT: Duration = Duration::from_secs(10);
const CAPTURE: usize = 64 * 1024;

// A nonblocking pipe avoids a blocking wait on a descendant that inherited
// stdout. Login also merges stderr because some CLIs prompt there.
pub(super) struct Process {
    child: Option<std::process::Child>,
    pipe: std::os::unix::net::UnixStream,
    pub output: Vec<u8>,
    login: bool,
}
impl Process {
    pub fn spawn(mut command: Command, login: bool) -> Result<Self> {
        use std::os::{fd::OwnedFd, unix::process::CommandExt};
        use std::process::Stdio;
        let (pipe, writer) = std::os::unix::net::UnixStream::pair()?;
        pipe.set_nonblocking(true)?;
        if login {
            command.stderr(OwnedFd::from(writer.try_clone()?));
        } else {
            command.stderr(Stdio::null());
        }
        let child = command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(OwnedFd::from(writer))
            .spawn()?;
        Ok(Self {
            child: Some(child),
            pipe,
            output: vec![],
            login,
        })
    }
    fn drain(&mut self) -> io::Result<()> {
        let mut buf = [0; 4096];
        for _ in 0..32 {
            match self.pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if !self.login && self.output.len() + n > CAPTURE {
                        return Err(io::Error::other("harness output too large"));
                    }
                    self.output
                        .extend_from_slice(&buf[..n.min(CAPTURE - self.output.len())]);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    pub fn poll(&mut self) -> io::Result<Option<bool>> {
        self.drain()?;
        let Some(status) = self.child.as_mut().unwrap().try_wait()? else {
            return Ok(None);
        };
        self.child = None;
        self.drain()?;
        Ok(Some(status.success()))
    }
    fn signal(child: &std::process::Child, signal: i32) {
        // SAFETY: process_group(0) gave this unreaped child its own group.
        unsafe {
            libc::kill(-(child.id() as i32), signal);
        }
    }
    pub fn cancel(mut self) {
        if let Some(mut child) = self.child.take() {
            Self::signal(&child, libc::SIGTERM);
            std::thread::sleep(Duration::from_millis(200));
            Self::signal(&child, libc::SIGKILL);
            let _ = child.wait();
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            Self::signal(child, libc::SIGKILL);
            let _ = child.wait();
        }
    }
}

pub(super) fn command(p: Provider, home: &Path) -> Result<Command> {
    let mut cmd = Command::new(executable(p)?.path());
    cmd.current_dir(home);
    for key in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
    ] {
        cmd.env_remove(key);
    }
    profile_patch(p, home, &[], false)
        .map_err(|e| Error::new(409, e))?
        .apply(&mut cmd);
    Ok(cmd)
}

fn report(mut cmd: Command, args: &[&str], deadline: Instant) -> Result<Vec<u8>> {
    if Instant::now() >= deadline {
        return Err(Error::new(409, "official harness report timed out"));
    }
    cmd.args(args);
    let mut process = Process::spawn(cmd, false)?;
    while Instant::now() < deadline {
        match process.poll()? {
            Some(true) => return Ok(std::mem::take(&mut process.output)),
            Some(false) => return Err(Error::new(409, "official harness report failed")),
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    Err(Error::new(409, "official harness report timed out"))
}

struct Probe {
    db: PathBuf,
    p: Provider,
    a: AccountRecord,
    binding: String,
    provider_revision: Revision,
    other: bool,
}

#[derive(Default)]
struct Report {
    native: Option<String>,
    windows: Vec<UsageWindow>,
    plan: PlanTier,
    credit: Option<String>,
    at: Option<Timestamp>,
}

impl From<AdapterError> for Error {
    fn from(e: AdapterError) -> Self {
        Self::new(409, e.to_string())
    }
}

fn claude_windows(home: &Path, report: &mut Report) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    for name in [
        ".switcher-claude-statusline.json",
        ".switcher-windows.json",
        "switcher-claude-statusline",
    ] {
        let path = home.join(name);
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return Err(Error::new(409, "unsafe Claude statusline snapshot")),
        };
        let m = file.metadata()?;
        if !m.is_file() || m.nlink() != 1 || m.len() > CAPTURE as u64 {
            return Err(Error::new(409, "invalid Claude statusline snapshot"));
        }
        let mut bytes = Vec::new();
        file.take(CAPTURE as u64 + 1).read_to_end(&mut bytes)?;
        let w = Windows::parse(&bytes)
            .map_err(|_| Error::new(409, "invalid Claude statusline snapshot"))?;
        report.windows = [w.five_hour, w.seven_day, w.fable]
            .into_iter()
            .flatten()
            .collect();
        report.at = Some(Timestamp(m.mtime().min(now().0)));
        break;
    }
    Ok(())
}

// The adapter's login_status uses the native HOME and its profile-aware
// runners are private. Share the public parsers and one deadline across
// both agy commands, including when a CLI descendant inherits stdout.
fn agy_report(
    home: Option<&Path>,
    expected: Option<&str>,
    other: bool,
) -> Result<(AccountId, agy::Usage)> {
    let deadline = Instant::now() + TIMEOUT;
    let cmd = || match home {
        Some(dir) => command(Provider::Antigravity, dir),
        None => Ok(Command::new(executable(Provider::Antigravity)?.path())),
    };
    let login = report(cmd()?, &["login", "--status"], deadline)?;
    let id = agy::parse_login(&login)
        .map_err(|_| unavailable())?
        .ok_or_else(unavailable)?;
    if expected.is_some_and(|expected| expected != id.as_str()) {
        return Err(Error::new(409, "Antigravity login identity changed"));
    }
    let bytes = report(cmd()?, &["usage", "--json"], deadline)?;
    Ok((
        id,
        agy::Usage::parse(&bytes, now(), other).map_err(|_| unavailable())?,
    ))
}

fn grouped(usage: agy::Usage) -> Vec<UsageWindow> {
    let mut windows = Vec::new();
    let mut add = |name: String, obs: Observation<agy::Quota>| {
        if let Some((q, _)) = obs.parts() {
            windows.push(UsageWindow {
                kind: WindowKind::ModelSpecific(name),
                used_percent: q.used_percent,
                resets_at: q.resets_at,
            });
        }
    };
    for (name, g) in [("Gemini", usage.gemini), ("Claude/GPT", usage.claude_gpt)] {
        add(format!("{name} 5h"), g.five_hour);
        add(format!("{name} weekly"), g.weekly);
    }
    for (name, q) in usage.other {
        add(name, q);
    }
    windows
}

impl Probe {
    fn check(&self, s: &mut Service) -> Result<()> {
        s.ensure_running()?;
        let state = s.store.load_provider_state(self.p)?;
        if state.revision != self.provider_revision
            || (self.p == Provider::Antigravity
                && (s.settings()?["antigravity_other_models"] == true) != self.other)
            || !state.account(&self.a.id).is_some_and(|a| {
                !a.inactive
                    && a.account_revision == self.a.account_revision
                    && a.quota_revision == self.a.quota_revision
            })
            || s.store.binding(&self.a.id)?.as_ref() != Some(&self.binding)
        {
            return Err(Error::new(409, "account changed during harness operation"));
        }
        Ok(())
    }

    fn observe(&self) -> Result<Report> {
        let home =
            directory(&self.db, self.p, &self.a.id, &self.binding).ok_or_else(unavailable)?;
        let deadline = Instant::now() + TIMEOUT;
        let mut r = Report::default();
        match self.p {
            Provider::Codex => {
                let (account, limits) = Codex::open(&self.db, &self.a, &self.binding)?.observe()?;
                r.native = account.id;
                r.plan = account.plan;
                r.windows = limits.windows().cloned().collect();
                r.credit = limits
                    .resets
                    .credits
                    .iter()
                    .flatten()
                    .find(|c| {
                        c.status == "available"
                            && c.kind == "codexRateLimits"
                            && limits.resets.available_count != Some(0)
                            && c.expires_at.is_none_or(|t| t > now())
                    })
                    .map(|c| c.id.clone());
            }
            Provider::Claude => {
                let bytes = report(
                    command(self.p, &home)?,
                    &["auth", "status", "--json"],
                    deadline,
                )?;
                let status = parse_auth_status(&bytes).map_err(|_| unavailable())?;
                if status.logged_in != Some(true)
                    || status.config_directory.as_ref().is_some_and(|d| d != &home)
                {
                    return Err(Error::new(409, "Claude login identity not verified"));
                }
                r.native = status.account_id.or(status.email);
                r.plan = status
                    .plan
                    .as_deref()
                    .map(PlanTier::from_label)
                    .unwrap_or_default();
                claude_windows(&home, &mut r)?;
            }
            Provider::Antigravity => {
                let (id, usage) =
                    agy_report(Some(&home), self.a.native_account_id.as_deref(), self.other)?;
                r.native = Some(id.as_str().to_owned());
                r.windows = grouped(usage);
            }
            _ => {
                let bytes = report(command(self.p, &home)?, &["usage", "--json"], deadline)?;
                self.parse_meters(&bytes, &mut r)?;
            }
        }
        self.verify(r.native.as_deref())?;
        if r.windows.is_empty() && self.p != Provider::Claude {
            return Err(Error::new(409, "official harness returned no windows"));
        }
        Ok(r)
    }

    fn verify(&self, native: Option<&str>) -> Result<()> {
        if native.is_none()
            || self
                .a
                .native_account_id
                .as_deref()
                .is_some_and(|id| Some(id) != native)
        {
            return Err(Error::new(
                409,
                "official harness account identity not verified",
            ));
        }
        Ok(())
    }

    fn parse_meters(&self, bytes: &[u8], r: &mut Report) -> Result<()> {
        // The adapter parsers require a typed Profile even for an imported
        // directory. Keep their XDG layout separate from the native store.
        let root = private_root(&self.db)?;
        let id = self.a.id.clone();
        match self.p {
            Provider::Grok => {
                let usage = GrokUsage::parse(&Grok::profile(&root, id)?, bytes)?;
                r.windows = usage.billing_window().into_iter().collect();
                r.native = usage.account;
            }
            Provider::OpenCode => {
                let usage = GoUsage::parse(&OpenCodeGo::profile(&root, id)?, bytes)?;
                r.windows = usage.windows().collect();
                r.native = usage.account;
            }
            Provider::Gemini => {
                let usage = GeminiUsage::parse(&Gemini::profile(&root, id)?, bytes)?;
                if usage.entitlement.is_some_and(|tier| {
                    tier.eligibility(now()) == GeminiEligibility::BlockedByConsumerCutoff
                }) {
                    return Err(AdapterError::ConsumerCutoff.into());
                }
                r.native = usage.account;
                r.windows = usage
                    .groups
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|(name, g)| g.meter.window(WindowKind::ModelSpecific(name)))
                    .collect();
            }
            Provider::Copilot => {
                let usage = CopilotUsage::parse(&Copilot::profile(&root, id)?, bytes)?;
                r.native = usage.account;
                if let BillingRoute::Subscription(m) = usage.route {
                    r.windows = [
                        ("Chat", m.chat),
                        ("Completions", m.completions),
                        ("Premium Requests", m.premium_requests),
                    ]
                    .into_iter()
                    .filter_map(|(name, m)| m?.window(WindowKind::ModelSpecific(name.into())))
                    .collect();
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn refresh(self, access: &mut Access<'_>) -> Result<Value> {
        let report = self.observe()?;
        access.with(|s| {
            self.check(s)?;
            s.commit_observation(&self, report)
        })
    }
}

pub(super) fn private_root(db: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let root = profile_root(db);
    if !root.is_absolute() {
        return Err("expected absolute profile root".into());
    }
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&root)?;
    checked_profile(root).ok_or_else(|| Error::new(409, "unsafe profile root"))
}

impl Service {
    pub(super) fn profile_home(&self, p: Provider, id: &AccountId) -> Result<PathBuf> {
        let binding = self.store.binding(id)?.ok_or_else(unavailable)?;
        directory(self.store.path(), p, id, &binding).ok_or_else(unavailable)
    }

    fn probe(&self, state: &ProviderPolicyState, a: &AccountRecord) -> Result<Probe> {
        if a.inactive {
            return Err(Error::new(409, "account inactive"));
        }
        Ok(Probe {
            db: self.store.path().to_owned(),
            p: state.provider,
            provider_revision: state.revision,
            a: a.clone(),
            binding: self.store.binding(&a.id)?.ok_or_else(unavailable)?,
            other: self.settings()?["antigravity_other_models"] == true,
        })
    }

    pub(super) fn test_codex(&mut self) -> Result<Value> {
        let state = self.store.load_provider_state(Provider::Codex)?;
        let a = state
            .active
            .as_ref()
            .and_then(|id| state.account(id))
            .ok_or_else(unavailable)?;
        let probe = self.probe(&state, a)?;
        self.submit(move |mut access| {
            Codex::open(&probe.db, &probe.a, &probe.binding)?.observe()?;
            access.with(|s| probe.check(s))?;
            Ok(json!({
                "account_id": probe.a.id.as_str(),
                "identity_verified": true,
                "probe": "account and rate limits"
            }))
        })
    }

    pub(super) fn refresh_all(&mut self) -> Result<Value> {
        let mut accounts = vec![];
        for p in Provider::ALL {
            for a in self
                .store
                .load_provider_state(p)?
                .accounts
                .into_iter()
                .filter(|a| !a.inactive)
            {
                accounts.push((p, a.id));
            }
        }
        self.submit(move |mut access| {
            let mut refreshed = vec![];
            let mut failures = vec![];
            for (p, id) in accounts {
                // Earlier observations can change the provider revision and
                // active selection. Snapshot each account just before its probe.
                let probe = access.with(|s| {
                    s.ensure_running()?;
                    let state = s.store.load_provider_state(p)?;
                    s.probe(&state, state.account(&id).ok_or(StateError::NotFound)?)
                });
                match probe.and_then(|probe| probe.refresh(&mut access)) {
                    Ok(value) => refreshed.push(value),
                    Err(e) => {
                        access.with(|s| s.ensure_running())?;
                        failures.push(json!({"id":id.as_str(),"error":e.message}));
                    }
                }
            }
            if refreshed.is_empty() {
                return Err(failures
                    .first()
                    .and_then(|f| f["error"].as_str())
                    .map_or_else(unavailable, |msg| Error::new(409, msg)));
            }
            Ok(json!({"refreshed":refreshed,"failures":failures}))
        })
    }

    pub(super) fn refresh(
        &mut self,
        state: &ProviderPolicyState,
        a: &AccountRecord,
    ) -> Result<Value> {
        let probe = self.probe(state, a)?;
        self.submit(move |mut access| probe.refresh(&mut access))
    }

    fn commit_observation(&mut self, probe: &Probe, report: Report) -> Result<Value> {
        let (p, a) = (probe.p, &probe.a);
        let at = report.at.unwrap_or_else(now);
        let recorded = !report.windows.is_empty()
            && self
                .store
                .record_observation(&a.id, a.account_revision, &report.windows, at)?;
        let mut updated = self
            .store
            .load_provider_state(p)?
            .account(&a.id)
            .ok_or(StateError::NotFound)?
            .clone();
        let original = updated.clone();
        if updated.native_account_id.is_none() {
            updated.native_account_id = report.native;
        }
        if report.plan != PlanTier::Unknown {
            updated.plan_tier = report.plan;
        }
        if recorded && p == Provider::Codex {
            updated.reset_state.banked_reset_available = report.credit.is_some();
            self.store.set_setting(
                &format!("credit.{}", a.id.as_str()),
                report.credit.unwrap_or_default(),
            )?;
        }
        if updated != original {
            self.store
                .upsert_account(p, &updated, Some(&probe.binding))?;
        }
        if recorded {
            for w in report.windows {
                self.archive()?
                    .record_quota(
                        &QuotaKey {
                            provider: p,
                            account: a.id.clone(),
                            window: w.kind.clone(),
                        },
                        at,
                        Some(&w),
                    )
                    .map_err(|_| Error::new(500, "usage archive operation failed"))?;
            }
            let state = self.store.load_provider_state(p)?;
            let time = now();
            if let Decision::Switch {
                next,
                cooldown_until,
                ..
            } = decide_on_observation(&state, time, &accounts::day_ends(&state)?)
            {
                self.store
                    .commit_auto_switch(p, state.revision, &next, cooldown_until)?;
                if let Some(from) = state.active {
                    self.archive()?
                        .record_event(&QuotaEvent {
                            provider: p,
                            at: time,
                            account: from,
                            kind: QuotaEventKind::Switch { to: next },
                        })
                        .map_err(|_| Error::new(500, "usage archive operation failed"))?;
                }
            }
        }
        let mut view = self.account_view(p, &a.id)?;
        view["identity_verified"] = json!(true);
        view["usage_refreshed"] = json!(recorded);
        Ok(view)
    }
    pub(super) fn reset(
        &mut self,
        state: &ProviderPolicyState,
        a: &AccountRecord,
        body: &Value,
    ) -> Result<Value> {
        let p = state.provider;
        confirmed(body)?;
        if p != Provider::Codex {
            return Err(Error::new(
                409,
                "no official reset adapter configured for this provider",
            ));
        }
        let requested = body
            .get("credit_id")
            .ok_or("credit_id required for reset confirmation")?;
        let Some(quota_rev) = body.get("quota_revision").and_then(Value::as_u64) else {
            return Err("quota_revision required for reset confirmation".into());
        };
        let Some(account_rev) = body.get("account_revision").and_then(Value::as_u64) else {
            return Err("account_revision required for reset confirmation".into());
        };
        if quota_rev != a.quota_revision.0 || account_rev != a.account_revision.0 {
            return Err(Error::new(409, "stale reset confirmation"));
        }
        if a.inactive || a.health.needs_relogin {
            return Err(Error::new(409, "account unavailable for reset"));
        }

        a.native_account_id.as_deref().ok_or_else(unavailable)?;
        let settings = self.store.get_settings()?;
        let credit = settings
            .get(&format!("credit.{}", a.id.as_str()))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                Error::new(
                    409,
                    "refresh with the official harness to observe an available Codex reset credit first",
                )
            })?;
        if requested != credit
            || body
                .get("kind")
                .is_some_and(|v| v != "codexRateLimits" && v != "weekly")
        {
            return Err(Error::new(409, "credit or kind changed"));
        }
        let key = body
            .get("idempotency_key")
            .map(string)
            .transpose()?
            .map_or_else(|| format!("codex:{}:{credit}", a.id.as_str()), String::from);
        if key.len() > 256 || credit.len() > 256 {
            return Err("unconfirmed or invalid reset".into());
        }
        let credit_id = credit.clone();
        let binding = json!({
            "attempt": key,
            "key": key,
            "provider": p.as_str(),
            "account": a.id.as_str(),
            "credit": credit_id,
            "kind": "weekly",
            "account_revision": a.account_revision.0,
            "quota_revision": a.quota_revision.0,
            "automatic": false,
        });
        let probe = self.probe(state, a)?;
        self.submit(move |mut access| {
            let mut codex = Codex::open(&probe.db, &probe.a, &probe.binding)?;
            let (mut receipt, reserved) = access.with(|s| {
                probe.check(s)?;
                let credit_key = format!("credit.{}", probe.a.id.as_str());
                if s.store.get_settings()?.get(&credit_key) != Some(&credit_id) {
                    return Err(Error::new(409, "credit changed"));
                }
                reserve_reset(&mut s.store, &binding, &probe.a, &credit_id, &key)
            })?;
            if reserved {
                receipt = codex.consume_reset(&credit_id, &key);
                receipt = access.with(|s| acknowledge_reset(&mut s.store, &binding, receipt))?;
            }
            match receipt {
                ResetReceipt::Unknown => Err(Error::new(
                    409,
                    "official reset receipt unknown, further spending blocked",
                )),
                ResetReceipt::Rejected => Err(Error::new(409, "official harness rejected reset")),
                _ => Ok(json!({
                    "account_id": probe.a.id.as_str(),
                    "receipt": format!("{receipt:?}"),
                    "windows_verified": false,
                    "idempotency_key": key,
                })),
            }
        })
    }
    pub(super) fn hub(&mut self, method: &str, path: &str, body: &Value) -> Result<Value> {
        let mut request = body.clone();
        let path = if method == "POST" && path == "/v0/management/quota" {
            if let Some(fields) = request.as_object_mut() {
                fields.entry("operation").or_insert(json!("quota"));
            }
            "/v0/management/api-call"
        } else {
            path
        };
        let query = match (method, path) {
            ("GET", "/v0/management/auth-files") => {
                let files: Vec<_> = self
                    .store
                    .account_identities()?
                    .into_iter()
                    .map(|(p, id, email)| {
                        json!({"provider": p.as_str(), "id": id.as_str(), "email": email})
                    })
                    .collect();
                return Ok(json!({"files": files}));
            }
            ("POST", "/v0/management/reset-quota") => false,
            ("POST", "/v0/management/api-call") => true,
            _ => return Err(missing()),
        };
        let forbidden = || Error::new(403, "only official harness quota operations are allowed");
        let fields = request.as_object().ok_or_else(forbidden)?;
        if fields.len() != 1 + usize::from(query) || (query && request["operation"] != "quota") {
            return Err(forbidden());
        }
        let (p, id, _) = self
            .store
            .account_identities()?
            .into_iter()
            .find(|(_, id, _)| request["account_id"] == id.as_str())
            .ok_or_else(forbidden)?;
        let state = self.store.load_provider_state(p)?;
        let account = state.account(&id).ok_or_else(unavailable)?;
        if !query {
            if account.exhausted_until.is_some() {
                let binding = self.store.binding(&id)?.ok_or_else(unavailable)?;
                if self.store.account_for_binding(p, &binding)?.as_ref() != Some(&id) {
                    return Err(unavailable());
                }
                let mut updated = account.clone();
                updated.exhausted_until = None;
                self.store.upsert_account(p, &updated, Some(&binding))?;
            }
            return Ok(json!({"account_id": id.as_str(), "local_exhaustion_cleared": true}));
        }
        if account.inactive || !account.has_binding || account.health.needs_relogin {
            return Err(unavailable());
        }
        let probe = self.probe(&state, account)?;
        self.submit(move |mut access| {
            let report = probe.observe()?;
            access.with(|s| probe.check(s))?;
            let windows = report
                .windows
                .iter()
                .map(|w| {
                    let mut value = accounts::window(w);
                    let model = value.as_object_mut().unwrap().remove("model").unwrap();
                    if !model.is_null() {
                        value["kind"] = model;
                    }
                    value
                })
                .collect::<Vec<_>>();
            Ok(json!({"windows": windows}))
        })
    }

    pub(super) fn antigravity(
        &mut self,
        method: &str,
        rest: &[&str],
        body: &Value,
    ) -> Result<Value> {
        use LocalModeState::*;
        let settings = self.store.get_settings()?;
        let mut mode = LocalMode::restore(match settings.get("agy.mode").map(String::as_str) {
            Some("multi") => Enabled {
                multi_account: true,
            },
            Some("local") => Enabled {
                multi_account: false,
            },
            Some("disabled") => Disabled,
            Some("dismissed") => Dismissed,
            _ => Unprompted,
        });
        let mut usage = settings
            .get("agy.usage")
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
        match (method, rest) {
            ("GET", []) => (),
            ("POST", ["enable"]) => mode.enable(),
            ("POST", ["disable"]) => mode.disable(),
            ("POST", ["mode"]) => {
                let multi = match string(&body["mode"])? {
                    "multi" => {
                        confirmed(body)?;
                        true
                    }
                    "local" => false,
                    _ => return Err("only official harness local or multi mode supported".into()),
                };
                mode.enable();
                mode.set_multi_account(multi)?;
            }
            ("POST", ["sync" | "dismiss"]) => {
                let sync = rest == ["sync"];
                let revision = self.store.revision()?;
                let other = self.settings()?["antigravity_other_models"] == true;
                let multi = matches!(
                    mode.state(),
                    Enabled {
                        multi_account: true
                    }
                );
                let mut home = None;
                let mut native = None;
                if sync && multi {
                    let state = self.store.load_provider_state(Provider::Antigravity)?;
                    if let Some(a) = state.active.as_ref().and_then(|id| state.account(id)) {
                        home = Some(self.profile_home(state.provider, &a.id)?);
                        native = a.native_account_id.clone();
                    }
                }
                return self.submit(move |mut access| {
                    let (state, usage) = if sync {
                        if !matches!(mode.state(), Enabled { .. }) {
                            return Err(Error::new(409, "Antigravity local mode is disabled"));
                        }
                        let (id, report) = agy_report(home.as_deref(), native.as_deref(), other)?;
                        let observed = json!({
                            "account_id":id.as_str(),
                            "status_line":report.status_line(),
                            "observed_at":now().0
                        });
                        (if multi { "multi" } else { "local" }, observed.to_string())
                    } else {
                        let cmd = Command::new(executable(Provider::Antigravity)?.path());
                        let bytes = report(cmd, &["login", "--status"], Instant::now() + TIMEOUT)?;
                        mode.offer(agy::parse_login(&bytes).map_err(|_| unavailable())?);
                        mode.dismiss()
                            .map_err(|_| Error::new(409, "no Antigravity offer to dismiss"))?;
                        ("dismissed", String::new())
                    };
                    access.with(|s| {
                        s.ensure_running()?;
                        if s.store.revision()? != revision {
                            return Err(Error::new(409, "Antigravity state changed"));
                        }
                        s.store.set_settings(&[
                            ("agy.usage", usage),
                            ("agy.mode", state.to_owned()),
                        ])?;
                        s.antigravity("GET", &[], &Value::Null)
                    })
                });
            }
            _ => return Err(missing()),
        }
        let state = match mode.state() {
            Enabled {
                multi_account: true,
            } => "multi",
            Enabled { .. } => "local",
            Disabled => "disabled",
            Dismissed => "dismissed",
            _ => "unprompted",
        };
        if method == "POST" {
            usage = None;
            self.store
                .set_settings(&[("agy.usage", String::new()), ("agy.mode", state.to_owned())])?;
        }
        Ok(json!({"mode":state,"enabled":matches!(mode.state(),Enabled{..}),"usage":usage}))
    }
}
