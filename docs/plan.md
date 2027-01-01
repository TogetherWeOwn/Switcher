# Implementation plan

Give Linux users one web UI for their accounts and one executable path per official CLI. The first demonstration should show an account change in Codex through an unchanged client. Prove what happens to a new process and an existing chat separately.

**Research stage.** P01 through P19 are proposed units of review, not open pull requests. None has passed product acceptance. See the [decision log](decisions.tsv) and [offline experiments](experiments.md) for completed work.

## Order and scope

Start with the unmodified client and official executable as the comparison. Verify the smallest launch path before building the rest of the dashboard. Treat authentication, concurrent identity, spending, and public distribution as high-risk decisions.

| Unit | Depends on | Proposed files owned by the unit | Result |
| --- | --- | --- | --- |
| P01 | Planning baseline | `Cargo.toml`, `tests/fixtures`, `tests/contract`, CI | Offline comparison and evidence collection |
| P02 | P01 | `crates/launch`, `tests/process` | Transparent native launch |
| P03 | P01 | `crates/domain`, `crates/state`, `tests/policy` | Atomic picks and deterministic policy |
| P04 | P02, P03 | `crates/control`, `crates/switcher`, `skill` | User service, management CLI, and agent skill |
| P05 | P04 | `crates/harness/codex`, `tests/codex` | First full official CLI and T3 compatibility case |
| P06 | P04 | `crates/harness/claude`, `tests/claude` | Claude Code terminal and SDK |
| P07 | P04 | `crates/harness/antigravity`, `tests/antigravity` | Manual selection and quota |
| P08 | P04 | `crates/harness/grok`, `tests/grok` | Grok Build |
| P09 | P04 | `crates/harness/opencode`, `tests/opencode` | OpenCode Go |
| P10 | P04 | `crates/harness/gemini`, `tests/gemini` | Gemini |
| P11 | P04 | `crates/harness/copilot`, `tests/copilot` | GitHub Copilot |
| P12 | P04 | `crates/web`, `tests/web` | Dashboard, settings, login, and compact panel |
| P13 | P03, P12 | `crates/usage`, usage and insights views | History, costs, and forecasts |
| P14 | P12 | `crates/linux`, load and power views | Load, keep awake, and alerts |
| P15 | P05, P06, P07 | `tests/continuity`, native transitions in relevant adapters | Live switching and refusal behavior |
| P16 | P04, P12 | `crates/remote`, phone and sharing views, `tests/peers` | Sharing, phone, and hub compatibility |
| P17 | P06, P12 | `crates/desktop`, Desktop view, `tests/desktop` | Desktop feasibility and supported controls |
| P18 | P04, P12 | `packaging`, `crates/lifecycle`, `tests/lifecycle` | Install, updates, rollback, and hand-back |
| P19 | P01 through P18 | `docs/parity.md`, sanitized acceptance records | Per-capability verdict and release decision |

P02 and P03 can branch independently after P01. P05 through P12 can proceed independently on P04. Start with P05 to find shared problems early. P13, P14, P16, P17, and P18 can use fixtures until live dependencies are available. Add a P15 case for each later adapter that supports a running handoff. Coordinate overlapping changes through the owner of the affected type.

The first estimate is 19 review units, including seven provider investigations. Budget one engineering day per provider for the initial feasibility attempt, then reassess from evidence. This is a proposed investigation budget, not an implementation estimate or permission to spend money.

## Common verification contract

Use the [development boundary](../AGENTS.md) at every step. Test code may start an authorized, supported official CLI. Test code may never originate a provider request, hold provider credentials, or replay a captured exchange. Public CI gets synthetic cases only. Isolate untrusted code and browser work. Keep live proof private.

Apply this checklist to each unit below. A test on an inert process certifies only the property it exercises.

- [ ] Start at the listed dependencies. Record base and candidate revisions, versions, distribution, client mode, account class without identity, and allowed data source.
- [ ] Change the listed responsibility and its tests. Update the linked commands, documentation, agent skill, and view contract where they expose that change.
- [ ] Run the offline case, its negative control, and the live case on the actual interface. Exercise interruption, delay, and repetition where applicable. Record expected and observed behavior, including failed attempts.
- [ ] Measure the listed cost on the base first and the candidate second. Compare against direct native execution for new launch paths. Use identical fixtures, alternate runs, and record variance and failures. Avoid live provider calls for timing. No baseline means the cost check remains open.
- [ ] Require independent review against the exact head and current base. Require owner review of changed interactions before landing. P01 is infrastructure. P02 through P18 can affect interactions. P19 requires an explicit release decision. Preserve CI and all existing protections.

The numeric regression limits below are proposed engineering budgets. For time comparisons, use the median of five alternating batches of 30 operations. Record slower outliers and errors separately. A failure, lost action, extra provider request, or different protocol byte fails regardless of speed.

## P01 to P04 · establish the comparison

### P01 · Evidence first

- [ ] Freeze the [inventory](research.md#reproduce-the-inventory), help and option contracts, and source-based UI references. Build a no-network Linux fixture for pipes, PTYs, early EOF, binary arguments, and repeated events. Require Cargo formatting, lint, and test checks before product work.
- [ ] Run an inert executable directly. Verify the comparator catches a changed byte, extra stderr, altered exit, and a dropped signal. Establish the direct official baseline only in an authorized private environment.
- [ ] Compare fixture executions to the direct script. Fail if one intended invocation becomes two or any network request occurs.

### P02 · One executable path per CLI

- [ ] Implement name dispatch, explicit absolute target, self-reference rejection, and Unix process replacement. Run through a shell, pipes, a PTY, and T3 Code's process discovery in isolation.
- [ ] Compare direct and shim behavior for binary output, terminal resize, interrupts, working directory, child cleanup, a missing binary, and a bad link. Stop on a mismatch. Preserve configured callers without any extra flag.
- [ ] Measure additional launch-to-first-byte time with an inert target. Investigate and fail above 10 ms median added latency.

### P03 · Account choices and observations

- [ ] Encode [F01 to F07](parity.md#account-management-and-switching) as pure event decisions over a controlled clock. Use one transaction for selection and revision. Reject old observations and conflicting writes.
- [ ] Run two readers while alternating profiles. Kill the writer before and after commit, repeat a manual pick, and deliver an earlier refresh last. Observe only a coherent old or new binding. No stale switch or duplicate action.
- [ ] Compare read time against a committed single-row read. Fail above 5 ms median additional latency or one mixed revision in 1,000 alternating reads.

### P04 · One management path

- [ ] Serve typed local operations, login protections, CLI output, filtered change events, and the agent skill. Preserve management exit codes and confirmations. Keep provider actions unavailable until independently proven.
- [ ] Use the real `switcher` command with two synthetic profiles. Change selection, reopen state, stop the service, and verify an eligible local selection still launches. Test missing and corrupt bindings and a delayed write. Reject secret-taking operations before any prompt.
- [ ] Compare idle and watching states. Fail if one user command produces more than one mutation or an idle service starts a provider client without an enabled feature.

## P05 to P11 · one provider per change

Apply this checklist separately to each row. See the [provider assessment](providers.md) for missing fields and disqualifying results.

- [ ] Test explicit caller configuration, default installation, conflicting selection, unavailable native support, stale data, and an unknown CLI version against fixtures.
- [ ] Record direct results on the authorized official CLI, then change only the executable path in the same client. Compare two disposable official profiles where supported. Verify native sign-in, profile A, profile B, two simultaneous clients, a resumed session, and cancellation.
- [ ] Test the row-specific case below. Verify each supported capability independently. Preserve original errors. A failure to verify the identity keeps selection open even if the command exits successfully.
- [ ] Repeat P02's launch budget per executable with inert fixtures. Fail on any extra launch for help or version, any management work inserted into a caller session, or any unrequested provider action.

| Unit | Native case and success condition |
| --- | --- |
| P05 | T3 Code starts `codex app-server` through its custom path. A fresh process uses the selected profile. Existing chats, config, history, skills, approvals, and usage buckets remain correct. Verify a missing reset list independently from a known empty one. |
| P06 | Test `claude` in terminal, print, and SDK modes. Verify selected identity, session list, resume, existing status line, and optional windows. Disabling automatic switching preserves manual picks. |
| P07 | T3 discovery, `agy usage --json` and ACP preserve caller flags and profile state. Missing windows stay unknown. A limit never causes an automatic account change. |
| P08 | Test an authorized Grok Build plan through its native CLI. Verify period, credit usage, streaming, and interrupted sessions. No separate Switcher session transport. |
| P09 | Confirm native enrollment selects an actual Go subscription. Show only reported session, weekly and monthly data. Test a different OpenCode product as the negative case. |
| P10 | Check the [Gemini eligibility notice](providers.md#confirm-entitlement-before-testing-gemini) first. Record the consumer cutoff without attempting a sign-in. For eligible accounts, check project and quota groups. A switch cannot change an active Antigravity profile. A missing group remains unknown. |
| P11 | Exercise Copilot's own account choices with concurrent sessions. Verify account-level meters independently of session spend. Do not silently use a different billing source. |

## P12 to P19 · complete product workflows

### P12 · Web UI

- [ ] Rebuild the [four main tabs and compact panel](parity.md#interfaces-and-system-behavior). Include login, settings, appearance, agent tools, controls, and pending or failed actions. Use the same backend as the CLI.
- [ ] Compare matched viewports with upstream. Test keyboard and touch, narrow widths, two windows, dark mode, custom themes, slow responses and repeated clicks. Require no lost action, stale overwrite, or credential field.
- [ ] Measure commit to visible selection. Fail if a healthy local change exceeds one second in the median or a hidden tab continues long polling.

### P13 · Usage and Insights

- [ ] Import only approved usage fields. Store provenance and deduplicate by source and record. Compare fixture pricing, optional credits, activity, forecast, and per-device totals with independently calculated values.
- [ ] Import the same records twice. Rotate the source, restart mid-import, and view totals in the CLI and dashboard. Confirm no prompt storage, loss, or duplicate charge.
- [ ] Measure records reprocessed on an unchanged second scan. Fail on any duplicate ledger entry or any previously committed record added twice.

### P14 · Linux controls

- [ ] Exercise CPU, memory, GPU availability, per-app visibility, fleet layout, reset notifications, inhibitors, and battery thresholds. Stub the clock and system information first.
- [ ] Verify on an isolated Linux session with an actual supported power manager. Test denied permissions and absent hardware. Cancel and restart a timed hold. No changes to the development host.
- [ ] Measure app-detail polls while a load view is open and closed. Fail on any new detail poll after the last viewer closes and pending work settles.

### P15 · Live continuity and spending

- [ ] First establish an official native transition for each client. Test a controlled refusal, unrelated throttle, incomplete stream, pending approval, background command, inactive account, and no eligible account. No independent resend.
- [ ] Demonstrate two simultaneous T3 chats and cancellation without duplicating effects. Compare selected and actual identities on the next turn. Keep handoff open if a restart or protocol rewrite is required. Test duplicate reset attempts and delayed acknowledgments offline. Require separate authorization before any actual redemption.
- [ ] Count duplicate tool calls, lost messages, hidden errors and extra logical redemptions. Any count above zero fails. A failed feasibility test produces a documented gap.

### P16 · Sharing and phone

- [ ] Separate paired management, execution on the correct machine, local fallback, and hub reporting. Preserve the phone allowlist and revoke access independently. Do not substitute remote execution for a local working directory without evidence.
- [ ] Exercise a host, client and paired phone privately. Disconnect during selection, reconnect twice, revoke the phone and issue a delayed command. Verify local work, authority and revocation. Test hub summaries without a general API-call relay.
- [ ] Compare steady-state peer work before and after revocation. Fail if one revoked command is applied or any unrequested provider check is added.

### P17 · Claude Desktop

- [ ] Establish supported Linux client controls for connection, per-conversation selection, restart and index visibility. Preserve current settings on cancellation. Stop any subtask that needs request substitution.
- [ ] Compare two live conversations only if a supported route exists. Require independent native evidence of the intended account for each. Check the original session remains resumable. Record an explicit gap if the client exposes no compliant control.
- [ ] Fail on one unrequested restart, replay, duplicated session, or changed provider byte.

### P18 · Installation and recovery

- [ ] Package Linux x86-64 and ARM64, autostart, skill ownership, signed update checks, and reversible shim setup. Keep distribution and signing separate from the upstream projects.
- [ ] In a clean environment install, change one managed file externally, interrupt an update, restart, and hand back twice. Verify the original CLI still works, user edits survive, inactive hooks stop, and no official credentials change hands.
- [ ] Compare the pre-install and post-hand-back filesystem manifest of owned paths. Fail on any unexpected leftover executable, active service, or overwritten user file.

### P19 · Decide readiness

- [ ] Re-run the inventory and compare every [F01 through F21](parity.md) row with direct evidence. Track versions, provider, client mode, Linux architecture, outcome, and remaining gaps. Publish only sanitized evidence.
- [ ] Walk the complete onboarding, selection, quota, refusal, cancellation, update, and hand-back story with an unchanged client. Repeat each provider-specific claim on an authorized supported version.
- [ ] Recheck timing and work budgets against recorded baselines. Missing proof is inconclusive. Require zero unapproved differences for a full-parity claim. Preserve protections, independent review, and explicit release authorization.

## Decisions reserved for the product owner

First test all official alternatives. If the evidence rules out a required outcome, present the exact user-visible difference and affected providers. Only the owner can accept a scope change such as next-launch-only switching, unavailable Desktop controls, or management-only sharing. No experiment or scope decision silently relaxes the provider rules.
