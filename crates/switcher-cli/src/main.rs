#![forbid(unsafe_code)]
mod commands;

use serde_json::{json, Value};
use std::env;
use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use switcher_control::{run_bounded_status, serve, InstallPlan, LocalToken, Service};
use switcher_core::launch::{replace_process, resolve_target};
use switcher_core::{Provider, StateStore, Timestamp};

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
        let code = match e.status {
            400 => Exit::Usage,
            503 => Exit::Unavailable,
            _ => Exit::Failure,
        };
        Self(code, e.message)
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
    provider: Provider,
    argv0: std::ffi::OsString,
    args: env::ArgsOs,
) -> std::result::Result<std::convert::Infallible, Box<dyn std::error::Error>> {
    let configured = env::var_os("SWITCHER_SHIM_TARGET");
    let target = resolve_target(
        &argv0,
        configured.as_deref().map(Path::new),
        env::var_os("PATH").as_deref(),
    )?;
    let args: Vec<_> = args.collect();
    let mut env = database()
        .map(|db| switcher_control::launch_env(&db, provider, &args))
        .transpose()?
        .flatten()
        .unwrap_or_default();
    if configured.is_some() {
        env.unset("SWITCHER_SHIM_TARGET");
    }
    Err(replace_process(&target, &args, &argv0, &env).into())
}

fn main() -> ExitCode {
    let mut args = env::args_os();
    let argv0 = args.next().unwrap_or_default();
    if let Some(provider) = Provider::from_argv0(&argv0) {
        let Err(error) = shim(provider, argv0, args);
        eprintln!("switcher: {error}");
        return ExitCode::from(126);
    }
    let args: Vec<_> = args.collect();
    let json = args.iter().any(|arg| arg == "--json");
    let result = args
        .into_iter()
        .map(|a| {
            a.into_string()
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
                    .into();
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
        ("install" | "uninstall" | "install-cli", _) => cmd_install(cmd, params)?,
        ("antigravity-statusline", [] | ["--other-models"]) => cmd_statusline(!params.is_empty())?,
        ("version", []) => json!({"version":env!("CARGO_PKG_VERSION")}),
        ("licenses", []) => json!({
            "argon2": "MIT OR Apache-2.0", "ed25519-dalek": "BSD-3-Clause", "curve25519-dalek": "BSD-3-Clause",
            "SQLite": "Public domain", "libsqlite3-sys": "MIT", "sha2": "MIT OR Apache-2.0",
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
                    println!("{}", json!({"event":"listening","addr":bound.to_string()}));
                } else {
                    println!("Listening on {bound}");
                }
                return serve(listener, service, token).map_err(failure);
            }
            if cmd == "start" && params.is_empty() {
                cmd_start(addr)?
            } else if matches!(cmd, "tray" | "open") && params.is_empty() {
                cmd_open(addr, cmd == "tray", json)?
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
                print_output(cmd, &pending, json);
                let mut last_output = pending["output"].clone();
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    let event = commands::invoke(addr, cmd, &["status", state])?;
                    if event["status"] != "pending" {
                        break event;
                    }
                    if event["output"] != last_output {
                        print_output(cmd, &event, json);
                        last_output = event["output"].clone();
                    }
                }
            } else {
                commands::invoke(addr, cmd, params)?
            }
        }
    };
    print_output(cmd, &value, json);
    Ok(())
}

fn cmd_install(cmd: &str, args: &[&str]) -> Result<Value> {
    let exe = env::current_exe().map_err(failure)?;
    if cmd == "install-cli" {
        let dir = match args {
            [] => InstallPlan::from_env()?
                .binary()
                .parent()
                .unwrap()
                .to_owned(),
            ["--dir", dir] => PathBuf::from(dir),
            _ => return Err(usage("expected install-cli [--dir DIR]")),
        };
        std::fs::create_dir_all(&dir).map_err(failure)?;
        let link = dir.join("switcher");
        if link.canonicalize().ok().as_ref() != Some(&exe) {
            std::os::unix::fs::symlink(&exe, &link).map_err(failure)?;
        }
        return Ok(json!({"path":link}));
    }
    let remove = cmd == "uninstall";
    if !matches!(
        (remove, args),
        (false, [] | ["--files-only"])
            | (
                true,
                ["--yes"] | ["--yes", "--files-only"] | ["--files-only", "--yes"]
            )
    ) {
        return Err(usage(
            "expected install [--files-only] or uninstall --yes [--files-only]",
        ));
    }
    let plan = InstallPlan::from_env()?;
    let use_systemd = !args.contains(&"--files-only") && env::var_os("XDG_RUNTIME_DIR").is_some();
    if remove {
        Ok(json!({"preserved": plan.uninstall(use_systemd)?, "installed": false}))
    } else {
        plan.install(&exe, use_systemd)?;
        Ok(json!({"installed": true, "binary": plan.binary(), "shims": plan.shim_dir()}))
    }
}

fn cmd_open(addr: SocketAddr, compact: bool, json: bool) -> Result<Value> {
    const BROWSER_OPEN_TIMEOUT: Duration = Duration::from_secs(10);
    let url = format!("http://{addr}/{}", if compact { "compact" } else { "" });
    let opened =
        (env::var_os("DISPLAY").is_some() || env::var_os("WAYLAND_DISPLAY").is_some()) && !json;
    if opened {
        let mut cmd = Command::new("xdg-open");
        cmd.arg(&url);
        if !run_bounded_status(cmd, BROWSER_OPEN_TIMEOUT)? {
            return Err(failure("could not open browser"));
        }
    }
    Ok(json!({"url":url,"opened":opened}))
}

fn cmd_start(addr: SocketAddr) -> Result<Value> {
    if addr.port() != 0 && commands::invoke(addr, "status", &[]).is_ok() {
        return Ok(json!({"addr":addr.to_string(),"status":"running"}));
    }
    let mut child = Command::new(env::current_exe().map_err(failure)?)
        .args(["serve", "--json", "--addr", &addr.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(failure)?;
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .map_err(failure)?;
    let value: Value = serde_json::from_str(&line).map_err(failure)?;
    if value["event"] != "listening" {
        let _ = child.wait();
        return Err(failure(value["error"].as_str().unwrap_or("startup failed")));
    }
    Ok(value)
}

fn cmd_statusline(other: bool) -> Result<Value> {
    let mut input = vec![];
    std::io::stdin()
        .take(1024 * 1024 + 1)
        .read_to_end(&mut input)
        .map_err(failure)?;
    if input.len() > 1024 * 1024 {
        return Err(usage("status payload too large"));
    }
    if input.is_empty() {
        return Ok(json!(""));
    }
    let at = Timestamp(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(failure)?
            .as_secs() as i64,
    );
    Ok(json!(switcher_control::antigravity_statusline(
        &input, at, other
    )
    .map_err(failure)?))
}

fn print_output(cmd: &str, value: &Value, json: bool) {
    let field = |v: &Value| match v {
        Value::String(t) => t.escape_default().to_string(),
        Value::Null => "-".into(),
        other => other.to_string(),
    };
    if json {
        println!("{value}");
    } else if cmd == "status" || cmd == "accounts" {
        let accounts = if cmd == "status" {
            &value["accounts"]
        } else {
            value
        };
        println!(
            "{:<10} {:<32} {:<10} {:<7} {:<10} EMAIL",
            "PROVIDER", "ID", "STATE", "RESERVE", "ENDS"
        );
        for a in accounts.as_array().into_iter().flatten() {
            let state = if a["inactive"] == true {
                "inactive"
            } else if a["active"] == true {
                "active"
            } else {
                "ready"
            };
            println!(
                "{:<10} {:<32} {:<10} {:<7} {:<10} {}",
                field(&a["provider"]),
                field(&a["id"]),
                state,
                field(&a["reserve_limit"]),
                field(&a["end_date"]),
                field(&a["email"])
            );
        }
    } else if let Some(providers) = value.as_array() {
        for p in providers {
            println!(
                "{:<14} {}",
                field(&p["id"]),
                if p["hidden"] == true {
                    "hidden"
                } else {
                    "visible"
                }
            );
        }
    } else if let Some(fields) = value.as_object() {
        for (k, v) in fields {
            println!("{k:<20} {}", field(v));
        }
    } else if let Some(text) = value.as_str() {
        println!("{text}");
    }
}
