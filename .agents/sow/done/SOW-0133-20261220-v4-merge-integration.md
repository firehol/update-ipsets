# SOW-0133 - Rust merge integration

## Status

Status: completed

Sub-state: Merge integration verified. Parallel comparison follows in SOW-0134.

## Requirements

### Purpose

Build composite feeds from the committed v4 inputs and preserve their history.

### User Request

Proceed to M5 with internal delegation, private validation and no deployment.

### Assistant Understanding

- The approved trigger is a new parent update. Go merge frequency is not the trigger.
- Existing Go implementation and written contract differ on stale exclusions.

### Acceptance Criteria

- Resolve all 13 catalog merges including nested and window inputs and the hidden anonymous dependency.
- Verify union and subtraction membership against independent references, recovery, continuity, idempotence and failure isolation.

## Analysis

- firehol/update-ipsets @ 7865932, pkg/engine/merge_inputs.go lines 154–200 filters additive inputs by health. pkg/engine/feed_body_stage.go lines 483–491 requires eligible bodies and subtraction. The earlier feeds spec lines 335–338 contradicted the integrity and pipeline specs. Decision 55B resolves this.
- configs/firehol/merges/cymru_unassigned.yaml subtracts bogons from fullbogons. firehol_anonymous.yaml consumes anonymous and firehol_proxies. pkg/engine/geoloc_synthetic.go builds anonymous from available GeoIP providers. cleantalk has three windows.
- The Rust M3 daemon excludes the Go health classifier by design (ingester spec line 313).
- firehol/iprange @ 8fedaef6, v4/rust/iprange-livedb/src/membership_query/algebra.rs supports union and exclusion. Named selections can still scan unrelated central ranges. Use individual immutable readers as in ingester/src/store/artifact.rs.

## Pre-Implementation Gate

Status: ready

- Problem and blast radius include stale addresses, missed exclusions, partial publication and duplicate ledger events.
- Preserve all historical inputs and work only in private fixtures. Reuse intent recovery, copy-on-write SDK publication, journaled ledger appends and normalized filtering. No in-place migrations. Retain the original tree for rollback.
- Test long histories, source and ledger hashes, row counts, monotonic clocks, missing or stale input state, interruption and replay. No private inputs, credentials or runtime endpoints in artifacts.
- Update project instructions, specs, test skill and ingester operator guide with verified behavior.

## Implications And Decisions

- 55B approved. Keep enabled stale exclusions with usable committed data and attach a warning identifying the input and health issue. Missing or disabled exclusions block only the affected composition. A follows documented health eligibility for both sides. B reproduces the Go implementation for stale subtraction. Both preserve prior results when required bodies are missing. C uses saved inputs without health filtering, diverging from Go additive behavior.
- 56B approved. Load existing runtime.yaml once at catalog startup. Retain only typed health settings, validate against Go defaults and category rules, never expose parser values or unrelated credentials. No per-lookup reads. Restart to reload.

## Plan

1. Confirm eligibility rules and test against Go and the written specification.
2. Resolve dependency order, hidden GeoIP input and windows. Use committed parent revisions and the existing clock deferral rule.
3. Integrate SDK composition, filtering, publication and crash replay with the single writer.
4. Verify using private fixtures and internal review.

## Execution Log

### 2026-12-20

- Two independent read-only investigations covered Go semantics and SDK performance. No runtime changes.
- Decision 55B implemented in the Rust composition result. Updated config, feeds, integrity, pipeline and ingester specs plus eight operator pages. No Go daemon changes.

## Validation

The Rust composition component passed merge_saved_exclusion_warning with SDK-backed inputs, including first publication and replacement, and strict all-target Clippy.
- Implemented 56B in catalog/health.rs. Startup loads typed defaults and overrides and validates category references. Changing the YAML after startup leaves the existing catalog usable. Fresh startup rejects malformed settings without disclosing values.
- The daemon evaluates committed dependencies after recovery and each source round. Only the daemon drives automatic composition. The source-only catalog pass retains its previous scope.
- Reviewed scratch replay identity, unknown dependencies, blocked nested exclusions and committed metadata checks with internal review. Corrected these before the full suite. Same-failure searches included config, feeds, pipeline, integrity and the eight operator pages.
- Private tests covered the shipped 13-merge graph, archived and failing exclusions, empty subtraction result, nested windows, synthetic GeoIP, process restart, and a crash between durable intent and publication. A restart test initially read the prior stopped status. It now waits for the running phase.
- Offline Go engine tests for ComposeMergeBody, MergeComposition and IntegrityBlockedFeedsAllowsArchivedSubtractive passed against the existing implementation. These are fixture comparisons. No live parallel run or production access.
- Updated project instructions, coding and testing skills, ingester README and specs. No credentials or raw runtime data recorded. No production service changes.

## Outcome

Local implementation verified with 160 Rust tests passed, 24 ignored, strict Clippy, formatting and diff checks.
