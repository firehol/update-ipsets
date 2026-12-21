# SOW-0134 - Parallel Go and Rust comparison

## Status

Status: in-progress

Sub-state: Private release preflight passed. No seven-day observation interval started.

## Requirements

### Purpose

Measure content agreement and resource use for at least seven days before any cutover.

### User Request

Proceed to M6. Keep existing services and historical data intact.

### Assistant Understanding

Compare corresponding revisions for each feed. Distinguish missing observations and different inputs from actual content differences. The existing lab daemon is active.

### Acceptance Criteria

- At least seven days of recorded comparison with explicit coverage and gaps per feed and revision.
- Compare normalized membership, derived parent revisions and typed provider mappings on equivalent inputs.
- Record CPU time, peak memory, I/O and disk footprint, distinguishing ingestion from unrelated Go serving work.
- Preserve original data and never change the active reader or deploy as part of this comparison.

## Analysis

- firehol/update-ipsets @ 7865932, pkg/engine/download_stage.go lines 222–239 moves raw data before processing. Lines 550–578 can touch timestamps for unchanged sets. pkg/engine/finalize.go publishes latest separately from numeric rows.
- The Rust worktree through SOW-0133 publishes current membership, state and raw cache separately. Daemon log events may be dropped. Polling cannot establish complete revision pairing.
- Existing ingester/tests/processor_parity.rs and tests/reference compare the production processor with identical cached inputs. Missing bodies are outside that comparison.
- Two internal read-only reviews independently found these limitations.

## Pre-Implementation Gate

Status: needs-user-decision

- Decision 57 covers the location and observation method. The roadmap leaves location open in decision 6.
- Avoid duplicate upstream requests, credential exposure, process contention, unbounded retention and accidental writes to the reference tree. Keep data, manifests and logs private. Use separate roots and unchanged originals for rollback. No in-place repair or live service changes.
- Validate comparison with private identical and intentionally changed revisions, missed samples, restart and resource accounting before counting elapsed time. Record deviations in this SOW and update relevant runbooks and specs for the chosen method.

## Implications And Decisions

- 57A proposed. Isolated local copies with shared inputs and separate resource accounting. 57B independent Rust downloads with read-only lab observations and explicit gaps. 57C lab capture requires separately approved changes.

## Plan

1. Confirm comparison method and resource boundaries.
2. Validate paired observation and drift reporting under private fixtures.
3. Collect and independently verify at least seven days of coverage.

## Execution Log

### 2026-12-20

- Read-only reference status and local capacity checks. Built release and production Go oracle offline. Recorded executable hashes privately.

## Validation

- Production streaming parity test passed. Release catalog check found 341 sources and 13 merges. Four private input sets and three generated windows imported in 2.40 seconds and recovered in 0.16 seconds. This does not measure continuous ingestion.
- No live data or sensitive values recorded here.

## Outcome

Pending.

### 2026-12-21 cached input comparison

The full private copy supplied 320 of 341 configured source bodies.
Production Go and Rust initially differed on one PX1 archive. SOW-0129
was reopened and the expanded CSV now streams through the existing limits.
The final release comparison matched extraction bytes for all 320 available
bodies. The 21 absent inputs remain gaps. This checks neither normalized
membership for live revisions nor seven-day coverage. Decision 57 remains
open and no timed observation has begun.
