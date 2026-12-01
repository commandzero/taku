# Proposal

## Why

Taku passes Resource data from local files and API responses through JSON5 decoding. Newer json5 versions can round an out-of-range integer before Taku sees the value, allowing an altered Resource value to be stored or sent to an API.

## What Changes

- Require exact decoding of integer literals in the inclusive range from `i64::MIN` to `u64::MAX` and report a parse error outside it.
- Include the Resource file path or API response location in parse errors.
- Keep json5 at 1.3.3 and exercise both range boundaries through the Resource file and response decoding paths.

## Capabilities

### New Capabilities

### Modified Capabilities

- `canonical-resource-payloads` gains a requirement for exact integer decoding across Canonical and Wire Representations.

## Impact

Local JSON and JSON5 Resource files and JSON and NDJSON response bodies retain their existing integer range. Out-of-range input receives clearer diagnostics. The dependency version remains at the release that enforces the range.
