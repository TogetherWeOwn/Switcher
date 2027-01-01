use super::*;
use std::env;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;
use switcher_continuity as continuity;
use switcher_harness_antigravity::{
    launch,
    local::{LocalMode, LocalModeState},
};
use switcher_harness_claude::{observe::auth_status, profile as claude};
use switcher_harness_codex::{
    app_server as rpc,
    profile::{self, CodexProfile},
    setup::AuthStore,
    CodexError,
};
use switcher_harness_providers::{
    copilot::Copilot, gemini::Gemini, grok::Grok, opencode::OpenCodeGo, HarnessAdapter,
};
use switcher_launch::{EnvPatch, HarnessName, ResolvedTarget, TargetResolver};
use switcher_remote::hub::{HubError, ManagementHub, OfficialHarness};
use switcher_state::SnapshotReader;
use switcher_usage::{QuotaEvent, QuotaEventKind, QuotaKey};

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
        && meta.uid() == uid
        && meta.mode() & 0o022 == 0
        && path.canonicalize().ok()? == path)
        .then_some(path)
}

/// Read one committed selection. Never initialize a missing DB or create a profile on launch.
pub fn launch_env(db: &Path, name: HarnessName, args: &[OsString]) -> Option<EnvPatch> {
    let p = match name {
        HarnessName::Codex => Provider::Codex,
        HarnessName::Claude => Provider::Claude,
        HarnessName::Grok => Provider::Grok,
        HarnessName::Antigravity => Provider::Antigravity,
        HarnessName::OpenCode => Provider::OpenCode,
        HarnessName::Gemini => Provider::Gemini,
        HarnessName::Copilot => Provider::Copilot,
    };
    let mut reader = SnapshotReader::open(db).ok()?;
    let selection = reader.read_selection(p).ok()?;
    let home = directory(
        db,
        p,
        selection.active.as_ref()?,
        selection.binding_ref.as_deref()?,
    )?;
    if reader.setting("handed_back").ok()?.as_deref() == Some("true") {
        return None;
    }
    if p == Provider::Codex && reader.setting("codex.managed").ok()?.as_deref() == Some("false") {
        return None;
    }
    Some(match p {
        Provider::Codex => profile::env_patch(
            &home,
            env::var_os("CODEX_HOME").as_deref().map(Path::new),
            &env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".codex"),
        )
        .ok()?,
        Provider::Claude => claude::Profile::Isolated(home)
            .env_patch(
                claude::Mode::from_args(args),
                env::var_os(claude::CONFIG_DIR).as_deref(),
            )
            .ok()?,
        Provider::Antigravity => {
            if reader.setting("agy.mode").ok()?.as_deref() != Some("multi") {
                return None;
            }
            launch::env_patch(&home, args)
        }
        Provider::Grok => Grok::env_patch(&home),
        Provider::Gemini => Gemini::env_patch(&home),
        Provider::OpenCode => OpenCodeGo::env_patch(&home),
        Provider::Copilot => Copilot::env_patch(&home),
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
        .ok_or_else(unavailable)?;
    TargetResolver::for_current_process()
        .and_then(|r| {
            r.resolve_target(
                p.as_str().as_ref(),
                Some(Path::new(&configured)),
                env::var_os("PATH").as_deref(),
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
        let server = rpc::AppServer::spawn(
            executable(Provider::Codex)?.path(),
            &profile,
            Duration::from_secs(5),
        )?;
        Ok(Self { profile, server })
    }

    fn observe(&mut self) -> Result<(rpc::ObservedAccount, rpc::RateLimits)> {
        let (account, limits) = self.server.identity_and_limits()?;
        let account = account.ok_or(CodexError::IdentityMismatch)?;
        if self.profile.native_account_id.is_none() || self.profile.native_account_id != account.id
        {
            return Err(CodexError::IdentityMismatch.into());
        }
        Ok((account, limits))
    }
}

impl continuity::OfficialHarness for Codex {
    fn resume_turn(
        &mut self,
        _: &continuity::ChatId,
        _: &str,
        _: &AccountId,
    ) -> switcher_state::Result<()> {
        Err("dedicated quota client cannot resume a chat".into())
    }
    fn use_reset(&mut self, a: &continuity::ResetAttempt) -> continuity::Receipt {
        use continuity::Receipt;
        use rpc::ResetOutcome::*;
        let result = self.server.consume_reset_credit(rpc::ResetAttempt {
            native_account_id: self
                .profile
                .native_account_id
                .as_deref()
                .unwrap_or_default(),
            credit_id: &a.credit_id,
            kind: "codexRateLimits",
            idempotency_key: &a.idempotency_key,
            authorization: rpc::Authorization::Confirmed,
        });
        match result.map(|r| r.outcome) {
            Ok(Reset) => Receipt::Redeemed,
            Ok(AlreadyRedeemed) => Receipt::AlreadyRedeemed,
            Ok(NoCredit | NothingToReset)
            | Err(
                CodexError::UnauthorizedReset
                | CodexError::IdentityMismatch
                | CodexError::Rpc(-32601 | -32602),
            ) => Receipt::Rejected,
            Err(_) => Receipt::Unknown,
        }
    }
}

impl Service {
    pub(super) fn profile_home(&self, p: Provider, id: &AccountId) -> Result<PathBuf> {
        let binding = self.store.binding(id)?.ok_or_else(unavailable)?;
        directory(self.store.path(), p, id, &binding).ok_or_else(unavailable)
    }

    fn codex(&self, a: &AccountRecord) -> Result<Codex> {
        Codex::open(
            self.store.path(),
            a,
            &self.store.binding(&a.id)?.ok_or_else(unavailable)?,
        )
    }

    pub(super) fn test_codex(&mut self) -> Result<Value> {
        let state = self.store.load_provider_state(Provider::Codex)?;
        let account = state
            .active
            .as_ref()
            .and_then(|id| state.account(id))
            .ok_or_else(unavailable)?;
        self.codex(account)?.observe()?;
        Ok(
            json!({"account_id":account.id.as_str(),"identity_verified":true,"probe":"account and rate limits"}),
        )
    }

    pub(super) fn refresh_all(&mut self) -> Result<Value> {
        let mut refreshed = vec![];
        let mut failures = vec![];
        for p in Provider::ALL {
            for a in self
                .store
                .load_provider_state(p)?
                .accounts
                .into_iter()
                .filter(|a| !a.inactive)
            {
                match self.refresh(p, &a) {
                    Ok(value) => refreshed.push(value),
                    Err(e) => failures.push(json!({"id":a.id.as_str(),"error":e.message})),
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
    }

    pub(super) fn refresh(&mut self, p: Provider, a: &AccountRecord) -> Result<Value> {
        if a.inactive {
            return Err(Error::new(409, "account inactive"));
        }
        if p == Provider::Claude {
            let profile = claude::Profile::Isolated(self.profile_home(p, &a.id)?);
            let status = auth_status(&executable(p)?, &profile)?;
            if a.native_account_id.is_none()
                || status.account_id != a.native_account_id
                || status.logged_in != Some(true)
            {
                return Err(Error::new(409, "Claude login identity not verified"));
            }
            let mut view = self.account_view(p, &a.id)?;
            view["identity_verified"] = json!(true);
            view["usage_refreshed"] = json!(false);
            return Ok(view);
        }
        if p != Provider::Codex {
            return Err(Error::new(
                409,
                "no official harness quota adapter configured for this provider",
            ));
        }
        let (observed, limits) = self.codex(a)?.observe()?;
        let at = now();
        let windows: Vec<_> = limits.windows().cloned().collect();
        if windows.is_empty() {
            return Err(Error::new(409, "official harness returned no windows"));
        }
        let credit = limits.resets.credits.iter().flatten().find(|c| {
            c.status == "available"
                && c.kind == "codexRateLimits"
                && limits.resets.available_count != Some(0)
                && c.expires_at.is_none_or(|t| t > at)
        });
        if self
            .store
            .record_observation(&a.id, a.account_revision, &windows, at)?
        {
            let state = self.store.load_provider_state(p)?;
            let mut updated = state.account(&a.id).ok_or(StateError::NotFound)?.clone();
            updated.reset_state.banked_reset_available = credit.is_some();
            if observed.plan != PlanTier::Unknown {
                updated.plan_tier = observed.plan
            }
            let binding = self.store.binding(&a.id)?;
            self.store.upsert_account(p, &updated, binding.as_deref())?;
            self.store.set_setting(
                &format!("credit.{}", a.id.as_str()),
                credit.map_or("", |c| c.id.as_str()),
            )?;
            for w in windows {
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
            if let Decision::Switch {
                next,
                cooldown_until,
                ..
            } = decide_on_observation(&state, at, &accounts::day_ends(&state)?)
            {
                self.store
                    .commit_auto_switch(p, state.revision, &next, cooldown_until)?;
                self.archive()?.record_event(&QuotaEvent {
                    provider: p,
                    at,
                    account: state.active.unwrap(),
                    kind: QuotaEventKind::Switch { to: next },
                })?;
            }
        }
        self.account_view(p, &a.id)
    }

    pub(super) fn reset(&mut self, p: Provider, a: &AccountRecord, body: &Value) -> Result<Value> {
        confirmed(body)?;
        if p != Provider::Codex {
            return Err(Error::new(
                409,
                "no official reset adapter configured for this provider",
            ));
        }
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
        let mut codex = self.codex(a)?;
        a.native_account_id.as_deref().ok_or_else(unavailable)?;
        let settings = self.store.get_settings()?;
        let credit = settings
            .get(&format!("credit.{}", a.id.as_str()))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                Error::new(
                    409,
                    "refresh to observe an available Codex reset credit first",
                )
            })?;
        if body.get("credit_id").is_some_and(|v| v != credit)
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
        let attempt = continuity::ResetAttempt {
            attempt_id: key.clone(),
            idempotency_key: key,
            credit_id: credit.clone(),
            provider: p,
            account: a.id.clone(),
            kind: ResetKind::Weekly,
            authorization: continuity::Authorization::Confirmed,
            account_revision: a.account_revision,
            quota_revision: a.quota_revision,
        };
        let receipt = continuity::ContinuityCoordinator::default().spend(
            &mut self.store,
            &attempt,
            now(),
            &mut codex,
        )?;
        match receipt {
            continuity::Receipt::Unknown => Err(Error::new(
                409,
                "official reset receipt unknown, further spending blocked",
            )),
            continuity::Receipt::Rejected => {
                Err(Error::new(409, "official harness rejected reset"))
            }
            _ => Ok(
                json!({"account_id":a.id.as_str(),"receipt":format!("{receipt:?}"),"windows_verified":false,"idempotency_key":attempt.idempotency_key}),
            ),
        }
    }

    pub(super) fn hub(&mut self, method: &str, path: &str, body: &Value) -> Result<Value> {
        let mut bindings = HashMap::new();
        let mut harness = None;
        if let Some(id) = body["account_id"].as_str() {
            let id = AccountId::new(id)?;
            if let Some((p, _, _)) = self
                .store
                .account_identities()?
                .into_iter()
                .find(|(_, i, _)| i == &id)
            {
                if let Some(binding) = self.store.binding(&id)? {
                    bindings.insert(id.clone(), binding);
                }
                if p == Provider::Codex {
                    harness = self.store.load_provider_state(p)?.account(&id).cloned();
                }
            }
        }
        struct Quota<'a>(
            &'a Path,
            Option<AccountRecord>,
            &'a HashMap<AccountId, String>,
        );
        impl OfficialHarness for Quota<'_> {
            fn quota(
                &mut self,
                p: Provider,
                id: &AccountId,
            ) -> std::result::Result<Vec<UsageWindow>, HubError> {
                let a = self
                    .1
                    .as_ref()
                    .filter(|a| p == Provider::Codex && &a.id == id)
                    .ok_or(HubError::Unavailable)?;
                let (_, limits) =
                    Codex::open(self.0, a, self.2.get(id).ok_or(HubError::Unavailable)?)
                        .and_then(|mut c| c.observe())
                        .map_err(|_| HubError::Unavailable)?;
                Ok(limits.windows().cloned().collect())
            }
        }
        let db = self.store.path().to_owned();
        ManagementHub {
            store: &mut self.store,
            bindings: &bindings,
            harness: &mut Quota(&db, harness, &bindings),
        }
        .handle(method, path, body)
        .map_err(|e| match e {
            HubError::Forbidden => {
                Error::new(403, "only official harness quota operations are allowed")
            }
            HubError::Unavailable => unavailable(),
            HubError::State(e) => e.into(),
            HubError::UnknownRoute => missing(),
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
            ("POST", ["dismiss"]) => {
                let target = executable(Provider::Antigravity)?;
                mode.offer(switcher_harness_antigravity::observe::login_status(
                    &target,
                )?);
                mode.dismiss()?;
            }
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
            ("POST", ["sync"]) => {
                let target = executable(Provider::Antigravity)?;
                if matches!(
                    mode.state(),
                    Enabled {
                        multi_account: true
                    }
                ) {
                    let state = self.store.load_provider_state(Provider::Antigravity)?;
                    if let Some(active) = state.active.as_ref().and_then(|id| state.account(id)) {
                        let home = self.profile_home(Provider::Antigravity, &active.id)?;
                        let native = AccountId::new(
                            active
                                .native_account_id
                                .as_deref()
                                .ok_or_else(unavailable)?,
                        )?;
                        mode.manual_select(&target, native, &home)?;
                    }
                }
                let (id, report) = mode.sync(
                    &target,
                    now(),
                    self.settings()?["antigravity_other_models"] == true,
                )?;
                let observed = json!({"account_id":id.as_str(),"status_line":report.status_line(),"observed_at":now().0});
                self.store.set_setting("agy.usage", &observed)?;
                usage = Some(observed);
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
            if rest != ["sync"] {
                usage = None;
                self.store.set_setting("agy.usage", "")?;
            }
            self.store.set_setting("agy.mode", state)?
        }
        Ok(json!({"mode":state,"enabled":matches!(mode.state(),Enabled{..}),"usage":usage}))
    }
}
