#!/usr/bin/env bash
# Everything that CI checks. Run it in the dev shell of flake.nix, which is also what
# CI does: `nix develop --command ci/check.sh`.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

set -x
actionlint
shellcheck ci/check.sh ci/check-deps.sh ci/package-macos.sh packaging/macos/bundle.sh
cargo fmt --all --check
ci/check-deps.sh
# Without the features that the tests add, so a missing feature of a library shows.
cargo check --workspace --lib --locked
cargo clippy --workspace --all-targets --locked -- --deny warnings
cargo test --workspace --locked
