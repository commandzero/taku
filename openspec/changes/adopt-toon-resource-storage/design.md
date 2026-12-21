# Design

## Context

Resource files and transport currently share a pinned JSON5 parser. Only local storage rewrites triple quotes, using delimiter searches that cannot distinguish comments from strings. The parser bump in PR #69 rounds oversized integers before Taku can reject them. Changing the file extension alone cannot address that failure.

Four untracked-metadata examples from the offline transport suite took 29 TOON lines versus 62 pretty JSON lines with tq 0.5.0. This illustrates the opportunity, not a guarantee for projected directories or arbitrary data. A row insertion also changes the table count.

## Goals / Non-Goals

Keep Git changes local, make input compatibility independent of the writer and preserve exact Resource semantics. Leave Application and catalog YAML, projections, CLI envelopes, transport bundling and identity policies alone. Do not parse entire Console sessions, preserve syntax comments as data or introduce a new script projection.

## Decisions

### Separate decoding from persistence

Use the existing Canonical Resource value as the boundary. Route JSON-family file reads, Resource and Version Endpoint responses and embedded JSON through a shared decoder. Split NDJSON before decoding. Keep the existing per-caller error policies, including Version Endpoint fallback. Track original offsets across rewriting and expose only safe categories and locations remotely.

Replace delimiter searches with a lexical pass that tracks ordinary quotes, escapes, line and block comments and triple-double-quoted literals. In a triple literal the next triple delimiter closes it. Encode the enclosed text with a JSON string serializer, preserving backslashes and whitespace. Never rescan decoded strings except at configured embedded JSON pointers. Leave ordinary JSON5 grammar to the pinned parser initially. Regex comment stripping would corrupt URLs and script text.

Use a compatibility corpus to replace the direct json5 dependency. Evaluate a maintained tokenizer or token-aware normalization to strict JSON plus serde_json. Reject integer overflow on original decimal and signed hexadecimal tokens before conversion, keeping fractional and exponent forms distinct. A post-parse float check cannot recover a rounded integer. Require parity on existing valid inputs and diagnostics before removing the pin. If parity fails, retain the pin and record the unresolved cases rather than narrowing syntax.

### Choose one deterministic TOON profile

Evaluate tq-toon as a Rust library against the workspace minimum compiler, dependency graph and numeric corpus. Avoid a runtime CLI requirement. Sort object keys recursively, keep array order, use two spaces, comma delimiters and tabular arrays for uniform scalar rows. Disable dotted-key expansion and key folding. Quote ambiguous strings, escape embedded line breaks and require strict table counts. For example, a change to one enabled flag changes one row.

```toon
id: routes
rules[2]{enabled,name}:
  true,audit
  false,metrics
```

Check decoded equivalence before replacing a file, including numeric types where relevant to diffing. Test integral floats, negative zero, large exponents and strings resembling numbers. Reject unsupported representations explicitly. Keep semantic comparison and Observed State independent of serialization. Resolve existing paths before deriving new names, including during Adopt and Pull.

### Convert by explicit request

Proposed interface is `taku migrate --to toon` for preview and `taku migrate --to toon --apply` for execution. Inventory ordinary files across the project offline. Warn that comments and original formatting outside values disappear. Skip projections, markers and already converted files. Reject symlinks, pending Push recovery, duplicate identities, occupied paths and concurrent changes. Stage and verify all outputs before replacement. Keep recoverable originals and a local transaction record until file moves, path references and the project default are committed. Roll back on failure and recover interrupted work before another mutation. Never reset the observed baseline to edited content.

## Risks / Trade-offs

Tabular changes may touch headers and multiline strings become escaped. Retain current projection choices and measure representative diffs before rollout. Older clients may overlook TOON files, so document the minimum reader version and require teams to upgrade readers before conversion. For rollback after success, restore the pre-conversion project snapshot including local edits and path bindings before using an older client.

## Implementation verification

- The tq-toon 0.3.0 trial compiled on Rust 1.89 but enabled arbitrary-precision serde_json numbers throughout the workspace. Numeric YAML catalog fields then decoded as maps. The selected toon-format 0.7.0 library disables CLI features. Its strict decoder needs a precheck for oversized bare integers that can otherwise become strings.
- The shared decoder checks integer literals before JSON5 conversion. Strict serde_json fails the compatibility corpus on comments, identifier keys, single quotes and hexadecimal values. Keep json5 1.3.3 for the remaining grammar until a compatible replacement passes the same corpus. This change does not apply PR #69.
- The routes fixture renders in four TOON lines versus thirteen pretty JSON lines. A flag edit changes one row. The transport fixture suite runs both tracked and untracked Canonical Resources through TOON before outbound assertions.
- Conversion uses same-filesystem hard links for exclusive publication. It retains originals in a local recovery directory until all changes are published. Status compares the same observed values across conversion. The live harness selects JSON explicitly for its existing JSON path assertions.
