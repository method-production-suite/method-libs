#!/bin/bash
# Signs a release with the app's update key and finishes its folder:
#
#   bash scripts/release/sign-update.sh --minisign PATH --out FOLDER \
#     --tar mac.tar --sha256 HEX [--tar windows.tar --sha256 HEX ...]
#
# Each HEX is the SHA-256 its own job gave for the tar before it. Between them the tars must
# hold exactly the files values.json names, each once. Nothing in them is run. The finished
# folder adds the update archive's .sig, latest.json, SHA256SUMS and SHA256SUMS.minisig, both
# signatures checked against the public key the app is built with. FOLDER gets release.tar, and
# its SHA-256 goes to $GITHUB_OUTPUT as sha256.
#
# Needs TAURI_SIGNING_PRIVATE_KEY (base64 of a minisign key file) and
# TAURI_SIGNING_PRIVATE_KEY_PASSWORD, and stops without either. PATH is install-minisign.sh's.
set -euo pipefail
PATH=/usr/bin:/bin:/usr/sbin:/sbin
umask 022

die() { echo "::error::sign-update: $*" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
expected() { /usr/bin/python3 -I "$here/expected.py" "$@"; }

minisign=""; out=""; tars=()
while [ $# -gt 0 ]; do
  [ $# -ge 2 ] || die "$1 needs a value"
  case "$1" in
    --minisign) minisign="$2" ;;
    --out) out="$2" ;;
    --tar | --sha256) tars+=("$1" "$2") ;;
    *) die "unknown argument $1" ;;
  esac
  shift 2
done
if [ -z "$minisign" ] || [ -z "$out" ] || [ "${#tars[@]}" = 0 ]; then die "--minisign, --out, --tar and --sha256 are all needed"; fi

for secret in TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD; do
  [ -n "${!secret:-}" ] || die "$secret is not set"
  # This script's own from here on: no tool it starts inherits it.
  export -n "${secret?}"
done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

# 1. The files are the ones the other jobs made, and all of them.
release="$work/release"
expected incoming "${tars[@]}" --out "$release"
version="$(expected version)"
name="$(expected value name)"
archive="$(expected value archive)"
public_key="$(expected public-key)"

# 2. The key, in a file only this account can read.
key="$work/key"
(umask 077; printf '%s' "$TAURI_SIGNING_PRIVATE_KEY" | base64 --decode > "$key") || die "TAURI_SIGNING_PRIVATE_KEY is not base64"

# sign FILE SIGNATURE: signs, then checks the signature against the app's own public key.
# Installed apps refuse an update whose trusted comment names no version.
sign() {
  local comment said
  comment="$(printf 'timestamp:%s\tfile:%s\tversion:%s' "$(date +%s)" "$(basename "$1")" "$version")"
  # minisign reads the password from stdin when there is no terminal.
  printf '%s\n' "$TAURI_SIGNING_PRIVATE_KEY_PASSWORD" \
    | "$minisign" -S -s "$key" -m "$1" -x "$2" -c "signature from the $name update key" -t "$comment" > /dev/null \
    || die "minisign could not sign $(basename "$1")"
  # RU is the prehashed form. The launcher refuses the legacy one.
  case "$(sed -n 2p "$2")" in RU*) ;; *) die "$(basename "$1")'s signature is not a prehashed one" ;; esac
  said="$("$minisign" -V -Q -P "$public_key" -m "$1" -x "$2")" || die "the update key is not the one the app checks $(basename "$1") with"
  [ "$said" = "$comment" ] || die "$(basename "$1")'s trusted comment is not the one it was signed with"
}

# 3. The update archive's signature, in the one-line form latest.json carries.
sign "$release/$archive" "$work/archive.minisig"
base64 < "$work/archive.minisig" | tr -d '\r\n' > "$release/$archive.sig"

# 4. The manifest, the checksums of everything, and their signature.
/usr/bin/python3 -I "$here/latest.py" --sig "$release/$archive.sig" --out "$release/latest.json"
expected sums "$release"
sign "$release/SHA256SUMS" "$release/SHA256SUMS.minisig"
rm -f "$key"

# 5. One tar, unpacked again as the draft job will.
mkdir -p "$out"
sum="$(expected pack "$out/release.tar" "$release")"
expected release --tar "$out/release.tar" --sha256 "$sum" --out "$work/again"
if [ -n "${GITHUB_OUTPUT:-}" ]; then echo "sha256=$sum" >> "$GITHUB_OUTPUT"; fi
echo "$sum  release.tar"
