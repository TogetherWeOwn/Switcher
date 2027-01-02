//! Expect tests for stable `switcher-cli` contracts: complete CLI help output,
//! structured JSON error envelopes, and 7-provider launch environment projections.
mod common;
use common::{Instance, BIN};
use expect_test::expect;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::process::Command;
use switcher_core::Provider;

#[test]
fn expect_cli_help_output() {
    let out = Command::new(BIN).env_clear().arg("help").output().unwrap();
    assert!(out.status.success());
    let help = String::from_utf8(out.stdout).unwrap();
    expect![[r#"
        Usage: switcher [--json] [--addr IP:PORT] [COMMAND]
          serve                                          Start the local service (default)
          version                                        Print the build version
          licenses                                       List component licenses
          help                                           Show usage and commands
          status                                         Inspect local state and active accounts
          accounts [--provider P]                        List accounts and policies
          use ACCOUNT                                    Select an account manually
          add-key PROVIDER [--key K]                     Store OpenCode Go key (prefer stdin)
          login PROVIDER [--harness] [--wait]            Start login or official harness
          login finish|cancel|status STATE               Finish, cancel or poll a login
          login import PROVIDER [--native|--profile DIR [--native-id ID]] Bind or import profile
          remove ACCOUNT --yes                           Remove a local account
          limit ACCOUNT [1..95|off]                      Inspect or set reserve percent
          ends ACCOUNT [YYYY-MM-DD|off]                  Inspect or set end date
          inactive ACCOUNT [on|off]                      Inspect or toggle inactivity
          auto-reset ACCOUNT [on|off|global]             Set weekly reset override
          fable-reset ACCOUNT [fable|weekly|both|off]    Set automatic reset windows
          settings [set KEY=BOOL ...]                    Inspect or set boolean settings
          providers [hide P|show P|order P...]           Hide, show or reorder providers
          skill [install|remove] [--dir DIR]             Manage the bundled agent skill
          quit --yes                                     Stop the local service
          install [--files-only]                         Install Switcher and shim links
          uninstall --yes [--files-only]                 Remove owned installation files
          antigravity-statusline [--other-models]        Format official agy status
          tray                                           Open the compact panel
          refresh [ACCOUNT]                              Refresh account usage
          reset ACCOUNT [--kind KIND] --yes              Spend a banked reset
          use-reset ACCOUNT [--kind KIND] --yes          Alias for reset
          load [this|fleet] [--apps]                     Show host and fleet load
          insights [--range N|all] [--full]              Show usage history and insights
          forecast [--days N] [--burn HOURS] [--full]    Forecast usage depletion
          share [on|off|code|devices|revoke ID --yes]    Manage host sharing
          connect HOST [--code CODE] [--yes]             Pair with a shared host
          disconnect --yes                               Disconnect a shared host
          use-host [on|off]                              Select a shared host
          update-host [--yes]                            Update a shared host
          discover                                       Discover shared hosts
          away [on|off|remove --yes]                     Switch to local work while away
          phone [on|off|request|approve|deny|revoke ID --yes] Manage phone access
          desktop [connect|disconnect|restart --yes|sync --yes] Configure Desktop routing
          setup [codex [--undo|--remove-legacy|--test|--reselect]] Configure managed launches
          hand-back [on --yes|off]                       Restore native CLI management
          antigravity [local on|off|sync|mode MODE [--yes]] Manage local/multi modes
          awake [on [DURATION]|off] [--lid on|off] [--display-sleep on|off] [--battery N] Manage keep-awake schedules
          start                                          Start the background service
          autostart [on|off]                             Configure automatic startup
          update [check|install --yes]                   Check for or install updates
          open                                           Open the web dashboard
          install-cli [--dir DIR]                        Install the management CLI
    "#]].assert_eq(&help);
}

#[test]
fn expect_cli_error_envelope_matrix() {
    let cases: &[&[&str]] = &[
        &["bogus"],
        &["status", "--bad"],
        &["use"],
        &["reset", "alpha"],
        &["add-key", "codex", "--key", "--unexpected"],
        &["antigravity", "mode", "--unexpected"],
        &["serve", "--addr", "0.0.0.0:0"],
        &["settings", "set", "wrong=true"],
        &["load"],
    ];
    let mut lines = Vec::new();
    for args in cases {
        let out = Command::new(BIN)
            .env_clear()
            .arg("--json")
            .args(*args)
            .output()
            .unwrap();
        let code = out.status.code().unwrap();
        let json: Value = serde_json::from_slice(&out.stdout).unwrap();
        let has_error = json["error"].as_str().is_some_and(|s| !s.trim().is_empty());
        lines.push(format!(
            "{} => exit={code} code={} has_error={has_error}",
            args.join(" "),
            json["code"].as_str().unwrap_or("<missing>"),
        ));
    }
    let actual = format!("{}\n", lines.join("\n"));
    expect![[r#"
        bogus => exit=2 code=usage has_error=true
        status --bad => exit=2 code=usage has_error=true
        use => exit=2 code=usage has_error=true
        reset alpha => exit=2 code=usage has_error=true
        add-key codex --key --unexpected => exit=2 code=usage has_error=true
        antigravity mode --unexpected => exit=2 code=usage has_error=true
        serve --addr 0.0.0.0:0 => exit=2 code=usage has_error=true
        settings set wrong=true => exit=2 code=usage has_error=true
        load => exit=3 code=not_running has_error=true
    "#]]
    .assert_eq(&actual);
}

#[test]
fn expect_seven_provider_launch_env_projection() {
    let mut s = Instance::new("expect-env");
    for p in Provider::ALL {
        let home = s.dir.join(p.as_str());
        fs::create_dir(&home).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        let account = s.ok(&[
            "login",
            "import",
            p.as_str(),
            "--profile",
            home.to_str().unwrap(),
            "--native-id",
            "A",
        ]);
        s.ok(&["use", account["id"].as_str().unwrap()]);
    }
    s.ok(&["antigravity", "mode", "multi", "--yes"]);
    s.stop();

    let bin = s.dir.join("bin");
    fs::create_dir(&bin).unwrap();
    let root_str = s.dir.to_str().unwrap();
    let mut blocks = Vec::new();
    for (shim_name, injected) in [
        (
            "claude",
            &["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"][..],
        ),
        ("codex", &["OPENAI_API_KEY", "CODEX_API_KEY"]),
        ("agy", &[]),
        ("grok", &["GROK_API_KEY", "XAI_API_KEY"]),
        (
            "opencode",
            &["OPENCODE_AUTH_CONTENT", "OPENCODE_GO_API_KEY"],
        ),
        ("gemini", &["GEMINI_API_KEY", "GOOGLE_API_KEY"]),
        (
            "copilot",
            &["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"],
        ),
    ] {
        let shim = bin.join(shim_name);
        symlink(BIN, &shim).unwrap();
        let mut cmd = Command::new(&shim);
        cmd.env_clear()
            .env("SWITCHER_STATE_DB", s.dir.join("state.db"))
            .env("SWITCHER_SHIM_TARGET", "/usr/bin/env")
            .env("SENTINEL", "kept");
        for key in injected {
            cmd.env(key, "should-be-stripped");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{shim_name}: {out:?}");
        let mut vars: Vec<String> = String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .filter(|l| !l.starts_with("SWITCHER_STATE_DB="))
            .map(|l| l.replace(root_str, "$ROOT"))
            .collect();
        vars.sort();
        blocks.push(format!("{shim_name}:\n  {}\n", vars.join("\n  ")));
    }
    let actual = blocks.join("\n");
    expect![[r#"
        claude:
          CLAUDE_CONFIG_DIR=$ROOT/claude
          SENTINEL=kept

        codex:
          CODEX_HOME=$ROOT/codex
          SENTINEL=kept

        agy:
          GEMINI_HOME=$ROOT/antigravity/.gemini
          HOME=$ROOT/antigravity
          SENTINEL=kept

        grok:
          GROK_HOME=$ROOT/grok
          SENTINEL=kept
          XDG_CACHE_HOME=$ROOT/grok/cache
          XDG_CONFIG_HOME=$ROOT/grok/config
          XDG_DATA_HOME=$ROOT/grok/data
          XDG_STATE_HOME=$ROOT/grok/state

        opencode:
          SENTINEL=kept
          XDG_CACHE_HOME=$ROOT/opencode/cache
          XDG_CONFIG_HOME=$ROOT/opencode/config
          XDG_DATA_HOME=$ROOT/opencode/data
          XDG_STATE_HOME=$ROOT/opencode/state

        gemini:
          GEMINI_CLI_HOME=$ROOT/gemini
          SENTINEL=kept
          XDG_CACHE_HOME=$ROOT/gemini/cache
          XDG_CONFIG_HOME=$ROOT/gemini/config
          XDG_DATA_HOME=$ROOT/gemini/data
          XDG_STATE_HOME=$ROOT/gemini/state

        copilot:
          COPILOT_HOME=$ROOT/copilot
          SENTINEL=kept
          XDG_CACHE_HOME=$ROOT/copilot/cache
          XDG_CONFIG_HOME=$ROOT/copilot/config
          XDG_DATA_HOME=$ROOT/copilot/data
          XDG_STATE_HOME=$ROOT/copilot/state
    "#]]
    .assert_eq(&actual);
}
