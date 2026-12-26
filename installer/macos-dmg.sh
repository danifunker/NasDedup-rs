#!/bin/bash
#
# macos-dmg.sh APP COMMAND VERSION OUT.dmg - make NasDedup.app of the app's program and the nasdedup
# command, sign it, put it in a disk image, and have Apple notarize that. Run by
# .github/workflows/release.yml on a Mac.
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
command=$2
version=$3
dmg=$4
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
keychain=$work/signing.keychain-db
trap 'security delete-keychain "$keychain" 2>/dev/null || true; rm -rf "$work"' EXIT

# A library of Homebrew's is on the build machine and on nobody else's.
for one in "$program" "$command"; do
  libraries=$(otool -arch all -L "$one" | awk '/^\t/ { print $1 }' | sort -u)
  [ -n "$libraries" ] || { echo "error: cannot tell what $one is linked to" >&2; exit 1; }
  if foreign=$(grep -v -E '^(/usr/lib/|/System/Library/)' <<< "$libraries"); then
    echo "error: $one needs libraries that are not part of macOS: $foreign" >&2
    exit 1
  fi
done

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

app=$work/image/NasDedup.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
# Beside each other, as on every system: each starts the other where it is the right one.
cp "$program" "$app/Contents/MacOS/nasdedup-app"
cp "$command" "$app/Contents/MacOS/nasdedup"
cp "$here/../assets/icon.icns" "$app/Contents/Resources/AppIcon.icns"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>NasDedup</string>
  <key>CFBundleDisplayName</key><string>NasDedup</string>
  <key>CFBundleIdentifier</key><string>io.github.danifunker.nasdedup</string>
  <key>CFBundleVersion</key><string>${version//-/.}</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleExecutable</key><string>nasdedup-app</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSPrincipalClass</key><string>NSApplication</string>
</dict></plist>
PLIST
plutil -lint "$app/Contents/Info.plist"
ln -s /Applications "$work/image/Applications"
# The hardened runtime also ad hoc, so that every build is tried under its rules.
codesign --force --options runtime "$stamp" --identifier io.github.danifunker.nasdedup.command -s "$identity" "$app/Contents/MacOS/nasdedup"
codesign --force --options runtime "$stamp" -s "$identity" "$app"
codesign --verify --deep --strict --verbose=2 "$app"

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
