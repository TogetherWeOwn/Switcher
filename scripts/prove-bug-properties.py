#!/usr/bin/env python3
"""Empirically prove every bug property test (BUG-01..BUG-34) and expect contract test
fails at runtime when its bug is reintroduced and passes on current code.

Copies the working tree into a single temporary directory so Cargo shares incremental build
artifacts across mutations. Automatically verifies that every `prop_bug*` and `expect_*`
test in `crates/` has at least one mutation case. For each case:
  1. Applies the exact production-code mutation reintroducing the historical bug.
  2. Runs the targeted test with `--locked --exact` and requires a runtime test failure
     (`returncode != 0` and `test result: FAILED` in stdout, never a compile error).
  3. Restores the mutated file(s) from the working tree and verifies the same test passes (`1 passed`).
"""

from __future__ import annotations

import argparse
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass

REPO = pathlib.Path(__file__).resolve().parent.parent


@dataclass(frozen=True)
class Case:
    id: str
    crate: str
    target_args: tuple[str, ...]
    test_name: str
    file: str
    old: str
    new: str
    desc: str


CASES: list[Case] = [
    Case(
        "BUG-01",
        "switcher-core",
        ("--test", "bug_properties"),
        "prop_bug01_o_nofollow_rejects_symlinks",
        "crates/switcher-core/src/fs_util.rs",
        """#[cfg(target_arch = "aarch64")]
pub const O_NOFOLLOW: i32 = 0o100000;
#[cfg(not(target_arch = "aarch64"))]
pub const O_NOFOLLOW: i32 = 0o400000;""",
        "pub const O_NOFOLLOW: i32 = 0;",
        "disable O_NOFOLLOW constant when opening lock files",
    ),
    Case(
        "BUG-02",
        "switcher-core",
        ("--test", "bug_properties"),
        "prop_bug02_auto_switch_cooldown_on_departing_account",
        "crates/switcher-core/src/state/mod.rs",
        "&[val(cooldown_until.0), val(from.as_str())]",
        "&[val(cooldown_until.0), val(next.as_str())]",
        "record auto-switch cooldown on incoming account instead of departing",
    ),
    Case(
        "BUG-03",
        "switcher-core",
        ("--test", "bug_properties"),
        "prop_bug03_file_lock_explicit_unlock_across_inherited_fd",
        "crates/switcher-core/src/fs_util.rs",
        "let _ = self.0.unlock();",
        "let _ = &self.0;",
        "omit explicit flock unlock in FileLock::drop",
    ),
    Case(
        "BUG-04",
        "switcher-core",
        ("--test", "bug_properties"),
        "prop_bug04_staged_file_mode_immune_to_umask",
        "crates/switcher-core/src/fs_util.rs",
        "file.set_permissions(Permissions::from_mode(mode))?;",
        "let _ = mode;",
        "rely on OpenOptions::mode without explicit set_permissions under UMask=0077",
    ),
    Case(
        "BUG-05",
        "switcher-core",
        ("--test", "bug_properties"),
        "prop_bug05_selection_rejects_needs_relogin_and_ineligible_accounts",
        "crates/switcher-core/src/state/mod.rs",
        "AND inactive=0 AND needs_relogin=0 AND binding_ref IS NOT NULL",
        "AND inactive=0 AND binding_ref IS NOT NULL",
        "omit needs_relogin=0 guard from core select() SQL",
    ),
    Case(
        "BUG-06",
        "switcher-core",
        ("--test", "bug_properties"),
        "prop_bug06_launch_snapshot_reads_flags_atomically",
        "crates/switcher-core/src/state/mod.rs",
        """    pub fn read_launch_snapshot(&mut self, p: Provider) -> Result<LaunchSnapshot> {
        self.0.transaction(false, |db| {
            let flags = settings(db)?;
            let selection = snapshot(db, p)?;
            Ok(LaunchSnapshot {
                handed_back: flags.get("handed_back").is_some_and(|s| s == "true"),
                codex_managed: flags.get("codex.managed").map(String::as_str) != Some("false"),
                agy_mode: AntigravityMode::from_setting(flags.get("agy.mode").map(String::as_str)),
                selection,
            })
        })
    }""",
        """    pub fn read_launch_snapshot(&mut self, p: Provider) -> Result<LaunchSnapshot> {
        let handed_back = self
            .0
            .transaction(false, |db| Ok(settings(db)?.get("handed_back").is_some_and(|s| s == "true")))?;
        std::thread::yield_now();
        let codex_managed = self
            .0
            .transaction(false, |db| Ok(settings(db)?.get("codex.managed").map(String::as_str) != Some("false")))?;
        std::thread::yield_now();
        let agy_mode = self
            .0
            .transaction(false, |db| Ok(AntigravityMode::from_setting(settings(db)?.get("agy.mode").map(String::as_str))))?;
        let selection = self.0.transaction(false, |db| snapshot(db, p))?;
        Ok(LaunchSnapshot {
            handed_back,
            codex_managed,
            agy_mode,
            selection,
        })
    }""",
        "read launch flags in separate SQLite transactions allowing torn reads",
    ),
    Case(
        "BUG-07",
        "switcher-core",
        ("--test", "bug_properties"),
        "prop_bug07_v1_reopen_reconciles_missing_registry_rows",
        "crates/switcher-core/src/state/mod.rs",
        "1 => return reconcile_registry(db),",
        "1 => return Ok(()),",
        "skip reconcile_registry when opening existing user_version=1 DB",
    ),
    Case(
        "BUG-08",
        "switcher-core",
        ("--test", "bug_properties"),
        "prop_bug08_resolve_target_shebang_alias_and_error_precedence",
        "crates/switcher-core/src/launch.rs",
        """    if script_interpreter(&path, search, launcher) == Some(launcher) {
        return Err(format!("harness target resolves to the shim: {path:?}"));
    }""",
        "    let _ = (search, launcher);",
        "skip shebang/env self-reference check in resolve_target",
    ),
    Case(
        "BUG-09",
        "switcher-cli",
        ("--test", "bug_properties"),
        "prop_bug09_shim_strips_switcher_shim_target_env",
        "crates/switcher-cli/src/main.rs",
        """    if configured.is_some() {
        env.unset("SWITCHER_SHIM_TARGET");
    }""",
        "    let _ = &configured;",
        "leave SWITCHER_SHIM_TARGET set in exec'd child environment",
    ),
    Case(
        "BUG-10",
        "switcher-control",
        ("--test", "bug_properties"),
        "prop_bug10_launch_env_fail_loud_precedence_and_profile_perms",
        "crates/switcher-control/src/harness.rs",
        "&& meta.mode() & 0o500 == 0o500",
        "&& true",
        "omit owner r+x (0o500) check in checked_profile",
    ),
    Case(
        "BUG-11",
        "switcher-control",
        ("--test", "bug_properties"),
        "prop_bug11_antigravity_requires_explicit_multi_mode",
        "crates/switcher-core/src/domain.rs",
        "matches!(self, Self::Multi)",
        "matches!(self, Self::Multi | Self::Unprompted)",
        "treat absent/unprompted agy.mode as multi-switch enabled",
    ),
    Case(
        "BUG-12",
        "switcher-control",
        ("--test", "bug_properties"),
        "prop_bug12_managed_launch_strips_auth_env_overrides",
        "crates/switcher-core/src/domain.rs",
        """        auth_env_overrides: &[
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
        ],""",
        "        auth_env_overrides: &[],",
        "drop Claude auth_env_overrides stripping on managed launch",
    ),
    Case(
        "BUG-13a",
        "switcher-control",
        ("--test", "bug_properties"),
        "prop_bug13_local_token_perms_and_client_content_length_framing",
        "crates/switcher-control/src/http.rs",
        "if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o7777 != 0o600 {",
        "if !meta.is_file() || meta.uid() != uid {",
        "skip 0600 permission enforcement on LocalToken file",
    ),
    Case(
        "BUG-13b",
        "switcher-control",
        ("--lib",),
        "http::tests::prop_bug13b_accept_retries_transients_and_propagates_fatals",
        "crates/switcher-control/src/http.rs",
        """                io::ErrorKind::Interrupted
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::ConnectionReset => (),""",
        "                io::ErrorKind::Interrupted => (),",
        "fail server accept loop on transient ConnectionAborted/ConnectionReset",
    ),
    Case(
        "BUG-14",
        "switcher-control",
        ("--test", "bug_properties"),
        "prop_bug14_early_http_errors_drain_without_reset",
        "crates/switcher-control/src/http.rs",
        """    let _ = socket.shutdown(std::net::Shutdown::Write);
    if matches!(code, 401 | 403 | 413) {""",
        """    if false && matches!(code, 401 | 403 | 413) {""",
        "drop half-close and bounded drain on early 401/403/413 HTTP rejections",
    ),
    Case(
        "BUG-15",
        "switcher-control",
        ("--test", "bug_properties"),
        "prop_bug15_argon2_password_hashing_unique_salts",
        "crates/switcher-control/src/http.rs",
        "let bytes = random_bytes(16)?;",
        "let bytes = vec![0x42u8; 16];",
        "reuse constant password salt instead of per-hash OS entropy",
    ),
    Case(
        "BUG-16",
        "switcher-control",
        ("--test", "bug_properties"),
        "prop_bug16_http_header_uniqueness_request_vs_response",
        "crates/switcher-control/src/http.rs",
        """        let unique = strict_unique
            || matches!(
                lower.as_str(),
                "content-length"
                    | "transfer-encoding"
                    | "content-type"
                    | "host"
                    | "location"
                    | "authorization"
            );""",
        "        let _ = strict_unique; let unique = true;",
        "reject all duplicate HTTP headers in responses including non-singular headers",
    ),
    Case(
        "BUG-17",
        "switcher-control",
        ("--test", "bug_properties"),
        "prop_bug17_phone_state_positive_projection",
        "crates/switcher-control/src/remote.rs",
        """            return Ok(DispatchOutcome::Immediate(json!({
                "revision": state["revision"],
                "providers": state["providers"],
                "accounts": state["accounts"],
            })));""",
        "            return Ok(DispatchOutcome::Immediate(state));",
        "return unfiltered management state including settings to /phone/api/state",
    ),
    Case(
        "BUG-18",
        "switcher-control",
        ("--test", "bug_properties"),
        "prop_bug18_dispatch_errors_never_leak_deferred_jobs",
        "crates/switcher-control/src/http.rs",
        "DispatchOutcome::Deferred(job) => job(Access::Shared(&server.service)),",
        "DispatchOutcome::Deferred(_job) => Ok(json!({\"usage_refreshed\": false})),",
        "drop deferred job execution in HTTP dispatch",
    ),
    Case(
        "BUG-19",
        "switcher-control",
        ("--test", "bug_properties"),
        "prop_bug19_login_idempotency_and_fifo_eviction",
        "crates/switcher-control/src/enrollment.rs",
        "const MAX_CLOSED_LOGINS: usize = 64;",
        "const MAX_CLOSED_LOGINS: usize = 1000;",
        "remove 64-entry FIFO eviction cap on closed login sessions",
    ),
    Case(
        "BUG-20",
        "switcher-control",
        ("--test", "bug_properties"),
        "prop_bug20_managed_reauth_preserves_profile_and_rejects_simulated",
        "crates/switcher-control/src/enrollment.rs",
        """            if !managed
                && self
                    .store
                    .binding(&id)?
                    .is_some_and(|b| AccountBinding::parse(&b).is_some_and(|b| b.is_launchable()))
            {
                return Err(Error::new(
                    409,
                    "reauthenticate the managed profile in its official harness",
                ));
            }""",
        """            if self
                .store
                .binding(&id)?
                .is_some_and(|b| AccountBinding::parse(&b).is_some_and(|b| b.is_launchable()))
            {
                return Err(Error::new(
                    409,
                    "reauthenticate the managed profile in its official harness",
                ));
            }""",
        "block managed harness:true reauth on profile-backed accounts with 409",
    ),
    Case(
        "BUG-21",
        "switcher-control",
        ("--lib",),
        "harness::tests::prop_bug21_bounded_subprocess_kills_process_group_on_timeout",
        "crates/switcher-control/src/harness.rs",
        "Self::signal(child, libc::SIGKILL);",
        "let _ = child.kill();",
        "kill only direct child PID instead of process group, leaking grandchildren",
    ),
    Case(
        "BUG-22",
        "switcher-control",
        ("--test", "bug_properties"),
        "prop_bug22_reset_confirmation_strict_fields_and_receipts",
        "crates/switcher-control/src/harness.rs",
        """            _ => Err(Error::new(409, "invalid reset receipt")),""",
        """            _ => Ok(Self::AlreadyRedeemed),""",
        "treat corrupt reset journal receipts as AlreadyRedeemed instead of 409",
    ),
    Case(
        "BUG-23",
        "switcher-control",
        ("--test", "bug_properties"),
        "prop_bug23_codex_redeems_any_non_first_available_credit",
        "crates/switcher-control/src/codex.rs",
        """                .filter_map(|row| non_empty(&row["id"]))
                .collect()""",
        """                .filter_map(|row| non_empty(&row["id"]))
                .take(1)
                .collect()""",
        "keep only the first available Codex reset credit (pre-0ce7d03 .find() bug)",
    ),
    Case(
        "BUG-24",
        "switcher-control",
        ("--lib",),
        "codex::tests::prop_bug24_multiline_toml_keyring_and_modified_provider_conflict",
        "crates/switcher-control/src/codex.rs",
        """fn toml_statements(text: &str) -> std::result::Result<Vec<&str>, CodexError> {
    let (mut lines, mut start, mut brackets, mut quote, mut i) =""",
        """fn toml_statements(text: &str) -> std::result::Result<Vec<&str>, CodexError> {
    if true { return Ok(text.lines().collect()); }
    let (mut lines, mut start, mut brackets, mut quote, mut i) =""",
        "revert to naive line-by-line TOML splitting so fake header inside \"\"\" mis-scopes keyring",
    ),
    Case(
        "BUG-25",
        "switcher-control",
        ("--test", "bug_properties"),
        "prop_bug25_skill_hash_ownership_and_user_edit_preservation",
        "crates/switcher-control/src/skill.rs",
        "(hash(&contents).trim_end().as_bytes() == recorded).then_some(contents)",
        "(contents.as_slice() == SKILL).then_some(contents)",
        "compare SKILL.md directly against current bundle instead of .switcher.sha256",
    ),
    Case(
        "BUG-26",
        "switcher-control",
        ("--lib",),
        "lifecycle::tests::prop_bug26_install_preflights_all_conflicts_before_mutating",
        "crates/switcher-control/src/lifecycle.rs",
        """        for (path, _) in &planned {
            check_conflict(path, files.get(path))?;
        }""",
        """        check_conflict(&binary, files.get(&binary))?;
        atomic_write(&binary, &bytes, 0o755)?;
        for (path, _) in planned.iter().skip(1) {
            check_conflict(path, files.get(path))?;
        }""",
        "write binary before preflighting downstream shim and unit conflicts",
    ),
    Case(
        "BUG-27",
        "switcher-control",
        ("--lib",),
        "lifecycle::tests::prop_bug27_pending_recovery_fingerprints_and_repeat_upgrade",
        "crates/switcher-control/src/lifecycle.rs",
        """                                if let Some(slot) = files.get_mut(&bak) {
                                    *slot = old_fp.clone();
                                    self.save_manifest(&files)?;
                                } else {""",
        """                                if files.contains_key(&bak) {
                                } else {""",
        "skip updating files[&bak] on second-upgrade crash recovery (pre-195b505)",
    ),
    Case(
        "BUG-28",
        "switcher-control",
        ("--lib",),
        "lifecycle::tests::prop_bug28_handback_rollback_and_reenable_readoption",
        "crates/switcher-control/src/lifecycle.rs",
        """                } else if &cur == entry {
                    files.insert(path, entry.clone());
                }""",
        "                }",
        "omit re-adopting already-restored shim symlinks on reenable retry (pre-6839b28)",
    ),
    Case(
        "BUG-28b",
        "switcher-control",
        ("--lib",),
        "lifecycle::tests::prop_bug28_handback_rollback_and_reenable_readoption",
        "crates/switcher-control/src/lifecycle.rs",
        """        if let Err(e) = write_marker {
            for p in &removed {
                if let Some(t) = files.get(p).and_then(|v| v["link"].as_str()) {
                    let _ = atomic_symlink(p, t);
                }
            }
            if transferred_auth {
                let _ = fs::remove_file(codex_home.join("auth.json"));
            }
            rollback_cfg();
            return Err(e);
        }""",
        "        write_marker?;",
        "skip rollback of shims/auth/config when writing hand-back.json fails (pre-6839b28)",
    ),
    Case(
        "BUG-29",
        "switcher-control",
        ("--lib",),
        "lifecycle::tests::prop_bug29_strict_layout_unreadable_handback_and_uninstall_ownership",
        "crates/switcher-control/src/lifecycle.rs",
        "if v.get(\"layout\") != Some(&self.layout()) {",
        "if let Some(l) = v.get(\"layout\") { if l != &self.layout() { return Err(Error::new(409, \"lifecycle record belongs to a different installation\")); } } if false {",
        "accept lifecycle records missing the layout field (pre-195b505)",
    ),
    Case(
        "BUG-30",
        "switcher-control",
        ("--lib",),
        "usage::tests::prop_bug30_codex_fork_zero_token_blank_model_and_grok_cost",
        "crates/switcher-control/src/usage.rs",
        """            if processed(tokens) == 0 {
                return None;
            }
            if let Some(anchor) = state.fork_anchor_ms {
                if ms - anchor < 1000 {
                    state.fork_anchor_ms = Some(ms);
                    return None;
                }
                state.fork_anchor_ms = None;
            }""",
        """            if let Some(anchor) = state.fork_anchor_ms {
                if ms - anchor < 1000 {
                    state.fork_anchor_ms = Some(ms);
                    return None;
                }
                state.fork_anchor_ms = None;
            }
            if processed(tokens) == 0 {
                return None;
            }""",
        "run fork-anchor suppression before zero-token filter so zero-token events slide anchor",
    ),
    Case(
        "BUG-30b",
        "switcher-control",
        ("--lib",),
        "usage::tests::prop_bug30b_usage_line_cap_rejects_oversized_lines",
        "crates/switcher-control/src/usage.rs",
        "const MAX_LINE: usize = 8 * 1024 * 1024;",
        "const MAX_LINE: usize = 64 * 1024 * 1024;",
        "bypass 8 MiB usage JSONL line cap",
    ),
    Case(
        "BUG-31",
        "switcher-control",
        ("--lib",),
        "linux::tests::prop_bug31_drm_gpu_fdinfo_parser_and_bounded_delta",
        "crates/switcher-control/src/linux.rs",
        'json!({"name": name, "cpu": cpu, "gpu": gpu, "processes": processes, "resident_bytes": resident_bytes})',
        'json!({"name": name, "cpu": cpu, "gpu": Value::Null, "processes": processes, "resident_bytes": resident_bytes})',
        "hardcode gpu: Value::Null in per-app load report (pre-354a310)",
    ),
    Case(
        "BUG-32",
        "switcher-cli",
        ("--test", "bug_properties"),
        "prop_bug32_cli_rejects_flag_tokens_as_option_values",
        "crates/switcher-cli/src/commands.rs",
        """    fn plain(s: &str) -> Result<&str> {
        (!s.starts_with('-'))
            .then_some(s)
            .ok_or_else(|| usage("invalid flag"))
    }""",
        """    fn plain(s: &str) -> Result<&str> {
        Ok(s)
    }""",
        "allow flag-like -* tokens as option values in CLI plain()",
    ),
    Case(
        "BUG-33",
        "switcher-web",
        ("--test", "bug_properties"),
        "prop_bug33_app_js_managed_reauth_focus_and_pending_output",
        "crates/switcher-web/assets/app.js",
        "(harness ? $(\"#cancel-login\") : $(\"#finish\"))?.focus();",
        "(harness ? $(\"#cancel\") : $(\"#finish\")).focus();",
        "focus nonexistent #cancel instead of #cancel-login on harness login (pre-1f19f82)",
    ),
    Case(
        "BUG-34",
        "switcher-web",
        ("--test", "bug_properties"),
        "prop_bug34_embedded_assets_readable_registered_and_csp_clean",
        "crates/switcher-web/src/lib.rs",
        'pub const EMBEDDED_FRAGMENTS: &[&str] = &["enrollment.html"];',
        "pub const EMBEDDED_FRAGMENTS: &[&str] = &[];",
        "drop enrollment.html from embedded web asset registry",
    ),
    # Expect-contract mutation proofs (covers all 10 expect_* tests)
    Case(
        "EXP-WEB-MANIFEST",
        "switcher-web",
        ("--test", "expect_contracts"),
        "expect_web_asset_manifest",
        "crates/switcher-web/src/lib.rs",
        'route: "/compact",',
        'route: "/panel",',
        "alter embedded route in ASSETS manifest",
    ),
    Case(
        "EXP-WEB-HEADERS",
        "switcher-web",
        ("--test", "expect_contracts"),
        "expect_canonical_http_security_headers",
        "crates/switcher-control/src/http.rs",
        "X-Frame-Options: DENY\\r\\n",
        "X-Frame-Options: SAMEORIGIN\\r\\n",
        "weaken X-Frame-Options response header",
    ),
    Case(
        "EXP-WEB-SEMANTIC",
        "switcher-web",
        ("--test", "expect_contracts"),
        "expect_page_semantic_tabs_and_forms",
        "crates/switcher-web/assets/phone.html",
        'id="edit"',
        'id="settings"',
        "leak settings form ID into /phone HTML",
    ),
    Case(
        "EXP-CLI-HELP",
        "switcher-cli",
        ("--test", "expect_contracts"),
        "expect_cli_help_output",
        "crates/switcher-cli/src/commands.rs",
        '("status", "Inspect local state and active accounts"),',
        '("status", "Changed help text"),',
        "drift CLI help output contract",
    ),
    Case(
        "EXP-CLI-ERRORS",
        "switcher-cli",
        ("--test", "expect_contracts"),
        "expect_cli_error_envelope_matrix",
        "crates/switcher-cli/src/main.rs",
        "Failure(Exit::Usage, msg.into())",
        "Failure(Exit::Failure, msg.into())",
        "return exit code 1 instead of usage exit code 2 on CLI usage errors",
    ),
    Case(
        "EXP-CLI-ENV",
        "switcher-cli",
        ("--test", "expect_contracts"),
        "expect_seven_provider_launch_env_projection",
        "crates/switcher-core/src/domain.rs",
        'auth_env_overrides: &["OPENAI_API_KEY", "CODEX_API_KEY"],',
        "auth_env_overrides: &[],",
        "drop Codex auth override stripping from 7-provider launch projection",
    ),
    Case(
        "EXP-CTRL-STATE",
        "switcher-control",
        ("--test", "expect_contracts"),
        "expect_management_vs_phone_state_projection",
        "crates/switcher-control/src/remote.rs",
        """            return Ok(DispatchOutcome::Immediate(json!({
                "revision": state["revision"],
                "providers": state["providers"],
                "accounts": state["accounts"],
            })));""",
        "            return Ok(DispatchOutcome::Immediate(state));",
        "leak settings into /phone/api/state snapshot",
    ),
    Case(
        "EXP-CTRL-STATUSLINE",
        "switcher-control",
        ("--test", "expect_contracts"),
        "expect_antigravity_statusline_formats",
        "crates/switcher-control/src/adapters.rs",
        'format!("Remaining | {}", fields.join(" | "))',
        'format!("Used | {}", fields.join(" | "))',
        "alter Antigravity status-line contract prefix",
    ),
    Case(
        "EXP-CODEX",
        "switcher-control",
        ("--lib",),
        "codex::tests::expect_codex_toml_install_and_restore_roundtrip",
        "crates/switcher-control/src/codex.rs",
        'wire_api = "responses"',
        'wire_api = "chat"',
        "corrupt Codex managed provider wire_api in TOML config",
    ),
    Case(
        "EXP-USAGE",
        "switcher-control",
        ("--lib",),
        "usage::tests::expect_usage_tokens_report_breakdown",
        "crates/switcher-control/src/usage.rs",
        ".filter(|&ticks| ticks >= explicit)",
        ".filter(|_| false)",
        "drop Grok aggregate costUsdTicks proportional allocation",
    ),
]


def discover_new_tests() -> set[str]:
    found: set[str] = set()
    for path in (REPO / "crates").rglob("*.rs"):
        text = path.read_text(encoding="utf-8", errors="replace")
        for m in re.finditer(r"\bfn\s+((?:prop_bug|expect_)[a-z0-9_]+)\b", text):
            found.add(m.group(1))
    return found


def run_test(workdir: pathlib.Path, case: Case) -> subprocess.CompletedProcess[str]:
    cmd = [
        "cargo",
        "test",
        "-p",
        case.crate,
        "--locked",
        *case.target_args,
        "--",
        "--exact",
        case.test_name,
    ]
    return subprocess.run(cmd, cwd=workdir, text=True, capture_output=True)


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Empirically prove bug property tests and expect contracts fail on reintroduced bugs and pass on current code."
    )
    parser.add_argument(
        "--case",
        action="append",
        help="Run only the named case ID(s), e.g. --case BUG-01.",
    )
    args = parser.parse_args()

    discovered = discover_new_tests()
    covered = {c.test_name.rsplit("::", 1)[-1] for c in CASES}
    uncovered = sorted(discovered - covered)
    if uncovered:
        print(
            f"ERROR: uncovered prop_bug*/expect_* test(s) missing from CASES: {', '.join(uncovered)}",
            file=sys.stderr,
        )
        return 2

    selected = (
        [c for c in CASES if c.id in set(args.case)]
        if args.case
        else CASES
    )
    if args.case and len(selected) != len(set(args.case)):
        known = {c.id for c in CASES}
        missing = sorted(set(args.case) - known)
        print(f"unknown case(s): {', '.join(missing)}", file=sys.stderr)
        return 2

    all_ok = True
    with tempfile.TemporaryDirectory(prefix="switcher-prove-bugs-") as td:
        work = pathlib.Path(td) / "repo"
        shutil.copytree(REPO / "crates", work / "crates")
        shutil.copytree(REPO / "skill", work / "skill")
        shutil.copytree(REPO / "packaging", work / "packaging")
        shutil.copytree(REPO / "docs", work / "docs")
        shutil.copy2(REPO / "Cargo.toml", work / "Cargo.toml")
        shutil.copy2(REPO / "Cargo.lock", work / "Cargo.lock")
        shutil.copy2(REPO / "clippy.toml", work / "clippy.toml")
        prebuild = subprocess.run(
            ["cargo", "test", "--workspace", "--locked", "--no-run"],
            cwd=work,
            text=True,
            capture_output=True,
        )
        if prebuild.returncode != 0:
            print("Prebuild failed:\n" + prebuild.stderr, file=sys.stderr)
            return 1

        for case in selected:
            target = work / case.file
            orig_src = (REPO / case.file).read_text(encoding="utf-8")
            if case.old not in orig_src:
                print(
                    f"[ERROR] {case.id}: target snippet not found in {case.file}",
                    file=sys.stderr,
                )
                all_ok = False
                continue
            mutated_src = orig_src.replace(case.old, case.new, 1)
            assert mutated_src != orig_src
            try:
                target.write_text(mutated_src, encoding="utf-8")
                broken = run_test(work, case)
            finally:
                target.write_text(orig_src, encoding="utf-8")

            fixed = run_test(work, case)
            broken_runtime_fail = (
                broken.returncode != 0
                and "test result: FAILED" in broken.stdout
            )
            fixed_pass = (
                fixed.returncode == 0
                and "1 passed" in fixed.stdout
                and "0 failed" in fixed.stdout
            )
            ok = broken_runtime_fail and fixed_pass
            all_ok &= ok
            status = "PROVED" if ok else "FAILED"
            print(
                f"[{status}] {case.id:19s} | {case.test_name} ({case.desc})"
            )
            if not ok:
                print(
                    f"         broken rc={broken.returncode} has_failed={'test result: FAILED' in broken.stdout}"
                )
                print(f"         broken stdout tail: {' | '.join(broken.stdout.splitlines()[-6:])}")
                print(f"         broken stderr tail: {' | '.join(broken.stderr.splitlines()[-6:])}")
                print(
                    f"         fixed  rc={fixed.returncode} has_1_passed={'1 passed' in fixed.stdout}"
                )

    if not all_ok:
        print("\nONE OR MORE BUG MUTATION PROOFS FAILED", file=sys.stderr)
        return 1
    print(
        f"\nALL {len(selected)} MUTATION PROOFS PASSED (100% coverage of {len(discovered)} new property/expect tests): every check failed at runtime when its bug was reintroduced and passed on current code."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
