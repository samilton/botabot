#!/usr/bin/env bash
# Sign Botabot.app with a Developer ID certificate, notarize it, and staple the ticket.
# Usage: scripts/macos-sign.sh <path/to/Botabot.app>
#
# Environment (the release workflow maps these from repository secrets):
#   MACOS_CERTIFICATE_P12       base64 of the "Developer ID Application" .p12 export
#   MACOS_CERTIFICATE_PASSWORD  its export password
#   APPLE_API_KEY_P8            base64 of an App Store Connect API key (.p8)
#   APPLE_API_KEY_ID            that key's ID
#   APPLE_API_ISSUER_ID         the issuer ID shown on the API keys page
# With MACOS_CERTIFICATE_P12 unset, the app is signed ad hoc (runs locally, not notarized).
set -euo pipefail

app=${1:?usage: macos-sign.sh <Botabot.app>}
root=$(cd "$(dirname "$0")/.." && pwd)
entitlements="$root/scripts/macos-entitlements.plist"

if [[ -z ${MACOS_CERTIFICATE_P12:-} ]]; then
  echo "No MACOS_CERTIFICATE_P12: signing ad hoc, skipping notarization."
  codesign --force --options runtime --entitlements "$entitlements" --sign - "$app"
  codesign --verify --strict --verbose=2 "$app"
  exit 0
fi

work=$(mktemp -d)
keychain="$work/signing.keychain-db"
keychain_pw=$(uuidgen)
cleanup() {
  security delete-keychain "$keychain" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

# A throwaway keychain holding only the signing identity.
base64 --decode <<<"$MACOS_CERTIFICATE_P12" > "$work/cert.p12"
security create-keychain -p "$keychain_pw" "$keychain"
security set-keychain-settings -lut 21600 "$keychain"
security unlock-keychain -p "$keychain_pw" "$keychain"
security import "$work/cert.p12" -k "$keychain" -P "${MACOS_CERTIFICATE_PASSWORD:-}" -T /usr/bin/codesign
security set-key-partition-list -S apple-tool:,apple: -s -k "$keychain_pw" "$keychain" >/dev/null
security list-keychains -d user -s "$keychain" $(security list-keychains -d user | tr -d '"')

identity=$(security find-identity -v -p codesigning "$keychain" | sed -n 's/.*"\(Developer ID Application: .*\)"/\1/p' | head -1)
[[ -n $identity ]] || { echo "error: no 'Developer ID Application' identity in the .p12" >&2; exit 1; }
echo "Signing as: $identity"

codesign --force --options runtime --timestamp --entitlements "$entitlements" \
  --keychain "$keychain" --sign "$identity" "$app"
codesign --verify --strict --verbose=2 "$app"

if [[ -z ${APPLE_API_KEY_P8:-} ]]; then
  echo "warning: no APPLE_API_KEY_P8: signed but not notarized; Gatekeeper will warn on other Macs." >&2
  exit 0
fi

base64 --decode <<<"$APPLE_API_KEY_P8" > "$work/key.p8"
ditto -c -k --keepParent "$app" "$work/notarize.zip"
xcrun notarytool submit "$work/notarize.zip" \
  --key "$work/key.p8" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER_ID" \
  --wait --timeout 30m
xcrun stapler staple "$app"
spctl --assess --type execute --verbose=2 "$app"
