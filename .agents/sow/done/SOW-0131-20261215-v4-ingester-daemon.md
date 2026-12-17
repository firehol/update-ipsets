# SOW-0131 - Rust ingester M3 daemon

## Status

Status: completed

Sub-state: validated and independently reviewed. Local signed checkpoint authorized by decision 50A on 2026-12-17.

## Requirements

### Purpose

Maintain the configured feeds in a private v4 root at their own cadence.
Survive process interruption and upstream failure without losing prior data.

### User Request

Proceed autonomously from the published ingestion checkpoint, using internal
delegation with a separate reviewer. Production configuration, service changes
and the parallel deployment remain outside this milestone.

### Acceptance Criteria

- Reuse the static catalog, validate scheduling inputs and retain the root lock.
  Recover existing work before dispatch. Preserve all existing one-shot commands.
- Show due times, retry deadlines, persisted attempts and clean restart under
  deterministic clocks. Demonstrate isolation, fairness and serialized writes.
- Exercise ordinary HTTP, static, artifact and provider paths. Prove 304 handling,
  validator identity, partial provider changes and interrupted parent fan-out.
- Prove graceful shutdown and restart through process tests. Expose missed work
  even if a logger is blocked. Redact URLs, credentials and provider bodies.
- Measure elapsed time, memory, CPU and I/O using private fixtures. Record limits
  and independent review before requesting closure.

## Analysis

The checked-in catalog contains 341 sources. All have frequencies. Of the 18
zero-frequency sources, five are static and thirteen are children of the same
hourly DroneBL artifact. The shortest positive period is three minutes.
The 13 merges stay out of scheduling. Existing window updates follow the parent.

The Go scheduler uses minutes since the last check, with up to ten minutes of
slack and exponential retries. Its cache is saved asynchronously. The Rust
catalog pass instead walks once under a retained lock. HTTP validators come
from applied receipts. A successful unchanged response has no distinct durable
schedule record. The provider importer releases accepted components after
settlement, so a mixed 304 and changed response cannot alone rebuild a bundle.
Keeping every generation will eventually exhaust the 16 GiB provider limit.

## Pre-Implementation Gate

Status: ready

- Problem and evidence. See pkg/scheduler/snapshot_build.go:233–323,
  pkg/engine/cache_persistence.go:208, ingester/src/catalog.rs:15–38,
  pass.rs:22–146, fetch.rs:211–245, provider/acquisition.rs:239–266 and
  provider/publish.rs:356–390. SOW-0130 reserves reclamation for this milestone.
- Surfaces and reuse. Extend the Rust CLI and library only. Reuse layout::Root,
  store::recover, durable file helpers, acquisition sessions and SDK publication.
  Keep configuration static until restart. No history import, site or reload.
- Risk. Failed metadata writes, lost attempts, stale validators and interrupted
  fan-out can skip needed work. Bound concurrent downloads and serialize commits.
  Uncertain publication halts mutation. A failing source retains its old data.
- Sensitive data. Use generated loopback inputs and short private scratch.
  Never persist expanded credentials or log bodies, URLs, headers or secret
  environment values in code, fixtures, docs, skills, instructions or evidence.
- Validation. Compare schedule cases with Go. Use fake time and loopback HTTP,
  signal and crash subprocesses, broken and blocked log pipes, independent status
  readers, retained-generation limits, competing locks and repeated recovery.
  Run Cargo from ingester with locked dependencies and sequential build phases.
- Artifact impact. Update ingester README, canonical ingester spec, project
  instructions and coding/testing skills. No existing public API, web frontend
  or end-user reporting skill changes. Only repository code was used as evidence.
- The approved interpretation below resolves the original retention and monitoring choices.

## Implications And Decisions

47. The user requested both reporting methods. Provide structured logs and
an atomic status file plus read-only HTTP status. This addresses reporting.
It does not authorize network exposure, deployment or any change to production.

48. The user requires preservation of what is currently retained and permits
changes to how it is stored. Neither earlier retention option is assumed.
Stop before implementation if the retention baselines differ. The Go and Rust
baselines below do differ. No cleanup or deletion is authorized by this analysis.

49. The user requires all or nothing. Publish only a complete validated provider
bundle. On any required component failure leave the prior complete bundle
selected. The approved interpretation below resolves reuse of a verified component.

### Retention evidence

- Go uses one committed input path per provider. See pkg/engine/helpers.go:87–112,
  download_stage.go:322–341,490–537, download_queries.go:95–119 and
  helpers.go:559–584. A temporary file and a staged replacement can coexist
  with the current source. They are recovery inputs, not a series of backups.
- Go's four ASN formats also use fixed extracted database paths. The five
  geographic formats parse the current archive. See pkg/engine/format_handlers.go:57–98,
  asn_provider_processing.go:87–143 and geoloc.go:67–92. Provider freshness,
  counts, extrema, version and failure state live separately in the cache
  (pkg/cache/entry_config.go:303–333 and entry_lifecycle.go:530–549).
- The nine provider entries have no history windows. They bypass ordinary set
  processing (pkg/engine/process.go:62–72). Ordinary feed ledgers, active cohorts
  and window snapshots remain separate (finalize.go:41–99, retention_update.go
  and feed_body_stage.go:280–370). The migration backup in
  scripts/sync-from-bash-version.sh:226–251 is independent of normal refreshing.
- Rust retains every successful mapping generation within a 16 GiB admission
  budget per provider including build reservations (ingester/src/provider/publish.rs:332–389).
  Accepted raw components are withdrawn on settlement cleanup (acquisition.rs:404–423,
  474–535). Rejected evidence is stored separately (recovery.rs:269–341).
  A current v4 mapping cannot reconstruct the original downloaded archive.
- Evidence is from the checked-out code and shipped configuration. The local
  lab sample contains only ordinary feed directories. A subsequent read-only lab inventory
  succeeded after host identity verification. External backups and production
  storage are outside the evidence collected.

### Lab retention verification — 2026-12-15

- The four configured ASN provider names each have one source and one extracted
  database. A fifth name, maxmind_geolite2, has a pair dated April 2026 and no
  matching current ASN YAML filename. Preserve this independent identity.
- Five geographic providers each have one source in lib/geolocation. Five
  same-named source files also exist in data. Four have March–April dates and
  different sizes from the November–December library copies. IPIP has matching
  size and timestamp but separate inodes. No byte equality was inferred.
  The current Go code writes the library paths. This inventory does not show
  an automatically maintained previous version.
- None of those provider names had a dedicated feed ledger directory or a
  history snapshot directory. The wider installation had 1,706 history.csv
  files and 33,827 snapshots across 22 parents. Preserve these independently.
- No remote changes. No credentials or raw provider contents inspected.
  Distinguish the recurring Go policy from pre-existing files when designing
  the new storage. Never infer permission to remove older files.

### Approved interpretation — 2026-12-15

The user confirmed the retention summary and instructed implementation to proceed.
47 includes logs, a status file and read-only HTTP monitoring. Use loopback only.
Run all configured sources at their configured cadence with bounded parallel
ordinary acquisition and one writer. Stop dispatch on SIGTERM or SIGINT and drain.
48 preserves one complete current raw download and its processed counterpart,
current uninterrupted first-seen membership, bounded removals for windows and
indefinite numeric ledgers. Provider statistics remain distinct from IP history.
Preserve existing data and old identities. Retire only superseded daemon-owned
copies when readers and replay are safe. No migration or existing-root cleanup.
49 requires a complete refresh or no change. A verified unchanged raw component
confirmed by its upstream can participate. Missing, stale or failed components
cannot substitute for successful checks. Preserve the previous bundle on failure.

## Plan

1. Establish eligibility, retry and configuration identity rules and test them
   against Go cases. Persist attempt state independently of content stamps.
2. Share source dispatch and classify success, unchanged, clock deferral,
   acquisition failure, input rejection and uncertain publication. Verify
   changed configuration cannot reuse a stale validator.
3. Add provider bundle refresh and restart-safe artifact fan-out, then bounded
   acquisition and serialized publication. Enforce the selected retention rule.
4. Add the daemon command, observable progress, signal handling and shutdown.
   Verify restart and fault behavior, document results and obtain independent review.

## Execution Log

### 2026-12-15

- Verified the signed SDK and ingester checkpoints on their default branches.
  Internal investigations covered scheduling, acquisition and lifecycle separately.
  Cross-checked the 341 source entries. No production service was accessed.

## Validation

See the execution and validation evidence below.

## Outcome

Decisions 47–49 implemented. Decision 50A authorizes local closure with the implementation. No push or deployment.

### Reference validation and test plan

The four focused scheduler tests for timestamp fallback, static changes, margin
and retry, and artifact backoff passed. The entire Go scheduler package then
passed offline with the existing module pins. The initial local cache lacked
netlink and netns. Resolving those two reference dependencies did not change
go.mod or go.sum.

| Case | Expected check |
|---|---|
| 120-minute healthy source | Due exactly 121 minutes after check, independent of content age |
| 60-minute source with three failures | Retry at 16 minutes |
| 60-minute source with twelve failures | Normal retry capped at 60 minutes |
| Success or validated 304 | Reset failure count without changing content history on unchanged bytes |
| Restart immediately before or after a deadline | Same due result as uninterrupted scheduling |
| Changed static input | Run on restart even after successful zero-frequency materialization |
| Artifact parent failure | No stale child build, one failed parent transfer for the round |
| Accepted input interrupted before apply | Replay before redispatch, no duplicate history |
| Provider with one changed component | Rebuild one consistent pair or preserve the previous selection |
| Stalled worker | Status distinguishes progress age from process liveness |
| Uncertain publication | Halt new mutations and preserve recovery evidence |

The first three rows follow pkg/scheduler/scheduler_test.go. Go has an additional
health-based extension to 128 minutes after six failures on an unmaintained
hourly source. The proposed Rust scope uses the ordinary cap without importing
the Go health classification subsystem. Reject missing frequency for daemon
scheduling only. Existing one-shot commands continue to accept it.

### Baseline CI

CI on a9838b2 passed coverage, hygiene, quality and SARIF jobs. The build job
stopped installing the UI test browser because Playwright rejected the Ubuntu
26.04 runner. SDK 8fedaef6 passed CodeQL and Scorecard. Its benchmark could
not locate the worker under the new Cargo output path. C coverage, publish
and big-endian jobs also failed. These are separate from daemon acceptance.

### Conditional fetch baseline — 2026-12-15

Three independent invocations of the existing debug ingest-once binary used
one private root and a loopback server. The first request had no validator.
The response had Last-Modified 2024-01-01. The second request sent that date,
received identical bytes dated 2024-01-02 and reported unchanged. After the
configured URL path changed, the third request still sent 2024-01-01. Its 304
was accepted as unchanged. There was no prior representation for that URL.

This confirms two distinct issues at ingester/src/main.rs:95–103 and
ingester/src/fetch.rs:211–245,343–345. Test both a same-identity third request
and a changed-identity request. Never use an unrelated validator as evidence
that the selected data is fresh. Keep monotonic applied stamps independent
of validator refresh. Changing processing rules also needs fresh interpretation
when identical bytes would otherwise short-circuit before application.

### M3 implementation and independent review

- Added daemon startup, per-job durable scheduling, parallel ordinary downloads
  and one publisher. Each due set is ordered by deadline and name. Workers send
  completions through a bounded channel so a waiting peer cannot hold up an
  accepted download. A group has at most four ordinary members. A single
  provider or artifact family can delay the next group until it settles.
- Added signal-hook 0.4.6 with default features disabled after checking the
  registry. Cargo resolved signal-hook-registry 1.4.9. The daemon accepts
  SIGINT and SIGTERM, drains admitted work and reports a separate heartbeat
  while work is pending. Monitoring uses loopback only. No service changes.
- A bare inbox can survive a catalog edit. New ordinary receipts therefore
  retain processor steps and window lengths before rename. Legacy bare receipts
  retain their previous recovery behavior. A schedule is bound to the selected
  stamps. An intervening one-shot update invalidates an obsolete static success.
- Independent provider review found HTTP 206 acceptance and delayed predecessor
  validation. Fresh downloads now require 200. Verify the old raw checksums
  and open its supplied family files before switching the manifest.
- Independent acquisition and scheduling reviews found redirected conditions,
  same-second artifact replay, catalog edits during recovery, stale static
  schedules and heartbeat lifetime on unwind. Limit conditions to a direct GET,
  reissue redirected requests unconditionally, hash local bodies before stamp
  selection, retain deferred fan-out, bind schedules and preserve input policy.
  Use fallible thread creation and end the heartbeat on unwinding.
- The release Go oracle comparisons passed for the production streaming
  processor and four provider tests covering nine formats, malformed data,
  extended headers and the intentional CAIDA precedence difference. Cached
  CAIDA, IP2Location, IPdeny and IPIP imports passed with seven components.
  No credentialed provider was contacted. The three supervised artifact tests
  and the invalid-output transfer test passed using private transient units.
- Coverage limits. Native Linux process interruption does not establish
  power-loss durability. These are isolated functional checks with test roots,
  not a production-scale comparison or a week-long run. No deployment, history
  import, health classification, reload, merge generation or service changes.

### Validation results

- The locked offline suite passed 125 library, 17 catalog and nine daemon
  process tests. The default run excludes 23 explicit gates and helpers.
  Separate gates run above include supervisor, processor and provider tests.
  The shipped catalog test constructs schedules without contacting upstreams
  and checks the shared parent deadline across restart at three fake times.
- A separate serial GNU time run of the prebuilt debug process suite passed all
  nine tests in 30.39 seconds with 1.07 user and 2.57 system seconds, maximum
  RSS 20,696 KiB and 320 filesystem inputs / 204,488 outputs as reported.
  This includes process startup, fixture writes, intentional waits and crash
  recovery while the library suite was running. It is not a capacity estimate.
- Final read-only internal review found no remaining blockers in the previously
  reported areas. Subsequent M1 compatibility verification added full-body
  comparison for a policy-0 receipt without an identity binding. A byte match
  preserves that membership and history without accepting an unverified 304.
  All 26 focused scheduler, monitoring, fetch and legacy tests passed.
  Formatting, diff whitespace and locked offline all-target Clippy with
  warnings denied passed.
- After the policy-0 compatibility change, all 17 catalog and nine daemon process tests passed again.
