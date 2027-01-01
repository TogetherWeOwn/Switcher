# Proposed Rust architecture

The first prototype could commit a selection in a Rust service and replace the launcher with the official executable using Unix `exec`. This gives the harness the caller's streams directly. Compare that approach with a supervisor for sessions that need coordination after launch.

The [requirements](../AGENTS.md#project-requirements) apply to every design. The component split, storage, paths, error policies and tests below are proposals. [Live switching](#switching-a-running-session) remains in scope even if the first prototype handles only new processes.

## Two entry points

1. **Management.** The `switcher` command, web UI, compact panel, agent skill, and restricted phone view use the same local management operations. The user service owns selection, settings, and derived local facts. The browser owns appearance preferences. Remote management and phone access remain explicit opt-ins.
2. **Execution.** Each application points to an absolute, provider-specific binary path such as `~/.local/lib/switcher/bin/codex`. The entry basename identifies the harness. A single Rust executable can implement multiple entry points. Preserve the client-facing name even if a link resolves to a common executable. Test hard links or separate launch files if a client canonicalizes links.

A shared path invoked with only `--version` may lack the context needed to identify the intended program. Separate names are one solution that avoids a new caller argument. Check configured paths, links, discovery via `PATH` and upstream setup and undo behavior.

## Proposed responsibilities

| Component | Role in this design | Question to test |
| --- | --- | --- |
| Official harness | Originate all provider requests and perform all provider authentication, including refresh. | Which account is actually active for each operation and session? |
| User service | Manage enrollment, selection, settings, observations, revisions, host and phone permissions. | Which authorized account operations need local credential handling for import, switching or hand-back? |
| Launcher or supervisor | Connect the caller to the intended official binary and coordinate switching. | Can a running session switch without losing work or breaking the caller's protocol? |
| Browser | Present the original web, menu and tray workflows, including account entry. | Can local, paired and phone clients each perform their upstream actions with their original permissions? |
| Observation adapter | Gather facts for the requested feature with source and time. | Can local data answer the question without reading requests or responses? |

A private per-user SQLite database with one writer could let a launcher read a coherent selection and capability revision in a short transaction. Prefer profile references when sufficient. Compare storage options for workflows that need more, including authorized imports and hand-back. Consider exposure, concurrent changes, recovery, permissions and the limits of isolation within the same Linux user account. Keep service authentication separate from provider authentication.

## Module sketch

These signatures illustrate the launch experiment. They leave enrollment, credential management, observation sources and live coordination open.

```rust
enum Provider { Claude, Codex, Antigravity, Grok, OpenCodeGo, Gemini, Copilot }
struct ProfileId(u128);
struct Revision(u64);
struct Selection { profile: ProfileId, revision: Revision }
enum Binding { Native, Managed(VerifiedProfile) }
enum Observation<T> { Unknown, Current(T, ObservedAt), Stale(T, ObservedAt) }
enum Change { Keep, Select(ProfileId, Reason), AwaitEvidence(MissingFact) }
struct Launch { program: OfficialBinary, binding: Binding }

fn decide(state: &ProviderState, event: Event, now: Timestamp) -> Change;
fn commit(expected: Revision, change: Change) -> Result<Revision, Conflict>;
fn resolve(name: HarnessName, snapshot: Snapshot, caller: CallerOverrides)
    -> Result<Launch, LaunchError>;
fn replace(launch: Launch, args: impl Iterator<Item = OsString>) -> io::Error;
```

- `domain` owns typed provider IDs, capabilities, quota semantics, clock inputs, and the pure decision function. Separate a provider from its clients, such as Claude Code and Desktop. Check profile ownership at enrollment and resolution.
- `state` could use transactions and unique profile IDs to avoid mixing revisions or treating a late result as belonging to a newly added account.
- `harness` maps a client and version to account operations and status sources. `VerifiedProfile` describes one candidate selector. Compare profile selection with upstream local account management, including the case where changing the entire profile would hide history.
- `launch` resolves the basename, checks for self-reference by file identity and calls Unix `exec` in this variant. Test non-UTF-8 arguments, scripts, aliases and protocol output. A supervisor needs equivalent caller behavior.
- `control` handles management operations and confirmations. Preserve upstream local, paired and phone permissions. A management action can ask an official harness to perform work. Switcher cannot build a provider call on the caller's behalf.
- `observe` can combine local state, CLI reports, events or hooks. Compare separate management invocations with coordinated observations during an active session. Check whether observations disturb the caller, duplicate events or become stale. Apply the [traffic rule](#observation-and-forwarding) per feature.
- `web` serves the dashboard, compact view, login, and phone experience. Build interactive view logic in Rust, with web assets and browser bindings as needed. Choose the rendering approach after comparing one accessible account card against the upstream reference.

## Launch and update experiments

1. Compare a configured executable with direct invocation. Check arguments, working directory, terminal, descriptors, environment and `argv[0]`. Include scripts, symlinks, client overrides and the changes needed to select an account.
2. Distinguish an unusable active account from corrupt launcher configuration. Reproduce [upstream fallback](parity.md#selection-cases-that-must-stay-distinct) for the first case. Compare safe recovery and a clear startup error for the second. Exercise both managed and ordinary launches.
3. Test conflicts between explicit caller settings and Switcher selection. Compare the direct CLI and upstream behavior. Determine how to preserve the caller's working context while applying the intended account. Record ambiguous cases instead of assuming one side always wins.
4. Exercise version, help, discovery and update paths as the client uses them. Check for unexpected prompts, spending or account changes and recheck version-sensitive behavior after an update.
5. Try committing a manual pick against the expected revision. Test two readers and a late observation. Check for mixed selections, a removed account reappearing, or a duplicate reset.
6. Test an in-progress launch, account deactivation, removal and host disconnection. Compare completion, cancellation, local fallback and revocation with the corresponding upstream behavior.

## Switching a running session

Changing a selection for a new launch does not by itself change a running harness. An application can open more chats inside that same process. Track the selected account separately from evidence of the account in use, including when and how it was observed. Compare any proposed UI changes against the upstream views.

Compare a native account change, session resume and transparent supervision or process replacement. Check chat identity, tool calls, working directory, permissions, background work, approvals, errors and cancellation. A restart that loses caller state fails compatibility. A transparent restart is a candidate. Switcher can coordinate recovery, but each new provider request, including a retry, must originate in the official harness. A proxy cannot resend the earlier request on its own. Test interruption and ambiguous completion for duplicated actions.

| Client evidence | Consequence for the compatibility test |
| --- | --- |
| T3 [spawns the configured Codex binary with its environment](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/orchestration-v2/Adapters/CodexAdapter.ts#L2465-L2496) and [shares a server across threads](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/orchestration-v2/Adapters/CodexAdapter.ts#L2222-L2234). | Test a second thread before a new process. Prove what happens to other chats and pending actions. Test a caller-supplied `CODEX_HOME` and its effect on selection and history. |
| T3 [supplies the Claude executable to its SDK](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/orchestration-v2/Adapters/ClaudeAdapter.ts#L3322-L3335) and [resolves history against a home](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/orchestration-v2/Adapters/ClaudeAdapter.ts#L1741-L1754). | Compare session list, resume, approvals, cancellation, version detection, and the updater's proposed target. Exercise actual updates in an authorized disposable installation. |
| T3 [passes ACP profile flags](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/provider/antigravityAuthSupport.ts#L820-L838), [checks version and ACP help](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/provider/AntigravityInstallation.ts#L856-L887), and [asks for quota](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/provider/antigravityUsageLimits.ts#L239-L267). | Compare client-visible behavior for discovery, usage, login, and ACP. Test shared and simultaneous clients. |

A binary path controls launches through that path. Identify any independent client operations when testing compatibility. A client reading local files may need coordination beyond process launch. Any workflow under test must still route all provider requests through the supported official harness as their originator.

## Observation and forwarding

For each feature, use a solution that avoids reading provider requests and responses whenever one exists. Consider local state, reports, events, hooks and harness control interfaces. A missing documented status command leaves other options open.

If a feature needs information from the traffic, Switcher may proxy and read the necessary data. Forward the exact request bytes from the official harness and the exact response bytes from the provider, including headers, body, framing and streamed content. Compare both directions. Rewriting authentication, changing a byte, independently replaying traffic or fabricating a response fails the contract. Test errors, truncation, slow readers and cancellation.

An [HTTP tunnel](https://www.rfc-editor.org/rfc/rfc9110.html#section-3.7) can carry unchanged bytes. With [TLS confidentiality](https://www.rfc-editor.org/rfc/rfc8446.html#section-1), a blind intermediary cannot inspect the plaintext. Decrypting and re-encrypting would change encrypted bytes. The requirement specifies byte-identical requests and responses. It does not choose a TLS architecture or define equality in terms of packets. For a concrete design, identify the exact bytes at both endpoints and explain how equality can be verified. If the design depends on a disputed boundary, leave that question open. Equal decoded JSON alone is insufficient.

A proposed offline test compares synthetic byte streams at both ends, including binary data, fragmentation, slow consumers, half-closes, interruption, empty input and a one-byte mutation in each direction. It has not run. Passing it would establish only the tested transport properties.

## Design comparison

Three independent sketches favored one service writer and direct process replacement. A Unix socket request on every start could simplify the launcher but couple launches to service availability. A long-lived supervisor could coordinate sessions at the cost of more signal and protocol handling. None of these choices determines credential storage or relaxes the provider rules.

| Candidate | Provider authority | Caller compatibility | Concurrent state | Coverage | Verification |
| --- | --- | --- | --- | --- | --- |
| A · read-only transaction | Explicit | Byte-safe arguments | Stable revision | Management and web controls | Strong interruption and delayed-event cases |
| B · snapshot with explicit caller choice | Explicit | Recognizes caller overrides but risks unmanaged fallback | Single writer | Separates selected and reported identity | Good probes for process and failure behavior |
| C · capability-checked snapshot | Explicit | Rejects an unverified selector | Rejects stale writes and retired IDs | Keeps unsupported actions visible | Needs a test for caller overrides |

The initial recommendation combines C's capability checks, A's read-only transaction and B's distinction between selection and observed identity. Revisit these choices against upstream fallback, account workflows and long-lived clients. The [offline experiments](experiments.md) establish limited process and state behavior. No sketch establishes working provider support.
