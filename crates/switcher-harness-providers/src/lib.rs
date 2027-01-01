//! Linux bindings for official harness processes. Observations come from local
//! harness output, normalized by the terminal integration into report objects.
#![cfg(target_os = "linux")]

pub mod copilot;
pub mod gemini;
pub mod grok;
pub mod opencode;

use serde_json::{Map, Value};
use std::ffi::OsStr;
use std::fmt;
use std::fs::DirBuilder;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use switcher_domain::{AccountId, Percent, Provider, Revision, Timestamp, UsageWindow, WindowKind};
use switcher_launch::{LaunchError, TargetResolver};
use switcher_state::SelectionSnapshot;

pub type Result<T> = std::result::Result<T, AdapterError>;

#[derive(Debug)]
pub enum AdapterError {
    Io(io::Error),
    Launch(LaunchError),
    InvalidSelection,
    UnsafeProfile,
    InvalidKey,
    InvalidReport(&'static str),
    IdentityMismatch,
    WrongProduct,
    ConsumerCutoff,
    StoreBusy,
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Launch(error) => error.fmt(f),
            Self::InvalidSelection => f.write_str("invalid harness selection"),
            Self::UnsafeProfile => f.write_str("unsafe harness profile directory"),
            Self::InvalidKey => f.write_str("invalid OpenCode Go key"),
            Self::InvalidReport(field) => write!(f, "invalid harness report field {field}"),
            Self::IdentityMismatch => f.write_str("harness account differs from the selection"),
            Self::WrongProduct => f.write_str("official harness did not report OpenCode Go"),
            Self::ConsumerCutoff => f.write_str("Gemini consumer sign-in is blocked for this tier"),
            Self::StoreBusy => f.write_str("Copilot store has an active managed process"),
        }
    }
}

impl std::error::Error for AdapterError {}

impl From<io::Error> for AdapterError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Associates a provider with its official executable and profile environment.
pub trait HarnessAdapter: Sized {
    const PROVIDER: Provider;
    const HOME_VARIABLE: Option<&'static str>;
    const CLEAR_ENV: &'static [&'static str] = &[];

    fn env_patch(home: &Path) -> switcher_launch::EnvPatch {
        let mut env = switcher_launch::EnvPatch::default();
        if let Some(key) = Self::HOME_VARIABLE {
            env.set(key, home);
        }
        for (key, name) in XDG_DIRS {
            env.set(key, home.join(name));
        }
        for key in Self::CLEAR_ENV {
            env.unset(key);
        }
        env
    }

    /// Create a private profile for enrollment or reopen an existing one.
    fn profile(root: &Path, account: AccountId) -> Result<Profile<Self>> {
        Profile::open(root, account, true)
    }

    /// Resolve an existing, provider-specific binding from the state store.
    fn bind(root: &Path, selection: &SelectionSnapshot) -> Result<Profile<Self>> {
        let account = selection
            .active
            .clone()
            .ok_or(AdapterError::InvalidSelection)?;
        if selection.provider != Self::PROVIDER
            || selection.binding_ref.as_deref() != Some(&binding_ref(Self::PROVIDER, &account))
        {
            return Err(AdapterError::InvalidSelection);
        }
        let mut profile = Profile::open(root, account, false)?;
        profile.revision = Some(selection.revision);
        profile.native_account_id = selection.native_account_id.clone();
        Ok(profile)
    }
}

#[derive(Debug)]
pub struct Profile<A> {
    account: AccountId,
    home: PathBuf,
    native_account_id: Option<String>,
    revision: Option<Revision>,
    adapter: std::marker::PhantomData<A>,
}

impl<A: HarnessAdapter> Profile<A> {
    fn open(root: &Path, account: AccountId, create: bool) -> Result<Self> {
        let mut components = Path::new(account.as_str()).components();
        if !matches!(components.next(), Some(Component::Normal(id)) if id == account.as_str())
            || components.next().is_some()
        {
            return Err(AdapterError::InvalidSelection);
        }
        if !root.is_absolute() {
            return Err(AdapterError::UnsafeProfile);
        }
        let provider_root = root.canonicalize()?.join(A::PROVIDER.as_str());
        let home = provider_root.join(account.as_str());
        for path in [&provider_root, &home] {
            private_directory(path, create)?;
        }
        for (_, name) in XDG_DIRS {
            private_directory(&home.join(name), create)?;
        }
        Ok(Self {
            account,
            home,
            native_account_id: None,
            revision: None,
            adapter: std::marker::PhantomData,
        })
    }

    pub fn account(&self) -> &AccountId {
        &self.account
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn binding_ref(&self) -> String {
        binding_ref(A::PROVIDER, &self.account)
    }

    pub fn revision(&self) -> Option<Revision> {
        self.revision
    }

    pub fn verify_account(&self, observed: Option<&str>) -> Result<()> {
        if self
            .native_account_id
            .as_deref()
            .is_some_and(|id| Some(id) != observed)
        {
            return Err(AdapterError::IdentityMismatch);
        }
        Ok(())
    }

    fn command(&self, executable: Option<&Path>) -> Result<Command> {
        let mut command = command(A::PROVIDER, executable)?;
        A::env_patch(&self.home).apply(&mut command);
        Ok(command)
    }
}

fn binding_ref(provider: Provider, account: &AccountId) -> String {
    format!("harness:{}:{}", provider.as_str(), account.as_str())
}

const XDG_DIRS: [(&str, &str); 4] = [
    ("XDG_CONFIG_HOME", "config"),
    ("XDG_DATA_HOME", "data"),
    ("XDG_STATE_HOME", "state"),
    ("XDG_CACHE_HOME", "cache"),
];

fn private_directory(path: &Path, create: bool) -> Result<()> {
    if create {
        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
    }
    let metadata = path.symlink_metadata()?;
    if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(AdapterError::UnsafeProfile);
    }
    Ok(())
}

fn command(provider: Provider, executable: Option<&Path>) -> Result<Command> {
    let path = std::env::var_os("PATH");
    let target = TargetResolver::for_current_process()
        .and_then(|resolver| {
            resolver.resolve_target(OsStr::new(provider.as_str()), executable, path.as_deref())
        })
        .map_err(AdapterError::Launch)?;
    Ok(Command::new(target.path()))
}

/// An interactive harness command to enter into a dedicated terminal session.
/// Never inject it into a caller-owned protocol stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SlashCommand(&'static str);

impl SlashCommand {
    pub fn text(self) -> &'static str {
        self.0
    }

    pub fn write_to(self, mut input: impl Write) -> io::Result<()> {
        writeln!(input, "{}", self.0)?;
        input.flush()
    }
}

/// Local meter fields can arrive independently. Zero is a reported value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QuotaMeter {
    pub used_percent: Option<Percent>,
    pub resets_at: Option<Timestamp>,
}

impl QuotaMeter {
    pub fn window(self, kind: WindowKind) -> Option<UsageWindow> {
        Some(UsageWindow {
            kind,
            used_percent: self.used_percent?,
            resets_at: self.resets_at,
        })
    }

    fn parse(value: &Value) -> Result<Self> {
        let fields = object(value, "meter")?;
        let used = optional(fields, "used_percent", percent)?;
        let remaining = optional(fields, "remaining_percent", percent)?;
        let reported_used = remaining.map(|value| Percent::new(100 - value.get()).unwrap());
        if used.zip(reported_used).is_some_and(|(a, b)| a != b) {
            return Err(AdapterError::InvalidReport("used_percent"));
        }
        Ok(Self {
            used_percent: used.or(reported_used),
            resets_at: optional(fields, "resets_at", Value::as_i64)?.map(Timestamp),
        })
    }
}

fn percent(value: &Value) -> Option<Percent> {
    let value = u8::try_from(value.as_u64()?).ok()?;
    Percent::new(value).ok()
}

type Fields = Map<String, Value>;

fn object<'a>(value: &'a Value, field: &'static str) -> Result<&'a Fields> {
    value.as_object().ok_or(AdapterError::InvalidReport(field))
}

fn optional<T>(
    fields: &Fields,
    name: &'static str,
    parse: impl FnOnce(&Value) -> Option<T>,
) -> Result<Option<T>> {
    match fields.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => parse(value)
            .map(Some)
            .ok_or(AdapterError::InvalidReport(name)),
    }
}

fn optional_text(fields: &Fields, name: &'static str) -> Result<Option<String>> {
    optional(fields, name, |value| {
        value
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
    })
}

fn required_text(fields: &Fields, name: &'static str) -> Result<String> {
    optional_text(fields, name)?.ok_or(AdapterError::InvalidReport(name))
}

fn json(input: &[u8]) -> Result<Value> {
    serde_json::from_slice(input).map_err(|_| AdapterError::InvalidReport("JSON"))
}
