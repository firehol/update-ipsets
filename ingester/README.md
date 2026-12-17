# Experimental v4 ingester

This experimental command supports catalog checking, one-feed ingestion,
a catalog pass, scheduled ingestion and crash recovery into a new private root. It supports IPv4 sources using
processor pipelines and whole-day history windows. ASN and geolocation
providers have a separate IPv4 and IPv6 import path.
Legacy history import and service deployment remain outside this milestone.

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
Runtime configuration is not read. Errors report a file and failure class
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

State lives under `state/feeds/<name>/` and `state/central/`. All IP data uses
SDK v4 databases; CSV files contain numeric history, change and retention
rows. `spool/inbox/` holds accepted bodies until application completes, and
`spool/cache/` retains the latest accepted raw body. Keep the whole root when
recovering; do not edit journals or databases by hand. There is no public
serving integration or migration/import command.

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
to 500 MiB. These limits do not describe total process memory. The processor parity
suite uses the actual Go `RunStream` implementation: build `tests/reference`
from the repository's Go module and set `INGESTER_PROCESSOR_ORACLE` to the binary
when running `cargo test --test processor_parity production_streaming_parity -- --ignored`.
Artifact children use the configured buildzone parent, fetched once per pass with
`rsync`. Supply credentials in `DRONEBL_RSYNC_PASSWORD` (or `RSYNC_PASSWORD`);
missing credentials produce an unavailable outcome. The ingester does not load
production runtime configuration or credentials.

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
releases on 2026-12-15. The ingester and SDK both pin flate2 1.1.11.
Rebuild the matching SDK worker after changing the SDK manifest. The SDK
retains its Rust 1.74 minimum and its separate sha2 major version.

Malformed documents, archives and input-size violations detected before publication
are quarantined under `state/feeds/<name>/quarantine/<key>/`. Each unique body and
processor/policy combination retains its raw `body` and exact original intent in
`record.json`. Existing committed data and history stay unchanged. Repeated rejected
bodies do not create additional copies; changed bodies or processor arguments can
be attempted again. Recovery completes interrupted quarantine operations and
continues with other feeds. A rejected source still reports failure.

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

A refresh needs all configured components. One `state/providers/<name>/current.json`
selects the complete generation. The Rust `provider::open` helper reads this
selection once and opens the matching family files and embedded dictionaries.
Provider mappings do not enter threat sets. CAIDA uses the most specific prefix.
Sparse TAR entries are unsupported.

Inspect `state/providers/<name>/attempt.json` for the latest status and Unix time.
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
- SIGINT and SIGTERM stop admission and drain the current group, including
  its storage work. A running transfer can take its full timeout. An uncertain
  storage operation stops dispatch. Preserve the root and inspect the failed
  operation before restarting. Recovery precedes new requests.

A group can download up to four ordinary feeds concurrently. Each completed
download can be applied while peers are waiting. Providers and artifact
families run separately. A slow group can delay the next group. Schedules
live under `state/schedule/`. Leave these records, the request bindings in
`spool/validators/` and unfinished artifact fan-out markers intact.

Only a matching applied request may authorize an HTTP 304. Custom conditional
headers are ignored. Redirect targets get an unconditional request. A fresh
body requires HTTP 200. Unchanged bytes can refresh the validator without
adding a history row. Providers check every component, verify retained bytes
before reuse and publish all supplied families together. The selected
generation contains component downloads, receipts and processed family files.
Provider statistics in `attempt.json` describe normalized ranges and freshness.
They are separate from ordinary first-seen membership and numeric history.
