---- MODULE UsageAccounting ----
EXTENDS Naturals

(*
 * Faithful model of Switcher's streaming usage ingestion, device identity
 * deduplication, and quota pool forecasting.
 *
 * Code covered (sync commit 99e6ae7807d659045b292a67474ac86b6ebd484c):
 *   - crates/switcher-control/src/usage.rs (Archive::import_file, read_line,
 *       parse_claude, Archive::insights_json, Archive::forecast_json,
 *       Service::device, Service::usage)
 *)

VARIABLES
    fileState,      \* "partial" | "final" | "unterminated"
    device,         \* "local" | "laptop" (tokens.device setting)
    localCkpt,      \* "none" | "partial" | "final" | "unterminated"
    localCaughtUp,  \* BOOLEAN: file_checkpoints.caught_up for "local"
    localRows,      \* 0..2: usage_records count under computer = "local"
    localVal,       \* "none" | "partial" | "final": archived payload under "local"
    localRescanned, \* BOOLEAN: whether a checkpoint-hit rescan ran on "local"
    laptopCkpt,     \* "none" | "partial" | "final" | "unterminated"
    laptopCaughtUp, \* BOOLEAN: file_checkpoints.caught_up for "laptop"
    laptopRows,     \* 0..2: usage_records count under computer = "laptop"
    laptopVal,      \* "none" | "partial" | "final": archived payload under "laptop"
    eofIngested,    \* BOOLEAN: whether an unterminated EOF JSONL line was ingested
    a2Observed,     \* BOOLEAN: whether active bound account a2 has observed usage (a1 is observed)
    forecast        \* "none" | "partial" | "complete": latest GET /api/insights/limits pool forecast

vars == <<fileState, device, localCkpt, localCaughtUp, localRows, localVal,
          localRescanned, laptopCkpt, laptopCaughtUp, laptopRows, laptopVal,
          eofIngested, a2Observed, forecast>>

Init ==
    /\ fileState = "partial"
    /\ device = "local"
    /\ localCkpt = "none"
    /\ localCaughtUp = FALSE
    /\ localRows = 0
    /\ localVal = "none"
    /\ localRescanned = FALSE
    /\ laptopCkpt = "none"
    /\ laptopCaughtUp = FALSE
    /\ laptopRows = 0
    /\ laptopVal = "none"
    /\ eofIngested = FALSE
    /\ a2Observed = FALSE
    /\ forecast = "none"

\* Claude harness appends the final newline-terminated assistant chunk with the
\* same (message.id, requestId) key and full tokens + costUSD.
AppendFinalChunk ==
    /\ fileState = "partial"
    /\ device = "local"
    /\ fileState' = "final"
    /\ UNCHANGED <<device, localCkpt, localCaughtUp, localRows, localVal,
                   localRescanned, laptopCkpt, laptopCaughtUp, laptopRows,
                   laptopVal, eofIngested, a2Observed, forecast>>

\* Harness writes a trailing JSONL line at EOF without a trailing newline '\n'.
\* read_line() returns (len, false), so import_file() breaks without parsing it
\* and records caught_up = 0.
WriteUnterminatedEof ==
    /\ fileState = "partial"
    /\ device = "local"
    /\ fileState' = "unterminated"
    /\ UNCHANGED <<device, localCkpt, localCaughtUp, localRows, localVal,
                   localRescanned, laptopCkpt, laptopCaughtUp, laptopRows,
                   laptopVal, eofIngested, a2Observed, forecast>>

\* PUT /api/tokens/device (Service::device) renames tokens.device from "local" to "laptop"
\* after local usage has been archived. Existing rows in file_checkpoints and usage_records
\* remain keyed under "local".
RenameDevice ==
    /\ device = "local"
    /\ localRows = 1
    /\ fileState = "partial"
    /\ device' = "laptop"
    /\ UNCHANGED <<fileState, localCkpt, localCaughtUp, localRows, localVal,
                   localRescanned, laptopCkpt, laptopCaughtUp, laptopRows,
                   laptopVal, eofIngested, a2Observed, forecast>>

\* POST /api/tokens/refresh (Service::usage -> Archive::import_file) when the file
\* is unchanged and caught_up = 1 for the active device: file_checkpoints hits and
\* returns early with 0 added records.
RescanSameDeviceCached ==
    /\ device = "local"
    /\ localCkpt = fileState
    /\ localCaughtUp
    /\ ~localRescanned
    /\ localRescanned' = TRUE
    /\ UNCHANGED <<fileState, device, localCkpt, localCaughtUp, localRows, localVal,
                   laptopCkpt, laptopCaughtUp, laptopRows, laptopVal, eofIngested,
                   a2Observed, forecast>>

\* POST /api/tokens/refresh (Service::usage -> Archive::import_file) on checkpoint miss.
\* Scans from byte 0 using read_line():
\*   - Complete lines insert with ON CONFLICT(computer, provider, record_key) DO NOTHING.
\*     Same-device rescans never double-count, but a final Claude streaming chunk with
\*     the same (message.id, requestId) is silently discarded after the partial chunk.
\*   - An unterminated EOF line causes read_line() to return complete = FALSE, leaving
\*     eofIngested = FALSE and caught_up = FALSE (0).
RefreshTokens ==
    IF device = "local" THEN
        /\ localCkpt /= fileState
        /\ localCkpt' = fileState
        /\ localCaughtUp' = (fileState /= "unterminated")
        /\ localRows' = IF localRows = 0 THEN 1 ELSE localRows
        /\ localVal' = IF localVal = "none" THEN "partial" ELSE localVal
        /\ UNCHANGED <<fileState, device, localRescanned, laptopCkpt, laptopCaughtUp,
                       laptopRows, laptopVal, eofIngested, a2Observed, forecast>>
    ELSE
        /\ laptopCkpt /= fileState
        /\ laptopCkpt' = fileState
        /\ laptopCaughtUp' = (fileState /= "unterminated")
        /\ laptopRows' = IF laptopRows = 0 THEN 1 ELSE laptopRows
        /\ laptopVal' = IF laptopVal = "none" THEN "partial" ELSE laptopVal
        /\ UNCHANGED <<fileState, device, localCkpt, localCaughtUp, localRows, localVal,
                       localRescanned, eofIngested, a2Observed, forecast>>

\* Active bound account a2 receives a quota observation (a2.usage.parts() becomes Some).
ObserveAccount2 ==
    /\ ~a2Observed
    /\ a2Observed' = TRUE
    /\ UNCHANGED <<fileState, device, localCkpt, localCaughtUp, localRows, localVal,
                   localRescanned, laptopCkpt, laptopCaughtUp, laptopRows, laptopVal,
                   eofIngested, forecast>>

\* GET /api/insights/limits (Service::usage -> Archive::forecast_json).
\* Service::usage builds keys only for active bound accounts with a.usage.parts().is_some().
\* When a2 is Unknown (~a2Observed), a2 is omitted from keys, so forecast_json evaluates
\* accounts == obs_cnt (1 == 1) as TRUE and publishes a non-null partial pool remaining sum.
QueryLimitsForecast ==
    IF ~a2Observed THEN
        /\ forecast /= "partial"
        /\ forecast' = "partial"
        /\ UNCHANGED <<fileState, device, localCkpt, localCaughtUp, localRows, localVal,
                       localRescanned, laptopCkpt, laptopCaughtUp, laptopRows, laptopVal,
                       eofIngested, a2Observed>>
    ELSE
        /\ forecast /= "complete"
        /\ forecast' = "complete"
        /\ UNCHANGED <<fileState, device, localCkpt, localCaughtUp, localRows, localVal,
                       localRescanned, laptopCkpt, laptopCaughtUp, laptopRows, laptopVal,
                       eofIngested, a2Observed>>

\* Quiescent stuttering step so valid end states satisfy NoDeadlock.
Done ==
    /\ UNCHANGED vars

Next ==
    \/ AppendFinalChunk
    \/ WriteUnterminatedEof
    \/ RenameDevice
    \/ RescanSameDeviceCached
    \/ RefreshTokens
    \/ ObserveAccount2
    \/ QueryLimitsForecast
    \/ Done

Fairness ==
    /\ WF_vars(RefreshTokens)

Spec == Init /\ [][Next]_vars /\ Fairness

\* ---- Safety Invariants ----

TypeOK ==
    /\ fileState \in {"partial", "final", "unterminated"}
    /\ device \in {"local", "laptop"}
    /\ localCkpt \in {"none", "partial", "final", "unterminated"}
    /\ localCaughtUp \in BOOLEAN
    /\ localRows \in 0..2
    /\ localVal \in {"none", "partial", "final"}
    /\ localRescanned \in BOOLEAN
    /\ laptopCkpt \in {"none", "partial", "final", "unterminated"}
    /\ laptopCaughtUp \in BOOLEAN
    /\ laptopRows \in 0..2
    /\ laptopVal \in {"none", "partial", "final"}
    /\ eofIngested \in BOOLEAN
    /\ a2Observed \in BOOLEAN
    /\ forecast \in {"none", "partial", "complete"}

\* HOLDS: Re-refreshing the same file under the same device identity never
\* double-counts records (file_checkpoints + ON CONFLICT DO NOTHING).
SameDeviceRescanIdempotent ==
    /\ localRows <= 1
    /\ laptopRows <= 1

\* BREAKS: Renaming tokens.device and refreshing misses file_checkpoints and
\* re-inserts every local record under the new computer name, double-counting totals.
ExactOnceAcrossDeviceRename ==
    localRows + laptopRows <= 1

\* BREAKS: Ingesting a partial Claude streaming chunk and then the final chunk
\* discards the final tokens and cost via ON CONFLICT DO NOTHING.
FinalStreamingUsagePreserved ==
    /\ (localCkpt = "final") => (localVal = "final")
    /\ (laptopCkpt = "final") => (laptopVal = "final")

\* BREAKS: GET /api/insights/limits publishes a non-null pool remaining sum while
\* an active bound account still has Unknown usage.
PoolForecastRequiresAllActiveObserved ==
    forecast /= "partial"

\* ---- Liveness Property ----

\* BREAKS: Complete newline-terminated lines are eventually ingested under fair
\* refreshes, but a final JSONL line without trailing '\n' stays un-ingested
\* with caught_up = 0 forever across refreshes.
AllWrittenRecordsEventuallyIngested ==
    /\ []((fileState \in {"partial", "final"}) => <>(localRows >= 1 \/ laptopRows >= 1))
    /\ []((fileState = "unterminated") => <>(eofIngested))

====
