# Design

## Context

The JSON decoding paths deserialize into `serde_json::Value`. json5 1.3.3 reports an error for an integer that the current representation cannot hold. json5 1.3.8 converts those untyped integers to floating point during deserialization, before Taku can inspect them.

## Goals

- Preserve the exact numeric value of supported integer literals.
- Report out-of-range values with enough context to find the input.

## Decisions

Pin the existing parser in the library manifest. Its current behavior enforces the agreed range on all call sites without a second parser or token scan. Keep the package lock in use for CI and normal application builds.

Keep the parser cause and add the file path for local JSON Resource errors. For remote responses, report the parser position for JSON or physical line for NDJSON. Recognize known numeric overflow errors and report a fixed range message. Other remote parse errors use a generic message. Remote diagnostics omit parser-provided text and the response body.

## Trade-offs

Upgrading the parser requires verifying that the selected version or replacement applies the same range rule before any floating-point conversion. Arbitrary-precision values would require a separate end-to-end storage and API compatibility decision.
