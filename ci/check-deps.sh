#!/usr/bin/env bash
# Checks the dependency rules between the crates of the workspace. The rules are in
# ci/check-deps.jq.
#
# Usage: ci/check-deps.sh [path/to/Cargo.toml]
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
manifest="${1:-$here/../Cargo.toml}"

metadata="$(cargo metadata --format-version 1 --no-deps --manifest-path "$manifest")"
broken="$(jq --raw-output --from-file "$here/check-deps.jq" <<<"$metadata" | sort --unique)"

if [[ -n "$broken" ]]; then
  echo "Broken dependency rules (see plans/architecture.md):" >&2
  echo "$broken" >&2
  exit 1
fi
echo "Dependency rules: ok ($(jq '.packages | length' <<<"$metadata") packages)"
