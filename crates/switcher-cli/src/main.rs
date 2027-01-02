mod commands;
mod output;
mod utilities;

use serde_json::{json, Value};
use std::env;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use switcher_control::{serve, LocalToken, Service};
use switcher_core::launch::{
    replace_process, CallerOverrides, HarnessName, LaunchPlan, TargetResolver,
};
use switcher_core::StateStore;

#[derive(Clone, Copy)]
#[repr(u8)]
enum Exit {
    Success = 0,
    Failure = 1,
    Usage = 2,
    Unavailable = 3,
}

struct Failure(Exit, String);
type Result<T> = std::result::Result<T, Failure>;

fn usage(msg: impl Into<String>) -> Failure {
    Failure(Exit::Usage, msg.into())
}
fn failure(e: impl std::fmt::Display) -> Failure {
    Failure(Exit::Failure, e.to_string())
}

impl From<switcher_control::Error> for Failure {
    fn from(e: switcher_control::Error) -> Self {
        Self(
            match e.status {
                400 => Exit::Usage,
                503 => Exit::Unavailable,
                _ => Exit::Failure,
            },
            e.message,
        )
    }
}

fn database() -> Option<PathBuf> {
    env::var_os("SWITCHER_STATE_DB")
        .map(PathBuf::from)
        .or_else(|| {
            let home = env::var_os("XDG_STATE_HOME")
                .map(PathBuf::from)
                .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
            Some(home.join("switcher/state.db"))
        })
}

fn shim(
    argv0: std::ffi::OsString,
    args: env::ArgsOs,
) -> std::result::Result<std::convert::Infallible, Box<dyn std::error::Error>> {
    let configured = env::var_os("SWITCHER_SHIM_TARGET");
    let target = TargetResolver::for_current_process()?.resolve_target(
        &argv0,
        configured.as_deref().map(Path::new),
        env::var_os("PATH").as_deref(),
    )?;
    let args: Vec<_> = args.collect();
    let mut overrides = CallerOverrides {
        env: database()
            .zip(HarnessName::from_argv0(&argv0))
            .map(|(db, name)| switcher_control::launch_env(&db, name, &args))
            .transpose()?
            .flatten()
            .unwrap_or_default(),
        arg0: Some(argv0),
        ..Default::default()
    };
    if configured.is_some() {
        overrides.env.unset("SWITCHER_SHIM_TARGET");
    }
    Err(replace_process(&LaunchPlan {
        target,
        args,
        overrides,
    })
    .into())
}

fn main() -> ExitCode {
    let mut args = env::args_os();
    let argv0 = args.next().unwrap_or_default();
    if HarnessName::from_argv0(&argv0).is_some() {
        let Err(error) = shim(argv0, args);
        eprintln!("switcher: {error}");
        return ExitCode::from(126);
    }
    let args: Vec<_> = args.collect();
    let json = args.iter().any(|arg| arg == "--json");
    let result = args
        .into_iter()
        .map(|arg| {
            arg.into_string()
                .map_err(|_| usage("expected UTF-8 management arguments"))
        })
        .collect::<Result<Vec<_>>>()
        .and_then(|args| run(&args, json));
    let exit = match result {
        Ok(()) => Exit::Success,
        Err(Failure(exit, msg)) => {
            if json {
                let code = match exit {
                    Exit::Unavailable => "not_running",
                    Exit::Usage => "usage",
                    _ => "failed",
                };
                println!("{}", json!({"error":msg,"code":code}))
            } else {
                eprintln!("switcher: {msg}")
            }
            exit
        }
    };
    ExitCode::from(exit as u8)
}

fn run(args: &[String], json: bool) -> Result<()> {
    let mut address = env::var("SWITCHER_ADDR")
        .or_else(|_| env::var("SWITCHER_URL"))
        .unwrap_or_else(|_| "127.0.0.1:8787".into());
    let mut words = Vec::new();
    let mut iter = args.iter().map(String::as_str);
    while let Some(arg) = iter.next() {
        match arg {
            "--json" => (),
            "--addr" | "--url" => {
                address = iter
                    .next()
                    .ok_or_else(|| usage("missing --addr value"))?
                    .into()
            }
            _ if arg.starts_with("--url=") => address = arg[6..].into(),
            _ if arg.starts_with("--addr=") => address = arg[7..].into(),
            _ => words.push(arg),
        }
    }
    let (cmd, params) = words.split_first().unwrap_or((&"serve", &[]));
    let cmd = match *cmd {
        "--help" | "-h" => "help",
        "--version" | "-V" => "version",
        other => other,
    };
    let value = match (cmd, params) {
        ("help", []) => Value::String(commands::help(None)?),
        ("help", [name]) => Value::String(commands::help(Some(name))?),
        (name, ["--help" | "-h"]) => Value::String(commands::help(Some(name))?),
        ("install" | "uninstall" | "install-cli", _) => utilities::install(cmd, params)?,
        ("antigravity-statusline", [] | ["--other-models"]) => {
            utilities::statusline(!params.is_empty())?
        }
        ("version", []) => json!({"version":env!("CARGO_PKG_VERSION")}),
        ("licenses", []) => json!({
            "argon2": "MIT OR Apache-2.0", "ed25519-dalek":"BSD-3-Clause","curve25519-dalek":"BSD-3-Clause","SQLite": "Public domain", "libsqlite3-sys": "MIT", "sha2": "MIT OR Apache-2.0",
            "serde_json": "MIT OR Apache-2.0", "libc": "MIT OR Apache-2.0"
        }),
        _ => {
            if let Some(url) = address.strip_prefix("http://") {
                address = url.trim_end_matches('/').to_owned();
            }
            if let Some(port) = address.strip_prefix("localhost:") {
                address = format!("127.0.0.1:{port}");
            }
            let addr: SocketAddr = address
                .parse()
                .map_err(|_| usage("expected --addr IP:PORT"))?;
            if !addr.ip().is_loopback() {
                return Err(usage("expected loopback address"));
            }
            if cmd == "serve" && params.is_empty() {
                let listener = TcpListener::bind(addr).map_err(failure)?;
                let db = database().ok_or_else(|| usage("set SWITCHER_STATE_DB"))?;
                let service = Service::new(StateStore::open(&db).map_err(failure)?);
                let token = LocalToken::load_or_create(&db).map_err(failure)?;
                let bound = listener.local_addr().map_err(failure)?;
                if json {
                    println!("{}", json!({"event":"listening","addr":bound.to_string()}))
                } else {
                    println!("Listening on {bound}")
                }
                return serve(listener, service, token).map_err(failure);
            }
            if cmd == "start" && params.is_empty() {
                utilities::start(addr)?
            } else if matches!(cmd, "tray" | "open") && params.is_empty() {
                utilities::open(addr, cmd == "tray", json)?
            } else if cmd == "login" && params.contains(&"--wait") {
                let args: Vec<_> = params.iter().copied().filter(|p| *p != "--wait").collect();
                if args.len() + 1 != params.len()
                    || !matches!(args.as_slice(), [_] | [_, "--harness"])
                {
                    return Err(usage("expected login PROVIDER [--harness] --wait"));
                }
                let pending = commands::invoke(addr, cmd, &args)?;
                let state = pending["state"]
                    .as_str()
                    .ok_or_else(|| failure("missing login state"))?;
                output::print(cmd, &pending, json);
                let mut last_output = pending["output"].clone();
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    let event = commands::invoke(addr, cmd, &["status", state])?;
                    if event["status"] != "pending" {
                        break event;
                    }
                    if event["output"] != last_output {
                        output::print(cmd, &event, json);
                        last_output = event["output"].clone();
                    }
                }
            } else {
                commands::invoke(addr, cmd, params)?
            }
        }
    };
    output::print(cmd, &value, json);
    Ok(())
}
