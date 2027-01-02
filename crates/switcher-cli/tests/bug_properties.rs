//! Property tests for fixed `switcher-cli` bugs (BUG-09, BUG-32).
mod common;
use common::{Instance, BIN};
use proptest::prelude::*;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::process::Command;

fn cfg(cases: u32) -> ProptestConfig {
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

// BUG-09: SWITCHER_SHIM_TARGET must be stripped from the child environment.
proptest! {
    #![proptest_config(cfg(16))]

    #[test]
    fn prop_bug09_shim_strips_switcher_shim_target_env(
        shim_name in prop::sample::select(vec![
            "codex", "claude", "agy", "antigravity", "grok", "opencode", "gemini", "copilot",
        ]),
        keep_val in "[a-z0-9_-]{1,16}",
        extra_arg in "[a-z0-9_/-]{1,16}",
    ) {
        let dir = std::env::temp_dir().join(format!(
            "switcher-bug09-{}-{keep_val}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target.sh");
        fs::write(
            &target,
            "#!/bin/sh\nprintf 'ARG=%s\\nKEEP=%s\\nTARGET=%s\\n' \"$1\" \"$KEEP_VAR\" \"${SWITCHER_SHIM_TARGET:-UNSET}\"\n",
        )
        .unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();

        let out = Command::new(BIN)
            .arg0(shim_name)
            .env_clear()
            .env("SWITCHER_SHIM_TARGET", &target)
            .env("KEEP_VAR", &keep_val)
            .arg(&extra_arg)
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&dir);

        prop_assert!(out.status.success(), "shim failed: {out:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        prop_assert_eq!(
            stdout,
            format!("ARG={extra_arg}\nKEEP={keep_val}\nTARGET=UNSET\n")
        );
    }
}

// BUG-32: CLI value-taking options must reject flag-like (-*) tokens with exit code 2.
proptest! {
    #![proptest_config(cfg(24))]

    #[test]
    fn prop_bug32_cli_rejects_flag_tokens_as_option_values(
        bad_flag in prop_oneof![
            "-[a-z]",
            "--[a-z][a-z0-9-]{1,12}",
            "--[a-z]{1,8}=[a-z0-9]{1,8}",
        ],
        form_idx in 0usize..8,
    ) {
        let mut cmd = Command::new(BIN);
        cmd.env_clear().arg("--json");
        match form_idx {
            0 => cmd.args(["add-key", "codex", "--key", &bad_flag]),
            1 => cmd.args(["login", "import", "codex", "--profile", &bad_flag]),
            2 => cmd.args(["login", "import", "codex", "--profile", "/tmp/p", "--native-id", &bad_flag]),
            3 => cmd.args(["skill", "install", "--dir", &bad_flag]),
            4 => cmd.args(["insights", "--range", &bad_flag]),
            5 => cmd.args(["forecast", "--days", &bad_flag]),
            6 => cmd.args(["forecast", "--burn", &bad_flag]),
            _ => cmd.args(["antigravity", "mode", &bad_flag]),
        };
        let out = cmd.output().unwrap();
        prop_assert_eq!(
            out.status.code(),
            Some(2),
            "form={} bad={:?} out={:?}",
            form_idx,
            bad_flag,
            out
        );
        let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
        prop_assert_eq!(&parsed["code"], "usage");
        prop_assert!(parsed["error"].is_string());
    }
}

#[test]
fn bug32_valid_plain_values_succeed_across_forms() {
    let mut s = Instance::new("bug32-ctrl");
    let acc = s.ok(&["add-key", "codex", "--key", "plain-valid-key"]);
    assert_eq!(acc["provider"], "codex");
    let prof = s.dir.join("prof");
    fs::create_dir(&prof).unwrap();
    fs::set_permissions(&prof, fs::Permissions::from_mode(0o700)).unwrap();
    let imported = s.ok(&[
        "login",
        "import",
        "codex",
        "--profile",
        prof.to_str().unwrap(),
        "--native-id",
        "nat-1",
    ]);
    assert_eq!(imported["provider"], "codex");
    assert_eq!(
        s.ok(&[
            "skill",
            "install",
            "--dir",
            s.dir.join("sk").to_str().unwrap()
        ])["installed"],
        true
    );
    assert!(s.ok(&["insights", "--range", "7"]).get("totals").is_some());
    assert!(s.ok(&["forecast", "--days", "7"]).get("forecast").is_some());
    assert!(s
        .ok(&["forecast", "--burn", "24"])
        .get("forecast")
        .is_some());
    assert_eq!(
        s.ok(&["antigravity", "mode", "multi", "--yes"])["mode"],
        "multi"
    );
    s.stop();
}
