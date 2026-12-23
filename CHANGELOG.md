# Changelog

Notable user-facing changes are recorded here. Taku has no published release yet.

## [Unreleased]

### Added

- New projects store single-file Resources in TOON. Preview conversion of existing projects with `taku migrate --to toon`, then add `--apply` to convert offline.
- JSON-family API inputs accept triple-quoted strings alongside JSON5 comments, with physical record boundaries enforced for NDJSON.

### Fixed

- Keep existing destination filenames during Promotion and reject unrelated files, pending deletions and incompatible identity rules.
- Distinguish Kibana saved objects by type and ID. After updating the Kibana catalog, use `type:id` selectors and fetch again before reconciling.
- Bound parallel Add and Fetch reads by `max_requests`, honor serial Operations and preserve deterministic output.
- Disambiguate colliding Resource filenames during Add while preserving existing files and unique Display Name checks.
- Shorten overlong Resource filenames during Add so long names, such as Kibana Data View titles, fit filesystem limits.
- Reuse Target discovery and resolved credentials across resources in Add and Fetch.
- Reuse Target configuration during Status, Diff and Pull. Pull rechecks baselines and observation bindings before applying changes.
- Round-trip embedded workflow YAML ending in quotes, including files produced by earlier versions.
- Identify the Resource file or NDJSON response line when an integer falls outside Taku's supported JSON range.

- Return a validation error when Promotion explicitly names an unknown Target in a Multi-layout Project or between Single-layout Projects.
- Preserve array elements and sibling fields when inserting values through JSON Pointers in Transformations.
- Remove catalog and Target Sensitive Fields revealed by inbound Resource transformations before output or persistence.
- Exclude Kibana Skill `experimental` and Agent `created_by`/`type` response fields from create and update payloads, including when Resource metadata tracking is enabled.
- Keep bulk Create and Update requests separate when Push falls back from Upsert, so each request uses its configured endpoint and payload.
- Block dependent writes and deletions throughout the Push dependency chain when a prerequisite fails, while continuing independent work.
- Return an I/O error instead of panicking when a data-report output pipe closes.
- Make Status and Diff available immediately after a pending Create returns the new Resource, without another Fetch.
- Report when a remote Push operation succeeds but local persistence fails. Require an explicit new plan before Push can proceed after an operation lacks a recorded local completion.
- Correct the domain glossary to describe parallel scheduling as the default.
- Align CI with Agent + Copilot + Author approval instead of requiring an independent human GitHub review, while retaining trusted-base contract checks and read-only credentials.
- Generate and validate numbered documentation indexes consistently with the adopted repository format while keeping trusted-base checks read-only.
- Reject zero page sizes and page limits in Resource Type Catalogs before contacting the Target.
- Reject invalid frontmatter document filenames when loading Resource Type Catalogs, before a projection tries to use a directory as its document.
- Keep the configured Git Application Source and its usable cache when a replacement fails to clone or validate.

### Added

- Reuse full List responses for multi-resource Add and Fetch in Elasticsearch and Kibana saved objects. Other catalogs can opt in with `operations.list.hydrates: true`.
- Add a configuration-driven live API validator for Taku/resource-control workflows, using declarative suites and real Application/Resource Type Catalogs rather than application-specific harness code. Require explicit mutation opt-in and externally supplied endpoint/auth environment variables; retain projects and reports without cleanup, with 60-second HTTP/CLI timeouts and strict fixture-defined assertions. Live success and complete API compatibility are not yet established; the saved-object absence diagnostic remains a known failure.
- Add offline catalog-driven transport fixtures with independent inbound and create/update/upsert expectations, checked with metadata tracking disabled and enabled.
- License Taku and resource-control under Apache-2.0.

- Manage selected remote Resources through explicit observation, comparison, adoption, promotion, and guarded Push workflows.
- Include Elasticsearch and Kibana Application definitions, with version-qualified Resource Type Catalogs.
- Support namespaced Resources, canonical payloads, directory-local metadata tracking, and filesystem projections.
- Provide positional Resource Paths and dynamic shell completion.
- Add contributor preflight, documentation validation, OpenSpec completion checks, and a shared package version and compiler-support contract.

[Unreleased]: https://github.com/commandzero/taku/commits/main
