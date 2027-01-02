---
name: verify-control-remote-auth
description: Formally verify Switcher's HTTP authentication, session/phone revocation, deferred jobs, remote peer pairing, tailnet access control, failover liveness, and phone error handling with TLA+ and TLC. Use after editing http.rs, remote.rs, or phone.js.
---

# Verify control auth, deferred jobs, and remote pairing

This skill model-checks Switcher's HTTP authentication, session and phone revocation, deferred job execution, remote peer pairing, tailnet authorization, failover recovery, and phone UI error handling using TLA+ (`tla2tools.jar` v1.7.4).

## Properties checked

| Rule | Kind | Plain-English promise | Harm if broken | Status at sync commit |
| --- | --- | --- | --- | --- |
| `TypeOK` | Safety | Every control and remote state variable stays within its valid domain. | Undefined or corrupted control state. | Holds |
| `SyncRevokedRequestRejected` | Safety | Synchronous requests recheck session/phone auth and server quit under lock before dispatch. | Revoked callers keep invoking synchronous management routes. | Holds |
| `NoDeadlock` | Liveness | The control and remote state machine never deadlocks. | Server hangs instead of accepting further operations. | Holds |
| `TailnetDisableBlocksTailnetDevice` | Safety | Disabling tailnet prevents tailnet-paired peers from authenticating on any peer route. | Tailnet-paired peer keeps full access by switching to `/phone/api/peer/local/...`. | **Breaks** |
| `RevokedSessionNeverCommits` | Safety | An in-flight deferred job never commits after its session is revoked or `/api/quit` runs. | Revoked browser/phone requests still mutate state after revocation or shutdown. | **Breaks** |
| `NoOrphanedPeerOnTimeout` | Safety | A self-pair request that fails with `503` timeout never persists an orphaned active device. | Host stores an active peer device whose token was never delivered to any client. | **Breaks** |
| `PhoneKeepsTokenOnStaleAccount` | Safety | An approved phone device keeps its stored token when acting on a concurrently removed account. | Benign `403 Stale` error wipes `sessionStorage["switcher.phone"]` and unpairs the phone. | **Breaks** |
| `UseHostEventuallyReachesHost` | Liveness | After `use-host on` completes its initial probe, the remote client eventually returns to `Host` mode without manual polling. | Client stays stuck in `Fallback { successes: 1 }` forever because `switcher-scheduler` never runs health probes. | **Breaks** |

## Coverage and sync commit

- Sync commit: `99e6ae7807d659045b292a67474ac86b6ebd484c`
- Covered files and functions:
  - `crates/switcher-control/src/http.rs`: `Server::authenticate`, `RequestAuth` (`preflight`, `verify_before_dispatch`, lines 359-382), `receive` (pre-dispatch auth recheck and deferred job execution, lines 491-511), `serve` (`switcher-scheduler` loop, lines 539-549), `send_json` (`PEER_TIMEOUT` 2-second peer timeout, lines 656, 661-676, 707-717)
  - `crates/switcher-control/src/remote.rs`: `SharingManager` (`Device`, `discoverable`, `pair`, `authorize`), `PhoneHandler`, `PhoneRoute` (`parse_phone_route`), `ClientState::health`, `PeerClient::pair`, `Service::phone_request`, `Service::pair_device`, `Service::peer_request`, `Service::sharing`
  - `crates/switcher-web/assets/phone.js`: `request`, `failure` (lines 58-91)

Check whether your change touches covered code:

```bash
git diff --name-only 99e6ae7807d659045b292a67474ac86b6ebd484c..HEAD -- \
  crates/switcher-control/src/http.rs \
  crates/switcher-control/src/remote.rs \
  crates/switcher-web/assets/phone.js
```

## Scope, bounds, and assumptions

- Bounds: one server instance with one approved browser/phone session, one deferred job slot, one tailnet-paired peer, one self-pair attempt, one paired remote client, and one cached account; one active control/remote incident flow per trace to avoid unrelated cross-product explosion (34 distinct states, 78 transitions).
- Assumptions: `server.auth` and `server.service` mutexes serialize critical sections; `switcher-scheduler` ticks fairly (`WF_vars(SchedulerTick)`); manual operator polling (`ManualHealthCheck`) is not assumed fair.
- Left out: Argon2 password hashing, HTTP framing/CSRF header validation, 13-route phone path parsing, and DNS resolution timeouts for tailnet hostnames.

## Run the check

Run TLC directly with one command:

```bash
./.agents/skills/verify-control-remote-auth/scripts/check.sh
```

Read every result with the `/statechart` skill on `spec/ControlRemoteAuth.tla`, `spec/ControlRemoteAuth.cfg`, and `spec/ControlRemoteAuth.view.mjs`. Use `/statechart` to inspect each broken rule's shortest counterexample path in plain English and to draw the full Mermaid statechart of the flow.

## Current findings at sync commit

1. `PhoneKeepsTokenOnStaleAccount` breaks in 2 steps: an account is removed concurrently while cached in the phone UI, the phone acts on it and receives `403 access denied: Stale` (`remote.rs:545-554`), and `phone.js:79-87` wipes `sessionStorage["switcher.phone"]` for every non-`"pending"` 401/403 response.
2. `RevokedSessionNeverCommits` breaks in 3 steps: an authorized request dispatches `DispatchOutcome::Deferred(job)` and drops `server.service` mutex (`http.rs:506-507`), the admin revokes the session/phone or calls `/api/quit`, and the deferred job still runs `job(Access::Shared(&server.service))` and commits (`http.rs:509`) without rechecking auth or `quitting`.
3. `TailnetDisableBlocksTailnetDevice` breaks in 3 steps: a peer pairs over tailnet (`Device` omits any network tag at `remote.rs:58-62`), the admin disables tailnet while keeping host sharing enabled (`remote.rs:739-745`), and the peer calls `/phone/api/peer/local/...` where `peer_request` (`remote.rs:608-641`) authorizes it as `Network::Local`.
4. `NoOrphanedPeerOnTimeout` breaks in 3 steps: Worker 1 holds `server.service` mutex while calling `PeerClient::pair` to `localhost:<own_port>` (`remote.rs:451-461, 768-784`), blocking Worker 2 until Worker 1 hits the 2-second timeout (`503`) and drops the mutex, after which Worker 2 completes `pair_device` and persists an orphaned active device.
5. `UseHostEventuallyReachesHost` breaks: `use-host off` switches to `Local`, `use-host on` moves to `Fallback { successes: 0 }` and runs one immediate healthy probe into `Fallback { successes: 1 }` (`remote.rs:347-367, 794-830`), and `switcher-scheduler` (`http.rs:539-549`) ticks without ever probing remote health so the client stalls forever without manual polling.

## Updating the model and sync commit

1. Compare any new failure against the covered Rust and JavaScript code line by line.
2. If the real code allows the failing trace, you found a real bug. Keep the rule intact and fix the code or record the finding.
3. If the code forbids a step that the model allowed, update `spec/ControlRemoteAuth.tla` and `spec/ControlRemoteAuth.view.mjs` so each indivisible TLA+ action matches one indivisible code step.
4. Re-run `scripts/check.sh` and `/statechart`. Move the sync commit hash in this file forward only after confirming the spec matches the code at the new commit.
5. After changes that bypassed this check, use `/maintain-formal-verification-skill` to resynchronize the model.
