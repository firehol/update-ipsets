# Experimental v4 ingester

This experimental command supports catalog checking, one-feed ingestion,
and crash recovery into a new private root. M1 supports IPv4 sources using
`remove_comments`, `dshield_format`, or no processor, with whole-day windows.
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

The supplied directory must contain `sources/` and `merges/`. YAML files
are read recursively, in sorted path order; later files replace entire
same-named entries within each catalog. Unknown fields are ignored.
Runtime configuration is not read. Errors report a file and failure class
without echoing YAML values. Feed and merge-input names use the SDK rules.

A successful check validates the retained fields and names. It does not
check URL reachability, processor availability, merge dependency existence
or cycles, or whether M1 can ingest a particular source. Static and provider
entries remain valid catalog entries even when they are outside M1.

Both top-level sections are read from every selected YAML file, regardless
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
