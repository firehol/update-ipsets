# Experimental v4 ingester

This experimental command supports catalog checking, one-feed ingestion,
a catalog pass, scheduled ingestion and crash recovery into a new private root. It supports IPv4 sources using
processor pipelines and whole-day history windows. ASN and geolocation
providers have a separate IPv4 and IPv6 import path.
Offline legacy history import uses a separate new root. Service deployment remains outside this milestone.

Requires Rust 1.89 or newer and a sibling `iprange` checkout containing
`v4/rust/iprange-livedb` and `v4/rust/iprange-text`. The SDK retains its own
Rust 1.74 minimum. Validation currently uses installed stable Rust 1.97.1;
the declared minimum has not been tested with a separate compiler.

From this directory:

```sh
cargo build --locked
cargo run --locked -- check-catalog --config ../configs/firehol
cargo test --locked
```

The local Cargo configuration reuses `../../iprange/v4/rust/target`.
Run Cargo from this directory; `--manifest-path` from another directory
alone does not load this directory's Cargo configuration.

The checker reports source and merge counts. Exit status is 0 for success,
1 for errors (including clock deferral), and 2 for incorrect arguments.
`--help` prints usage. Output write failures do not panic or change status.

The supplied directory must contain `sources/` and `merges/`; `artifacts/` is optional. YAML files
are read recursively, in sorted path order; later files replace entire
same-named entries within each catalog. Unknown fields are ignored.
At startup, the ingester reads optional `runtime.yaml` once. It retains only
the feed health thresholds, including category overrides. A nonempty
`categories.yaml` registry constrains those overrides. Missing settings use
Go defaults. Restart to pick up configuration changes. Configuration errors
report a file and failure class
without echoing YAML values. Feed and merge-input names use the SDK rules.

A successful check validates the retained fields and names. It does not
check URL reachability, processor availability, merge dependency existence
or cycles, or whether M1 can ingest a particular source. It validates provider roles, formats and family assignments.

All three top-level catalog sections are read from every selected YAML file, regardless
of which directory contains it. Processor numeric and boolean argument
spellings are preserved, including aliases; unknown fields are not retained.

To ingest, supply an existing empty/private directory owned by this ingester:

```sh
cargo run --locked -- ingest-once --config ../configs/firehol --root <directory> --feed dshield
cargo run --locked -- recover --config ../configs/firehol --root <directory>
```

Use a new root, never a legacy deployment/history directory. Root ownership
is locked across recovery, download and application. Each ingest first replays
accepted updates and rebuilds pending windows. A clock deferral prints the
Unix second after which to retry; existing state is preserved.

State lives under `data/feeds/<name>/` and `data/central/`. All IP data uses
SDK v4 databases; CSV files contain numeric history, change and retention
rows. `spool/inbox/` holds accepted bodies until application completes, and
`data/feeds/<name>/` keeps the latest accepted raw body. Keep the whole root when
recovering; do not edit journals or databases by hand. The offline import command
below requires a separate destination. There is no public serving integration.

The matching SDK worker must be available alongside the executable for SDK
operations that require it. Build it from the sibling Rust workspace with
`cargo build --locked -p iprange-livedb --bin iprange-v4-worker`.
Directory synchronization and process-crash replay are validated on native
Linux; these checks are not proof against power loss or filesystem corruption.

Reclamation reuses retired pages but does not guarantee a stable file size.
The measured small alternating-update workload continued growing because the
SDK replenishes allocator reserve pages from the file tail. Long-running
capacity planning must account for this; M1 is not a deployment approval.

New accepted updates apply the legacy normalized-output safeguard: singleton
`0.0.0.0` and the entire IPv4 space are omitted, including unions that become
the entire space. Other prefixes containing zero remain intact. CLI outcomes
report `filtered_zero` and `filtered_full_space` separately from parse errors.
Already accepted M1 work retains its original policy during recovery; unchanged
old bodies are not rewritten. Recovery journals retain processor arguments.

M2 work adds processor support and static sources to `ingest-once`. The catalog
checker now reads optional `artifacts/` definitions as well as sources/merges.
Static sources use the same durable inbox and update-stamp rules as HTTP feeds.
Document/record materialization is limited to 64 MiB; each expanded streaming stage
to 500 MiB. These limits do not describe total process memory. The PX1 processor
streams the selected CSV member through the 500 MiB stage limit.
The ZIP input, individual CSV records and rendered output each retain
the 64 MiB materialization limit. The processor parity
suite uses the actual Go `RunStream` implementation: build `tests/reference`
from the repository's Go module and set `INGESTER_PROCESSOR_ORACLE` to the binary
when running `cargo test --test processor_parity production_streaming_parity -- --ignored`.
Artifact children use the configured buildzone parent, fetched once per pass with
`rsync`. Supply credentials in `DRONEBL_RSYNC_PASSWORD` (or `RSYNC_PASSWORD`);
missing credentials produce an unavailable outcome. Runtime YAML credentials are ignored.

Run one sequential catalog pass with:

```sh
cargo run --locked -- catalog-pass --config ../configs/firehol --root <directory>
```

Each source reports applied, unchanged, unavailable, failed, or outside scope.
Rejected input and acquisition failures
allow unrelated sources to continue. Storage errors and uncertain publication
outcomes stop further mutations pending recovery. Any unavailable or failed input makes the command exit unsuccessfully,
while preserving successful updates and printing totals. Each download has its
own timeout; total pass duration scales with the number of configured sources.
A successful pass does not imply deployment approval.

Direct registry dependency pins were checked against crates.io latest stable
releases on 2026-12-22. The ingester and SDK both pin flate2 1.1.11.
Rebuild the matching SDK worker after changing the SDK manifest. The SDK
retains its Rust 1.74 minimum and its separate sha2 major version.

Malformed documents, archives and input-size violations detected before publication
are quarantined under `data/feeds/<name>/quarantine/<key>/`. Each unique body and
processor/policy combination retains its raw `body` and exact original intent in
`record.json`. Existing committed data and history stay unchanged. Repeated rejected
bodies do not create additional copies; changed bodies or processor arguments can
be attempted again. Recovery completes interrupted quarantine operations and
continues with other feeds. A rejected source still reports failure.

The daemon emits an `input_rejected` event with the feed name, including
when startup recovery finishes a rejection. Check the
saved reason in the quarantine directory. In particular, a recognizable HTML
page in place of XML, RSS or CSV cannot replace the last usable feed. A valid
empty document can still remove all members. Generic text and HTML extractors
can intentionally read web pages.

Quarantine does not automatically prune unique rejected evidence. Allow disk space
for it and retain the whole root for recovery. Raw-file I/O errors, checksum
mismatches, incomplete SDK cleanup and failures after publication remain fail-stop.

JSON documents may contain at most127 nested objects/arrays. Deeper documents
are quarantined with `JSON nesting exceeds 127 containers`; this deliberate
resource bound is stricter than Go's10000-level limit. Brackets in quoted strings
do not count. The rejection reason is retained as `reason.json` beside the
quarantined body and intent, and is shown again for an identical rejected input.

Regex matching deliberately uses Unicode 16 tables from the pinned Rust regex library, rather than Go Unicode 17. Newly assigned Unicode 17 characters can therefore match differently; Unicode 17-only property names are rejected as configuration errors. The translated regex syntax tree has a nesting limit of 250, so some deeply nested Go patterns are rejected. This bound includes syntax introduced by compatibility translation; it is not a count of input parentheses.

Artifact transfers require Linux with cgroup v2, systemd254+ and a reachable systemd
user manager for the account running the ingester. They run as transient user services
with a300-second process-tree deadline. Credentials come from
`DRONEBL_RSYNC_PASSWORD` (or `RSYNC_PASSWORD`) and are passed through private password
files. HTTP and static sources do not require systemd.

Run `recover` after an interrupted transfer. It revokes the launch permit and verifies
that the owned service and cgroup have stopped before cleaning its journaled staging.
Unknown staging or inaccessible/mismatched units are preserved and require inspection;
do not delete them while a writer may still exist. This recovery never targets feed
history or unrelated services.

The additional artifact lifecycle tests use private transient user units:
`cargo test --locked --offline supervised_ -- --ignored --test-threads=1` and
`cargo test --locked --offline transfer_rejects -- --ignored`.

## ASN and geolocation providers

Use the same `ingest-once`, `catalog-pass` and `recover` commands with a private
root. A source with `use: [asn]` or `use: [geoip]` supplies typed `provider_inputs`.
Each component declares its URL, format and address family. IPIP currently supplies
only IPv4. MaxMind URLs require `MAXMIND_LICENSE_KEY` in the environment. Keep
credentials out of catalog files and command arguments.

A refresh needs all configured components. One `data/providers/<name>/current.json`
selects the complete generation. The Rust `provider::open` helper reads this
selection once and opens the matching family files and embedded dictionaries.
Provider mappings do not enter threat sets. CAIDA uses the most specific prefix.
Sparse TAR entries are unsupported.

Inspect `data/providers/<name>/attempt.json` for the latest status and Unix time.
The selected generation, when present, includes IPv4 and IPv6 availability and
`age_seconds` measured at that attempt. For current age subtract its stamp from
the current Unix time. A failed refresh leaves the previous selection available.
A clock deferral requires time to advance beyond that stamp. Rejected provider
bodies retain evidence under the provider's `quarantine/` directory. Discovery
and download failures can occur before a body exists.

Allow 100 MiB and 300 seconds per component, 2 GiB decoded per import, 1 MiB per
text record, and up to 4 GiB of scratch outside SDK builds. Each family build
allows 1 GiB each for output and workspace. Generation storage is limited to
16 GiB per provider including reservations. Legacy generations and unique quarantine
evidence accumulate. A complete schema 2 replacement retires its own previous
schema 2 generation only after the new selection is durable. Monitor free space and preserve the whole root on failure.
Run `recover` after interruption. If recovery fails, preserve the journals,
inboxes and family files for inspection.


## Running the daemon in a private root

Build the matching worker as described above. Use an existing private directory
and a test catalog whose URLs and credentials you control. Starting the daemon
makes configured downloads immediately when they are due.

```sh
cargo run --locked --offline -- daemon --config <directory> --root <private-root> --status-bind 127.0.0.1:0
```

The bind option defaults to the address shown. Only loopback addresses are
accepted. Read `run/status.json` for the assigned address, then request
`GET /status` there. Both expose the same snapshot. Anyone able to reach
that loopback socket can see the feed names and scheduling information.
The independent API also accepts these read-only requests.

| GET path | Result |
| --- | --- |
| `/api/v1/status` or `/status` | Complete snapshot, including merge results |
| `/api/v1/feeds` | Global status and the feed map, without merges |
| `/api/v1/feeds/<name>` | Global status plus `name` and one `feed` row |

Read `phase` and check `updated_at` before using a row. A reachable API
can still serve an old file after an abrupt writer exit. During recovery
and on failure, `last_known_at` dates retained rows in Unix seconds.
A retained running row describes the previous observation. Only `active`
lists current jobs. Repeated failed starts preserve the original date.
A missing snapshot returns 503. Unknown or invalid feed names return 404.

For a failed attempt inspect `error.code` and, for HTTP errors,
`error.status`. For example, `unexpected_html` means a structured source
returned a web page. `missing_environment` means a required setting was
absent. A top-level `failure` identifies writer problems such as
`artifact_manager_unavailable`. Check the unit's runtime directory mount
and the user manager before retrying. Leave the transfer journal intact.

`timings` reports measured microseconds. `attempt_us` includes queueing
after admission. `acquisition_us`, `processing_us`, `batch_publish_us`
and `windows_us` appear only for measured stages. Each member of a batch
reports the same publication duration. Shared download jobs start together
and the first fetch includes the parent transfer. Provider jobs currently
report total attempt time only. Avoid adding overlapping measurements or
interpreting absent values as zero.

JSON events go to stderr. Logging is best effort, with a bounded queue and
a `dropped_logs` counter. Check the process exit status as well. A failure
before obtaining the lock cannot update the previous owner's status.

- Compare `updated_at` with wall time for heartbeat age. During active jobs
  it normally advances every second, otherwise every ten seconds.
  `progress_at` advances when the scheduler changes state. A growing
  `overdue_seconds` with an unchanged `progress_at` indicates delayed work.
  Use an independent process to detect a stale file or missing listener.
- Inspect `active` and `feeds` for pending work, attempts, successes,
  consecutive failures and next deadlines. Times are Unix seconds.
  A null deadline after a successful zero-frequency run means no periodic
  work. Artifact children share the parent's deadline. Merges are excluded.
- Changes to the catalog take effect on restart. The daemon requires explicit
  frequencies in minutes. Success uses the Go scheduling margin. Failures
  start at one sixteenth of the period rounded up to whole minutes, then
  double up to the configured period or 30 days. A failed static job retries
  after one minute. Clock deferral waits for a strictly newer second.
- Archived failures retry every seven days from the last attempt, indefinitely.
  Restarting preserves that deadline. Success, including an unchanged response,
  restores the usual schedule. Shared downloads switch to weekly retries only
  when every child is archived.
- SIGINT and SIGTERM stop admission and drain the current group, including
  its storage work. A running transfer can take its full timeout. An uncertain
  storage operation stops dispatch. Preserve the root and inspect the failed
  operation before restarting. Recovery precedes new requests.

A group can download up to four ordinary feeds concurrently. Each completed
download can be applied while peers are waiting. Providers and artifact
families run separately. A slow group can delay the next group. Schedules
live in `schedule.json` under each feed, provider or shared artifact parent. Leave these records, the request bindings in
`spool/validators/` and unfinished artifact fan-out markers intact.

Only a matching applied request may authorize an HTTP 304. Custom conditional
headers are ignored. Redirect targets get an unconditional request. A fresh
body requires HTTP 200. Unchanged bytes can refresh the validator without
adding a history row. Providers check every component, verify retained bytes
before reuse and publish all supplied families together. The selected
generation contains component downloads, receipts and processed family files.
Provider statistics in `attempt.json` describe normalized ranges and freshness.
They are separate from ordinary first-seen membership and numeric history.

## Offline history import

Use a frozen private copy with original file modification times, including
`lib/<name>/latest`, `new/`, numeric CSVs, `data/<name>.source` and
`data/history/<name>/*.set` and the hidden `data/.cache.json` where available.
Run with the matching SDK worker. Keep the Go cache private. The importer
reads only the fields needed to identify active failures and their dates.
It seeds ordinary schedule records before completing the import. The first
check is due immediately unless an archived feed was checked less than
seven days ago. A missing cache produces a warning and
allows history-only copies to import. A malformed cache or a changed
digest prevents completion. Retry from a consistent copy in a fresh root.

```
update-ipsets-ingester import-history --config CONFIG --root NEW_ROOT --from PRIVATE_COPY
```

The destination must be absent and outside the copy. Leave
`IPRANGE_CREATOR_ONLY` unset so later updates can share the databases.
Never point a running service at either directory. The importer performs
no downloads or cleanup.
If interrupted, keep the incomplete directory isolated and retry with a fresh
destination. Normal startup refuses a root marked `import.incomplete`.
Rollback means continuing to use the unchanged original tree.

The importer streams raw copies and numeric history files. It processes
ledger rows in 256 KiB blocks that grow to accommodate longer rows.
It writes unchanged blocks directly and verifies each completed ledger
by reading it back.
The importer prepares up to four independent feed families at a time.
Each can use one helper to sync and verify completed ledgers and the raw
copy while the main worker builds that feed's databases. Both must finish
successfully before the importer syncs the feed directory.
A family with a parent or window latest file of at least 4 MiB runs on
one designated worker, largest family first. Smaller families can continue
in parallel. This reduces peak memory but can slow imports consisting
entirely of large families. File size is only a scheduling hint.
Each parent finishes before its time windows. The importer merges large
sorted cohorts directly, pairs medium cohorts in batches of up to
eight and sorts small groups in chunks. It preserves
the earliest date and counts each overlapping address once. A failed
family leaves the entire root incomplete.

Completed audits use temporary disk space under the destination spool.
Allow space for a second copy of the report while writing import.json.
The importer releases the temporary copy before building the central index.
Up to four workers recheck the original files after that build.

The importer writes each database directly into the private directory,
syncs each file when finished and builds the central index once. It checks
the stored data and source hashes, syncs the directories and publishes the
whole import by renaming the marker to `import.complete`. If the final sync
or lock release fails, keep the root isolated even if the marker is visible.

Allow one open input file per feed during central index construction.
Routine updates add or remove only changed ranges and commit the feed
identity with them.
Release builds of the ingester use thin link-time optimization.

On a glibc host where the allocator retains large temporary buffers, the
following optional invocation reduced peak resident memory on the full
private fixture. Apply these settings only to this command. They do not
set a memory limit. The final index build keeps its inputs and output mapped.
On Linux it asks the kernel to release resident pages during the merge
and checksum pass. It periodically repeats the request for earlier pages
that dictionary lookups can bring back into memory. This can add CPU time.
The filesystem cache can still retain those pages.

```sh
MALLOC_MMAP_THRESHOLD_=131072 MALLOC_TRIM_THRESHOLD_=131072 \
  update-ipsets-ingester import-history --config CONFIG --root NEW_ROOT --from PRIVATE_COPY
```

Review private `import.json` before using the result. For each configured
ordinary IPv4 feed, merge or window, compare `raw` cohort totals by timestamp
with `index` and check `index_matches`. A missing index is null. The importer
keeps the earliest overlapping date, records estimates separately and uses
the latest observation when no continuous snapshot evidence exists.
`resolved` counts unique current addresses. Ledger entries give the data row
count, non-increasing timestamp count and output SHA-256. Source hashes are
relative to the private copy. Rows retain their order and duplicates.
When the latest file has timestamp zero, use the newest nonempty cohort
date only if the cohort index matches the files and their combined ranges
exactly match current membership. Emit a warning and record the date in
`observation_from_cohorts`. Preserve the source timestamps and ledger rows.

The confirmed DShield timestamp correction affects only the working copy.

Check missing raw bodies, skipped dates, newer or conflicting observations,
window differences and generated windows. A generated window can only cover
the available snapshots. A missing snapshot tree yields current membership
alone. Existing windows keep their saved membership. Numeric files without
a latest set remain available without inventing a current feed. Unconfigured
and typed provider inputs remain in the original archive. Import does not
transfer Go scheduler health or enable automatic scheduling. Keep the
originals and review archive status before any future cutover.

## Experimental merge composition

The Rust composition result lists included, subtracted and blocking inputs.
An enabled exclusion with usable data remains in `subtracted` when archived,
unmaintained or failing. Its entry in `warnings` names the feed, health
condition and use of the last committed list. Recovery clears the warning
on the next evaluation. A disabled or missing required exclusion blocks
publication. See `merges` in the daemon status snapshot.

The daemon evaluates dependencies on startup and after source rounds.
A changed dependency fingerprint triggers composition in dependency order,
including windows of other merges. Each merge uses the same history and
recovery protocol as a source. The hidden `anonymous` input uses available
IPv4 GeoIP anonymous-network ranges. If no provider is available, the
affected merge waits. The one-shot catalog pass remains source-only.

A disabled merge has no eligible additive inputs. A blocked merge lacks
a required input. In either case the previous result remains available.
A healthy exclusion clears an earlier warning on reevaluation without
forcing another history entry. Leave `spool/merges` intact during recovery.

## Central publication batches

Set `runtime.commit_batch_size` in runtime.yaml to a positive integer.
The default of 1 publishes each accepted independent feed immediately.
Larger values publish independent results together and flush incomplete
groups before dependent work or the end of the round. Existing readers
retain their snapshot. A new reader sees all completed batches and none
of the pending batch. The offline import still switches as a single unit.
The SDK reuses reader-safe pages in each write and trims the free tail
after durable publication. No separate maintenance commit is required.

The setting controls independent scheduled feeds. For example, with a
batch size of 5 and six accepted feeds, the first five share one central
publication. The remaining feed publishes when the group ends. Downloads
still run four at a time. Individual feed journals let recovery finish the
history files after central publication. Provider updates, grouped source
artifacts and derived results retain their own publication boundaries.

### Offline incremental replay

Use two frozen Go copies and a completed import from the older copy. Keep
the original import untouched. In a private directory set INGESTER_REPLAY
to its absolute path and INGESTER_PREVIOUS_GO to the older Go tree. Place
the refreshed Go tree under `go` and two independent writable copies of
the original import under `before` and `rust`. Never hard-link database
files. Readers use writable sidecars. Keep the matching SDK worker beside
the release build. Verify that source and merge definitions still agree.

Run these opt-in tests in order on Linux with private file permissions and
network access disabled. Build dependencies offline first. The replay writes
only to its private directory. Use fresh copies for each attempt.

```sh
umask 077
export INGESTER_REPLAY INGESTER_PREVIOUS_GO
unshare -Urn cargo test --release --locked --offline --lib fetch::tests::replay_changed_downloads -- --ignored --exact
unshare -Urn cargo test --release --locked --offline --lib store::import::comparison::verify_replay -- --ignored --exact
```

Check that each command ran exactly one test. Inspect `replay.jsonl` for
input coverage, `diagnostics` for processing issues, `merges.json` for
input selection and `comparison.jsonl` for address differences and dates.
A successful test verifies internal transitions. Review nonzero differences
against Go separately. A null ledger count means the earlier file is absent,
the later file is absent or the earlier bytes were not an exact prefix.
Multiple change rows imply missing intermediate observations. A zero count
does not establish that no requests occurred. The clock uses replay time
for acquisition and applies the stored latest timestamp when possible,
falling back to the raw file time and enforcing the normal timestamp rules.
Provider datasets and live HTTP behavior are outside this test.

A missing cache can change which inputs qualify for a merge. Check
differing inputs against the saved scheduler health before
attributing differences to the range calculations. Copies taken while Go
runs can contain raw files newer than their corresponding processed files.
Repeat such comparisons with a paired sample and preserve the original result.

### Bounded live download validation

The ignored `daemon::live::scheduled_round` test makes real upstream requests.
Use it only with explicit approval. Set `INGESTER_LIVE` to an absolute private
directory with a frozen catalog under `config` and an independent writable
copy of a completed import under `rust`. Keep the matching worker available.
Set `INGESTER_ROUND=initial` for one pass over due non-provider jobs. This
includes ordinary downloads, static entries and configured artifact families.
The test records the final snapshot in `initial.json`, reopens the database
and checks that the scheduler restores the recorded attempts and deadlines.
Keep output private and inspect individual outcomes even if the test passes.

Run the ignored `live_final_set_parity` integration test in
`tests/processor_parity.rs` with the same directory and the Go reference
executable in `INGESTER_PROCESSOR_ORACLE` before another round. It checks
the cached bytes against each successful receipt, then gives those bytes
to Go and compares normalized ranges with the published Rust set.

Once jobs become due, `INGESTER_ROUND=followup` selects at most twelve
ordinary jobs including at most one failed retry. It never advances the
clock. Pass `--ignored --exact --nocapture` with the full test name and
check that one test ran. HTTP status and acquisition diagnostics appear in
the private test log. A full HTTP 200 can still be an unchanged result.

## Published feed snapshots and separate services

Run the same executable in two systemd units. The ingester command is
`daemon --config <catalog> --root <root> --status-bind off`. The API command is
`api --root <root> --bind 127.0.0.1:18889`. Only the writer acquires
`run/ingester.lock` or recovers pending work. The API serves the most recent
`run/status.json` at `GET /status` and returns 503 before the first snapshot.
Check `updated_at` and the writer unit independently. A stopped writer can
leave a readable snapshot. With the embedded listener off, the writer omits
`address`. Standalone CLI use still supports the embedded loopback listener.

Use `FeedSnapshot::open` for coordinated file reads. Under `data/feeds/<name>/`,
`metadata.json` selects `current.ipv4.v4` and `raw` when `alternate` is false,
or `alternate.ipv4.v4` and `raw.alternate` otherwise. Only read raw when
`raw_available` is true. Keep raw and metadata private. The reader opens the
selected files, limits CSV reads to `ledger_bytes` and rechecks the descriptor.
It retries if publication raced those opens. A directory with only scheduling
or historical files has no published snapshot. An incomplete import is refused.

The writer prepares the inactive files, syncs them and the ledger updates,
then atomically renames the descriptor. Cleanup retires the previous names.
Open file handles remain readable through later updates. Each live SDK
database (first seen, recent removals and central membership) has its own
snapshot boundary. Cross-database joins need matching identities. Provider
generations retain their existing manifest protocol.

Import into a new private root from a frozen lab copy. Preserve the source
and the entire previous tree. Verify the import report, normalized histories,
cohorts, membership and recovery before activating readers. Never run a
mirror refresh against the active root or reuse an older layout in place.

The unit templates in `systemd/` expect the release binary installed as
`bin/update-ipsets`, its sibling `bin/iprange-v4-worker`, a root-owned
`etc/config/` and a private root-readable `etc/ingester.env`. Set
`XDG_RUNTIME_DIR=/run/user/<uid>` and
`DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/<uid>/bus` in that file
using the actual service account's numeric UID. Ensure its user manager
starts at boot and is reachable before testing artifact transfers. Provide
only the required catalog variables to the ingester. Never give the API
the environment file. Both units require a completed import and run
independently. The API has a read-only filesystem view of the installation.
Keep the root and executable directories owned by the installer and grant
the writer access to `data/`, `run/`, `spool/` and `tmp/` only.

Render the ingester unit with
`sed "s/SERVICE_UID/$(id -u update-ipsets)/g" systemd/update-ipsets-ingester.service`
after verifying the account exists. Check the rendered unit before installation.
The writer needs its user manager for shared transfers and recovery.
Keep `ProtectHome=tmpfs` and the read-only bind of that account's runtime
directory together. A host-side manager query alone cannot verify access
inside the unit. The API needs neither the runtime mount nor the environment.

## Monitoring feed updates

Scrape `GET /metrics` from the existing loopback API. The writer includes
cumulative measurements in its atomic status file. Restarting the writer
resets counters. Restarting the API preserves them. Before the first
instrumented snapshot or during an overlapping scrape, expect HTTP 503.
The reader may outlive the writer. Compare `time()` with
`update_ipsets_heartbeat_timestamp_seconds` and check the service state
before interpreting a quiet interval.

| Question | Prometheus series |
| --- | --- |
| Is the writer progressing? | `update_ipsets_running`, `update_ipsets_active_feeds`, `update_ipsets_progress_timestamp_seconds`, `update_ipsets_overdue_seconds` |
| How long do API requests take? | `http_server_request_duration_seconds{http_route,http_request_method,http_response_status_code}` histogram |
| Which results are increasing? | `update_ipsets_feed_attempts_total{outcome}` |
| How much ordinary source data arrived? | `update_ipsets_source_http_body_bytes_total`, `update_ipsets_source_http_responses_total{status}` |
| Which stages take time? | `update_ipsets_duration_seconds{stage}` histogram |
| Are batches effective? | Divide the increase in `update_ipsets_batch_published_feeds_total` by the increase in `update_ipsets_duration_seconds_count{stage="publication"}` |
| Are exports falling behind? | `update_ipsets_export_failures_total{signal}`, `update_ipsets_export_dropped_total{signal}`, `update_ipsets_export_pending_logs`, `update_ipsets_export_pending_traces` |

Count each settled child result, including settlements completed in recovery.
An attempt covers one scheduled job. A shared family has one attempt and
one parent span. Stage times cover measured operations only. Processing
and acquisition can overlap across feeds. The first shared fetch includes
the parent download. Publication counts successful ordinary batches once,
even when several rows share a duration. Provider jobs currently expose
total time only. HTTP counters cover final responses of ordinary scheduled
sources and decoded body bytes read for successful HTTP responses.
They exclude static inputs, provider components, shared transfers,
redirect hops, headers and compressed wire overhead. Look up individual
feed diagnoses via `/api/v1/feeds/<name>`.

### OpenTelemetry export

The writer starts no export workers by default. To send logs and traces
to an approved local gRPC collector, configure the writer environment.

```text
UPDATE_IPSETS_OTEL=1
UPDATE_IPSETS_OTEL_PROTOCOL=grpc
OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4317
```

Keep Prometheus as the single metrics input unless the collector needs
OTLP metrics. Opt in with `UPDATE_IPSETS_OTEL_METRICS=1` alongside the
above settings or supply `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`. Use
`UPDATE_IPSETS_OTEL_METRIC_INTERVAL` or `OTEL_METRIC_EXPORT_INTERVAL`
(default 10000 milliseconds, also accepts 10s). Both outputs use the
same cumulative writer measurements. API request timings are available
only through Prometheus and reset when the API restarts. Feed lookups share
the route label `/api/v1/feeds/{name}`. Set `UPDATE_IPSETS_OTEL=0` to disable all
remote delivery, or set a signal's `OTEL_LOGS_EXPORTER`,
`OTEL_TRACES_EXPORTER` or `OTEL_METRICS_EXPORTER` to `none`.

The generic OTLP protocol defaults to `http/protobuf`. Use a base URL
for `OTEL_EXPORTER_OTLP_ENDPOINT` or full per-signal endpoints such as
`OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`. The project protocol setting takes
precedence over signal and generic OTLP settings. Supported OTLP settings
include timeout in milliseconds, comma-separated headers, gzip, PEM CA
and paired client certificate and key paths. Use only approved public
resource labels in `OTEL_RESOURCE_ATTRIBUTES` and `OTEL_SERVICE_NAME`.
These operator-supplied values are forwarded. Never put credentials there.

Logs and traces use separate queues of 256 records and independent workers.
They include feed names, fixed result categories, measured microseconds
and known HTTP error status. A full queue discards the new event. Failed
deliveries are counted without retry. A stopped writer can report pending
events when the 100 ms drain budget expires. Use the existing durable
feed files for recovery. Telemetry delivery never controls publication.
