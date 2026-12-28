#!/usr/bin/env bash
set -euo pipefail
script_dir=$(cd "$(dirname "$0")" && pwd)
repo_root=${REPO_ROOT:-$(cd "$script_dir/.." && pwd)}
cd "$repo_root"
if [ "${1:-}" = rust-lint ]; then
  exec bash scripts/rust-lint.sh
fi

# Modes keep docs-only PRs cheap while sharing exactly the same local commands.
mode=${1:-all}
case "$mode" in
  all|code) toolchain=$(awk -F '"' '/^channel = / { print $2 }' rust-toolchain.toml) ;;
  docs) ;;
  msrv)
    minimum=$(awk -F '"' '/^rust-version = / { print $2 }' Cargo.toml)
    toolchain="$minimum.0"
    ;;
  *) echo 'Usage: bash scripts/preflight.sh [all|rust-lint|code|docs|msrv]' >&2; exit 2 ;;
esac

if [[ "$mode" != docs ]]; then
  cargo_bin=$(rustup which --toolchain "$toolchain" cargo)
  export PATH="${cargo_bin%/*}:$PATH"
fi

if [[ "$mode" == all || "$mode" == code ]]; then
  cargo fmt --all -- --check
  shellcheck scripts/*.sh
  actionlint
  for script in scripts/*.sh; do bash -n "$script"; done
  gate_source=${OPENSPEC_GATE_SOURCE:-$repo_root/scripts/openspec-check.rs}
  rustfmt --edition 2024 --check "$gate_source"
  bash scripts/rust-lint.sh
  export CARGO_BUILD_WARNINGS=deny
  cargo test --workspace --locked
  if [[ ${SKIP_GATE_TESTS:-0} != 1 ]]; then
    staging=$(mktemp -d)
    trap 'rm -rf "$staging"' EXIT
    rustc --edition 2024 -D warnings --test "$gate_source" -o "$staging/tests"
    "$staging/tests"
  fi
fi
if [[ "$mode" == all || "$mode" == docs ]]; then
  bash "$script_dir/docs-check.sh"
  bash "$script_dir/openspec-check.sh"
fi
if [[ "$mode" == msrv ]]; then
  cargo test --workspace --locked
fi
