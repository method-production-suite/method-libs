#!/bin/bash
# Puts minisign in a folder, from its prebuilt release on GitHub:
#
#   bash scripts/release/install-minisign.sh FOLDER
#
# The version and the file's SHA-256 are pinned here, and a download that doesn't match is
# refused. Linux x86_64 only: the job that holds the update key runs there.
#
# To move to a new version: download the release's Linux archive and its .minisig, check them
# with `minisign -Vm FILE -P RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3` (the
# key on minisign's own page), check the release is at least 48 hours old, and change VERSION
# and SHA together.
set -euo pipefail

VERSION=0.12
SHA=9a599b48ba6eb7b1e80f12f36b94ceca7c00b7a5173c95c3efc88d9822957e73

folder="${1:?usage: install-minisign.sh FOLDER}"
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) ;;
  *) echo "install-minisign: no pinned build for $(uname -s) $(uname -m)" >&2; exit 1 ;;
esac

asset="minisign-$VERSION-linux.tar.gz"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
url="https://github.com/jedisct1/minisign/releases/download/$VERSION/$asset"
curl --proto '=https' --tlsv1.2 -fsSL --retry 3 -o "$work/$asset" "$url"

got="$(sha256sum "$work/$asset" | cut -d' ' -f1)"
if [ "$got" != "$SHA" ]; then
  echo "install-minisign: $asset has SHA-256 $got, expected $SHA" >&2
  exit 1
fi

tar -xzf "$work/$asset" -C "$work" minisign-linux/x86_64/minisign
mkdir -p "$folder"
install -m 0755 "$work/minisign-linux/x86_64/minisign" "$folder/minisign"
"$folder/minisign" -v
