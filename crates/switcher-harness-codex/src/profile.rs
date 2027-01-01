use crate::{files, setup, CodexError, Result};
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt};
use std::path::{Path, PathBuf};
use switcher_domain::{AccountId, Provider, Revision};
use switcher_launch::EnvPatch;
use switcher_state::SelectionSnapshot;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexProfile {
    pub account: AccountId,
    pub native_account_id: Option<String>,
    pub revision: Revision,
    pub home: PathBuf,
    pub auth_store: setup::AuthStore,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CodexHomeStrategy {
    Default,
    Caller(PathBuf),
    Managed(CodexProfile),
}

#[derive(Debug)]
pub struct CallerHomeConflict {
    pub caller: PathBuf,
    pub selected: PathBuf,
}

#[derive(Debug)]
pub struct CodexLaunchBinding {
    pub strategy: CodexHomeStrategy,
    pub env: EnvPatch,
}

/// Reuse an already prepared directory without creating files at launch.
pub fn env_patch(home: &Path, caller: Option<&Path>, native: &Path) -> Result<EnvPatch> {
    if let Some(path) = caller.filter(|p| *p != home && *p != native) {
        return Err(CodexError::CallerHomeConflict(CallerHomeConflict {
            caller: path.into(),
            selected: home.into(),
        }));
    }
    let mut env = EnvPatch::default();
    env.set("CODEX_HOME", home);
    Ok(env)
}

/// `profile_root` is the absolute parent of the managed account directories.
pub fn prepare_launch_env(
    selection: &SelectionSnapshot,
    caller_codex_home: Option<&Path>,
    profile_root: &Path,
) -> Result<CodexLaunchBinding> {
    let home = std::env::var_os("HOME").ok_or(CodexError::UnsafePath)?;
    prepare_launch_env_in(
        selection,
        caller_codex_home,
        profile_root,
        &PathBuf::from(home).join(".codex"),
    )
}

/// Explicit native install location, also useful for an isolated installation.
pub fn prepare_launch_env_in(
    selection: &SelectionSnapshot,
    caller: Option<&Path>,
    root: &Path,
    native: &Path,
) -> Result<CodexLaunchBinding> {
    if selection.provider != Provider::Codex {
        return Err(CodexError::InvalidSelection);
    }
    let mut env = EnvPatch::default();
    let Some(id) = &selection.active else {
        let strategy = match caller {
            Some(path) => {
                env.set("CODEX_HOME", path);
                CodexHomeStrategy::Caller(path.to_owned())
            }
            None => CodexHomeStrategy::Default,
        };
        return Ok(CodexLaunchBinding { strategy, env });
    };
    if selection
        .binding_ref
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
        || matches!(id.as_str(), "." | "..")
        || id.as_str().contains('/')
    {
        return Err(CodexError::InvalidSelection);
    }
    let home = root.join(id.as_str());
    let env = env_patch(&home, caller, native)?;
    if !root.is_absolute() || !native.is_absolute() || native.starts_with(root) {
        return Err(CodexError::UnsafePath);
    }
    files::directory(native)?;
    files::directory(root)?;
    let canonical_root = root.canonicalize()?;
    let canonical_native = native.canonicalize()?;
    if canonical_native.starts_with(&canonical_root)
        || canonical_root.starts_with(&canonical_native)
    {
        return Err(CodexError::UnsafePath);
    }
    files::directory(&home)?;
    if home.metadata()?.mode() & 0o077 != 0 {
        return Err(CodexError::UnsafePath);
    }
    let _guard = files::lock(&home)?;
    files::regular(&home.join("auth.json"))?;
    let auth_store = setup::auth_store(native)?;
    // Never mirror a whole home. In particular auth.json and the reset journal
    // are local, while the history and its session index travel together.
    let directories = [
        "skills",
        "sessions",
        "archived_sessions",
        "rules",
        "approvals",
    ];
    for name in directories {
        files::directory(&native.join(name))?;
    }
    for name in directories.into_iter().chain([
        "config.toml",
        "history.jsonl",
        "session_index.jsonl",
        "AGENTS.md",
    ]) {
        let source = native.join(name);
        let link = home.join(name);
        match symlink(&source, &link) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if fs::read_link(&link).ok().as_ref() != Some(&source) {
                    return Err(CodexError::UnsafePath);
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    let profile = CodexProfile {
        account: id.clone(),
        native_account_id: selection.native_account_id.clone(),
        revision: selection.revision,
        home,
        auth_store,
    };
    Ok(CodexLaunchBinding {
        strategy: CodexHomeStrategy::Managed(profile),
        env,
    })
}
