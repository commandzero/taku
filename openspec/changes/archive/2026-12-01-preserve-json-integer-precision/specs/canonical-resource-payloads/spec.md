## ADDED Requirements

### Requirement: JSON Resource integer literals are exact within the supported range

Taku SHALL decode integer literals exactly in JSON and JSON5 Resource files and JSON and NDJSON Resource response bodies when the value is between `i64::MIN` and `u64::MAX`, inclusive. Taku SHALL reject an integer literal outside that range with a parse error identifying the Resource file or response location.

#### Scenario: A Resource file contains a supported boundary integer

- **WHEN** a local JSON or JSON5 Resource file contains either supported integer boundary
- **THEN** decoding yields that exact integer value

#### Scenario: A Resource file contains an out-of-range integer

- **WHEN** a local JSON or JSON5 Resource file contains an out-of-range integer literal
- **THEN** decoding fails and the diagnostic identifies the Resource file and reports the numeric range error

#### Scenario: A Resource response contains a supported boundary integer

- **WHEN** a JSON or NDJSON Resource response contains either supported integer boundary
- **THEN** decoding yields that exact integer value

#### Scenario: A Resource response contains an out-of-range integer

- **WHEN** a JSON or NDJSON Resource response contains an out-of-range integer literal
- **THEN** decoding fails and the diagnostic identifies the response and reports the numeric range error
- **AND** an NDJSON diagnostic identifies the physical line containing the value
