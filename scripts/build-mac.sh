#!/usr/bin/env bash
# Builds and signs Usta.app at <repo>/dist/Usta.app.
#
# Signing: uses $USTA_SIGN_IDENTITY if set, else a "Developer ID Application"
# certificate from the keychain, else an ad-hoc signature (fine on this Mac
# only). Notarising is done by scripts/release.sh.
set -euo pipefail

[ $# -eq 0 ] || { sed -n '2,6s/^# //p' "$0"; exit 0; }

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP="$ROOT/dist/Usta.app"
PACKAGING="$ROOT/apps/mac/Packaging"
VERSION="$("$ROOT/scripts/version.sh")"

# Keep this Mac's folder names out of the shipped binaries.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME/.cargo=/cargo --remap-path-prefix=$ROOT=/usta"

echo "==> Usta $VERSION"
echo "==> Cargo release build (ustad + ustacli + usta-mcp)"
cd "$ROOT"
# Build per-package separately. A combined "-p A -p B -p C" build sometimes
# leaves target/release/ustad as a stale variant due to cross-package
# artifact reuse — building each in its own invocation forces fresh outputs.
cargo build --release -p usta-cli
cargo build --release -p usta-mcp
cargo build --release -p usta-daemon

echo "==> Swift release build (UstaMac)"
SWIFT_ARGS=(--package-path "$ROOT/apps/mac" -c release
    -Xswiftc -file-prefix-map -Xswiftc "$ROOT=/usta"
    -Xcc "-ffile-prefix-map=$ROOT=/usta")
swift build "${SWIFT_ARGS[@]}"
SWIFT_OUT="$(swift build "${SWIFT_ARGS[@]}" --show-bin-path)"

echo "==> Assembling $APP"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/roles" "$APP/Contents/Resources/templates"

cp "$SWIFT_OUT/UstaMac" "$APP/Contents/MacOS/Usta"
for bin in ustad ustacli usta-mcp; do
    cp "$ROOT/target/release/$bin" "$APP/Contents/MacOS/$bin"
done
for bin in Usta ustad ustacli usta-mcp; do
    strip -Sx "$APP/Contents/MacOS/$bin"
done

# The app's own pictures. AppResources.swift looks for them here.
cp -R "$SWIFT_OUT/UstaMac_UstaMac.bundle" "$APP/Contents/Resources/"
# The role library, so first launch has the 5 builtins.
cp "$ROOT/roles/"*.yaml "$APP/Contents/Resources/roles/"
# The ready-made teams. AppResources.teamFiles() looks for them here.
cp "$ROOT/templates/"*.ustateam.yaml "$APP/Contents/Resources/templates/"
cp "$ROOT/brand/Usta.icns" "$APP/Contents/Resources/Usta.icns"

cp "$PACKAGING/Info.plist" "$APP/Contents/Info.plist"
/usr/libexec/PlistBuddy \
    -c "Set :CFBundleVersion $VERSION" \
    -c "Set :CFBundleShortVersionString $VERSION" "$APP/Contents/Info.plist"

IDENTITY="${USTA_SIGN_IDENTITY:-$(security find-identity -v -p codesigning \
    | sed -n 's/.*"\(Developer ID Application: .*\)"/\1/p' | head -1)}"
IDENTITY="${IDENTITY:--}"
echo "==> Signing with: $IDENTITY"
SIGN=(codesign --force --options runtime --sign "$IDENTITY")
case "$IDENTITY" in "Developer ID"*) SIGN+=(--timestamp) ;; esac
# Inside out; --deep is not meant for signing.
for bin in ustad ustacli usta-mcp; do
    "${SIGN[@]}" --identifier "dev.usta.$bin" "$APP/Contents/MacOS/$bin"
done
"${SIGN[@]}" --entitlements "$PACKAGING/Usta.entitlements" "$APP"

echo "==> Checking the bundle"
codesign --verify --strict --deep "$APP"
[ -f "$APP/Contents/Resources/UstaMac_UstaMac.bundle/usta-logo.png" ] \
    || [ -f "$APP/Contents/Resources/UstaMac_UstaMac.bundle/Contents/Resources/usta-logo.png" ] \
    || { echo "the logo is missing from the bundle" >&2; exit 1; }

echo
echo "==> Done: $APP ($VERSION)"
[ "$IDENTITY" = "-" ] && echo "Ad-hoc signature: other Macs will refuse to open it."
exit 0
