#!/bin/sh
# Builds Sunbird's Flatpak into a repository that any static host can serve,
# with a .flatpakrepo for adding it and a single-file bundle.
#
#   sh packaging/flatpak/build.sh <output dir> <url it is served at> <gpg key id>
#
# GNUPGHOME picks the keyring holding the key. Running it again on the same
# output dir adds an update to the repository.
set -eu

[ $# = 3 ] || { echo "Usage: sh $0 <output dir> <url> <gpg key id>" >&2; exit 1; }
src=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$1"
out=$(cd "$1" && pwd)
url=${2%/}
key=$3
gpg_home=${GNUPGHOME:-$HOME/.gnupg}
id=tools.sunbird.Sunbird
work=$(mktemp -d "${TMPDIR:-/var/tmp}/sunbird-flatpak.XXXXXX")
trap 'rm -rf "$work"' EXIT

flatpak-builder --force-clean --disable-rofiles-fuse --state-dir="$work/state" \
   --repo="$out/repo" --default-branch=stable \
   --gpg-sign="$key" --gpg-homedir="$gpg_home" \
   "$work/build" "$src/$id.yml"
flatpak build-update-repo --title=Sunbird --default-branch=stable \
   --generate-static-deltas --prune \
   --gpg-sign="$key" --gpg-homedir="$gpg_home" "$out/repo"
gpg --homedir "$gpg_home" --export "$key" >"$work/key.gpg"
pubkey=$(base64 <"$work/key.gpg" | tr -d '\n')
cat >"$out/sunbird.flatpakrepo" <<REPO
[Flatpak Repo]
Title=Sunbird
Url=$url/repo
Homepage=https://sunbird.tools/
GPGKey=$pubkey
REPO
flatpak build-bundle --repo-url="$url/repo" \
   --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
   --gpg-keys="$work/key.gpg" --gpg-sign="$key" --gpg-homedir="$gpg_home" \
   "$out/repo" "$out/sunbird.flatpak" "$id" stable
