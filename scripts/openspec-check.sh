#!/usr/bin/env bash
set -euo pipefail
script_dir=$(cd "$(dirname "$0")" && pwd)
repo_root=${REPO_ROOT:-$(cd "$script_dir/.." && pwd)}
cd "$repo_root"
export OPENSPEC_TELEMETRY=0
[[ "$(openspec --version)" == 1.14.0 ]] || {
  echo 'Install @fission-ai/openspec 1.14.0 before running this check.' >&2
  exit 1
}
# Validate main specs only. Unrelated active changes do not gate this PR.
openspec validate --specs --strict
toolchain=${OPENSPEC_TOOLCHAIN:-$(awk -F '"' '/^channel = / { print $2 }' rust-toolchain.toml)}
rustc_bin=$(rustup which --toolchain "$toolchain" rustc)
staging=$(mktemp -d)
trap 'rm -rf "$staging"' EXIT
gate_source=${OPENSPEC_GATE_SOURCE:-$repo_root/scripts/openspec-check.rs}
"$rustc_bin" --edition 2024 -D warnings "$gate_source" -o "$staging/openspec-check"
"$staging/openspec-check"
