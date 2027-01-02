---
name: verify-reset-journal
description: Check Switcher's banked Codex reset journal and harness consumption with TLA+ and TLC. Use after changing reset confirmation, reservation, receipt handling, profile import, account removal, hand-back, or service locking.
---

# Verify banked reset credits

Check when Switcher can send a reset request to the official Codex harness and what survives a retry or crash. A consume counts when Switcher sends the request. The model makes no claim about how many credits the provider debits.

## Properties checked

| Rule | Kind | Plain-English promise | Harm if broken | Status at sync commit |
| --- | --- | --- | --- | --- |
| `TypeOK` | Safety | Every modeled value stays in its declared domain. | The model can describe invalid states. | Holds |
| `TerminalReceiptImmutable` | Safety | A final receipt never changes. | A retry can report a different outcome. | Holds |
| `SameKeyNeverDoubleConsumes` | Safety | An exact retry returns the saved receipt without reserving or sending again. | One confirmation can cause two requests. | Holds |
| `NoDeadlock` | Deadlock | Every state allows a step, including rest when no jobs remain. | A worker can get stuck with no next step. | Holds |
| `AtMostOnceConsumePerNativeCredit` | Safety | Only one request goes out for a native credit across all local accounts. | Two keys can reach Codex for one credit. | **Breaks** |
| `NoConsumeAfterAccountRemovedOrHandedBack` | Safety | Removing the account or handing back control prevents a later send. | A reset can proceed after management ends. | **Breaks** |
| `PendingReservationEventuallyResolves` | Liveness | Each pending entry eventually gets a final receipt. | Further resets on that local account can stay blocked. | **Breaks** |

## Coverage and sync commit

Sync commit `285e8d933689f44a1921c5e792fd46fe18272565`. Covered code in `crates/switcher-control/src/` includes the following.

- `harness.rs` covers `ResetConfirmation::parse`, `ResetReceipt::{parse, as_str}`, `read_reset_journal`, `reserve_reset`, `acknowledge_reset`, `Probe::check`, and `Service::reset`. The starting state assumes successful `directory`, `open_codex`, and `Service::commit_observation` results.
- `codex.rs` covers `AppServer::consume_reset_credit`, the identity and credit checks in `AppServer::identity_and_limits`, and the request and response boundaries in `AppServer::call`.
- `enrollment.rs` supplies the two bindings through `Service::finish`, `Service::login` (import), `Service::enroll`, and `Service::save_account`.
- `lib.rs` and `http.rs` supply the locking boundaries in `Access::with`, `Service::submit`, and `receive`.
- `accounts.rs` and `lifecycle.rs` supply the successful removal and hand-back branches of `Service::account` and `Service::lifecycle`.

Check for changes since the sync commit.

```bash
git diff --name-only 285e8d933689f44a1921c5e792fd46fe18272565..HEAD -- \
  crates/switcher-control/src/{harness,codex,enrollment,lib,http,accounts,lifecycle}.rs
```

## Scope, bounds, and assumptions

- One service, one native Codex identity, one credit, two eligible local IDs and one default key per ID. A managed login uses `harness:codex:<id>`. Importing the same directory uses `profile:<path>`. Both accounts already observed the credit and have valid, fixed confirmations.
- The managed account goes first. One competing action can overlap its reset before the first send. The imported account can reserve, the user can remove the managed account, or the user can hand back control. Exact retries may repeat while eligible. Both credit checks must pass before either send for two requests to go out.
- The mutex serializes journal updates. The reservation persists before the lock drops. A crash clears every worker and preserves SQLite. `WF_vars` covers release, preflight, send, response and acknowledgment. `Done` permits idle stuttering. Fairness cannot restart a lost job.
- The model omits malformed inputs, corrupt storage, other providers, custom keys, revision changes, installation details and provider-side settlement. TLC explores 281 states and 990 steps.

## Run the check

Set `TLA2TOOLS` to the TLA+ Tools v1.7.4 jar if needed. Run from the repository root.

```bash
./.agents/skills/verify-reset-journal/scripts/check.sh
```

TLC stops at the first violated invariant and exits 12 at the sync commit. Inspect all rules and counterexamples with `/statechart` using `spec/ResetJournal.tla`, `spec/ResetJournal.cfg`, and `spec/ResetJournal.view.mjs`.

## Current findings at sync commit

1. **Two requests for one credit in eight steps.** The default key includes the local account ID. Each account reserves and releases the lock, and each preflight sees the credit available. Both workers send with distinct keys. A reply of `AlreadyRedeemed` still counts as a request.
2. **A request after removal or hand-back in five steps.** The worker reserves, releases the lock and checks availability. Management can end before the send. The open harness still has the captured native identity and credit. The worker never repeats `Probe::check`.
3. **A stranded reservation in two steps.** A crash after the journal write leaves `Pending` with no worker. A transient preflight error or lost reply also leaves `Pending` because `acknowledge_reset` ignores an unknown outcome. An exact retry gets the existing receipt with `reserved = false`. A different key encounters the account's pending entry.

## Updating the model and sync commit

Compare each changed branch and counterexample with the Rust code. Keep each action aligned with one observable step. Replay failures with isolated local fixtures. Preserve rules that expose real failures. Update the model and labels when the implementation changes, rerun the check and inspect all results with `/statechart` before advancing the sync commit. After changes that bypassed this check, use `/maintain-formal-verification-skill` to resynchronize the model.
