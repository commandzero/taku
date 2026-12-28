---
type: Guide
title: Contributing
description: Local validation, PR conventions, and OpenSpec completion checks.
generated: { by: openai-codex/gpt-6.3-astra, at: 2026-12-26T03:03:32Z }
---

# Contributing

Install the toolchain from `rust-toolchain.toml`, Rust 1.89.0 for minimum-compiler checks, ShellCheck, actionlint 1.7.12, OKF 0.2.7, and OpenSpec 1.14.0. OpenSpec is external authoring tooling; the application has no JavaScript build.

```sh
rustup toolchain install 1.97.1 --profile minimal --component rustfmt --component clippy
rustup toolchain install 1.89.0 --profile minimal
cargo install okf --version 0.2.7 --locked
go install github.com/rhysd/actionlint/cmd/actionlint@v1.7.12
bun install --global @fission-ai/openspec@1.14.0
bash scripts/preflight.sh
bash scripts/preflight.sh msrv
```

Use `docs` mode for documentation-only changes and `code` for Rust and validation-tool changes. The default `all` runs both. Ordinary tests use local temporary projects and mock servers; live validation is a separate, explicit opt-in, not evidence supplied by preflight. Follow the [recommended live API validator](../../README.md#configuration-driven-api-validation), not the legacy `live_elastic` tests: the latter perform automatic DELETE cleanup and must not be run. Do not use a blanket command to run all ignored tests.

Keep the installed tools on PATH, including the Go and Bun global binary directories. CI uses the runner's npm to install the same pinned OpenSpec CLI.

The Validate workflow reports all PR checks on the `pull_request` test merge commit. It runs when a PR opens, synchronizes, reopens, becomes ready for review, or is edited. An edit reruns the contract against the latest title, body, and target; it also reruns code checks so the latest run covers a retargeted merge commit and cannot replace a failing code check with a skipped one. GitHub's fork and Dependabot workflow rules apply to the entire PR workflow. [GitHub Actions PR events](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#pull_request)

PR approval requires Agent + Codex + Author review. The agent validates the implementation. Codex must review the current PR head on GitHub. Address all actionable findings and obtain a new Codex review after pushing fixes. The author decides whether to approve and merge. This includes workflow, toolchain, preflight and contract-helper changes. No independent human reviewer or non-author GitHub `APPROVED` review is required. Agents still need explicit authorization to merge into `main` or publish a release.

The PR jobs use contents/read permissions, no repository secrets, no shared dependency cache, and checkout without persisted credentials. The contract runs in a separate job and copies the toolchain file and gate scripts from the event's base SHA into runner temporary storage. It accepts the legacy helper names during rollout and fails if required base inputs are missing. An optional base `docs-index.sh` is copied when present. The merge checkout supplies documentation and OpenSpec data.

A PR that updates the gate helpers is still evaluated with its base's helper versions. Before author approval, run local preflight with the proposed helpers and complete agent validation and Codex review. Land trusted gate changes separately from dependent release PRs and synchronize those PRs with the updated base. During the migration, an older base can still start its previous `pull_request_target` workflow.

## Local equivalents for hosted validation

Use Sideswipe (macOS), Ironhide (Linux), or Smokescreen (Windows or WSL) with the installed tools. Preflight selects the configured Rust toolchain ahead of any system Cargo, Rust compiler, or Clippy.

| Validate job | Safe local equivalent |
| --- | --- |
| `preflight` | `bash scripts/preflight.sh code` for formatting, lint, workflow and script checks, locked workspace tests, and gate tests. |
| `minimum compiler` | `bash scripts/preflight.sh msrv` for the locked workspace suite on Rust 1.89.0. |
| `PR contract` | Run the base-snapshot check below using the PR's base SHA and current title and body. |
| `main preflight` | `bash scripts/preflight.sh all` followed by `bash scripts/preflight.sh msrv`. |

To replay the PR contract, start in a clean checkout of the candidate integrated with its actual PR base. Set `BASE_REF` to the base SHA, and export `PR_TITLE` and `PR_BODY` with the metadata you plan to submit. Use the pinned OKF and OpenSpec versions listed above.

```bash
(
  set -euo pipefail
  export BASE_REF PR_TITLE PR_BODY
  export REPO_ROOT="$PWD"
  gates=$(mktemp -d)
  trap 'rm -rf "$gates"' EXIT
  git cat-file -e "$BASE_REF:.github/workflows/validate.yml"
  git cat-file -e "$BASE_REF:scripts/preflight.sh"
  git show "$BASE_REF:rust-toolchain.toml" > "$gates/rust-toolchain.toml"
  pr_gate=pr-check.sh
  docs_gate=docs-check.sh
  openspec_gate=openspec-check
  if ! git cat-file -e "$BASE_REF:scripts/$pr_gate" 2>/dev/null; then
    pr_gate=check-pr.sh
    docs_gate=check-docs.sh
    openspec_gate=check-openspec
  fi
  for file in "$pr_gate" "$docs_gate" "$openspec_gate.sh" "$openspec_gate.rs"; do
    git show "$BASE_REF:scripts/$file" > "$gates/$file"
  done
  if git cat-file -e "$BASE_REF:scripts/docs-index.sh" 2>/dev/null; then
    git show "$BASE_REF:scripts/docs-index.sh" > "$gates/docs-index.sh"
  fi
  OPENSPEC_TOOLCHAIN=$(awk -F '"' '/^channel = / { print $2 }' "$gates/rust-toolchain.toml")
  export OPENSPEC_TOOLCHAIN OPENSPEC_GATE_SOURCE="$gates/$openspec_gate.rs"
  bash "$gates/$docs_gate"
  bash "$gates/$pr_gate"
)
```

Use the [native release smoke procedure](releases.md#local-archive-smoke-test) for package and extracted CLI verification. GitHub controls event dispatch, fork-run approvals, check association, and Dependabot PR creation. Local preflight cannot verify a hosted Codex review. The Cargo and GitHub Actions Dependabot schedules are weekly.

Both packages inherit one version and compiler policy. Keep application builds locked. Run the minimum compiler separately; optional feature combinations need new checks if package features are introduced. The library remains reusable, but neither package publishes to a registry today.

Use Conventional Commit PR titles with `feat`, `fix`, `docs`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, or `revert`. Add `!` and explain migration when the public contract breaks. Squash coherent changes into main; preserve historical commits. Add notable user effects to the changelog, keeping empty categories out.

## Configuration-driven validation

Keep API scenarios declarative. The generic [live harness](../../tests/live_api.rs) validates Taku/resource-control workflows through Application definitions, Resource Type Catalogs, direct HTTP observations, and the compiled CLI. Extend YAML fixtures rather than adding application-specific harness code; no legacy suite-format compatibility is required. The [live fixture guide](../../tests/fixtures/live/fixture-guide.md) defines the current schema and safety contract.

The Elastic suite requires Elasticsearch/Kibana 9.4 with Agent Builder enabled. Externally supply `LIVE_ES_URL`, `LIVE_ES_AUTHORIZATION`, `LIVE_KB_URL`, and `LIVE_KB_AUTHORIZATION` in the process environment, never in secret files. A live invocation requires `TAKU_LIVE_SUITE`, an already-existing `TAKU_LIVE_ARTIFACTS` directory, and exactly `TAKU_LIVE_ALLOW_MUTATIONS=1`. Every HTTP request and CLI invocation is bounded to 60 seconds. Review fixtures and catalogs before granting access: the guardrails are not a security sandbox. Projects, reports, and remote resources remain after success or failure; there is no automatic cleanup.

Use the narrowly selected command in the root README. The `elastic.yaml` fixture covers pipeline create/update, a unique Kibana space, and skill/agent create/update. The separate `saved-objects.yaml` fixture is an honest known-failure diagnostic for fresh saved-object absence detection; preserve strict expectations rather than turning an unexpected response into a pass. Record the actual product versions, suite, and retained report when reporting results. Acquisition, create, update, and no-op coverage must be established by the authored steps and assertions; passing a suite is not complete API compatibility certification.

Run offline transport contracts without service credentials:

```sh
cargo test -p resource-control --locked catalog_fixtures -- --nocapture
```

The [offline suite](../../crates/resource-control/tests/fixtures/transport/suite.yaml) uses suite-relative catalogs and independent literal expectations for inbound data and create/update/upsert payloads, checking each declared write with metadata tracking both off and on. Set `TAKU_TRANSPORT_SUITE` to select an alternative suite. These checks do not establish live server compatibility.

When editing documentation in `docs/`, preserve existing metadata fields and update `generated.by` and `generated.at` to the actual editor and UTC edit timestamp. Follow the [bundle rules](bundle.md); regenerate indexes only when concept additions, renames, titles, or descriptions require it.

## OpenSpec completion

Every PR body contains `OpenSpec: none` or `OpenSpec: change-id, another-id`. List changes implemented by the PR even when their artifacts were committed earlier. Reviewers must check the association and any no-delta explanation.

CI selects touched active and archived change paths from both sides of the merge-base diff, then adds explicitly associated IDs. Unrelated active changes do not block the PR. Selected changes must have one archive, completed tasks, and synchronized requirements and scenarios. Added and modified requirement blocks must match main specs after whitespace normalization. Removed requirements must be absent; renamed requirements must remove the old name and retain the new name. Put changed text for a renamed requirement under MODIFIED Requirements as well. Main spec edits outside requirement blocks are currently unsupported; keep explanatory text stable while changing the requirement and scenario contract.

A change without spec deltas needs `no-spec-deltas.md` in its archive explaining why no contract changes. The checker confirms its presence; the reviewer confirms its reasoning. Validation alone does not constitute that review.

```sh
BASE_REF=origin/main OPENSPEC_CHANGES=my-change bash scripts/openspec-check.sh
```

With `BASE_REF`, the gate checks committed HEAD state against the merge base. Without it, local preflight checks working-tree changes against HEAD, including untracked files. `OPENSPEC_CHANGES` adds IDs in either mode. Set `CHECK_ALL_ARCHIVES=1` to check all archives against current specs, useful for this initial adoption but not a permanent gate once later changes supersede old requirements.

After the workflow lands and each context has a successful normal PR run, a repository maintainer can edit the existing `main` protection under GitHub Settings → Branches or the applicable ruleset under Settings → Rules → Rulesets. Add the exact contexts `preflight`, `minimum compiler`, and `PR contract` from the Validate workflow with GitHub Actions as the source. Preserve existing rules and required contexts. Confirm the three checks are attached to the current PR merge commit, including after a title/body edit and on a fork PR. This is a separate settings change. Before approving a merge, the author must inspect these results, the agent’s validation, and the Codex review of the current PR head.

See [bundle rules](bundle.md) for documentation validation and [release policy](releases.md) for compatibility and distribution.

## Shared standards

Agents use the repo-man skill and the repository policies documented here when contributing. The repository adopts the audit remediation rules documented here; this does not change draft status in any external standards bundle.
