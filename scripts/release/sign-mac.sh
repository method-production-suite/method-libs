#!/bin/bash
# Signs, notarizes and packages the Mac app another job compiled:
#
#   bash scripts/release/sign-mac.sh --tar app.tar --sha256 HEX --out FOLDER [--rehearse]
#
# HEX is the compile job's own SHA-256 of the tar. The app must be exactly what values.json
# says (expected.py) before any key is touched. Nothing from the tar is ever run: only Apple's
# tools and the scripts in this folder are. FOLDER gets mac.tar (the disk image, the update
# archive, and the app's zip if values.json names one) for sign-update.sh, and its SHA-256 goes
# to $GITHUB_OUTPUT as sha256.
#
# Needs all six Apple secrets in the environment and stops without any one of them:
# DEVELOPER_ID_CERT_P12_BASE64, CERT_PASSWORD, KEYCHAIN_PASSWORD, AC_API_KEY_ID,
# AC_API_ISSUER_ID, AC_API_KEY_P8_BASE64. It runs on a GitHub runner only, because it puts its
# own keychain in the search list (and takes it out again).
#
# --rehearse is for a developer's Mac: ad-hoc signed, not notarized, no keychain. It refuses to
# run with any of those secrets set, or on a tag.
set -euo pipefail
PATH=/usr/bin:/bin:/usr/sbin:/sbin
umask 022

die() { echo "::error::sign-mac: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
expected() { /usr/bin/python3 -I "$here/expected.py" "$@"; }

tar_file=""; sha256=""; out=""; rehearse=no
while [ $# -gt 0 ]; do
  case "$1" in
    --rehearse) rehearse=yes; shift; continue ;;
    --tar | --sha256 | --out) [ $# -ge 2 ] || die "$1 needs a value" ;;
    *) die "unknown argument $1" ;;
  esac
  case "$1" in
    --tar) tar_file="$2" ;;
    --sha256) sha256="$2" ;;
    --out) out="$2" ;;
  esac
  shift 2
done
if [ -z "$tar_file" ] || [ -z "$sha256" ] || [ -z "$out" ]; then die "--tar, --sha256 and --out are all needed"; fi

for secret in DEVELOPER_ID_CERT_P12_BASE64 CERT_PASSWORD KEYCHAIN_PASSWORD AC_API_KEY_ID AC_API_ISSUER_ID AC_API_KEY_P8_BASE64; do
  if [ "$rehearse" = yes ]; then
    [ -z "${!secret:-}" ] || die "a rehearsal must not have $secret"
  else
    [ -n "${!secret:-}" ] || die "$secret is not set"
    # This script's own from here on: no tool it starts inherits it.
    export -n "${secret?}"
  fi
done
if [ "$rehearse" = yes ]; then
  case "${GITHUB_REF:-}" in refs/tags/*) die "a tag is never rehearsed" ;; esac
elif [ "${GITHUB_ACTIONS:-}" != true ]; then
  die "this signs for real, on a GitHub runner only; --rehearse is for anywhere else"
fi

work="$(mktemp -d)"
keychain=""
keychains=()
forget() {
  if [ -n "$keychain" ]; then
    security list-keychains -d user -s ${keychains[@]+"${keychains[@]}"} || true
    security delete-keychain "$keychain" || true
  fi
  rm -rf "$work"
}
trap forget EXIT
trap 'exit 1' HUP INT TERM

# 1. The app is the one that was compiled, and it's what it should be.
expected app --tar "$tar_file" --sha256 "$sha256" --out "$work/app"
name="$(expected value name)"
app="$work/app/$(expected value app)"
bundle_id="$(expected value bundle_id)"
dmg_name="$(expected value dmg)"
archive_name="$(expected value archive)"
zip_name="$(expected value app_zip)"
executables="$(expected value executables)"
helpers="$(expected value helpers)"
archs="$(expected value archs | sort | xargs)"
[ "$(uname -s)" = Darwin ] || die "this needs a Mac"
while IFS= read -r exe; do
  got="$(lipo -archs "$app/$exe" | xargs -n 1 | sort | xargs)"
  [ "$got" = "$archs" ] || die "$exe is built for '$got', not '$archs'"
done <<< "$executables"

# 2. The certificate, in a keychain of its own.
if [ "$rehearse" = yes ]; then
  identity=-
  stamp=--timestamp=none
else
  stamp=--timestamp
  (umask 077
    printf '%s' "$DEVELOPER_ID_CERT_P12_BASE64" | base64 --decode > "$work/developer-id.p12"
    printf '%s' "$AC_API_KEY_P8_BASE64" | base64 --decode > "$work/AuthKey.p8")
  while IFS= read -r line; do
    line="${line#*\"}"
    keychains+=("${line%\"*}")
  done < <(security list-keychains -d user)
  keychain="$work/release-signing.keychain-db"
  security create-keychain -p "$KEYCHAIN_PASSWORD" "$keychain"
  security set-keychain-settings -lut 21600 "$keychain"
  security unlock-keychain -p "$KEYCHAIN_PASSWORD" "$keychain"
  security import "$work/developer-id.p12" -k "$keychain" -P "$CERT_PASSWORD" -f pkcs12 -T /usr/bin/codesign > /dev/null
  rm -f "$work/developer-id.p12"
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$KEYCHAIN_PASSWORD" "$keychain" > /dev/null
  security list-keychains -d user -s "$keychain" ${keychains[@]+"${keychains[@]}"}
  # By fingerprint, so the certificate's name is in neither the repository nor the log.
  identity="$(security find-identity -v -p codesigning "$keychain" | awk '/"Developer ID Application: /{print $2}')"
  [[ "$identity" =~ ^[0-9A-F]{40}$ ]] || die "the certificate must hold exactly one Developer ID Application identity"
fi

# 3. Helpers first, then the app. No --deep and no entitlements: nothing is carried over.
while IFS= read -r exe; do
  if [ -n "$exe" ]; then codesign --force --options runtime "$stamp" --sign "$identity" "$app/$exe"; fi
done <<< "$helpers"
codesign --force --options runtime "$stamp" --sign "$identity" "$app"
codesign --verify --deep --strict "$app"
while IFS= read -r exe; do
  shown="$(codesign -dv "$app/$exe" 2>&1)"
  grep -Eq '^CodeDirectory .*flags=0x[0-9a-f]+\(([a-z-]+,)*runtime(,[a-z-]+)*\)' <<< "$shown" || die "$exe lacks the hardened runtime"
  if [ "$rehearse" = no ]; then grep -Eq '^TeamIdentifier=[A-Z0-9]{10}$' <<< "$shown" || die "$exe is signed by no team"; fi
  rights="$(codesign -d --entitlements - --xml "$app/$exe" 2> /dev/null)"
  [ -z "$rights" ] || die "$exe has entitlements"
done <<< "$executables"
shown="$(codesign -dv "$app" 2>&1)"
grep -Fxq "Identifier=$bundle_id" <<< "$shown" || die "the app is not signed as $bundle_id"

# notarytool can exit 0 for a file Apple turned down, so its answer is read.
notarize() {
  local answer status
  answer="$(xcrun notarytool submit "$1" --key "$work/AuthKey.p8" --key-id "$AC_API_KEY_ID" --issuer "$AC_API_ISSUER_ID" --wait --output-format json)" || die "notarizing $(basename "$1") failed"
  status="$(plutil -extract status raw -o - - <<< "$answer")" || die "notarytool's answer has no status"
  [ "$status" = Accepted ] || die "Apple's notary says $status for $(basename "$1"), not Accepted"
}
# Fetching the ticket can fail seconds after the file was accepted: four tries.
staple() {
  local wait
  for wait in 15 30 60 0; do
    if xcrun stapler staple "$1"; then xcrun stapler validate "$1"; return; fi
    [ "$wait" = 0 ] || { echo "::warning::stapling failed; trying again in ${wait}s"; sleep "$wait"; }
  done
  die "could not staple $(basename "$1")"
}

# 4. Notarize and staple the app. Everything below is made from the stapled app.
stapled=()
if [ "$rehearse" = no ]; then
  ditto -c -k --keepParent "$app" "$work/notarize.zip"
  notarize "$work/notarize.zip"
  staple "$app"
  spctl --assess --type execute "$app"
  stapled=(--stapled)
fi

# 5. The update archive, without the ._ files macOS would add, and the zip.
mkdir "$work/mac"
archive="$work/mac/$archive_name"
COPYFILE_DISABLE=1 tar -c -z --format ustar --no-xattrs --no-acls --no-fflags --no-mac-metadata \
  --uid 0 --gid 0 --uname root --gname wheel -f "$archive" -C "$work/app" "$(basename "$app")"
expected archive "$archive" ${stapled[@]+"${stapled[@]}"}
mkdir "$work/again"
tar -x -f "$archive" -C "$work/again"
codesign --verify --deep --strict "$work/again/$(basename "$app")"
if [ -n "$zip_name" ]; then ditto -c -k --keepParent "$app" "$work/mac/$zip_name"; fi

# 6. The disk image.
mkdir "$work/dmg"
ditto "$app" "$work/dmg/$(basename "$app")"
ln -s /Applications "$work/dmg/Applications"
dmg="$work/mac/$dmg_name"
hdiutil create -quiet -volname "$name" -srcfolder "$work/dmg" -fs HFS+ -format UDZO "$dmg"
codesign --force "$stamp" --sign "$identity" "$dmg"
if [ "$rehearse" = no ]; then
  notarize "$dmg"
  staple "$dmg"
  spctl --assess --type open --context context:primary-signature "$dmg"
fi
codesign --verify --strict "$dmg"
codesign --verify --deep --strict "$app"

# 7. One tar for sign-update.sh.
mkdir -p "$out"
sum="$(expected pack "$out/mac.tar" "$work/mac")"
if [ -n "${GITHUB_OUTPUT:-}" ]; then echo "sha256=$sum" >> "$GITHUB_OUTPUT"; fi
echo "$sum  mac.tar"
