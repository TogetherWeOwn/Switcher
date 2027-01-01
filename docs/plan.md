# Implementation plan

Recreate the upstream workflows in Rust on Linux, put all graphical controls on the web and support transparent switching through the official harnesses. A useful first demonstration would change Codex accounts through an unchanged client. Compare a new process with a second chat on a running server.

**Offline integration stage.** The [project requirements](../AGENTS.md#project-requirements) and [upstream behavior](parity.md) define the target. P01 through P19 propose a way to organize the work. File paths, sequencing, experiments and measures can change as we learn. They do not prescribe a PR count or add approval gates. No unit has passed product acceptance. See the [scope audit](scope.md), [decision log](decisions.tsv) and [offline experiments](experiments.md).

## Order and scope

Use the unmodified client with the official executable as the comparison for the shim. Compare management features, settings and UI against the pinned Switcher reference. For each experiment, identify what the result would establish and which alternatives remain if it fails.

| Unit | Suggested starting point | Candidate files | Result |
| --- | --- | --- | --- |
| P01 | Planning baseline | `Cargo.toml`, `tests/fixtures`, `tests/contract`, CI | Offline comparison and evidence collection |
| P02 | P01 | `crates/launch`, `tests/process` | Transparent native launch |
| P03 | P01 | `crates/domain`, `crates/state`, `tests/policy` | Account state, selection, fallback and switching policy |
| P04 | P02, P03 | `crates/control`, `crates/switcher`, `skill` | Account workflows, user service, management CLI and agent skill |
| P05 | P04 | `crates/harness/codex`, `tests/codex` | First full official CLI and T3 compatibility case |
| P06 | P04 | [Claude adapter](../crates/switcher-harness-claude) | Terminal, print and SDK tested with a synthetic CLI |
| P07 | P04 | [Antigravity adapter](../crates/switcher-harness-antigravity) | Local quota and manual profile selection tested with a synthetic CLI |
| P08 | P04 | `crates/switcher-harness-providers/src/grok.rs` | Grok Build |
| P09 | P04 | `crates/switcher-harness-providers/src/opencode.rs` | OpenCode Go |
| P10 | P04 | `crates/switcher-harness-providers/src/gemini.rs` | Gemini |
| P11 | P04 | `crates/switcher-harness-providers/src/copilot.rs` | GitHub Copilot |
| P12 | P04 | `crates/web`, `tests/web` | Dashboard, settings, login, and compact panel |
| P13 | P03, P12 | `crates/usage`, usage and insights views | History, costs, and forecasts |
| P14 | P12 | `crates/linux`, load and power views | Load, keep awake, and alerts |
| P15 | P03 and relevant adapters | `tests/continuity`, affected adapters | Live switching, failover, resets and recovery |
| P16 | P04, P12 | `crates/remote`, phone and sharing views, `tests/peers` | Sharing, phone, and hub compatibility |
| P17 | P06, P12 | `crates/desktop`, Desktop view, `tests/desktop` | Desktop routing, switching and session sync |
| P18 | P04, P12 | `packaging`, `crates/lifecycle`, `tests/lifecycle` | Install, updates, rollback, and hand-back |
| P19 | P01 through P18 | `docs/parity.md`, sanitized acceptance records | Per-capability verdict and release decision |

P02 and P03 could proceed in parallel. Provider investigations, UI work and early tests of running sessions can start with the interfaces or fixtures they need. The first proposed end-to-end case is P05 because T3 Code can share a process across chats. Exercise P15 wherever upstream switches or recovers during work.

A gap in a candidate solution leaves the corresponding workflow open. For example, if an official status command lacks a quota field, investigate other sources under the [observation rules](architecture.md#observation-and-forwarding). The missing field does not remove quota support from the target.

## Verification approach

The [provider rules](../AGENTS.md#provider-access-throughout-development-and-operation) apply to every experiment. A test can exercise account management or drive an authorized official harness. Only the supported official harness can originate provider requests and use provider authentication to communicate with a provider. The byte and inspection rules apply during development too.

Choose tests that answer the question at hand. Offline fixtures, isolated reference tests, real clients and authorized live checks provide different kinds of evidence. A launch fixture can establish process behavior while leaving account identity unknown.

- [ ] Record relevant versions, environment, client mode, account class without identity and source of evidence.
- [ ] Compare affected actions across the command line, agent skill, dashboard, phone and sharing views as applicable.
- [ ] Exercise success, failure, interruption, delay and repetition where relevant. Include controls that expose an incorrect result. Record verification gaps.
- [ ] Measure latency, work and side effects against an appropriate baseline. Investigate regressions against observed user impact. Benchmark cutoffs and sample sizes remain open. Preserve upstream product timers and thresholds.
- [ ] Follow applicable isolation, authorization, privacy, CI, independent review and release protections. Keep secrets, private proof and unresolved security findings off public runners and out of public commits.

Check provider traffic fidelity separately from CLI compatibility. For any relay, compare both directions byte-for-byte. Preserve the requirement to avoid reading traffic whenever a feature can work without it. Compare the caller's behavior with a direct launch, including exact bytes wherever its protocol depends on them. Account for legitimate differences such as timestamps, selected account and session identifiers.

## P01 to P04 · establish the comparison

### P01 · Evidence first

- [x] Build an offline Linux fixture for pipes, PTYs, early EOF, binary arguments and repeated invocations. Set up Cargo formatting, lint and test checks.
- [x] Compare direct execution with Unix process replacement. Verify the comparator catches a changed byte, extra stderr, altered exit and a dropped signal. Compare both relay directions over loopback TCP.
- [x] Compare fixture executions to the [direct script](experiments.md#reproduce-the-launch-comparison). Check that the fixture itself runs once per case and stays offline. A wrapper with additional internal processes needs a separate compatibility comparison.
- [x] Reproduce the [recorded inventory](research.md#reproduce-the-inventory) against the pinned source during P19.
- [ ] Verify remaining [UI references and CLI option contracts](parity.md#cli-and-web-details-to-retain) against the pinned source. Observations from real clients require an authorized environment.

On Linux x86-64 with Rust 1.100.1, the documented process script reproduced the direct, exec and spawn-and-wait outcomes in all five rounds. A syscall trace recorded four direct fixture executions across four cases, with zero fixture socket calls. The relay suite made 12 TCP connections to loopback. These results cover the synthetic process and transport contract.

### P02 · One executable path per CLI

- [x] Verify name dispatch, explicit absolute targets, PATH discovery and Unix process replacement with the [offline launcher tests](../crates/switcher-launch/tests/launch.rs). Compare direct execution and each shim route (explicit target, symlink, hardlink) on binary pipes, early EOF, PTY EOF and SIGTERM.
- [x] Check byte-preserving arguments and output, caller environment and working directory, explicit overrides, a shell script and repeated process and descriptor cleanup. Reject self-reference, missing files, dangling links and invalid targets.
- [ ] Compare terminal resizing and interactive interrupts with direct execution.
- [ ] Exercise T3 Code's live process discovery in isolation and verify that changing only the binary path preserves client behavior. Compare with supervision for persistent clients.
- [ ] Measure launch-to-first-byte overhead and variation with an inert target. Investigate delays visible to callers.

### P03 · Account choices and observations

- [x] Test the local [selection cases](parity.md#selection-cases-that-must-stay-distinct) with explicit timestamps and local day boundaries in `switcher-domain`. Test fallback from an unusable selection separately from a corrupt database.
- [x] Commit exhaustion, selection and revision atomically in `switcher-state`. Exercise rollback, restart, stale writes, duplicate manual picks and late observations after selection, removal and re-enrollment. Four readers checked 2,000 snapshots during 200 alternating picks.
- [x] Compare read time against a committed single-row read. Vary concurrency, account count and storage conditions.
- [ ] Verify the remaining [F01 to F07](parity.md#account-management-and-switching) workflows with the relevant adapters, including enrollment, actual account identity, refresh and reset receipts. The offline cases use synthetic data.
- [x] Link SQLite hermetically via bundled `libsqlite3-sys` (`bundled` feature) so `switcher-state` builds and passes without system `libsqlite3-dev`.

On Linux x86-64 with Rust 1.100.1 and SQLite 3.45.1, a separate SQLite process changed the selection inside an open transaction. The Rust reader saw the prior selection during the update and after SIGKILL in all four combinations of ext4 or tmpfs and 2 or 256 accounts. This covers an interrupted transaction before commit. Power loss during commit remains untested.

A release-mode probe alternated a single-row identity and revision query with `SnapshotReader::read_selection` on warm connections. Across the same four configurations, median times for 2,000 reads per reader after 100 warmups were 6.0–6.1 µs for the query and 11.8–12.1 µs for the snapshot with one reader. With four readers the medians were 7.5–7.9 µs and 17.8–18.5 µs respectively. These measurements exclude connection setup and concurrent writes.

### P04 · One management path

- [x] Check [CLI dispatch and local management](../crates/switcher-cli/tests/management.rs) against all 38 inventory names. Exercise the 15 local commands, JSON, waiting login events, exit codes, confirmations and preservation of edited skills. P19 adds dispatch for the remaining 23 commands and seven utility entries. See the [subprocess suite](../crates/switcher-cli/tests/integration_e2e.rs) for the tested options.
- [x] Exercise both synthetic key inputs, login completion, cancellation, import, reauthentication, delayed completion after removal and invalid edits through the CLI and [management API](../crates/switcher-control/tests/api.rs). Verify loopback Host, same-origin and CSRF checks. Committed accounts, selection, settings and provider preferences survive restart. Login sessions end at shutdown.
- [x] Read a CLI selection with an independent SQLite reader. After shutdown, compare a `codex` symlink to the unified binary against the direct P01 fixture for pipes, early EOF, PTY EOF and cancellation.
- [x] Compare idle and polled local state. With a synthetic selection, one second idle followed by ten status reads spaced 100 ms apart left state unchanged. A Linux syscall trace of the service recorded one loopback listening socket, 14 accepts including setup and quit, and zero outbound connects or child launches.
- [ ] Compare the [real account workflows](parity.md#account-management-and-switching), native synchronization, actual harness identity, scheduled activity, browser UI and remaining command options against upstream under the provider rules.

### Loopback authentication and profiles

Run `cargo run --locked -p switcher-cli --bin switcher -- serve` or the built `switcher` without arguments. The single listener defaults to `127.0.0.1:8787`. Set `--addr` or `SWITCHER_ADDR` for another loopback address. `SWITCHER_STATE_DB` defaults to `$XDG_STATE_HOME/switcher/state.db` or `~/.local/state/switcher/state.db`.

- **CLI and API.** The CLI reads `<state_db>.token`, a regular file owned by the effective user with mode `0600`. API clients send its contents as `Authorization: Bearer <value>`. Use only the address of the trusted running service. Host checks include the port. Foreign Origin and cross-site or same-site Fetch Metadata are rejected. Originless writes require JSON without browser Fetch Metadata.
- **Browser.** Pages, static assets and the locked flag are public on loopback. Opening a page grants no access. On `/login` paste the file token into the masked local form. A same-origin JSON POST to `/api/auth/login` carries it once in the bearer header. The form clears the input. Only the returned random session bearer goes into tab-scoped sessionStorage. The browser sends that bearer on same-origin requests with redirects disabled. No token is embedded in an asset, URL or cookie. The service stores up to 32 host-bound session digests for eight hours. Logout revokes one, deleting `/api/auth/sessions` revokes all, and restart clears all. A new tab without session storage prompts again. Protect the file and unlocked browser profile. This is local access control, with no password or LAN listener.
- **Phone.** An administrator enables access and requests a pending device using `phone on` and `phone request`. Protect the returned device token. Approval, denial and revocation use the ID. Only approved device bearers may use the restricted `/phone/api/` path as devices. Even local administrators using that path get the exact method/path allowlist, exact account IDs and filtered state. Device tokens cannot authenticate to the general API or hub.
- **Launch.** Use `login import PROVIDER --profile /absolute/prepared/directory --native-id ID` with an authorized, already prepared harness profile, then `use ACCOUNT`. This binds a local directory without verifying its identity. Interactive login remains simulated. Only OpenCode Go supports real key storage. `add-key opencode` accepts stdin and writes a new private OpenCode profile using the official auth store. The key stays out of SQLite. Account removal preserves profile files, including this store. For committed `profile:<path>` or `harness:<provider>:<id>` bindings the named shim reads SQLite independently and applies the adapter environment. The latter resolves below `$SWITCHER_PROFILE_ROOT` or the database directory's `profiles` subdirectory. Missing or corrupt state and unusable bindings leave caller selection in effect. Resolution uses `SWITCHER_SHIM_TARGET` or PATH. Existing processes keep their environment.
- **Provider operations.** Set an absolute official executable path in the service environment using `SWITCHER_CODEX_BIN`, `SWITCHER_CLAUDE_BIN` or `SWITCHER_ANTIGRAVITY_BIN` for the supported probes. The Codex probe verifies native ID and rate limits on dedicated app-server pipes. Refresh before confirming a reset. An unknown receipt blocks further spending. The management hub accepts only the typed quota operation. Codex setup install and reselect enable profile selection in the shim, the default for an imported profile. Install the shim links with `switcher install`. Undo restores owned config edits and disables Codex profile selection. No model relay is available, so these setup actions never point Codex at the management listener.
- **Updates.** A locally staged Linux bundle uses `SWITCHER_UPDATE_DIR` containing `manifest.json`, detached raw `manifest.sig` and the `switcher` artifact. Set `SWITCHER_UPDATE_KEY` to an independently trusted 32-byte Ed25519 public key file. Both paths must be absolute. Check verifies the manifest, target and installation. Confirmed installation checks the artifact digest. Restart is manual. Headless file installation supports `--files-only`.

## P05 to P11 · provider investigations

Apply relevant checks to each row. See the [provider assessment](providers.md) for missing fields, vendor limitations and alternatives.

- [ ] Compare explicit caller configuration, default installation, conflicting selection, stale data and different CLI versions. Test alternatives if a candidate selector is absent.
- [ ] Compare direct use and a change of only the binary path in the same client. Exercise enrollment, import, A/B selection, concurrent clients, resumed work and cancellation. Compare native profiles with other account management options as appropriate.
- [ ] Test the row-specific case below. Record the evidence for each capability separately. A successful command alone cannot verify account identity.
- [ ] Compare startup, help and version behavior against the direct CLI. Trace unexpected work, prompts and side effects. Evaluate any extra process by its effect on the client and the provider rules.

| Unit | Proposed compatibility case |
| --- | --- |
| P05 | T3 Code starts `codex app-server` through its custom path. A fresh process uses the selected profile. Existing chats, config, history, skills, approvals, and usage buckets remain correct. Verify a missing reset list independently from a known empty one. Test the explicit [route check](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/docs/details.md#L460-L465) with the official harness originating the request. |
| P06 | [Offline Claude tests](../crates/switcher-harness-claude/tests/adapter.rs) cover A/B selection, terminal, print, SDK stream flags, history, resume, hooks, identity, native synchronization and quota policy. Live checks remain open below. |
| P07 | [Offline Antigravity tests](../crates/switcher-harness-antigravity/tests/adapter.rs) cover T3-style discovery, ACP, grouped quota, hook preservation, local mode and opt-in manual switching. Live checks remain open below. |
| P08 | Test an authorized Grok Build plan through its native CLI. Verify period, credit usage, streaming, and interrupted sessions. If a relay is needed, test exact forwarding in both directions. |
| P09 | Test both CLI and web key enrollment with OpenCode Go. Verify the harness uses the intended subscription. Check session, weekly and monthly meters. Use a different OpenCode product as the negative case. |
| P10 | Distinguish the [Gemini consumer cutoff](providers.md#confirm-entitlement-before-testing-gemini) from other eligibility and local tests. Check project, account and quota groups. Verify independence from Antigravity. Track missing data. |
| P11 | Exercise Copilot login import, device enrollment and account changes with concurrent sessions. Verify account-level meters independently of session spend. Check the billing source. |

### P05 · Codex adapter

Run `cargo test --locked -p switcher-harness-codex` for the [offline contract](../crates/switcher-harness-codex/tests/offline.rs). The fixture uses synthetic accounts and a mock executable. No live Codex or T3 Code run is recorded here.

- [x] Apply a SQLite selection through `switcher-launch` in the fixture. Compare all four P01 process cases. Share native session files, history, config, skills and approval rules across isolated homes. Report conflicting caller homes explicitly.
- [x] Keep the mock server on A with an approval pending while concurrent threads start after selection changes to B. Observe B on a fresh process and finish the approval on A.
- [x] Observe identity, plan, usage, quota updates and missing versus empty reset details over stdio. Journal a confirmed credit and caller-supplied key before consumption. Retry a lost receipt with that key and read the windows independently.
- [x] Exercise explicit config setup, reselect, legacy cleanup, rollback, external edits and file versus keyring hand-back eligibility. Setup writes the upstream loopback provider entry. The adapter does not implement its listener or transfer a login.
- [ ] Verify the installed official CLI and real T3 Code, including authentication storage, enrollment, session discovery and resume, approvals, cancellation and writes that replace shared files. The explicit probe reads account and rate limits through the harness. A live model route, supported reset RPC version, provider idempotency and authorized redemption remain unverified.

### P06 · Claude Code

- [x] Compare the standalone `switcher-claude` launcher with a synthetic `claude` in all four P01 cases. Exercise `-p`, SDK stream arguments, `auth status --json`, history listing and resume. `SWITCHER_CLAUDE_PROFILE` selects a prepared isolated directory. A conflicting caller `CLAUDE_CONFIG_DIR` produces an error. Setup copies settings once and links shared resources including projects, history and plugins. The optional `switcher-claude-statusline` filter saves only window data and passes the original bytes to the user's command.
- [x] Exercise local Linux file import, same-store A/B switching, refresh lock contention, private backup, failed commit rollback, and relogin while preserving settings and shared credentials. Each file replacement is atomic. The adapter holds locks across the pair and the local selection callback. Test missing and known windows, Fable exhaustion and the exact weekly reserve threshold with `auto_switch_claude` off.
- [ ] Run the official CLI and SDK with authorized accounts. Confirm identity independently of directory choice, actual hook availability per mode, Fable field names, concurrent refresh, crash recovery between file replacements, and continuity of real sessions. Persistent management bindings, scheduled observations and live switching remain unverified. These tests use no provider access.

### P07 · Antigravity

- [x] Compare the standalone `switcher-agy` launcher with a synthetic `agy` in all four P01 cases. Check `agy` and `antigravity` discovery, an unrelated name, version and ACP help, and caller profile flags. Exercise `login --status`, the [T3 usage envelope](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/provider/antigravityUsageLimits.ts#L39-L69), and the upstream quota map. The `antigravity-statusline` formatter distinguishes missing Gemini and Claude/GPT windows from zero. The settings helper preserves custom hooks and gates additional models on `antigravity_other_models`.
- [x] Exercise offer, dismissal, enable, sync, disable and opt-in polling. The adapter never chooses another account on exhaustion, reserve or end date. Setting both `SWITCHER_AGY_ACCOUNT` and `SWITCHER_AGY_HOME` explicitly requests a manual launch in a separately signed-in home. The shim checks the observed login before selecting that home. Explicit caller ACP directories take precedence. Safe local launches leave the environment's profile and session bus alone.
- [ ] Verify real T3 discovery, CLI versions, sign-in isolation, quota attribution, keyring behavior and app switching. The home selector is a hypothesis tested with mock binaries. Neither official CLI nor T3 ran in these tests. Both adapters are standalone and remain unwired to the management CLI and service.

### P08 · Grok Build adapter

The [provider suite](../crates/switcher-harness-providers/tests/providers.rs) runs with `cargo test --locked -p switcher-harness-providers`. P08–P11 use synthetic Linux executables and normalized local reports. Each adapter is exercised through a SQLite selection and all four P01 process cases. P19 checks the unified shim selectors. Native terminal report capture and live vendor verification remain open for all four providers.

- [x] Exercise `grok login --device-auth` and cancellation, isolated Grok and XDG directories, A/B selection, streaming and interrupted resume on the original profile. Decode credit and billing-period fields with missing resets. Verify the optional stream relay in both directions, including half-closes, over synthetic loopback traffic.
- [ ] Confirm Build entitlement, native auth storage, the installed CLI's `/usage` fields and streaming/resume behavior with an authorized account. Establish whether any traffic observation is needed. A live relay transport remains open if local evidence is insufficient.

### P09 · OpenCode Go adapter

- [x] Stage keys from CLI flag, stdin and web field inputs in the harness's local `opencode-go` auth binding. Verify the reported product and reject Zen even when the report includes Go meter labels. Normalize Go Session, Go Weekly and Go Monthly and exercise the exact weekly reserve threshold in domain policy.
- [ ] Connect the enrollment inputs to the management endpoints. Confirm the installed CLI uses the binding and obtain native product and quota evidence with an authorized Go subscription and a non-Go control.

### P10 · Gemini adapter

- [x] Track eligibility under the June 18, 2026 consumer cutoff for Individual, Google AI Pro and Google AI Ultra. Exercise an Enterprise profile separately and keep the Gemini binding independent of Antigravity. Decode the account, project and grouped `/stats model` observation, including missing group percentages and reset times.
- [ ] Confirm authorized Standard, Enterprise and API key eligibility separately, including the applicable vendor schedules. Verify local auth isolation and the installed CLI's account, project and quota output for each eligible path.

### P11 · GitHub Copilot adapter

- [x] Exercise device enrollment and local import and selection through `copilot login`, `/user list` and `/user switch`. Check the selected identity after the switch. Lease the store across exec to block overlapping managed processes on the same store while independent profiles run concurrently. Decode Chat, Completions and Premium Requests separately from session spend and BYOK.
- [ ] Verify how the installed CLI persists identities and last-used selection across processes and credential stores, including launches outside Switcher and existing caller overrides. Confirm the CLI's actual login, account picker, subscription and BYOK outputs on authorized accounts.

## P12 to P19 · complete product workflows

### P12 · Web UI

- [x] Embed the [four tabs, compact panel and login](../crates/switcher-web/assets/) in `switcher-web`. Run the [HTTP tests](../crates/switcher-web/tests/web.rs) against a loopback listener, the P04 service and a temporary database. These cover the pages, assets, response headers, origin and framing checks, synthetic enrollment, selection, account policies, provider preferences, settings, skill management and quit.
- [x] Exercise keyboard tab changes, repeated clicks, a delayed selection reply, two-window appearance preview, cancel and save, login, compact selection display, failed reset feedback, reconnect and [hidden-tab polling](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/docs/details.md#L430-L439) in headless Chrome. The [browser test](../crates/switcher-web/tests/browser/behavior.js) simulates visibility changes and disconnection. Run it separately with matching Chrome and ChromeDriver using `cargo test --locked -p switcher-web --test web -- --ignored`.
- [ ] Compare live browser viewports with upstream, including narrow layouts, touch, keyboard focus, reduced motion and themes. Measure time to visible selection and background activity with real visibility and connectivity changes.
- [x] Integrate the web listener with CLI startup, including browser login, power controls, autostart and update status.
- [ ] Compare actual provider enrollment, import, reauthentication, refresh and banked resets against upstream permissions and receipts. Check populated Usage, Insights and Load views against P13 and P14. Password enforcement remains open.

The dashboard example uses the same authenticated server as the binary. Follow the [loopback instructions](#loopback-authentication-and-profiles). Refresh reads local state. Import local usage logs explicitly from the Usage tab.

### P13 · Usage and Insights

- [x] Add `switcher-usage` for local Codex rollouts, Claude project logs and Grok session updates. Store usage metadata in a standalone SQLite archive. Commit deduplicated records and inode checkpoints together, resume appends from the saved offset, and skip unchanged files. Tests cover rotated and rewritten files, a restart between batches, incomplete lines and retained totals after deleting the originals.
- [x] Compare tokens, reported and estimated microdollar costs, and cache savings against independently calculated totals. A caller-supplied local LiteLLM snapshot provides model rates. Unknown prices and savings are explicit in the totals.
- [x] Add time ranges through all history, calendar and device breakdowns, streaks, activity and period comparisons. Store quota observations and switch, limit and reset events. Forecasts support one, seven and thirty days and one, three, six and twenty-four hour burn windows. The projection uses observed room and consumption without crediting a scheduled reset.
- [ ] Complete paired-device exchange for the archive and quota history. Compare with current live harness logs, refresh the pricing snapshot in the application, and verify upstream optional credits and Codex profile history.

### P14 · Linux controls

- [x] Add `switcher-linux` for host load, on-demand app breakdowns and fleet layouts. Deterministic fixtures cover CPU deltas, GPU availability, closed-view process reads, peer states and peak metrics. The Linux reader uses procfs and sysfs, with an optional NVIDIA tool fallback.
- [x] Add keep-awake holds with display and lid flags, battery cutoff and a persisted one-shot update handoff. Test cancel, expiry, restoration, denied or missing inputs, and inhibitor cleanup on drop and process termination. The real systemd command reached logind on the runner and returned `Failed to inhibit: Access denied`. Successful acquisition with real desktop permissions and hardware remains to be verified.
- [x] Add a reset alert scheduler with a persisted ledger, desktop notification backend, and bounded catch-up after suspend. Test delivery retries and deduplication. Alert evidence records the reported reset time.
- [ ] Connect desktop notification settings and paired-peer reports to the application. Check live desktop and GPU behavior and compare detail polling with multiple viewers.

### P15 · Live continuity and spending

Run `cargo test --locked -p switcher-continuity`. The [relay tests](../crates/switcher-continuity/tests/relay.rs) use synthetic TCP streams. The [recovery tests](../crates/switcher-continuity/tests/recovery.rs) use SQLite and an in-process harness fixture.

- [x] Compare exact bytes at both loopback endpoints with `verify_relay`, including a framed refusal, binary data, fragmented writes, empty streams and one-byte negative controls. Exercise reverse half-close order, slow reads and cancellation separately. The relay accepts connected sockets and has no retry path.
- [x] Track T3-style threads, intended and observed identities, tool IDs and pending approvals. Commit a confirmed limit and selection together. Two refused turns can share that commit. Only the harness adapter receives a resume instruction. Check stale events, inactive alternatives, unrelated throttles, incomplete streams, prior effects and cancellation.
- [x] Journal the displayed credit, attempt ID, key and revisions before dispatch. Check manual confirmation, opted-in automation, duplicate clicks, restart after a missing receipt and delayed acknowledgments. Require a receipt and independent window evidence before resuming after a reset.
- [ ] Connect the coordinator to the running shim and supported official harnesses. Compare native transitions, coordinated resume and supervision in real T3 chats. Check message history, background work, approvals, final errors and observed identities after interruption. Thread state is in memory. Live transport, TLS observation, native credit validation and authorized redemption remain unverified.

### P16 · Sharing and phone

Run `cargo test --locked -p switcher-remote`. These [management tests](../crates/switcher-remote/tests/management.rs) call library handlers directly. Device registries are in memory.

- [x] Exercise [pairing and fallback](../crates/switcher-remote/tests/sharing.rs) with single-use invitations, separate device tokens, independent revocation, tailnet opt-in and local-only import and removal. Preserve client directory, tools and settings. Reject delayed selection results, fall back after 30 seconds and return after two consecutive successful checks. Exercise paired enrollment with the synthetic P04 service.
- [x] Match the 13 phone routes against the inventory, check all four session states and reauthorize queued work at execution. Dispatch local account actions through P04. Collectors and harness operations use a separate typed callback.
- [x] Exercise all three hub routes. The host supplies the original binding reference to clear only local exhaustion. The quota fixture accepts an account ID and the operation `quota`. Arbitrary HTTP instructions and credentials are rejected.
- [ ] Extend local management to authenticated remote transport, network discovery, tailnet membership checks, host updates and the phone UI. Verify origin, CSRF, local-only controls and revocation on real devices. Compare actual working directories, tools and host-side harness activity. Check T3 wire compatibility, real quota observations and provider behavior before and after disconnect.

### P17 · Claude Desktop

Run `cargo test --locked -p switcher-desktop`. The [routing tests](../crates/switcher-desktop/tests/routing.rs) use an adapter fixture and also check explicit Linux errors.

- [x] Model all 12 Desktop routes. Persist scoped session and conversation pins, give conversation pins precedence and verify the identity returned by the adapter before allowing the turn. Test cancellation, settings restoration, disconnect and separately confirmed restart. Refuse in-transit credential substitution.
- [x] Exercise the [local sync tracker](../crates/switcher-desktop/tests/sync.rs) with confirmation, backup, interruption, reopen, duplicate discovery and rollback. The Switcher index holds local session references. Original sessions remain untouched.
- [ ] Identify a supported Linux Desktop control interface for actual configuration, restart and selection before request generation. The default Linux adapter reports unavailable operations. Compare two real conversations and independently verify identities, resume, session discovery and native index visibility. The Mac sync path has no verified Linux equivalent.

### P18 · Installation and recovery

- [x] Add an independent Linux lifecycle crate and installer for x86-64 and ARM64 bundles. Track the binary, eight shim links, update backup and systemd user files by SHA-256. Install and remove owned files through a recoverable local transaction.
- [x] Add signed manifest verification through a caller-supplied verifier, check-only and install operations, binary rollback, and a keep-awake intent receipt. Add confirmed local hand-back that suspends the managed service and shims, restores Codex setup, and transfers an eligible selected file login when the native login is missing. Re-enabling retains the official login and uses the edited native config as the next hand-back baseline. Existing Codex keyring and auto storage stay with the harness.
- [x] Add clean-home integration cases for ownership, headless autostart, signature and checksum rejection, duplicate requests, process interruption, preserved logins and edits, and re-enabling with the remote configuration untouched. The service tests use a filesystem fixture and the login tests use synthetic files.
- [ ] Compare behavior with the pinned upstream guide, exercise both architecture bundles with a running systemd user manager, and validate real harness logins and host sharing. Finish F19 and F20 graphical controls, connect keep-awake restoration across updates, and establish trusted release signing and distribution. The current service unit starts the existing local management entry point.

### P19 · Decide readiness

**Hold release.** See the [F01–F21 implementation and verification record](parity.md#implementation--verification-status) for fixture boundaries, versions and outstanding work.

- [x] Re-run `docs/inventory.py` against the pinned upstream commit and compare all 21 rows. The inventory matched 38 commands, 7 utility entries, 87 routes, 12 Desktop routes, 13 phone routes, 7 providers, 7 settings and 4 tabs. Matching names alone gives no behavior verdict.
- [x] Run the [unified binary tests](../crates/switcher-cli/tests/integration_e2e.rs), the locked workspace suite and the separate Chromium test. The locked workspace run passed 191 tests, including eight unified binary tests. Its one ignored Chromium test passed separately. Formatting and Clippy with warnings denied passed. Profile import, selection, quota and a single durable reset use local fixtures. The 17th crate, `switcher-contract`, supplies test comparisons. There is one runtime HTTP listener.
- [ ] Walk onboarding, selection, quota, refusal, cancellation, update and hand-back with an unchanged live client. All seven vendor integrations and real T3 Code remain unverified. No live accounts or vendor requests were used.
- [x] Record coverage, performance observations and unresolved differences. Review, release and deployment protections remain in effect.

On this Linux x86-64 runner, 100 alternating subprocess launches per path after five warmups each measured median / p95 wall time of **0.403 / 0.475 ms** for direct `/bin/true` and **1.890 / 2.012 ms** for the debug `codex` symlink with the same target, a committed synthetic profile and the service stopped. These include process creation and waiting. Real harness startup, interactive latency and production throughput remain unmeasured.

## Unresolved outcomes

If an approach fails, record the precise difference and affected providers and investigate alternatives within the requirements. Next-launch-only switching, unavailable Desktop controls and management-only sharing would each leave a gap. A workaround or an incomplete experiment does not authorize reducing scope or relaxing the provider rules.
