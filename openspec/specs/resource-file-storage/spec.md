# resource-file-storage Specification

## Purpose

Keep Resource files compact and stable in Git while preserving the same Canonical Resource across file formats and API operations.

## Requirements

### Requirement: Project defaults govern new single-file Resources

Taku SHALL initialize new projects with `resource_format: toon` in project configuration. An absent setting SHALL retain the legacy JSON default. Taku SHALL discover TOON, JSON, JSON5, YAML and YML files together and retain an existing Resource's format on ordinary writes.

#### Scenario: New project pulls or adopts a Resource
- **WHEN** Pull or Adopt creates an ordinary Resource under the TOON default
- **THEN** the normal layout, Namespace and filename rules produce a file with the `.toon` extension
- **AND** List, Status, Diff and Push resolve its identity from the Resource Object

#### Scenario: Existing project upgrades
- **WHEN** the project lacks the setting and contains mixed supported formats
- **THEN** new ordinary files use `.json` and refreshing existing Resources preserves their extensions
- **AND** two files claiming the same Resource identity produce a conflict regardless of extension

#### Scenario: Special paths
- **WHEN** the default is TOON
- **THEN** Filesystem Projections retain their directory layouts and deletion markers retain their existing YAML representation

### Requirement: TOON serialization is stable and lossless

Taku SHALL preserve the Canonical Resource including identity, tracked metadata, ordered arrays, empty collections, nulls, strings and numeric values. It SHALL produce deterministic UTF-8 with LF endings and a final newline. It SHALL reject lossy conversions before replacing files.

#### Scenario: Compact repeated records
- **WHEN** a Resource contains a nonempty array of objects sharing the same nonempty set of scalar fields
- **THEN** the writer emits one tabular header and one physical row per object
- **AND** changing one scalar without changing the table shape changes only that row
- **AND** writing an equivalent object with different input key order produces identical bytes

#### Scenario: Exact values survive storage
- **WHEN** a Resource includes `"001"`, `"true"`, multiline script text, empty objects and arrays, -9223372036854775808 and 18446744073709551615
- **THEN** reading its TOON representation restores the strings verbatim, collection types and exact integer values
- **AND** a subsequent Push uses the same catalog-defined payload as the original Resource

#### Scenario: Numeric overflow or malformed table
- **WHEN** a TOON file contains -9223372036854775809, 18446744073709551616 or a row count inconsistent with its header
- **THEN** Taku rejects the file with its path and the error category before any remote mutation

### Requirement: Conversion is explicit and local

Taku SHALL offer project-wide conversion to TOON with a read-only preview and explicit apply. Conversion SHALL preserve semantic changes, Resource bindings and synchronization status without network access. It SHALL identify source formatting and comments that will be discarded.

#### Scenario: Preview and apply
- **WHEN** a user previews conversion of a mixed project
- **THEN** the report lists source and destination paths, the default change and warnings without modifying files
- **WHEN** the user applies a valid conversion
- **THEN** converted files replace their originals, the project default becomes TOON and a repeated conversion has no work
- **AND** clean Resources stay clean and local edits remain pending without creating remote deletes or creates

#### Scenario: Unsafe conversion
- **WHEN** any destination exists outside the conversion plan, a source is invalid, identity is ambiguous or round-trip validation fails
- **THEN** Taku reports the affected paths and leaves all originals and project configuration unchanged
