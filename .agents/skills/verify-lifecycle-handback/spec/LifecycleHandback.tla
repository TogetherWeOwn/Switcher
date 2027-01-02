---- MODULE LifecycleHandback ----
(*
 * crates/switcher-control/src/{lifecycle,codex,lib}.rs
 * Sync commit 99e6ae7807d659045b292a67474ac86b6ebd484c
 *
 * One lifecycle caller. Each publication, unlink and SQLite commit is a
 * separate step. A crash loses the call stack and releases lifecycle.lock.
 * Fingerprints have one expected value per path for this fixed build.
 *)
VARIABLES pc, s
vars == <<pc, s>>

Plan == {"binary", "shimBin", "shim", "unit"}
Links == {"shim", "link"}
Paths == Plan \cup Links
Configs == {"clean", "legacy", "managed"}

Init ==
    \E config \in Configs :
        LET layouts == CASE config = "legacy" -> {Paths}
                         [] config = "managed" -> {Plan}
                         [] OTHER -> {{}, Plan}
        IN  \E initial \in layouts :
            /\ pc = IF initial = {} THEN "install" ELSE "ready"
            /\ s = [disk |-> [p \in Paths |-> IF p \in initial THEN "match" ELSE "absent"],
                    manifest |-> initial, pending |-> {}, user |-> "none",
                    config |-> config, legacyCopy |-> FALSE,
                    auth |-> IF config = "clean" THEN "absent" ELSE "complete",
                    preserved |-> FALSE, marker |-> FALSE, sql |-> FALSE,
                    backup |-> "clean", suspended |-> {}, retry |-> FALSE]

Matches == {p \in Paths : s.disk[p] = "match"}
Missing == {p \in Paths : s.disk[p] = "absent"}
Owned == Matches \cap s.manifest

\* A user can replace one destination between calls, including before recovery.
\* Keep the path as an independent witness even if Switcher changes disk.
UserEdit ==
    /\ pc \in {"ready", "handed", "retryInstall"}
    /\ s.user = "none" /\ s.config = "clean"
    /\ (pc /= "retryInstall" \/ ~s.sql)
    /\ (pc /= "handed" \/ s.backup = "clean")
    /\ \E p \in (IF pc = "ready" THEN Paths ELSE IF pc = "retryInstall" THEN {"shimBin", "shim"} ELSE {"shim"}) :
           s' = [s EXCEPT !.disk[p] = "user", !.user = p]
    /\ UNCHANGED pc

\* lock_and_recover: an install journal lists only previously unowned paths.
Leftovers == (s.pending \cap Matches) \ s.manifest
FirstFile(paths) ==
    IF "link" \in paths THEN "link"
    ELSE IF "unit" \in paths THEN "unit"
    ELSE IF "binary" \in paths THEN "binary"
    ELSE IF "shim" \in paths THEN "shim"
    ELSE "shimBin"

RecoverFile ==
    /\ pc \in {"retryInstall", "recovering"} /\ Leftovers /= {}
    /\ s' = [s EXCEPT !.disk[FirstFile(Leftovers)] = "absent"]
    /\ pc' = "recovering"

ClearJournal ==
    /\ pc \in {"retryInstall", "recovering"} /\ Leftovers = {}
    /\ s' = [s EXCEPT !.pending = {}]
    /\ pc' = "install"

\* install: preflight every destination before publishing install.pending.
PlanInstall ==
    /\ (pc = "install" \/ (pc = "ready" /\ s.user \in Plan)) /\ ~s.marker
    /\ IF Plan \subseteq (Owned \cup Missing)
       THEN /\ s' = [s EXCEPT !.pending = Plan \ s.manifest]
            /\ pc' = "binary"
       ELSE /\ pc' = "conflict" /\ UNCHANGED s

PublishFile ==
    /\ pc \in Plan
    /\ s' = [s EXCEPT !.disk[pc] = "match"]
    /\ pc' = CASE pc = "binary" -> "shimBin"
               [] pc = "shimBin" -> "shim"
               [] pc = "shim" -> "unit"
               [] OTHER -> "saveInstall"

SaveInstall ==
    /\ pc = "saveInstall"
    /\ s' = [s EXCEPT !.manifest = @ \cup Plan]
    /\ pc' = "clear"

FinishInstall ==
    /\ pc = "clear"
    /\ s' = [s EXCEPT !.pending = {}, !.retry = FALSE]
    /\ pc' = IF s.retry \/ s.sql THEN "done" ELSE "ready"

\* Service::ensure_running gates autostart, but exempts hand-back requests.
CanRun == ~s.sql
AutostartStatus ==
    IF s.manifest = {} THEN "NotInstalled"
    ELSE IF "unit" \notin Owned THEN "Modified"
    ELSE IF "link" \in Owned THEN "Enabled"
    ELSE IF "link" \notin s.manifest /\ "link" \in Missing THEN "Disabled"
    ELSE "Modified"

Enable ==
    /\ pc \in {"ready", "retryEnable"} /\ CanRun /\ ~s.marker
    /\ s.manifest /= {}
    /\ IF AutostartStatus = "Modified"
       THEN /\ pc' = (IF s.retry THEN "modified" ELSE "conflict") /\ UNCHANGED s
       ELSE /\ s' = [s EXCEPT !.disk["link"] = "match"]
            /\ pc' = "saveEnable"

SaveEnable ==
    /\ pc = "saveEnable"
    /\ s' = [s EXCEPT !.manifest = @ \cup {"link"}, !.retry = FALSE]
    /\ pc' = IF s.retry THEN "done" ELSE "enabled"

Disable ==
    /\ pc \in {"enabled", "retryDisable"} /\ CanRun /\ ~s.marker
    /\ "link" \in s.manifest
    /\ "link" \in (Owned \cup Missing)
    /\ s' = [s EXCEPT !.disk["link"] = "absent"]
    /\ pc' = "saveDisable"

SaveDisable ==
    /\ pc = "saveDisable"
    /\ s' = [s EXCEPT !.manifest = @ \ {"link"}, !.retry = FALSE]
    /\ pc' = "done"

\* With no entry, disabling skips unlink and republishes the same manifest.
DisableUnrecorded ==
    /\ pc = "modified" /\ "link" \notin s.manifest
    /\ pc' = "stillModified"
    /\ UNCHANGED s

\* hand_back snapshots matching links and the original configuration.
\* If hand-back.json exists the retry returns its saved outcome immediately.
BeginHandBack ==
    /\ pc \in {"ready", "retryHand"} /\ s.manifest /= {}
    /\ IF s.marker
       THEN /\ pc' = "commitHand" /\ UNCHANGED s
       ELSE /\ s' = [s EXCEPT !.suspended = Owned \cap Links, !.backup = s.config]
            /\ pc' = CASE s.config = "legacy" -> "copyLegacy"
                       [] s.config = "managed" -> "cleanConfig"
                       [] OTHER -> "login"

\* remove_legacy saves a sidecar before editing config.toml. restore_config
\* removes a managed block directly. A retry sees the current configuration.
CopyLegacy ==
    /\ pc = "copyLegacy"
    /\ s' = [s EXCEPT !.legacyCopy = TRUE]
    /\ pc' = "cleanConfig"

CleanConfig ==
    /\ pc = "cleanConfig"
    /\ s' = [s EXCEPT !.config = "clean"]
    /\ pc' = "login"

\* setup::hand_back tests only whether auth.json is a regular file.
PreserveExisting ==
    /\ pc = "login" /\ s.auth /= "absent"
    /\ s' = [s EXCEPT !.preserved = TRUE]
    /\ pc' = "removeLinks"

CreateLogin ==
    /\ pc = "login" /\ s.auth = "absent"
    /\ s' = [s EXCEPT !.auth = "empty"]
    /\ pc' = "write"

\* write_all may need more than one write. Process death skips error cleanup.
ShortWrite ==
    /\ pc = "write"
    /\ s' = [s EXCEPT !.auth = "partial"]
    /\ pc' = "writeRest"

FinishWrite ==
    /\ pc \in {"write", "writeRest"}
    /\ s' = [s EXCEPT !.auth = "complete"]
    /\ pc' = "sync"

SyncLogin ==
    /\ pc = "sync"
    /\ pc' = "removeLinks"
    /\ UNCHANGED s

ToRemove == s.suspended \cap Matches
RemoveLink ==
    /\ pc = "removeLinks" /\ ToRemove /= {}
    /\ LET p == IF "shim" \in ToRemove THEN "shim" ELSE "link"
       IN s' = [s EXCEPT !.disk[p] = "absent"]
    /\ UNCHANGED pc

\* The in-memory backup and suspended paths now belong to hand-back.json.
WriteMarker ==
    /\ pc = "removeLinks" /\ ToRemove = {}
    /\ s' = [s EXCEPT !.marker = TRUE]
    /\ pc' = "saveHand"

SaveHand ==
    /\ pc = "saveHand"
    /\ s' = [s EXCEPT !.manifest = @ \ s.suspended]
    /\ pc' = "commitHand"

CommitHand ==
    /\ pc = "commitHand"
    /\ s' = [s EXCEPT !.sql = TRUE, !.retry = FALSE]
    /\ pc' = IF s.retry THEN "done" ELSE "handed"

\* reenable: backup is present only if hand-back changed config.toml.
\* A mismatched fingerprint calls install_config. A restored legacy block
\* lacks the inline backup marker, while a managed block is already valid.
BeginReenable ==
    /\ pc \in {"handed", "retryResume"}
    /\ pc' = IF ~s.marker THEN "commitResume"
             ELSE IF s.backup = "clean" THEN "restoreLinks"
             ELSE IF s.config = "clean" THEN "restoreConfig"
             ELSE "installConfig"
    /\ UNCHANGED s

RestoreConfig ==
    /\ pc = "restoreConfig"
    /\ s' = [s EXCEPT !.config = s.backup]
    /\ pc' = "restoreLinks"

InstallConfig ==
    /\ pc = "installConfig"
    /\ pc' = IF s.config = "legacy" THEN "configConflict" ELSE "restoreLinks"
    /\ UNCHANGED s

ToRestore == s.suspended \cap Missing
RestoreLink ==
    /\ pc = "restoreLinks" /\ ToRestore /= {}
    /\ LET p == IF "link" \in ToRestore THEN "link" ELSE "shim"
       IN s' = [s EXCEPT !.disk[p] = "match"]
    /\ UNCHANGED pc

SaveResume ==
    /\ pc = "restoreLinks" /\ ToRestore = {}
    /\ s' = [s EXCEPT !.manifest = @ \cup (s.suspended \cap Matches)]
    /\ pc' = "deleteMarker"

WithoutMarker == [s EXCEPT !.marker = FALSE, !.backup = "clean",
                             !.suspended = {}, !.preserved = FALSE]

DeleteMarker ==
    /\ pc = "deleteMarker"
    /\ s' = WithoutMarker
    /\ pc' = "commitResume"

CommitResume ==
    /\ pc = "commitResume"
    /\ s' = [s EXCEPT !.sql = FALSE, !.retry = FALSE]
    /\ pc' = "done"

\* CLI uninstall and install never write the service setting. Exercise
\* uninstall after hand-back or directly from a clean configuration.
BeginUninstall ==
    /\ pc \in {"ready", "handed", "retryUninstall"}
    /\ (pc /= "ready" \/ s.config = "clean")
    /\ pc' = "uninstall"
    /\ UNCHANGED s

UnlinkOwned ==
    /\ pc = "uninstall" /\ Owned /= {}
    /\ s' = [s EXCEPT !.disk[FirstFile(Owned)] = "absent"]
    /\ UNCHANGED pc

RemoveMarker ==
    /\ pc = "uninstall" /\ Owned = {}
    /\ s' = WithoutMarker
    /\ pc' = "deleteManifest"

RemoveManifest ==
    /\ pc = "deleteManifest"
    /\ s' = [s EXCEPT !.manifest = {}, !.retry = FALSE]
    /\ pc' = "install"

\* A mutation after CLI reinstall reaches ensure_running, even though
\* GET /api/handback reports no marker.
CheckService ==
    /\ pc = "done" /\ s.manifest /= {} /\ ~s.marker /\ ~CanRun
    /\ pc' = "blocked"
    /\ UNCHANGED s

InstallSteps == Plan \cup {"saveInstall", "clear"}
HandSteps == {"copyLegacy", "cleanConfig", "login", "write", "writeRest",
              "sync", "removeLinks", "saveHand", "commitHand"}
ResumeSteps == {"restoreConfig", "installConfig", "restoreLinks",
                "deleteMarker", "commitResume"}
UninstallSteps == {"uninstall", "deleteManifest"}
Interrupted == {"retryInstall", "retryEnable", "retryDisable", "retryHand",
                "retryResume", "retryUninstall"}
Idle == {"ready", "handed", "enabled", "done", "blocked", "conflict",
         "modified", "stillModified", "configConflict"}

Crash ==
    /\ ~s.retry /\ s.user = "none"
    /\ pc \in InstallSteps \cup HandSteps \cup ResumeSteps \cup UninstallSteps
              \cup {"saveEnable", "saveDisable"}
    /\ pc' = CASE pc \in InstallSteps -> "retryInstall"
               [] pc \in HandSteps -> "retryHand"
               [] pc \in ResumeSteps -> "retryResume"
               [] pc \in UninstallSteps -> "retryUninstall"
               [] pc = "saveEnable" -> "retryEnable"
               [] OTHER -> "retryDisable"
    /\ s' = [s EXCEPT !.retry = TRUE,
                       !.preserved = s.marker /\ s.preserved,
                       !.backup = IF s.marker THEN @ ELSE "clean",
                       !.suspended = IF s.marker THEN @ ELSE {}]

\* Retry after a conflict, with no outside repair.
Retry ==
    /\ pc \in {"modified", "stillModified", "configConflict"}
    /\ pc' = IF pc = "configConflict" THEN "retryResume" ELSE "retryEnable"
    /\ UNCHANGED s

Done == pc \in Idle /\ UNCHANGED vars

Next ==
    \/ UserEdit \/ RecoverFile \/ ClearJournal \/ PlanInstall \/ PublishFile
    \/ SaveInstall \/ FinishInstall \/ Enable \/ SaveEnable \/ Disable \/ SaveDisable \/ DisableUnrecorded
    \/ BeginHandBack \/ CopyLegacy \/ CleanConfig \/ PreserveExisting
    \/ CreateLogin \/ ShortWrite \/ FinishWrite \/ SyncLogin \/ RemoveLink
    \/ WriteMarker \/ SaveHand \/ CommitHand \/ BeginReenable \/ RestoreConfig
    \/ InstallConfig \/ RestoreLink \/ SaveResume \/ DeleteMarker \/ CommitResume
    \/ BeginUninstall \/ UnlinkOwned \/ RemoveMarker \/ RemoveManifest
    \/ CheckService \/ Crash \/ Retry \/ Done

\* While a retry is pending, only recovery steps and one user edit can run.
\* Weak fairness rules out idling forever instead of retrying.
Recover == s.retry /\ Next
Spec == Init /\ [][Next]_vars /\ WF_vars(Recover)

TypeOK ==
    /\ pc \in Idle \cup Interrupted \cup InstallSteps \cup HandSteps \cup ResumeSteps
              \cup UninstallSteps \cup {"install", "recovering", "saveEnable", "saveDisable"}
    /\ s.disk \in [Paths -> {"match", "absent", "user"}]
    /\ s.manifest \subseteq Paths /\ s.pending \subseteq Plan
    /\ s.user \in Paths \cup {"none"}
    /\ s.config \in Configs /\ s.backup \in Configs /\ s.suspended \subseteq Links
    /\ s.auth \in {"absent", "empty", "partial", "complete"}
    /\ s.legacyCopy \in BOOLEAN /\ s.preserved \in BOOLEAN
    /\ s.marker \in BOOLEAN /\ s.sql \in BOOLEAN /\ s.retry \in BOOLEAN

NoNonOwnedOverwrite == s.user /= "none" => s.disk[s.user] = "user"

AuthJsonNeverPartialPreserved ==
    s.preserved => s.auth \notin {"empty", "partial"}

HandBackFsSqliteAgreement ==
    (s.manifest /= {} /\ pc \in (Idle \cup Interrupted)) => (s.marker = s.sql)

\* A genuine user replacement can require manual intervention. Success
\* here means the operation returns, with separate rules for data integrity.
CrashRecoveryConverges == (s.retry /\ s.user = "none") ~> (~s.retry \/ s.user /= "none")
====
