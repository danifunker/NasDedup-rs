#!/bin/bash
#
# macos-dmg.sh PROGRAM OUT.dmg - sign the universal binary, put it in a disk image, and have
# Apple notarize that. Run by .github/workflows/release.yml on a Mac.
#
# The credentials come from the environment, under the names set-github-signing-secrets.sh
# stores them with:
#   always:       MACOS_CERTIFICATE (.p12, base64), MACOS_CERTIFICATE_PWD, MACOS_TEAM_ID
#   with a key:   MACOS_NOTARIZE_API_KEY (.p8, base64), MACOS_NOTARIZE_API_KEY_ID,
#                 MACOS_NOTARIZE_API_ISSUER
#   or Apple ID:  MACOS_NOTARIZE_APPLE_ID, MACOS_NOTARIZE_PASSWORD
# Without MACOS_CERTIFICATE it is signed ad hoc, and macOS warns about it.
#
# The last line printed is "signed: developer-id" or "signed: ad-hoc".

set -euo pipefail

program=$1
dmg=$2
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
keychain=$work/signing.keychain-db
trap 'security delete-keychain "$keychain" 2>/dev/null || true; rm -rf "$work"' EXIT

identity=-
stamp=--timestamp=none
if [ -n "${MACOS_CERTIFICATE:-}" ]; then
  if [ -n "${MACOS_NOTARIZE_API_KEY:-}" ]; then
    printf '%s' "$MACOS_NOTARIZE_API_KEY" | base64 --decode > "$work/AuthKey.p8"
    account=(--key "$work/AuthKey.p8" --key-id "$MACOS_NOTARIZE_API_KEY_ID" --issuer "$MACOS_NOTARIZE_API_ISSUER")
  elif [ -n "${MACOS_NOTARIZE_APPLE_ID:-}" ]; then
    account=(--apple-id "$MACOS_NOTARIZE_APPLE_ID" --password "$MACOS_NOTARIZE_PASSWORD" --team-id "$MACOS_TEAM_ID")
  else
    echo "error: MACOS_CERTIFICATE is set, but nothing to notarize with" >&2
    exit 1
  fi

  # A keychain of its own, gone when this ends.
  password=$(openssl rand -base64 24)
  security create-keychain -p "$password" "$keychain"
  security set-keychain-settings -lut 21600 "$keychain"
  security unlock-keychain -p "$password" "$keychain"
  printf '%s' "$MACOS_CERTIFICATE" | base64 --decode > "$work/cert.p12"
  security import "$work/cert.p12" -P "$MACOS_CERTIFICATE_PWD" -T /usr/bin/codesign -f pkcs12 -k "$keychain"
  rm -f "$work/cert.p12"
  security set-key-partition-list -S apple-tool:,apple: -k "$password" "$keychain" > /dev/null
  others=()
  while IFS= read -r one; do others+=("$one"); done < <(security list-keychains -d user | sed 's/^ *"//; s/"$//')
  security list-keychains -d user -s "$keychain" ${others[@]+"${others[@]}"}

  found=$(security find-identity -v -p codesigning "$keychain")
  identity=$(awk '/Developer ID Application/ && !id { id = $2 } END { print id }' <<< "$found")
  [ -n "$identity" ] || { echo "error: no Developer ID Application identity in the certificate" >&2; exit 1; }
  stamp=--timestamp
else
  echo "no MACOS_CERTIFICATE: signing ad hoc"
fi

mkdir "$work/image"
cp "$program" "$work/image/nasdedup"
cp "$here/macos-read-me.txt" "$work/image/Read me.txt"
# The hardened runtime also ad hoc, so that every build is tried under its rules.
codesign --force --options runtime "$stamp" --identifier com.nasdedup.cli -s "$identity" "$work/image/nasdedup"
codesign --verify --strict --verbose=2 "$work/image/nasdedup"

# hdiutil now and then finds its own image busy; again helps.
made=0
for wait in 5 15 0; do
  if hdiutil create -volname NasDedup -srcfolder "$work/image" -fs HFS+ -format UDZO -ov "$dmg"; then
    made=1
    break
  fi
  sleep "$wait"
done
[ "$made" = 1 ] || { echo "error: the disk image could not be made" >&2; exit 1; }
codesign --force "$stamp" -s "$identity" "$dmg"

if [ "$identity" = - ]; then
  echo "signed: ad-hoc"
  exit 0
fi

said=$(xcrun notarytool submit "$dmg" "${account[@]}" --wait --timeout 30m 2>&1) || true
echo "$said"
if ! grep -q "status: Accepted" <<< "$said"; then
  id=$(awk '/^ *id:/ && !id { id = $2 } END { print id }' <<< "$said")
  [ -z "$id" ] || xcrun notarytool log "$id" "${account[@]}" || true
  echo "error: Apple did not notarize it" >&2
  exit 1
fi
xcrun stapler staple "$dmg"
xcrun stapler validate "$dmg"
spctl --assess --type open --context context:primary-signature --verbose "$dmg"
echo "signed: developer-id"
