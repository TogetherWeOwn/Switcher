//! Offline test double. Only accepts synthetic installations with a fixture marker.
use serde_json::{json, Value};
use std::env;
use std::fs;
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process;
use switcher_domain::Provider;
use switcher_harness_codex::profile::prepare_launch_env;
use switcher_launch::{replace_process, CallerOverrides, LaunchPlan, TargetResolver};
use switcher_state::SnapshotReader;

fn shim(root: &Path) -> ! {
    let selection = SnapshotReader::open(root.join("state.db"))
        .unwrap()
        .read_selection(Provider::Codex)
        .unwrap();
    let binding = prepare_launch_env(
        &selection,
        env::var_os("CODEX_HOME").as_deref().map(Path::new),
        &root.join("profiles"),
    )
    .unwrap();
    let target = TargetResolver::for_current_process()
        .unwrap()
        .resolve_target("codex".as_ref(), Some(&root.join("official/codex")), None)
        .unwrap();
    panic!(
        "{}",
        replace_process(&LaunchPlan {
            target,
            args: env::args_os().skip(1).collect(),
            overrides: CallerOverrides {
                env: binding.env,
                ..Default::default()
            }
        })
    )
}

fn probe(home: &Path) {
    println!("{} {}", process::id(), u8::from(io::stdin().is_terminal()));
    io::stdout().flush().unwrap();
    let mut bytes = Vec::new();
    io::stdin().read_to_end(&mut bytes).unwrap();
    bytes.extend(env::args_os().nth(1).unwrap().as_bytes());
    bytes.extend(env::current_dir().unwrap().as_os_str().as_bytes());
    bytes.extend(home.as_os_str().as_bytes());
    io::stdout().write_all(&bytes).unwrap();
    io::stdout().flush().unwrap();
    eprint!("probe");
    process::exit(37);
}

fn spent(home: &Path) -> Value {
    fs::read_to_string(home.join("spent"))
        .map(|s| serde_json::from_str(&s).unwrap())
        .unwrap_or(json!({}))
}

fn limits(home: &Path, id: &str) -> Value {
    if let Ok(raw) = fs::read_to_string(home.join("limits")) {
        return serde_json::from_str(&raw).unwrap();
    }
    let spent = spent(home);
    let remaining: Vec<_> = ["one", "two"]
        .into_iter()
        .filter(|c| !spent.as_object().unwrap().values().any(|v| v == c))
        .map(|c| json!({"id":c,"resetType":"codexRateLimits","status":"available"}))
        .collect();
    let used = if remaining.len() == 2 || home.join("unchanged").exists() {
        95
    } else {
        0
    };
    json!({"accountId":id,"rateLimits":{"limitId":"codex","primary":{"usedPercent":used,"windowDurationMins":300,"resetsAt":111},"secondary":{"usedPercent":0,"windowDurationMins":10080},"credits":{"balance":"0.00"}},
        "rateLimitsByLimitId":{"spark":{"primary":{"usedPercent":15}}},"rateLimitResetCredits":{"availableCount":remaining.len(),"credits":remaining}})
}

fn consume(home: &Path, params: &Value) -> Value {
    let key = params["idempotencyKey"].as_str().unwrap();
    let credit = params["creditId"].as_str().unwrap();
    assert!(!key.is_empty());
    let mut ledger = spent(home);
    writeln!(
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(home.join("requests"))
            .unwrap(),
        "{key}"
    )
    .unwrap();
    if let Some(old) = ledger.get(key) {
        assert_eq!(old, credit);
        return json!({"outcome":"alreadyRedeemed"});
    }
    ledger[key] = json!(credit);
    fs::write(home.join("spent"), ledger.to_string()).unwrap();
    if home.join("drop").exists() {
        process::exit(0);
    }
    json!({"outcome":"reset"})
}

fn main() {
    let root = env::current_exe().unwrap();
    if root.file_name().unwrap() == "mock-codex" && env::var_os("MOCK_SHIM_ROOT").is_some() {
        shim(Path::new(&env::var_os("MOCK_SHIM_ROOT").unwrap()));
    }
    let dir = env::var_os("CODEX_HOME").expect("fixture home");
    let home = Path::new(&dir);
    assert!(home.join(".offline-fixture").is_file());
    if env::args_os().nth(1).unwrap() != "app-server" {
        probe(home);
    }
    let id = fs::read_to_string(home.join("auth.json")).unwrap();
    assert!(matches!(id.as_str(), "A" | "B"));
    let mut initialized = false;
    let mut ready = false;
    let mut pending = false;
    for line in io::stdin().lock().lines() {
        let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
        assert_eq!(msg["jsonrpc"], "2.0");
        if msg["id"] == "approval" {
            assert!(pending);
            pending = false;
            println!(
                "{}",
                json!({"jsonrpc":"2.0","method":"turn/completed","params":{"threadId":"first","account":id}})
            );
            continue;
        }
        let method = msg["method"].as_str().unwrap();
        if method == "initialized" {
            assert!(initialized);
            ready = true;
            continue;
        }
        assert!(ready || method == "initialize");
        if method == "account/rateLimitResetCredit/consume" && home.join("unsupported").exists() {
            println!(
                "{}",
                json!({"jsonrpc":"2.0","id":msg["id"],"error":{"code":-32601,"message":"synthetic private diagnostic"}})
            );
            continue;
        }
        if method == "account/read" && home.join("wrong-id").exists() {
            println!(
                "{}",
                json!({"jsonrpc":"2.0","id":0,"result":{"account":null}})
            );
            continue;
        }
        let params = &msg["params"];
        let result = match method {
            "initialize" => {
                assert!(!initialized);
                initialized = true;
                if home.join("stall").exists() {
                    std::thread::sleep(std::time::Duration::from_secs(30));
                }
                json!({"userAgent":"offline/1"})
            }
            "account/read" => {
                let plan = fs::read_to_string(home.join("plan")).unwrap_or("plus".into());
                let mut account = json!({"type":"chatgpt","email":format!("{id}@example.invalid"),"planType":plan});
                if !home.join("omit-id").exists() {
                    account["accountId"] = json!(id);
                }
                json!({"account":account})
            }
            "account/rateLimits/read" => limits(home, &id),
            "account/usage/read" => {
                println!(
                    "{}",
                    json!({"jsonrpc":"2.0","method":"account/rateLimits/updated","params":{"rateLimits":{"limitId":"codex","planType":"free","primary":{"usedPercent":55}}}})
                );
                json!({"summary":{"lifetimeTokens":0,"currentStreakDays":1},"dailyUsageBuckets":[]})
            }
            "account/rateLimitResetCredit/consume" => consume(home, params),
            "thread/start" => {
                json!({"thread":{"id":params["name"]},"account":id,"pid":process::id(),"pending":pending})
            }
            "turn/start" => {
                pending = true;
                json!({"turn":{"status":"inProgress"}})
            }
            _ => panic!("unexpected method"),
        };
        println!(
            "{}",
            json!({"jsonrpc":"2.0","id":msg["id"],"result":result})
        );
        if method == "account/rateLimits/read" {
            if let Ok(raw) = fs::read_to_string(home.join("event")) {
                let params: Value = serde_json::from_str(&raw).unwrap();
                println!(
                    "{}",
                    json!({"jsonrpc":"2.0","method":"account/rateLimits/updated","params":params})
                );
            }
        }
        if method == "turn/start" {
            println!(
                "{}",
                json!({"jsonrpc":"2.0","id":"approval","method":"item/commandExecution/requestApproval","params":{"threadId":"first"}})
            );
        }
    }
}
