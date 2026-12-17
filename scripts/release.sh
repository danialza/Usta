#!/usr/bin/env bash
# Makes a release of the version in Cargo.toml.
#
#   scripts/release.sh            build, sign, notarise, upload a DRAFT release
#   scripts/release.sh --publish  publish that draft and update the Homebrew cask
#
# Needed once per Mac:
#   1. A "Developer ID Application" certificate in the keychain
#      (Xcode > Settings > Accounts > Manage Certificates > +).
#   2. Notary login, saved in the keychain under the name "usta-notary":
#      xcrun notarytool store-credentials usta-notary --team-id <TEAM> --apple-id <APPLE ID>
#      (it asks for an app-specific password from account.apple.com)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO="danialza/Usta"
TAP="danialza/homebrew-usta"
PROFILE="${USTA_NOTARY_PROFILE:-usta-notary}"
VERSION="$("$ROOT/scripts/version.sh")"
TAG="v$VERSION"
APP="$ROOT/dist/Usta.app"
DMG="$ROOT/dist/Usta-macOS-$TAG.dmg"
ZIP="$ROOT/dist/Usta-macOS-$TAG.zip"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

die() { echo "error: $*" >&2; exit 1; }
cd "$ROOT"

publish() {
    local draft
    draft="$(gh release view "$TAG" -R "$REPO" --json isDraft --jq .isDraft)" \
        || die "no release $TAG yet; run scripts/release.sh first"
    # The cask needs the checksum of the file people will download.
    gh release download "$TAG" -R "$REPO" -p "Usta-macOS-$TAG.dmg" -D "$WORK"
    local dmg="$WORK/Usta-macOS-$TAG.dmg"
    xcrun stapler validate "$dmg" || die "the uploaded DMG is not notarised"
    local sha; sha="$(shasum -a 256 "$dmg" | cut -d' ' -f1)"

    [ "$draft" = true ] && gh release edit "$TAG" -R "$REPO" --draft=false --latest

    gh repo clone "$TAP" "$WORK/tap" -- -q
    local cask="$WORK/tap/Casks/usta.rb"
    VERSION="$VERSION" SHA="$sha" perl -0pi -e '
        s/version "[^"]*"/version "$ENV{VERSION}"/;
        s/sha256 "[^"]*"/sha256 "$ENV{SHA}"/;
        # Notarised now: nothing to clear after installing.
        s/\n  # The app is not notarized yet.*?\n  end\n//s;
    ' "$cask"
    ruby -c "$cask" >/dev/null
    if ! git -C "$WORK/tap" diff --quiet; then
        git -C "$WORK/tap" commit -qam "usta $VERSION"
        git -C "$WORK/tap" push -q
    fi
    echo "==> Published $TAG and updated the cask."
}

notarise() {
    echo "==> Notarising $(basename "$1") (a few minutes)"
    xcrun notarytool submit "$1" --keychain-profile "$PROFILE" --wait --output-format json \
        | tee "$WORK/notary.json"
    if ! grep -q '"status" *: *"Accepted"' "$WORK/notary.json"; then
        local id; id="$(sed -n 's/.*"id" *: *"\([^"]*\)".*/\1/p' "$WORK/notary.json" | head -1)"
        [ -n "$id" ] && xcrun notarytool log "$id" --keychain-profile "$PROFILE" >&2
        die "Apple did not accept it"
    fi
}

case "${1:-}" in
    --publish) publish; exit 0 ;;
    "") ;;
    *) die "unknown option $1" ;;
esac

# Check everything before the long build.
[ "$(git branch --show-current)" = main ] || die "switch to main first"
[ -z "$(git status --porcelain)" ] || die "there are uncommitted changes"
git fetch -q "https://github.com/$REPO.git" main
[ "$(git rev-parse HEAD)" = "$(git rev-parse FETCH_HEAD)" ] || die "main differs from GitHub"
[ -z "$(git ls-remote "https://github.com/$REPO.git" "refs/tags/$TAG")" ] \
    || die "$TAG already exists; raise the version in Cargo.toml"
IDENTITY="${USTA_SIGN_IDENTITY:-$(security find-identity -v -p codesigning \
    | sed -n 's/.*"\(Developer ID Application: .*\)"/\1/p' | head -1)}"
[ -n "$IDENTITY" ] || die "no Developer ID Application certificate (see the top of this file)"
xcrun notarytool history --keychain-profile "$PROFILE" >/dev/null 2>&1 \
    || die "no notary login called $PROFILE (see the top of this file)"

USTA_SIGN_IDENTITY="$IDENTITY" "$ROOT/scripts/build-mac.sh"

# The app first, so its ticket is inside both downloads, then the DMG.
ditto -c -k --keepParent "$APP" "$WORK/Usta.zip"
notarise "$WORK/Usta.zip"
xcrun stapler staple "$APP"
rm -f "$ZIP" "$DMG"
ditto -c -k --keepParent "$APP" "$ZIP"

mkdir "$WORK/dmg"
ditto "$APP" "$WORK/dmg/Usta.app"
ln -s /Applications "$WORK/dmg/Applications"
hdiutil create -quiet -volname Usta -srcfolder "$WORK/dmg" -format UDZO "$DMG"
codesign --sign "$IDENTITY" --timestamp "$DMG"
notarise "$DMG"
xcrun stapler staple "$DMG"

spctl --assess --type execute -v "$APP"
gh release create "$TAG" "$DMG" "$ZIP" -R "$REPO" --target "$(git rev-parse HEAD)" \
    --title "Usta $TAG" --generate-notes --draft

echo
echo "==> Draft ready: edit the notes on GitHub, try the DMG, then run"
echo "    scripts/release.sh --publish"
