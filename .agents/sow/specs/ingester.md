# Rust v4 ingester

## Implemented: catalog checking

The experimental binary is `ingester/`, separate from the Go daemon.
`update-ipsets-ingester check-catalog --config <directory>` reads only
`sources/` and `merges/` beneath the supplied root. Both directories are
required. Hidden entries are skipped; regular `.yaml` and `.yml` files are
visited recursively, with case-insensitive extensions. YAML symlink files
are rejected; symlink directories are not traversed.

Files are sorted lexically. Within each catalog, later entries replace
whole records with the same name. Source and merge namespaces remain
separate. Unknown YAML fields are ignored. Names and merge input names
must satisfy `iprange_livedb::FeedName`.

Source fields retained: optional URL, optional frequency in minutes,
history windows in minutes, ordered processor steps, and optional IP family.
Missing frequency remains unspecified; zero means run once. The checker
performs no scheduling. Merge fields retain frequency, history, family,
and separate additive `sources` and subtractive `exclude` lists.
Processor steps accept a name or a single-key mapping with scalar argument
(`value`) or named scalar arguments, retained as strings.

Success reports source and merge counts with status 0. Catalog failures
return 1; invalid command usage returns 2. `--help` returns 0.
Diagnostics include file paths and failure classes, not YAML values.
Output write failures are ignored and never panic. No downloads, DNS,
runtime-config reads, state writes, or history changes occur.

The checker does not validate reachability, processor support, dependency
existence/cycles, or M1 eligibility. It accepts provider and static entries
without inventing download defaults.

## Runtime scope

SOW-0128 owns the experimental M1 implementation. Existing history remains
untouched; all runtime writes target an explicitly supplied new ingester root.
SDK temporary v4 files are built beside their state destinations and published
through SDK APIs. The Go daemon remains unchanged.

Both top-level catalog sections are read from every selected YAML file.
Processor numeric and boolean spelling is preserved, including aliases.

## Implemented: fetch and inbox primitives

`layout::Root::open` takes exclusive process ownership of an existing,
ingester-owned root via `run/ingester.lock`. It creates and syncs only its
run/spool directories. Existing staging and inbox contents are never cleared
by initialization. The root and its ancestors must be trusted; this is not
an adversarial filesystem sandbox. Directory sync is required; unsupported
filesystems/platforms return an I/O error rather than claiming durability.

`fetch::Fetcher` downloads one HTTP(S) feed while retaining root ownership:

- GET, at most ten redirects, 300-second HTTP deadline, and 104857600-byte
  decoded-body limit. Rustls checks server certificates using its root bundle.
  Gzip content decoding matches the existing HTTP pipeline. Body and hash
  processing are streamed; no full-body memory buffer is allocated.
- Prior upstream Last-Modified is the conditional HTTP validator. It is
  independent of the clamped ingestion stamp. 304 requires a prior receipt;
  other non-2xx statuses fail. Equal SHA-256 bodies return unchanged.
- Missing/invalid Last-Modified uses fetch-start time. Changed bodies get a
  stamp clamped above the previous stamp and at/below the clock sampled
  after downloading. If no valid stamp exists, return ClockDeferred without
  publishing. Unrepresentable SDK timestamps or HTTP dates return an error.
- A new `spool/fetch/<feed>/` holds `body` and `receipt.json` with hash,
  stamp, fetched_at and optional upstream last_modified. The receipt carries
  no URL or credentials. Files and directory are synced before renaming the
  whole directory into the unoccupied `spool/inbox/<feed>/`; affected parents
  are synced afterward.
- Existing inbox or abandoned staging blocks that feed and is preserved.
  Ordinary failures clean only files created by that invocation. A failure
  after rename returns PublicationUncertain and leaves the complete inbox
  available for recovery; callers must not treat it as a fresh download failure.

The runtime loads the previous receipt from `feed.json`. `ingest-once`
recovers accepted work before downloading; `recover` performs replay without
new downloads. Clock deferral returns status 1 with the retry timestamp.

## Parsing and storage

M1 accepts IPv4 and the `remove_comments` / `dshield_format` streaming
processors. Physical records over 1023 bytes are drained and skipped before
NUL/comment processing. Shared C-compatible grammar supplies numeric parsing;
invalid lines are skipped, with ten detailed diagnostics per update. DNS uses
five workers and drains batches of 256 requests; libc resolution has no hard
cancellation deadline. Native IPv6 is dropped and counted, mapped IPv4 retained.

Each feed has immutable `current.ipv4.v4`, live `first_seen.ipv4.v4`, numeric
history/changesets/retention CSVs, and `feed.json`. Parents with whole-day
windows also retain `recent_removed.ipv4.v4`, trimmed to the largest window.
A window is the current parent plus removals strictly newer than its cutoff,
measured from the parent's accepted stamp. Derived feeds have ordinary feed
state and first-seen history. Catalog source/merge identities cannot collide
with generated window names; ordinary application cannot replace derived state.
The central membership database is `state/central/ipv4.v4`.

Per-feed `apply/` holds an immutable intent, parsing counts, a v4 removal
report, and exact numeric append batches. Removal data and append offsets are
durable before committing first-seen changes. Replay verifies batch hashes and
existing suffixes, resumes partial appends, and never duplicates completed rows.
Matching SDK metadata is recommitted to establish confirmed durability before
skipping already-applied mutations. Creation records distinguish interrupted
initial creation from a missing established database, which fails closed.
Accepted bodies are cached only after state application and removed from the
inbox after a durable completion marker. Interrupted cleanup is repeatable.

SDK operations have 64 MiB heap budgets, 262144-page output/private/growth
limits, and four open files. Clean writer completion reclaims up to 256 retired
transactions / 262144 pages, checks commit durability, then closes. Recovery
and all application run under the retained root lock. These are starting
resource bounds, not production throughput guarantees.

Reclamation does not imply file-size stability: the SDK allocator may append
reserve replacement pages even when data pages are reused. M1 records measured
growth; it does not change the SDK allocator policy.
