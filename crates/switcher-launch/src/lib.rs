//! Resolve and replace the Linux CLI shim process.

#![cfg(target_os = "linux")]

mod target;

pub use target::{FileIdentity, LaunchError, ResolvedTarget, TargetResolver};

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HarnessName {
    Codex,
    Claude,
    Antigravity,
    Grok,
    OpenCode,
    Gemini,
    Copilot,
}

impl HarnessName {
    pub fn from_argv0(argv0: &OsStr) -> Option<Self> {
        Self::from_basename(Path::new(argv0).file_name()?)
    }

    fn from_basename(name: &OsStr) -> Option<Self> {
        Some(match name.as_encoded_bytes() {
            b"codex" => Self::Codex,
            b"claude" => Self::Claude,
            b"agy" | b"antigravity" => Self::Antigravity,
            b"grok" => Self::Grok,
            b"opencode" => Self::OpenCode,
            b"gemini" => Self::Gemini,
            b"copilot" => Self::Copilot,
            _ => return None,
        })
    }
}

#[derive(Debug, Default)]
pub struct EnvPatch(BTreeMap<OsString, Option<OsString>>);

impl EnvPatch {
    pub fn apply(&self, command: &mut Command) {
        for (key, value) in &self.0 {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
    }
    pub fn set(&mut self, key: impl Into<OsString>, value: impl Into<OsString>) {
        self.0.insert(key.into(), Some(value.into()));
    }

    pub fn unset(&mut self, key: impl Into<OsString>) {
        self.0.insert(key.into(), None);
    }
}

#[derive(Debug, Default)]
pub struct CallerOverrides {
    pub env: EnvPatch,
    pub cwd: Option<PathBuf>,
    pub arg0: Option<OsString>,
}

#[derive(Debug)]
pub struct LaunchPlan {
    pub target: ResolvedTarget,
    /// Arguments following argv[0].
    pub args: Vec<OsString>,
    pub overrides: CallerOverrides,
}

pub fn replace_process(plan: &LaunchPlan) -> io::Error {
    let mut command = Command::new(plan.target.path());
    command.args(&plan.args);
    plan.overrides.env.apply(&mut command);
    if let Some(cwd) = &plan.overrides.cwd {
        command.current_dir(cwd);
    }
    if let Some(arg0) = &plan.overrides.arg0 {
        command.arg0(arg0);
    }
    command.exec()
}
