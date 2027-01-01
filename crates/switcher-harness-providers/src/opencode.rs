//! OpenCode Go key enrollment and subscription windows.

use crate::{
    json, object, optional_text, private_directory, required_text, AdapterError, HarnessAdapter,
    Profile, QuotaMeter, Result, SlashCommand,
};
use serde_json::{json, Map, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use switcher_domain::{Provider, UsageWindow, WindowKind};

#[derive(Debug)]
pub struct OpenCodeGo;

impl HarnessAdapter for OpenCodeGo {
    const PROVIDER: Provider = Provider::OpenCode;
    const HOME_VARIABLE: Option<&'static str> = None;
    const CLEAR_ENV: &'static [&'static str] = &[
        "OPENCODE_AUTH_CONTENT",
        "OPENCODE_GO_API_KEY",
        "OPENCODE_CONFIG",
        "OPENCODE_CONFIG_DIR",
        "OPENCODE_CONFIG_CONTENT",
        "OPENCODE_TEST_HOME",
    ];
}

pub enum KeyInput<'a> {
    CliArgument(&'a str),
    CliStdin(&'a mut dyn Read),
    Web(&'a str),
}

impl OpenCodeGo {
    pub const CONNECT: SlashCommand = SlashCommand("/connect");
    pub const PRODUCT: &str = "OpenCode Go";
    pub const PROVIDER_ID: &str = "opencode-go";

    pub fn launch(profile: &Profile<Self>, executable: Option<&Path>) -> Result<Command> {
        profile.command(executable)
    }

    /// Stage a key in the official OpenCode auth store under the Go provider
    /// ID. Confirm the selected route from a harness report before accepting
    /// enrollment as an observed Go subscription.
    pub fn enroll_key(profile: &Profile<Self>, input: KeyInput<'_>) -> Result<()> {
        const MAX_KEY_BYTES: usize = 4096;
        let mut stdin_key = String::new();
        let key = match input {
            KeyInput::CliArgument(key) | KeyInput::Web(key) => key,
            KeyInput::CliStdin(reader) => {
                let mut bytes = Vec::new();
                reader
                    .take((MAX_KEY_BYTES + 1) as u64)
                    .read_to_end(&mut bytes)?;
                stdin_key
                    .push_str(std::str::from_utf8(&bytes).map_err(|_| AdapterError::InvalidKey)?);
                &stdin_key
            }
        };
        let trimmed = key.trim();
        if key.len() > MAX_KEY_BYTES
            || trimmed.is_empty()
            || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(AdapterError::InvalidKey);
        }
        let directory = profile.home().join("data/opencode");
        private_directory(&directory, true)?;
        let lock = File::open(&directory)?;
        lock.lock()?;
        let path = directory.join("auth.json");
        let mut auth = match path.symlink_metadata() {
            Ok(meta) if meta.is_file() => {
                let file = json(&fs::read(&path)?)?;
                object(&file, "OpenCode auth store")?.clone()
            }
            Ok(_) => return Err(AdapterError::UnsafeProfile),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Map::new(),
            Err(error) => return Err(error.into()),
        };
        auth.insert(
            Self::PROVIDER_ID.into(),
            json!({"type": "api", "key": trimmed}),
        );
        write_auth_file(&path, &auth)
    }
}

fn write_auth_file(path: &Path, auth: &Map<String, Value>) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        serde_json::to_writer(&mut file, auth).map_err(io::Error::other)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoUsage {
    pub account: Option<String>,
    pub session: Option<QuotaMeter>,
    pub weekly: Option<QuotaMeter>,
    pub monthly: Option<QuotaMeter>,
}

impl GoUsage {
    /// Decode a local report for the route selected by the harness. A stored
    /// key or a Go-prefixed meter alone cannot prove which product is active.
    pub fn parse(profile: &Profile<OpenCodeGo>, input: &[u8]) -> Result<Self> {
        let report = json(input)?;
        let fields = object(&report, "OpenCode usage")?;
        if required_text(fields, "product")? != OpenCodeGo::PRODUCT
            || optional_text(fields, "provider_id")?.is_some_and(|id| id != OpenCodeGo::PROVIDER_ID)
        {
            return Err(AdapterError::WrongProduct);
        }
        let account = optional_text(fields, "account")?;
        profile.verify_account(account.as_deref())?;
        let mut usage = Self {
            account,
            session: None,
            weekly: None,
            monthly: None,
        };
        if let Some(windows) = fields.get("windows").filter(|value| !value.is_null()) {
            for (name, meter) in object(windows, "windows")? {
                let slot = match name.as_str() {
                    "Go Session" => &mut usage.session,
                    "Go Weekly" => &mut usage.weekly,
                    "Go Monthly" => &mut usage.monthly,
                    _ => continue,
                };
                if !meter.is_null() {
                    *slot = Some(QuotaMeter::parse(meter)?);
                }
            }
        }
        Ok(usage)
    }

    pub fn windows(&self) -> impl Iterator<Item = UsageWindow> {
        [
            (self.session, WindowKind::Session),
            (self.weekly, WindowKind::Weekly),
            (self.monthly, WindowKind::Monthly),
        ]
        .into_iter()
        .filter_map(|(meter, kind)| meter?.window(kind))
    }
}
