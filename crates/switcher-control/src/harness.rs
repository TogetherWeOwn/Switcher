use super::*;
use crate::adapters::{
    self, agy_env_patch, claude_env_patch, parse_agy_login, parse_claude_auth,
    parse_claude_windows, parse_provider_usage, provider_env_patch, AgyUsage, CLAUDE_CONFIG_DIR,
};
use crate::codex::{self, AppServer, CodexError, ResetOutcome};
use crate::usage::QuotaKey;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use switcher_core::launch::{resolve_target, EnvPatch};
use switcher_core::launch_cache::{read_launch_cache, CachedLaunch};
use switcher_core::SnapshotReader;

const RESET_JOURNAL: &str = "continuity.reset_attempts.v1";
const TIMEOUT: Duration = Duration::from_secs(10);
const CAPTURE: usize = 64 * 1024;

pub(super) fn profile_root(db: &Path) -> PathBuf {
    env::var_os("SWITCHER_PROFILE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| db.parent().unwrap_or(Path::new(".")).join("profiles"))
}

fn directory(db: &Path, p: Provider, id: &AccountId, binding: &str) -> Option<PathBuf> {
    let path = match AccountBinding::parse(binding)? {
        AccountBinding::ProfileDir(path) => path,
        AccountBinding::ManagedHarness {
            provider,
            id: bound_id,
        } if provider == p
            && bound_id == *id
            && !matches!(id.as_str(), "." | "..")
            && !id.as_str().contains('/') =>
        {
            profile_root(db).join(p.as_str()).join(id.as_str())
        }
        AccountBinding::ManagedHarness { .. } | AccountBinding::SimulatedLocal(_) => return None,
    };
    checked_profile(path)
}

pub(super) fn checked_profile(path: PathBuf) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .ok()?;
    let meta = file.metadata().ok()?;
    // SAFETY: geteuid takes no arguments.
    let uid = unsafe { libc::geteuid() };
    if !meta.is_dir()
        || meta.mode() & 0o500 != 0o500
        || meta.uid() != uid
        || meta.mode() & 0o022 != 0
    {
        return None;
    }
    let canonical = match fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())) {
        Ok(target) => target,
        Err(e) if e.kind() == io::ErrorKind::NotFound => path.canonicalize().ok()?,
        Err(_) => return None,
    };
    (canonical == path).then_some(path)
}

/// Read one committed selection. Never initialize a missing DB or create a profile on launch.
pub fn launch_env(
    db: &Path,
    p: Provider,
    args: &[OsString],
) -> std::result::Result<Option<EnvPatch>, String> {
    match db.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot inspect Switcher database: {e}")),
        Ok(m) if !m.is_file() => return Err("invalid Switcher database file".into()),
        _ => (),
    }
    if let Some(launch) = read_launch_cache(db, p) {
        let path = match launch {
            CachedLaunch::Passthrough => return Ok(None),
            CachedLaunch::ProfileDir(path) => path,
            CachedLaunch::ManagedHarness(id) => profile_root(db).join(p.as_str()).join(id.as_str()),
        };
        let home = checked_profile(path)
            .ok_or("managed profile directory is invalid, missing or unsafe")?;
        return profile_patch(p, &home, args, true).map(Some);
    }
    let invalid = |e: StateError| format!("cannot read Switcher selection: {e}");
    let mut reader = SnapshotReader::open(db).map_err(invalid)?;
    let snap = reader.read_launch_snapshot(p).map_err(invalid)?;
    if snap.handed_back
        || (p == Provider::Codex && !snap.codex_managed)
        || (p == Provider::Antigravity && !snap.agy_mode.allows_multi_switch())
    {
        return Ok(None);
    }
    let Some(id) = snap.selection.active else {
        return Ok(None);
    };
    let binding = snap
        .selection
        .binding_ref
        .ok_or("managed account is missing its profile binding")?;
    if AccountBinding::parse(&binding).is_some_and(|b| b.is_simulated()) {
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
        Provider::Codex => codex::env_patch(
            home,
            caller
                .then(|| env::var_os("CODEX_HOME"))
                .flatten()
                .as_deref()
                .map(Path::new),
            home,
        )?,
        Provider::Claude => claude_env_patch(
            home,
            caller
                .then(|| env::var_os(CLAUDE_CONFIG_DIR))
                .flatten()
                .as_deref(),
        )?,
        Provider::Antigravity => agy_env_patch(home, args),
        _ => provider_env_patch(p, home),
    })
}

fn unavailable() -> Error {
    Error::new(
        409,
        "official harness binary and managed profile required for this operation",
    )
}

fn executable(p: Provider) -> Result<PathBuf> {
    let configured = env::var_os(format!("SWITCHER_{}_BIN", p.as_str().to_ascii_uppercase()))
        .or_else(|| {
            (p == Provider::Antigravity)
                .then(|| env::var_os("SWITCHER_AGY_BIN"))
                .flatten()
        });
    let path = env::var_os("PATH");
    if configured.is_none() && path.is_none() {
        return Err(unavailable());
    }
    let name = p.spec().primary_shim;
    resolve_target(
        name.as_ref(),
        configured.as_deref().map(Path::new),
        path.as_deref(),
    )
    .map_err(|_| unavailable())
}

fn open_codex(db: &Path, a: &AccountRecord, binding: &str) -> Result<AppServer> {
    let home = directory(db, Provider::Codex, &a.id, binding).ok_or_else(unavailable)?;
    Ok(AppServer::spawn(
        &executable(Provider::Codex)?,
        home,
        a.native_account_id.clone(),
        TIMEOUT / 4,
    )?)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResetReceipt {
    Pending,
    Redeemed,
    AlreadyRedeemed,
    Rejected,
}

impl ResetReceipt {
    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "redeemed" => Ok(Self::Redeemed),
            "already_redeemed" => Ok(Self::AlreadyRedeemed),
            "rejected" => Ok(Self::Rejected),
            _ => Err(Error::new(409, "invalid reset receipt")),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Redeemed => "redeemed",
            Self::AlreadyRedeemed => "already_redeemed",
            Self::Rejected => "rejected",
        }
    }
}

struct ResetConfirmation {
    credit_id: Option<String>,
    account_revision: Revision,
    quota_revision: Revision,
    idempotency_key: Option<String>,
}

impl ResetConfirmation {
    fn parse(body: &Value) -> Result<Self> {
        confirmed(body)?;
        let credit_id = match body.get("credit_id") {
            None => return Err("credit_id required for reset confirmation".into()),
            Some(Value::Null) => None,
            Some(Value::String(s)) if !s.is_empty() && s.len() <= 256 => Some(s.clone()),
            Some(_) => return Err("unconfirmed or invalid reset".into()),
        };
        let quota_revision = Revision(
            body.get("quota_revision")
                .and_then(Value::as_u64)
                .ok_or("quota_revision required for reset confirmation")?,
        );
        let account_revision = Revision(
            body.get("account_revision")
                .and_then(Value::as_u64)
                .ok_or("account_revision required for reset confirmation")?,
        );
        if body
            .get("kind")
            .is_some_and(|v| v != "codexRateLimits" && v != "weekly")
        {
            return Err(Error::new(409, "credit or kind changed"));
        }
        let idempotency_key = body
            .get("idempotency_key")
            .map(string)
            .transpose()?
            .map(String::from);
        if idempotency_key.as_deref().is_some_and(|k| k.len() > 256) {
            return Err("unconfirmed or invalid reset".into());
        }
        Ok(Self {
            credit_id,
            account_revision,
            quota_revision,
            idempotency_key,
        })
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
        let receipt =
            ResetReceipt::parse(entry["receipt"].as_str().ok_or("invalid reset receipt")?)?;
        if b == binding {
            return Ok((receipt, false));
        }
        if b["attempt"] == key || b["key"] == key {
            return Err("reset attempt or key conflict".into());
        }
        if b["provider"] == "codex"
            && b["account"] == a.id.as_str()
            && (receipt == ResetReceipt::Pending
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
    entries.push(
        json!({"binding": binding, "receipt": ResetReceipt::Pending.as_str(), "at": now().0}),
    );
    store.set_setting(RESET_JOURNAL, Value::Array(entries))?;
    Ok((ResetReceipt::Pending, true))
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
    let existing = ResetReceipt::parse(entry["receipt"].as_str().ok_or("invalid reset receipt")?)?;
    if existing != ResetReceipt::Pending || receipt == ResetReceipt::Pending {
        return Ok(existing);
    }
    entry["receipt"] = json!(receipt.as_str());
    store.set_setting(RESET_JOURNAL, Value::Array(entries))?;
    Ok(receipt)
}

// Nonblocking pipe avoids blocking on a descendant that inherited stdout.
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
    let mut cmd = Command::new(executable(p)?);
    cmd.current_dir(home);
    for spec in Provider::SPECS {
        for key in spec.auth_env_overrides {
            cmd.env_remove(key);
        }
    }
    profile_patch(p, home, &[], false)
        .map_err(|e| Error::new(409, e))?
        .apply(&mut cmd);
    Ok(cmd)
}

fn report(mut cmd: Command, args: &[&str], deadline: Instant) -> Result<Vec<u8>> {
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

pub fn run_bounded_status(cmd: Command, timeout: Duration) -> Result<bool> {
    let deadline = Instant::now() + timeout;
    let mut process = Process::spawn(cmd, false)?;
    while Instant::now() < deadline {
        match process.poll()? {
            Some(ok) => return Ok(ok),
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    Err(Error::new(409, "subprocess timed out"))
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

fn claude_windows(home: &Path, report: &mut Report) -> Result<()> {
    for name in [
        ".switcher-claude-statusline.json",
        ".switcher-windows.json",
        "switcher-claude-statusline",
    ] {
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(home.join(name))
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
        report.windows = parse_claude_windows(&bytes)
            .map_err(|_| Error::new(409, "invalid Claude statusline snapshot"))?;
        report.at = Some(Timestamp(m.mtime().min(now().0)));
        break;
    }
    Ok(())
}

fn agy_report(
    home: Option<&Path>,
    expected: Option<&str>,
    other: bool,
) -> Result<(AccountId, AgyUsage)> {
    let deadline = Instant::now() + TIMEOUT;
    let cmd = || match home {
        Some(dir) => command(Provider::Antigravity, dir),
        None => Ok(Command::new(executable(Provider::Antigravity)?)),
    };
    let id = parse_agy_login(&report(cmd()?, &["login", "--status"], deadline)?)
        .map_err(|_| unavailable())?
        .ok_or_else(unavailable)?;
    if expected.is_some_and(|e| e != id.as_str()) {
        return Err(Error::new(409, "Antigravity login identity changed"));
    }
    let bytes = report(cmd()?, &["usage", "--json"], deadline)?;
    Ok((
        id,
        AgyUsage::parse(&bytes, now(), other).map_err(|_| unavailable())?,
    ))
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
                let limits = open_codex(&self.db, &self.a, &self.binding)?.identity_and_limits()?;
                r.native = limits.account_id;
                r.plan = limits.plan;
                r.windows = limits.windows;
                r.credit = limits.available_credits.into_iter().next();
            }
            Provider::Claude => {
                let bytes = report(
                    command(self.p, &home)?,
                    &["auth", "status", "--json"],
                    deadline,
                )?;
                let status = parse_claude_auth(&bytes).map_err(|_| unavailable())?;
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
                r.windows = usage.into_windows();
            }
            _ => {
                let bytes = report(command(self.p, &home)?, &["usage", "--json"], deadline)?;
                let (native, windows) = parse_provider_usage(self.p, &bytes, now())?;
                r.native = native;
                r.windows = windows;
            }
        }
        if r.native.is_none()
            || self
                .a
                .native_account_id
                .as_deref()
                .is_some_and(|id| Some(id) != r.native.as_deref())
        {
            return Err(Error::new(
                409,
                "official harness account identity not verified",
            ));
        }
        if r.windows.is_empty() && self.p != Provider::Claude {
            return Err(Error::new(409, "official harness returned no windows"));
        }
        Ok(r)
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

    pub(super) fn test_codex(&mut self) -> Result<DispatchOutcome> {
        let state = self.store.load_provider_state(Provider::Codex)?;
        let a = state
            .active
            .as_ref()
            .and_then(|id| state.account(id))
            .ok_or_else(unavailable)?;
        let probe = self.probe(&state, a)?;
        self.submit(move |mut access| {
            open_codex(&probe.db, &probe.a, &probe.binding)?.identity_and_limits()?;
            access.with(|s| probe.check(s))?;
            Ok(json!({"account_id": probe.a.id.as_str(), "identity_verified": true, "probe": "account and rate limits"}))
        })
    }

    pub(super) fn refresh_all(&mut self) -> Result<DispatchOutcome> {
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
            let (mut refreshed, mut failures) = (vec![], vec![]);
            for (p, id) in accounts {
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
    ) -> Result<DispatchOutcome> {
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
                self.archive()?.record_quota(
                    &QuotaKey {
                        provider: p,
                        account: a.id.clone(),
                        window: w.kind.clone(),
                    },
                    at,
                    Some(&w),
                )?;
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
                    self.archive()?.record_switch(p, &from, &next, time)?;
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
    ) -> Result<DispatchOutcome> {
        let p = state.provider;
        if p != Provider::Codex {
            confirmed(body)?;
            return Err(Error::new(
                409,
                "no official reset adapter configured for this provider",
            ));
        }
        let confirm = ResetConfirmation::parse(body)?;
        if confirm.quota_revision != a.quota_revision
            || confirm.account_revision != a.account_revision
        {
            return Err(Error::new(409, "stale reset confirmation"));
        }
        if a.inactive || a.health.needs_relogin {
            return Err(Error::new(409, "account unavailable for reset"));
        }
        a.native_account_id.as_deref().ok_or_else(unavailable)?;
        let credit = self
            .store
            .get_settings()?
            .remove(&format!("credit.{}", a.id.as_str()))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::new(409, "refresh with the official harness to observe an available Codex reset credit first"))?;
        if confirm.credit_id.as_deref() != Some(credit.as_str()) {
            return Err(Error::new(409, "credit or kind changed"));
        }
        let key = confirm
            .idempotency_key
            .unwrap_or_else(|| format!("codex:{}:{credit}", a.id.as_str()));
        if key.len() > 256 {
            return Err("unconfirmed or invalid reset".into());
        }
        let binding = json!({
            "attempt": key, "key": key, "provider": p.as_str(), "account": a.id.as_str(),
            "credit": credit, "kind": "weekly", "account_revision": a.account_revision.0,
            "quota_revision": a.quota_revision.0, "automatic": false,
        });
        let probe = self.probe(state, a)?;
        self.submit(move |mut access| {
            let mut codex = open_codex(&probe.db, &probe.a, &probe.binding)?;
            let (mut receipt, reserved) = access.with(|s| {
                probe.check(s)?;
                if s.store
                    .get_settings()?
                    .get(&format!("credit.{}", probe.a.id.as_str()))
                    != Some(&credit)
                {
                    return Err(Error::new(409, "credit changed"));
                }
                reserve_reset(&mut s.store, &binding, &probe.a, &credit, &key)
            })?;
            if reserved {
                let outcome = codex.consume_reset_credit(
                    probe.a.native_account_id.as_deref().unwrap_or_default(),
                    &credit,
                    &key,
                );
                let next = match outcome {
                    Ok(ResetOutcome::Reset) => ResetReceipt::Redeemed,
                    Ok(ResetOutcome::AlreadyRedeemed) => ResetReceipt::AlreadyRedeemed,
                    Ok(ResetOutcome::NoCredit | ResetOutcome::NothingToReset)
                    | Err(
                        CodexError::UnauthorizedReset
                        | CodexError::IdentityMismatch
                        | CodexError::Rpc(-32601 | -32602),
                    ) => ResetReceipt::Rejected,
                    Err(_) => ResetReceipt::Pending,
                };
                receipt = access.with(|s| acknowledge_reset(&mut s.store, &binding, next))?;
            }
            match receipt {
                ResetReceipt::Pending => Err(Error::new(
                    409,
                    "official reset receipt unknown, further spending blocked",
                )),
                ResetReceipt::Rejected => Err(Error::new(409, "official harness rejected reset")),
                ResetReceipt::Redeemed => Ok(json!({
                    "account_id": probe.a.id.as_str(),
                    "receipt": "Redeemed",
                    "windows_verified": false,
                    "idempotency_key": key
                })),
                ResetReceipt::AlreadyRedeemed => Ok(json!({
                    "account_id": probe.a.id.as_str(),
                    "receipt": "AlreadyRedeemed",
                    "windows_verified": false,
                    "idempotency_key": key
                })),
            }
        })
    }

    pub(super) fn hub(
        &mut self,
        method: &str,
        path: &str,
        body: &Value,
    ) -> Result<DispatchOutcome> {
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
                    .map(|(p, id, email)| json!({"provider": p.as_str(), "id": id.as_str(), "email": email}))
                    .collect();
                return Ok(DispatchOutcome::Immediate(json!({"files": files})));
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
            return Ok(DispatchOutcome::Immediate(
                json!({"account_id": id.as_str(), "local_exhaustion_cleared": true}),
            ));
        }
        if account.inactive || !account.has_binding || account.health.needs_relogin {
            return Err(unavailable());
        }
        let probe = self.probe(&state, account)?;
        self.submit(move |mut access| {
            let report = probe.observe()?;
            access.with(|s| probe.check(s))?;
            let windows: Vec<_> = report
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
                .collect();
            Ok(json!({"windows": windows}))
        })
    }

    fn antigravity_view(&self) -> Result<Value> {
        let settings = self.store.get_settings()?;
        let mode =
            AntigravityMode::from_setting(settings.get("agy.mode").map(String::as_str)).as_str();
        let usage = settings
            .get("agy.usage")
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
        Ok(json!({"mode": mode, "enabled": matches!(mode, "local" | "multi"), "usage": usage}))
    }

    pub(super) fn antigravity(
        &mut self,
        method: &str,
        rest: &[&str],
        body: &Value,
    ) -> Result<DispatchOutcome> {
        let settings = self.store.get_settings()?;
        let mut mode =
            AntigravityMode::from_setting(settings.get("agy.mode").map(String::as_str)).as_str();
        match (method, rest) {
            ("GET", []) => return self.antigravity_view().map(DispatchOutcome::Immediate),
            ("POST", ["enable"]) => {
                if !matches!(mode, "local" | "multi") {
                    mode = "local";
                }
            }
            ("POST", ["disable"]) => mode = "disabled",
            ("POST", ["mode"]) => {
                mode = match string(&body["mode"])? {
                    "multi" => {
                        confirmed(body)?;
                        "multi"
                    }
                    "local" => "local",
                    _ => return Err("only official harness local or multi mode supported".into()),
                };
            }
            ("POST", ["sync" | "dismiss"]) => {
                let sync = rest == ["sync"];
                let revision = self.store.revision()?;
                let other = self.settings()?["antigravity_other_models"] == true;
                let (multi, enabled) = (mode == "multi", matches!(mode, "local" | "multi"));
                let (mut home, mut native) = (None, None);
                if sync && multi {
                    let state = self.store.load_provider_state(Provider::Antigravity)?;
                    if let Some(a) = state.active.as_ref().and_then(|id| state.account(id)) {
                        home = Some(self.profile_home(state.provider, &a.id)?);
                        native = a.native_account_id.clone();
                    }
                }
                return self.submit(move |mut access| {
                    let (state, usage) = if sync {
                        if !enabled {
                            return Err(Error::new(409, "Antigravity local mode is disabled"));
                        }
                        let (id, report) = agy_report(home.as_deref(), native.as_deref(), other)?;
                        let observed = json!({"account_id": id.as_str(), "status_line": report.status_line(), "observed_at": now().0});
                        (if multi { "multi" } else { "local" }, observed.to_string())
                    } else {
                        let cmd = Command::new(executable(Provider::Antigravity)?);
                        let bytes = report(cmd, &["login", "--status"], Instant::now() + TIMEOUT)?;
                        if mode != "unprompted"
                            || adapters::parse_agy_login(&bytes)
                                .map_err(|_| unavailable())?
                                .is_none()
                        {
                            return Err(Error::new(409, "no Antigravity offer to dismiss"));
                        }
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
                        s.antigravity_view()
                    })
                });
            }
            _ => return Err(missing()),
        }
        if method == "POST" {
            self.store
                .set_settings(&[("agy.usage", String::new()), ("agy.mode", mode.to_owned())])?;
        }
        self.antigravity_view().map(DispatchOutcome::Immediate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 6,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn prop_bug21_bounded_subprocess_kills_process_group_on_timeout(
            deadline_ms in 180u64..=260u64,
        ) {
            let dir = std::env::temp_dir().join(format!(
                "switcher-bug21-{}",
                switcher_core::fs_util::random_hex::<8>().unwrap()
            ));
            fs::create_dir_all(&dir).unwrap();
            let pid_file = dir.join("grandchild.pid");
            let script = dir.join("stall.sh");
            fs::write(
                &script,
                format!(
                    "#!/bin/sh\nsleep 30 &\necho $! > {:?}\nwait\n",
                    pid_file
                ),
            )
            .unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

            let started = Instant::now();
            let mut cmd = Command::new(&script);
            cmd.stdin(Stdio::null());
            let res = run_bounded_status(cmd, Duration::from_millis(deadline_ms));
            let elapsed = started.elapsed();

            let is_timeout = matches!(&res, Err(e) if e.status == 409);
            let within_bound = elapsed < Duration::from_secs(3);

            let gpid: Option<i32> = fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse().ok());
            let mut grandchild_running = false;
            if let Some(pid) = gpid {
                let is_live_non_zombie = |p: i32| -> bool {
                    let Ok(stat) = fs::read_to_string(format!("/proc/{p}/stat")) else {
                        return false;
                    };
                    let state = stat
                        .rsplit_once(')')
                        .and_then(|(_, rest)| rest.split_whitespace().next());
                    state.is_some_and(|s| s != "Z" && s != "X")
                };
                for _ in 0..30 {
                    if !is_live_non_zombie(pid) {
                        grandchild_running = false;
                        break;
                    }
                    grandchild_running = true;
                    std::thread::sleep(Duration::from_millis(10));
                }
                if grandchild_running {
                    // SAFETY: cleanup leaked test grandchild before failing.
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                }
            }
            let _ = fs::remove_dir_all(&dir);
            prop_assert!(is_timeout, "expected timeout 409, got {:?}", res);
            prop_assert!(within_bound, "timeout took too long: {:?}", elapsed);
            prop_assert!(gpid.is_some(), "grandchild never started before deadline");
            prop_assert!(!grandchild_running, "grandchild survived process-group SIGKILL");
        }
    }
}
