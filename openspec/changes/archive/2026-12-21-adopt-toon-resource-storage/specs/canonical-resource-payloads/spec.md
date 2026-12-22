## ADDED Requirements

### Requirement: Extended JSON input is independent of storage

Taku SHALL retain accepted JSON5 input syntax and support triple-double-quoted strings in JSON and JSON5 Resource files, JSON Resource responses, Version Endpoint responses and configured embedded JSON values. Taku SHALL apply the same syntax within each nonblank physical NDJSON record. It SHALL preserve the existing exact integer range and reject overflow before floating-point conversion.

#### Scenario: Comments and multiline content
- **WHEN** an input contains line and block comments, single-quoted strings, unquoted keys, trailing commas, hexadecimal integers and a triple-quoted script
- **THEN** Taku discards syntactic comments and decodes the same values as equivalent strict JSON
- **AND** the script retains its line breaks, indentation, quotes, backslashes and comment text

#### Scenario: Delimiters in data
- **WHEN** an ordinary string contains a URL, escaped quotes or comment delimiters, or a comment contains triple quotes
- **THEN** Taku respects string and comment boundaries without changing the string value or starting a multiline literal inside a comment

#### Scenario: NDJSON framing
- **WHEN** a triple-quoted string crosses physical lines in NDJSON
- **THEN** Taku rejects the incomplete record at its original physical line, counting skipped blank lines
- **AND** escaped newlines inside a single record remain valid

#### Scenario: Invalid or sensitive input
- **WHEN** decoding encounters an unterminated comment or string or an out-of-range integer after normalization
- **THEN** local errors identify the file and remote Resource errors identify the original JSON position or NDJSON line with a safe error category
- **AND** remote diagnostics omit response excerpts and untrusted parser messages
- **AND** no partially decoded Resource collection is persisted

#### Scenario: Storage syntax stays local
- **WHEN** Push prepares a Resource read from TOON whose script contains comments and newlines
- **THEN** it sends valid catalog-selected JSON or NDJSON with the script encoded as a string, preserving any configured multipart framing
- **AND** the request contains no TOON framing or triple-quoted string delimiters outside JSON strings
