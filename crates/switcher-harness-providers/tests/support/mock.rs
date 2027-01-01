//! Offline fixture. The basename selects a mock harness or the adapter launcher.
use serde_json::{json, Value};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use switcher_domain::{Provider, Timestamp};
use switcher_harness_providers::{
    copilot::Copilot,
    gemini::{Gemini, GeminiEntitlement},
    grok::Grok,
    opencode::OpenCodeGo,
    HarnessAdapter,
};
use switcher_state::SnapshotReader;

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let mut args = env::args_os();
    let argv0 = args.next().unwrap();
    let name = Path::new(&argv0).file_name().unwrap().to_str().unwrap();
    let args: Vec<OsString> = args.collect();
    if name == "provider-fixture" {
        return launch(args);
    }

    if args.iter().any(|arg| arg == "--process-case") {
        return Ok(process_case(&args)?);
    }
    let path = home(name);
    let account = if name == "opencode" {
        path.parent().unwrap()
    } else {
        &path
    };
    let account = account.file_name().unwrap().to_str().unwrap();
    let head = args.first().and_then(|arg| arg.to_str());
    match (name, head) {
        ("grok", Some("login")) => {
            assert_eq!(args, ["login", "--device-auth"]);
            println!("device verification code");
            let mut answer = String::new();
            if io::stdin().read_line(&mut answer)? != 0 && answer.trim() == "confirm" {
                fs::write(path.join("account"), account)?;
            } else {
                return Ok(ExitCode::FAILURE);
            }
        }
        ("copilot", Some("login")) => {
            assert_eq!(args, ["login"]);
            println!("device verification code");
            let mut answer = String::new();
            io::stdin().read_line(&mut answer)?;
            if answer.trim() != "confirm" {
                return Ok(ExitCode::FAILURE);
            }
            let login = env::var("MOCK_COPILOT_LOGIN").unwrap_or_else(|_| account.to_owned());
            let mut users = users(&path);
            if !users["accounts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|id| id == &login)
            {
                users["accounts"].as_array_mut().unwrap().push(json!(login));
            }
            users["selected"] = json!(login);
            fs::write(path.join("users.json"), users.to_string())?;
        }
        ("opencode", _) => {
            let auth = fs::read_to_string(path.join("opencode/auth.json"))?;
            let auth: Value = serde_json::from_str(&auth)?;
            let product = if args.iter().any(|arg| arg == "opencode/zen") {
                "OpenCode Zen"
            } else {
                assert_eq!(auth["opencode-go"]["type"], "api");
                assert_eq!(auth["opencode-go"]["key"], format!("fixture-{account}"));
                "OpenCode Go"
            };
            println!(
                "{}",
                json!({
                    "product": product,
                    "account": account,
                    "windows": {
                        "Go Session": {"used_percent": 0},
                        "Go Weekly": {"remaining_percent": 20, "resets_at": 200},
                        "Go Monthly": {"used_percent": 50},
                        "Unrelated Product": {"used_percent": 100}
                    }
                })
            );
        }
        _ => run_session(name, &path, account, &args)?,
    }
    Ok(ExitCode::SUCCESS)
}

fn launch(args: Vec<OsString>) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let root = PathBuf::from(env::var_os("FIXTURE_ROOT").unwrap());
    let provider: Provider = env::var("FIXTURE_PROVIDER")?.parse()?;
    let selection = SnapshotReader::open(root.join("state.db"))?.read_selection(provider)?;
    let executable = root.join("official").join(provider.as_str());
    let profiles = root.join("profiles");
    let mut command = match provider {
        Provider::Grok => Grok::launch(&Grok::bind(&profiles, &selection)?, Some(&executable))?,
        Provider::OpenCode => {
            OpenCodeGo::launch(&OpenCodeGo::bind(&profiles, &selection)?, Some(&executable))?
        }
        Provider::Gemini => Gemini::launch(
            &Gemini::bind(&profiles, &selection)?,
            GeminiEntitlement::Enterprise,
            Timestamp(1_800_000_000),
            Some(&executable),
        )?,
        Provider::Copilot => {
            Copilot::launch(&Copilot::bind(&profiles, &selection)?, Some(&executable))?
        }
        _ => unreachable!(),
    };
    Err(command.args(args).exec().into())
}

fn process_case(args: &[OsString]) -> io::Result<ExitCode> {
    assert_eq!(args.len(), 2);
    assert_eq!(args[1].as_bytes(), b"raw\xff");
    let mut stdout = io::stdout().lock();
    writeln!(
        stdout,
        "{} {}",
        std::process::id(),
        u8::from(io::stdin().is_terminal())
    )?;
    stdout.flush()?;
    io::copy(&mut io::stdin().lock(), &mut stdout)?;
    stdout.write_all(args[1].as_bytes())?;
    stdout.write_all(b"\0")?;
    stdout.write_all(env::current_dir()?.as_os_str().as_bytes())?;
    stdout.write_all(b"\0")?;
    io::stderr().write_all(b"\xff\0")?;
    Ok(ExitCode::from(37))
}

fn home(name: &str) -> PathBuf {
    let key = match name {
        "grok" => "GROK_HOME",
        "opencode" => "XDG_DATA_HOME",
        "gemini" => "GEMINI_CLI_HOME",
        "copilot" => "COPILOT_HOME",
        _ => unreachable!(),
    };
    env::var_os(key).unwrap().into()
}

fn run_session(name: &str, path: &Path, account: &str, args: &[OsString]) -> io::Result<()> {
    let session_file = path.join("chat-1");
    if args == ["--resume", "chat-1"] {
        println!("resumed {}", fs::read_to_string(&session_file)?);
    }
    let mut stdin = io::stdin().lock();
    let mut line = String::new();
    while stdin.read_line(&mut line)? != 0 {
        match (name, line.trim()) {
            ("grok", "/usage") => {
                let identity = fs::read_to_string(path.join("account"))?;
                let period_end = (identity == "B").then_some(300);
                println!(
                    "{}",
                    json!({
                        "account": identity, "credits_used": 0, "credits_total": 250.5,
                        "credits_remaining": 250.5, "used_percent": 0,
                        "period_starts_at": 100, "period_ends_at": period_end
                    })
                );
            }
            ("grok", "turn") => {
                let identity = fs::read_to_string(path.join("account"))?;
                fs::write(&session_file, &identity)?;
                println!("delta 1 {identity}");
            }
            ("grok", "finish") => println!("delta 2 {}", fs::read_to_string(&session_file)?),
            ("gemini", "/auth") => {
                fs::write(path.join("account"), account)?;
                println!("signed in {account}");
            }
            ("gemini", "/stats model") => {
                let identity = fs::read_to_string(path.join("account"))?;
                println!(
                    "{}",
                    json!({
                        "account": identity, "project": format!("project-{identity}"),
                        "entitlement": "Enterprise", "session_tokens": 9,
                        "groups": {
                            "Pro": {"models": ["gemini-pro"], "remaining_percent": 70},
                            "Flash": {"models": ["gemini-flash"], "remaining_percent": 0, "resets_at": 300},
                            "Preview": {"models": ["gemini-preview"]}
                        }
                    })
                );
            }
            ("copilot", "/user list") => println!("{}", users(path)),
            ("copilot", "/user switch") => {
                println!("select account");
                io::stdout().flush()?;
                let mut selected = String::new();
                stdin.read_line(&mut selected)?;
                let mut users = users(path);
                assert!(users["accounts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|id| id == selected.trim()));
                users["selected"] = json!(selected.trim());
                fs::write(path.join("users.json"), users.to_string())?;
                println!("selected {}", selected.trim());
            }
            ("copilot", "/usage") => {
                let route = if args.iter().any(|arg| arg == "--mock-byok") {
                    "byok"
                } else {
                    "subscription"
                };
                println!(
                    "{}",
                    json!({
                        "account": users(path)["selected"], "billing_route": route,
                        "subscription": {
                            "Chat": {"used_percent": 0, "resets_at": 300},
                            "Completions": {"used_percent": 20},
                            "Premium Requests": {"used_percent": 50}
                        },
                        "session": {"input_tokens": 9, "premium_requests": 2}
                    })
                );
            }
            (_, "/exit") => break,
            _ => panic!("unexpected local fixture command {line:?} for {name}"),
        }
        io::stdout().flush()?;
        line.clear();
    }
    Ok(())
}

fn users(path: &Path) -> Value {
    fs::read(path.join("users.json"))
        .map(|report| serde_json::from_slice(&report).unwrap())
        .unwrap_or_else(|error| {
            assert_eq!(error.kind(), io::ErrorKind::NotFound);
            json!({"accounts": [], "selected": null})
        })
}
