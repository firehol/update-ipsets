# Merge Failures

You will learn why merges fail and how to fix them.

## How merges work

A merge feed composes its output from multiple parent feeds:

```
output = union(additive parents) - union(subtractive parents)
```

The `sources` field lists additive inputs. The `exclude` field lists the feeds to subtract. When at least one additive input is eligible, a disabled exclusion or one without a usable saved list blocks publication. The previous result stays in place.

## Missing additive input

When an additive parent has no committed local feed body, the merge cannot compose.

**What you see:** The merge shows `download_failed` or `missing_input` in the admin UI.

**What it means:** The parent feed has never been downloaded or its local data was lost.

**How to fix:** Recheck the missing parent:

```bash
curl -X POST -u "$UPDATE_IPSETS_ADMIN_USER:$UPDATE_IPSETS_ADMIN_PASSWORD" http://localhost:18889/api/v1/admin/feeds/<parent-name>/recheck
```

Once the parent has data, the merge succeeds on its next scheduled run.

If no additive parent is eligible, composition is operationally disabled. An eligible parent with a missing body blocks composition.

## Missing subtractive input

When at least one additive input is eligible, a disabled exclusion or one without a usable saved list blocks publication. The previous result stays in place.

Publishing without a configured exclusion could add addresses that the operator intended to leave out.

An enabled exclusion still removes addresses using its saved list when the feed is archived, unmaintained or failing. The Rust merge result includes a warning identifying the feed and its health issue.

**How to fix:** Recheck or re-enable the missing subtractive parent:

```bash
curl -X POST -u "$UPDATE_IPSETS_ADMIN_USER:$UPDATE_IPSETS_ADMIN_PASSWORD" http://localhost:18889/api/v1/admin/feeds/<exclusion-name>/recheck
```

## Health-excluded input

Archived and unmaintained additive parents are skipped. Enabled exclusions with saved data still apply.

Check the affected parent’s health and the time of its last successful update.

**How to fix:**

1. Check the parent's health in the admin UI
2. If the parent is `archived`, try a manual recheck to see if the upstream has recovered
3. If the parent is permanently dead, consider removing it from the merge configuration

## When a merge is stuck

A merge stays in a failed state when its dependencies are not met. Check all parent feeds:

```bash
curl -s -u "$UPDATE_IPSETS_ADMIN_USER:$UPDATE_IPSETS_ADMIN_PASSWORD" http://localhost:18889/api/v1/admin/feeds | \
  jq '.[] | select(.name | startswith("firehol_")) | {name, health, last_status}'
```

Look for parents that are `unavailable`, `archived`, or showing download errors. Fix the parent feeds first — the merge recovers automatically on its next scheduled run.

## Forcing a merge run

After fixing parent feeds, trigger the merge immediately:

```bash
# Recheck the merge (recomposes from current parent data)
curl -X POST -u "$UPDATE_IPSETS_ADMIN_USER:$UPDATE_IPSETS_ADMIN_PASSWORD" http://localhost:18889/api/v1/admin/feeds/<merge-name>/recheck
```

Or trigger all due work:

```bash
curl -X POST -u "$UPDATE_IPSETS_ADMIN_USER:$UPDATE_IPSETS_ADMIN_PASSWORD" http://localhost:18889/api/v1/admin/run
```

## Checking merge composition

The admin API shows the current composition state for each merge:

```bash
curl -s -u "$UPDATE_IPSETS_ADMIN_USER:$UPDATE_IPSETS_ADMIN_PASSWORD" http://localhost:18889/api/v1/admin/feeds/<merge-name> | \
  jq '.merge_included, .merge_subtracted, .merge_excluded'
```

This shows which additive parents are currently included, which subtractive parents are applied, and which additive parents are excluded because they are disabled, archived, unmaintained, or missing a local feed body.
