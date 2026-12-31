#!/usr/bin/env bash
# Builds mh and makes `target/mh.app` from it. Run it in the dev shell of flake.nix.
#
# Usage: packaging/macos/bundle.sh [cargo profile, default release] [native]
#
# MH_SIGN_IDENTITY is the name of a certificate for `codesign`. Without one the signature
# has no name, and macOS asks again for the access to folders after each build.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$here/../.."
profile="${1:-release}"
app=mh
if [[ "${2:-}" == native ]]; then
  app=mh-native
fi

[[ "$(uname)" == Darwin ]] || { echo "Only macOS has app bundles" >&2; exit 1; }

cargo build --locked --package mh-cli --bin mh --profile "$profile"
metadata="$(cargo metadata --format-version 1 --no-deps --locked)"
version="$(jq --raw-output '.packages[] | select(.name == "mh-cli").version' <<<"$metadata")"
target="$(jq --raw-output .target_directory <<<"$metadata")"
# Cargo puts the profile `dev` into `debug`.
program="$target/${profile/#dev/debug}/mh"

# The old app stays when something goes wrong before the end.
new="$(mktemp -d "$target/mh-app.XXXXXX")"
trap 'rm -rf "$new"' EXIT
contents="$new/mh.app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
cp "$program" "$contents/MacOS/$app"
cp "$here/mh.icns" "$contents/Resources/mh.icns"
cp "$here/Info.plist" "$contents/Info.plist"
if [[ "$app" == mh-native ]]; then
  /usr/bin/plutil -replace CFBundleIdentifier -string dev.mh.native "$contents/Info.plist"
  for key in CFBundleName CFBundleDisplayName CFBundleExecutable; do
    /usr/bin/plutil -replace "$key" -string "$app" "$contents/Info.plist"
  done
  # Use Apple's toolchain and Swift standard library together. The Nix shell's
  # compiler paths point to a different SDK. Match the minimum in Info.plist.
  env -i HOME="$HOME" PATH=/usr/bin:/bin:/usr/sbin:/sbin TMPDIR="${TMPDIR:-/tmp}" \
    /usr/bin/swiftc -O -target "$(uname -m)-apple-macosx14.0" \
    plugins/ui-inbox/src/macos/Island.swift -o "$contents/MacOS/mh-island"
  /usr/bin/codesign --force --sign "${MH_SIGN_IDENTITY:--}" "$contents/MacOS/mh-island"
fi
for key in CFBundleShortVersionString CFBundleVersion; do
  /usr/bin/plutil -replace "$key" -string "$version" "$contents/Info.plist"
done

# The dev shell links libraries from the Nix store, which are not on every Mac and do not
# stay on this one. Use the ones of the system.
otool -L "$contents/MacOS/$app" | awk '$1 ~ "^/nix/store/" { print $1 }' | while read -r library; do
  case "$(basename "$library")" in
    libiconv.2.dylib) ;;
    *) echo "mh needs $library, which is only in the Nix store" >&2; exit 1 ;;
  esac
  install_name_tool -change "$library" "/usr/lib/$(basename "$library")" "$contents/MacOS/$app"
done

/usr/bin/codesign --force --sign "${MH_SIGN_IDENTITY:--}" "$new/mh.app"
/usr/bin/codesign --verify --strict "$new/mh.app"
rm -rf "$target/$app.app"
mv "$new/mh.app" "$target/$app.app"
echo "$target/$app.app"
