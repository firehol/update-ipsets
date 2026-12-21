# SOW-0134 - Parallel Go and Rust comparison

## Status

Status: completed

Sub-state: Verified incremental replay and migration of active download failures.

## Requirements

### Purpose

Measure incremental processing agreement on refreshed inputs without waiting seven days.

### User Request

Proceed to M6. Keep existing services and historical data intact.

### Assistant Understanding

Compare corresponding revisions for each feed. Distinguish missing observations and different inputs from actual content differences. The existing lab daemon is active.

### Acceptance Criteria

- Compare changed raw inputs from two snapshots and report explicit coverage and gaps per feed and revision.
- Compare final membership, net changes, first-seen dates, window and merge membership on equivalent inputs. Identify unsupported inputs and missed revisions.
- Record local replay costs separately. Live downloads, daemon scheduling and continuous resource comparison remain separate.
- Preserve original data and never change the active reader or deploy as part of this comparison.

## Analysis

- firehol/update-ipsets @ 7865932, pkg/engine/download_stage.go lines 222–239 moves raw data before processing. Lines 550–578 can touch timestamps for unchanged sets. pkg/engine/finalize.go publishes latest separately from numeric rows.
- The Rust worktree through SOW-0133 publishes current membership, state and raw cache separately. Daemon log events may be dropped. Polling cannot establish complete revision pairing.
- Existing ingester/tests/processor_parity.rs and tests/reference compare the production processor with identical cached inputs. Missing bodies are outside that comparison.
- Two internal read-only reviews independently found these limitations.

## Pre-Implementation Gate

Status: ready

- Decision 57 covers the location and observation method. The roadmap leaves location open in decision 6.
- Avoid duplicate upstream requests, credential exposure, process contention, unbounded retention and accidental writes to the reference tree. Keep data, manifests and logs private. Use separate roots and unchanged originals for rollback. No in-place repair or live service changes.
- Validate comparison with private identical and intentionally changed revisions, missed samples, restart and resource accounting before interpreting the results. Record deviations in this SOW and update relevant runbooks and specs for the chosen method.

## Implications And Decisions

- 57A approved with the replay scope below. Isolated local copies with shared inputs and separate resource accounting. 57B independent Rust downloads with read-only lab observations and explicit gaps. 57C lab capture requires separately approved changes.

## Plan

1. Confirm comparison method and resource boundaries.
2. Validate paired observation and drift reporting under private fixtures.
3. Verify and report one real incremental replay and any coverage gaps.

## Execution Log

### 2026-12-20

- Read-only reference status and local capacity checks. Built release and production Go oracle offline. Recorded executable hashes privately.

## Validation

- Production streaming parity test passed. Release catalog check found 341 sources and 13 merges. Four private input sets and three generated windows imported in 2.40 seconds and recovered in 0.16 seconds. This does not measure continuous ingestion.
- No live data or sensitive values recorded here.

## Outcome

Replay and failure migration verified on private copies. See the follow-up below.

### 2026-12-21 cached input comparison

The full private copy supplied 320 of 341 configured source bodies.
Production Go and Rust initially differed on one PX1 archive. SOW-0129
was reopened and the expanded CSV now streams through the existing limits.
The final release comparison matched extraction bytes for all 320 available
bodies. The 21 absent inputs remain gaps. This checks neither normalized
membership for live revisions nor seven-day coverage. At that checkpoint decision 57 remained
open. The replacement below supersedes that plan.

### Decision 57 — approved replacement

The user approved two-snapshot incremental replay instead of a mandatory
seven-day run. Use the existing frozen import, a private clone and a refreshed
local mirror. The remote daemon is read-only. Exclude transient staging.
Do not start a parallel service, deploy, fetch upstream or alter the original
Rust database. Use the production body acceptance path with a replay clock,
then apply, update windows and evaluate merges. Keep inputs and results
private. Use the refreshed observation timestamp when it advances. Identify
stale clocks and any synthetic timing explicitly. Check original ledger
prefixes before counting intervening revisions. Compare exact final ranges
and validate first-seen and removals independently from the prior state.
Multiple changes cannot be reconstructed from a single final download.
Internal review covered source acceptance, timestamps and independent
verification. Add an opt-in private fixture test and update the runbook,
spec and testing guidance. No change to production behavior.

### 2026-12-21 incremental results

- The refresh transferred 223,042 files. All overlapping configuration
  files matched. Isolated release replay took 187 seconds and reached
  407,368 KiB maximum RSS as reported by GNU time. The separate comparison
  took 22.54 seconds. Neither measurement includes the refresh or build.
- 341 configured sources gave 98 accepted, 222 unchanged, 12 absent and
  nine provider entries outside this replay. Of 98, 79 changed membership.
  Eleven required a one-second timestamp advance and had no membership
  changes. All 412 baseline sets matched. Central validation and 412
  cardinalities passed, as did independent transition checks.
- 97 of 98 exact source comparisons passed on the first copy. The remaining
  raw file was 181 seconds newer than latest. Repeating serpro_reputation
  with paired timestamps matched 24,713 members and +1,348/-1,568. The
  repeat covered membership only. The original discrepancy remains recorded.
- All 16 single-change cases matched exact dates and appended change counts.
  All 19 zero-change cases matched dates. All 63 multi-change cases had
  some date differences. Three feeds lacked cohort evidence for 462
  memberships. Never infer all intermediate dates from the last body.
- 18 regenerated windows matched the Rust rules. 15 differed from Go.
  Rebuilding all 15 from Go snapshots and parent membership matched Go.
  12 ready merges matched their selected inputs. Eight matched Go directly.
  Two matched when supplied the refreshed Go windows. The proxy merge
  matched after omitting the last SSL snapshot, whose window publication
  followed the Go merge by 28 seconds. The anonymous merge lacked provider
  data and remained blocked.
- The remaining 330 members in firehol_abusers_30d are explained exactly
  by sblam. Frozen scheduler state reports unavailable and 66 failures.
  Go pkg/engine/merge_inputs.go keeps unavailable additions. Rust
  src/merge.rs excludes the stale input without failure evidence. The
  daemon consumes failure_since, but the history importer does not seed it.
  Decide how to carry that evidence before cutover. No policy change here.
- Internal review led to missing-state and child receipt checks, shared
  date coverage, future cohort reporting and explicit clock and input-limit
  diagnostics. Library tests passed (149, 25 ignored), both opt-in tests
  ran separately, strict all-target Clippy and formatting passed.

### Approved follow-up — preserve active failures

The user approved preserving Go failure state during migration. The durable
data/.cache.json entries contain the count and first failure time. Use the
Go checked time fallback for missing starts, retain unknown times as unknown,
and avoid inventing attempts or successes. Seed normal scheduler records
once before completion, including configured artifact children. Keep first
attempts due immediately. Verify the input digest before completion. Older
copies without the cache remain usable with a warning. No changes to merge
policy, retry formula, services or upstream downloads. Repeat on a private
copy using the refreshed failure evidence alongside the original baseline
because the old filtered copy omitted the cache.

Review identified a missing-date edge case. Keep an undated failure active
without writing an invented start. At evaluation its known elapsed failure
duration is zero, so the existing last-change age controls archival.

### Follow-up verification

The private copy of the earlier import inputs was supplemented with only
the refreshed hidden cache. This measures the effect of preserved failure
evidence and cannot establish the exact health of every feed at the older
observation. All 53 active cache entries had failure starts. The 51
configured failures matched their counts, start dates and checked dates
exactly. Two obsolete names were outside the catalog. The original and
new history audit reports were byte-identical.

The replay applied the same 98 changed bodies. The 30-day abusers merge
matched all 165,617 addresses including the 330 previously missing. No
other membership difference changed. Two archived additive inputs left
cleantalk disabled with its previous content intact. The saved bogons
exclusion remained in use with a warning. Provider-dependent anonymous
membership still requires provider data. Central validation and all 412
independent cardinalities passed. The repeat ran during high server load
and is not a comparable performance benchmark.

The full data run exercised dated failures. A separate regression test
covers the undated fallback added during review. Tests also cover the
first merge before any retry, unchanged success, restart and replacement
of selected state. Two crash tests lost their executable during concurrent
rebuilding and passed on rerun. One provider recovery test returned
WouldBlock under parallel load and passed in isolation.

Final limited-concurrency run passed all 151 regular library tests with
25 opt-in tests and helpers skipped. All 12 daemon tests passed. Both
private replay tests ran explicitly. Strict all-target Clippy, rustfmt
on touched sources and diff whitespace checks passed.
