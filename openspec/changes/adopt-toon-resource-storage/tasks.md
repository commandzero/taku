# Tasks

## 1. Lock down input behavior

- [x] 1.1 Build a compatibility corpus covering existing JSON5 syntax, comments, URLs, triple quotes, escaped literals, embedded YAML, scripts, malformed input and signed decimal and hexadecimal boundaries.
- [x] 1.2 Share lexical normalization and source positions across local files, Version Endpoints, embedded JSON and Resource responses. Verify NDJSON framing, fallback and redacted diagnostics with mock responses.
- [x] 1.3 Compare the replacement decoder against the corpus and pinned parser. Remove the direct json5 dependency and update the lockfile only after parity and exact integer tests pass. Record blockers if the pin remains necessary.

## 2. Add deterministic TOON persistence

- [x] 2.1 Verify the Rust codec on 1.89.0 and inspect transitive dependencies. Test strict numeric handling, dotted keys, Unicode, empty collections, malformed tables and ambiguous strings.
- [x] 2.2 Implement the TOON profile, checked round trips and safe file replacement. Add golden files for uniform records and compare one-cell edits, insertions and repeat writes.
- [x] 2.3 Add project default selection, discovery and path resolution. Exercise Pull, Adopt, List, Status, Diff and Push in both layouts, with Namespaces, mixed extensions, metadata, markers and projections.
- [x] 2.4 Compare JSON and NDJSON requests, including multipart bundles, across storage formats using offline transport fixtures. Verify embedded script content byte for byte.

## 3. Migrate and validate

- [x] 3.1 Implement offline preview and explicit apply with collision checks, staging, path binding updates and recovery. Cover help and completion.
- [x] 3.2 Test dirty and clean Resources, repeated conversion, mid-write interruption, rollback, occupied destinations and pending Push recovery. Verify zero network requests and no new sync actions.
- [x] 3.3 Document defaults, reader upgrades, migration warnings and recovery. Record representative line counts and diffs and update the changelog.
- [ ] 3.4 Run locked workspace checks, full preflight and minimum compiler preflight. Synchronize specs and archive only after acceptance scenarios pass.
