# SOW-0137 - Ingester telemetry, verification and feed administration

## Status

Status: open

Sub-state: roadmap recorded. Review the measurement and retention contracts before implementation.

## Requirements

### Purpose

Explain feed health, resource consumption and update history across the independent writer and reader.

### User Request

Provide Prometheus metrics, OpenTelemetry metrics, logs and traces, processing timings,
v4 integrity guidance and a dashboard for all feeds. Evaluate a rotating transaction
log using the journal SDK. Keep dependencies current.

### Assistant Understanding

Facts: SOW-0136 introduces independent processes and versioned snapshots. A snapshot
has only the latest attempt and cannot answer historical questions.
Inferences: an operator needs to distinguish unavailable inputs from a stalled writer.
Unknowns: exporter targets, retention, integrity cadence and dashboard design.

### Acceptance Criteria

- Reconcile measurements with controlled updates and their API results.
- Show shared work once in aggregate measurements. Clearly label missing timings.
- Verify that unavailable telemetry destinations cannot stop feed updates.
- Document v4 checks and their cost. Exercise detection against damaged private copies.
- Demonstrate global and per-feed timelines, filters, freshness and error explanations
  with the full catalog. Verify desktop and mobile layouts and stale or missing data.
- Evaluate journal rotation and per-feed queries before choosing persistence.

## Analysis

Sources checked: ingester/src/daemon.rs, daemon/dispatch.rs, daemon/monitor.rs,
daemon/diagnostics.rs and the ingester specification.
Current state: per-service resources and latest feed snapshots. Provider timings
cover whole attempts. Shared batch timings overlap.
Risks: double counting, unbounded labels, blocked updates, sensitive log content
and misleading health indicators.

## Pre-Implementation Gate

Status: blocked

Problem / root-cause model: current snapshots lack history and aggregate measurements.
Evidence reviewed: SOW-0136 trial and the snapshot contract.
Affected contracts and surfaces: both service roles, monitoring routes and admin UI.
Existing patterns to reuse: atomic status publication and bounded diagnostic queue.
Risk and blast radius: preserve the update path during telemetry outages.
Sensitive data handling plan: fixed labels and synthetic inputs. Exclude source URLs,
environment values and raw input.
Implementation plan: verify current stable dependencies and review exporter and
journal choices, then agree instrumentation, integrity and presentation contracts.
Validation plan: compare synthetic successes, errors, retries and recovery with
metrics, traces, logs and the API. Exercise unavailable consumers and rotation.
Artifact impact plan: update operating and testing skills, ingester specification
and README. Split approved deliverables before implementation when needed.
Open-source reference evidence: inspect the journal SDK and OpenTelemetry sources
at the versions chosen during design.
Open decisions: destinations, retention, read access, checks and UI design.

## Implications And Decisions

Keep the two service roles. A trial installation change requires separate approval.

## Plan

Start with timing coverage and observed error classes. Review the integrity
and journal proposals before relying on them for dashboard history.

## Execution Log

### 2026-12-23

Recorded remaining user requests from SOW-0136.

## Validation

Pending implementation.

## Outcome

Planning only.

## Lessons Extracted

Process availability alone does not establish writer progress.

## Followup

Track any approved splits here.

## Regression Log

No regressions recorded.

### 2026-12-24 preliminary findings

- Monitor through the existing API. The writer owns settled attempt counts, bytes and stage durations. Preserve cumulative counters or histogram buckets across scrapes within a process lifetime. Polling only the latest row loses intervening attempts. Count publication once at daemon/dispatch.rs:280–289. Keep individual names in feed details, logs and traces. Use bounded outcome and stage labels in Prometheus.
- The host documents a local OTLP trace receiver and separate Prometheus scraping. No log destination was verified. Keep external delivery optional and test collector failures without changing host monitoring.
- FeedSnapshot::open (store/snapshot.rs:55–94) checks file selection and length. ImmutableReader::open does not validate the page graph (iprange-livedb/src/database.rs:30). Evaluate full SDK validation separately on consistent copies. Distinguish invalid data from incomplete scans. Check membership equality separately from structural checks.
- The local journal SDK checkout declares Rust 1.91 (rust/Cargo.toml:41), above the ingester's 1.89. Verify the published version before adoption. Rotation and retention are separate policies (journal-log-writer/src/log/config.rs:46–106). Indexed snapshot capture requires excluding writes (docs/Indexed-Snapshots.md:33–37). Evaluate ordinary live readers and test rotation while paging. Decide whether diagnostic gaps are acceptable before choosing a queue or durable transaction history.
