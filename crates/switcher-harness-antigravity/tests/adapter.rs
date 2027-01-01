mod support;

use serde_json::json;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::{Command, Stdio};
use std::{env, fs};
use support::{Fixture, SHIM};
use switcher_domain::*;
use switcher_harness_antigravity::{
    launch::discover,
    local::{LocalMode, LocalModeState},
    observe::{login_status, parse_login, Usage},
};
use switcher_launch::ResolvedTarget;

const USAGE: &str = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
    {"name":"Gemini models","buckets":[{"id":"gemini-5h","window":"5h","remaining_fraction":0,"reset_time":"2027-01-02T00:00:00Z"},{"id":"gemini-weekly","window":"weekly"}]},
    {"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}]},
    {"name":"Other","buckets":[{"id":"model-x","remaining_fraction":0.65}]}
]}}}"#;
const AT: Timestamp = Timestamp(45);

fn setup() -> (Fixture, ResolvedTarget) {
    let mock = Fixture::new();
    fs::write(mock.0.join("usage"), USAGE).unwrap();
    fs::write(mock.0.join("login"), "Logged in as local@example.invalid\n").unwrap();
    for name in ["a", "b"] {
        let home = mock.0.join(name);
        fs::create_dir(&home).unwrap();
        fs::write(
            home.join("login"),
            format!("Signed in as {name}@example.invalid"),
        )
        .unwrap();
    }
    let target = discover("agy".as_ref(), Some(&mock.binary()), None).unwrap();
    (mock, target)
}

fn account(name: &str) -> AccountId {
    AccountId::new(format!("{name}@example.invalid")).unwrap()
}

#[test]
fn t3_discovery_and_acp_preserve_caller_profile_flags_and_environment() {
    let mock = Fixture::new();
    let alias_dir = mock.0.join("shim");
    fs::create_dir(&alias_dir).unwrap();
    let path = env::join_paths([&alias_dir, &mock.0, Path::new("/usr/bin")]).unwrap();
    let flags = [
        "acp",
        "--gemini-dir",
        "caller dir",
        "--app-data-dir=antigravity-acp",
        "--log-file",
        "log path",
    ];
    for name in ["agy", "antigravity", "unrelated"] {
        let alias = alias_dir.join(name);
        symlink(SHIM, &alias).unwrap();
        let mut cmd = Command::new(alias);
        cmd.env_clear()
            .env("PATH", &path)
            .env("HOME", "native")
            .env("GEMINI_HOME", "existing")
            .env("DBUS_SESSION_BUS_ADDRESS", "caller");
        if name == "unrelated" {
            assert!(!cmd.arg("--version").output().unwrap().status.success());
            assert!(discover(name.as_ref(), Some(&mock.binary()), None).is_err());
            continue;
        }
        let output = cmd.args(flags).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let mut expected = ["native", "existing", "caller"]
            .into_iter()
            .chain(flags)
            .collect::<Vec<_>>()
            .join("\0");
        expected.push('\0');
        assert_eq!(output.stdout, expected.as_bytes());
        for (args, expected) in [
            (vec!["--version"], "agy 1.5.30 fixture\n"),
            (vec!["acp", "--help"], "ACP fixture\n"),
        ] {
            let out = Command::new(alias_dir.join(name))
                .env_clear()
                .env("PATH", &path)
                .args(args)
                .output()
                .unwrap();
            assert_eq!(out.stdout, expected.as_bytes());
        }
    }
}

#[test]
fn only_an_observed_login_offers_once_and_sync_requires_enable() {
    let (mock, target) = setup();
    let mut mode = LocalMode::default();
    assert!(!mode.offer(parse_login(b"Not signed in").unwrap()));
    assert_eq!(mode.state(), &LocalModeState::Unprompted);
    assert!(mode.offer(login_status(&target).unwrap()));
    assert_eq!(mode.state(), &LocalModeState::Offered(account("local")));
    assert!(!mode.offer(Some(account("a"))));
    mode.dismiss().unwrap();
    mode = LocalMode::restore(mode.state().clone());
    assert_eq!(mode.state(), &LocalModeState::Dismissed);
    assert!(!mode.offer(login_status(&target).unwrap()));
    assert!(mode.sync(&target, AT, false).is_err());
    assert!(mode.set_multi_account(true).is_err());
    mode.enable();
    assert_eq!(
        mode.state(),
        &LocalModeState::Enabled {
            multi_account: false
        }
    );
    assert!(mode
        .manual_select(&target, account("a"), &mock.0.join("a"))
        .is_err());
    assert!(mode
        .poll(&target, &account("b"), &mock.0.join("b"), AT, false)
        .is_err());
    let (id, usage) = mode.sync(&target, AT, false).unwrap();
    assert_eq!(id, account("local"));
    assert!(usage.other.is_empty());
    assert_eq!(usage.gemini.weekly, Observation::Unknown);
    assert_eq!(usage.claude_gpt.five_hour, Observation::Unknown);
    let (g, at) = usage.gemini.five_hour.parts().unwrap();
    assert_eq!(at, AT);
    assert_eq!(g.used_percent.get(), 100);
    assert_eq!(g.reset_time.as_deref(), Some("2027-01-02T00:00:00Z"));
    let (cg, _) = usage.claude_gpt.weekly.parts().unwrap();
    assert_eq!(cg.used_percent.get(), 0);
    assert_eq!(cg.reset_time, None);
    assert_eq!(
        mode.sync(&target, AT, true).unwrap().1.other["model-x"]
            .parts()
            .unwrap()
            .0
            .used_percent
            .get(),
        35
    );
    fs::write(mock.0.join("usage"), r#"{"groups":[]}"#).unwrap();
    assert_eq!(mode.sync(&target, AT, true).unwrap().1, Usage::default());
    fs::write(
        mock.0.join("login"),
        r#"{"signedIn":false,"email":"stale"}"#,
    )
    .unwrap();
    assert!(mode.sync(&target, AT, false).is_err());
    mode.disable();
    assert_eq!(mode.state(), &LocalModeState::Disabled);
    assert!(!mode.offer(Some(account("local"))));
    assert!(mode.sync(&target, AT, false).is_err());
}

#[test]
fn manual_pick_survives_exhaustion_other_polls_and_failed_switches() {
    let (mock, target) = setup();
    let mut mode = LocalMode::default();
    mode.enable();
    mode.set_multi_account(true).unwrap();
    let a = mock.0.join("a");
    let b = mock.0.join("b");
    mode.manual_select(&target, account("a"), &a).unwrap();
    assert_eq!(mode.sync(&target, AT, false).unwrap().0, account("a"));
    mode.poll(&target, &account("b"), &b, AT, true).unwrap();
    assert!(mode.manual_select(&target, account("b"), &a).is_err());
    assert_eq!(mode.selected(), Some((&account("a"), a.as_path())));
    mode.manual_select(&target, account("b"), &b).unwrap();
    fs::write(mock.0.join("usage"), r#"{"status":"FAILURE"}"#).unwrap();
    assert!(mode.sync(&target, AT, false).is_err());
    assert_eq!(mode.selected(), Some((&account("b"), b.as_path())));
    fs::write(b.join("login"), "Signed out").unwrap();
    assert!(mode.sync(&target, AT, false).is_err());
    mode.set_multi_account(false).unwrap();
    assert!(mode.selected().is_none());
    mode.disable();
    mode.enable();
    assert!(mode.manual_select(&target, account("a"), &a).is_err());
}

#[test]
fn manual_profile_launch_respects_explicit_acp_profile() {
    let (mock, _) = setup();
    let mut cmd = mock.shim();
    cmd.env("HOME", "native")
        .env("GEMINI_HOME", "custom")
        .env("SWITCHER_AGY_ACCOUNT", "a@example.invalid");
    assert!(!cmd.output().unwrap().status.success());
    cmd.env("SWITCHER_AGY_HOME", mock.0.join("b"));
    assert!(!cmd.output().unwrap().status.success());
    cmd.env("SWITCHER_AGY_HOME", mock.0.join("a"));
    let base = mock.0.as_os_str().as_bytes();
    let expected = [base, b"/a\0", base, b"/a/.gemini\0\0"].concat();
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, expected);
    fs::write(mock.0.join("a/login"), "Signed out").unwrap();
    let out = cmd.args(["acp", "--gemini-dir=caller"]).output().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"native\0custom\0\0acp\0--gemini-dir=caller\0");
}

#[test]
fn quota_reserves_and_end_dates_cannot_request_automatic_moves() {
    let mut policy = ProviderPolicyState::new(Provider::Antigravity);
    let end: EndDate = "2027-01-02".parse().unwrap();
    let ends = LocalDayEnds::from([(end, Timestamp(500))]);
    for name in ["a", "b"] {
        let mut entry = AccountRecord::new(account(name));
        entry.has_binding = true;
        entry.plan_tier = PlanTier::Paid("pro".into());
        entry.health.last_success = Some(AT);
        entry.end_date = (name == "b").then_some(end);
        entry.reserve = Some(ReserveLimit::new(20).unwrap());
        entry.usage = Observation::Current {
            observed_at: AT,
            value: vec![UsageWindow {
                kind: WindowKind::Weekly,
                used_percent: Percent::new(1).unwrap(),
                resets_at: None,
            }],
        };
        policy.accounts.push(entry);
    }
    policy.active = Some(account("a"));
    for used in [1, 80, 100] {
        policy.accounts[0].usage = Observation::Current {
            observed_at: AT,
            value: vec![UsageWindow {
                kind: WindowKind::Weekly,
                used_percent: Percent::new(used).unwrap(),
                resets_at: None,
            }],
        };
        assert_eq!(decide_on_observation(&policy, AT, &ends), Decision::Keep);
        assert_eq!(
            decide_on_confirmed_limit(&policy, &account("a"), policy.revision, AT, &ends),
            RefusalDecision::PassThrough
        );
    }
}

#[test]
fn formatter_preserves_custom_hooks_and_unknown_windows() {
    let payload = br#"{"product":"Antigravity","quota":{
        "gemini-5h":{"remaining_fraction":0.0001,"reset_in_seconds":90},
        "gemini-weekly":{"disabled":true,"remaining_fraction":1},
        "3p-weekly":{"remaining_fraction":0.7},
        "claude-5h":{"remaining_fraction":-1},
        "other":{"remaining_fraction":0.1}
    }}"#;
    let usage = Usage::parse(payload, AT, true).unwrap();
    assert_eq!(
        usage.gemini.five_hour.parts().unwrap().0.resets_at,
        Some(Timestamp(135))
    );
    assert!(Usage::parse(b"not-json", AT, false).is_err());
    assert!(Usage::parse(br#"{"product":"other"}"#, AT, false).is_err());
    let exe = Path::new(env!("CARGO_BIN_EXE_antigravity-statusline"));
    let mut mode = LocalMode::default();
    let mut user = json!({"statusLine":{"command":"user-hook","enabled":false},"theme":"dark"});
    let original = user.clone();
    mode.enable();
    assert!(!mode.configure_status_line(&mut user, exe, true).unwrap());
    assert_eq!(user, original);
    let mut settings = json!({"theme":"light"});
    assert!(mode
        .configure_status_line(&mut settings, exe, true)
        .unwrap());
    assert!(!mode
        .configure_status_line(&mut settings, exe, true)
        .unwrap());
    assert_eq!(settings["statusLine"]["stack_with_default"], true);
    let mut child = Command::new("/bin/sh")
        .args(["-c", settings["statusLine"]["command"].as_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(payload).unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.stdout,
        b"Remaining | Gemini 5h 1% weekly Unknown | Claude/GPT 5h Unknown weekly 70% | other 10%\n"
    );
    mode.disable();
    assert!(mode
        .configure_status_line(&mut settings, exe, false)
        .unwrap());
    assert_eq!(settings, json!({"theme":"light"}));
    assert!(!mode.configure_status_line(&mut user, exe, true).unwrap());
    assert_eq!(user, original);
}
