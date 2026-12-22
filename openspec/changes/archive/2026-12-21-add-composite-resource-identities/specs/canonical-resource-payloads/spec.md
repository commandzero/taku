## ADDED Requirements

### Requirement: Composite Resource IDs preserve wire identity
A Resource Type MAY declare ordered `id.pointers` for a universal ID. The system SHALL require at least two distinct top-level string fields ending with the wire `id.pointer`, reject reserved, sensitive or metadata components, and reject map bundles for such types. Catalogs without this declaration SHALL retain single-field identity independently of directory placement.

#### Scenario: Invalid components
- **WHEN** a catalog declares an identity field overlapping tracked metadata
- **THEN** the application is rejected before observation

### Requirement: Composite IDs identify Resources across operations
The Resource ID SHALL join the individually percent-encoded UTF-8 components with colons, preserving unreserved characters. Exact selection, completion, observations and Deletion Markers SHALL use this composite ID. Templates SHALL substitute the original API ID for `{id}`. The built-in Kibana saved_objects type SHALL use `[/type, /id]`.

#### Scenario: One wire ID across two types
- **WHEN** a Space exports config and config-global objects both with API ID 9.4.2
- **THEN** the two Resources have independent IDs and observations under `config:9.4.2` and `config-global:9.4.2`
- **AND** reads, imports and deletes use the original type and ID

#### Scenario: Separators in components
- **WHEN** a dashboard has wire ID `a:b%20`
- **THEN** its canonical Resource ID is `dashboard:a%3Ab%2520`

#### Scenario: Existing desired state
- **WHEN** a legacy file or Deletion Marker carries the original wire ID and all identity fields
- **THEN** inventory derives the composite ID without writing the file or changing the guard
- **AND** it rejects conflicting or incomplete identity fields

#### Scenario: Wrong response
- **WHEN** a targeted read returns an object of a different type with the same wire ID
- **THEN** normalization reports a Transformation Conflict and does not record the returned object

#### Scenario: Catalog upgrade with cached wire IDs
- **WHEN** a project updates from single-field to composite identity
- **THEN** Fetch discards observations indexed under the old identity scheme, even for a partial selection
- **AND** Remove rejects a stale cache binding before changing any selected Resource
