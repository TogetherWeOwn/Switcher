---
name: verify-lifecycle-handback
description: Verify Switcher installation, autostart, Codex hand-back, reenable, uninstall and crash recovery with TLA+ and TLC. Use after changing lifecycle.rs, Codex setup in codex.rs, or Service::ensure_running in lib.rs.
---

# Verify installation and hand-back

The model checks what survives a process crash between filesystem changes and SQLite commits. It also checks whether retries finish and whether Switcher preserves files the user replaced.

## Properties checked

| Rule | Kind | Promise | Harm if broken | Status at sync commit |
| --- | --- | --- | --- | --- |
| `TypeOK` | Safety | Every state uses the declared values. | Invalid states make traces unreliable. | Holds |
| `NoNonOwnedOverwrite` | Safety | A user replacement with a different fingerprint survives. | Switcher deletes or replaces a user's file. | Holds |
| `NoDeadlock` | TLC check | Every reachable state has a next step, including idle states. | An operation has no modeled continuation. | Holds |
| `AuthJsonNeverPartialPreserved` | Safety | Hand-back never accepts an interrupted login copy as an existing login. | Codex keeps an unusable login file. | **Breaks** |
| `HandBackFsSqliteAgreement` | Safety | While installed and between calls, the hand-back marker agrees with SQLite. | Reported status and service permissions disagree. | **Breaks** |
| `CrashRecoveryConverges` | Liveness | Without outside edits, fair retries eventually complete the interrupted operation. | Autostart or reactivation repeatedly fails. | **Breaks** |

## Coverage and sync commit

Sync commit `99e6ae7807d659045b292a67474ac86b6ebd484c`

- [lifecycle.rs](../../../crates/switcher-control/src/lifecycle.rs) covers `InstallPlan::lock_and_recover` (install branch), `shim_binary`, `install`, `uninstall`, `autostart_status`, `set_autostart`, `hand_back`, `reenable`, and the autostart and hand-back branches of `Service::lifecycle`. The model uses the fingerprint, conflict and manifest checks in this file.
- [codex.rs](../../../crates/switcher-control/src/codex.rs) covers `setup::hand_back`, `inspect_config`, `remove_legacy`, `restore_config`, `remove_config` and `install_config`. The lifecycle module imports `codex` as `setup`.
- [lib.rs](../../../crates/switcher-control/src/lib.rs) covers `Service::ensure_running` and the hand-back exemption in `Service::dispatch`.
- [main.rs](../../../crates/switcher-cli/src/main.rs) covers the direct install and uninstall calls in `cmd_install`.

```bash
git diff --name-only 99e6ae7807d659045b292a67474ac86b6ebd484c..HEAD -- \
  crates/switcher-control/src/{lifecycle,codex,lib}.rs \
  crates/switcher-cli/src/main.rs
```

## Scope, bounds and assumptions

- TLC reaches 567 states and 709 non-stuttering steps (791 transitions including idle stuttering). Because 567 states exceeds the `/statechart` 500-state full-chart budget, `/statechart` checks all six rules and draws the bug paths (6 states and 7 arrows). Four starting layouts cover a fresh install and installed systems with clean, managed or legacy Codex settings. The legacy case starts with autostart on. One shim represents the provider links.
- One caller runs at a time. Each rename, link publication, removal and SQLite commit takes a separate step. A process crash releases the lock. Completed writes remain visible. Login transfer uses a selected profile with a nonempty file and permits one short write.
- Each interrupted operation gets a crash-free retry period. Weak fairness (`WF_vars(Recover)`) rules out waiting forever when retry work is available. `Done` lets idle states stutter. A successful return ends recovery even if a separate safety check fails.
- One outside edit may change a destination between calls. The ownership check covers the binary, shim binary (`lib/switcher/switcher-shim`), shim link, service unit and autostart link. It assumes stable paths during each call and excludes races between a fingerprint check and replacement.
- The model omits signed updates (`InstallPlan::update`, which replaces only `bin/switcher` and `switcher.prev`, not `lib/switcher/switcher-shim`), systemd execution, power loss, malformed records, ordinary I/O error rollbacks and concurrent service or CLI calls. All login data is abstract.

## Run the check

Run TLC with TLA+ Tools v1.7.4 from the repository root.

```bash
./.agents/skills/verify-lifecycle-handback/scripts/check.sh
```

At the sync commit the script stops at the first violated invariant with exit code 12. Inspect all results with the `/statechart` skill. It checks the remaining rules and shows the full chart and counterexamples.

## Findings at the sync commit

1. **Interrupted login copy.** After `create_new(true)` creates an empty `auth.json`, a crash skips cleanup. On retry, `setup::hand_back` sees a regular file and returns `PreserveExisting`. The shortest trace takes five steps. A short write before the crash produces the same result with a nonempty prefix.
2. **Conflicting hand-back status.** A crash after writing `hand-back.json` but before the settings commit leaves SQLite unchanged. Reactivation has the reverse gap after deleting the marker. Even without a crash, CLI uninstall removes the marker and a fresh install leaves SQLite's `handed_back` flag set. The status endpoint reports hand-back off while `ensure_running` rejects ordinary mutations.
3. **Retries fail indefinitely.** Enabling autostart publishes `default.target.wants/switcher.service` before saving `install.json`. A crash leaves an unrecorded link. Enabling returns a conflict and disabling skips the link, leaving status `Modified`. Separately, a crash after restoring legacy settings but before deleting the hand-back marker changes the fingerprint seen on retry. `install_config` rejects the restored legacy block because it lacks an inline backup. Every retry returns 409 `ConfigConflict`.

## Updating the model

Compare each trace against the covered code. Keep one durable change per action in `spec/LifecycleHandback.tla`. Update `spec/LifecycleHandback.cfg` and the operator labels in `spec/LifecycleHandback.view.mjs` as needed. Keep the properties intact when the code permits a failure. Rerun the checks and advance the sync commit only after reconciling all results. After changes that bypassed this check, use `/maintain-formal-verification-skill` to resynchronize the model.
