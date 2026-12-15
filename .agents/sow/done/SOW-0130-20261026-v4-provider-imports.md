# SOW-0130 - Provider mapping imports for the Rust ingester

## Status

Status: completed

Sub-state: validated and approved for checkpoint and push.

## Requirements

### Purpose

Define and implement ingestion of the nine ASN/geolocation provider inputs, preserving their mapping/context meaning rather than converting them silently into ordinary membership feeds.

### User Request

Decision 28A places provider imports outside M2 ordinary/static/internal/artifact IP-feed coverage.

### Acceptance Criteria

- Import all nine provider formats through the approved bounded dual-stack contract.
- Publish typed mappings/dictionaries through atomic generations and expose failure/age/family status.
- Prove reference semantics, approved differences, resource rejection and crash recovery with the validation matrix below.

## Analysis

Public sources live under configs/firehol/sources/asn and geolocation. Formats include MMDB, CSV, TSV and archive-based country data. No provider implementation or runtime credentials were inspected for this tracking entry.

## Pre-Implementation Gate

Status: ready — decisions40A/41A/42A/43A/44A approved.
MMDB admission includes the approved 16-million-terminal preflight.

- Problem/root cause: nine typed provider sources are excluded by M2; ordinary
  feed membership loses ASN values, organization text and geographic labels.
  Existing publication/recovery owns one IPv4 input and cannot publish family pairs.
- Evidence: Go asnloc/geoloc loaders and engine format/acquisition dispatch;
  ingester catalog/fetch/store/recover; SDK immutable_map and publication contracts;
  revised decision package below, independently reviewed publication path.
- Contracts: independent typed datasets, dual-stack explicit components, approved
  CAIDA precedence, reference parsing elsewhere, exact dictionaries, no threat
  membership filtering, atomic manifest selection and explicit stale/failure state.
- Reuse: fetch receipt/hash/timestamp/inbox protocol; root lock; durable JSON
  helper; SDK direct/membership constructors, budgets, inspection and recovery;
  existing bounded extraction helpers where their format semantics agree.
- Risk/blast radius: catalog schema gains optional provider_inputs; provider code
  and CLI/pass/recovery dispatch change; ordinary feed behavior remains covered by
  regression suite. Partial acquisition, corrupt archives, resource overflow,
  dictionary mismatch and crash boundaries are the primary correctness risks.
- History preservation: only new ingester-owned provider namespaces are written.
  No legacy or ordinary-feed history reads/migrations/deletes. New generations are
  copy-on-write; old manifest remains the rollback point until durable selection.
  All prior authoritative generations remain retained under the approved ceiling.
- Sensitive data: never record expanded credentials in intents, logs, fixtures,
  documentation or code comments; persist only template configuration and hashes.
  Use public fixtures/private scratch. No production credential access.
- Implementation: additive typed component configuration; namespaced acquisition;
  bounded format decoding/sort/dictionaries; SDK family construction; journaled
  manifest publication/readers/recovery; CLI/pass reporting; documentation/specs.
- Validation: nine-format synthetic fixtures, reference-Go IPv4 parity, independent
  IPv6 expected ranges, precedence/name/label boundaries, real resource limits,
  old-generation preservation and subprocess crash replay, bounded public samples,
  cargo test/clippy/fmt and independent final review. Do not claim unavailable
  credentialed sources live-validated; no installed-service gate applies.
- Artifact impact: update ingester spec/README, project coding/testing knowledge
  if new reusable lessons arise, SOW lifecycle and root brief; no website content.
- Open decisions: none currently blocking the approved design. Incompatible
  dependency updates, unavailable required products needing new credentials, or
  inability to enforce approved bounds require a fresh evidenced user decision.

## Plan

Implement the approved provider contract in the gate and revised decision package. Preserve all existing production provider data.

## Validation

Run the gate validation matrix; record actual results and unavailable sources separately. No completion claim until validation passes.

## Outcome

Pending.

## Investigation — 2026-10-27

Surface: maintainer SOW; purpose is recoverable evidence and unresolved design, not
an operator guide. Analysis authorized by the user after M2 checkpoint35A. No provider
implementation, download, dependency install, production access or history change.

Inventory: ASN caida_prefix2as (creation-log discovery/gzip), iptoasn (gzipTSV),
dbip_asn_lite (monthly gzipMMDB), maxmind_geolite2_asn (credentialed tar.gzMMDB).
Geography dbip_country (monthly gzipCSV), geolite2_country (credentialed ZIP/CSVjoin),
ip2location_country (ZIP numeric ranges), ipdeny_country (tar.gz country zones),
ipip_country (ZIP country.txt). Catalog source headers and engine/format_handlers.go:57–98
are the inventory authority. Only catalog credential placeholder is MAXMIND_LICENSE_KEY.
Do not infer credential requirements from enrichment prose.

Evidence and semantics:
- GeoLite2 contributes geolocated, registered and represented country IDs plus
  ANONYMOUS/SATELLITE (pkg/geoloc/geoloc.go:340–359,393–407). Overlap code lists are
  retained (pkg/engine/geo_provider_cache.go:239–247); scalar country mapping loses data.
  Empty/dash/ZZ normalize to COUNTRYLESS (pkg/geoloc/helpers.go:35–42).
- ASN text sorts low then high; earlier sorted range wins differing-ASN overlaps;
  equal endpoints have no explicit tie-breaker. Same-ASN adjacency merges and keeps
  first nonempty name (pkg/asnloc/backend_rangetable.go:125–157). CAIDA takes first
  ASN token, skipsAS0, has no names (loader_caida.go:111–137). MMDB/iptoasn include
  organization strings (backend_mmdb.go:99–117; loader_iptoasn.go:118–134).
- Current imports are IPv4. Text malformed numeric rows fail; geo formats often skip
  bad address/short rows but reject broken CSV syntax. IPdeny duplicate country members
  replace rather than union (pkg/geoloc/geoloc.go:118–124); ZIP picks first matching
  member (helpers.go:15–31). These differences require deliberate fixtures.
- Go imports all providers separately; configured defaults select canonical consumers
  (pkg/engine/provider_selection.go:15–25,38–48; configs/firehol/defaults.yaml).
  Old generations may remain usable with explicit stale status after acquisition failure
  (asn_provider_processing.go:167–182; geoloc.go:99–108).
- ASN decompression cap2GiB (asn_formats.go:14); inspected geo readers lack equivalent
  total cap. CAIDA discovery reads4MiB without overrun detection,30s timeout
  (asn_url_resolver.go:86–108). New resource policy must be explicit.
- SDK immutable feed builders accept membership ranges, not valued records
  (iprange-livedb/src/immutable_feed.rs:67–80). Existing direct replacement plus
  snapshot supports bounded valued maps; structured NetworkEnrichmentV1 has scalarASN
  and scalarcountry plus attached memberships (structured_value/network_enrichment_v1.rs:31–39).
  SDK metadata is capped20MiB (contract.rs:13); do not assume full organization strings
  fit without measurement or choose an undocumented truncation policy.

### Design gates to resolve before implementation

36: Preserve independent provider datasets (ASN mappings plus organization information,
multivalued country/category memberships), or produce only one consolidated scalar
answer from selected providers. Recommend preservation (long-term-best): defaults can
select views later without discarding disagreements or country labels. Exact on-disk
layout, string dictionaries and consumers remain to be designed after this semantic gate.

37: ASN text overlap policy: retain Go earlier-sorted-range precedence with explicit
stable input-order tie-break for identical endpoints, or use most-specific-prefix wins
forCAIDA (and explicit stable tie-break). Recommend compatibility-first (surgical) for
replacement unless the user wants an attribution correction now; longest-prefix is a
semantic change and would need dedicated expected-difference evidence. No silent SDK
last-write-wins substitution is permitted.

Remaining dependent design work: exact provider publication layout/atomic dictionary
pairing, SDK builder choice, IPv4/IPv6 scope, bounded decoding, malformed/duplicate
policies, stale availability and whether synthetic consumers belong in this SOW. Keep
this SOW pending and gate needs-user-decision. No implementation is authorized by an
analysis-only recommendation. Preserve all production provider/history data.

SDK follow-up evidence: direct replacement uses callback-order overwrite (v4/rust/iprange-livedb/src/live_writer/direct_workflow.rs:305–347), so adapters must resolve the approved overlap policy first. Prepared workflow metadata can commit atomically with map data (live_writer/workflow.rs:73–91), including metadata-only changes when ranges are unchanged. Snapshots provide per-file publication (snapshot/api.rs:18–36), not atomic multi-file bundles. Provider-specific country memberships must remain separate from threat-feed membership; no provider identity is silently encoded into structured threat memberships. Existing SDK construction is usable; an immutable valued builder is an optional design/performance decision, not yet approved.

## Decisions36A and37B approved — 2026-10-27

The user selected36A: retain independent provider datasets, ASN organization information
and overlapping country/category labels; do not consolidate providers into a single answer.
The user selected37B: CAIDA uses most-specific-prefix precedence, intentionally differing
from Go earlier-sorted-range precedence. Equal-prefix conflicts use stable input-order
tie-breaking as proposed; first input wins. Other provider formats retain their own
reference semantics. Implementation has not started; dependent publication, resource
and address-family contracts are being analyzed before the implementation gate.

## Proposed implementation contract after36A/37B

38A (long-term-best): reuse existing bounded SDK live construction and compact snapshot
publication. No SDK format extension. ASN direct values are deterministic generation-local
IDs for exact(ASN,organization) tuples, with sorted tuple dictionary embedded in the same
file's metadata. Readers pin one file and decode IDs using that file's dictionary; IDs are
not ASN numbers. Country files are separate membership databases with collision-free
lowercase structural names and an embedded original-label dictionary. They are never
merged into threat membership. SDK metadata limit20MiB includes escapedJSON, names and
provenance; over-limit imports fail without truncation or replacement. Metadata-only
updates are real updates even if address/ID ranges are unchanged.

Publication proposal: per-provider current immutable file under providers/<configured-name>/,
with a journaled private build, retained input/intent for replay, and SDK publication
resolution for uncertain outcomes. Mapping/dictionary are one atomic file; no cross-provider
atomicity is claimed. Latest successful generation remains usable after an unavailable or
invalid refresh, with explicit failure and generation-age reporting. Fresh invalid inputs
are quarantined; local storage and uncertain publication stop further mutations. No feed
history is rewritten. No provider canonical selection or website/synthetic consumers are
implemented here; these are consumers of the imported files, outside import-only scope.

Provider parsing preserves reference format rules, except approvedCAIDA precedence and
explicit limits. Resolve text overlaps before publishing; CAIDA broader-prefix assignments
precede narrower ones, reversed input order breaks equal-prefix ties in favor of first
input. Bounded spool/sort work must avoid holding all provider ranges inRAM. ASN organization
strings retain exact reference semantics. Legitimate mapped zero/full-space coverage is
not subjected to threat-feed policy20A.

Proposed resource policy: retain100MiB acquired-body cap and300s fetch deadline; at most2GiB
total decoded archive/decompression bytes per provider, including skipped archive members;
1MiB individual text record;4MiB CAIDA discovery body with explicit overrun rejection and30s
timeout. Bound dictionary bookkeeping and range sorting separately to64MiB each, with
bounded spill files and at most4GiB task-owned temporary data per provider (excluding the
SDK's separately bounded output/transaction pages). Resource overflow rejects the attempt,
never truncates it. Limits are ceilings, not promises that all upstream datasets fit.
Tests must prove rejection preserves old publication and repeat recovery is safe.

38B alternative: first extend SDK with a direct immutable valued-map constructor to avoid
private-live-plus-snapshot construction. This adds a separate SDK design/review step and
may reduceI/O, but is not necessary to preserve provider semantics. No performance benefit
is claimed before measurement. The same provider representation and failure policy apply.

39A (surgical): IPv4 provider imports now, matching current ingester/Go scope; count skipped
IPv6 records visibly. 39B: import both families now and add an atomic family-bundle publication
contract plus independent IPv6 fixtures (Go is not anIPv6 oracle). User choice required;
no silent assumption that providerIPv6 scope follows currentIPv4 parsing.

Dependencies: live crates.io API checked2026-10-27 reports maxminddb0.32.0 andtar0.4.46 as
latest non-yanked stable. Proposed project-only pins/downloads after approval; no shared
compiler/package/service change. maxminddb mapped reading and network iteration support
bounded adapters; avoid whole-file open_readfile and full verify visited-offset storage.
Official references https://docs.rs/crate/maxminddb/0.32.0 and https://docs.rs/crate/tar/0.4.46.
Recheck latest versions immediately before resolution, per standing user requirement.

Validation: synthetic fixtures for allnineformats and reference-Go comparison; deliberate
CAIDA nested-prefix/duplicate cases use independently computed longest-prefix expectations;
org-name variants, multivaluedcountries and flags, archive safety/limits, corruptMMDB,
metadata-only changes, timestamp/replay, failed-refresh preservation and every publication
crash boundary. Resource measurements use private roots and bounded low-priority jobs.
Public provider samples may be downloaded under approved project acquisition; unavailable
credentialed providers use synthetic fixtures and are explicitly not live-validated. No
production credentials or histories are read.

Gate remains needs-user-decision for38/39; finalized layout/resource contracts and full
implementation gate must be recorded before code. Dependency downloads have not started.

## User steering — SDK optimality and dual stack

The user requires IPv4 andIPv6 provider imports (39B). The user challenged38A: SDK
optimality is mandatory; reuse is not an acceptable recommendation without performance
analysis. Neither38A nor its resource package is approved. Investigate measured extra
work of live construction plus snapshot versus direct immutable construction; identify
minimal SDK changes consistent with existing mapped owners before proposing implementation.
Do not equate a missing convenienceAPI with proven poor performance, and do not claim
absolute optimality without a defined workload, lower bound and measurements.

SDK optimality investigation tracked in iprange SOW-0040-20261027-immutable-provider-construction.md. Provider implementation waits for its measured, approved construction contract. No assumption that current live-plus-snapshot is the final design.


## SDK construction repair — 2026-10-28

The user requested SDK repair before provider implementation. SOW-0040 now supplies
IPv4/IPv6 immutable direct-valued and named multi-membership constructors. Ordered
input validates/coalesces without normalization workspace; unordered direct input uses
last assignment, and unordered memberships union labels in bounded mapped workspace.
Metadata publishes with the map. No live database or snapshot roundtrip is required.
Provider adapters retain ownership of CAIDA precedence, provider output identities and
metadata schema; internal membership IDs/bitmaps stay in the SDK. SDK SOW-0040 is completed in local signed checkpoint ba0847b9; provider implementation remains unstarted and the earlier 38A resource/
dependency proposal remains unapproved. Revise that proposal using the new SDK contract
before implementing this milestone.


## Revised decision package — 2026-10-28 (proposed, not approved)

Surface: maintainer planning record. Purpose: select concrete provider contracts;
not an operator guide or an implementation-completion claim. The user requested
this revised proposal after SDK checkpoint ba0847b9 was pushed to origin/master.
This import milestone precedes the original roadmap M3 daemon milestone.
No provider code, catalog, dependency lockfile, runtime or history changes made.

### 40 — Representation and atomic publication

A (long-term-best, recommended): use the new immutable SDK constructors, preserving
36A/37B/39B. Keep configured provider names. Store authoritative results under
`state/providers/<name>/generations/<generation-id>/ipv4.v4` and `ipv6.v4`, with
one `state/providers/<name>/current.json` selecting the generation. Each file
embeds provider/family/schema/policy identity, provenance and its dictionary.
ASN direct values are generation-local IDs for exact (ASN, organization) tuples;
country memberships preserve all reference labels and flags, with structural
SDK names and an original-label dictionary. Never merge these into threat feeds.
The 20 MiB SDK metadata ceiling applies to the complete encoded metadata; reject
oversize input without truncating names. Missing organization remains missing.

A provider-specific durable intent records all component hashes, input acquisition
settings, interpretation version, output identities and timestamp before builds.
Build both family files sequentially with FailIfExists, verify identity and content,
confirm SDK publication, sync the generation directory, then atomically replace
current.json using temp fsync / rename / parent fsync. Reader helper reads current
once, opens precisely that generation and checks embedded identities. A family
explicitly not supplied by an upstream is distinct from a supplied empty family;
failed required acquisition is never represented as either. Do not borrow a family
from an older generation. Generation identity includes interpretation/configuration,
so metadata/policy changes rebuild even if the input body hash is unchanged.

Keep prior generations in this import milestone to preserve reader-open safety;
cap retained generation data at 16 GiB per provider, reserving candidate capacity
before construction and refusing refresh when insufficient. No automatic deletion
of authoritative generations is approved. This is a bounded import-stage policy,
not a complete daemon retention design. Daemon planning must resolve reclamation.
Old selected data remains usable with explicit age and latest-attempt failure.
Invalid input is quarantined; local I/O errors or uncertain publication preserve
replay state and stop mutations until recovery establishes the outcome. Recovery
must route provider inbox/intent separately from ordinary IPv4 feed apply.

B (surgical): independently replace IPv4 and IPv6 files; fewer moving parts, but
readers can observe mixed generations and this relaxes the proposed atomic bundle.
C: add a multi-family SDK container; larger format/API change without demonstrated
need, outside the completed SDK construction repair.

Evidence: SDK immutable_map.rs:27–54,72–101 publishes one family per call;
ingester/src/store/files.rs:15–32 supplies durable atomic replacement;
ingester/src/layout.rs:16–42 supplies root writer ownership;
ingester/src/recover.rs:12–58 lacks provider routing;
ingester/src/fetch.rs:335 short-circuits same-body input.

### 41 — Dual-stack acquisition configuration

A (long-term-best, recommended): extend the existing source YAML schema additively
with explicit provider input components (family ipv4/ipv6/both, URL and format),
retaining existing source identity and legacy URL fields for the Go reference.
Rust uses the explicit component list when present; otherwise it uses the existing
single input. No implicit URL rewriting or provider-name-based dispatch. Select
IPtoASN's documented combined input and explicit family inputs where providers
publish separate products. Complete acquisition settings are pinned in the intent.
If a source lacks a verified available IPv6 product, report not-supplied; never
claim all nine upstream providers have live IPv6 coverage. Missing credentials or
failed required component downloads preserve the prior complete generation.
Do not introduce new credentials or substitute providers without a user decision.

B (surgical): dual-stack parser/storage support using only existing URLs. Keeps
catalog unchanged, but known IPv4-only downloads continue to supply no IPv6.

Evidence: sources/asn/iptoasn.yaml:4 selects ip2asn-v4.tsv.gz;
sources/geolocation/ipdeny_country.yaml:6 and ip2location_country.yaml:7 select
existing single products; ingester/src/catalog.rs:18–28 currently has one URL.
Official checks: https://iptoasn.com/ lists combined IPv4/IPv6 TSV;
https://www.caida.org/catalog/datasets/routeviews-prefix2as/ documents both families;
https://lite.ip2location.com/database/db1-ip-country documents IPv6 numeric ranges
and now points downloads to account signup. IPdeny documentation fetch returned403;
its live IPv6 acquisition is not verified. No provider data downloaded for this review.

### 42 — Resource and dependency policy

A (long-term-best, recommended): approve project-only dependency resolution/downloads
and bounded public-provider validation, with these initial hard ceilings:
- 100 MiB acquired bytes per component, 300 seconds per component acquisition;
- 2 GiB total decoded bytes across a provider attempt, including skipped members;
- 1 MiB per text record; CAIDA discovery 4 MiB and 30 seconds, detecting overrun;
- 64 MiB dictionary bookkeeping and 64 MiB sort buffers, bounded external merge;
- 4 GiB non-v4 scratch per provider attempt, including decoded files and spills;
- per active SDK build: 64 MiB SDK heap, 262144 output pages and 262144 workspace
  pages (1 GiB each at 4096 bytes/page), four SDK open files; families built serially;
- 20 MiB complete encoded metadata per family and decision40's retained-data cap.
Limits reject explicitly and preserve the old generation. They are policy ceilings,
not measured evidence that every provider fits. These component budgets do not imply
an RSS cap: mapped pages, decoder state and allocator overhead must be measured.
Account all scratch owners together; avoid whole-file MMDB loads and unbounded
archive entry lists. Report CPU, peak RSS and I/O separately from heap accounting.

Live crates.io API queried2026-10-28: maxminddb0.32.0 and tar0.4.46 are the latest
non-yanked stable versions. Proposed exact pins; recheck at dependency resolution,
and verify all direct ingester pins against latest stable per standing requirement.
Any incompatible update is a new decision, not a silent downgrade. No compiler,
system package, service or shared environment installation is included.
Registry evidence: https://crates.io/api/v1/crates/maxminddb and
https://crates.io/api/v1/crates/tar . Existing csv/zip/flate2 are reused.

B: user supplies different limits before implementation. Smaller ceilings protect
small hosts more aggressively but reject more data; larger ceilings admit larger
inputs at greater resource cost. Unbounded parsing is not recommended.

SDK evidence: immutable_feed.rs:23–27 exposes independent heap/output/workspace/file
limits; contract.rs:8,13 defines page size and metadata limit. Existing ingester
store/sdk.rs:19–20 already uses the proposed per-build SDK bounds.

### Implementation and validation after approval

Fill the full pre-implementation gate and update requirements/acceptance/plan for
implementation; retain this proposal as evidence of the decision. Implement provider
configuration/acquisition, bounded format adapters, SDK construction, reader helper,
publication/recovery and CLI/catalog-pass reporting. Preserve Go format behavior except
approved CAIDA precedence; fixture all malformed/duplicate rules and account skips.
Use exact provider names, no synthetic ASN/country feed expansion or website consumers.
Validate all nine formats synthetically, IPv4 against Go, IPv6 against independent
expected ranges, CAIDA precedence, full-space/zero cases, organization-only changes,
multivalued labels, limits, missing families, unchanged-body policy rebuilds, and every
publication crash boundary. Measure representative public inputs under approved limits.
Credentialed or inaccessible sources remain explicitly synthetic-only validated.
No production credentials, service changes, deployment, or history migration.

Gate remains needs-user-decision for40/41/42. None is implicitly approved by requesting
the proposal. Prior36A/37B/39B decisions remain approved and are not being reopened.

## Decisions 40A, 41A and 42A approved — 2026-10-29

The user accepted the recommended choices: atomic provider generation publication,
explicit dual-stack acquisition components, and the proposed bounded resources and
project-only dependency downloads/public-provider validation. Prior 36A/37B/39B
remain approved. Implementation and validation are authorized; no deployment,
production access, shared installations, or commit/push is included.


## Dependency acquisition and decision43 — 2026-10-29

Approved project dependency work completed: maxminddb0.32.0 (mmap feature),
tar0.4.46, zip9.1.3; Cargo.lock updated. All other existing direct registry pins
matched latest non-yanked stable in the live registry check. No system/shared
installation or service change. No provider implementation code written.

New evidence: maxminddb0.32.0 `src/reader.rs:75–101` implements unsafe
`Reader::open_mmap`; safety requires the file not be modified or truncated while
its reader exists. `src/reader.rs:112–115` safe open_readfile uses fs::read for
all bytes; `from_source` requires a contiguous AsRef<[u8]>, not a seek/read backend.
Official source: https://docs.rs/crate/maxminddb/0.32.0/source/src/reader.rs .
Ingester src/lib.rs:2 is `#![forbid(unsafe_code)]`. A mapped constructor therefore
cannot compile under the existing boundary. The earlier proposal did not identify
this conflict; do not silently relax the boundary or load whole databases instead.

43A (long-term-best, recommended): change the library default to deny(unsafe_code)
and allow exactly one reviewed MMDB ownership module. Keep main.rs forbid unchanged.
The module exposes a safe ingestion operation, not a public arbitrary-path mapping
API. It owns a private create-new decompressed file in the exclusively locked
provider work directory, completes writes and closes every writable handle before
mapping, holds the owner through scoped decoding, and drops the reader before any
cleanup/replay path can modify that file. Recovery only runs after root ownership
is acquired. No paths/readers/slices escape the owner. Document the operating
assumption that other processes do not mutate ingester-private work files; ordinary
filesystem permissions do not provide kernel-enforced immutability against the owner.
Exactly one unsafe constructor call, with a local safety proof and independent review;
all other ingester code remains denied unsafe. Tests cover lifecycle ordering,
corruption/error exits, cancellation, crash recovery, and retained resource bounds.
No custom MMDB decoder or SDK format extension.

43B (surgical): preserve forbid and use bounded whole-file heap loading with a new
explicit MMDB heap/file-size ceiling. This changes the approved mapped approach,
consumes database-sized heap, and may reject real databases; the user must choose
that additional ceiling rather than silently inheriting the 2 GiB decoded cap.

43C: build or adopt a verified safe positional-read MMDB decoder. Preserves the
no-unsafe application boundary and bounded heap, but adds a distinct dependency/
implementation review and significant decoder work; not minimal for this import.

Gate paused at43. The previously approved publication/acquisition/resource choices
remain approved. Implementation cannot continue until this explicit boundary is settled.

Additional reviewed parsing evidence for implementation: IPtoASN same-ASN adjacency
retains first nonempty organization even when strings differ; preserve normalized
reference tuples rather than naive tuple coalescing. IPdeny duplicate country members
replace within the family; GeoLite2 duplicate location IDs may contribute multiple
labels. MMDB AS0 is retained whereas text AS0 is skipped. Account skipped archive
members under approved total decoded limit. Existing IPtoASN identical-endpoint
ordering was underspecified in Go; use the already proposed stable input tie-break
and include explicit expected-difference coverage rather than claim accidental sort
behavior is portable. All these are reference-parity/approved deterministic-adapter
obligations, not authorization for extra semantic changes.

## Decision43A approved — 2026-11-01

The user approved the isolated MMDB mapped-reader ownership module described above.
Change library forbid to deny with one narrow module exception; retain main forbid.
Implement the complete provider milestone under the existing approved contracts.


## Implementation checkpoint and decision44 — 2026-11-01

Implemented, not yet integrated into provider execution:
- additive typed provider_inputs configuration and family/role validation;
- library deny(unsafe_code) with a single private MMDB module exception;
- owned create-new MMDB temporary file, writable handle closure before mapping,
  scoped borrowed organization strings, checked cleanup after reader release;
- preservation of Io/Mmap failures as operational errors rather than quarantines;
- cancellation checkpoints at empty networks by requesting no-data leaves.

Validation: all six MMDB tests pass, including exact IPv4/IPv6 ranges and names,
size/corruption/cancellation cleanup, sink failures and operational error classes.
Full ordinary library suite:64passed,12explicitlyignored. No nine-format parity,
provider end-to-end, performance, or provider crash-acceptance claim. The private
MMDB module remains unused in non-test builds until provider integration; current
non-test dead-code warnings are expected unfinished work, not a clean lint claim.

Concrete new resource evidence: provider/mmdb/tests.rs
`shared_empty_subtrees_amplify_work_without_output` constructs files below512bytes;
8internal nodes yield256empty networks and16nodes yield65536. A30-node fixture
is cancelled after100polls in `cancellation_is_observed_inside_no_data_expansion`.
Byte-size/output caps therefore do not by themselves bound iteration work.
maxminddb0.32.0 src/within.rs:167–246 expands shared subtrees; alias suppression
at172–178 can hide work inside a single next() even with empty leaves enabled.

The public API offers no per-node callback or alias identity. Its verify() uses a
visited-offset HashSet and a3*node_count threshold with aliases skipped
(reader.rs:676–700); it neither provides bounded bookkeeping under our contract
nor fixes hidden alias expansion. Applying3*N to aliases-included traversal is
not equivalent and can reject legitimate databases with repeated IPv4 aliases.
Do not describe such rejection as proof of corruption.

44A (long-term-best, recommended): add a preflight over all terminal networks,
including no-data and aliased leaves, with a hard16,000,000-terminal ceiling.
Check cancellation on every result, retain only a counter, decode no record values.
Reject an over-limit attempt as a traversal-resource failure, preserving old data.
After preflight, perform the normal alias-suppressing parse. Its traversal is a
subset of the admitted expanded graph. This adds one traversal and can reject
unusually alias-heavy valid databases; measure public datasets and report headroom.
It bounds total work but is not a strict wall-clock deadline: a second-pass next()
may perform much of the admitted work before yielding. No extra unsafe code,
custom decoder, fork, installation or service is needed. No assertion that every
upstream dataset fits this proposed ceiling.

44B: add and maintain an audited dependency patch exposing a node-visit budget and
cancellation inside the iterator, avoiding the extra full traversal. This has a
better execution shape but introduces a maintained patched dependency and expands
scope beyond the approved registry pin. A separate patch design/provenance plan
is required before implementation.

44C: choose a different finite preflight ceiling. Lower values reduce worst-case
work but reject more inputs; larger values increase admission/cancellation cost.
Unbounded traversal is not recommended for downloaded input.

Implementation is held at this policy decision under the user's design-approval
rule; 43A itself is not being reopened. All authoritative production data remains
untouched. No commit/push/deployment performed.

Tooling note: cargo fmt --all traversed sibling path dependencies and touched102
SDK baseline-format files. Each file was restored only after proving its current
bytes exactly equaled rustfmt(HEAD); no other differences were overwritten. SDK
tracked state is clean again. Use explicit rustfmt paths with skip_children=true.
An initial manifest-path cargo check also used ingester/target instead of the shared
configured target; artifacts were preserved. Subsequent tests ran from ingester/.

Additional validation: all17catalog integration tests passed, including the two
new explicit-component/invalid-configuration cases and the existing real catalog.

## Decision44A approved — 2026-11-01

The user selected A: constant-memory, aliases-included and empty-networks-included
MMDB preflight with a16,000,000terminal ceiling. Resource overflow rejects before
record emission and preserves old provider publication. No dependency fork.

Implementation continuation: recovery follows the approved journal/manifest protocol.
A selected manifest is verified before cleanup; deterministic rejection archives
component bodies plus intent and sanitized reason before releasing the journal.
Unique rejected evidence follows the existing no-automatic-pruning contract;
no deletion of authoritative generations is introduced.

## Decision45A approved — 2026-11-01

The user approved bounded Go-compatible sparse TAR handling alongside ordinary
TAR, GNU long names and PAX paths/sizes. Bound special header and sparse-map
bookkeeping before allocation; generated logical holes count against decoded
limits. Old GNU sparse nonregular entries are validated and drained, while PAX
sparse regular entries remain eligible for the reference provider selectors.
No dependency fork or additional unsafe code is authorized or needed.

## Decision45 revised — sparse TAR excluded (2026-11-01)

The user clarified that sparse support should be dropped if substantial. Analysis
found multiple GNU sparse versions, hole reconstruction and separate resource
accounting/test requirements, rather than a small parser adjustment. The user’s
latest instruction supersedes45A: explicitly reject sparse TAR members; retain
ordinary TAR, GNU long names, and bounded PAX path/size support. Sparse rejection
is an intentional compatibility exception, not a deferred implementation task.

## User-requested pause checkpoint — 2026-11-01

The user requested a pause at the next checkpoint. Keep this SOW in-progress;
this is an uncommitted implementation checkpoint, not milestone completion.
No push, deployment, shared software installation or service change was performed.

Implemented in this continuation:
- Provider acquisition, independent component inboxes, generation journal/replay,
  quarantine, atomic family manifest and reader helper; CLI/pass/recovery dispatch.
- Explicit provider_inputs in all nine public catalog records, preserving legacy
  URLs/formats. IPIP remains IPv4-only; other approved providers have both families.
- SDK immutable direct/membership construction, metadata/header/catalog checks,
  full candidate validation and ASN dictionary-value checks before selection.
- Bounded ZIP central-directory/single-entry views preserve first duplicate names;
  ordinary TAR/GNU longname/PAX path-size scanning rejects sparse by revised45.
- Typed raw-file versus decompressor error separation. SDK clean budget failures
  reject; uncertain outcomes retain journals. Provider roles cannot use ordinary
  threat-feed application.
- Replay checks generation digest/components and prevents stale timestamp rollback;
  unchanged results verify selected files; recovered component pairs sync under
  their root lock; acquisition failure/clock-deferred attempt status is persisted.

Validation before the latest checkpoint rerun: full ordinary Cargo suite passed
75 library tests and17catalog tests;13library tests and3processor-parity tests
were explicitly ignored. This included17active provider/MMDB tests and seven
process-exit publication points. Strict all-target Clippy passed after the latest
implementation changes; the final fixture-only edit is being rechecked. Final
checkpoint results are appended below after the running suite ends.

Remaining work on resume (not completed or accepted):
1. Finish archive edge-case parity and resource/cancellation audit. Recheck TAR
   raw-byte/path semantics and12MiB special-header reservation; ordinary numeric
   header validation remains incomplete. PAX recognized numeric/time checks and
   empty GNU longname precedence were fixed but need focused Go fixtures. ZIP64
   disk-start sentinel and raw-byte names were fixed; add fixtures and resolve
   directory base-offset/gap compatibility against Go. Directory/skip/sort loops
   still need cancellation coverage. IPdeny explicit Family::Both currently
   defaults to IPv4 and needs correction or a justified config constraint.
2. Extend the existing Go reference helper with production geoloc.ParseFile and
   asnloc.Open/Lookup, not copied parsers. Geography can compare full per-label
   ranges. ASN can use bounded lookup-range walks/probes. Go MMDB API consumes raw
   MMDB; packaged Rust tests plus raw Go mapping comparison must not be called
   production Go container-extraction parity. Keep approved CAIDA divergence and
   IPv6 extension expectations separate from Go parity totals.
3. Run all nine format fixtures against production Go where applicable; public
   downloaded-body gates, realistic resource measurements and explicit rejection
   boundaries are still missing. No real provider body was downloaded in this
   continuation. Public endpoint metadata evidence from earlier work is not
   downloaded-body correctness evidence.
4. Complete recovery fault coverage for acquisition rename/fsync failures,
   interrupted quarantine cleanup and unknown owned/unowned residue. Verify
   retained SDK failure/validation cleanup authority handling (currently errors
   still use debug-string conversion in places), candidate validation consistency,
   acquired component locks and settled-marker identity. No cleanup of old
   authoritative generations is allowed.
5. Complete operator README, project skills/spec artifact reconciliation, independent
   final review and closure. Final-review skill was read but no final readiness
   verdict was requested or claimed. Do not commit until explicit path approval.

Private test scratch for this continuation is recorded in the session; fixtures
are under the user-owned temporary directory, not production roots. Cargo commands
must run from ingester/ to reuse the SDK target. Do not rebuild while process-crash
harnesses respawn their executable. Use explicit rustfmt paths with skip_children.

Final pause-checkpoint validation:
- `cargo test --locked --offline`:81library tests and17catalog tests passed;
  13library tests and3processor-parity tests explicitly ignored. No failures.
  Provider fixtures cover all nine formats, dual-stack mappings, rejection with
  previous-generation preservation, sparse rejection, acquired-component replay,
  stale-intent protection, early acquisition failure status, and seven publication
  process-exit checkpoints. This is not full Go parity or resource acceptance.
- `cargo clippy --locked --offline --all-targets -- -D warnings`: passed on the
  final code and test fixture state.
- `git diff --check`: passed. Sibling SDK tracked state remains clean; unrelated
  untracked local workspace data was preserved.
- All invoked validation processes finished; no review agents remain active.
  Work is paused by user request. Resume from the unfinished list above.

## Resume — 2026-12-15

The user resumed implementation with internal delegation only. Revalidate the
November checkpoint, address recorded format and recovery issues, compare with
production Go on equivalent inputs and measure public inputs under decision42A.
Preserve the revised sparse exclusion and the existing publication contract.

Live crates.io registry check on resumption found 11 newer direct stable pins
(including serde-saphyr 3.1.0, zip 9.9.0 and maxminddb 0.34.0). All declared
minimum compiler versions fit Rust 1.89. Apply the standing latest-stable policy
and check source and behavioral compatibility before acceptance.

### Resumption results and pending decision 46

Cargo rejects simultaneous exact flate2 1.1.11 and SDK 1.1.10 requirements.
Decision 46A would update both projects and lockfiles. 46B keeps the shared
1.1.10 pin for this milestone. Awaiting user choice. Validation uses the existing
SDK pin provisionally. The other ten updated direct pins resolve and build.
No SDK change, installation, service change or deployment was made.

- Corrected TAR/ZIP path and numeric handling, mixed-family IPdeny revisions,
  skipped data checks, signed unsigned fields and reversed GeoLite2 blocks.
  Numeric IP2Location components require a single family. Sparse remains excluded.
- Charged body bytes against scratch, released the decode index before building,
  and avoided constructing geographic feed names for ASN tuples. Cancellation
  checks cover archive reads, sort, SDK input and validation. The CLI has no new
  signal handling. Interruption recovery uses the journal.
- Recovery validates the normalized acquisition plan, locks, settings, accepted
  receipts and selected family files before releasing inboxes. It verifies
  decoded labels against embedded metadata, resolves both destinations before
  sweeping SDK private artifacts and checks publication cleanup outcomes.
  ImmutableCurrent validation has no live-source cleanup guard. Operational
  failures retain the journal. Candidate verification checks SDK structure,
  generation, dictionary and range IDs. It does not recompute the full mapping
  independently on every replay.
- Internal review found malformed legacy URLs could prevent recovery, incorrect
  quarantine reporting for early rejection, an unchecked selected generation
  at settlement, sibling publication cleanup ordering and malformed numeric
  input differences. These findings were addressed. Regression fixtures include
  an abandoned private reservation and loss of a selected family before cleanup.
- Production Go comparisons use the existing processor oracle extended with
  geoloc.ParseFile and asnloc.Open/Lookup. Raw MMDB reference comparisons exclude
  container extraction. IPv6 uses independent expected values. The public CAIDA
  IPv4 sample has 1,178,552 prefixes including 631,627 nested prefixes. Legacy Go
  produced 300,344 runs. A separate netip prefix-stack sweep using the approved
  longest-prefix rule reproduced the Rust 414,611 runs and SHA-256 digest
  ae82d79945ea0364f89a55c625d430c37a1be17494c1099c21031d6036e956d9.
  This is an intentional difference. DB-IP ASN and country and IPtoASN returned
  HTTP 403. Neither MaxMind source was downloaded. No production credentials used.

Release measurements on the prebuilt test executable, one provider per process,
using downloaded component files and private roots. The tests exercise durable
acceptance, SDK publication, validation and reopen. Network and compilation time
are excluded. GNU time reports user/system CPU seconds, elapsed seconds, peak
RSS in KiB and filesystem input/output counts. Files were warm in the OS cache.

| Sample | User | System | Elapsed | Peak RSS | In | Out |
|---|---:|---:|---:|---:|---:|---:|
| CAIDA v4+v6 | 2.11 | 0.98 | 3.86 | 87936 | 32 | 551656 |
| IPdeny v4+v6 | 2.67 | 0.22 | 3.59 | 20132 | 0 | 92264 |
| IP2Location v4+v6 | 4.39 | 0.57 | 5.73 | 94000 | 0 | 358424 |
| IPIP v4 | 3.13 | 0.27 | 4.04 | 28816 | 0 | 152656 |
| MMDB over 16 million terminals | 0.31 | 0.01 | 0.43 | 3700 | 0 | 1648 |

All four imports reopened with the configured families present. MMDB traversal
rejected before emitting any record. These are sample measurements, not hard
process RSS limits. The registry reports Rust 1.67 as the minimum for flate2
1.1.11, within the SDK's declared 1.74 minimum. This does not establish SDK
behavioral compatibility.

### Validation checkpoint

- Full debug suite passed 106 library and 17 catalog tests. Twenty library and
  three integration tests were opt-in. The production streaming processor
  comparison passed separately. Go config tests passed offline.
- After the last IPdeny parser and per-family test changes, 49 release provider
  tests passed with eight opt-in tests. Four opt-in Go comparison tests passed
  across nine formats, malformed records, extended headers and CAIDA precedence.
  The public IPv4 Go comparisons matched IPdeny 143371, IPIP 528621 and
  IP2Location 296843 per-label runs. IPdeny correctly accepts Go octal and
  binary parts and spaces around the slash. Bare IPv4 cannot enter IPv6 zones.
- Measured SDK range records (IPv4/IPv6) were CAIDA 414611/96235, IPdeny
  151037/137000, IP2Location 296843/760750 and IPIP 528621/unsupplied.
  Geographic SDK records and per-label runs count different representations.
- Strict all-target Clippy, cargo fmt --check, gofmt and git diff --check passed.
  Internal independent implementation review passed including the last delta.
  Decision 46 and explicit path approval for the eventual checkpoint remain open.
  No commit, push or deployment.

### Decision 46A approved — 2026-12-15

The user approved matching exact flate2 1.1.11 pins in the ingester and sibling
SDK and updating both lockfiles. The registry API and index confirm this is the
latest stable non-yanked version. Preserve the SDK Rust backend and the existing
ingester features. Scope is limited to this shared dependency. The SDK metadata
reader requires a single exact zlib stream per binary-format-v4. Check lockfile
diffs, rebuild both SDK worker profiles and run targeted metadata, zlib, workflow
and ingester recovery and provider checks. Budget several minutes for rebuilding
the worker, the full ingester regression suite and downloaded sample checks.

Both lockfiles now resolve a single flate2 1.1.11 with the registry checksum.
The SDK changes touch only the dependency line and its version/checksum lock
entry. The SDK worker was rebuilt in debug and release. The native workspace
all-target check and four-target source graph passed (537 sources and one native
runtime fixture). Metadata and zlib filters passed 24 cases in each feature
configuration. Another 41 workflow, immutable and metadata tests passed.
The two-test debug metadata executable took 25.16 s. An isolated debug rerun
of maximum_metadata_uses_the_exact_minimum_heap_budget exceeded the SDK 15 s
per-test limit. This timing fails the debug time budget despite functional
success. No before/after timing comparison establishes the cause.

The four Go comparison tests spanning nine provider formats, Go streaming
processor parity, the 16-million-terminal rejection case and all four public
imports passed with the new pin. Seven family counts matched the prior table.
Downloaded IPdeny, IPIP and IP2Location IPv4 runs matched production Go again.
Internal review verified the matching dependency pins and features. No SDK
source, database format or compiler version changed.

The isolated optimized maximum-metadata test passed in 2.97 s. The debug
timing exception remains recorded above. The full ingester regression suite
passed 107 library and 17 catalog tests, with 20 library and three integration
tests opt-in. Strict Clippy, formatting and whitespace checks passed. Decision
46A is implemented. Both repositories remain uncommitted pending explicit
checkpoint approval. No production service was touched.

## Closure — 2026-12-15

The user approved commit and push of the validated provider checkpoint after
decision 46A. SDK commit 8fedaef6 supplies the matching compression dependency.
The checks and limits above apply. Live credentialed validation, deployment
and daemon operation are outside this checkpoint. The daemon milestone must
address the 16 GiB retained-generation ceiling before long-running operation.
