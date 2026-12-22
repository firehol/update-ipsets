# SOW-0135 - Bounded live download validation

## Status

Status: completed

Sub-state: M7 and M8 validation finished. Both MaxMind transfers remain unverified live because the key was unavailable.

## Requirements

### Purpose

Validate the ordinary Rust downloader against configured upstream sources.

### User Request

Proceed with M7 after the completed offline comparison. Leave services unchanged.

### Assistant Understanding

Live requests are approved for ordinary sources. Provider validation belongs
to M8. Older Go copies cannot establish parity for a newer revision.

### Acceptance Criteria

- Exercise a bounded scheduled round, restart, conditional reuse and retries.
- Compare matching Go revisions and account separately for gaps and failures.
- Check stored state, timings, memory, I/O and prior-state preservation.
- Use only private copies. No deployment, service changes or new credentials.

## Analysis

The CLI catalog pass is sequential and has no scheduling. The daemon repeats
indefinitely. Use the same dispatch, scheduler and recovery paths in a
test-only finite driver. Import does not bind HTTP validators. Retain the
existing download deadlines, four-worker limit and normal retry policy.
Two internal reviews covered revision matching and bounded scheduling.

## Pre-Implementation Gate

Status: ready

## Implications And Decisions

The user approved live M7. Keep request details and data private. Use only
configured source requests. No automatic broad retries. Select only due
jobs for a bounded follow-up. Count missing environment separately. No
SDK or production service changes.

## Plan

1. Clone the verified import and run one scheduled round.
2. Check eligibility after restart and exercise due requests.
3. Compare equivalent revisions against Go and validate storage.

## Execution Log

### 2026-12-21

Prepared private release validation and recorded the existing Go scheduler
CI failure on the previous commit.

## Validation

Both live rounds passed. Both offline Go comparisons matched 282 sets. All 20 regular fetch tests, 12 daemon tests, strict Clippy and formatting passed.

## Outcome

The live rounds established the behavior below before decisions 63A and 64A. No deployment was performed.

### Live observations

- The isolated optimized initial round ran for 988.38 seconds with 220.43
  user and 203.05 system CPU seconds and 408,236 KiB maximum RSS under
  concurrent host load. GNU time reported 1,203,600 input and 21,586,104
  output filesystem blocks. These figures include publication and recovery.
- Of 332 non-provider sources, 282 applied, 49 were unavailable and one
  CSV input was rejected. Four applied sources were static. HTTP returned
  279 full successes, 21 missing, four forbidden, two gone, one 520 and
  one 522. Five transfers failed without a response. Two missing environment
  values affected 13 artifact children and one ordinary source. The old
  internal static URL is unsupported. Current repository static entries
  separately matched all 14 imported ranges and 592,708,864 addresses.
- All 50 unsuccessful jobs retained byte-identical prior feed files, raw
  bodies and ledgers where present and had retry deadlines. The first
  round applied 105 identical imported bodies with zero membership change.
  There were no imported request validators.
- The initial 282 successful inputs all matched Go processing of the
  receipt-verified bytes. Twelve merges were ready. The anonymous merge
  requires M8 provider data. Reopening restored the completed schedules.
- A 10.76 second follow-up selected four due feeds. Two conditional 304
  responses left files and history unchanged. One conditional 200 added
  22 and removed 23. A second 410 preserved the failure start and advanced
  the failure count from three to four, doubling the delay to 16 minutes.
  Both central databases validated and matched all 412 feed counts.
- Go had marked 47 ordinary feeds archived. Its scheduler skips them
  (pkg/scheduler/snapshot_build.go:238). Rust scheduling is independent of
  merge health per the current spec. Fifteen archived sources were applied.
  An HTML response to cleanmx_viruses replaced 12,190 members with zero.
  Both implementations matched on the wrong format. The CSV counterpart
  rejected the page. A different feed, threatview_c2, dropped from 750 to
  16 with a short text response. No validity policy was changed.

### Decisions 63A and 64A — approved follow-up

The user approved automatic weekly retries for archived feeds indefinitely,
and preserving previous data with a visible warning for clear format
mismatches. Use the existing archive health classification. Anchor a week
to the recorded attempt, including imported evidence. An overdue feed is
due now. Ordinary success resumes normal scheduling. Keep interrupted work
and clock deferrals recoverable. Shared artifact downloads must still serve
active children. Use the weekly cadence when all children are archived.

The saved XML incident and CSV counterpart establish a clear HTML document
in place of structured input. Reject identifiable HTML at XML/RSS and CSV
processor boundaries through the existing rejection mechanism. JSON and
archive decoders already reject HTML. Preserve HTML-specific processors and
generic extractors that intentionally consume web pages. Empty sets and
large decreases alone are insufficient evidence of an invalid format.
Verify using private fixtures and saved responses only. No live requests.

### Offline implementation and verification

- Scheduler and merge evaluation share the archive threshold. The daemon
  wakes for threshold crossings within a longer backoff and updates merge
  eligibility. It remembers the ordinary deadline for changes in health
  settings. A clock-deferred artifact child retains its retry even when
  another child fails. Tested three successive weekly retries with restarts.
- On a fresh private pre-round clone, recovery rejected the original saved
  HTML responses to both XML and CSV. After a second recovery each had
  one quarantine record. Seven existing files per source remained identical.
  The original 12,190 and 4,519 addresses remained. Neither source had a
  previous cached raw body. The daemon fixture verified the bounded
  input_rejected event and retry. A valid empty XML replaced prior members.
- With networking disabled, extraction accepted 281 of the 282 initially
  applied bodies. Only cleanmx_viruses was rejected. This replay checked
  extraction, not another full publication. The Go streaming fixture suite
  passed. The earlier full-set comparison describes the pre-change round.
- No new upstream requests, production changes or SDK changes. Provider
  downloads remain outside this milestone.
- Final checks passed with 153 library, 13 daemon and 20 catalog tests,
  plus the explicit offline Go streaming comparison. Strict all-target
  Clippy, formatting of changed Rust files and git diff checks passed.

### M8 extension — provider validation

The user approved proceeding to the provider pass. Extend this same bounded
validation with one ingest-once per typed provider on an empty private root.
Use the repository catalog for family assignments. Check missing credentials
without sourcing new ones, verify recovery and family coverage, compare
matching saved inputs offline and distinguish unavailable live revisions.
Keep provider bodies and logs private. No production changes.

### M8 results

A fresh release build with thin LTO checked 341 sources and 13 merges.
Nine serial CLI attempts took 41.43 seconds in aggregate, including startup,
recovery, acquisition and publication. Maximum per-process RSS reported by
GNU time was 93,864 KiB. Seven published live generations. Both MaxMind
attempts reported unavailable because the environment lacked the license
key. Original saved MaxMind archives supplied the two offline generations.
With networking disabled, retrying both without a key preserved their
manifests and every generation file byte for byte. Recovery succeeded.

| Provider | Input | IPv4 ranges | IPv6 ranges |
|---|---|---:|---:|
| CAIDA | Live | 415,661 | 96,253 |
| DB-IP ASN | Live | 413,112 | 76,743 |
| DB-IP country | Live | 366,769 | 344,474 |
| GeoLite2 country | Saved | 321,539 | 205,137 |
| IP2Location | Live | 296,843 | 760,750 |
| IPdeny | Live | 143,371 | 69,224 |
| IPIP | Live | 528,621 | Not supplied |
| IPtoASN | Live | 405,962 | 94,375 |
| GeoLite2 ASN | Saved | 424,144 | 103,889 |

Private offline checks verified all 12 component hashes, reopened selected
generations and compared all 17 supplied mappings. Eight IPv4 mappings
matched production Go digests. CAIDA Go produced 301,036 IPv4 runs.
An independent sweep verified every Rust range for both families by choosing
the longest covering prefix, breaking equal-prefix ties in input order.
For equal upper endpoints the more specific prefix starts later.

For IPv6, independent raw archive and text parsing reproduced normalized
ranges and labels. Separate Go MMDB iteration with aliases skipped matched
all ASN and organization ranges, also checked at every selected endpoint.
The initial comparison tool mistakenly omitted empty country labels. Retaining
these labels matched both raw IPdeny families and the Go IPv4 digest.

A separate clone of the M7 follow-up with the seven live selections produced
13 ready merges on two evaluations across reopen. None of the geographic
inputs supplied anonymous ranges. The synthetic input was correctly empty.
No live MaxMind transfer or authentication was verified. No deployment.

### Integrated replay

Following approval to proceed, combine the existing M7 and M8 validation
on a fresh disposable baseline. Replay saved receipts offline through the
release recovery path, check rejection and publication, compare ordinary
feed state, add verified providers and reevaluate the merges. Reopen and
validate the central file. Use no new upstream requests.

Review identified two gaps within 63A and 64A. Track the leading XML
declaration, comment or doctype across physical CSV lines with constant
state. Forward rejections encountered by daemon recovery to bounded events
and settle a matching running ordinary job against its original attempt.
Keep the existing recovery path for incomplete shared transfers and jobs
without evidence of an outcome. Verify startup, backoff and repeat restart.

The isolated release recovery run processed 283 saved inboxes in 343.78 s
with 416,056 KiB maximum RSS. This measures serial recovery of a backlog,
including window updates. The executable preceded the two review fixes.
All 281 valid ordinary updates matched the original live round in decoded
ranges, raw bodies, feed metadata and three historical ledgers. The other
51 ordinary sources matched the baseline in those files where present.
Two wrong-format responses produced rejection records. Network isolation
prevented name resolution for three sources without changing their results.

Using the initial failure snapshot with the XML failure restored from the
baseline, seven live provider generations and two saved ones, all 13 merges
were ready and unchanged after reopen. SDK validation passed and all 413
central cardinalities matched the individual feed states. This exercised
saved input recovery and composition, not a simultaneous live daemon round.

After the review fixes the extraction replay again accepted 281 of 282
previously applied bodies. The daemon regression test confirmed a single
recovered warning, one additional failure and no early request across two
restarts. Passed 153 library, 20 catalog, 14 daemon and four explicit
provider parity tests, strict Clippy and formatting. No deployment.
