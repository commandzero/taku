# Design

## Context

A Many response describes a collection shape. It says nothing about which fields are present in each entry. For example, the workflows endpoint lists summaries, while the saved-object export includes a List-only sort field.

## Goals / Non-Goals

Reduce remote round trips without changing the meaning of absence, exposing guard tokens in Git, or modifying Push preflight. Keep the current behavior for catalogs that omit the flag.

## Decisions

A catalog may declare a Many List equivalent to individual Read results after normalization. Add already lists candidate IDs. Fetch groups managed Resources by Target, Namespace and Resource Type, then requests and indexes each eligible collection once. A single managed ID, a missing entry or a Deletion Marker retains Read verification. Pending creates never trigger a Read. Metadata, sensitive fields and guard tokens flow through the existing transport and observation paths. The public List representation still strips internal guard state.

Discovery and authentication are resolved once per Target per invocation. A shared HTTP client keeps connection pools while headers remain request-specific. Indexed workers return results in inventory order. Only the caller changes files and caches.

## Risks / Trade-offs

Bulk requests can return more data than needed. Catalog owners must verify equivalence before opting in, including pagination and metadata. Duplicate identities and pagination failures prevent cache updates. A single failed bulk transformation can involve unselected content, so Fetch can fall back to targeted Reads for isolated diagnostics. A missing entry never proves absence. Disable hydration to recover the individual Read strategy.
