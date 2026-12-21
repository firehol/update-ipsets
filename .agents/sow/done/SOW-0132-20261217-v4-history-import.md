# SOW-0132 - Import legacy feed history into the Rust ingester

## Status

Status: completed

Sub-state: Full private import verified. Further timing work deferred by the user.

## Requirements

### Purpose

Preserve the retained dataset through a change in storage while keeping updates available.

### User Request

Implement and independently verify M4 on private fixtures. Use internal subagents only. No deployment, production changes or destructive cleanup.

### Assistant Understanding

Facts:

- Preserve latest raw and processed data, continuous membership dates, recent removals and numeric ledgers. Originals remain intact.
- Overlapping cohorts can describe the same IP several times. Some current IPs have no recorded start date.

Inferences:

- The extra leading digit in one legacy timestamp looks accidental. Its cause is unknown.

Unknowns:

- Full deployment data has not been tested. Private fixtures only.

### Acceptance Criteria

- Reopen imported stores and compare exact current membership and per-range dates. Verify raw counts by date against retention_cohorts.csv separately from unique membership.
- Compare window membership to independent snapshot replay. Preserve numeric rows, order and original checksums. Verify continuation without synthetic changes.
- Demonstrate rollback, interrupted import safety, source immutability and independent review.

## Analysis

Sources checked:

- pkg/engine/retention_update.go, public_catalog.go, helpers.go, feed_body_stage.go, pkg/iprange/binary.go, pkg/scheduler/processing_loop.go and ingester/src/store/workflow.rs.

Current state:

- Four private copies contain 147,415 history rows including 5,949 repeated timestamps. Two feeds have 35,840 addresses with multiple candidate dates. All four cohort unions match latest.
- Separate audit found both stale cohort indexes and a feed with only 107,813 of 107,815 current addresses dated despite matching index counts.
- Go computes additions against previous membership and writes those additions to new/ (retention_update.go lines 188–196 and 247–253). Persistent missing dates need separate treatment.

Risks:

- Per-IP enumeration is prohibitive. Double counting, treating a ledger outlier as a clock, or using the normal refresh path could distort history or block new updates.

## Pre-Implementation Gate

Status: ready

Problem / root-cause model:

- Legacy files can overlap or leave gaps. A direct database needs one date per current address. The cohort CSV is a separate check.

Evidence reviewed:

- Private binary interval sweeps, ledger scans, snapshot replay, Go lifecycle and SDK direct replacement semantics.

Affected contracts and surfaces:

- Offline importer, private store, scalar state, raw copies, numeric series, recovery and operator documentation.

Existing patterns to reuse:

- SDK direct replacement writes later values over earlier values. Process overlapping cohorts newest first. Reuse store ownership and durable publication mechanisms.

Risk and blast radius:

- Backup and rollback use untouched source files and separate private output. Never change readers during M4. Leave incomplete output isolated and continue using the original tree. No in-place repair, replacement of existing destinations or pruning.

Sensitive data handling plan:

- Keep all input, manifests and generated output private. Only aggregate counts and synthetic examples enter tracked evidence. Exclude credentials, addresses and infrastructure details.

Implementation plan:

1. Inventory source files and verify binary ranges, dates and checksums.
2. Build current membership, first_seen, recent removals and numeric series in isolated storage.
3. Reopen, reconcile, verify continuation and document results.

Validation plan:

- Exercise long ledgers, duplicates, monotonicity checks, missing and stale index reconstruction, before/after hashes and row counts, gaps, reappearance, interruption and retry. Compare with an independent oracle and request internal review.

Artifact impact plan:

- AGENTS.md and runtime project skills will be checked for new workflow requirements.
- Update specs and operator docs with the approved import and rollback procedure. Check operator skill coverage.
- Close this SOW with verified implementation only.

Open-source reference evidence:

- firehol/update-ipsets @ 7865932, paths above. firehol/iprange @ 8fedaef6, v4/rust/iprange-livedb/src/live_writer/direct_workflow.rs.

Open decisions:

- None for private import. Keep unconfigured files in the original archive. Import does not schedule feeds.

## Implications And Decisions

- 50A. Signed M3 locally at 7865932. No push.
- 51B. Keep earliest recorded date per overlapping address, report discrepancies and continue updates.
- 52. Go archives configured feeds without automatic retries. Omitted names stay outside the catalog. Go cleanup can remove explicitly deleted histories. M4 must never execute cleanup.
- 53. User identified 11527305403 as 1527305403. The corresponding changeset independently confirms this second. Preserve the source.
- 54A. Use earliest continuous snapshot evidence for gaps, otherwise latest. Report estimates and continue.

## Plan

1. Resolve remaining policy and record decisions.
2. Implement and verify the import in the order above.

## Execution Log

### 2026-12-17

- Reviewed private audit evidence and independently checked Go lifecycle with an internal reviewer.

## Validation

- Preliminary snapshot replay matched three reference windows of 8,448, 14,080 and 20,480 addresses. The oldest observation did not cover the full 30 days.
- Private CLI imported four populated feeds plus three windows. Two recoveries preserved all twelve ledgers. Byte comparison covered 626,640 rows with one confirmed timestamp correction. No source changes.
- Independent internal Python sweep verified 1,131 source hashes, 1,111 original counts against the CSV and 1,101 resolved counts. Each union matched latest exactly.
- The private copy lacked raw bodies and snapshots. Synthetic tests cover raw bytes, big-endian input, UTC and numeric filenames, missing dates, reappearance, stale and absent indexes, long history, interruption, two recoveries and the next update.
- Internal review identified missing window seeding, provider isolation, naming collisions, malformed dates and index handling. Fixed and rechecked across source and merge paths. Existing window differences and conflicting snapshots are reported.
- Sensitive data gate passed. Private inputs, reports, paths and addresses remain outside tracked artifacts.
- Updated AGENTS.md, project-testing, ingester spec and README. No separate operator skill exists for the offline command. No deployment, scheduler migration or source cleanup.
- Formatting, diff checks and strict all-target Clippy passed. Two crash helpers failed to relaunch during a concurrent test rebuild. Reran without concurrent builds.

## Outcome

Private implementation verified. Full offline rerun passed 153 tests with 23 ignored, including successful recovery across all crash points.

### 2026-12-20 full private rehearsal

- The frozen full copy passed catalog validation. Import stopped after 23 states at blocklist_net_ua/history.csv line 250484. Two rows in the source inventory have leading NUL padding followed by numeric fields. The original and private input hashes match.
- Apply the existing preservation rule. Ignore leading NUL padding only for timestamp comparison, keep the full original row in the output, and count affected rows in the private audit. Never infer a different date. Test byte preservation and resume in a fresh destination.

### 2026-12-21 performance finding

The active import uses Cargo release defaults, with no cross-crate LTO. Nine 40 KiB inputs cost 28–33 seconds each. In a separate optimized SDK fixture using a private clone of the 272 MiB central database, identical feed replacement spent 55.33 seconds in finish_input and 0.31 seconds reclaiming. The same workflow serves ordinary updates. Inspect firehol/iprange @ 8fedaef6 draft_store/range_merge.rs lines 191–223 and draft_store/feed_merge.rs lines 166–194 under v4/rust/iprange-livedb/src. Evaluate bulk initialization for import and targeted membership deltas for normal updates before a live trial.

### 2026-12-21 priority correction requested by user

Pause M6 comparison. Build central membership once from all verified current sets using the SDK union preserving feed names. Initialize live ownership only in the isolated import destination. For normal updates commit the feed's additions and removals with its identity in one membership transaction. Check predecessor identity, monotonic dates and changed counts. Preserve crash replay, empty feeds, shared ranges and endpoint addresses. No ledger, source, retention or on-disk schema changes. Keep baseline and fresh outputs separate. Roll back by leaving the new root unused. Test exact central contents, recovery, full-copy import and representative mature update costs. Compare optimized builds with thin LTO.

### Central validation checkpoint

- Optimized private SDK union of 186 current sets took 16.55s. The focused store suite passed including all 13 crash points. Thin LTO release recovery on a mature private central clone removed and restored one address, and all 66 ranges matched on reopen.
- Traced removal took 2.13s, including 1.438s in 103 fsync calls and 0.433s in 16 msync calls. The apply directory alone took 698ms across 30 syncs. Retain durability ordering pending review of batching.
- The release full import prepared 320 states in 7m41s before encountering epoch zero on the published observation. Original files and incomplete root are isolated. Decision 58 pending. The sole cohort and CSV agree on the entire current membership count. Verify exact ranges before using any fallback.
- 58A approved. When latest has epoch zero, use the newest verified nonempty cohort timestamp only if the raw cohort counts match the index and the combined cohort membership exactly equals latest. Emit a warning and record the chosen timestamp in the audit. Preserve all original timestamps and ledgers. Test equal counts with different membership as a rejection.

### 2026-12-21 full copy

The thin LTO release with bulk construction and the pre-optimization SDK imported 412 states in 340.17 seconds. The zero-date case emitted a warning and used a verified cohort. Independent central aggregation matched every feed count over 13,313,035 ranges. Compared five projections exactly including a million-range feed. Checked 1,234 ledger hashes against the audit. Live structural validation passed. The earlier central test suite passed 161 tests with 24 ignored. The subsequent timestamp fallback test and strict all-target ingester Clippy passed.
- The rebuilt ingester and matching worker passed the recovery test on a fresh clone of the complete central database with a single staged feed. Timings were 650 ms unchanged, 630 ms removing one IP, 580 ms restoring it and under 10 ms clean replay. Exact projection and structural validation passed. Different system load precludes a controlled speed ratio. Decision 59A stopped the obsolete baseline and retained all files.

### Decisions 60, 61, 62B — publication

Default runtime.commit_batch_size to one feed. Larger positive sizes group independent results into one atomic central transaction, flush partial groups at dependency boundaries and at round end. Preserve per-feed journals through publication and recover a pending group as a unit. Keep the offline import all-or-nothing. The unreleased SDK handles safe reuse and tail shrink within publication. Remove separate normal maintenance calls. Validate defaults, boundaries, recovery and private release imports.

User authorized straightforward optimizations within the approved design. A release trace on the private central clone recorded 99 fsync and 12 msync calls for one address change. Coalesce directory barriers within each journal phase, skip durability writes for disposable intermediate rows, preserve all durable batches, the journal, each ledger file and the completion fence. Keep the receipt/body order. Never delay application across dependency boundaries. Begin at most four acquisitions per wave and drain on stop.
Buffer retention output with an explicit flush. Reopen validated current files directly in the private import verification pass. Exercise a genuine interrupted append larger than the 8192-byte buffer and verify both length bounds before recovery.
Add an end-to-end check for a five-feed publication spanning two acquisition waves, followed by one remaining feed. Verify old and new reader views.

### Publication and recovery checks

- The final private ingester suite passed 134 library tests, 20 catalog checks and 12 daemon tests. Twenty-five tests were ignored by their existing settings, including subprocess helpers. Strict Clippy passed. The first combined run replaced a shared worker while tests were running. Running with a separate target and matching worker resolved those failures.
- Five independent updates crossed two waves and published as one central generation. A sixth published at the round boundary. The reader pinned between generations retained the five-feed view. Default immediate publication, shutdown draining and replay across each journal stage passed.
- A release replay on a private copy of the full central file with one staged feed took 1.86 seconds for unchanged input, then 1.22 and 1.25 seconds for removals and 1.18 and 1.43 seconds for restores. The file stayed at 243159040 bytes from the first removal. Structural validation and the exact 66-range comparison passed. Elapsed time varies with filesystem load. These measurements do not show a fivefold end-to-end improvement.

The final thin-LTO import finished in 485.73 seconds (97.96 user, 56.49 system) with 5312588 KiB peak RSS. It emitted only the expected verified cohort date warning. The report and independent central count output matched the earlier run byte for byte. All 412 feed totals and 1234 ledger hashes agreed. Central structural validation and three exact projections of 66, 3603674 and 14 ranges passed. The earlier full run took 340.17 seconds. Wall time was slower in this run with concurrent test and benchmark activity. No isolated whole-import speedup has been established.

### Additional offline import optimization

The user requested further improvement within the existing design. A private one-feed trace spent 2.71 seconds in 74 file and 13 mapped sync calls. Two large parents contribute roughly 1.5 GB of dated input. Preserve the copied input and existing successful roots untouched for rollback. Use a fresh private destination with the same incomplete marker, exact readback, final source digests and serial central publication. Initialize common directories once, avoid unused apply directories, sync each new file and batch the private directory barriers before completion. Use up to four workers across disjoint parent families, keep windows ordered and collect results in catalog order. Bound cohort event sorting by reducing chunks into earliest dates and overlap coverage. Verify with a per-address oracle, boundary and overlap tests, failure and ledger-only cases, existing long history, source index tests and full comparison against the previous report, totals, ledger hashes and exact projections.

### Additional import verification

Internal review passed the worker failure, directory sync and overlap logic. On twelve identical inputs file and directory syncs dropped from 558 to 364. Mapped syncs stayed at 101. The complete private release import took 216.95 seconds with 1523088 KiB peak RSS, compared with 485.73 seconds and 5312588 KiB in the preceding run. CPU time increased from 154.45 to 194.19 seconds. Both runs overlapped other checks, so wall time depends on server load. The earlier 340.17-second run was also slower than the new result.

All 412 feed states, the entire audit report, central counts, 1234 ledger hashes, central structural validation and three exact projections passed. A separate SDK comparison matched all 47555476 ranges across 846 current, first-seen and recent-removal files. The known zero-date case produced the expected warning. Strict Clippy and the full enabled ingester test suite passed, including multiple workers with one invalid feed, ledger-only histories and duplicate coverage across chunks at the IPv4 upper boundary.

### Offline memory and CPU follow-up

The user requested further reductions in import memory and time. A 202 MiB ledger can occupy three full buffers per family. Preserve the frozen original and previous roots, use another incomplete private root, and retain every history row and both source checks. Stream ledger translation with reusable buffers and verified output length and digest. Stream raw copies, reuse verification scratch, use compact inclusive IPv4 endpoints in memory with widened arithmetic, skip redundant snapshot copies and bound SDK range conversion. Preserve all publication and durability rules. Validate line endings, timestamps, duplicates, malformed input, boundary arithmetic and exact full-dataset comparisons against the previous release. Measure anonymous and file-backed resident memory separately.

### Streaming validation

The release baseline on this server took 164.11 seconds, 187.30 CPU seconds and 1521124 KiB peak resident memory. The revised release took 176.01 seconds, 135.37 CPU seconds and 961264 KiB. With optional command-local glibc allocation thresholds documented in the README, the revised release took 181.46 seconds, 141.03 CPU seconds and 686896 KiB. The peak through feed preparation was 254804 KiB in the latter run. At the largest sampled central build point 568912 KiB was file-backed and 113244 KiB anonymous. Samples are quarter-second observations, peak is the process high-water mark. No global setting changed. These runs show lower CPU and memory use, but no wall-time improvement. Filesystem load varied and the last run overlapped the test suite.

Both revised outputs matched the prior report byte for byte, all 412 central totals and 1234 ledger hashes, and all 47555476 ranges across 846 files. Both central databases validated. Internal review found no behavior regression. Individual ledger lines can still exceed the buffer size and are not truncated. The full enabled ingester suite and strict Clippy passed. Coverage includes mixed line endings, missing final newline, empty files, long lines, exact date correction, padded dates, malformed input, full address space and chunk boundaries.

### Central publication and sync follow-up

The user approved further work on the central index and remaining syncs. In a new private import only, the durable incomplete marker rules out reuse after an interrupted creation. Create the direct SDK pair once and persist only the final ownership marker, sync that file and share the final feed directory barrier. Keep normal live recovery and all SDK durability barriers. Preserve original data and previous private roots for rollback. Check interrupted imports, ownership on reopen, full reports, ledger hashes and exact ranges.

Parallel validation encountered WouldBlock at the immediate post-import open, after the marker switch succeeded. An isolated rerun passed. A duplicate file descriptor can prolong a lock held until final close. Explicitly release the import lock after the completion fence, test a duplicate handle and active ownership, and preserve nonblocking exclusion for all concurrent callers. The exact origin of the temporary competing handle was not observed.

### Central and sync verification

The 12-feed fixture dropped from 364 to 328 fsync calls, with 101 mapped syncs unchanged. Remaining per-feed fsync counts are eight for immutable current publication, nine for first-seen creation and commit including the ownership file, three for numeric ledgers, two for the raw cache and two for feed state. Forty shared calls remain. A private bulk SDK path that avoids independent intermediate publication needs a design decision. No live sync was relaxed.

Final release run with the same optional allocator settings took 150.58 seconds, 175.99 CPU seconds and 684332 KiB peak RSS. The full central mapped phase was approximately 11 seconds. The whole audit report, 412 totals, 1234 ledger hashes, 47555476 ranges in 846 files and central data pages after the two metadata pages matched. Central structure and three exact projections passed. Both handoff tests, all enabled ingester tests and strict Clippy passed. Concurrent tests and fluctuating filesystem load limit whole-import comparisons.

### Decision 63A — private import construction

Approved before implementation on 2026-12-21. Internal plan review found no blocker. Use exclusive file creation under a fresh inaccessible root guarded by import.incomplete. Build sorted current membership and dated maps directly, reuse algebra for central membership and initialize reader tables ready once. Existing live operations and normal publication retain their recovery protocols. On any failure leave the private tree unusable. Sync each finished file on its original handle, group directory syncs bottom up and publish completion once after readback and source checks. Verify existing destinations, interruption, empty output, subsequent ordinary writes, full data equivalence and syscall counts against the same sample.

### 63A construction and measured results

Fresh import only. The guard precedes all data. Ordered SDK builds bypass intermediate publication, reader tables start ready, and the importer writes final ownership records once. A process-exit test immediately before rename left complete files inaccessible. Shared-read mode is checked before creating the destination. A sync or unlock failure after rename reports an unconfirmed handoff. A process exit between mkdir and guard creation can leave an empty directory with no imported data. Never reuse an interrupted destination.

The same 12-feed sample produced 114 files and 33 directories. File sync calls fell from 328 to 149 and mapping flushes from 101 to 38. The trace confirmed one sync per data file, one per directory except the root, one for the parent, and no flush for the empty lock file. The root is synchronized at guard creation, before completion and after rename. Four alternating untraced runs per build gave medians of 5.293 and 2.062 seconds.

On the same private full copy, release builds with the same allocator settings took 70.25 seconds initially and 92.91 seconds with review fixes, against 150.58 seconds previously. Other tests and filesystem traffic varied. Final peak RSS was 685760 KiB. No material memory reduction. The complete audit and 398 raw bodies matched. All 47555476 ranges across 846 files, 412 central totals, 1234 ledger hashes, three projections and central structure passed. Central pages after the two metadata pages were byte identical.

### 63A final checks

The full suites passed with 634 enabled SDK tests and 171 enabled ingester tests. Borrowing the feed name removed a new enum size warning. The affected SDK and import tests passed again, as did the four platform source graph, architecture and mapped storage checks. Ingester Clippy passed with warnings denied. The SDK retains unrelated warnings and pre-existing formatting differences in the reader policy helper.

The last full run took 67.75 seconds with 690780 KiB peak RSS. The same range, ledger, source copy, audit and central checks passed. The three release runs took 67.75 to 92.91 seconds with varying concurrent work. After module ordering, the rebuilt matching release worker and ingester passed the sample comparison again.

### Private union resident memory

The user requested reducing central build memory after 63A. On Linux release resident translations of shared file mappings periodically during the private union sweep and in chunks during checksum sealing. Advisory only. Retain all files, mappings, locks and the existing final flush and sync. No change to formats, live updates, ordinary algebra or other platforms. Recheck identical data, sync counts, elapsed time, memory and ordinary operations. A file-backed page may stay cached in the kernel or be accessed again.

### Private union memory verification

Internal review identified a page-number overflow and repeated release of growing checksum prefixes. Use wide endpoint arithmetic and release each completed 16 MiB chunk once per pass. The private scan releases input residency after each 1048576 boundaries and once at the end. Advice failures leave normal mapped access intact. Reusing the pinned inputs and reading back dirty mapped bytes after release are covered by tests.

In alternating isolated release runs the previous union used 574576 and 584264 KiB in 7.68 and 5.98 seconds. The updated union used 251164 and 246036 KiB in 7.21 and 7.04 seconds. Each had two major faults. Minor faults varied from 70754 to 217662 before and about 158000 after. No speed improvement is inferred. All data pages matched.

The full thin-LTO run took 52.45 seconds and peaked at 357704 KiB versus the previous 690780 KiB with the same allocator settings. Feed preparation alone reached 352968 KiB. Input order, concurrent work and cache state affect timing. The audit, 398 raw copies, 1234 ledger hashes, 47555476 ranges across 846 files, 412 totals, central pages after the headers, structural validation and three projections matched. The trace remained at 149 file syncs and 38 mapping flushes. All 634 enabled SDK tests, 11 import-related tests, four platform source graph, architecture and mapped storage gates passed. Strict ingester Clippy passed. SDK Clippy retained unrelated warnings.

### Parallel feed preparation memory

The user approved optimizing feed preparation. Keep the four workers, the same source validation and the all-or-nothing publication. Avoid sorting large already ordered groups, compact chunk events without sacrificing endpoint or date bits, release intermediate storage before combining, and reuse exact date coverage when possible. Keep all overlap and count checks. Compare isolated heavy families, full source reports, readback and memory with the same allocator settings.

The four-largest-feed fixture showed overlapping current and dated vectors during database writes. Write and verify current membership before cohort preparation. Release it after replay unless needed to derive child windows. The incomplete root still guards all output and identity fields are fixed by the receipt before replay.

### Preparation verification

Independent review passed. Four simultaneous large feeds used 448416 and 449544 KiB before and 370040 and 320880 KiB after in alternating runs. Wall times were 5.62 and 5.45 seconds before, 4.48 and 4.52 seconds after. Worker timing affects peak overlap.

The full baseline reached 362532 KiB before the central build and 364292 KiB overall. The first final run reached 202216 KiB before the central build and 351704 KiB overall, taking 77.10 seconds with tests and other imports running. The complete audit, all 398 raw copies, 1234 ledger hashes, 47555476 ranges in 846 files, 412 totals and central data after its headers matched. Central structure and three exact projections passed. The sample still issued 149 file syncs and 38 mapping flushes.

All 13 import tests, formatting and strict Clippy passed. Two recovery subprocess launches failed in an intermediate suite when another build replaced its executable. Repeat the suite without competing builds in the target directory.

The clean full suite passed all 173 enabled tests including both recovery subprocess cases. Back-to-back standalone runs on the same inputs measured 262416 versus 352048 KiB for preparation and 343452 versus 362212 KiB overall (new versus prior). Wall time was 61.95 versus 55.21 seconds, while CPU time was 91.77 versus 97.15 seconds. The memory reduction is repeatable. A full-import speed improvement is not demonstrated. Both audit reports and central data after the headers matched. The SDK and ordinary update path are unchanged.

### Follow-up memory and throughput work

User approved all four opportunities. Internal analysis supports deferring private union reference counts within the existing heap budget until checksums are sealed, with the original path for excess IDs. Retain the same file format, ordinary SDK behavior and durability. For the importer serialize finished audits per feed, stream the final sorted JSON before central construction, retain compact offsets and digests, and recheck all source files with bounded parallelism after central completion. Use balanced merges for large sorted cohorts with bounded carry levels. Keep the four feed workers, exact membership and audit semantics. Compare release measurements to the existing full private fixture and verify correctness before accepting each change. Targets of under 200 MiB and 40 seconds are experimental.

The first combined run matched the previous audit but exceeded both targets. Reduce per-cohort file work inside the approved sorted input path. On the required static source, validate the containing directory once and require regular non-link directory entries for every dated input. Retain the original path keys and containment checks. Store source hashes in binary until serialization and bound pending sorted input by range count as well as levels. Verify the resulting release against the same source and full previous results.

Completed the four approved optimizations. Family audits use one unlinked
scratch file with per-entry digests. The sorted report is synced once.
Four workers recheck the original files after central construction.
Sorted batches carry through at most three levels with early folding.
Internal review prompted a 13-group comparison against the event sweep.
Tests cover changed source bytes, damaged audit entries and linked inputs.

All 176 enabled ingester tests and 635 enabled SDK tests passed. Strict
ingester Clippy and formatting of changed import files passed. Full release
verification matched the audit, metadata, 398 raw copies, 1234 ledger hashes,
47555476 ranges across 846 files and central data after the headers.
Structural validation, all 412 totals and three exact projections passed.
The sample retained 149 file syncs and 38 mapping flushes.

With both documented glibc thresholds, two thin-LTO runs took 45.60 and
71.91 seconds at 259776 and 254540 KiB peak, versus the previous 61.95
seconds at 343452 KiB. A separate two-arena experiment took 43.82 seconds
at 234564 KiB. No allocator default changed. Peak memory improved, but
neither experimental target was reached. Variable server load prevents a
reliable full-import speed claim. The source copy and production are unchanged.

### Stagger large families

User approved controlling simultaneous large imports. The two measured
preparation peaks overlapped a large current file and long histories.
Internal review proposed one worker for large families. Use the largest
parent or child latest file as a scheduling hint with a 4 MiB threshold
(the existing direct cohort threshold in binary record bytes). Drain large
families largest first on one worker and let all workers share ordinary
work once their own queue is empty. Preserve catalog indices, family order
internally, failure cancellation and the single handoff. No new resource
limit or source requirement. Measure the effect on both full and all-large
fixtures, including the cost of serializing unusually heavy workloads.

One worker now drains the large queue before sharing ordinary jobs. Tests
cover ties, missing inputs, the exact threshold and a large child. Strict
Clippy, formatting and all eight focused tests passed. A thin-LTO run on
the 412-feed copy reduced preparation from 257592 to 157980 KiB and overall
peak to 216468 KiB. Elapsed time changed from 42.31 to 43.04 seconds.
The four-large-feed case dropped from 316276 to 153380 KiB but increased
from 3.95 to 7.43 seconds. The distinct two-arena experiment reached
226684 KiB in 44.09 seconds. Keep the existing allocator recommendations.

All 47555476 ranges in 846 files, feed metadata, 398 raw copies, 1234 ledger
hashes, the report and central data after headers matched. The central
structure, all 412 totals and three projections passed. The sample still
performed 149 file syncs and 38 mapping flushes.

Repeat with documented thresholds measured 167844 KiB in preparation and
211280 KiB overall in 49.16 seconds. Report and central data matched.
Independent review found no issues with scheduling or cancellation.
All 177 enabled ingester tests passed with 26 ignored. The central build
now sets peak RSS. The full import still exceeds both experimental targets.

### Central build working set

The user approved reducing private union memory. Internal review and
mapping samples indicate dictionary lookups bring earlier pages back.
Keep the existing Linux-only release of completed chunks and revisit a
bounded rotating portion of older output on chunk transitions. Limit
additional advice to four 16 MiB chunks per transition, keeping total
advised bytes linear. Do not change data, mapping lifetime, budgets,
checksum sealing, flushes or ordinary publication. Measure isolated RSS,
runtime and full private import before retaining this change.

The Linux private union now rotates through up to 32 MiB of previously
released output every 65536 emitted ranges. Normal online updates and the
file format are unchanged. Independent internal review found no defects.
Isolated release comparison reduced peak from 179220 to 143532 KiB and
raised elapsed time from 6.25 to 7.34 seconds. Minor faults rose from
145179 to 254746. The rolling cursor test covers growth and wraparound.

Two complete thin-LTO runs on the 412-feed copy reached 194852 and
194340 KiB in 43.09 and 46.84 seconds. Both met the experimental 200 MiB
target under the documented allocator settings. Neither met 40 seconds.
The report and central data after headers matched in both. Verification
matched 47555476 ranges in 846 files, metadata, 398 raw copies, 1234 ledger
hashes, central structure, 412 totals and three projections. The sample
retained 149 file syncs and 38 mapping flushes. All 636 enabled SDK tests
and 17 enabled import tests passed.

### Preparation CPU and file work

User approved reducing preparation overhead. Sampling the full release
baseline gave 41.46 seconds, 40.47 user CPU seconds and 35.04 system CPU
seconds. The four workers process 135652540 ledger rows. In 1161 of 1234
files the output digest already matches the original. Internal review
identified per-row copies and hashing, repeated dated allocations and
duplicate range passes. Process complete lines in blocks with an oversized
line fallback, hash identical bytes once before independent disk verification,
reuse bounded dated read storage, accumulate counts during decoding and
skip first-seen recomputation for exact snapshot coverage. Preserve source
validation, per-file sync, all corrections and full recheck. Verify against
the full private baseline, including exact audit equality and peak RSS.

The initial block version reduced user CPU from 40.47 to 34.10 seconds
but raised writes from 2903 to 5678 on the large isolated ledger.
Carry the split row in the next 256 KiB block. Sampling showed a large
retention family running last after the other three workers finished.
Prioritize ordinary jobs by total retention.csv bytes, retaining catalog
indices, the large-family lane and the same four-worker limit.

Two large-ledger-first runs took 48.04 and 47.58 seconds. No benefit
demonstrated, so discard that experiment. Preserve the prior scheduling
order. Keep 256 KiB blocks, which reduced isolated write calls to 736.

Final code uses ordinary catalog order with the previous large-family
worker. Block hashing forks only on the first edit. A 600000-character
row and a correction after a clean block exercise the new paths. Internal
review found no correctness issues. Strict Clippy and formatting passed.
The daemon restart case timed out waiting for status in the intermediate
suite and passed in 4.21 seconds alone with the original 20-second limit.
The concurrent import reached 102.91 seconds with 35.56 seconds user CPU.
Final output matched 47555476 ranges across 846 files, feed metadata,
398 raw copies, 1234 ledger hashes, central structure, all 412 totals and
three projections. The trace remained at 149 file syncs and 38 mapping
flushes. No sync, source recheck or read-back verification was removed.

All 178 enabled ingester tests passed on rerun, with 26 ignored. Standalone
paired runs with identical settings measured 48.35 versus 44.07 seconds
elapsed, 41.14 versus 34.70 user CPU seconds, 37.15 versus 35.57 system
CPU seconds and 200672 versus 181132 KiB peak (previous versus final).
Preparation reached central mapping at 39.22 versus 35.20 seconds. Reports
and central data matched. The paired run meets the 200 MiB target but
still exceeds 40 seconds. Timing varies on this shared host.

### Overlap private file completion with range preparation

User approved investigating reduced synchronization waits without weakening
durability. The 50 ms samples attributed about 24.5 worker-seconds to raw
and ledger file syncs. Internal review recommends bounded scoped workers.
Use at most one helper per active feed, never more than four. Hand off at
most three ledgers and one raw file with original handles and expected
digests. Sync and read back each file, then sync the raw directory. Join
before the feed directory sync even for ledger-only feeds. Propagate any
error or panic before report publication. Preserve SDK flushes, central
ordering, completion marker, source recheck and existing file sync counts.
Measure on the private copy and compare with the previous release.

Implemented one scoped helper per active feed with a four-file queue.
The helper checks the original file handle sync and independent length
and digest read-back. The family always joins before feed directory sync.
Internal review found no ordering or deadlock issue. Added a mismatched
digest test proving a helper failure overrides successful preparation.
All 19 enabled import tests, strict Clippy and formatting passed.

Back-to-back thin-LTO runs on the heavily loaded shared host with no
concurrent test or build from this task measured 56.67 versus 44.85
seconds elapsed and 167512 versus 178516 KiB peak, previous versus new.
Central mapping began at 42.38 versus 33.70 seconds. This comparison
does not guarantee a fixed speedup. The time target remains open.
The report and central data matched. Full checks verified 47555476 ranges
across 846 files, feed metadata, 398 raw copies, 1234 ledger hashes, central
structure, 412 totals and three projections. Sample tracing matched all
149 file and directory syncs by path and count, plus 38 mapping flushes.
No SDK or ordinary publication changes.
