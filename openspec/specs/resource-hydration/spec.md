# resource-hydration Specification

## Purpose
Defines when Add and Fetch can reuse complete List responses and how individual Reads preserve observation safeguards and ordering.

## Requirements

### Requirement: List hydration is explicit
Only a Many List with a fallback Read MAY set `hydrates: true` (default false). Normalized entries SHALL match Read, including metadata, Sensitive Field exclusions and guards. Add SHALL reuse an opted-in List only for two or more selected Resources in the same Target, Namespace and Resource Type. Fetch SHALL group managed Resources by Target, Namespace and Resource Type and use at most one paginated List traversal per eligible group.

#### Scenario: Complete results
- **WHEN** multiple managed Resources occur in a hydrating List
- **THEN** Fetch records only selected Resources and their guards without individual Reads
- **AND** Add can persist their normalized bodies without internal guard state

#### Scenario: Ineligible operation
- **WHEN** a Read or a single-result List enables hydration
- **THEN** catalog validation rejects the definition

#### Scenario: List without a fallback Read
- **WHEN** a Resource Type has a Many List and no Read Operation
- **THEN** catalog validation rejects `hydrates: true` before any network request
- **AND** remote listing remains available when hydration is disabled

#### Scenario: Summary collection
- **WHEN** a List omits the flag and the Resource Type has a Read
- **THEN** Add and Fetch use Read for the Resource bodies

### Requirement: Observation retains per-ID safeguards
Fetch SHALL use Read to check a missing managed ID, a single managed Resource or a Deletion Marker. Pending creates SHALL remain local. A List omission alone SHALL NOT establish absence. Duplicate selected identities or incomplete pagination SHALL NOT result in partial cache writes.

#### Scenario: Missing managed Resource
- **WHEN** a hydrating List omits one managed Resource and a Read finds it
- **THEN** Fetch records the Resource as present

#### Scenario: Unavailable bulk access
- **WHEN** the bulk endpoint rejects Fetch or an unrelated entry fails normalization
- **THEN** Fetch falls back to individual Reads for the selected managed IDs

#### Scenario: Ambiguous result
- **WHEN** the same selected Resource appears twice in a List traversal
- **THEN** the operation fails without updating the observation cache

### Requirement: Concurrent Reads preserve ordered results
Add and Fetch SHALL bound simultaneous requests by the Project's `max_requests`, prevent overlapping serial Operations and apply results in deterministic input order.

#### Scenario: Out-of-order completion
- **WHEN** parallel Reads finish in a different order from the selected Resources
- **THEN** reports and local writes remain deterministic
