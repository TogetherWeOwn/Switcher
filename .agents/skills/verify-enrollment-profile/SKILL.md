---
name: verify-enrollment-profile
description: Check Switcher's account enrollment, reauthentication, cancellation, and profile isolation with TLA+ and TLC. Use after editing login handling in enrollment.rs or process polling and cleanup in harness.rs.
---

# Verify account enrollment and profile isolation

Check what happens when two sign-ins share a managed profile or a simulated account retries a failed conversion. The model tracks SQLite and the profile directory separately.

## Properties checked

| Rule | Kind | Promise | Status at sync commit |
| --- | --- | --- | --- |
| `TypeOK` | Safety | Account, session, and profile values stay within the model's bounds. | Holds |
| `NoCancelledOrStaleCommit` | Safety | Only an uncancelled session with the current account revision can commit its identity. | Holds |
| `SimulatedNeverReplacesManaged` | Safety | Simulated sign-in cannot replace a launchable managed binding. | Holds |
| `NoDeadlock` | Deadlock check | Every reachable state has a next step, including an idle step at completion. | Holds |
| `SingleProfileWriter` | Safety | At most one live sign-in process uses the profile directory. | **Breaks** |
| `ProfileMatchesCommittedIdentity` | Safety | Once all sign-ins close, the profile identity matches the one saved in SQLite. | **Breaks** |
| `FailedSimulatedConversionRetryable` | Liveness | Continued retries after a failed or cancelled conversion eventually produce a managed binding. | **Breaks** |

## Coverage and sync commit

Sync commit `285e8d933689f44a1921c5e792fd46fe18272565`

- `crates/switcher-control/src/enrollment.rs` covers `spawn_login`, `spawn_login_in`, `Service::start_login`, `Service::poll_login`, `Service::finish`, `Service::login`, and `Service::remember_closed`.
- `crates/switcher-control/src/harness.rs` covers `Process::poll` and `Process::cancel`. The model uses the profile lookup behavior of `Service::profile_home` and `directory`.

Compare the covered code with the sync commit.

```bash
git diff 285e8d933689f44a1921c5e792fd46fe18272565..HEAD -- \
  crates/switcher-control/src/enrollment.rs \
  crates/switcher-control/src/harness.rs
```

## Scope, bounds, and assumptions

- One provider and one existing account start with either a valid managed profile or a simulated binding and no directory. TLC reaches 123 states and 183 steps.
- Two managed requests use different idempotency keys and capture the same revision. Either can win. The service serializes requests, but children can write while the service polls or finishes a login. Each successful child writes once, matching its supplied `native_id`. The SQLite upsert is atomic.
- Cancellation occurs before a write. The model separates closing the session from reaping the child and assumes no writes during cleanup. Closed sessions fit in the 64-entry history. Polling a running child and repeating a closed request leave state unchanged.
- Conversion uses one session slot. Retries use fresh keys after failure or cleanup. Weak fairness of `Next` forces progress because only the retry and directory creation steps can advance the retry loop. No outside process removes the directory or changes the binding.
- The model omits new account creation, import, profile permission failures, provider-specific files, concurrent account edits, and closed-session eviction.

## Run the check

Run TLC with TLA+ Tools v1.7.4.

```bash
./.agents/skills/verify-enrollment-profile/scripts/check.sh
```

TLC stops at the first violation and returns a nonzero exit code. Use `/statechart` to inspect every rule, the counterexamples, and the full chart for `spec/EnrollmentProfile.tla`, `spec/EnrollmentProfile.cfg`, and `spec/EnrollmentProfile.view.mjs`.

## Findings at the sync commit

1. `SingleProfileWriter` breaks in four steps. Each request reads the same account version and starts a child in the same directory. The idempotency check only matches equal keys.
2. `ProfileMatchesCommittedIdentity` breaks in ten steps. The first child writes `id1` and its login commits, advancing the revision. The second writes `id2`. The revision check in `finish` rejects the second commit, leaving `id1` in SQLite and `id2` on disk.
3. `FailedSimulatedConversionRetryable` breaks after failure or cancellation. The directory survives while the binding remains simulated. Each retry falls back to `spawn_login`, where nonrecursive `DirBuilder::create` returns `AlreadyExists` before a new child can start.

## Updating the model

Compare each trace with the Rust steps. Keep harness writes, revision checks, and process cleanup separate wherever they can interleave. Correct any impossible step in the model and update its label. Rerun both checks and advance the sync commit only after the traces match the implementation. After changes that bypassed this check, use `/maintain-formal-verification-skill` to resynchronize the model.
