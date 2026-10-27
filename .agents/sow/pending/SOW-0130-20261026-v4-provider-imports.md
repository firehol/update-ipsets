# SOW-0130 - Provider mapping imports for the Rust ingester

## Status

Status: open

Sub-state: tracked separately by approved decision 28A; not implementation-ready.

## Requirements

### Purpose

Define and implement ingestion of the nine ASN/geolocation provider inputs, preserving their mapping/context meaning rather than converting them silently into ordinary membership feeds.

### User Request

Decision 28A places provider imports outside M2 ordinary/static/internal/artifact IP-feed coverage.

### Acceptance Criteria

- Inventory each provider format and required credentials without recording secrets.
- Obtain approval for mapping storage, output identities and unavailable-source behavior.
- Verify representative provider mappings against the existing Go pipeline and the approved SDK contract.

## Analysis

Public sources live under configs/firehol/sources/asn and geolocation. Formats include MMDB, CSV, TSV and archive-based country data. No provider implementation or runtime credentials were inspected for this tracking entry.

## Pre-Implementation Gate

Status: needs-user-decision

Mapping/output design is intentionally not yet selected: M2 decision 28A separated this work. Before implementation, inspect existing Go provider callers and SDK typed mapping surfaces, document contracts and resource bounds, and obtain approval for the concrete design and validation plan. Do not silently treat these catalog entries as membership lists or include them as M2 successes.

## Plan

After the ordinary-feed milestone, analyze provider contracts and present the concrete design gate. Preserve all existing production provider data.

## Validation

Tracking only; no implementation or validation claim.

## Outcome

Pending.
