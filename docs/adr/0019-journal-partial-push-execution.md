---
type: Decision
title: "Journal Partial Push Execution"
description: "Journal Partial Push Execution."
generated: { by: openai-codex/gpt-6.2-sol, at: 2026-11-29T04:13:20Z }
---

# Journal Partial Push Execution

Before its first remote mutation, Push will durably record an ignored Push Journal bound to the exact plan, selected input hashes, installed Application definitions, discovered Application Version, selected Resource Type Definitions, and Target. It records each confirmed outcome as execution proceeds. A retry with an identical binding resumes unfinished work and does not repeat confirmed successes, including successful writes whose remote system increments a version on every invocation.

Push records each operation in the journal before sending it to the Target. If an operation still lacks a recorded local completion after Push exits, the next Push for that Environment requires an explicit new plan. The operator reconciles with the Target before using `--new-plan`. If the Target confirmed success and local persistence subsequently failed, Push reports that outcome explicitly.

Any relevant input or binding change prevents resumption and requires an explicit new plan rather than guessing which results remain valid. A completed Push Journal becomes a disposable execution report. The journal supports recovery and audit of one execution attempt; it is neither desired state nor a rollback mechanism.
