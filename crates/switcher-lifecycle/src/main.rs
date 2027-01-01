#![forbid(unsafe_code)]

use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use switcher_domain::AccountId;
use switcher_lifecycle::{
    CodexSelection, Confirmation, Error, FilesystemOnly, HandBackManager, InstallPlan,
    LocalService, Result, SystemdUser,
};

const HELP: &str = "Usage: switcher-lifecycle [--files-only] COMMAND
  install ARTIFACT
  uninstall
  autostart enable|disable|status
  recover
  hand-back --confirm [PROFILE_ROOT ACCOUNT_ID]
  re-enable --confirm

Paths use HOME, XDG_CONFIG_HOME, XDG_STATE_HOME and optional SWITCHER_PREFIX.
--files-only stages installation files in an isolated home without systemd.";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("switcher-lifecycle: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let (service, args): (&dyn LocalService, &[_]) = match args.split_first() {
        Some((flag, rest)) if flag == "--files-only" => (&FilesystemOnly, rest),
        _ => (&SystemdUser, &args),
    };
    let args: Vec<_> = args.iter().map(|arg| arg.as_os_str()).collect();
    if args.is_empty() || args == [OsStr::new("--help")] {
        println!("{HELP}");
        return Ok(());
    }

    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or(Error::Invalid("set HOME"))?;
    let config = xdg_path("XDG_CONFIG_HOME", home.join(".config"));
    let state = xdg_path("XDG_STATE_HOME", home.join(".local/state"));
    let prefix = env::var_os("SWITCHER_PREFIX").map(PathBuf::from);
    let plan = InstallPlan::with_xdg(home, prefix, config, state)?;
    let hand_back = || {
        let manager = HandBackManager::new(&plan, service);
        match env::var_os("CODEX_HOME") {
            Some(path) => manager.with_codex_home(path.into()),
            None => Ok(manager),
        }
    };

    match args.as_slice() {
        [cmd, artifact] if *cmd == "install" => {
            let path = Path::new(artifact);
            let path = if path.is_absolute() {
                path.to_owned()
            } else {
                env::current_dir()?.join(path)
            };
            plan.install(&path, service)?;
        }
        [cmd] if *cmd == "uninstall" => show_preserved(&plan.uninstall(service)?.preserved),
        [cmd] if *cmd == "recover" => {
            let recovery = plan.recover(service)?;
            if recovery.rolled_back {
                println!("Rolled back interrupted lifecycle operation");
            }
            show_preserved(&recovery.preserved);
        }
        [cmd, action] if *cmd == "autostart" => {
            let status = match action.to_str() {
                Some("status") => plan.autostart_status()?,
                Some("enable") => plan.set_autostart(true, service)?,
                Some("disable") => plan.set_autostart(false, service)?,
                _ => return Err(Error::Invalid(HELP)),
            };
            println!("{status:?}");
        }
        [cmd, flag, selection @ ..] if *cmd == "hand-back" && *flag == "--confirm" => {
            let selection = match selection {
                [] => None,
                [root, account] => {
                    let account = account
                        .to_str()
                        .ok_or(Error::Invalid("expected a UTF-8 account ID"))?;
                    let account = AccountId::new(account).map_err(Error::Invalid)?;
                    Some(CodexSelection::new(account, PathBuf::from(root))?)
                }
                _ => return Err(Error::Invalid(HELP)),
            };
            let report = hand_back()?.hand_back(Confirmation::Confirmed, selection.as_ref())?;
            println!("Codex login: {:?}", report.codex_login);
            show_preserved(&report.external_edits);
        }
        [cmd, flag] if *cmd == "re-enable" && *flag == "--confirm" => {
            if let Some(report) = hand_back()?.reenable(Confirmation::Confirmed)? {
                show_preserved(&report.external_edits);
            }
        }
        [cmd, ..] if *cmd == "hand-back" || *cmd == "re-enable" => {
            return Err(Error::ConfirmationRequired);
        }
        _ => return Err(Error::Invalid(HELP)),
    }
    Ok(())
}

fn xdg_path(var: &str, default: PathBuf) -> PathBuf {
    env::var_os(var)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or(default)
}

fn show_preserved(paths: &[PathBuf]) {
    for path in paths {
        println!("Preserved {}", path.display());
    }
}
