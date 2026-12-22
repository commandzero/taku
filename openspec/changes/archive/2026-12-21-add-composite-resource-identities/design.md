# Design

## Context

A Resource ID indexes observations and selects Resources throughout the lifecycle. Filesystem grouping can change independently. ADR-0029 already separates API identity from canonical state.

## Goals and scope

Give each saved object one stable CLI ID within its Space. Preserve existing wire bodies, filenames and the behavior of catalogs without composite identities. Leave the handling of absent-object HTTP errors unchanged.

## Decisions

Keep `id.pointer` as the primary wire field and declare ordered `id.pointers` for the compound key. Use distinct top-level strings because Deletion Markers retain those parameters. Require universal identity and direct component fields. Reject map bundling because it cannot express repeated wire IDs. Percent-encode each component before joining with colons so both literal delimiters and percent signs survive. Compare requested and returned composite identities even on Many reads.

The embedded catalog declares `[/type, /id]` for saved objects. A directory pointer only affects paths. Type-scoping every directory would silently change unrelated catalogs.

## Migration and risks

After updating Kibana, use canonical selectors such as `config:9.4.2`. Read old files and markers using their original fields. Normalize legacy IDs in memory without rewriting desired files or weakening guards. Run Fetch to refresh observations under the new keys. Review outstanding deletion guards before upgrading, since canonical hash changes can produce a safe conflict. Resolve that conflict only after reviewing the remote object.
