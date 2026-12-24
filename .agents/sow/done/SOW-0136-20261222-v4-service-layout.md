# SOW-0136 - Per-feed publication and two-service installation

## Status

Status: completed

Sub-state: deployed and verified locally, signed checkpoint authorized in decision 73A

## Requirements

### Purpose

Run the new ingester locally with historical continuity, independent API availability and separate resource accounting.

### User Request

Use natural names, private per-feed directories, atomic updates, the lab history and two systemd services. Run no Go daemon here.

### Assistant Understanding

Facts: a local inert mirror exists. The writer has crash recovery and an exclusive root lock.
Inferences: the existing status endpoint can be served passively while broader API work proceeds.
Host settings confirmed by decision 69A.

### Acceptance Criteria

- A reader sees complete old or new feed data across normal updates, interruption and recovery.
- Preserve all historical inputs and verify a fresh staged import before cutover.
- Independently check both services, status, resource accounting and restart behavior.

## Analysis

Sources checked: ingester/src/{layout,store,daemon}.rs, store/{import,workflow,ledger,batch}.rs, daemon/{monitor,schedule}.rs and provider/recovery.rs.
Current state: membership is replaced before ledger completion and raw publication. A metadata rename alone cannot protect the older revision.
Risks: inconsistent readers, writer lock conflicts, historical loss, schedule collisions and service permissions.

## Pre-Implementation Gate

Status: ready

Problem / root-cause model: active data is split across spool and state and only one process owns recovery.
Evidence reviewed: source paths above, prior import and daemon tests and local installation guidance.
Affected contracts and surfaces: root layout, schedules, import, replay, reader boundary, CLI and units.
Existing patterns to reuse: SDK immutable publication, atomic JSON, journal replay, private standalone import and bounded status server.
Risk and blast radius: new layout requires a fresh root. Keep the old mirror and a frozen source copy intact. No in-place conversion or live lab changes. Roll back by withdrawing new readers and restoring the intact prior directory under approval. Never discard newer history.
Sensitive data handling plan: private staging, restricted environment, aggregate evidence only.
Implementation plan:
1. Co-locate raw, processed, metadata, history and schedules. Publish metadata last with committed ledger lengths and retain the prior immutable files through publication.
2. Split the passive API from the writer and validate both before installation.
3. Refresh into private staging, freeze and verify inputs, import beside originals, verify and switch only after validation.
Validation plan: long-history fixtures, interruption and replay, independent readers, catalog and provider tests, original checksums, timestamps, rows, cohort counts, snapshots and central membership checks. Verify rollback sources remain intact.
Artifact impact plan: update AGENTS.md, project operations/testing skills, ingester spec and README. No separate end-user skill identified. Close with the work only upon approved commit.
Open-source reference evidence: firehol/iprange @ 95a27965, v4/rust/iprange-livedb/src/live_sidecar.rs and publication.
Open decisions: detailed API and deployment settings beyond the approved layout require review before use.

## Implications And Decisions

- 65A uses language-neutral installation names.
- 66A groups feed files under data/feeds and keeps provider, artifact and central data distinct.
- 67A publishes complete immutable files and metadata with committed CSV byte lengths. The active generation remains readable during preparation. Live SDK databases retain their own snapshot boundaries.
- 68A uses a manual staged migration and retains the original mirror outside the final tree.
- The user requires two services, update-ipsets-ingester and update-ipsets-api. Only the ingester owns updates and recovery.
- 2026-12-23 decision 69A authorizes the non-login update-ipsets account, user manager, database compression policy, installation and startup of both units with loopback API on port 18889. Refresh the lab again before import, verify and retain the prior mirror.

## Plan

Implement and verify the layout, separate the service entry points, rehearse migration and verify local operation.

## Execution Log

### 2026-12-22

Reviewed the writer and passive reader contracts before implementation.

### Publication implementation and initial checks

- Grouped schedules and migrated ordinary, provider, shared artifact, import and replay paths. The selected immutable pair alternates slots. The descriptor contains committed lengths and the reader pins file handles and rechecks selection. The old names are retired only after publication.
- Review identified missing import isolation, replay checksum and prior ledger length checks. Added all three. No additional sync of a separate raw cache directory is needed.
- Added a standalone passive API and optional embedded listener disablement. Prepared systemd templates and verified their syntax with the release executable substituted at its private build path. Deployment settings await decision 69.
- A complete lab transfer was followed by an incremental pass. A broad dry run encountered a transient unrelated entity file. Two further passes scoped to importer inputs ended with zero changed and zero removed files. The original installation remains untouched.

- The user requested latest stable dependency pins. Registry inspection found newer ingester releases for zip (9.10.1) and maxminddb (0.34.1). Refresh these and resolve compatible transitive versions with Cargo. Preserve the separate SDK workspace's existing constraints and test the resulting locked release and matching worker.

## Validation

- Private release import before dependency refresh completed in 73.53 seconds, peak RSS 276648 KiB, under shared host load. 412 selections, 52 prior failures, one approved zero-date warning. SDK validation and all 412 central cardinalities matched across 13419025 ranges.
- Verified 398 raw hashes and 1234 ledger hashes, 135758706 data rows and 3540833145 bytes. Checked published lengths, metadata and applicable original latest timestamps. Report recorded 33598 prior snapshots and one approved row correction.
- 389 cohort indexes matched. 12 were absent. Independently parsed all available indexes. For the other 11 feeds the 93 differing counts agreed with the respective original dated binary headers. No source was changed.
- Initial test fixture name corrected. A concurrent rebuild interrupted subprocess respawn in an early run. Fresh complete run passed 155 library, 20 catalog and 15 daemon tests including process crashes and separate API. Clippy passed. The refreshed build passed the same 190 tests, with 30 opt-in/helper tests ignored. Formatting, Clippy with warnings denied and the thin-LTO release build passed.
- The second import finished in 59.40 seconds with 354780 KiB peak RSS. The full audit, 412 metadata files and central counts were identical. Independent SDK validation, raw and ledger checks and recovery passed. New files have distinct SDK headers. All bytes beyond both header pages matched for 412 current, 412 first-seen, 22 recent-removal and one central database.
- Release smoke test on a private static catalog kept one API process running across three writer processes. It returned 503 before the first status, observed each selected raw body and ledger size, and reported the stopped writer between runs. Neither service is installed.

- An independent SDK traversal compared each central projection with every range of its corresponding immutable database. All 412 passed.

## Outcome

### 2026-12-23 local installation

- Decision 69A included a fresh lab sync. Staged a private reflink copy and refreshed importer inputs until pass four reported zero transfers and zero removals. Kept displaced files outside the frozen copy and preserved the original mirror.
- Applied the reviewed Btrfs compression policy to the dedicated staging parent before initialization. All 4239 data paths passed the final policy check. The non-login account has a lingering manager. A transient user service probe succeeded.
- Release import took 37.67 seconds at 292368 KiB peak RSS. Verified 412 central cardinalities over 13395557 ranges, SDK structural validity, 398 raw hashes, 1234 ledger hashes, 135782213 rows and 33615 prior snapshots. The single approved timestamp repair and verified zero-date fallback were retained. All 124 differences across 25 cohort summaries matched the dated file headers. 375 summaries matched exactly and 12 were absent. Restored 51 failure records.
- Recovery succeeded under both staging and service accounts. Verified installed units, enabled both at boot and observed independent processes and fresh status for 341 catalog sources. Netdata exposes CPU, RAM and disk I/O per unit. Checked 14 live publications against raw hashes, selected membership files and committed CSV lengths. Two structured inputs returned HTML and were rejected. Other work continued.
- Local installation is running. The passive API currently serves status only. The first round and sustained operation are still being observed. No service changes were made to the lab.

## Lessons Extracted

Pending.

## Followup

Remaining telemetry, integrity checks, transaction history and dashboard work is tracked in .agents/sow/pending/SOW-0137-20261223-ingester-observability.md.

## Regression Log

None yet.

## Regression - 2026-12-23

At the first shared artifact the writer failed and restarted repeatedly. The systemd unit used ProtectHome=yes, which hides /run/user. A direct manager query as the service account returned LoadState=not-found for the journaled job. The same read-only query under the identically protected API mount namespace returned permission denied. The earlier account-level probe did not exercise unit mounts. The transfer journal and private staging remain owned by normal recovery. Never manually clear them.

Decision 70 proposed an ingester-only mount correction with a manager dependency and a same-sandbox preflight. Leave the API unchanged. Decision 71 proposes versioned status and feed reads, classified diagnostics, timings and explicit last-known status on recovery. Preserve normal replay and retention rules. Await approval before changes.

Private reproduction used a synthetic job and inert fixture. With an unreachable user manager, recover reported the artifact manager failure, while daemon logged only recovering and failed and emitted an empty status. The journal and staged fixture remained intact. The same recover command with its usual user manager completed and retired only the synthetic transfer. This tests the recovery mechanism without accessing the installed staging files.

Decisions 70 and 71A approved. Repair this local trial autonomously. Test the dedicated user runtime mount in the service namespace before applying it, then verify recovery and the shared transfer. Extend the existing bounded loopback server with /api/v1/status, /api/v1/feeds and /api/v1/feeds/<name>. Keep /status. Report safe typed causes, measured monotonic durations and explicitly timestamped previous feed state on startup failure. Test private failures, restarts, secrets, paths and live status. Retain the previous binary for rollback. Do not change data retention or retries.

The corrected unit passed a manager query and transient job inside equivalent mounts. Restarted only the writer. It recovered the existing journal and applied all 13 shared feeds without another restart. The restart counter retained the previous 254. The installed API continues to serve /status. The versioned contract is under private validation.

Independent review found catalog errors preceding status publication and lost categories for shared settings, timeouts and recovered HTML. Preserve those distinctions and provider HTTP codes through the existing scheduling paths. Do not change retry deadlines or accept older bytes after a source change.

The first complete status contained 296 applied, 6 unchanged, 37 unavailable and 2 failed sources. Both CleanMX responses were HTML. All 13 merges were ready. Two previously unavailable feeds subsequently applied. A private instance of the versioned API read a copy of the pre-upgrade status file. Both status routes and the feed index agreed, and all 341 individual routes returned the corresponding row and observation time. No installed binary was replaced.

Final validation for decisions 70 and 71A passed formatting, Clippy with warnings denied, 157 library tests, 20 catalog tests and 17 daemon tests. The default suite skipped 30 optional cases and subprocess helpers. The earlier stale generic transfer expectation now asserts missing_environment and unchanged prior bytes. Test coverage includes provider status, discovery body timeout, retained HTML classification, invalid catalog and repeated failed recovery. The optimized thin-LTO release passed a private two-process test covering local publication, all five timings, a synthetic HTTP 503, redaction and a stopped writer. Verified the installed unit against the rendered template and retained an exact copy of the running executable. No versioned API rollout or repository push in this step.

### 2026-12-24 local release activation

Decision 72 approved installing and restarting both local services. Compare worker and release hashes, retain the previous binary, replace the shared executable atomically, restart and verify the reader first, then restart the idle writer. Verify both processes, heartbeat, versioned feed details and actual scheduling. Keep the installation data and lab unchanged by rollout. The previous binary read private new-format schedules and preserved deadlines and failure counts.

Both processes were verified against the installed inode. The reader served the old writer's snapshot and then reported stopped, recovering with the original 341 rows and observation timestamp, and running with 341 preserved last-attempt dates and 13 merges. Observed fresh heartbeat, zero new automatic restarts and matching live list and individual measurements for dshield, feodo and tor_exits. Private rollback rehearsal passed including clean shutdown of both versions after correcting the test harness executable identity check. The installed worker was byte-identical. No lab changes, refresh or forced retries.
