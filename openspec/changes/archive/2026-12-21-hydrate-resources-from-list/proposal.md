# Proposal

## Why

Add and Fetch issue one Read per managed Resource even when List already returns the complete normalized bodies. Remote latency then grows with the inventory size.

## What Changes

- Let catalogs opt a Many List into hydration when its entries are equivalent to Read results.
- Reuse complete entries for Add and grouped Fetch. Verify missing entries individually.
- Bound remaining parallel Reads with the existing project limit and honor serial Operations.

## Capabilities

### New Capabilities

- `resource-hydration` governs reuse of normalized remote results and read scheduling.

## Impact

This affects discovery, transport, the catalog parser, Add and Fetch. Existing catalogs keep their Read behavior unless they opt in. No new dependencies are needed.
