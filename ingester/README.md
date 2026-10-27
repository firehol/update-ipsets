# Experimental v4 ingester

This experimental command supports catalog checking, one-feed ingestion,
and crash recovery into a new private root. It supports IPv4 sources using
processor pipelines and whole-day history windows.
It does not run a scheduler, import legacy history, or deploy a service.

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
or cycles, or whether M1 can ingest a particular source. Provider entries remain valid catalog entries while their mapping imports are
outside this milestone.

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
Provider mapping inputs remain outside M2. Rejected input and acquisition failures
allow unrelated sources to continue. Storage errors and uncertain publication
outcomes stop further mutations pending recovery. Any unavailable or failed input makes the command exit unsuccessfully,
while preserving successful updates and printing totals. Each download has its
own timeout; total pass duration scales with the number of configured sources.
Full M2 acceptance and live-catalog validation remain in progress.

Direct registry dependency pins were checked against crates.io latest stable
releases on 2026-10-26. The SDK keeps its separate Rust 1.74 compatibility contract;
its older sha2 major can coexist with the ingester's current sha2 release.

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
