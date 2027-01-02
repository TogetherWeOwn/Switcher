---- MODULE AccountSelection ----
EXTENDS Naturals

(*
 * Faithful model of Switcher's core account lifecycle, revision fencing,
 * failover, and observation-driven switching policy.
 *
 * Code covered (sync commit 99e6ae7807d659045b292a67474ac86b6ebd484c):
 *   - crates/switcher-core/src/state/mod.rs (remove_account,
 *       change_status [removal branch], commit_selection, commit_auto_switch,
 *       select, read_launch_snapshot)
 *   - crates/switcher-core/src/state/accounts.rs (upsert_account, record_observation)
 *   - crates/switcher-core/src/state/upsert.sql
 *   - crates/switcher-core/src/policy.rs (decide_on_observation, select_failover)
 *   - crates/switcher-control/src/harness.rs (commit_observation)
 *)

VARIABLES
    a1State,       \* "present" | "deleted" | "resurrected"
    a1Relogin,     \* BOOLEAN: needs_relogin flag on a1
    a1Usage,       \* "ok" | "reserve"
    a2Cooldown,    \* BOOLEAN: a2 in auto-switch cooldown
    active,        \* "a1" | "a2" | "none"
    handPicked,    \* BOOLEAN: hand_picked_account_id = active
    hold,          \* BOOLEAN: active manual_hold_until still in force
    a1EditSnap,    \* "none" | "captured" (stale full-record snapshot for upsert_account)
    a2ObsSnap,     \* "none" | "captured" | "invalidated" | "stale_committed"
    retryState,    \* "none" | "discarded" (Decision::RetryAt dropped by commit_observation)
    holdBroken     \* BOOLEAN: TRUE if an automatic switch ever violated an active hold

vars == <<a1State, a1Relogin, a1Usage, a2Cooldown, active, handPicked, hold,
          a1EditSnap, a2ObsSnap, retryState, holdBroken>>

Init ==
    /\ a1State = "present"
    /\ a1Relogin = FALSE
    /\ a1Usage = "ok"
    /\ a2Cooldown = TRUE
    /\ active = "a1"
    /\ handPicked = FALSE
    /\ hold = FALSE
    /\ a1EditSnap = "none"
    /\ a2ObsSnap = "none"
    /\ retryState = "none"
    /\ holdBroken = FALSE

\* Worker captures a1's AccountRecord before a concurrent removal.
CaptureEditSnapshot ==
    /\ a1State = "present"
    /\ a1EditSnap = "none"
    /\ a1EditSnap' = "captured"
    /\ UNCHANGED <<a1State, a1Relogin, a1Usage, a2Cooldown, active, handPicked, hold,
                   a2ObsSnap, retryState, holdBroken>>

\* Worker starts a refresh of standby a2, capturing a2's account_revision.
BeginStandbyRefresh ==
    /\ active = "a1"
    /\ a2ObsSnap = "none"
    /\ a2ObsSnap' = "captured"
    /\ UNCHANGED <<a1State, a1Relogin, a1Usage, a2Cooldown, active, handPicked, hold,
                   a1EditSnap, retryState, holdBroken>>

\* StateStore::commit_selection(p, expected, a1, SelectionIntent::Manual { hold_until }).
\* Refreshes account_revision for every account of the provider (state/mod.rs:439-449),
\* invalidating any in-flight observation of a2.
ManualPickWithHold ==
    /\ a1State = "present"
    /\ ~a1Relogin
    /\ ~hold
    /\ active = "a1"
    /\ handPicked' = TRUE
    /\ hold' = TRUE
    /\ retryState' = "none"
    /\ a2ObsSnap' = IF a2ObsSnap = "captured" THEN "invalidated" ELSE a2ObsSnap
    /\ UNCHANGED <<a1State, a1Relogin, a1Usage, a2Cooldown, active,
                   a1EditSnap, holdBroken>>

\* StateStore::remove_account(a1) deletes a1 and fails over to a2 (state/mod.rs:302-332).
\* Unlike select(), change_status() does NOT bump a2's account_revision.
RemoveA1Failover ==
    /\ a1State = "present"
    /\ active = "a1"
    /\ a1State' = "deleted"
    /\ active' = "a2"
    /\ handPicked' = FALSE
    /\ hold' = FALSE
    /\ retryState' = "none"
    /\ UNCHANGED <<a1Relogin, a1Usage, a2Cooldown, a1EditSnap, a2ObsSnap, holdBroken>>

\* StateStore::upsert_account(a1) runs upsert.sql with the pre-delete snapshot.
\* Because a1 was deleted, ON CONFLICT(account_id) does not fire and INSERT resurrects a1.
StaleUpsertResurrectsA1 ==
    /\ a1State = "deleted"
    /\ a1EditSnap = "captured"
    /\ a1State' = "resurrected"
    /\ a1EditSnap' = "none"
    /\ UNCHANGED <<a1Relogin, a1Usage, a2Cooldown, active, handPicked, hold,
                   a2ObsSnap, retryState, holdBroken>>

\* StateStore::record_observation(a2, captured_rev) runs after failover.
\* Because RemoveA1Failover left a2's account_revision unchanged, core accepts it.
CommitPreFailoverObservation ==
    /\ active = "a2"
    /\ a2ObsSnap = "captured"
    /\ a2ObsSnap' = "stale_committed"
    /\ UNCHANGED <<a1State, a1Relogin, a1Usage, a2Cooldown, active, handPicked, hold,
                   a1EditSnap, retryState, holdBroken>>

\* StateStore::upsert_account sets needs_relogin=TRUE on the active account.
\* state/accounts.rs:182 clears active_account_id only for inactive || !has_binding.
MarkActiveNeedsRelogin ==
    /\ a1State = "present"
    /\ active = "a1"
    /\ ~a1Relogin
    /\ a1Usage = "ok"
    /\ ~hold
    /\ a1Relogin' = TRUE
    /\ UNCHANGED <<a1State, a1Usage, a2Cooldown, active, handPicked, hold,
                   a1EditSnap, a2ObsSnap, retryState, holdBroken>>

\* Observation records a1 at reserve limit (harness.rs:722-784, policy.rs:216-230).
\* If held, policy returns Keep. If a2 is in cooldown, policy returns Decision::RetryAt
\* which commit_observation ignores (retryState' = "discarded").
\* If unheld and a2 is ready, commit_auto_switch moves active to a2 atomically.
ObserveA1Reserve ==
    /\ a1State = "present"
    /\ active = "a1"
    /\ ~a1Relogin
    /\ a1Usage = "ok"
    /\ a1Usage' = "reserve"
    /\ IF hold THEN
           /\ UNCHANGED <<active, handPicked, a2Cooldown, retryState, holdBroken>>
       ELSE IF a2Cooldown THEN
           /\ retryState' = "discarded"
           /\ UNCHANGED <<active, handPicked, a2Cooldown, holdBroken>>
       ELSE
           /\ active' = "a2"
           /\ handPicked' = FALSE
           /\ UNCHANGED <<a2Cooldown, retryState, holdBroken>>
    /\ UNCHANGED <<a1State, a1Relogin, hold, a1EditSnap, a2ObsSnap>>

\* Time advances and a2's auto-switch cooldown expires.
CooldownExpires ==
    /\ a2Cooldown = TRUE
    /\ a2Cooldown' = FALSE
    /\ UNCHANGED <<a1State, a1Relogin, a1Usage, active, handPicked, hold,
                   a1EditSnap, a2ObsSnap, retryState, holdBroken>>

\* Quiescent stuttering step so valid end states satisfy NoDeadlock.
Done ==
    /\ UNCHANGED vars

Next ==
    \/ CaptureEditSnapshot
    \/ BeginStandbyRefresh
    \/ ManualPickWithHold
    \/ RemoveA1Failover
    \/ StaleUpsertResurrectsA1
    \/ CommitPreFailoverObservation
    \/ MarkActiveNeedsRelogin
    \/ ObserveA1Reserve
    \/ CooldownExpires
    \/ Done

Fairness ==
    /\ WF_vars(CooldownExpires)

Spec == Init /\ [][Next]_vars /\ Fairness

\* ---- Safety Invariants ----

TypeOK ==
    /\ a1State \in {"present", "deleted", "resurrected"}
    /\ a1Relogin \in BOOLEAN
    /\ a1Usage \in {"ok", "reserve"}
    /\ a2Cooldown \in BOOLEAN
    /\ active \in {"a1", "a2", "none"}
    /\ handPicked \in BOOLEAN
    /\ hold \in BOOLEAN
    /\ a1EditSnap \in {"none", "captured"}
    /\ a2ObsSnap \in {"none", "captured", "invalidated", "stale_committed"}
    /\ retryState \in {"none", "discarded"}
    /\ holdBroken \in BOOLEAN

\* HOLDS: hand_picked_account_id is never set without an active account.
HandPickMatchesActive ==
    handPicked => (active /= "none")

\* HOLDS: automatic switching never breaks an active manual hold.
ManualHoldRespected ==
    ~holdBroken /\ ((hold /\ a1State = "present") => active = "a1")

\* FINDING F1: a stale full-record upsert must never resurrect a deleted account.
NoDeletedAccountResurrection ==
    a1State /= "resurrected"

\* FINDING F3: the active account must never require relogin.
ActiveAccountHealthy ==
    (active = "a1") => ~a1Relogin

\* FINDING F5: an observation captured before failover must not commit in core.
NoStaleObsAfterFailover ==
    a2ObsSnap /= "stale_committed"

\* ---- Liveness Property ----

\* FINDING F6: once a1 is at reserve, unheld, and a2's cooldown has expired,
\* Switcher must eventually switch active to a2 (unless the user explicitly pins a hold).
EventuallySwitchesWhenEligible ==
    []((a1State = "present" /\ active = "a1" /\ a1Usage = "reserve"
        /\ ~hold /\ ~a2Cooldown) => <>(active = "a2" \/ hold))

====
