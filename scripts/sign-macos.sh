#!/bin/bash
set -euo pipefail

app="target/release/bundle/macos/Mac Mirror.app"
identity="33981D2D837FE1E25AE1AEB1AE5E76E70A3269BA"
identifier="local.macmirror.desktop"
work=$(mktemp -d "$RUNNER_TEMP/mac-mirror-sign.XXXXXXXX")
keychain="$work/signing.keychain-db"
password=$(openssl rand -hex 32)
if [[ "${GITHUB_ACTIONS:-}" == true ]]; then
  keychain="$HOME/Library/Keychains/$(basename "$work").keychain-db"
fi
cleanup() {
  security delete-keychain "$keychain" >/dev/null 2>&1 || true
  rm -f "$work/release.p12"
  rmdir "$work" || true
}
trap cleanup EXIT
umask 077
printf '%s' "$MAC_SIGNING_P12" | base64 -D > "$work/release.p12"
security create-keychain -p "$password" "$keychain"
security set-keychain-settings -lut 900 "$keychain"
security unlock-keychain -p "$password" "$keychain"
if [[ "${GITHUB_ACTIONS:-}" == true ]]; then
  security list-keychains -d user -s "$keychain" "$HOME/Library/Keychains/login.keychain-db"
fi
security import "$work/release.p12" -k "$keychain" -P "$MAC_SIGNING_PASSWORD" -T /usr/bin/codesign
unset MAC_SIGNING_P12 MAC_SIGNING_PASSWORD
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
security find-identity -p codesigning "$keychain" | grep -iF "$identity"

test -x "$app/Contents/Resources/m1ddc"
boot="$app/Contents/Resources/$identifier.boot.plist"
plutil -lint "$boot"
test "$(/usr/libexec/PlistBuddy -c 'Print :Label' "$boot")" = "$identifier.boot"
test "$(/usr/libexec/PlistBuddy -c 'Print :ProgramArguments:0' "$boot")" = "/Library/Application Support/$identifier/Mac Mirror.app/Contents/MacOS/mac-mirror"
test "$(/usr/libexec/PlistBuddy -c 'Print :ProgramArguments:1' "$boot")" = "--login-window"
test "$(/usr/libexec/PlistBuddy -c 'Print :LimitLoadToSessionType' "$boot")" = "LoginWindow"
test "$(/usr/libexec/PlistBuddy -c 'Print :RunAtLoad' "$boot")" = true
test "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Contents/Info.plist")" = "$MAC_VERSION"
test "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$app/Contents/Info.plist")" = "$identifier"
lipo "$app/Contents/MacOS/mac-mirror" -verify_arch arm64
requirement="identifier \"$identifier\" and certificate leaf = H\"$identity\""
echo "Signing the verified arm64 bundle"
codesign --force --keychain "$keychain" --sign "$identity" --timestamp=none --identifier "$identifier" \
  --requirements "=designated => $requirement" "$app" || {
  codesign --force --sign "Mac Mirror Release Signing" --timestamp=none --identifier "$identifier" \
    --requirements "=designated => $requirement" "$app"
}
codesign --verify --strict --deep -R "=$requirement" "$app"
codesign --display -r- "$app"
mkdir -p dist
ditto -c -k --keepParent "$app" dist/Mac-Mirror-macos-arm64.zip
COPYFILE_DISABLE=1 tar -czf dist/Mac-Mirror-macos-arm64.app.tar.gz -C "$(dirname "$app")" "Mac Mirror.app"
