---
name: verify-usage-accounting
description: Formally verify Switcher's streaming usage ingestion, device identity deduplication, and quota pool forecasting with TLA+ and TLC. Use after editing Archive::import_file, read_line, parse_claude, Archive::insights_json, Archive::forecast_json, Service::device, or Service::usage in crates/switcher-control/src/usage.rs.
---

# Verify usage accounting and quota forecasting

This skill model-checks Switcher's usage archive ingestion, device identity deduplication, and quota pool forecasting using TLA+ (`tla2tools.jar` v1.7.4). It checks safety invariants and ingestion liveness across interleavings of Claude streaming log writes, `POST /api/tokens/refresh`, `PUT /api/tokens/device`, account quota observations, and `GET /api/insights/limits`.

## Properties checked

| Rule | Kind | Plain-English promise | Harm if broken | Status at sync commit |
| --- | --- | --- | --- | --- |
| `TypeOK` | Safety | Archive, device, checkpoint, and forecast state stay well-typed. | Corrupted archive or forecast state transitions. | Holds |
| `SameDeviceRescanIdempotent` | Safety | Re-refreshing the same file without renaming the device never double-counts records. | Routine refreshes inflate local token and cost totals. | Holds |
| `NoDeadlock` | Liveness | The usage and forecasting state machine never deadlocks. | Refresh or forecast operations stall permanently. | Holds |
| `PoolForecastRequiresAllActiveObserved` | Safety | `GET /api/insights/limits` never publishes a non-null pool remaining sum while an active bound account has `Unknown` usage. | Partial pool remaining totals mislead operators and depletion forecasts. | **Breaks** |
| `FinalStreamingUsagePreserved` | Safety | When a Claude streaming message finishes with final tokens and cost under the same `(message.id, requestId)` key, the archived record reflects the final usage. | Archive permanently keeps partial streaming tokens and leaves cost unpriced. | **Breaks** |
| `ExactOnceAcrossDeviceRename` | Safety | Renaming `tokens.device` and refreshing never double-counts already archived local records. | Cross-device totals in `insights_json` double-count every local log entry. | **Breaks** |
| `AllWrittenRecordsEventuallyIngested` | Liveness | Every written log record is eventually ingested under fair refreshes. | A trailing JSONL line without `\n` is skipped forever and keeps `caught_up = 0` on every refresh. | **Breaks** |

## Coverage and sync commit

- Sync commit: `99e6ae7807d659045b292a67474ac86b6ebd484c`
- Covered files and functions:
  - `crates/switcher-control/src/usage.rs`: `Archive::import_file`, `read_line`, `parse_claude`, `Archive::insights_json`, `Archive::forecast_json`, `Service::device`, `Service::usage`

Check whether your change touches covered code:

```bash
git diff --name-only 99e6ae7807d659045b292a67474ac86b6ebd484c..HEAD -- \
  crates/switcher-control/src/usage.rs
```

## Scope, bounds, and assumptions

- Bounds: one local Claude JSONL file starting with a newline-terminated partial streaming assistant line (`costUSD` absent), followed by either a newline-terminated final streaming line with the same `(message.id, requestId)` key or a trailing EOF line without `\n`; one `PUT /api/tokens/device` rename (`"local"` to `"laptop"`) after initial local ingestion; one same-device checkpoint-hit rescan; and one two-account provider pool (`a1` observed, `a2` starting `Unknown` and optionally becoming observed) (85 distinct states, 265 transitions).
- Assumptions: SQLite `BEGIN IMMEDIATE` transactions in `Archive::import_file` are atomic and serializable; `POST /api/tokens/refresh` executes fairly (`WF_vars(RefreshTokens)`).
- Left out: Codex fork-replay deduplication and Grok cost-pool allocation (covered by `usage::tests::legacy_checkpoint_schema_codex_dedup_and_grok_cost`), multi-file directory walking in `Archive::import_home`, and burn-rate linear interpolation over historical `quota_samples`.

## Run the check

Run TLC directly with one command:

```bash
./.agents/skills/verify-usage-accounting/scripts/check.sh
```

Read every result with the `/statechart` skill on `spec/UsageAccounting.tla`, `spec/UsageAccounting.cfg`, and `spec/UsageAccounting.view.mjs`. Use `/statechart` to see each broken rule's shortest counterexample path in plain English and to draw the full Mermaid statechart of the flow.

## Current findings at sync commit

1. `PoolForecastRequiresAllActiveObserved` breaks in 1 step: `Service::usage` for `GET /api/insights/limits` adds a `QuotaKey` only when `a.usage.parts().is_some()`, omitting active bound accounts with `Unknown` usage so `Archive::forecast_json` sees `accounts == obs_cnt` as true and publishes a partial non-null `remaining` sum.
2. `FinalStreamingUsagePreserved` breaks in 2 steps: `parse_claude` keys both partial and final streaming chunks by `(message.id, requestId)`, and `Archive::import_file` inserts with `ON CONFLICT(computer,provider,record_key) DO NOTHING`, silently discarding the final tokens and `costUSD` whether both lines are scanned together or across separate refreshes.
3. `ExactOnceAcrossDeviceRename` breaks in 3 steps: `Service::device` updates `tokens.device` from `"local"` to `"laptop"` while `file_checkpoints` and `usage_records` remain keyed by `computer`; the next `POST /api/tokens/refresh` misses the `"local"` checkpoint and re-inserts every local record under `"laptop"`, which `Archive::insights_json` sums together.
4. `AllWrittenRecordsEventuallyIngested` breaks: `read_line` returns `complete = false` for a final JSONL line lacking trailing `\n`, so `Archive::import_file` breaks before parsing it and stores `caught_up = 0`, leaving that trailing record un-ingested across repeated refreshes.

## Updating the model and sync commit

1. Compare any new failure against `crates/switcher-control/src/usage.rs` line by line.
2. If the real code allows the failing trace, you found a real bug. Keep the rule intact and fix the code or record the finding.
3. If the code forbids a step that the model allowed, update `spec/UsageAccounting.tla` and `spec/UsageAccounting.view.mjs` so each indivisible TLA+ action matches one indivisible Rust step.
4. Re-run `scripts/check.sh` and `/statechart`. Move the sync commit hash in this file forward only after confirming the spec matches the code at the new commit.
5. After changes that bypassed this check, use `/maintain-formal-verification-skill` to resynchronize the model.
