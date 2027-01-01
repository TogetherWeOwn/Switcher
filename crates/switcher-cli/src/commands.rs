use super::*;
use std::io::{self, IsTerminal, Read};
use switcher_control::{component, request};
use switcher_domain::{EndDate, Provider, ReserveLimit};
use switcher_state::BOOLEAN_SETTINGS;

const COMMANDS: &[(&str, &str)] = &[
    ("serve", "Start the local service (default)"),
    ("version", "Print the build version"),
    ("licenses", "List component licenses"),
    ("help", "Show usage and commands"),
    ("status", "Inspect local state and active accounts"),
    (
        "accounts [--provider P]",
        "List accounts and their policies",
    ),
    ("use ACCOUNT", "Select an account manually"),
    (
        "add-key PROVIDER [--key K]",
        "Enroll a synthetic key from a flag or stdin",
    ),
    (
        "login PROVIDER [--wait]",
        "Start a synthetic local login and optionally wait",
    ),
    (
        "login finish|cancel|status STATE",
        "Complete, cancel or poll a local login",
    ),
    ("login import PROVIDER", "Import a synthetic local account"),
    ("remove ACCOUNT --yes", "Remove a local account"),
    (
        "limit ACCOUNT [1..95|off]",
        "Inspect or change the reserve percentage",
    ),
    (
        "ends ACCOUNT [YYYY-MM-DD|off]",
        "Inspect or change the subscription end date",
    ),
    (
        "inactive ACCOUNT [on|off]",
        "Inspect or change account inactivity",
    ),
    (
        "auto-reset ACCOUNT [on|off|global]",
        "Set the weekly reset override",
    ),
    (
        "fable-reset ACCOUNT [fable|weekly|both|off]",
        "Choose automatic reset windows",
    ),
    (
        "settings [set KEY=BOOL ...]",
        "Inspect or set boolean settings",
    ),
    (
        "providers [hide P|show P|order P...]",
        "List, hide, show or reorder providers",
    ),
    (
        "skill [install|remove] [--dir DIR]",
        "Inspect or manage the bundled agent skill",
    ),
    ("quit --yes", "Stop the local service"),
];

const PENDING: &[(&str, &str)] = &[
    ("refresh", "Refresh account usage"),
    ("reset ACCOUNT --yes", "Spend a banked reset"),
    ("load", "Show host and fleet load"),
    ("insights", "Show usage history and insights"),
    ("forecast", "Forecast usage depletion"),
    ("share", "Manage host sharing"),
    ("connect", "Pair with a shared host"),
    ("disconnect", "Disconnect a shared host"),
    ("use-host", "Select a shared host"),
    ("update-host", "Update a shared host"),
    ("discover", "Discover shared hosts"),
    ("away", "Switch to local work while away"),
    ("phone", "Manage phone access"),
    ("desktop", "Configure Desktop routing"),
    ("setup", "Configure managed CLI launches"),
    ("hand-back", "Restore native CLI account management"),
    ("antigravity", "Manage local and multi-account modes"),
    ("awake", "Manage keep-awake schedules"),
    ("start", "Start the background service"),
    ("autostart", "Configure automatic startup"),
    ("update", "Check for or install updates"),
    ("open", "Open the web dashboard"),
    ("install-cli", "Install the management CLI"),
];

fn name(syntax: &str) -> &str {
    syntax.split(' ').next().unwrap()
}

pub(super) fn help(filter: Option<&str>) -> Result<String> {
    let mut lines = vec!["Usage: switcher [--json] [--addr IP:PORT] [COMMAND]".to_owned()];
    for (commands, pending) in [(COMMANDS, false), (PENDING, true)] {
        for &(syntax, summary) in commands {
            if filter.is_none_or(|cmd| cmd == name(syntax)) {
                let suffix = if pending {
                    " (not yet implemented)"
                } else {
                    ""
                };
                lines.push(format!("  {syntax:<46} {summary}{suffix}"))
            }
        }
    }
    if lines.len() == 1 {
        return Err(usage("unknown command"));
    }
    Ok(lines.join("\n"))
}

fn provider(s: &str) -> Result<&str> {
    Ok(s.parse::<Provider>().map_err(usage)?.as_str())
}

fn toggle(s: &str) -> Result<bool> {
    match s {
        "on" | "true" => Ok(true),
        "off" | "false" => Ok(false),
        _ => Err(usage("expected on or off")),
    }
}

fn key(input: Option<&str>) -> Result<String> {
    let key = if let Some(key) = input {
        key.to_string()
    } else {
        if io::stdin().is_terminal() {
            return Err(usage("supply --key or pipe a key on stdin"));
        }
        let mut data = String::new();
        io::stdin()
            .take(65537)
            .read_to_string(&mut data)
            .map_err(failure)?;
        data
    };
    if key.trim().is_empty() || key.len() > 65536 {
        return Err(usage("expected a nonempty key up to 64 KiB"));
    }
    Ok(key.trim().to_owned())
}

fn patch(cmd: &str, value: &str) -> Result<Value> {
    Ok(match cmd {
        "limit" => {
            let n = if value == "off" {
                0
            } else {
                ReserveLimit::new(value.parse().map_err(|_| usage("expected 1..95 or off"))?)
                    .map_err(usage)?
                    .get()
            };
            json!({"reserve_limit":n})
        }
        "ends" => {
            if value != "off" {
                value.parse::<EndDate>().map_err(usage)?;
            }
            json!({"end_date":if value=="off"{""}else{value}})
        }
        "auto-reset" => {
            json!({"auto_use_override":if value=="global"{None}else{Some(toggle(value)?)}})
        }
        "fable-reset" if matches!(value, "fable" | "weekly" | "both" | "off") => json!({
            "auto_use_override":matches!(value,"weekly"|"both"),"auto_use_fable":matches!(value,"fable"|"both")
        }),
        _ => return Err(usage("expected fable, weekly, both or off")),
    })
}

pub(super) fn invoke(addr: SocketAddr, cmd: &str, args: &[&str]) -> Result<Value> {
    for &arg in args {
        let allowed = matches!(
            (cmd, arg),
            ("remove" | "reset" | "quit", "--yes")
                | ("accounts", "--provider")
                | ("add-key", "--key")
                | ("skill", "--dir")
        );
        if arg.starts_with('-') && (!allowed || args.iter().filter(|&&s| s == arg).count() != 1) {
            return Err(usage("invalid flag"));
        }
    }
    if matches!(cmd, "remove" | "reset" | "quit") && !args.contains(&"--yes") {
        return Err(usage("confirmation required with --yes"));
    }
    if PENDING.iter().any(|(s, _)| name(s) == cmd) {
        if cmd == "reset" && !matches!(args,[a,"--yes"]|["--yes",a] if *a!="--yes") {
            return Err(usage("expected reset ACCOUNT --yes"));
        }
        return Err(failure(format!("{cmd} is not yet implemented")));
    }
    let call = |method: &str, path: &str, body: Value| -> Result<Value> {
        let db =
            database().ok_or_else(|| Failure(Exit::Unavailable, "set SWITCHER_STATE_DB".into()))?;
        Ok(request(addr, &db, method, &format!("/api/{path}"), &body)?)
    };
    let get = |path: &str| call("GET", path, Value::Null);
    let account = |id: &str| format!("accounts/{}", component(id));
    match (cmd, args) {
        ("status", []) => get("state"),
        ("accounts", [] | ["--provider", _]) => {
            let filter = args.get(1).map(|p| provider(p)).transpose()?;
            let mut result = get("state")?["accounts"].take();
            if let Some(p) = filter {
                result
                    .as_array_mut()
                    .ok_or_else(|| failure("invalid account list"))?
                    .retain(|a| a["provider"] == p);
            }
            Ok(result)
        }
        ("add-key", [p] | [p, "--key", _]) => {
            let p = provider(p)?;
            let input = key(args.get(2).copied())?;
            call("POST", "accounts", json!({"provider":p,"key":input}))
        }
        ("login", [p]) => call("POST", "login", json!({"provider":provider(p)?})),
        ("login", ["import", p]) => call("POST", "login/import", json!({"provider":provider(p)?})),
        ("login", ["status", state]) => get(&format!("login/{}", component(state))),
        ("login", [action @ ("finish" | "cancel"), state]) => {
            call("POST", "login", json!({"action":action,"state":state}))
        }
        ("use", [id]) => call("POST", &format!("{}/activate", account(id)), json!({})),
        ("remove", [id, "--yes"] | ["--yes", id]) if *id != "--yes" => {
            call("DELETE", &account(id), json!({}))
        }
        ("limit" | "ends" | "inactive" | "auto-reset" | "fable-reset", [id]) => get(&account(id)),
        ("inactive", [id, value]) => call(
            "POST",
            &format!("{}/inactive", account(id)),
            json!({"inactive":toggle(value)?}),
        ),
        ("limit" | "ends" | "auto-reset" | "fable-reset", [id, value]) => {
            call("PATCH", &account(id), patch(cmd, value)?)
        }
        ("settings", []) => get("settings"),
        ("settings", ["set", pairs @ ..]) if !pairs.is_empty() => {
            let mut settings = json!({});
            for pair in pairs {
                let (key, value) = pair
                    .split_once('=')
                    .ok_or_else(|| usage("expected KEY=BOOL"))?;
                if !BOOLEAN_SETTINGS.contains(&key) {
                    return Err(usage("unknown setting"));
                }
                settings[key] = json!(toggle(value)?);
            }
            call("PATCH", "settings", settings)
        }
        ("providers", []) => Ok(get("state")?["providers"].take()),
        ("providers", [action @ ("hide" | "show"), p]) => call(
            "POST",
            &format!("providers/{}/{action}", provider(p)?),
            json!({}),
        ),
        ("providers", ["order", list @ ..]) if !list.is_empty() => {
            for p in list {
                provider(p)?;
            }
            call("PATCH", "providers/order", json!({"order":list}))
        }
        ("skill", _) => {
            let (action, dir) = match args {
                [action, "--dir", dir] | ["--dir", dir, action] => (Some(*action), Some(*dir)),
                ["--dir", dir] => (None, Some(*dir)),
                [action] => (Some(*action), None),
                [] => (None, None),
                _ => return Err(usage("invalid skill arguments")),
            };
            let dir = dir.map(std::path::absolute).transpose().map_err(failure)?;
            let dir = dir
                .as_deref()
                .map(|p| p.to_str().ok_or_else(|| usage("invalid skill path")))
                .transpose()?;
            match action {
                None => get(&dir.map_or("agent-skill".into(), |d| {
                    format!("agent-skill?dir={}", component(d))
                })),
                Some("install" | "remove") => {
                    let mut body = json!({"action":action});
                    if let Some(d) = dir {
                        body["dir"] = json!(d)
                    }
                    call("POST", "agent-skill", body)
                }
                _ => Err(usage("expected skill install or remove")),
            }
        }
        ("quit", ["--yes"]) => call("POST", "quit", json!({})),
        _ => Err(usage(help(Some(cmd))?)),
    }
}
