---- MODULE EnrollmentProfile ----
EXTENDS Naturals

(*
 * One existing account, one service, two different idempotency keys.
 * crates/switcher-control/src/{enrollment,harness}.rs at
 * 285e8d933689f44a1921c5e792fd46fe18272565.
 * The service serializes requests. A harness can write during another
 * request, including between Process::poll and the SQLite transaction.
 *)

Workers == {"w1", "w2"}
Identity(w) == IF w = "w1" THEN "id1" ELSE "id2"
Closed == {"completed", "stale", "failed", "cancelled"}
Live == {"running", "written", "stopping"}

VARIABLES
    managed,       \* Initial binding is launchable
    db,            \* SQLite native identity, or "simulated" for a local binding
    revision,      \* Account generation, normalized to 1 at entry
    disk,          \* One shared profile directory and its last identity
    phase,         \* Login state, including intermediate service and child steps
    captured,      \* Account generation read by each start_login
    cancelled,     \* Sessions cancelled before process cleanup
    simulated      \* Separate simulated login request

vars == <<managed, db, revision, disk, phase, captured, cancelled, simulated>>

Init ==
    /\ managed \in BOOLEAN
    /\ db = IF managed THEN "original" ELSE "simulated"
    /\ revision = 1
    /\ disk = IF managed THEN "original" ELSE "absent"
    /\ phase = [w \in Workers |-> "idle"]
    /\ captured = [w \in Workers |-> 0]
    /\ cancelled = {}
    /\ simulated = "untried"

ServiceFree == \A w \in Workers : phase[w] \notin {"creating", "ready", "polled"}
SetPhase(w, p) == phase' = [phase EXCEPT ![w] = p]

\* start_login refuses a simulated request if the binding is launchable.
\* A simulated account supplies the positive control for the same check.
TrySimulated ==
    /\ simulated = "untried" /\ phase["w1"] = "idle"
    /\ simulated' = IF db = "simulated" THEN "pending" ELSE "rejected"
    /\ UNCHANGED <<managed, db, revision, disk, phase, captured, cancelled>>

FinishSimulated ==
    /\ simulated = "pending"
    /\ simulated' = "completed"
    /\ db' = "simulated" /\ revision' = revision + 1
    /\ UNCHANGED <<managed, disk, phase, captured, cancelled>>

\* start_login reads the existing account. profile_home resolves only a
\* real binding. A failed conversion is retried with a fresh key.
Start(w) ==
    /\ ServiceFree /\ simulated \in {"untried", "rejected"}
    /\ IF w = "w1"
       THEN phase[w] = "idle" \/ (~managed /\ phase[w] \in {"failed", "cancelled"})
       ELSE managed /\ phase[w] = "idle" /\ phase["w1"] \in {"running", "written"}
    /\ cancelled' = cancelled \ {w}
    /\ captured' = [captured EXCEPT ![w] = revision]
    /\ SetPhase(w, IF db = "simulated" THEN "creating" ELSE "ready")
    /\ UNCHANGED <<managed, db, revision, disk, simulated>>

\* spawn_login uses non-recursive DirBuilder::create on the account path.
\* AlreadyExists returns before a new process or login entry is installed.
CreateProfile ==
    /\ phase["w1"] = "creating"
    /\ IF disk = "absent"
       THEN /\ disk' = "empty" /\ SetPhase("w1", "ready")
       ELSE /\ UNCHANGED disk /\ SetPhase("w1", "failed")
    /\ UNCHANGED <<managed, db, revision, captured, cancelled, simulated>>

\* spawn_login_in starts a child in this account's directory.
Spawn(w) ==
    /\ phase[w] = "ready"
    /\ SetPhase(w, "running")
    /\ UNCHANGED <<managed, db, revision, disk, captured, cancelled, simulated>>

\* External harness effect. Each native_id supplied to Switcher is accurate
\* for that harness's own write. Neither child owns a private staging area.
WriteProfile(w) ==
    /\ phase[w] = "running"
    /\ disk' = Identity(w)
    /\ SetPhase(w, "written")
    /\ UNCHANGED <<managed, db, revision, captured, cancelled, simulated>>

\* poll_login observes a successful exit via Process::poll.
PollSuccess(w) ==
    /\ ServiceFree /\ phase[w] = "written"
    /\ SetPhase(w, "polled")
    /\ UNCHANGED <<managed, db, revision, disk, captured, cancelled, simulated>>

\* finish checks the captured account_revision. Only a matching revision
\* reaches upsert_account. remember_closed retains both terminal results.
Finish(w) ==
    /\ phase[w] = "polled"
    /\ IF captured[w] = revision
       THEN /\ db' = Identity(w) /\ revision' = revision + 1
            /\ SetPhase(w, "completed")
       ELSE /\ UNCHANGED <<db, revision>> /\ SetPhase(w, "stale")
    /\ UNCHANGED <<managed, disk, captured, cancelled, simulated>>

\* Unsuccessful exit before a write. poll_login skips finish.
PollFailure ==
    /\ ~managed /\ phase["w1"] = "running"
    /\ SetPhase("w1", "failed")
    /\ UNCHANGED <<managed, db, revision, disk, captured, cancelled, simulated>>

\* login records cancellation and queues Process::cancel. The child
\* remains live until cleanup. Neither step removes the profile.
Cancel(w) ==
    /\ ServiceFree /\ phase[w] = "running"
    /\ SetPhase(w, "stopping")
    /\ cancelled' = cancelled \cup {w}
    /\ UNCHANGED <<managed, db, revision, disk, captured, simulated>>

Reap(w) ==
    /\ phase[w] = "stopping"
    /\ SetPhase(w, "cancelled")
    /\ UNCHANGED <<managed, db, revision, disk, captured, cancelled, simulated>>

Done ==
    /\ \/ simulated = "completed"
       \/ (phase["w1"] \in Closed /\ phase["w2"] \in Closed \cup {"idle"} /\ managed)
       \/ (~managed /\ phase["w1"] = "completed")
    /\ UNCHANGED vars

Next ==
    \/ \E w \in Workers : Start(w)
    \/ CreateProfile
    \/ \E w \in Workers : Spawn(w)
    \/ \E w \in Workers : PollSuccess(w)
    \/ \E w \in Workers : Finish(w)
    \/ \E w \in Workers : WriteProfile(w)
    \/ PollFailure
    \/ \E w \in Workers : Cancel(w)
    \/ \E w \in Workers : Reap(w)
    \/ TrySimulated
    \/ FinishSimulated
    \/ Done

\* After failure only Start("w1") can advance, then only CreateProfile.
\* Weak fairness rules out waiting forever at either step.
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

TypeOK ==
    /\ managed \in BOOLEAN
    /\ db \in {"simulated", "original", "id1", "id2"}
    /\ revision \in 1..2
    /\ disk \in {"absent", "empty", "original", "id1", "id2"}
    /\ phase \in [Workers -> Closed \cup Live \cup {"idle", "creating", "ready", "polled"}]
    /\ cancelled \subseteq Workers
    /\ captured \in [Workers -> 0..2]
    /\ simulated \in {"untried", "rejected", "pending", "completed"}

NoCancelledOrStaleCommit ==
    \A w \in Workers :
        db = Identity(w) =>
            /\ w \notin cancelled
            /\ phase[w] = "completed"
            /\ captured[w] = revision - 1

SimulatedNeverReplacesManaged ==
    managed => (db /= "simulated" /\ simulated \notin {"pending", "completed"})

SingleProfileWriter ==
    ~(phase["w1"] \in Live /\ phase["w2"] \in Live)

\* Check durable disagreement after all requests close, allowing a write
\* to precede its own commit while a harness login is pending.
ProfileMatchesCommittedIdentity ==
    (db /= "simulated" /\ (\A w \in Workers : phase[w] \in Closed \cup {"idle"}))
        => disk = db

FailedSimulatedConversionRetryable ==
    (~managed /\ phase["w1"] \in {"failed", "cancelled"}) ~> (db /= "simulated")

====
