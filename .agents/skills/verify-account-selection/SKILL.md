---
name: verify-account-selection
description: Formally verify Switcher's core account lifecycle, revision fencing, failover, and observation-driven switching policy with TLA+ and TLC. Use after editing state/mod.rs, state/accounts.rs, state/upsert.sql, policy.rs, or commit_observation in harness.rs.
---

# Verify account selection and revision fencing

This skill model-checks Switcher's account lifecycle, failover, and switching policy using TLA+ (`tla2tools.jar` v1.7.4). It checks safety invariants and switching liveness across every interleaving of concurrent edits, observations, removals, manual holds, and cooldown expiry.

## Properties checked

| Rule | Kind | Plain-English promise | Harm if broken | Status at sync commit |
| --- | --- | --- | --- | --- |
| `HandPickMatchesActive` | Safety | A hand-picked selection always names the active account. | Corrupted provider row and invalid launch snapshot. | Holds |
| `ManualHoldRespected` | Safety | Automatic switching never overrides an active manual hold. | User's pinned account gets silently switched away. | Holds |
| `NoDeadlock` | Liveness | The selection state machine never deadlocks. | Service hangs instead of accepting further operations. | Holds |
| `ActiveAccountHealthy` | Safety | The active account never has `needs_relogin` set. | Transparent shim keeps launching an account that requires reauthentication. | **Breaks** (F3) |
| `NoDeletedAccountResurrection` | Safety | A stale `upsert_account` never recreates a removed account. | Deleted accounts reappear in SQLite with old credentials or policy. | **Breaks** (F1) |
| `NoStaleObsAfterFailover` | Safety | An observation captured before failover cannot commit in core after failover. | Outdated standby usage overwrites post-failover state. | **Breaks** (F5) |
| `EventuallySwitchesWhenEligible` | Liveness | Once the primary hits reserve without a manual hold and standby cooldown expires, Switcher eventually switches to standby. | Exhausted primary stays active indefinitely after `Decision::RetryAt` is discarded. | **Breaks** (F6) |

## Coverage and sync commit

- Sync commit: `99e6ae7807d659045b292a67474ac86b6ebd484c`
- Covered files and functions:
  - `crates/switcher-core/src/state/mod.rs`: `remove_account`, `change_status` (removal branch), `commit_selection`, `commit_auto_switch`, `select`, `read_launch_snapshot`
  - `crates/switcher-core/src/state/accounts.rs`: `upsert_account`, `record_observation`
  - `crates/switcher-core/src/state/upsert.sql`: full-record upsert query
  - `crates/switcher-core/src/policy.rs`: `decide_on_observation`, `select_failover`
  - `crates/switcher-control/src/harness.rs`: `Service::commit_observation`

Check whether your change touches covered code:

```bash
git diff --name-only 99e6ae7807d659045b292a67474ac86b6ebd484c..HEAD -- \
  crates/switcher-core/src/state/mod.rs \
  crates/switcher-core/src/state/accounts.rs \
  crates/switcher-core/src/state/upsert.sql \
  crates/switcher-core/src/policy.rs \
  crates/switcher-control/src/harness.rs
```

## Scope, bounds, and assumptions

- Bounds: one provider, two accounts (`a1` primary and `a2` standby), one in-flight edit snapshot, one in-flight standby observation, and binary cooldown/hold states (120 distinct states, 358 transitions).
- Assumptions: SQLite transactions are atomic and serializable (`BEGIN IMMEDIATE`). Time advances fairly so `CooldownExpires` eventually fires (`WF_vars(CooldownExpires)`).
- Left out: Antigravity manual-only rejection and `set_inactive` deactivation/reactivation (covered by `switcher-core/tests/state.rs` and `switcher-control/tests/regressions.rs`), the SQLite-stamped `<db>.launch` sidecar cache (`crates/switcher-core/src/launch_cache.rs`, `StateStore::refresh_launch_cache` and `Drop`, `read_launch_cache`, and `crates/switcher-control/shim/switcher_shim.c`, covered by `switcher-core/tests/state.rs` and `switcher-cli/tests/integration_e2e.rs`), multi-window quota ranking math, and filesystem profile validation during shim `exec`.

## Run the check

Run TLC directly with one command:

```bash
./.agents/skills/verify-account-selection/scripts/check.sh
```

Read every result with the `/statechart` skill on `spec/AccountSelection.tla`, `spec/AccountSelection.cfg`, and `spec/AccountSelection.view.mjs`. Use `/statechart` to see each broken rule's shortest counterexample path in plain English and to draw the full Mermaid statechart of the flow.

## Current findings at sync commit

1. `ActiveAccountHealthy` breaks in 1 step: `upsert_account` sets `needs_relogin = true` on `a1`, and `state/accounts.rs` only clears `active_account_id` on `inactive || !has_binding`.
2. `NoDeletedAccountResurrection` breaks in 3 steps: a worker snapshots `a1`, `remove_account(a1)` deletes it and fails over to `a2`, then `upsert_account(a1)` runs `upsert.sql` where `ON CONFLICT` does not trigger and `INSERT` recreates `a1`.
3. `NoStaleObsAfterFailover` breaks in 3 steps: a worker begins refreshing standby `a2`, `remove_account(a1)` fails over to `a2` without bumping `a2`'s `account_revision`, and `record_observation(a2, old_rev)` accepts the pre-failover observation.
4. `EventuallySwitchesWhenEligible` breaks: `a1` hits reserve while `a2` is in cooldown, `commit_observation` discards `Decision::RetryAt`, cooldown expires, and `a1` stays active forever.

Empirical Rust counterexample replays live in `crates/switcher-core/tests/formal_counterexamples.rs` and `crates/switcher-control/tests/formal_counterexamples.rs`.

## Updating the model and sync commit

1. Compare any new failure against the covered Rust code line by line.
2. If the real code allows the failing trace, you found a real bug. Keep the rule intact and fix the code or record the finding.
3. If the code forbids a step that the model allowed, update `spec/AccountSelection.tla` and `spec/AccountSelection.view.mjs` so each indivisible TLA+ action matches one indivisible Rust transaction.
4. Re-run `scripts/check.sh` and `/statechart`. Move the sync commit hash in this file forward only after confirming the spec matches the code at the new commit.
5. After changes that bypassed this check, use `/maintain-formal-verification-skill` to resynchronize the model.
