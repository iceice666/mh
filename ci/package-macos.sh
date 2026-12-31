#!/usr/bin/env bash
# Run in the Nix dev shell on Apple Silicon: ci/package-macos.sh OUTPUT_DIR [TAG]
set -euo pipefail

output="${1:?usage: ci/package-macos.sh OUTPUT_DIR [TAG]}"
tag="${2:-}"
mkdir -p "$output"
output="$(cd "$output" && pwd)"
cd "$(dirname "${BASH_SOURCE[0]}")/.."

if [[ "$(uname -s)-$(uname -m)" != Darwin-arm64 ]]; then
  echo 'Packaging requires an Apple Silicon Mac.' >&2
  exit 1
fi

metadata="$(cargo metadata --format-version 1 --no-deps --locked)"
version="$(jq -er '.packages[] | select(.name == "mh-cli") | .version' <<<"$metadata")"
if [[ -n "$tag" && "$tag" != "v$version" ]]; then
  echo "Tag $tag does not match mh-cli version $version (expected v$version)." >&2
  exit 1
fi
app="$(jq -er .target_directory <<<"$metadata")/mh.app"
minimum="$(/usr/bin/plutil -extract LSMinimumSystemVersion raw packaging/macos/Info.plist)"
MH_SIGN_IDENTITY=- MACOSX_DEPLOYMENT_TARGET="$minimum" packaging/macos/bundle.sh

# Verify the archive after extracting it, not just the original bundle.
work="$(mktemp -d "${TMPDIR:-/tmp}/mh-package.XXXXXX")"
trap 'rm -rf "$work"' EXIT
archive="mh-$version-macos-arm64.zip"
/usr/bin/ditto -c -k --keepParent "$app" "$work/$archive"
/usr/bin/ditto -x -k "$work/$archive" "$work/unpacked"
app="$work/unpacked/mh.app"
/usr/bin/codesign --verify --deep --strict "$app"
for program in "$app/Contents/MacOS/mh" "$app/Contents/MacOS/mh-island"; do
  arch="$(/usr/bin/lipo -archs "$program")"
  minos="$(/usr/bin/vtool -show-build "$program" | awk '$1 == "minos" { print $2 }')"
  loads="$(/usr/bin/otool -l "$program")"
  signature="$(/usr/bin/codesign --display --verbose=2 "$program" 2>&1)"
  if [[ "$arch" != arm64 || "$minos" != "$minimum" || "$loads" == *'/nix/store/'* \
      || "$signature" != *'Signature=adhoc'* ]]; then
    echo "${program##*/}: expected ad-hoc arm64 for macOS $minimum without Nix library paths (got $arch, macOS $minos)." >&2
    exit 1
  fi
done

reported="$("$app/Contents/MacOS/mh" --version)"
if [[ "$reported" != "mh $version" ]]; then
  echo "Expected mh $version; got $reported." >&2
  exit 1
fi
(
  cd "$work"
  /usr/bin/shasum -a 256 "$archive" > "$archive.sha256"
  cp "$archive" "$archive.sha256" "$output/"
)
