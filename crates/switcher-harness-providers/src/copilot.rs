//! Copilot account selection and separate subscription and session usage.

use crate::{
    command, json, object, optional, optional_text, AdapterError, HarnessAdapter, Profile,
    QuotaMeter, Result, SlashCommand,
};
use serde_json::Value;
use std::collections::BTreeSet;
use std::ffi::c_int;
use std::fs::{File, TryLockError};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use switcher_domain::Provider;

#[derive(Debug)]
pub struct Copilot;

impl HarnessAdapter for Copilot {
    const PROVIDER: Provider = Provider::Copilot;
    const HOME_VARIABLE: Option<&'static str> = Some("COPILOT_HOME");
    const CLEAR_ENV: &'static [&'static str] =
        &["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"];
}

impl Copilot {
    pub const USER_LIST: SlashCommand = SlashCommand("/user list");
    pub const USER_SWITCH: SlashCommand = SlashCommand("/user switch");
    pub const USAGE: SlashCommand = SlashCommand("/usage");

    pub fn device_login(profile: &Profile<Self>, executable: Option<&Path>) -> Result<Command> {
        let mut command = Self::launch(profile, executable)?;
        command.arg("login");
        Ok(command)
    }

    pub fn launch(profile: &Profile<Self>, executable: Option<&Path>) -> Result<Command> {
        let mut command = profile.command(executable)?;
        guard(&mut command, profile.home())?;
        Ok(command)
    }
}

/// A caller-supplied native Copilot store used for existing CLI login import.
/// All managed operations on this store share the same last-used account.
#[derive(Clone, Debug)]
pub struct NativeStore(PathBuf);

impl NativeStore {
    pub fn open(home: &Path) -> Result<Self> {
        if !home.is_absolute() {
            return Err(AdapterError::UnsafeProfile);
        }
        let home = home.canonicalize()?;
        if !home.is_dir() {
            return Err(AdapterError::UnsafeProfile);
        }
        Ok(Self(home))
    }

    /// Drive /user list, /user switch and follow-up verification in this same
    /// process. Starting a second managed process on this store returns StoreBusy.
    pub fn launch(&self, executable: Option<&Path>) -> Result<Command> {
        let mut command = command(Provider::Copilot, executable)?;
        command.env("COPILOT_HOME", &self.0);
        for key in Copilot::CLEAR_ENV {
            command.env_remove(key);
        }
        guard(&mut command, &self.0)?;
        Ok(command)
    }

    pub fn import_selected(&self, users: &CopilotUsers) -> Result<NativeLogin> {
        let account = users
            .selected
            .clone()
            .ok_or(AdapterError::IdentityMismatch)?;
        Ok(NativeLogin {
            store: self.clone(),
            account,
        })
    }
}

#[derive(Clone, Debug)]
pub struct NativeLogin {
    pub store: NativeStore,
    pub account: String,
}

impl NativeLogin {
    pub fn verify_selected(&self, users: &CopilotUsers) -> Result<()> {
        users.verify_selected(&self.account)
    }
}

fn guard(command: &mut Command, home: &Path) -> Result<()> {
    // Lock the store's directory inode so aliases of the same store collide.
    let lease = File::open(home)?;
    lease.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => AdapterError::StoreBusy,
        TryLockError::Error(error) => AdapterError::Io(error),
    })?;
    const F_SETFD: c_int = 2;
    unsafe extern "C" {
        fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    }
    // SAFETY: the closure owns the live descriptor. fcntl is async-signal-safe,
    // and only the harness inherits the lease when exec succeeds.
    unsafe {
        command.pre_exec(move || {
            if fcntl(lease.as_raw_fd(), F_SETFD, 0 as c_int) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopilotUsers {
    pub accounts: BTreeSet<String>,
    pub selected: Option<String>,
}

impl CopilotUsers {
    /// Decode the accounts and current marker from a local /user list report.
    pub fn parse(input: &[u8]) -> Result<Self> {
        let report = json(input)?;
        let fields = object(&report, "Copilot users")?;
        let accounts = fields
            .get("accounts")
            .and_then(Value::as_array)
            .ok_or(AdapterError::InvalidReport("accounts"))?;
        let accounts = accounts
            .iter()
            .map(|user| {
                user.as_str()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
                    .ok_or(AdapterError::InvalidReport("accounts"))
            })
            .collect::<Result<BTreeSet<_>>>()?;
        let selected = optional_text(fields, "selected")?;
        if selected.as_ref().is_some_and(|id| !accounts.contains(id)) {
            return Err(AdapterError::InvalidReport("selected"));
        }
        Ok(Self { accounts, selected })
    }

    /// Call on the fresh list after the official account picker returns. Also
    /// detects selection drift when rechecking an imported login.
    pub fn verify_selected(&self, requested: &str) -> Result<()> {
        if self.selected.as_deref() != Some(requested) {
            return Err(AdapterError::IdentityMismatch);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubscriptionMeters {
    pub chat: Option<QuotaMeter>,
    pub completions: Option<QuotaMeter>,
    pub premium_requests: Option<QuotaMeter>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BillingRoute {
    Subscription(SubscriptionMeters),
    Byok,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSpend {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub premium_requests: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopilotUsage {
    pub account: Option<String>,
    pub route: BillingRoute,
    pub session: Option<SessionSpend>,
}

impl CopilotUsage {
    pub fn parse(profile: &Profile<Copilot>, input: &[u8]) -> Result<Self> {
        let usage = Self::parse_local(input)?;
        profile.verify_account(usage.account.as_deref())?;
        Ok(usage)
    }

    pub fn parse_import(login: &NativeLogin, input: &[u8]) -> Result<Self> {
        let usage = Self::parse_local(input)?;
        if usage.account.as_deref() != Some(&login.account) {
            return Err(AdapterError::IdentityMismatch);
        }
        Ok(usage)
    }

    fn parse_local(input: &[u8]) -> Result<Self> {
        let report = json(input)?;
        let fields = object(&report, "Copilot usage")?;
        let account = optional_text(fields, "account")?;
        let route = match optional_text(fields, "billing_route")?.as_deref() {
            Some("subscription") => {
                let subscription = fields.get("subscription").filter(|value| !value.is_null());
                let subscription = subscription
                    .map(|v| object(v, "subscription"))
                    .transpose()?;
                let meter = |name| {
                    subscription
                        .and_then(|m| m.get(name))
                        .filter(|value| !value.is_null())
                        .map(QuotaMeter::parse)
                        .transpose()
                };
                BillingRoute::Subscription(SubscriptionMeters {
                    chat: meter("Chat")?,
                    completions: meter("Completions")?,
                    premium_requests: meter("Premium Requests")?,
                })
            }
            Some("byok") => BillingRoute::Byok,
            Some(_) | None => BillingRoute::Unknown,
        };
        let session = fields
            .get("session")
            .filter(|value| !value.is_null())
            .map(|value| {
                let session = object(value, "session")?;
                Ok::<_, AdapterError>(SessionSpend {
                    input_tokens: optional(session, "input_tokens", Value::as_u64)?,
                    output_tokens: optional(session, "output_tokens", Value::as_u64)?,
                    premium_requests: optional(session, "premium_requests", Value::as_u64)?,
                })
            })
            .transpose()?;
        Ok(Self {
            account,
            route,
            session,
        })
    }
}
