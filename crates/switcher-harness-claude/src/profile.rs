//! Profile setup is explicit. Launch and status probes never install hooks or
//! copy credentials. Native operations are confined to one Linux file store.
use serde_json::{json, Map, Value};
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{symlink, DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{env, process};
use switcher_domain::AccountRecord;
use switcher_launch::{CallerOverrides, EnvPatch, FileIdentity, LaunchPlan, ResolvedTarget};

pub const CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Profile {
    /// Default ~/.claude with ~/.claude.json.
    Native,
    /// Explicit native store with its own global config.
    SameStore(PathBuf),
    /// Account-specific credentials, with shared user resources.
    Isolated(PathBuf),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Terminal,
    Print,
    Sdk,
}

impl Mode {
    pub fn from_args(args: &[OsString]) -> Self {
        let mut mode = Self::Terminal;
        let mut flags = args.iter().take_while(|a| *a != "--");
        while let Some(flag) = flags.next() {
            match flag.as_encoded_bytes() {
                b"--input-format=stream-json" | b"--output-format=stream-json" => return Self::Sdk,
                b"--input-format" | b"--output-format"
                    if flags.next().is_some_and(|s| s == "stream-json") =>
                {
                    return Self::Sdk
                }
                b"-p" | b"--print" => mode = Self::Print,
                _ => (),
            }
        }
        mode
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl Profile {
    pub fn directory(&self) -> io::Result<PathBuf> {
        let dir = match self {
            Self::Native => {
                PathBuf::from(env::var_os("HOME").ok_or_else(|| invalid("missing HOME"))?)
                    .join(".claude")
            }
            Self::SameStore(dir) | Self::Isolated(dir) => dir.clone(),
        };
        if !dir.is_absolute() {
            return Err(invalid("expected absolute Claude config directory"));
        }
        Ok(dir)
    }

    pub(crate) fn checked_dir(&self, caller: Option<&OsStr>) -> io::Result<PathBuf> {
        let dir = self.directory()?;
        // Setting the default path explicitly can also move .claude.json.
        if caller.is_some_and(|p| matches!(self, Self::Native) || Path::new(p) != dir) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "conflicting caller CLAUDE_CONFIG_DIR",
            ));
        }
        if env::var_os("CLAUDE_SECURESTORAGE_CONFIG_DIR").is_some_and(|p| Path::new(&p) != dir) {
            return Err(invalid("split Claude credential storage"));
        }
        Ok(dir)
    }

    /// All modes use the same selector. The caller owns SDK framing and resume flags.
    pub fn env_patch(&self, _mode: Mode, caller: Option<&OsStr>) -> io::Result<EnvPatch> {
        let mut env = EnvPatch::default();
        if matches!(self, Self::Native) && caller.is_none() {
            return Ok(env);
        }
        env.set(CONFIG_DIR, self.checked_dir(caller)?);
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

    pub fn launch(
        &self,
        target: ResolvedTarget,
        argv0: OsString,
        args: Vec<OsString>,
    ) -> io::Result<LaunchPlan> {
        let env = self.env_patch(Mode::from_args(&args), env::var_os(CONFIG_DIR).as_deref())?;
        Ok(LaunchPlan {
            target,
            args,
            overrides: CallerOverrides {
                env,
                arg0: Some(argv0),
                ..Default::default()
            },
        })
    }

    /// Seed settings once. Subsequent setup retains edits made in this profile.
    pub fn isolate(shared: &Path, dir: &Path) -> io::Result<Self> {
        let shared = shared.canonicalize()?;
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let dir = dir.canonicalize()?;
        if dir == shared || !shared.is_dir() {
            return Err(invalid("expected distinct Claude directories"));
        }
        for name in [
            "history.jsonl",
            "projects",
            "plugins",
            "skills",
            "commands",
            "agents",
            "CLAUDE.md",
        ] {
            let from = shared.join(name);
            let to = dir.join(name);
            match symlink(&from, &to) {
                Ok(()) => (),
                Err(e)
                    if e.kind() == io::ErrorKind::AlreadyExists
                        && fs::read_link(&to).ok() == Some(from) => {}
                Err(e) => return Err(e),
            }
        }
        let settings = dir.join("settings.json");
        if read_file(&settings)?.is_none() {
            if let Some(bytes) = read_file(&shared.join("settings.json"))? {
                atomic_write(&settings, &bytes)?;
            }
        }
        Ok(Self::Isolated(dir))
    }

    /// Install the switcher-claude-statusline filter. The original shell
    /// command still receives the exact payload and owns stdout and exit status.
    pub fn install_status_line(&self, filter: &Path) -> io::Result<PathBuf> {
        let dir = self.directory()?;
        let path = dir.join("settings.json");
        let mut settings = object(read_file(&path)?.as_deref().unwrap_or(b"{}"))?;
        let snapshot = dir.join(".switcher-windows.json");
        let prefix = format!("{} {}", quoted(filter)?, quoted(&snapshot)?);
        let hook = settings
            .entry("statusLine")
            .or_insert_with(|| json!({"type":"command"}))
            .as_object_mut()
            .ok_or_else(|| invalid("unsupported statusLine"))?;
        if hook.get("type").is_some_and(|kind| kind != "command") {
            return Err(invalid("unsupported statusLine type"));
        }
        let command = match hook.get("command") {
            Some(Value::String(old))
                if old.starts_with(&format!("{prefix} | ("))
                    || old == &format!("{prefix} >/dev/null") =>
            {
                return Ok(snapshot)
            }
            Some(Value::String(old)) if !old.trim().is_empty() => format!("{prefix} | (\n{old}\n)"),
            None | Some(Value::String(_)) => format!("{prefix} >/dev/null"),
            _ => return Err(invalid("unsupported statusLine command")),
        };
        hook.insert("command".into(), Value::String(command));
        atomic_write(&path, &serde_json::to_vec_pretty(&settings)?)?;
        Ok(snapshot)
    }
}

fn quoted(path: &Path) -> io::Result<String> {
    let path = path
        .to_str()
        .filter(|_| path.is_absolute())
        .ok_or_else(|| invalid("expected absolute UTF-8 hook path"))?;
    Ok(format!("'{}'", path.replace('\'', "'\\''")))
}

type Object = Map<String, Value>;

fn object(bytes: &[u8]) -> io::Result<Object> {
    serde_json::from_slice(bytes).map_err(|_| invalid("expected Claude JSON object"))
}

fn read_file(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => fs::read(path).map(Some),
        Ok(_) => Err(invalid("expected regular file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_added_extension(format!(
        "tmp.{}.{}",
        process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = file
        .write_all(bytes)
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

const SHARED: [&str; 5] = [
    "mcpOAuth",
    "mcpOAuthClientConfig",
    "mcpXaaIdp",
    "mcpXaaIdpConfig",
    "pluginSecrets",
];

/// Opaque local account material. Never passed to a provider, argv, or diagnostics.
pub struct Login {
    store: FileIdentity,
    credentials: Object,
    identity: Object,
}

impl Login {
    pub fn account_id(&self) -> &str {
        self.identity["accountUuid"]
            .as_str()
            .expect("validated account UUID")
    }

    /// Reauthentication only replaces binding metadata, preserving policy and revisions.
    pub fn bind(&self, account: &mut AccountRecord) -> io::Result<()> {
        if account
            .native_account_id
            .as_deref()
            .is_some_and(|id| id != self.account_id())
        {
            return Err(invalid("Claude relogin identity changed"));
        }
        account.native_account_id = Some(self.account_id().into());
        if let Some(email) = self.identity.get("emailAddress").and_then(Value::as_str) {
            account.email = email.to_owned();
        }
        account.has_binding = true;
        account.health.needs_relogin = false;
        Ok(())
    }
}

struct Lock(PathBuf, FileIdentity);
impl Lock {
    fn acquire(path: PathBuf) -> io::Result<Self> {
        DirBuilder::new().mode(0o700).create(&path)?;
        let identity = FileIdentity::from(&fs::symlink_metadata(&path)?);
        Ok(Self(path, identity))
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.0).is_ok_and(|m| FileIdentity::from(&m) == self.1) {
            let _ = fs::remove_dir(&self.0);
        }
    }
}

pub struct NativeStore {
    dir: PathBuf,
    config: PathBuf,
    credentials: PathBuf,
}

impl NativeStore {
    pub fn open(profile: &Profile) -> io::Result<Self> {
        if matches!(profile, Profile::Isolated(_)) {
            return Err(invalid("isolated profile cannot mutate native login"));
        }
        let dir = profile.checked_dir(env::var_os(CONFIG_DIR).as_deref())?;
        let legacy = dir.join(".config.json");
        let config = if legacy.try_exists()? {
            legacy
        } else if matches!(profile, Profile::Native) {
            dir.with_added_extension("json")
        } else {
            dir.join(".claude.json")
        };
        Ok(Self {
            credentials: dir.join(".credentials.json"),
            dir,
            config,
        })
    }

    fn locks(&self) -> io::Result<[Lock; 3]> {
        for key in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
        ] {
            if env::var_os(key).is_some_and(|v| !v.is_empty()) {
                return Err(invalid("Claude authentication overridden by environment"));
            }
        }
        Ok([
            Lock::acquire(self.dir.join(".oauth_refresh.lock"))?,
            Lock::acquire(self.dir.with_added_extension("lock"))?,
            Lock::acquire(self.config.with_added_extension("lock"))?,
        ])
    }

    /// Capture the current native generation, excluding machine-owned secrets.
    pub fn import(&self) -> io::Result<Login> {
        let _locks = self.locks()?;
        let (credentials, config) = self.read_pair()?;
        capture(&self.dir, &credentials, &config)
    }

    fn read_pair(&self) -> io::Result<(Vec<u8>, Vec<u8>)> {
        let credentials =
            read_file(&self.credentials)?.ok_or_else(|| invalid("missing native credentials"))?;
        let config = read_file(&self.config)?.ok_or_else(|| invalid("missing native config"))?;
        Ok((credentials, config))
    }

    /// Commit the outgoing generation and selection while the native locks
    /// are held. A failed local commit cancels the switch. No harness calls
    /// should run inside the callback. Same-account sync adopts the live login.
    pub fn sync(
        &self,
        target: &Login,
        commit: impl FnOnce(Login) -> io::Result<()>,
    ) -> io::Result<()> {
        let _locks = self.locks()?;
        let (old_credentials, old_config) = self.read_pair()?;
        let outgoing = capture(&self.dir, &old_credentials, &old_config)?;
        if outgoing.store != target.store {
            return Err(invalid("Claude login belongs to a different store"));
        }
        if outgoing.account_id() == target.account_id() {
            return commit(outgoing);
        }
        let mut credentials = target.credentials.clone();
        credentials.extend(
            object(&old_credentials)?
                .into_iter()
                .filter(|(k, _)| SHARED.contains(&k.as_str())),
        );
        let mut config = object(&old_config)?;
        config.insert(
            "oauthAccount".into(),
            Value::Object(target.identity.clone()),
        );
        let credentials = serde_json::to_vec(&credentials)?;
        let config = serde_json::to_vec(&config)?;

        // Publish both exact originals together before the first replacement.
        let backup = json!({
            "credentials": std::str::from_utf8(&old_credentials).map_err(|_| invalid("invalid credentials encoding"))?,
            "config": std::str::from_utf8(&old_config).map_err(|_| invalid("invalid config encoding"))?,
        });
        atomic_write(
            &self.dir.join(".switcher-native-backup.json"),
            &serde_json::to_vec(&backup)?,
        )?;
        atomic_write(&self.credentials, &credentials)?;
        let result = (|| {
            atomic_write(&self.config, &config)?;
            let (actual, global) = self.read_pair()?;
            if actual != credentials || global != config {
                return Err(invalid("native write verification failed"));
            }
            commit(outgoing)
        })();
        if result.is_err() {
            let first = atomic_write(&self.credentials, &old_credentials);
            let second = atomic_write(&self.config, &old_config);
            first
                .and(second)
                .map_err(|_| io::Error::other("native rollback failed, private backup retained"))?;
        }
        result
    }
}

fn capture(dir: &Path, credentials: &[u8], config: &[u8]) -> io::Result<Login> {
    let mut credentials = object(credentials)?;
    credentials.retain(|name, _| !SHARED.contains(&name.as_str()));
    if credentials
        .get("claudeAiOauth")
        .and_then(|oauth| oauth["accessToken"].as_str())
        .is_none_or(|s| s.trim().is_empty())
    {
        return Err(invalid("missing Claude OAuth login"));
    }
    let identity = object(config)?
        .remove("oauthAccount")
        .and_then(|v| v.as_object().cloned())
        .filter(|id| {
            id.get("accountUuid")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        })
        .ok_or_else(|| invalid("missing native account identity"))?;
    Ok(Login {
        store: FileIdentity::from(&fs::metadata(dir)?),
        credentials,
        identity,
    })
}
