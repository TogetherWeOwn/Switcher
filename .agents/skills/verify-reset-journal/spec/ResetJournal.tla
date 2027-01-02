---- MODULE ResetJournal ----
EXTENDS Naturals

(*
 * Banked Codex reset journal at 285e8d933689f44a1921c5e792fd46fe18272565.
 * enrollment.rs: finish and login/import can bind the same directory as
 * harness:codex:<id> and profile:<path>. Both accounts have observed the
 * same native identity and credit. Fix the two valid confirmations, so each
 * local ID indexes one binding and one distinct default key codex:<id>:<credit>.
 *)
Accounts == {"managed", "imported"}
Terminal == {"Redeemed", "AlreadyRedeemed", "Rejected"}
Receipts == Terminal \cup {"Pending"}

VARIABLES
    journal,      \* SQLite receipt by binding
    worker,       \* local phase or outcome awaiting acknowledgement
    control,      \* management of the original account
    firstFinal,   \* first terminal receipt ever stored for each binding
    calls,        \* number of consume requests sent with each default key
    lateCall      \* was any request sent after removal or hand-back?

vars == <<journal, worker, control, firstFinal, calls, lateCall>>
Idle == [a \in Accounts |-> "idle"]
Unlocked == \A a \in Accounts : worker[a] /= "locked"
TotalCalls == calls["managed"] + calls["imported"]

Init ==
    /\ journal = [a \in Accounts |-> "empty"]
    /\ worker = Idle
    /\ control = "managed"
    /\ firstFinal = journal
    /\ calls = [a \in Accounts |-> 0]
    /\ lateCall = FALSE

\* Record the first final value independently of subsequent journal writes.
Publish(a, r) ==
    /\ journal' = [journal EXCEPT ![a] = r]
    /\ firstFinal' = IF firstFinal[a] = "empty" /\ r \in Terminal
                     THEN [firstFinal EXCEPT ![a] = r] ELSE firstFinal

\* The provider, kind, revisions and automatic flag are fixed. The same
\* local ID and credit also determine the default attempt and key.
Binding(a) == [account |-> a, credit |-> "one", key |-> <<a, "one">>]

\* reserve_reset checks keys globally but pending/spent credits by local ID.
Conflicts(a, b) ==
    /\ journal[a] /= "empty"
    /\ \/ Binding(a).key = b.key
       \/ /\ a = b.account
          /\ \/ journal[a] = "Pending"
             \/ journal[a] /= "Rejected" /\ Binding(a).credit = b.credit

Reservation(b) ==
    IF journal[b.account] /= "empty" /\ Binding(b.account) = b
    THEN [receipt |-> journal[b.account], reserved |-> FALSE]
    ELSE IF \E a \in Accounts : Conflicts(a, b)
         THEN [receipt |-> "conflict", reserved |-> FALSE]
         ELSE [receipt |-> "Pending", reserved |-> TRUE]

\* Bound competition to one overlapping alias or one management change.
\* A repeat of the same confirmation may arrive at any time while eligible.
Reserve(a) ==
    /\ Unlocked
    /\ control = "managed"
    /\ a = "managed" \/ journal[a] /= "empty"
       \/ worker["managed"] \in {"checking", "ready"}
    /\ LET result == Reservation(Binding(a)) IN
       IF result.reserved
       THEN /\ Publish(a, result.receipt)
            /\ worker' = [worker EXCEPT ![a] = "locked"]
       ELSE UNCHANGED <<journal, firstFinal, worker>>
    /\ UNCHANGED <<control, calls, lateCall>>

\* The first Access::with returns. The open app-server belongs to the job.
Release(a) ==
    /\ worker[a] = "locked"
    /\ worker' = [worker EXCEPT ![a] = "checking"]
    /\ UNCHANGED <<journal, firstFinal, control, calls, lateCall>>

\* Service::account DELETE or Service::lifecycle hand-back succeeds before
\* the first send. Neither cancels the job or deletes the journal setting.
Relinquish ==
    /\ Unlocked
    /\ control = "managed"
    /\ journal["imported"] = "empty"
    /\ worker["managed"] \in {"checking", "ready"}
    /\ control' \in {"removed", "handed back"}
    /\ UNCHANGED <<journal, firstFinal, worker, calls, lateCall>>

\* codex.rs: the result of identity_and_limits. Allow both preflights to
\* pass before either send, without relying on stale availability after one.
\* A transient error maps to Pending, a definitive refusal to Rejected.
Preflight(a) ==
    /\ worker[a] = "checking"
    /\ \E outcome \in (IF TotalCalls = 0 THEN {"ready", "Rejected", "Pending"}
                      ELSE {"Rejected", "Pending"}) :
          worker' = [worker EXCEPT ![a] = outcome]
    /\ UNCHANGED <<journal, firstFinal, control, calls, lateCall>>

\* AppServer::call writes the consume request. No second Probe::check.
Consume(a) ==
    /\ worker[a] = "ready"
    /\ worker' = [worker EXCEPT ![a] = "sent"]
    /\ calls' = [calls EXCEPT ![a] = @ + 1]
    /\ lateCall' = (lateCall \/ control /= "managed")
    /\ UNCHANGED <<journal, firstFinal, control>>

\* Service::reset maps the reply, including a lost or unrecognized reply.
Receive(a) ==
    /\ worker[a] = "sent"
    /\ \E r \in Receipts : worker' = [worker EXCEPT ![a] = r]
    /\ UNCHANGED <<journal, firstFinal, control, calls, lateCall>>

\* Second Access::with: acknowledge_reset ignores unknown and late outcomes.
Acknowledge(a) ==
    /\ Unlocked
    /\ worker[a] \in Receipts
    /\ IF journal[a] = "Pending" /\ worker[a] /= "Pending"
       THEN Publish(a, worker[a])
       ELSE UNCHANGED <<journal, firstFinal>>
    /\ worker' = [worker EXCEPT ![a] = "idle"]
    /\ UNCHANGED <<control, calls, lateCall>>

\* A service crash loses all jobs. Durable reservations survive restart.
Crash ==
    /\ worker /= Idle
    /\ worker' = Idle
    /\ UNCHANGED <<journal, firstFinal, control, calls, lateCall>>

Done ==
    /\ worker = Idle
    /\ UNCHANGED vars

Next ==
    \/ \E a \in Accounts : Reserve(a)
    \/ \E a \in Accounts : Release(a)
    \/ Relinquish
    \/ \E a \in Accounts : Preflight(a)
    \/ \E a \in Accounts : Consume(a)
    \/ \E a \in Accounts : Receive(a)
    \/ \E a \in Accounts : Acknowledge(a)
    \/ Crash
    \/ Done

Fairness ==
    \A a \in Accounts :
        /\ WF_vars(Release(a))
        /\ WF_vars(Preflight(a))
        /\ WF_vars(Consume(a))
        /\ WF_vars(Receive(a))
        /\ WF_vars(Acknowledge(a))

Spec == Init /\ [][Next]_vars /\ Fairness

TypeOK ==
    /\ journal \in [Accounts -> Receipts \cup {"empty"}]
    /\ worker \in [Accounts -> Receipts \cup {"idle", "locked", "checking", "ready", "sent"}]
    /\ control \in {"managed", "removed", "handed back"}
    /\ firstFinal \in [Accounts -> Terminal \cup {"empty"}]
    /\ calls \in [Accounts -> Nat]
    /\ lateCall \in BOOLEAN

TerminalReceiptImmutable ==
    \A a \in Accounts : firstFinal[a] \in Terminal => journal[a] = firstFinal[a]

SameKeyNeverDoubleConsumes ==
    \A a \in Accounts :
        /\ calls[a] <= 1
        /\ journal[a] /= "empty" =>
           Reservation(Binding(a)) = [receipt |-> journal[a], reserved |-> FALSE]

AtMostOnceConsumePerNativeCredit == TotalCalls <= 1

NoConsumeAfterAccountRemovedOrHandedBack == ~lateCall

PendingReservationEventuallyResolves ==
    \A a \in Accounts : (journal[a] = "Pending") ~> (journal[a] \in Terminal)

====
