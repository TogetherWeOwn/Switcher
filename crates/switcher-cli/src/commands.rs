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
        "Store an OpenCode Go key (prefer stdin). Other providers are simulated",
    ),
    (
        "login PROVIDER [--harness] [--wait]",
        "Start local enrollment or run the official harness",
    ),
    (
        "login finish|cancel|status STATE",
        "Complete, cancel or poll a local login",
    ),
    (
        "login import PROVIDER [--native|--profile DIR [--native-id ID]]",
        "Bind an existing harness profile or import a simulated account",
    ),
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
    (
        "install [--files-only]",
        "Install Switcher and the shim links",
    ),
    (
        "uninstall --yes [--files-only]",
        "Remove owned installation files",
    ),
    (
        "antigravity-statusline [--other-models]",
        "Format official agy status input",
    ),
    ("tray", "Open the compact panel"),
    ("refresh [ACCOUNT]", "Refresh account usage"),
    ("reset ACCOUNT --yes", "Spend a banked reset"),
    ("use-reset ACCOUNT --yes", "Alias for reset"),
    ("load [this|fleet] [--apps]", "Show host and fleet load"),
    (
        "insights [--range N|all] [--full]",
        "Show usage history and insights",
    ),
    (
        "forecast [--days N] [--burn HOURS] [--full]",
        "Forecast usage depletion",
    ),
    (
        "share [on|off|code|devices|revoke ID --yes]",
        "Manage host sharing",
    ),
    (
        "connect HOST [--code CODE] [--yes]",
        "Pair with a shared host",
    ),
    ("disconnect --yes", "Disconnect a shared host"),
    ("use-host [on|off]", "Select a shared host"),
    ("update-host [--yes]", "Update a shared host"),
    ("discover", "Discover shared hosts"),
    (
        "away [on|off|remove --yes]",
        "Switch to local work while away",
    ),
    (
        "phone [on|off|request|approve ID|deny ID|revoke ID --yes]",
        "Manage phone access",
    ),
    (
        "desktop [connect|disconnect|restart --yes|sync --yes]",
        "Configure Desktop routing",
    ),
    (
        "setup [codex [--undo|--test|--reselect|--remove-legacy]]",
        "Configure managed CLI launches",
    ),
    (
        "hand-back [on --yes|off]",
        "Restore native CLI account management",
    ),
    (
        "antigravity [local on|off|sync|dismiss|mode local|multi --yes]",
        "Manage local and multi-account modes",
    ),
    (
        "awake [on [DURATION]|off] [--battery N]",
        "Manage keep-awake schedules",
    ),
    ("start", "Start the background service"),
    ("autostart [on|off]", "Configure automatic startup"),
    (
        "update [check|install --yes]",
        "Check for or install updates",
    ),
    ("open", "Open the web dashboard"),
    ("install-cli [--dir DIR]", "Install the management CLI"),
];

fn name(syntax: &str) -> &str {
    syntax.split(' ').next().unwrap()
}

pub(super) fn help(filter: Option<&str>) -> Result<String> {
    let mut lines = vec!["Usage: switcher [--json] [--addr IP:PORT] [COMMAND]".to_owned()];
    for &(syntax, summary) in COMMANDS {
        if filter.is_none_or(|cmd| cmd == name(syntax)) {
            lines.push(format!("  {syntax:<46} {summary}"))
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
    let cmd = if cmd == "use-reset" { "reset" } else { cmd };
    for &arg in args {
        let allowed = matches!(
            (cmd, arg),
            (
                "remove"
                    | "reset"
                    | "quit"
                    | "share"
                    | "connect"
                    | "disconnect"
                    | "update-host"
                    | "away"
                    | "phone"
                    | "desktop"
                    | "hand-back"
                    | "antigravity"
                    | "update",
                "--yes"
            ) | (
                "setup",
                "--install" | "--undo" | "--test" | "--restore" | "--reselect" | "--remove-legacy"
            ) | ("connect", "--code")
                | ("awake", "--battery" | "--display-sleep" | "--lid")
                | ("reset", "--kind")
                | ("load", "--apps")
                | ("insights", "--range" | "--full")
                | ("forecast", "--days" | "--burn" | "--full")
                | (
                    "login",
                    "--profile" | "--native-id" | "--native" | "--harness"
                )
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
    let call = |method: &str, path: &str, body: Value| -> Result<Value> {
        let db =
            database().ok_or_else(|| Failure(Exit::Unavailable, "set SWITCHER_STATE_DB".into()))?;
        Ok(request(addr, &db, method, &format!("/api/{path}"), &body)?)
    };
    let get = |path: &str| call("GET", path, Value::Null);
    let post = |path: &str, body| call("POST", path, body);
    let set = |path: &str, v: &str| post(path, json!({"enabled":toggle(v)?}));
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
        ("login", [p, "--harness"]) => {
            post("login", json!({"provider":provider(p)?,"harness":true}))
        }
        ("login", ["import", p, "--native"]) => post(
            "login/import",
            json!({"provider":provider(p)?,"native":true}),
        ),
        ("login", [p]) => call("POST", "login", json!({"provider":provider(p)?})),
        ("login", ["import", p]) => call("POST", "login/import", json!({"provider":provider(p)?})),
        ("login", ["import", p, "--profile", dir, tail @ ..]) => {
            let mut data = json!({"provider":provider(p)?,"profile":std::path::absolute(dir).map_err(failure)?});
            match tail {
                [] => (),
                ["--native-id", id] => data["native_id"] = json!(id),
                _ => return Err(usage("expected --native-id ID")),
            }
            post("login/import", data)
        }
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
        ("refresh", []) => post("usage/refresh", json!({})),
        ("refresh", [id]) => post(&format!("{}/refresh", account(id)), json!({})),
        ("reset", _) => {
            let args = args
                .iter()
                .copied()
                .filter(|a| *a != "--yes")
                .collect::<Vec<_>>();
            let (selector, kind) = match args.as_slice() {
                [id] => (*id, "weekly"),
                [id, "--kind", kind] => (*id, *kind),
                _ => return Err(usage("expected reset ACCOUNT [--kind KIND] --yes")),
            };
            let target = if let Ok(provider) = selector.parse::<Provider>() {
                get("state")?["accounts"]
                    .as_array()
                    .and_then(|accounts| {
                        accounts
                            .iter()
                            .find(|a| a["provider"] == provider.as_str() && a["active"] == true)
                    })
                    .cloned()
                    .ok_or_else(|| failure(format!("no {selector} account is in use")))?
            } else {
                get(&account(selector))?
            };
            let id = target["id"]
                .as_str()
                .ok_or_else(|| failure("invalid account"))?;
            post(
                &format!("{}/use-reset", account(id)),
                json!({"confirmed":true,"kind":kind,"quota_revision":target["quota_revision"],"account_revision":target["account_revision"],"credit_id":target["credit_id"]}),
            )
        }
        ("load", [] | ["this" | "self"]) => get("system"),
        ("load", ["--apps"] | ["this" | "self", "--apps"]) => get("system/apps"),
        ("load", ["fleet" | "all" | "menu"]) => get("system/fleet"),
        ("load", ["fleet" | "all", "--apps"]) => get("system/fleet/apps"),
        ("insights" | "forecast", _) => {
            let mut query = vec![];
            let mut options = args.iter();
            while let Some(&key) = options.next() {
                if key == "--full" {
                    query.push("full=true".to_owned());
                    continue;
                }
                let name = match (cmd, key) {
                    ("insights", "--range") => "range",
                    ("forecast", "--days") => "forecast",
                    ("forecast", "--burn") => "burn",
                    _ => return Err(usage("invalid report option")),
                };
                let value = options
                    .next()
                    .ok_or_else(|| usage("missing report option value"))?;
                query.push(format!("{name}={}", component(value)))
            }
            let route = if cmd == "forecast" {
                "insights/limits"
            } else {
                "insights"
            };
            get(&format!("{route}?{}", query.join("&")))
        }
        ("share", [] | ["devices"] | ["tailnet"]) | ("away" | "use-host", []) => get("remote"),
        ("share", [value]) if *value != "code" => set("remote/host", value),
        ("share", ["code"]) => post("remote/host/pairing", json!({})),
        ("share", ["tailnet", value]) => set("remote/host/tailnet", value),
        ("share" | "phone", ["revoke", id, "--yes"]) => {
            let base = if cmd == "share" {
                "remote/host"
            } else {
                "phone"
            };
            call(
                "DELETE",
                &format!("{base}/devices/{}", component(id)),
                json!({}),
            )
        }
        ("connect", [host, rest @ ..]) if !host.starts_with('-') => {
            let mut data = json!({"address":host,"confirmed":args.contains(&"--yes")});
            let rest = rest
                .iter()
                .copied()
                .filter(|s| *s != "--yes")
                .collect::<Vec<_>>();
            match rest.as_slice() {
                [] => (),
                ["--code", code] => data["code"] = json!(code),
                _ => return Err(usage("expected connect HOST [--code CODE] [--yes]")),
            }
            post("remote/connect", data)
        }
        ("disconnect", ["--yes"]) => post("remote/disconnect", json!({})),
        ("use-host", [value]) => set("remote/use-host", value),
        ("update-host", []) => get("remote/host-update"),
        ("update-host", ["--yes"]) => post("remote/host-update", json!({"confirmed":true})),
        ("discover", []) => get("remote/discover"),
        ("away", ["remove", "--yes"]) => post("remote/tailnet/remove", json!({"confirmed":true})),
        ("away", [value]) => set("remote/tailnet", value),
        ("phone" | "autostart" | "awake" | "update", []) => get(cmd),
        ("phone", ["request"]) => post("phone/access", json!({"request":true})),
        ("phone", [value]) => set("phone/access", value),
        ("phone", [action @ ("approve" | "deny"), id]) => {
            post(&format!("phone/{action}"), json!({"id":id}))
        }
        ("desktop", []) => get("desktop-relay"),
        ("desktop", ["connect"]) => post("desktop-relay/configure", json!({"confirmed":true})),
        ("desktop", ["disconnect"]) => post("desktop-relay/restore", json!({"confirmed":true})),
        ("desktop", ["restart", "--yes"]) => {
            post("desktop-relay/restart-desktop", json!({"confirmed":true}))
        }
        ("desktop", ["sync", "--yes"]) => post("claude/sync", json!({"confirmed":true})),
        ("setup", []) => get("cli-setup"),
        ("setup", ["codex", rest @ ..]) => {
            let action = match rest {
                [] | ["--install"] => "install",
                ["--undo" | "--restore"] => "restore",
                ["--remove-legacy"] => "remove-legacy",
                ["--test"] => "test",
                ["--reselect"] => "reselect",
                _ => return Err(usage("invalid Codex setup action")),
            };
            post(&format!("cli-setup/codex/{action}"), json!({}))
        }
        ("hand-back", []) => get("handback"),
        ("hand-back", ["on", "--yes"] | ["off"] | ["off", "--yes"]) => post(
            "handback",
            json!({"enabled":args[0]=="on","confirmed":true}),
        ),
        ("antigravity", [] | ["local"]) => get("antigravity/local"),
        ("antigravity", ["mode", mode] | ["mode", mode, "--yes"]) => {
            let mode = if *mode == "oauth" { "multi" } else { mode };
            post(
                "antigravity/local/mode",
                json!({"mode":mode,"confirmed":args.contains(&"--yes")}),
            )
        }
        ("antigravity", ["local", action] | [action]) => {
            let action = match *action {
                "on" | "enable" => "enable",
                "off" | "disable" => "disable",
                "sync" | "dismiss" => action,
                _ => return Err(usage("invalid Antigravity action")),
            };
            post(&format!("antigravity/local/{action}"), json!({}))
        }
        ("awake", _) => {
            let mut data = json!({});
            let mut args = args.iter().copied().peekable();
            if let Some("on" | "off") = args.peek().copied() {
                data["enabled"] = json!(toggle(args.next().unwrap())?);
                if let Some(duration) = args.next_if(|s| !s.starts_with('-')) {
                    let (number, factor) = if let Some(n) = duration.strip_suffix('h') {
                        (n, 3600)
                    } else if let Some(n) = duration.strip_suffix('m') {
                        (n, 60)
                    } else {
                        (duration.trim_end_matches('s'), 1)
                    };
                    data["seconds"] = json!(number
                        .parse::<i64>()
                        .ok()
                        .and_then(|n| n.checked_mul(factor))
                        .filter(|n| *n > 0)
                        .ok_or_else(|| usage("expected duration in h, m or s"))?);
                }
            }
            while let Some(flag) = args.next() {
                let v = args
                    .next()
                    .ok_or_else(|| usage("missing power option value"))?;
                match flag {
                    "--lid" => data["lid"] = json!(toggle(v)?),
                    "--display-sleep" => data["display_sleep"] = json!(toggle(v)?),
                    "--battery" => {
                        data["battery"] = json!(v
                            .parse::<u8>()
                            .map_err(|_| usage("expected battery percentage"))?)
                    }
                    _ => return Err(usage("invalid power option")),
                }
            }
            call(
                if data["enabled"].is_null() {
                    "PATCH"
                } else {
                    "POST"
                },
                "awake",
                data,
            )
        }
        ("autostart", [value]) => set("autostart", value),
        ("update", ["check"]) => post("update/check", json!({})),
        ("update", ["install", "--yes"]) => post("update", json!({"confirmed":true})),
        ("quit", ["--yes"]) => call("POST", "quit", json!({})),
        _ => Err(usage(help(Some(cmd))?)),
    }
}
