# Proposal

## Why

Kibana can export multiple Saved Object types with the same API ID within one Space. List rejects these objects as duplicates and Fetch can overwrite an observation with another type's content.

## What Changes

- Add ordered identity components to Resource Types that declare them.
- **BREAKING** After updating the built-in Kibana catalog, select Saved Objects by their encoded type and ID. Keep existing files readable using the wire fields.
- Keep each object's original type and ID in request templates, imports and deletes.

## Capabilities

### Modified Capabilities

- `canonical-resource-payloads` gains composite Resource IDs independent of directory layout and wire identity.

## Impact

Catalog validation, response normalization, inventory, marker loading, completion and request construction are affected. Projects using the previous catalog retain its behavior until they update.
