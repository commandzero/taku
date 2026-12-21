## Why

Taku users review Resource changes in Git. Compact TOON rows can reduce repeated keys and punctuation while Kibana and Elasticsearch inputs still need tolerant decoding and exact integers.

## What Changes

- Default new projects to deterministic `.toon` files for ordinary Resources. Preserve existing project defaults, existing file paths and Filesystem Projections.
- Provide an explicit, previewable local conversion to TOON. Keep JSON, JSON5 and YAML readable.
- Accept JSON5 syntax and triple-quoted strings independently of storage. Preserve scripts and embedded YAML as values. Continue sending catalog-defined JSON and NDJSON.
- Replace the pinned JSON5 parser only after demonstrating equivalent input compatibility and overflow rejection. No automatic dependency bump.

## Capabilities

### New Capabilities

- `resource-file-storage` — file selection, deterministic TOON encoding and safe conversion.

### Modified Capabilities

- `canonical-resource-payloads` — consistent extended JSON input and safe diagnostics across files and transport.

## Impact

Affects project initialization, Resource discovery and persistence, local conversion, transport decoding, Rust dependencies and fixture coverage. Tools that assume `.json` paths must account for new projects using `.toon`. Application definitions, catalogs, CLI output formats and remote API contracts stay unchanged.
