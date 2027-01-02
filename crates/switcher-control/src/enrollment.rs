use super::*;
use local_file::random_hex;
use sha2::{Digest, Sha256};
use std::os::unix::fs::DirBuilderExt;
use switcher_harness_providers::{
    opencode::{KeyInput, OpenCodeGo},
    HarnessAdapter,
};

const MAX_CLOSED_LOGINS: usize = 64;

fn native_dir(p: Provider) -> &'static str {
    match p {
        Provider::Codex => ".codex",
        Provider::Claude => ".claude",
        Provider::Grok => ".config/grok",
        Provider::OpenCode => ".local/share/opencode",
        Provider::Gemini => ".gemini",
        Provider::Copilot => ".config/github-copilot",
        Provider::Antigravity => ".config/antigravity",
    }
}

fn spawn_login_in(home: &std::path::Path, p: Provider) -> Result<harness::Process> {
    let mut cmd = harness::command(p, home)?;
    let args: &[&str] = match p {
        Provider::Codex | Provider::Antigravity | Provider::Copilot => &["login"],
        Provider::Claude => &["auth", "login"],
        Provider::Grok => &["login", "--device-auth"],
        Provider::OpenCode | Provider::Gemini => &[],
    };
    cmd.args(args);
    harness::Process::spawn(cmd, true)
}

fn spawn_login(db: &std::path::Path, p: Provider, id: &AccountId) -> Result<harness::Process> {
    use std::os::unix::fs::PermissionsExt;
    if matches!(id.as_str(), "." | "..") || id.as_str().contains('/') {
        return Err("invalid profile ID".into());
    }
    let parent = harness::private_root(db)?.join(p.as_str());
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    builder.recursive(true).create(&parent)?;
    let parent = harness::checked_profile(parent).ok_or("unsafe provider directory")?;
    let home = parent.join(id.as_str());
    builder.recursive(false).create(&home)?;
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))?;
    // Create the adapter's XDG subdirectories privately before any CLI
    // can create them under its own umask.
    if matches!(
        p,
        Provider::Grok | Provider::OpenCode | Provider::Gemini | Provider::Copilot
    ) {
        for name in ["config", "data", "state", "cache"] {
            builder.create(home.join(name))?;
        }
    }
    spawn_login_in(&home, p)
}

// Show short sign-in instructions and device prompts only. Do not retain
// raw diagnostic dumps, escape sequences, or callback query strings.
fn prompts(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let lower = line.to_ascii_lowercase();
            if line.len() == 9
                && line.as_bytes()[4] == b'-'
                && line
                    .bytes()
                    .enumerate()
                    .all(|(i, b)| i == 4 || b.is_ascii_uppercase() || b.is_ascii_digit())
            {
                return Some(line.to_owned());
            }
            if line.len() > 1024
                || line.contains(char::is_control)
                || [
                    "token",
                    "secret",
                    "password",
                    "bearer",
                    "api_key",
                    "api key",
                    "api-key",
                    "credential",
                    "authorization:",
                    "cookie",
                    "sk-",
                    "private key",
                    "eyj",
                ]
                .iter()
                .any(|key| lower.contains(key))
                || ![
                    "device",
                    "code",
                    "sign in",
                    "sign-in",
                    "login",
                    "log in",
                    "https://",
                    "browser",
                    "visit",
                    "authenticate",
                ]
                .iter()
                .any(|key| lower.contains(key))
            {
                return None;
            }
            let line = line.split(['?', '#']).next()?;
            if line.contains(['{', '}', '@', '=']) {
                return None;
            }
            Some(line.to_owned())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

enum Status {
    Failed,
    Pending,
    Complete(AccountId),
    Cancelled,
}

pub(super) struct Login {
    provider: Provider,
    email: Option<String>,
    existing: Option<(AccountId, Revision)>,
    idempotency_key: Option<String>,
    status: Status,
    managed: Option<AccountId>,
    native: Option<String>,
    process: Option<harness::Process>,
    output: String,
}

impl Login {
    fn view(&self, state: &str) -> Value {
        let (status, id) = match &self.status {
            Status::Failed => ("failed", None),
            Status::Pending => ("pending", None),
            Status::Complete(id) => ("completed", Some(id.as_str())),
            Status::Cancelled => ("cancelled", None),
        };
        json!({"state":state,"provider":self.provider.as_str(),"status":status,"account_id":id,"output":self.output})
    }
}

impl Service {
    fn enroll(
        &mut self,
        p: Provider,
        email: Option<&str>,
        binding: &str,
        native: Option<&str>,
    ) -> Result<AccountId> {
        if let Some(id) = self.store.account_for_binding(p, binding)? {
            if let Some(native) = native {
                let state = self.store.load_provider_state(p)?;
                if state
                    .account(&id)
                    .and_then(|a| a.native_account_id.as_deref())
                    != Some(native)
                {
                    return Err(Error::new(409, "profile already bound to another identity"));
                }
            }
            return Ok(id);
        }
        self.save_account(
            p,
            AccountId::new(random_hex::<16>()?)?,
            email,
            binding,
            native,
        )
    }

    fn save_account(
        &mut self,
        p: Provider,
        id: AccountId,
        email: Option<&str>,
        binding: &str,
        native: Option<&str>,
    ) -> Result<AccountId> {
        let mut a = AccountRecord::new(id.clone());
        a.email = email
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{}-{}@local.invalid", p.as_str(), &id.as_str()[..8]));
        a.native_account_id = native.map(String::from);
        a.has_binding = true;
        self.store.upsert_account(p, &a, Some(binding))?;
        Ok(id)
    }

    pub(super) fn add_key(&mut self, body: &Value) -> Result<Value> {
        let p: Provider = string(&body["provider"])?.parse()?;
        let key = string(&body["key"]).map_err(|_| Error::from("expected a nonempty key"))?;
        let email = body.get("email").map(string).transpose()?;
        if p == Provider::OpenCode {
            let root = harness::private_root(self.store.path())?;
            let id = AccountId::new(random_hex::<16>()?)?;
            let profile = OpenCodeGo::profile(&root, id.clone())
                .map_err(|_| Error::new(409, "cannot create private OpenCode profile"))?;
            OpenCodeGo::enroll_key(&profile, KeyInput::Web(key))
                .map_err(|e| Error::new(400, e.to_string()))?;
            self.save_account(p, id.clone(), email, &profile.binding_ref(), None)?;
            return self.account_view(p, &id);
        }
        // Other providers still use synthetic identities for offline enrollment.
        let binding = format!("local:key:{:x}", Sha256::digest(key.trim().as_bytes()));
        let id = self.enroll(p, email, &binding, None)?;
        self.account_view(p, &id)
    }

    pub(super) fn poll_logins(&mut self) {
        let pending: Vec<_> = self
            .logins
            .iter()
            .filter(|(_, l)| l.process.is_some())
            .map(|(key, _)| key.clone())
            .collect();
        for state in pending {
            self.poll_login(&state);
        }
    }

    fn poll_login(&mut self, state: &str) {
        let Some(login) = self.logins.get_mut(state) else {
            return;
        };
        let Some(child) = login.process.as_mut() else {
            return;
        };
        let exit = child.poll();
        login.output = prompts(&child.output);
        if matches!(exit, Ok(None)) {
            return;
        }
        login.process.take();
        if !matches!(exit, Ok(Some(true))) || self.finish(state).is_err() {
            self.logins.get_mut(state).unwrap().status = Status::Failed;
        }
        self.remember_closed(state);
    }

    fn finish(&mut self, state: &str) -> Result<()> {
        let login = self
            .logins
            .get(state)
            .ok_or(Error::new(404, "unknown login"))?;
        let p = login.provider;
        let binding = match &login.managed {
            Some(id) => {
                if let Some(existing_binding) = login
                    .existing
                    .as_ref()
                    .and_then(|(eid, _)| self.store.binding(eid).ok().flatten())
                    .filter(|b| b.starts_with("profile:"))
                {
                    self.profile_home(p, id)?;
                    existing_binding
                } else {
                    let path = harness::profile_root(self.store.path())
                        .join(p.as_str())
                        .join(id.as_str());
                    harness::checked_profile(path).ok_or("unsafe login profile")?;
                    format!("harness:{}:{}", p.as_str(), id.as_str())
                }
            }
            None => format!("local:login:{state}"),
        };
        let id = if let Some((id, revision)) = &login.existing {
            let mut s = self.store.load_provider_state(p)?;
            let a = s
                .accounts
                .iter_mut()
                .find(|a| a.id == *id && a.account_revision == *revision)
                .ok_or(Error::new(409, "account changed during login"))?;
            a.has_binding = true;
            a.health.needs_relogin = false;
            if login.native.is_some() {
                a.native_account_id.clone_from(&login.native);
            }
            self.store.upsert_account(p, a, Some(&binding))?;
            id.clone()
        } else if let Some(id) = login.managed.clone() {
            let email = login.email.clone();
            let native = login.native.clone();
            self.save_account(p, id, email.as_deref(), &binding, native.as_deref())?
        } else {
            let email = login.email.clone();
            self.enroll(p, email.as_deref(), &binding, None)?
        };
        self.logins.get_mut(state).unwrap().status = Status::Complete(id);
        Ok(())
    }

    fn remember_closed(&mut self, state: &str) {
        self.closed_logins.push_back(state.to_owned());
        if self.closed_logins.len() > MAX_CLOSED_LOGINS {
            let oldest = self.closed_logins.pop_front().unwrap();
            self.logins.remove(&oldest);
        }
    }

    fn start_login(&mut self, body: &Value) -> Result<Value> {
        let provider = string(&body["provider"])?.parse()?;
        let email = body.get("email").map(string).transpose()?;
        let account_id = body
            .get("account_id")
            .map(string)
            .transpose()?
            .map(AccountId::new)
            .transpose()?;
        let managed = body["harness"] == true || body["mode"] == "harness";
        let native = body.get("native_id").map(string).transpose()?;
        let key = body.get("idempotency_key").map(string).transpose()?;
        if let Some(key) = key {
            if let Some((state, login)) = self
                .logins
                .iter()
                .find(|(_, login)| login.idempotency_key.as_deref() == Some(key))
            {
                if managed != login.managed.is_some()
                    || native != login.native.as_deref()
                    || provider != login.provider
                    || email != login.email.as_deref()
                    || account_id.as_ref() != login.existing.as_ref().map(|(id, _)| id)
                {
                    return Err(Error::new(409, "login idempotency key already used"));
                }
                return Ok(login.view(state));
            }
        }
        let existing = if let Some(id) = account_id {
            let s = self.store.load_provider_state(provider)?;
            let a = s.account(&id).ok_or(StateError::NotFound)?;
            if !managed
                && self
                    .store
                    .binding(&id)?
                    .is_some_and(|b| !b.starts_with("local:"))
            {
                return Err(Error::new(
                    409,
                    "reauthenticate the managed profile in its official harness",
                ));
            }
            Some((id, a.account_revision))
        } else {
            None
        };
        let state = random_hex::<16>()?;
        let (managed, process) = if managed {
            if self.logins.values().filter(|l| l.process.is_some()).count() >= 32 {
                return Err(Error::new(409, "too many pending harness logins"));
            }
            let (id, child) = match &existing {
                Some((id, _)) => match self.profile_home(provider, id) {
                    Ok(home) => (id.clone(), spawn_login_in(&home, provider)?),
                    Err(_) => (id.clone(), spawn_login(self.store.path(), provider, id)?),
                },
                None => {
                    let id = AccountId::new(random_hex::<16>()?)?;
                    let child = spawn_login(self.store.path(), provider, &id)?;
                    (id, child)
                }
            };
            (Some(id), Some(child))
        } else {
            (None, None)
        };
        let login = Login {
            managed,
            process,
            native: native.map(str::to_owned),
            output: String::new(),
            provider,
            existing,
            email: email.map(str::to_owned),
            idempotency_key: key.map(str::to_owned),
            status: Status::Pending,
        };
        let result = login.view(&state);
        self.logins.insert(state, login);
        Ok(result)
    }

    pub(super) fn login(&mut self, method: &str, path: &[&str], body: &Value) -> Result<Value> {
        let (state, action) = match (method, path) {
            ("POST", ["import"]) => {
                let p: Provider = string(&body["provider"])?.parse()?;
                let email = body.get("email").map(string).transpose()?;
                let (binding, native) = if let Some(path) = body.get("profile") {
                    let binding = format!("profile:{}", string(path)?);
                    // Validate the existing directory without opening any login files.
                    harness::checked_profile(PathBuf::from(string(path)?))
                        .ok_or("expected an absolute, owned profile directory without links or shared write access")?;
                    let native = body.get("native_id").map(string).transpose()?;
                    (binding, native)
                } else if body["native"] == true {
                    let path = harness::checked_profile(self.home()?.join(native_dir(p)))
                        .ok_or_else(|| Error::new(409, "native profile missing or unsafe"))?;
                    let path = path.to_str().ok_or("expected UTF-8 native profile path")?;
                    (
                        format!("profile:{path}"),
                        body.get("native_id").map(string).transpose()?,
                    )
                } else {
                    (format!("local:import:{}", email.unwrap_or("default")), None)
                };
                let id = self.enroll(p, email, &binding, native)?;
                return self.account_view(p, &id);
            }
            ("POST", []) if body.get("state").is_none() => return self.start_login(body),
            ("POST", []) => (string(&body["state"])?, string(&body["action"])?),
            ("GET", [state]) => (*state, "poll"),
            ("POST", [state, action]) => (*state, *action),
            ("DELETE", [state]) => (*state, "cancel"),
            _ => return Err(Error::new(404, "unknown login action")),
        };
        if action == "poll" {
            self.poll_login(state);
        }
        let login = self
            .logins
            .get_mut(state)
            .ok_or(Error::new(404, "unknown login"))?;
        match (action, &login.status) {
            ("poll", _) | ("finish", Status::Complete(_)) | ("cancel", Status::Cancelled) => (),
            ("cancel", Status::Pending) => {
                let process = login.process.take();
                login.status = Status::Cancelled;
                let view = login.view(state);
                self.remember_closed(state);
                if let Some(child) = process {
                    return self.submit(move |_| {
                        child.cancel();
                        Ok(view)
                    });
                }
            }
            ("finish", Status::Pending) => {
                if login.managed.is_some() {
                    return Err(Error::new(409, "wait for the official harness to finish"));
                }
                self.finish(state)?;
                self.remember_closed(state);
            }
            ("cancel" | "finish", _) => return Err(Error::new(409, "login already closed")),
            _ => return Err("unknown login action".into()),
        }
        Ok(self.logins[state].view(state))
    }
}
