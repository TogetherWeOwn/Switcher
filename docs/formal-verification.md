# Formal verification of Switcher

This document records the TLA+ formal verification models, plain-English `/statechart` diagrams, and empirical Rust counterexample replays created at sync commit `285e8d933689f44a1921c5e792fd46fe18272565`.

Each high-stakes subsystem has one project-local verification skill under `.agents/skills/`. Findings remain findings in the models and empirical replays rather than weakening any invariant or altering product code silently.

## Subsystem summary

| Subsystem | Skill | TLC states | Chart states / arrows | Holding rules | Broken safety / liveness rules |
| --- | --- | --- | --- | --- | --- |
| Account selection and policy | [verify-account-selection](../.agents/skills/verify-account-selection/SKILL.md) | 120 | 10 / 19 | `TypeOK`, `HandPickMatchesActive`, `ManualHoldRespected`, `NoDeadlock` | `ActiveAccountHealthy`, `NoDeletedAccountResurrection`, `NoStaleObsAfterFailover`, `EventuallySwitchesWhenEligible` |
| Banked reset journal | [verify-reset-journal](../.agents/skills/verify-reset-journal/SKILL.md) | 281 | 10 / 19 | `TypeOK`, `TerminalReceiptImmutable`, `SameKeyNeverDoubleConsumes`, `NoDeadlock` | `AtMostOnceConsumePerNativeCredit`, `NoConsumeAfterAccountRemovedOrHandedBack`, `PendingReservationEventuallyResolves` |
| Enrollment and profile isolation | [verify-enrollment-profile](../.agents/skills/verify-enrollment-profile/SKILL.md) | 123 | 14 / 18 | `TypeOK`, `NoCancelledOrStaleCommit`, `SimulatedNeverReplacesManaged`, `NoDeadlock` | `SingleProfileWriter`, `ProfileMatchesCommittedIdentity`, `FailedSimulatedConversionRetryable` |
| Lifecycle and hand-back | [verify-lifecycle-handback](../.agents/skills/verify-lifecycle-handback/SKILL.md) | 482 | 10 / 20 | `TypeOK`, `NoNonOwnedOverwrite`, `NoDeadlock` | `AuthJsonNeverPartialPreserved`, `HandBackFsSqliteAgreement`, `CrashRecoveryConverges` |
| Control auth and remote pairing | [verify-control-remote-auth](../.agents/skills/verify-control-remote-auth/SKILL.md) | 34 | 17 / 18 | `TypeOK`, `SyncRevokedRequestRejected`, `NoDeadlock` | `TailnetDisableBlocksTailnetDevice`, `RevokedSessionNeverCommits`, `NoOrphanedPeerOnTimeout`, `PhoneKeepsTokenOnStaleAccount`, `UseHostEventuallyReachesHost` |
| Usage accounting and forecasting | [verify-usage-accounting](../.agents/skills/verify-usage-accounting/SKILL.md) | 85 | 12 / 13 | `TypeOK`, `SameDeviceRescanIdempotent`, `NoDeadlock` | `PoolForecastRequiresAllActiveObserved`, `FinalStreamingUsagePreserved`, `ExactOnceAcrossDeviceRename`, `AllWrittenRecordsEventuallyIngested` |

Total across all six subsystems: 1,125 distinct model states checked, 21 holding rules verified (each also proven able to fail under a scratch mutation of its guard), and 22 findings (16 safety, 6 liveness).

## Empirical counterexample replays

Nineteen Rust integration tests replay TLC counterexamples step by step against the real `switcher-core` and `switcher-control` crates. They are marked `#[ignore]` so `cargo test --workspace --locked` remains green while unfixed findings reproduce deterministically on demand.

Run all empirical replays:

```bash
cargo test --workspace --locked --no-fail-fast --test formal_counterexamples -- --ignored --test-threads=1
```

| Test | File | Subsystem / rule | Observed failure at sync commit |
| --- | --- | --- | --- |
| `f1_stale_upsert_resurrects_deleted_account` | `crates/switcher-core/tests/formal_counterexamples.rs` | `AccountSelection` / `NoDeletedAccountResurrection` | `upsert_account` returns `Ok(Revision(4))` and recreates deleted `a1`. |
| `f3_active_account_marked_needs_relogin_remains_selected` | `crates/switcher-core/tests/formal_counterexamples.rs` | `AccountSelection` / `ActiveAccountHealthy` | `read_launch_snapshot` keeps `needs_relogin` account `a1` active. |
| `f5_pre_failover_observation_accepted_by_core` | `crates/switcher-core/tests/formal_counterexamples.rs` | `AccountSelection` / `NoStaleObsAfterFailover` | `record_observation` returns `Ok(true)` for pre-failover revision. |
| `s1_f6_retry_at_discarded_leaves_exhausted_primary_active` | `crates/switcher-control/tests/formal_counterexamples.rs` | `AccountSelection` / `EventuallySwitchesWhenEligible` | Primary `a1` stays active after standby cooldown expires. |
| `s2_pending_reset_after_rpc_error_permanently_blocks_account` | `crates/switcher-control/tests/formal_counterexamples.rs` | `ResetJournal` / `PendingReservationEventuallyResolves` | Retry fails with `400 "pending reset or spent credit"` forever. |
| `s2_aliased_profile_import_creates_duplicate_account` | `crates/switcher-control/tests/formal_counterexamples.rs` | `ResetJournal` / `AtMostOnceConsumePerNativeCredit` | Importing the managed profile directory creates a second distinct account ID. |
| `s3_concurrent_managed_reauth_spawns_two_writers_on_same_profile` | `crates/switcher-control/tests/formal_counterexamples.rs` | `EnrollmentProfile` / `SingleProfileWriter` | Second managed login spawns concurrently against the same profile directory. |
| `s3_failed_simulated_conversion_blocks_retry` | `crates/switcher-control/tests/formal_counterexamples.rs` | `EnrollmentProfile` / `FailedSimulatedConversionRetryable` | Retry fails permanently with `500 "File exists (os error 17)"`. |
| `s4_handback_uninstall_reinstall_leaves_sqlite_split_brain` | `crates/switcher-control/tests/formal_counterexamples.rs` | `LifecycleHandback` / `HandBackFsSqliteAgreement` | `GET /api/handback` reports `false`, while mutations fail with `409`. |
| `s4_autostart_crash_between_symlink_and_manifest_wedges_modified` | `crates/switcher-control/tests/formal_counterexamples.rs` | `LifecycleHandback` / `CrashRecoveryConverges` | Enable fails with `409` and disable leaves status `"Modified"`. |
| `s4_truncated_auth_json_preserved_on_handback_retry` | `crates/switcher-control/tests/formal_counterexamples.rs` | `LifecycleHandback` / `AuthJsonNeverPartialPreserved` | Retry classifies 0-byte `auth.json` as `"Preserved"` instead of copying login. |
| `s5_tailnet_disable_bypassed_via_local_peer_path` | `crates/switcher-control/tests/formal_counterexamples.rs` | `ControlRemoteAuth` / `TailnetDisableBlocksTailnetDevice` | Tailnet-paired peer receives `200 OK` on `/phone/api/peer/local/api/remote`. |
| `s5_revoked_session_deferred_job_still_commits` | `crates/switcher-control/tests/formal_counterexamples.rs` | `ControlRemoteAuth` / `RevokedSessionNeverCommits` | Deferred refresh returns `200 OK` and increments `quota_revision` after revocation. |
| `s5_self_pair_deadlocks_and_persists_orphaned_peer` | `crates/switcher-control/tests/formal_counterexamples.rs` | `ControlRemoteAuth` / `NoOrphanedPeerOnTimeout` | Timed-out self-pair leaves an active orphaned peer device in SQLite. |
| `s5_use_host_on_stalls_in_fallback_one` | `crates/switcher-control/tests/formal_counterexamples.rs` | `ControlRemoteAuth` / `UseHostEventuallyReachesHost` | Mode stays `Fallback { successes: 1 }` and `GET /api/remote/fleet` returns `409`. |
| `s6_device_rename_double_counts_local_usage` | `crates/switcher-control/tests/formal_counterexamples.rs` | `UsageAccounting` / `ExactOnceAcrossDeviceRename` | Token total doubles from `150` to `300` after `PUT /api/tokens/device`. |
| `s6_claude_streaming_duplicate_drops_final_usage_and_cost` | `crates/switcher-control/tests/formal_counterexamples.rs` | `UsageAccounting` / `FinalStreamingUsagePreserved` | Archive retains partial `105` tokens and `cost: null` instead of final `600`. |
| `s6_limits_forecast_omits_unobserved_active_account` | `crates/switcher-control/tests/formal_counterexamples.rs` | `UsageAccounting` / `PoolForecastRequiresAllActiveObserved` | Pool forecast reports `remaining: 80` while active bound `pool-2` is `Unknown`. |
| `s6_unterminated_eof_jsonl_line_never_ingested` | `crates/switcher-control/tests/formal_counterexamples.rs` | `UsageAccounting` / `AllWrittenRecordsEventuallyIngested` | Valid JSONL record without trailing newline stays at `records: 0` across refreshes. |

## Plain-English statecharts

Generated with `/statechart` against each subsystem's `.tla`, `.cfg`, and `.view.mjs` files.

### 1. Account selection and policy

```mermaid
---
title: "Account lifecycle, revision fencing, and switching policy"
---
stateDiagram-v2
  state "Legend" as legend {
    lg0: Healthy
    lg1: Waiting
    lg2: Failover
    lg3: Broken
    lg4: Breaks ActiveAccountHealthy or NoDeletedAccountResurrection or NoStaleObsAfterFailover
    lg5: Path to the ActiveAccountHealthy or EventuallySwitchesWhenEligible or NoDeletedAccountResurrection or NoStaleObsAfterFailover bug
    lg6: Repeats forever, so EventuallySwitchesWhenEligible breaks
  }
  class lg0 blue
  class lg1 yellow
  class lg2 teal
  class lg3 orange
  class lg4 breaks
  class lg5 bugPath
  class lg6 repeats
  s0: Primary account active
  s1: Manual hold on primary
  s2: At reserve, retry discarded
  s3: Active primary needs relogin
  s4: Switched to standby account
  s5: Stuck at reserve after cooldown
  s6: At reserve, manual hold active
  s7: Deleted primary resurrected
  s8: Stale refresh committed on standby
  s9: Multiple violations (resurrected, stale-obs)
  [*] --> s0
  s0 --> s0: worker starts standby refresh or worker snapshots primary for edit
  s0 --> s1: user pins primary with hold
  s0 --> s2: primary hits reserve during cooldown
  s0 --> s3: primary marked needs relogin
  s0 --> s4: remove primary and fail over or primary hits reserve, auto-switch
  s1 --> s4: remove primary and fail over
  s1 --> s6: primary hits reserve [hold blocks switch]
  s2 --> s5: standby cooldown expires
  s2 --> s6: user pins primary with hold
  s2 --> s4: remove primary and fail over
  s3 --> s4: remove primary and fail over
  s5 --> s6: user pins primary with hold
  s5 --> s4: remove primary and fail over
  s6 --> s4: remove primary and fail over
  s4 --> s8: old standby refresh commits after failover
  s4 --> s7: stale save recreates deleted primary
  s5 --> s5: worker starts standby refresh
  s7 --> s9: old standby refresh commits after failover
  s8 --> s9: stale save recreates deleted primary
  classDef breaks fill:#ffecee,stroke:#e72e3b,stroke-width:2.5px,color:#cd2834
  class s0 blue
  class s0 bugPath
  class s1 blue
  class s2 yellow
  class s2 bugPath
  class s3 orange
  class s3 breaks
  class s3 bugPath
  class s4 teal
  class s4 bugPath
  class s5 orange
  class s5 bugPath
  class s5 repeats
  class s6 yellow
  class s7 orange
  class s7 breaks
  class s7 bugPath
  class s8 orange
  class s8 breaks
  class s8 bugPath
  class s9 orange
  class s9 breaks
```

### 2. Banked reset journal

```mermaid
---
title: "Banked reset credits and the official Codex harness"
---
stateDiagram-v2
  state "Legend" as legend {
    lg0: Available
    lg1: Waiting
    lg2: Finished
    lg3: Broken
    lg4: Breaks AtMostOnceConsumePerNativeCredit or NoConsumeAfterAccountRemovedOrHandedBack
    lg5: Path to the AtMostOnceConsumePerNativeCredit or NoConsumeAfterAccountRemovedOrHandedBack or PendingReservationEventuallyResolves bug
    lg6: Repeats forever, so PendingReservationEventuallyResolves breaks
  }
  class lg0 blue
  class lg1 yellow
  class lg2 teal
  class lg3 orange
  class lg4 breaks
  class lg5 bugPath
  class lg6 repeats
  s0: One credit shared by two accounts
  s1: Reset reserved
  s2: Reset blocked with no worker left
  s3: Both accounts reserved the same credit
  s4: Account removed or handed back
  s5: Final receipts saved
  s6: Reset sent to Codex
  s7: One account has sent a request
  s8: Reset sent after removal or hand-back
  s9: Two requests for the same credit
  [*] --> s0
  s0 --> s1: reserve the reset
  s1 --> s1: release the service lock or Codex confirms the credit is available
  s1 --> s2: service crashes or finish with an unresolved reservation
  s1 --> s3: reserve through the imported account
  s1 --> s4: hand control back to Codex or remove the account
  s3 --> s2: service crashes or finish with an unresolved reservation
  s4 --> s2: service crashes or finish with an unresolved reservation
  s1 --> s5: save the final receipt
  s1 --> s6: send the reset request
  s3 --> s3: release the service lock or Codex confirms the credit is available
  s3 --> s7: send the reset request
  s4 --> s5: save the final receipt
  s4 --> s8: send the reset request
  s6 --> s2: service crashes or finish with an unresolved reservation
  s7 --> s2: service crashes or finish with an unresolved reservation
  s6 --> s5: save the final receipt
  s3 --> s5: save the final receipt
  s7 --> s9: send with a different key
  s7 --> s5: save the final receipt
  classDef breaks fill:#ffecee,stroke:#e72e3b,stroke-width:2.5px,color:#cd2834
  class s0 blue
  class s0 bugPath
  class s1 yellow
  class s1 bugPath
  class s2 orange
  class s2 repeats
  class s3 yellow
  class s3 bugPath
  class s4 yellow
  class s4 bugPath
  class s5 teal
  class s6 yellow
  class s7 yellow
  class s7 bugPath
  class s8 orange
  class s8 breaks
  class s8 bugPath
  class s9 orange
  class s9 breaks
  class s9 bugPath
```

### 3. Enrollment and profile isolation

```mermaid
---
title: "Account sign-in and profile isolation"
---
stateDiagram-v2
  state "Legend" as legend {
    lg0: Ready
    lg1: Pending
    lg2: Closed
    lg3: Conflict
    lg4: Breaks ProfileMatchesCommittedIdentity or SingleProfileWriter
    lg5: Path to the FailedSimulatedConversionRetryable or ProfileMatchesCommittedIdentity or SingleProfileWriter bug
    lg6: Repeats forever, so FailedSimulatedConversionRetryable breaks
  }
  class lg0 blue
  class lg1 yellow
  class lg2 teal
  class lg3 orange
  class lg4 breaks
  class lg5 bugPath
  class lg6 repeats
  s0: Simulated account
  s1: Managed account
  s2: Conversion requested
  s3: Managed sign-in in progress
  s4: Simulated sign-in complete
  s5: Profile directory created
  s6: Conversion in progress
  s7: Profile and saved identity agree
  s8: Simulated account with leftover directory
  s9: Two processes share one profile
  s10: Retry needs a new directory
  s11: Account converted to managed
  s12: One identity saved, another sign-in pending
  s13: Profile and saved identity disagree
  [*] --> s0
  [*] --> s1
  s0 --> s2: request managed sign-in
  s1 --> s3: read the account version
  s2 --> s5: create the directory
  s0 --> s4: finish simulated sign-in
  s3 --> s3: start the first process in the profile or read the same version for a different request
  s5 --> s6: start sign-in
  s6 --> s8: sign-in fails or the cancelled process stops
  s3 --> s9: start the second process in the profile
  s3 --> s7: the cancelled process stops or save the identity and advance the version
  s8 --> s10: retry managed sign-in
  s9 --> s9: the first process writes its identity
  s10 --> s8: creation fails because the directory exists
  s6 --> s11: save the managed account
  s9 --> s3: the cancelled process stops or the second process succeeds or the first process succeeds
  s3 --> s12: save the identity and advance the version
  s12 --> s12: the second process writes its identity or the second process succeeds
  s12 --> s7: the cancelled process stops or reject the outdated sign-in [profile still matches]
  s12 --> s13: reject the outdated sign-in [profile was overwritten]
  classDef breaks fill:#ffecee,stroke:#e72e3b,stroke-width:2.5px,color:#cd2834
  class s0 blue
  class s0 bugPath
  class s1 blue
  class s1 bugPath
  class s2 yellow
  class s2 bugPath
  class s3 yellow
  class s3 bugPath
  class s4 teal
  class s5 yellow
  class s5 bugPath
  class s6 yellow
  class s6 bugPath
  class s7 teal
  class s8 orange
  class s8 repeats
  class s9 orange
  class s9 breaks
  class s9 bugPath
  class s10 orange
  class s10 repeats
  class s11 teal
  class s12 yellow
  class s12 bugPath
  class s13 orange
  class s13 breaks
  class s13 bugPath
```

### 4. Lifecycle and hand-back

```mermaid
---
title: "Switcher installation, hand-back and crash recovery"
---
stateDiagram-v2
  state "Legend" as legend {
    lg0: Ready
    lg1: Working
    lg2: Stopped
    lg3: Broken
    lg4: Breaks AuthJsonNeverPartialPreserved or HandBackFsSqliteAgreement
    lg5: Path to the AuthJsonNeverPartialPreserved or CrashRecoveryConverges or HandBackFsSqliteAgreement bug
    lg6: Repeats forever, so CrashRecoveryConverges breaks
  }
  class lg0 teal
  class lg1 blue
  class lg2 yellow
  class lg3 orange
  class lg4 breaks
  class lg5 bugPath
  class lg6 repeats
  s0: Installing or removing Switcher
  s1: Switcher installed
  s2: Changing who manages Codex
  s3: Changing autostart
  s4: Autostart blocked by an unrecorded link
  s5: User file protected
  s6: Incomplete login kept
  s7: Service and files disagree on hand-back
  s8: Codex has control
  s9: Legacy settings block reactivation
  [*] --> s0
  [*] --> s1
  s1 --> s2: start hand-back
  s1 --> s0: start removal
  s1 --> s3: create the autostart link or remove the autostart link
  s2 --> s2: create an empty login file or remove Switcher routing or keep the existing login file or Switcher crashes or remove one managed link or retry hand-back or record hand-back on disk
  s3 --> s1: record the autostart link or record autostart as off
  s3 --> s4: crash before recording the link
  s1 --> s5: stop at a user file
  s4 --> s4: reject the unrecorded autostart link or turn off autostart but leave the link in place or try again
  s0 --> s5: stop at a user file
  s2 --> s6: keep the existing login file
  s2 --> s7: crash before the records agree
  s0 --> s1: finish installation
  s7 --> s2: retry finds hand-back on disk or retry finds hand-back cleared
  s2 --> s8: record hand-back in the database
  s8 --> s2: start reactivation
  s8 --> s0: start removal
  s0 --> s7: crash before the records agree or reinstall leaves the service disabled
  s2 --> s1: record reactivation in the database
  s2 --> s9: crash after restoring legacy settings
  s7 --> s0: start removal or clear the interrupted installation record
  classDef breaks fill:#ffecee,stroke:#e72e3b,stroke-width:2.5px,color:#cd2834
  class s0 blue
  class s1 teal
  class s1 bugPath
  class s2 blue
  class s2 bugPath
  class s3 blue
  class s3 bugPath
  class s4 orange
  class s4 bugPath
  class s4 repeats
  class s5 yellow
  class s6 orange
  class s6 breaks
  class s6 bugPath
  class s7 orange
  class s7 breaks
  class s7 bugPath
  class s8 teal
  class s9 orange
```

### 5. Control auth and remote pairing

```mermaid
---
title: "Control auth, deferred jobs, remote pairing, and failover"
---
stateDiagram-v2
  state "Legend" as legend {
    lg0: Healthy
    lg1: Waiting
    lg2: Broken
    lg3: Breaks NoOrphanedPeerOnTimeout or PhoneKeepsTokenOnStaleAccount or RevokedSessionNeverCommits or TailnetDisableBlocksTailnetDevice
    lg4: Path to the NoOrphanedPeerOnTimeout or PhoneKeepsTokenOnStaleAccount or RevokedSessionNeverCommits or TailnetDisableBlocksTailnetDevice or UseHostEventuallyReachesHost bug
    lg5: Repeats forever, so UseHostEventuallyReachesHost breaks
  }
  class lg0 blue
  class lg1 yellow
  class lg2 orange
  class lg3 breaks
  class lg4 bugPath
  class lg5 repeats
  s0: Server ready
  s1: Deferred job in flight
  s2: Account removed while phone cached
  s3: Session revoked or server stopping
  s4: Self-pair blocked on service lock
  s5: Tailnet peer paired
  s6: Remote client in local mode
  s7: Stuck in fallback after one probe
  s8: Deferred job completed
  s9: Revoked or stopping with job in flight
  s10: Approved phone token wiped
  s11: Revoked sync request rejected
  s12: Self-pair timed out
  s13: Tailnet disabled
  s14: Revoked deferred job committed
  s15: Orphaned peer device persisted
  s16: Tailnet peer authorized on local route
  [*] --> s0
  s0 --> s1: authorized request queues deferred job
  s0 --> s2: account removed concurrently
  s0 --> s3: admin revokes session or stops server
  s0 --> s4: worker connects to own loopback address
  s0 --> s5: peer pairs over tailnet
  s0 --> s6: operator switches remote client to local
  s1 --> s8: deferred job commits while authorized
  s1 --> s9: admin revokes session or stops server
  s2 --> s10: phone acts on removed account and wipes token
  s3 --> s11: sync request rejected after revocation
  s4 --> s12: outbound pair times out and releases lock
  s5 --> s13: admin disables tailnet
  s6 --> s7: operator re-enables host (one probe succeeds)
  s7 --> s0: manual health check restores host mode
  s7 --> s7: scheduler ticks without probing remote host
  s9 --> s14: in-flight job commits without rechecking auth
  s12 --> s15: blocked pair handler persists orphaned device
  s13 --> s16: tailnet peer calls local peer route
  classDef breaks fill:#ffecee,stroke:#e72e3b,stroke-width:2.5px,color:#cd2834
  class s0 blue
  class s0 bugPath
  class s1 yellow
  class s1 bugPath
  class s2 yellow
  class s2 bugPath
  class s3 yellow
  class s4 yellow
  class s4 bugPath
  class s5 blue
  class s5 bugPath
  class s6 yellow
  class s6 bugPath
  class s7 orange
  class s7 bugPath
  class s7 repeats
  class s8 blue
  class s9 yellow
  class s9 bugPath
  class s10 orange
  class s10 breaks
  class s10 bugPath
  class s11 blue
  class s12 yellow
  class s12 bugPath
  class s13 yellow
  class s13 bugPath
  class s14 orange
  class s14 breaks
  class s14 bugPath
  class s15 orange
  class s15 breaks
  class s15 bugPath
  class s16 orange
  class s16 breaks
  class s16 bugPath
```

### 6. Usage accounting and quota forecasting

```mermaid
---
title: "Usage ingestion, device deduplication, and quota pool forecasting"
---
stateDiagram-v2
  direction LR
  state "Legend" as legend {
    lg0: Broken
    lg1: Breaks ExactOnceAcrossDeviceRename or FinalStreamingUsagePreserved or PoolForecastRequiresAllActiveObserved
    lg2: Path to the AllWrittenRecordsEventuallyIngested or ExactOnceAcrossDeviceRename or FinalStreamingUsagePreserved or PoolForecastRequiresAllActiveObserved bug
    lg3: Repeats forever, so AllWrittenRecordsEventuallyIngested breaks
  }
  class lg0 orange
  class lg1 breaks
  class lg2 bugPath
  class lg3 repeats
  state "At the same time" as all {
    state "Usage archive" as r0 {
      s0: Partial streaming chunk on disk
      s1: Final streaming chunk awaiting scan
      s2: Trailing line lacks newline
      s3: Partial streaming chunk archived
      s4: Trailing line skipped, never caught up
      s5: Final streaming usage discarded
      s6: Device renamed, rescan pending
      s7: Usage double-counted after rename
      [*] --> s0
      s0 --> s1: harness appends final streaming chunk
      s0 --> s2: harness writes line without newline
      s0 --> s3: refresh scans partial log
      s1 --> s5: refresh scans final chunk [duplicate key ignored]
      s2 --> s4: refresh scans log [skips unterminated line]
      s3 --> s6: user renames device identity
      s3 --> s1: harness appends final streaming chunk
      s3 --> s2: harness writes line without newline
      s6 --> s7: refresh rescans under new device
    }
    --
    state "Pool forecast" as r1 {
      s8: Second active account unknown
      s9: Partial pool forecast published
      s10: All active accounts observed
      s11: Complete pool forecast published
      [*] --> s8
      s8 --> s9: query pool forecast [unknown account omitted]
      s8 --> s10: second active account reports usage
      s10 --> s11: query pool forecast [all active observed]
      s9 --> s11: query pool forecast [all active observed]
    }
  }
  classDef breaks fill:#ffecee,stroke:#e72e3b,stroke-width:2.5px,color:#cd2834
  class s0 bugPath
  class s1 bugPath
  class s2 orange
  class s2 bugPath
  class s3 bugPath
  class s4 orange
  class s4 repeats
  class s5 orange
  class s5 breaks
  class s5 bugPath
  class s6 bugPath
  class s7 orange
  class s7 breaks
  class s7 bugPath
  class s8 bugPath
  class s9 orange
  class s9 breaks
  class s9 bugPath
  class s10 bugPath
  class s11 bugPath
  class s11 repeats
```

## Mutation verification

Each skill's holding invariants were checked against both the faithful model (all passing) and a scratch broken variant removing one guard:

1. `verify-account-selection`: removing the `hold` guard in `ObserveA1Reserve` violated `ManualHoldRespected`.
2. `verify-reset-journal`: allowing re-reservation of a terminal receipt violated `SameKeyNeverDoubleConsumes`.
3. `verify-enrollment-profile`: allowing simulated completion on a managed binding violated `SimulatedNeverReplacesManaged`.
4. `verify-lifecycle-handback`: allowing uninstall to delete an externally edited file violated `NoNonOwnedOverwrite`.
5. `verify-control-remote-auth`: accepting a synchronous request after revocation violated `SyncRevokedRequestRejected`.
6. `verify-usage-accounting`: incrementing `localRows` on a cached same-device rescan violated `SameDeviceRescanIdempotent`.

Use `/maintain-formal-verification-skill` to resynchronize any skill after changes that bypass its check.
