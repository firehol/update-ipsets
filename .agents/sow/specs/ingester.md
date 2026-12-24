# Rust v4 ingester

## Implemented: catalog checking

The experimental binary is `ingester/`, separate from the Go daemon.
`update-ipsets-ingester check-catalog --config <directory>` reads
`sources/`, `merges/` and optional `artifacts/` beneath the supplied root.
The first two directories are required. Hidden entries are skipped; regular `.yaml` and `.yml` files are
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

All three top-level catalog sections are read from every selected YAML file.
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
  independent of the clamped ingestion stamp. 304 requires a matching conditional GET.
  A fresh body requires HTTP 200. Hash reuse requires a matching request identity.
  Legacy policy 0 without a binding first requires a full download. An exact
  hash match preserves M1 membership and establishes the new binding.
- Missing/invalid Last-Modified uses fetch-start time. Changed bodies get a
  stamp clamped above the previous stamp and at/below the clock sampled
  after downloading. If no valid stamp exists, return ClockDeferred without
  publishing. Unrepresentable SDK timestamps or HTTP dates return an error.
- A new `spool/fetch/<feed>/` holds `body` and `receipt.json` with hash,
  stamp, fetched_at, optional upstream last_modified and the ordinary processing
  policy for replay. The receipt carries
  no URL or credentials. Files and directory are synced before renaming the
  whole directory into the unoccupied `spool/inbox/<feed>/`; affected parents
  are synced afterward.
- Existing inbox or abandoned staging blocks that feed and is preserved.
  Ordinary failures clean only files created by that invocation. A failure
  after rename returns PublicationUncertain and leaves the complete inbox
  available for recovery; callers must not treat it as a fresh download failure.

The runtime loads the previous receipt from `metadata.json`. `ingest-once`
recovers accepted work before downloading; `recover` performs replay without
new downloads. Clock deferral returns status 1 with the retry timestamp.

## Parsing and storage

M1 accepts IPv4 and the `remove_comments` / `dshield_format` streaming
processors. Physical records over 1023 bytes are drained and skipped before
NUL/comment processing. Shared C-compatible grammar supplies numeric parsing;
invalid lines are skipped, with ten detailed diagnostics per update. DNS uses
five workers and drains batches of 256 requests; libc resolution has no hard
cancellation deadline. Native IPv6 is dropped and counted, mapped IPv4 retained.

Each published feed has an immutable membership file, live `first_seen.ipv4.v4`, numeric
history/changesets/retention CSVs, and `metadata.json`. Parents with whole-day
windows also retain `recent_removed.ipv4.v4`, trimmed to the largest window.
A window is the current parent plus removals strictly newer than its cutoff,
measured from the parent's accepted stamp. Derived feeds have ordinary feed
state and first-seen history. Catalog source/merge identities cannot collide
with generated window names; ordinary application cannot replace derived state.
The central membership database is `data/central/ipv4.v4`.
Offline import publishes one union of the verified current sets, preserving
feed names including empty sets. It opens one immutable reader per imported
feed during this step, then closes the inputs and initializes the live database.
Verify feed names and identity metadata before marking the import complete.

When the latest file has timestamp zero, use the newest nonempty cohort
date only if the cohort index matches the files and their combined ranges
exactly match current membership. Emit a warning and record the date in
`observation_from_cohorts`. Preserve the source timestamps and ledger rows.

During updates, compare the central identity to the previous feed state.
A matching target identity permits replay. Otherwise apply journaled removals
and ranges first seen at the new observation stamp in a single membership
transaction with the new identity. Check changed address counts against the
journal. Unchanged membership needs only an identity update. Never reconstruct
the whole central range tree for an individual feed.

Per-feed `apply/` holds an immutable intent, parsing counts, a v4 removal
report, and exact numeric append batches. Removal data and append offsets are
durable before committing first-seen changes. Replay verifies batch hashes and
existing suffixes, resumes partial appends, and never duplicates completed rows.
Matching SDK metadata is recommitted to establish confirmed durability before
skipping already-applied mutations. Creation records distinguish interrupted
initial creation from a missing established database, which fails closed.
Accepted bodies are selected with the feed descriptor and removed from the
inbox after a durable completion marker. Interrupted cleanup is repeatable.

SDK operations have 64 MiB heap budgets, 262144-page output/private/growth
limits, and four open files. The SDK recycles pages during writes. Check commit durability
and close explicitly under the root lock.

## M2 normalized output policy and recovery identity

New accepted source and window publications use policy version 1. After SDK
normalization, omit exactly the singleton range `[0,0]` and the whole IPv4
range `[0,4294967295]`. Keep broader prefixes containing zero. This includes
rejecting a whole space formed by the union of smaller input ranges.
`FeedState.filtered.zero` and `filtered.full_space` count omitted normalized
ranges separately from parser errors. Persist counters before publication;
recovery reuses them if current already carries the accepted identity.

An absent policy version is the M1 version 0. Recovery finishes an old accepted
intent using its original policy; unchanged M1 bodies are not retroactively
rewritten or given invented timestamps. Old feed states default missing filter
counts to zero. New intents serialize complete ordered processor names and
argument maps. Legacy name-only intents decode to empty argument maps.

Under the root lock, recovery resolves destination publication reservations
before removing abandoned private outputs through SDK identity-checked
maintenance APIs. Filename patterns alone are not cleanup authority.

## M2 processors and catalog pass

The catalog also retains `static`, `use`, `format`, ordinary-feed `attributes`
and optional `artifacts/` definitions. Static entries cannot coexist with a
URL; entries must be nonempty, trimmed and contain no CR, LF or NUL. Provider
mapping inputs are identified by exact `asn`/`geoip` roles, not feed names.
Their imports remain outside M2 under SOW-0130.

New updates compose processor readers before address parsing. Streaming stages
have a 500 MiB output limit; materialized input/output and individual records
have a 64 MiB byte ceiling. These are serialized-buffer bounds, not a claim of
64 MiB total process RSS. Document decoding and concurrent DNS carry additional
working memory. The PX1 processor
streams the selected CSV member through the 500 MiB stage limit.
The ZIP input, individual CSV records and rendered output each retain
the 64 MiB materialization limit. M1 intents retain their original processing-before/after-limit
order through the legacy recovery route. No alternate IP normalization is used.

All77 Go processor aliases have implementations, with an opt-in comparison test
against the production `processor.RunStream` path. The test helper is
`ingester/tests/reference`; `INGESTER_PROCESSOR_ORACLE` selects its built binary.
Fixtures cover line filters, gzip/ZIP, CSV quoting, JSON paths, XML/HTML and
hostname stages. The test is not proof of equivalence for every malformed input.
Explicit hostname processors preserve record order, batch256 records, and honor
the configured worker count (default10, maximum100); resolver calls have no hard
cancellation deadline.

Static source bytes are LF-joined with a final LF. They enter the same bounded,
hashed, timestamp-checked and fsynced inbox path as HTTP responses. Ordinary
HTTP downloader options come from `attributes`; the supported curl-like subset
uses the existing Go tokenization/precedence rules without invoking a shell.
URL environment substitution does not expand variables in option strings.
`no_if_modified_since` is enabled by any nonempty configured string, including
`false`, matching the reference. Basic authentication overrides an explicit
Authorization header. Error messages do not include URLs, header values or bodies.

Artifact child acquisition and catalog-pass reporting are implemented below.
SOW-0129 records validation coverage and exceptions. Deployment requires separate approval.

### Artifact child acquisition

The experimental ingester supports configured `dronebl_buildzone` artifact parents.
A pass fetches each required parent once and retains failures as failures for that pass;
old parent bytes are not substituted after an unsuccessful fetch. Credentials come
only from the process environment (`DRONEBL_RSYNC_PASSWORD`, then `RSYNC_PASSWORD`).
Artifact transfer requires Linux, cgroup v2, systemd254+ and access to the invoking
user's systemd manager. Rsync runs in an owned transient service with a300-second
whole-cgroup runtime deadline (`ExitType=cgroup`, `KillMode=control-group`, immediate
SIGKILL) and a catalog size bound (256 MiB default). Credentials are placed in a0600
password file inside0700 staging; they are not passed as argv or service environment.

A durable per-parent transfer journal records a random never-reused stage/unit identity
before launch. A manager-evaluated path condition requires a durable launch permit.
Recovery revokes/fsyncs that permit before querying systemd, verifies the exact owned
transient unit, stops it, and proves the cgroup absent or unpopulated before removing
owned staging. Delayed registration cannot execute after permit revocation. Recovery
runs before ordinary inbox/state mutation. Unknown staging, ownership mismatches and
manager/cgroup observation errors preserve evidence and stop further mutation.

Successful transfer also quiesces the service before regular-file/size validation,
fsync and parent-body replacement. Known external transfer failures and invalid output
are unavailable only after safe cleanup; local I/O and ambiguous transfer/SDK failures
are fatal, including when cached across sibling children. No old parent body is reused
after a failed attempt.

Buildzone records are bounded by the reference 2 MiB scanner limit. Global entries
and selected parts are normalized by the SDK; their exclusions are subtracted by
SDK membership algebra. Intermediate sets retain singleton zero and full space.
The final child streams through the existing accepted-body limit and durable inbox,
then normal application applies policy20A. Work databases are reusable derived state
under `data/artifacts/<parent>/work`, with SDK publication recovery before reuse.

`catalog-pass` traverses each configured source sequentially under the retained root
lock, following recovery. It reports one outcome per source and aggregate totals.
Provider sources dispatch through the mapping importer. Missing credentials, unavailable bodies
and clock deferrals are unavailable, never successes. Storage failures and uncertain or post-publication failures halt further mutations,
accounting remaining in-scope sources as unavailable until recovery. Typed pre-publication
input failures with confirmed SDK cleanup are isolated per feed instead. Any failed or unavailable source makes the command return failure, without
rolling back earlier successful updates. The command does not ingest merges or
implement periodic scheduling.

### Rejected input and recovery (31A)

Only typed deterministic input failures can enter quarantine. Raw-reader errors
remain fatal through nested decoding stages. SDK normalization must report a
preparation failure with clean cleanup, with a typed rejection captured by the
source adapter; strings and generic I/O error kinds are not proof of bad input.

A durable rejection marker retains the exact intent. The raw body and original
intent are durably archived before active inbox/application cleanup. Recovery
resumes marker-led cleanup idempotently and leaves committed current sets, live
history, central membership and CSV ledgers unchanged. Publication uncertainty,
checksum/identity mismatch or unexpected application residue stops recovery.

Quarantine keys cover feed identity, body hash, processor arguments and policy
version. Identical rejected input under the same processor/policy is deduplicated;
changed bodies or processor configuration remain eligible. Unique evidence is
retained without automatic pruning. Normal catalog-pass reporting counts isolated
rejections as failed while continuing unrelated sources.

JSON extraction has an explicit127-container nesting maximum (decision32A).
Deeper input is rejected with a depth-limit diagnostic even if valid under Go's
10000-level limit. Brackets inside strings do not count. Unicode repair follows
Go's replacement behavior for invalid UTF8 and unpaired surrogate escapes.
Blueliv fields retain Go's case-insensitive and duplicate-field/array semantics.
Regex/XML capture matching uses replacement runes while returning original bytes;
ordered offset translation caches validated UTF8 runs to avoid quadratic work.

Quarantine also retains a sanitized `reason.json`, so repeated rejected input
reports the original reason. Earlier quarantines lacking this optional file remain
readable with a generic rejection reason. Pre-marker reason staging is owned by
both successful and rejected application cleanup.

Regex matching deliberately uses Unicode 16 tables from the pinned Rust regex library, rather than Go Unicode 17. Newly assigned Unicode 17 characters can therefore match differently; Unicode 17-only property names are rejected as configuration errors. The translated regex syntax tree has a nesting limit of 250, so some deeply nested Go patterns are rejected. This bound includes syntax introduced by compatibility translation; it is not a count of input parentheses.


## Provider imports — approved contract (SOW-0130)

Provider inputs retain independent ASN/organization or geographic membership meaning;
they never enter threat membership. Optional `provider_inputs` entries select explicit
`family: ipv4|ipv6|both`, HTTP `url`, and typed `format`, retaining legacy catalog URLs.
A generation pairs family files and embedded dictionaries; one atomic manifest selects
it. Prior selected data remains usable after failed refresh, with explicit attempt and
age information. Family not supplied is distinct from supplied-empty or failed input.
Approved resource ceilings and lifecycle gates are recorded in SOW-0130.

The ingester library denies unsafe code by default. Decision43A permits one private
MMDB owner module to call the dependency's mapped constructor. It creates its own file,
closes writable handles before mapping, scopes every borrowed record to the reader,
and drops the mapping before cleanup. Other processes must not alter ingester-private
work files. Main remains `forbid(unsafe_code)`. Local mapping/I/O failures are operational
errors requiring recovery, not invalid-input quarantine. SOW-0130 records the validation limits.

Sparse TAR members are explicitly unsupported by provider imports and reject the
attempt without replacing current data. This user-approved exception covers old
GNU sparse entries and GNU sparse PAX metadata. Ordinary TAR, GNU long names and
PAX path/size overrides remain supported within the header and decoded-byte limits.

The catalog selects up to two non-overlapping family components. Legacy typed
URLs default to IPv4. Numeric IP2Location components require an explicit single
family. CAIDA uses the longest covering prefix with the first equal prefix winning.
Provider metadata stores a sorted dictionary shared by both family files. ASN
direct values index exact ASN/organization pairs. Geographic membership feed names
encode dictionary indices and allow overlapping labels. The ordinary feed policy
that removes zero and full-space coverage does not apply here.

Under data/providers/<name>/, current.json selects one immutable generation
and attempt.json reports the latest attempt and selected age at that time.
Component changes and acquisition settings participate in generation identity.
Replay validates the accepted receipts, both supplied destinations and the
selection before inbox cleanup. Failed input cannot replace the last complete
selection. Rejected evidence and legacy generations have no automatic pruning.
Reserve candidate and serial build workspace capacity against the 16 GiB provider
generation ceiling. Unknown residue or unresolved SDK publication stops mutation.

## M3 daemon contract

The daemon owns the root lock from recovery through shutdown. It loads a static
catalog, schedules sources and artifact parents, and rebuilds windows with their
parents. M5 adds dependency-driven merges after source rounds. Each due round orders by deadline and name,
admits at most four independent ordinary acquisitions together and serializes
all application work. A provider or artifact family runs alone. Failures of
upstreams and rejected inputs settle independently. Uncertain local writes
halt further dispatch. SIGINT and SIGTERM drain admitted work.

- `data/{feeds,providers,artifacts}/<name>/schedule.json` records the configuration digest,
  selected stamps, attempt, outcome, last success, failure count and next deadline.
  Persist running state before acquisition. Recover inboxes first. Reconcile
  advanced selections with the request before settling interrupted ordinary work.
  Changed settings or a different selection invalidate a completed schedule.
- After success add the configured minutes plus zero through 30 minutes,
  otherwise the nearest whole minute to one percent capped at ten minutes.
  Zero means materialize once. Retry at ceil(period / 16) minutes, doubled
  after each failure up to the period or 43,200 minutes, with a one-minute
  floor. Clock deferral preserves failure count and uses the previous stamp
  plus one second, including when a sibling fails.
- Decision 63A uses the same archive threshold for merges and scheduling.
  At that threshold reevaluate merge eligibility and the retry deadline,
  even during a longer backoff. Schedule archived failures every 604800
  seconds from the last attempt indefinitely. Overdue jobs run immediately.
  Restart preserves this anchor. If health settings change, restore the
  ordinary deadline when the job leaves archive status. A successful check,
  including unchanged content, clears failures. Shared transfers use weekly
  retries only when all children are archived with dated attempts.
- The applied receipt and request digest gate validator and body-hash reuse.
  Keep both the previous and candidate bindings through rejection. Never
  forward conditional headers to redirect targets. Persist the interpretation
  of new ordinary inputs before publishing the inbox. Legacy bare receipts
  continue to use the supplied catalog.
- A scheduled buildzone has a verified `fanout.json` marker until the children
  settle. A parent transfer failure cannot authorize stale bytes. Schema 2
  providers retain raw components and mappings under a single manifest.
  A 304 can reuse only verified bytes for that component. Validate predecessor
  ownership and integrity before replacement. Retire only the journaled
  schema 2 predecessor after selection, preserving open readers and legacy data.
- `run/status.json` and loopback GET /status expose the same atomic snapshot.
  Emit bounded JSON events without request values or diagnostics. Show progress
  and heartbeat separately, active names, per-feed attempts, deadlines, overdue
  age and dropped log count. The listener has no control operations.

## Offline history import (SOW-0132)

`import-history --config CONFIG --root NEW_ROOT --from PRIVATE_COPY` reads a
frozen copy into a new private root. Preserve originals, verify hashes and
reopen v4 stores before completing. Never advance the update clock from a
ledger maximum. The parent latest mtime supplies the observation stamp.
Preserve existing child membership and bind it to the parent receipt.
Seed absent children without appending observations. Recovery must leave
numeric series unchanged. The importer never performs scheduler cleanup.

Prepare up to four disjoint families concurrently. Estimate each family
by its largest parent or window latest file. One worker takes families
of at least 4 MiB in descending size order, breaking ties in catalog order.
Other workers share smaller families. The first worker joins them once
its large queue is empty. A missing size hint counts as zero and never
bypasses source validation. The threshold limits overlap, without imposing
a hard memory bound. Each family processes its parent before its windows.
Collect results in catalog order. Stream each raw file and ledger. Process
complete ledger rows in 256 KiB blocks, carrying partial rows forward and
growing the buffer for longer lines. Hash unmodified source bytes. Until
the first edit that digest also describes the output. On an edit copy the
prior digest state and hash the normalized bytes separately from then on.
Each active feed can use one scoped helper to finish its three ledgers
and raw copy while the family worker builds the databases. Transfer the
original file handles through a queue holding at most four files. Sync
each file and read it back to verify its length and digest. Close the queue and join
the helper before syncing the feed directory, including ledger-only feeds.
A failed sync, failed check or helper panic prevents publication.
Use inclusive 32-bit endpoints for stored import spans. Widen to 64 bits
before stepping past the final IPv4 address. Convert ranges to SDK records
in batches of at most 1024.

Under decision 63A, reject creator-only mode before creating the root,
consistent with ordinary updates. Establish a durable incomplete marker and sync the
new root's parent before building. Construct ordered membership and dated
maps directly at exclusive final names. Build the central union once.
Write ready reader tables and final ownership records once for all live
databases. Never resume a partial tree. Online creation retains its
provisional marker and recovery protocol.

Sync each completed file on its original handle and verify stored ranges
and metadata. Workers sync feed directories, including
ledger-only feeds. Serialize completed family audits to an unlinked scratch
file. Keep each feed's name, offset, length and digest. Verify these entries
while assembling and syncing the sorted report before the central build.
After that build, up to four workers verify the report entries against
their original digests before using their source paths. Rehash every
original file, starting with the largest reports. Only then sync common
directories bottom up before renaming the incomplete marker.
Leave the marker in place if any preparation step fails.
Release the root lock explicitly after syncing the completion marker.
Report an unconfirmed handoff if either step fails after the rename.

Write and verify each current set before processing its dated cohorts.
Release the current set after replay unless child windows need it. Merge
validated sorted groups of at least 524288 ranges directly. Validate the
static dated directory inside the source once and accept only regular
dated files from its listing. Reuse up to 64 KiB of read buffer between
files. Count addresses during validation of the ordered, disjoint records. Keep source digests as 32 bytes until JSON
serialization, preserving the original lowercase hex strings. Pair groups
of 32768 to 524287 ranges across three levels, merging each batch of eight
into the accumulated history. Merge early when the combined first-seen
and repeated lists reach 524288 ranges. Fold in any remainder at the end.
For smaller groups, sort up to 1048576 ranges per chunk using separate
inclusive start and end arrays. Each endpoint and its timestamp use eight bytes together.
Advance past an inclusive end in 64 bits. Keep the minimum date across chunks
and the union of addresses covered more than once, including overlaps across
chunk boundaries. The merged output still scales with distinct ranges.
Compare raw counts per date before intersecting with current membership.
When cohort and current coverage match exactly, reuse the cohort dates
after replaying removals. In this case only the preceding snapshot is
needed to detect removals. Equal counts alone do not prove equal coverage.
Earliest cohort wins overlaps. Gaps use the uninterrupted observed suffix
or latest, with estimates reported. Recent removals use the first absent
observation after presence and a strict window cutoff. Report conflicting
later snapshots separately. Originals remain authoritative for rollback.
See the ingester README for report fields and incomplete root handling.

## M5 merge eligibility (decision 55B)

Use enabled additive inputs except archived or unmaintained ones. Without
any eligible additive input, leave the merge disabled. Otherwise require
every eligible body and every configured exclusion. Disabled exclusions
and missing or unusable required bodies prevent replacing this merge only.

Subtract the saved set of an enabled exclusion even if it is archived,
unmaintained or failing. Attach a warning to the merge naming that input,
the health issue and the use of saved data. Clear it on recovery.
A warning alone must never invalidate a usable exclusion.

## M5 configuration and publication

Read the optional runtime.yaml once per catalog load. Retain only the
single-observation grace, default healthy and risky cadence, archival
threshold and per-category cadence pairs. Validate the pairs and category
keys against a nonempty categories.yaml registry. Use Go defaults for
omitted values. Error messages omit YAML values. A running process uses its
startup policy until restart. Do not reread configuration during evaluation.

Validate dependency order before processing. Reconcile at daemon startup
and after due source rounds. Use the committed immutable IPv4 feeds and
derive anonymous from available GeoIP providers. Record the fingerprint of
included and subtracted names, revisions and window policy in the receipt.
Avoid duplicate history for unchanged fingerprints. Defer non-advancing
clocks. Verify scratch receipt before replay. Publish through the usual
filter, history, central membership and window workflows. Expose status,
blocked inputs and warnings under merges in the existing daemon snapshot.

## Central publication batches

Set `runtime.commit_batch_size` in runtime.yaml to a positive integer.
The default of 1 publishes each accepted independent feed immediately.
Larger values publish independent results together and flush incomplete
groups before dependent work or the end of the round. Existing readers
retain their snapshot. A new reader sees all completed batches and none
of the pending batch. The offline import still switches as a single unit.
The SDK reuses reader-safe pages in each write and trims the free tail
after durable publication. No separate maintenance commit is required.

A larger batch can wait for slower peers. The daemon checks shutdown before
each wave of at most four downloads and publishes the prepared remainder on
shutdown. The durable batch begins when the complete identity list is saved
in `data/central/batch.json`. Earlier staged inputs have only individual
intents and recover independently. Once the list is durable, recovery requires
all central identities at their predecessors or all at the targets. Confirm
publication before removing the list, finalizing feeds or starting windows.

### Offline incremental comparison (decision 57)

Use frozen copies and a disposable import clone. Replay changed source
bodies through normal acceptance, application, window and merge handling,
then reopen and recover. Measure exact final membership and net changes
against both Go snapshots. Independently check dates, removals and derived
sets from the preceding Rust state and selected inputs. Report missing
bodies, providers, skipped revisions, timestamp adjustments and missing
cohort coverage separately. No elapsed trial period is required. Neither
live scheduling nor upstream download behavior is measured.

### Migration of active download failures

Read the optional hidden `data/.cache.json` from the frozen Go tree.
Preserve configured source and artifact child failure counts, checked dates
and failure starts in normal scheduler records bound to the configuration
and selected generations. A positive count is evidence even when the last
status says updated. Also honor Go's four unavailable status values.
Use the checked date if no positive start exists. With neither date, retain
an active failure and rely on last-change age until a dated retry. A missing
cache warrants a warning. A malformed or changed cache prevents completion.
Keep checks due immediately except for archived jobs with a weekly
deadline still in the future. Do not copy URLs, last error details or the
entire cache into the destination. Success clears the streak, including an
unchanged response. A matching local body alone cannot establish success.

### M7 live validation

A test-only scheduled round takes the due non-provider jobs once, using
ordinary daemon dispatch, recovery and persisted deadlines. Reopening must
restore the selected jobs. The follow-up is restricted to already due jobs.
Use matching downloaded bytes for Go comparisons, verified against Rust
receipts. Failed or unavailable sources do not count as successful comparisons.


### Unexpected HTML responses (decision 64A)

Reject a recognizable HTML doctype or HTML root at the start of XML/RSS
documents and CSV input, including CSV extracted from ZIP. Track declarations, leading comments
and a split doctype across physical CSV lines with constant state. Keep the prior
selection, raw cache and history through normal input rejection. Retain the
reason and body in quarantine. Emit an `input_rejected` daemon event with
the feed name and schedule a failed attempt. Emit the same event when
startup recovery finishes a rejection. A running ordinary job with matching
configuration and unchanged selection retains its recorded attempt for the
weekly deadline. Jobs with no proven result remain eligible for replay.
Generic extractors and
processors designed for HTML still accept web pages. Neither a large
decrease nor a valid empty result establishes a format mismatch.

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

## Monitoring contract (decision 71A)

Serve GET /api/v1/status as an alias of /status on loopback. GET /api/v1/feeds
retains global status and removes merges. GET /api/v1/feeds/<name> replaces
the map with name and feed. Use a single opened generation per response.
Return 503 without a snapshot and 404 for invalid or unknown names.
Status reads never acquire the writer lock or trigger recovery.

Use fixed error codes and numeric HTTP status where available. Never publish
raw messages, request values or rejected input. Keep optional row error and
timings in schedule records and accept old records without them. Reset
diagnostics on admission. Clear failures on success. Use monotonic microseconds
for attempt, acquisition, processing, batch publication and window refresh.
Batch publication is shared. Provider attempts have only a total. Omit
unmeasured durations, including work interrupted before settlement.

The exclusive writer retains previous feed rows during recovery. Use
last_known_at to preserve their original observation across repeated failures,
clear active jobs on failure and replace all rows on successful initialization.
A catalog failure after locking publishes invalid_configuration. Failures before
locking cannot replace another writer's snapshot. Always check heartbeat age.

Render the ingester unit with
`sed "s/SERVICE_UID/$(id -u update-ipsets)/g" systemd/update-ipsets-ingester.service`
after verifying the account exists. Check the rendered unit before installation.
The writer needs its user manager for shared transfers and recovery.
Keep `ProtectHome=tmpfs` and the read-only bind of that account's runtime
directory together. A host-side manager query alone cannot verify access
inside the unit. The API needs neither the runtime mount nor the environment.

## Telemetry (decision 74A)

The loopback reader serves GET /metrics from the same atomic status generation
as the admin routes. One scrape at a time, bounded by the existing listener
deadline. The writer restarts cumulative counters with its process. Export
logs and traces on independent bounded workers when configured. OTLP metrics
are explicitly enabled to avoid duplicate ingestion alongside Prometheus.
Use only the isolated exporter for OpenTelemetry protocol bindings. Preserve
the same measurement units and bucket bounds across transports. The inline
status metrics arrays are implementation details. Use named Prometheus
series for consumers. Reader-local http_server_request_duration_seconds
resets on API restart and is available only through Prometheus. Bound labels
to http_route (templates), http_request_method (GET or other) and
http_response_status_code. Feed identifiers belong only in traces, logs and API rows.

| Measurement | Operator use and bounded labels |
| --- | --- |
| Feed completions | Detect result changes. Six outcomes, including recovered settlements |
| Ordinary HTTP bodies and final responses | Compare decoded volume with five classes of response, 200, 304, 4xx, 5xx and other |
| Durations in seconds | Identify slow stages. Seven stage labels with ten finite bounds, overflow, sum and count each |
| Published feeds | Establish actual batch size against publication count |
| Writer freshness and backlog | Detect stalled or stopped writers with timestamps, phase flag, active and overdue gauges |
| Delivery health | Detect failed batches, pending events, local log loss and dropped records. Three signal labels |

One shared attempt may settle multiple feeds. One publication may serve multiple
attempts. Do not synthesize per-stage values for recovered jobs. Count publication
once at successful batch completion. Detailed settings and scope are documented
in the ingester README. No ingestion data, request headers, source URLs or free-form
error bodies are automatically attached to any export.
