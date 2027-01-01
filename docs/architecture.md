# Proposed Rust architecture

Let the official CLI run as the process the application started. Put account selection in a separate Rust service. The service commits a decision before launch. The launcher can then replace itself with the official executable without an open control connection or access to the caller's streams.

This proposal covers the launch boundary. [Live switching](#switching-a-running-session) remains a product requirement and a separate feasibility question.

## Two entry points

1. **Management.** The `switcher` command, web UI, compact panel, agent skill, and restricted phone view use the same local management operations. The user service owns selection, settings, and derived local facts. The browser owns appearance preferences. Remote management and phone access remain explicit opt-ins.
2. **Execution.** Each application points to an absolute, provider-specific binary path such as `~/.local/lib/switcher/bin/codex`. The entry basename identifies the harness. A single Rust executable can implement multiple entry points. Preserve the client-facing name even if a link resolves to a common executable. Test hard links or separate launch files if a client canonicalizes links.

A single generic `switcher` path cannot tell which official program a caller meant by `--version`. Separate names avoid a new argument, protocol detection, or caller integration. Leave system-wide `PATH` and official installations alone.

## State ownership

| Owner | Owns | Cannot do |
| --- | --- | --- |
| Official harness | Sign-in, secrets, refresh, request generation, account-specific session state, and native retry policy | Delegate credential use to Switcher |
| User service | Nonsecret profile handles, explicit user picks, provider settings, bounds, observations, revisions, host and phone permissions | Store credential material, build provider requests, or claim a running identity based on a selection |
| Launcher | One validated read of the executable and profile selection for this invocation | Mutate selection, edit another process, parse client traffic, wait on a provider, or retry a launch on another identity |
| Browser | Rendering, theme, view preferences, and pending user intent | Accept provider secrets, choose arbitrary executables, or obtain broader rights via the phone view |
| Observation adapter | A typed result from an approved local source, with provenance and time | Retain arbitrary payloads, prompt bodies, or raw transcripts |

Proposed storage uses one private per-user SQLite database with one service writer. The launcher opens only a short read-only transaction, reads a coherent selection and capability revision, then closes it. Keep service authentication secrets outside the launcher database. A read-only connection does not isolate a malicious process running as the same Linux user. Test file permissions and document the host trust boundary.

## Module sketch

These are signatures for review. The type names describe responsibilities, not a released API.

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
- `state` owns schema versions, transactions, and commit conflicts. Readers never assemble a launch by joining facts from different revisions. A profile ID is never reused. Enrollment changes create a new binding.
- `harness` maps a client and supported version to an approved native selector or status operation. A `VerifiedProfile` requires evidence for that version and client mode. It cannot contain arbitrary environment pairs, commands, headers, or authentication values.
- `launch` resolves the basename, validates the configured absolute executable, detects self-reference by file identity, and calls Unix `exec`. Avoid path lookup loops and aliases to the launcher. Keep non-UTF-8 arguments intact. No shell, banner, argument parsing by the management CLI, or inserted prompt.
- `control` accepts typed commands, handles confirmations, serializes writes, and emits filtered state. The CLI, web UI, and restricted remote adapters use the same operations. A remote client cannot select executable paths or request a general provider call.
- `observe` accepts the minimum fields from official outputs or hooks. A separate management invocation can ask an official CLI for a documented status operation. It must not write into the application's open protocol. Deduplicate observations by profile, source, and generation.
- `web` serves the dashboard, compact view, login, and phone experience. Build interactive view logic in Rust, with web assets and browser bindings as needed. Choose the rendering approach after comparing one accessible account card against the upstream reference.

## Launch and update rules

1. Preconfigure the real official executable outside the shim directory. Preserve caller arguments, original working directory, terminal, descriptors, and environment except a proven nonsecret selector. Resolve `argv[0]` as in a direct invocation of that executable. Treat scripts and symlinks as test cases.
2. Read one stable selection. An explicitly unmanaged profile can launch natively. Missing, revoked, ambiguous, or corrupt managed state must never fall back silently to the default account. Return a bounded local startup error before an official process starts. Do not write to protocol stdout.
3. Preserve a caller's explicit profile choice. If it conflicts with managed selection, never overwrite it or report a managed success. Resolve only where a documented mapping proves equivalence. Treat irreconcilable modes as compatibility gaps. Do not inspect credentials to resolve ambiguity.
4. Version, help, discovery, and compatible update operations must preserve the original behavior without spending usage or selecting another account. Verify their exact invocation per client. After a binary change, recheck capabilities before relying on version-specific behavior.
5. The service commits a manual pick against the expected revision. A concurrent reader sees the previous or new revision. Record the revision at observation start. A late observation cannot undo a later manual selection, resurrect a removed profile, or spend a credit twice.
6. A local launch already resolved before a switch can finish under that revision. Stop future launches for inactive bindings. Do not interrupt existing work or delete official state. A live revocation guarantee, if required, needs native enforcement. Never rely on cached authority from a disconnected host.

## Switching a running session

A process retains its launch environment. An application can open more chats inside that same process. Show **Selected for next launch**, **Reported by harness**, and the observation time separately. The second value can be unknown.

A supported handoff must preserve chat identity, tool calls, working directory, permissions, background work, pending approvals, and the caller's original error and cancellation semantics. No response substitution, fabricated progress, automatic continuation text, or resubmission of an uncertain turn. An official harness may implement its own recovery. Switcher must never manufacture one.

| Client evidence | Consequence for the compatibility test |
| --- | --- |
| T3 [spawns the configured Codex binary with its environment](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/orchestration-v2/Adapters/CodexAdapter.ts#L2465-L2496) and [shares a server across threads](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/orchestration-v2/Adapters/CodexAdapter.ts#L2222-L2234). | Test a second thread before a new process. Prove what happens to other chats and pending actions. Preserve caller-supplied `CODEX_HOME`. |
| T3 [supplies the Claude executable to its SDK](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/orchestration-v2/Adapters/ClaudeAdapter.ts#L3322-L3335) and [resolves history against a home](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/orchestration-v2/Adapters/ClaudeAdapter.ts#L1741-L1754). | Compare session list, resume, approvals, cancellation, version detection, and the updater's proposed target. Never run a real updater as a probe. |
| T3 [passes ACP profile flags](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/provider/antigravityAuthSupport.ts#L820-L838), [checks version and ACP help](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/provider/AntigravityInstallation.ts#L856-L887), and [asks for quota](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/provider/antigravityUsageLimits.ts#L239-L267). | Preserve client arguments and output for discovery, usage, login, and ACP. Test shared and simultaneous clients. |

A binary path controls launches through that path only. If a client reads account files or performs independent network operations elsewhere, a shim cannot mediate those. Inventory those paths before an end-to-end test. Do not enable a workflow that makes non-harness provider requests in development.

## Observation and forwarding

The baseline has no provider relay. First try official nonsecret events, local summaries, or explicit management commands. Do not read requests or responses when any of those solves the feature. Filter observations at collection and report absent data explicitly.

If an essential fact remains unavailable, record the operation, source, exact fields, and rejected alternatives. A relay would have to preserve each complete ordered byte stream once in each direction, including framing, headers, body, errors, and streaming boundaries meaningful to the protocol. Never normalize, regenerate, inject, replay, or retry messages. Pass through backpressure and half-closes. On truncation, report failure and never synthesize a replacement. TCP packet boundaries are distinct from the ordered stream.

An [HTTP tunnel](https://www.rfc-editor.org/rfc/rfc9110.html#section-3.7) can carry unchanged bytes. With [TLS confidentiality](https://www.rfc-editor.org/rfc/rfc8446.html#section-1), a blind intermediary cannot inspect the plaintext. Decrypting and re-encrypting would change encrypted bytes. Neither parsing and reserializing HTTP nor comparing decoded JSON proves identity. A feature that needs unavailable plaintext stays open. Do not lower the guarantee to accommodate it.

Before considering any relay, compare arbitrary local byte streams at both ends in each direction. Include binary values, fragmentation, slow consumers, half-closes, interruption, empty input, and a one-byte mutation as a negative control. Use no captured provider material. This test remains unrun and would be necessary but insufficient for real traffic.

## Design comparison

Three independent sketches converged on one service writer and direct process replacement. The competing design put a Unix socket request on every start. Its smaller launcher would make a stopped service block existing local selections. A third option, a long-lived supervisor, could observe sessions but would have to preserve child signals and protocols. It still cannot transfer authentication or repeat a request.

| Candidate | Provider authority | Caller compatibility | Concurrent state | Coverage | Verification |
| --- | --- | --- | --- | --- | --- |
| A · read-only transaction | Explicit | Byte-safe arguments | Stable revision | Management and web controls | Strong interruption and delayed-event cases |
| B · snapshot with explicit caller choice | Explicit | Recognizes caller overrides but risks unmanaged fallback | Single writer | Separates selected and reported identity | Good probes for process and failure behavior |
| C · capability-checked snapshot | Explicit | Rejects an unverified selector | Rejects stale writes and retired IDs | Keeps unsupported actions visible | Needs a test for caller overrides |

Use C as the base. Take A's read-only transaction and B's distinction between selection and observed identity. Reject switching a managed caller silently to an unmanaged identity. The configured comparison pool contained no different-vendor judge. This is a design recommendation based on the three sketches, pinned sources, and [offline experiments](experiments.md). No sketch establishes working provider support.
