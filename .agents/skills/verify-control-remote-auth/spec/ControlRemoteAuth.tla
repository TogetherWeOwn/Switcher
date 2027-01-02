---- MODULE ControlRemoteAuth ----
EXTENDS Naturals

(*
 * Faithful model of Switcher's HTTP authentication, session/phone revocation,
 * deferred job dispatch, remote peer pairing, tailnet access control,
 * failover/use-host liveness, and phone UI error handling.
 *
 * Code covered (sync commit 99e6ae7807d659045b292a67474ac86b6ebd484c):
 *   - crates/switcher-control/src/http.rs (RequestAuth, receive, authenticate,
 *       serve, send_json, deferred job execution lines 491-511, scheduler lines 539-549)
 *   - crates/switcher-control/src/remote.rs (SharingManager, PhoneHandler,
 *       PhoneRoute, ClientState::health, PeerClient::pair, phone_request,
 *       pair_device, peer_request, sharing)
 *   - crates/switcher-web/assets/phone.js (request, failure lines 58-91)
 *)

VARIABLES
    sessionAuth,         \* "approved" | "revoked"
    quitting,            \* BOOLEAN: service.quitting flag set by POST /api/quit
    deferredJob,         \* "none" | "in_flight" | "committed" | "committed_after_revoke"
    syncOutcome,         \* "none" | "rejected"
    syncRevokedAccepted, \* BOOLEAN: TRUE if a revoked/quitting sync request bypassed auth
    tailnetPeer,         \* "none" | "paired" (stored in SharingManager.devices without network tag)
    tailnetEnabled,      \* BOOLEAN: SharingManager.tailnet (while host enabled = TRUE)
    tailnetRouteBlocked, \* BOOLEAN: /phone/api/peer/tailnet/... rejected after disable
    tailnetBypassed,     \* BOOLEAN: tailnet-paired peer authorized via /phone/api/peer/local/...
    selfPair,            \* "idle" | "mutex_deadlock" | "timed_out" | "orphaned"
    clientMode,          \* "host" | "local" | "fallback1"
    schedulerTicked,     \* BOOLEAN: switcher-scheduler ticked while in Fallback { successes: 1 }
    accountPresent,      \* BOOLEAN: account still exists in SQLite
    phoneToken           \* "stored" | "wiped" (sessionStorage["switcher.phone"])

vars == <<sessionAuth, quitting, deferredJob, syncOutcome, syncRevokedAccepted,
          tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
          selfPair, clientMode, schedulerTicked, accountPresent, phoneToken>>

\* Healthy baseline where no control/remote incident flow is currently active.
IdleBaseline ==
    /\ sessionAuth = "approved"
    /\ ~quitting
    /\ deferredJob = "none"
    /\ syncOutcome = "none"
    /\ tailnetPeer = "none"
    /\ tailnetEnabled = TRUE
    /\ ~tailnetRouteBlocked
    /\ ~tailnetBypassed
    /\ selfPair = "idle"
    /\ clientMode = "host"
    /\ ~schedulerTicked
    /\ accountPresent = TRUE
    /\ phoneToken = "stored"

Init ==
    /\ sessionAuth = "approved"
    /\ quitting = FALSE
    /\ deferredJob = "none"
    /\ syncOutcome = "none"
    /\ syncRevokedAccepted = FALSE
    /\ tailnetPeer = "none"
    /\ tailnetEnabled = TRUE
    /\ tailnetRouteBlocked = FALSE
    /\ tailnetBypassed = FALSE
    /\ selfPair = "idle"
    /\ clientMode = "host"
    /\ schedulerTicked = FALSE
    /\ accountPresent = TRUE
    /\ phoneToken = "stored"

\* ---- (a) HTTP Auth, Session/Phone Revocation, and Deferred Jobs ----

\* Authorized browser or phone request passes receive() auth recheck under lock
\* (http.rs:376-382, 491-497), dispatches DispatchOutcome::Deferred(job), and drops the
\* service mutex (http.rs:506-507).
DispatchDeferredJob ==
    /\ IdleBaseline
    /\ deferredJob' = "in_flight"
    /\ UNCHANGED <<sessionAuth, quitting, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   selfPair, clientMode, schedulerTicked, accountPresent, phoneToken>>

\* Deferred job runs and commits while the session is still approved and server is running.
CommitDeferredAuthorized ==
    /\ deferredJob = "in_flight"
    /\ sessionAuth = "approved"
    /\ ~quitting
    /\ deferredJob' = "committed"
    /\ UNCHANGED <<sessionAuth, quitting, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   selfPair, clientMode, schedulerTicked, accountPresent, phoneToken>>

\* Admin revokes browser sessions (DELETE /api/auth/sessions, http.rs:233-236)
\* or revokes the phone device (DELETE /api/phone/devices/:id, remote.rs:661).
RevokeSession ==
    /\ sessionAuth = "approved"
    /\ (IdleBaseline \/ deferredJob = "in_flight" \/ (deferredJob = "none" /\ quitting))
    /\ sessionAuth' = "revoked"
    /\ UNCHANGED <<quitting, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   selfPair, clientMode, schedulerTicked, accountPresent, phoneToken>>

\* Admin initiates server shutdown (POST /api/quit, lib.rs:296-301, http.rs:503-505).
AdminQuit ==
    /\ ~quitting
    /\ (IdleBaseline \/ deferredJob = "in_flight" \/ (deferredJob = "none" /\ sessionAuth = "revoked"))
    /\ quitting' = TRUE
    /\ UNCHANGED <<sessionAuth, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   selfPair, clientMode, schedulerTicked, accountPresent, phoneToken>>

\* Synchronous non-deferred request arrives after revocation or quit.
\* receive() rechecks auth.authorized / phone.check and service.quitting under lock
\* before dispatch (http.rs:376-382, 491-497) and rejects with 401/403/409.
SyncRequestAfterRevoke ==
    /\ (sessionAuth = "revoked" \/ quitting)
    /\ syncOutcome = "none"
    /\ syncOutcome' = "rejected"
    /\ syncRevokedAccepted' = FALSE
    /\ UNCHANGED <<sessionAuth, quitting, deferredJob,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   selfPair, clientMode, schedulerTicked, accountPresent, phoneToken>>

\* Already-dispatched deferred job executes job(Access::Shared(&server.service))
\* after dropping the lock (http.rs:506-511), re-acquires service mutex without
\* rechecking session auth or service.quitting, and commits.
CommitDeferredAfterRevoke ==
    /\ deferredJob = "in_flight"
    /\ (sessionAuth = "revoked" \/ quitting)
    /\ deferredJob' = "committed_after_revoke"
    /\ UNCHANGED <<sessionAuth, quitting, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   selfPair, clientMode, schedulerTicked, accountPresent, phoneToken>>

\* ---- (b) Tailnet Disablement Bypass ----

\* Peer pairs over tailnet (POST /phone/api/peer/tailnet/api/remote/host/pair,
\* remote.rs:137-162, 625-630). SharingManager.devices stores Device without
\* recording Network::Tailnet (remote.rs:58-62).
PairTailnetPeer ==
    /\ IdleBaseline
    /\ tailnetPeer' = "paired"
    /\ UNCHANGED <<sessionAuth, quitting, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   selfPair, clientMode, schedulerTicked, accountPresent, phoneToken>>

\* Admin disables tailnet while keeping local host sharing enabled
\* (POST /api/remote/tailnet {"enabled": false}, remote.rs:739-745).
DisableTailnet ==
    /\ tailnetPeer = "paired"
    /\ tailnetEnabled = TRUE
    /\ tailnetEnabled' = FALSE
    /\ UNCHANGED <<sessionAuth, quitting, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetRouteBlocked, tailnetBypassed,
                   selfPair, clientMode, schedulerTicked, accountPresent, phoneToken>>

\* Tailnet peer calls /phone/api/peer/tailnet/api/remote after tailnet disable;
\* discoverable(Network::Tailnet) is FALSE so peer_request rejects with 403 Disabled.
TailnetPeerUsesTailnetPrefix ==
    /\ tailnetPeer = "paired"
    /\ ~tailnetEnabled
    /\ ~tailnetRouteBlocked
    /\ ~tailnetBypassed
    /\ tailnetRouteBlocked' = TRUE
    /\ UNCHANGED <<sessionAuth, quitting, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetBypassed,
                   selfPair, clientMode, schedulerTicked, accountPresent, phoneToken>>

\* Tailnet-paired peer switches to /phone/api/peer/local/api/remote (remote.rs:608-641).
\* peer_request parses Network::Local, host.authorize(Local, bearer) succeeds because
\* host.enabled = TRUE and Device has no network tag.
TailnetPeerUsesLocalPrefix ==
    /\ tailnetPeer = "paired"
    /\ ~tailnetEnabled
    /\ ~tailnetBypassed
    /\ tailnetBypassed' = TRUE
    /\ UNCHANGED <<sessionAuth, quitting, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked,
                   selfPair, clientMode, schedulerTicked, accountPresent, phoneToken>>

\* ---- (c) Self-Pair Mutex Deadlock & Orphaned Peer ----

\* Worker 1 holds server.service mutex (http.rs:493) while POST /api/remote/connect
\* calls PeerClient::pair("localhost:<own_port>", ...) (remote.rs:451-461, 768-784).
\* Worker 2 accepts the incoming loopback pair request and blocks on server.service mutex.
BeginSelfPair ==
    /\ IdleBaseline
    /\ selfPair' = "mutex_deadlock"
    /\ UNCHANGED <<sessionAuth, quitting, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   clientMode, schedulerTicked, accountPresent, phoneToken>>

\* Worker 1's outbound send_json hits the 2s peer read timeout (http.rs:656, 661-676, 707-717),
\* returns 503 peer unavailable without setting remote.client, and drops the mutex.
SelfPairClientTimeout ==
    /\ selfPair = "mutex_deadlock"
    /\ selfPair' = "timed_out"
    /\ UNCHANGED <<sessionAuth, quitting, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   clientMode, schedulerTicked, accountPresent, phoneToken>>

\* After Worker 1 drops server.service mutex, Worker 2 acquires it and completes
\* peer_request -> pair_device (remote.rs:596-606, 625-630), persisting an orphaned
\* active device whose token was never delivered to any client.
OrphanedPeerPersists ==
    /\ selfPair = "timed_out"
    /\ selfPair' = "orphaned"
    /\ UNCHANGED <<sessionAuth, quitting, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   clientMode, schedulerTicked, accountPresent, phoneToken>>

\* ---- (d) Remote Failover & use-host on Liveness Stall ----

\* User calls POST /api/remote/use-host {"enabled": false} (remote.rs:794-804),
\* transitioning client.mode from Host to Local.
UseHostOff ==
    /\ IdleBaseline
    /\ clientMode' = "local"
    /\ UNCHANGED <<sessionAuth, quitting, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   selfPair, schedulerTicked, accountPresent, phoneToken>>

\* User calls POST /api/remote/use-host {"enabled": true} (remote.rs:796-800, 812-830):
\* sets Mode::Fallback { successes: 0 } and runs 1 immediate probe against the healthy
\* host (ClientState::health, remote.rs:347-367), reaching Mode::Fallback { successes: 1 }.
UseHostOn ==
    /\ clientMode = "local"
    /\ clientMode' = "fallback1"
    /\ UNCHANGED <<sessionAuth, quitting, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   selfPair, schedulerTicked, accountPresent, phoneToken>>

\* switcher-scheduler ticks every 1s (http.rs:539-549), running awake.tick() and
\* poll_logins() only; it never runs remote health probes, leaving Fallback { successes: 1 }.
SchedulerTick ==
    /\ clientMode = "fallback1"
    /\ ~schedulerTicked
    /\ schedulerTicked' = TRUE
    /\ UNCHANGED <<sessionAuth, quitting, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   selfPair, clientMode, accountPresent, phoneToken>>

\* Manual POST /api/remote/health-check or GET /api/remote (remote.rs:718-724, 812-830)
\* runs a second healthy probe, promoting Fallback { successes: 1 } to Host.
\* Not fair: background recovery must not depend on manual operator polling.
ManualHealthCheck ==
    /\ clientMode = "fallback1"
    /\ clientMode' = "host"
    /\ schedulerTicked' = FALSE
    /\ UNCHANGED <<sessionAuth, quitting, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   selfPair, accountPresent, phoneToken>>

\* ---- (e) Phone UI 403 Stale Token Wipe ----

\* Account is removed concurrently while the phone UI still displays its cached card.
RemoveAccount ==
    /\ IdleBaseline
    /\ accountPresent' = FALSE
    /\ UNCHANGED <<sessionAuth, quitting, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   selfPair, clientMode, schedulerTicked, phoneToken>>

\* Phone user acts on the removed account card. phone_request returns 403 access denied:
\* Stale (remote.rs:545-554); phone.js failure() (lines 79-87) treats any non-pending
\* 401/403 as fatal and calls remember(null), wiping sessionStorage["switcher.phone"].
PhoneActsOnStaleAccount ==
    /\ ~accountPresent
    /\ sessionAuth = "approved"
    /\ phoneToken = "stored"
    /\ phoneToken' = "wiped"
    /\ UNCHANGED <<sessionAuth, quitting, deferredJob, syncOutcome, syncRevokedAccepted,
                   tailnetPeer, tailnetEnabled, tailnetRouteBlocked, tailnetBypassed,
                   selfPair, clientMode, schedulerTicked, accountPresent>>

\* Quiescent stuttering step so valid end states satisfy NoDeadlock.
Done ==
    /\ UNCHANGED vars

Next ==
    \/ DispatchDeferredJob
    \/ CommitDeferredAuthorized
    \/ RevokeSession
    \/ AdminQuit
    \/ SyncRequestAfterRevoke
    \/ CommitDeferredAfterRevoke
    \/ PairTailnetPeer
    \/ DisableTailnet
    \/ TailnetPeerUsesTailnetPrefix
    \/ TailnetPeerUsesLocalPrefix
    \/ BeginSelfPair
    \/ SelfPairClientTimeout
    \/ OrphanedPeerPersists
    \/ UseHostOff
    \/ UseHostOn
    \/ SchedulerTick
    \/ ManualHealthCheck
    \/ RemoveAccount
    \/ PhoneActsOnStaleAccount
    \/ Done

Fairness ==
    /\ WF_vars(SchedulerTick)

Spec == Init /\ [][Next]_vars /\ Fairness

\* ---- Safety Invariants ----

TypeOK ==
    /\ sessionAuth \in {"approved", "revoked"}
    /\ quitting \in BOOLEAN
    /\ deferredJob \in {"none", "in_flight", "committed", "committed_after_revoke"}
    /\ syncOutcome \in {"none", "rejected"}
    /\ syncRevokedAccepted \in BOOLEAN
    /\ tailnetPeer \in {"none", "paired"}
    /\ tailnetEnabled \in BOOLEAN
    /\ tailnetRouteBlocked \in BOOLEAN
    /\ tailnetBypassed \in BOOLEAN
    /\ selfPair \in {"idle", "mutex_deadlock", "timed_out", "orphaned"}
    /\ clientMode \in {"host", "local", "fallback1"}
    /\ schedulerTicked \in BOOLEAN
    /\ accountPresent \in BOOLEAN
    /\ phoneToken \in {"stored", "wiped"}

\* HOLDS: synchronous non-deferred requests recheck auth/quitting under lock
\* before dispatch (http.rs:376-382, 491-497) and are rejected.
SyncRevokedRequestRejected ==
    ~syncRevokedAccepted

\* BREAKS: disabling tailnet while host sharing stays enabled must block
\* tailnet-paired devices on every peer route (remote.rs:608-641).
TailnetDisableBlocksTailnetDevice ==
    ~tailnetBypassed

\* BREAKS: an in-flight deferred job must never commit after its session is
\* revoked or the server begins quitting (http.rs:506-511).
RevokedSessionNeverCommits ==
    deferredJob /= "committed_after_revoke"

\* BREAKS: a self-pair attempt that times out with 503 must not leave an
\* orphaned active peer device persisted on the host (remote.rs:451-461, 768-784).
NoOrphanedPeerOnTimeout ==
    selfPair /= "orphaned"

\* BREAKS: an approved phone session must keep its stored device token when an
\* action targets a concurrently removed account and returns 403 Stale (phone.js:79-87).
PhoneKeepsTokenOnStaleAccount ==
    (sessionAuth = "approved") => (phoneToken /= "wiped")

\* ---- Liveness Property ----

\* BREAKS: once use-host on advances to Fallback { successes: 1 }, the client
\* must eventually return to Host mode without manual operator polling.
UseHostEventuallyReachesHost ==
    [](clientMode = "fallback1" => <>(clientMode = "host"))

====
