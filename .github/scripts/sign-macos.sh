#!/bin/bash
set -euo pipefail
umask 077
work=$(mktemp -d)
keychain="$work/release.keychain-db"
cleanup() {
  security delete-keychain "$keychain" || true
  rm -rf "$work"
}
trap cleanup EXIT
password=$(openssl rand -hex 24)
security create-keychain -p "$password" "$keychain"
security unlock-keychain -p "$password" "$keychain"
security list-keychains -d user -s "$keychain" "$HOME/Library/Keychains/login.keychain-db"
printf '%s' "${DEVELOPER_ID_P12:?}" | base64 -D > "$work/developer.p12"
security import "$work/developer.p12" -k "$keychain" -P "${P12_PASSWORD:?}" -T /usr/bin/codesign
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
[[ "$DEVELOPER_ID" == 'Developer ID Application: '*"(${APPLE_TEAM_ID:?})" ]]
chmod 755 input/sawyer
codesign --force --keychain "$keychain" --sign "$DEVELOPER_ID" --timestamp --options runtime input/sawyer
codesign --verify --strict --verbose input/sawyer
codesign -dv --verbose=4 input/sawyer 2>&1 | grep -F "TeamIdentifier=$APPLE_TEAM_ID"
ditto -c -k --keepParent input/sawyer "$work/submit.zip"
printf '%s' "${NOTARY_P8:?}" | base64 -D > "$work/AuthKey.p8"
xcrun notarytool submit "$work/submit.zip" --key "$work/AuthKey.p8" --key-id "${NOTARY_KEY_ID:?}" \
  --issuer "${NOTARY_ISSUER:?}" --wait --timeout 30m --output-format json > "$work/result.json"
python3 -c 'import json, sys; sys.exit(json.load(sys.stdin)["status"] != "Accepted")' < "$work/result.json"
