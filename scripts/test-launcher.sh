#!/bin/sh
# Runs scripts/sunbird-linux.sh and the launcher it writes against a fake site,
# with a throwaway key in place of the release keys, and checks that only
# downloads a signed version.json lists get installed or run.
#
#   sh scripts/test-launcher.sh
#
# Needs ssh-keygen (OpenSSH 8.1 or later), sha256sum and gzip. No network: a
# curl stand-in on PATH serves the site from a temporary folder.
set -eu

repo=$(cd "$(dirname "$0")/.." && pwd)
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
site=$t/site
home=$t/data/sunbird
mkdir -p "$site/plugins" "$t/bin" "$t/home"
case $(uname -m) in
   aarch64 | arm64) loader=libphoenix-linux-aarch64.so ;;
   *) loader=libphoenix-linux-x86_64.so ;;
esac

cat >"$t/bin/curl" <<'EOF'
#!/bin/sh
# Serves <scheme>://<host>/<path> from $SITE_DIR, failing like curl -f.
out= url=
while [ $# -gt 0 ]; do
   case $1 in
      -o) out=$2 && shift ;;
      --max-time | --proto | --proto-redir) shift ;;
      -*) ;;
      *) url=$1 ;;
   esac
   shift
done
file=$SITE_DIR/${url#*://*/}
[ -f "$file" ] || exit 22
if [ -n "$out" ]; then cp "$file" "$out"; else cat "$file"; fi
EOF
chmod +x "$t/bin/curl"
printf '#!/bin/sh\ntouch "%s/discord.ran"\n' "$t" >"$t/discord"
chmod +x "$t/discord"
printf '#!/bin/sh\necho "$*" >>"%s/notified"\n' "$t" >"$t/bin/notify-send"
chmod +x "$t/bin/notify-send"
# Every tool on PATH but ssh-keygen, for a machine without OpenSSH.
mkdir "$t/nokeygen"
IFS=:
for dir in $PATH; do
   for tool in "$dir"/*; do
      name=${tool##*/}
      # The first one on PATH wins, as in a lookup.
      [ "$name" = ssh-keygen ] || ln -s "$tool" "$t/nokeygen/$name" 2>/dev/null || true
   done
done
unset IFS
export SITE_DIR="$site" PATH="$t/bin:$PATH" HOME="$t/home" XDG_DATA_HOME="$t/data"

ssh-keygen -q -t ed25519 -N '' -C test -f "$t/key"
ssh-keygen -q -t ed25519 -N '' -C other -f "$t/other"
sed "s|ssh-ed25519 [A-Za-z0-9+/=]*|$(cut -d' ' -f1,2 "$t/key.pub")|" \
   "$repo/scripts/sunbird-linux.sh" >"$site/plugins/sunbird-linux.sh"

crc() { gzip -c <"$1" | tail -c8 | od -An -N4 -tu4 | tr -d ' \n'; }
sha() { sha256sum <"$1" | cut -c1-64; }
# Writes version.json for loader version $1 from the files the site serves, in
# the layout web/tools/bundle-plugins.ts writes, with sha256 last.
manifest() {
   cat >"$site/version.json" <<EOF
{
  "loader": "$1",
  "loader_crcs": {
    "$loader": $(crc "$site/plugins/$loader")
  },
  "launcher_crcs": {
    "sunbird-linux.sh": $(crc "$site/plugins/sunbird-linux.sh")
  },
  "plugins": {},
  "wasm_plugins": {},
  "sha256": {
    "$loader": "$(sha "$site/plugins/$loader")",
    "sunbird-linux.sh": "$(sha "$site/plugins/sunbird-linux.sh")"
  }
}
EOF
}
sign() {
   rm -f "$site/version.json.sig"
   ssh-keygen -Y sign -f "$1" -n sunbird-update "$site/version.json" 2>/dev/null ||
      fail "ssh-keygen signs version.json"
}
fail() {
   echo "not ok: $1" >&2
   exit 1
}
# The installed loader is still $2's bytes, stamped with version $3.
installed() {
   { cmp -s "$home/libphoenix.so" "$t/$2" && [ "$(cat "$home/version")" = "$3" ]; } || fail "$1"
   echo "ok: $1"
}
update() { "$home/sunbird" --update >/dev/null 2>&1 || true; }

v0=2026.12.05.1100-0000000 v1=2026.12.05.1200-1111111 v2=2026.12.05.1300-2222222
for n in 0 1 2; do printf 'loader %s\n' "$n" >"$t/loader$n"; done
cp "$t/loader1" "$site/plugins/$loader"
manifest $v1
sign "$t/key"
sh "$site/plugins/sunbird-linux.sh" "$t/discord" >/dev/null 2>&1 || fail "the installer runs"
installed "a signed loader installs" loader1 $v1

cp "$t/loader2" "$site/plugins/$loader"
manifest $v2
sign "$t/key"
cp "$t/loader0" "$site/plugins/$loader"
update
installed "a loader whose hash differs is refused" loader1 $v1

cp "$t/loader2" "$site/plugins/$loader"
manifest $v2
sign "$t/key"
printf ' ' >>"$site/version.json"
update
installed "a version.json changed after signing is refused" loader1 $v1

manifest $v2
sign "$t/key"
printf '%s' "$(cat "$site/version.json")" >"$t/trimmed" && mv "$t/trimmed" "$site/version.json"
update
installed "a version.json whose last newline was dropped is refused" loader1 $v1

manifest $v2
sign "$t/other"
update
installed "a version.json signed by another key is refused" loader1 $v1

rm "$site/version.json.sig"
update
installed "a version.json without a signature is refused" loader1 $v1

cp "$t/loader0" "$site/plugins/$loader"
manifest $v0
sign "$t/key"
update
installed "an older signed loader is refused" loader1 $v1

cp "$t/loader2" "$site/plugins/$loader"
manifest $v2
sed "/\"$loader\": \"/d" "$site/version.json" >"$t/unlisted" && mv "$t/unlisted" "$site/version.json"
sign "$t/key"
update
installed "a loader version.json lists no hash for is refused" loader1 $v1

manifest $v2
sign "$t/key"
for _ in 1 2; do PATH="$t/bin:$t/nokeygen" "$home/sunbird" --update >/dev/null 2>&1 || true; done
installed "without ssh-keygen the loader is kept" loader1 $v1
[ "$(wc -l <"$t/notified")" -eq 1 ] || fail "a missing ssh-keygen is reported once"
echo "ok: a missing ssh-keygen is reported once"

update
installed "a newer signed loader installs" loader2 $v2

# A reinstall whose download fails keeps the installed version as the floor.
rm "$site/version.json.sig"
sh "$site/plugins/sunbird-linux.sh" "$t/discord" >/dev/null 2>&1 || true
cp "$t/loader1" "$site/plugins/$loader"
manifest $v1
sign "$t/key"
update
installed "an older signed loader is refused after a failed reinstall" loader2 $v2
cp "$t/loader2" "$site/plugins/$loader"

# An installer forged to match the listed CRC-32 but not the SHA-256.
cp "$site/plugins/sunbird-linux.sh" "$t/genuine.sh"
printf '#!/bin/sh\ntouch "%s/tampered"\n' "$t" >"$site/plugins/sunbird-linux.sh"
manifest $v2
sed "s/$(sha "$site/plugins/sunbird-linux.sh")/$(sha "$t/genuine.sh")/" "$site/version.json" >"$t/forged"
mv "$t/forged" "$site/version.json"
sign "$t/key"
before=$(cat "$home/installer.crc")
"$home/sunbird" >/dev/null 2>&1 || true
{ [ ! -e "$t/tampered" ] && [ "$(cat "$home/installer.crc")" = "$before" ] && [ -e "$t/discord.ran" ]; } ||
   fail "an installer that only matches the CRC-32 never runs"
echo "ok: an installer that only matches the CRC-32 never runs"

printf '# changed\n' | cat "$t/genuine.sh" - >"$site/plugins/sunbird-linux.sh"
manifest $v2
sign "$t/key"
"$home/sunbird" >/dev/null 2>&1 || true
[ "$(cat "$home/installer.crc")" = "$(crc "$site/plugins/sunbird-linux.sh")" ] ||
   fail "a signed new installer replaces the launcher"
echo "ok: a signed new installer replaces the launcher"

# curl would read "localhost:" as a user name and fetch from site.test over plain http.
XDG_DATA_HOME=$t/userinfo SUNBIRD_SITE=http://localhost:@site.test \
   sh "$site/plugins/sunbird-linux.sh" "$t/discord" >/dev/null 2>&1 && fail "a site with a user name is refused"
echo "ok: a site with a user name is refused"

# A localhost test site serves no signature, but its hashes still count.
home=$t/local/sunbird
rm -f "$site/version.json.sig"
XDG_DATA_HOME=$t/local SUNBIRD_SITE=http://127.0.0.1:8000 \
   sh "$site/plugins/sunbird-linux.sh" "$t/discord" >/dev/null 2>&1 || fail "the localhost install runs"
installed "a localhost site needs no signature" loader2 $v2

sh -n "$repo/scripts/sunbird-macos.sh" || fail "sunbird-macos.sh parses"
echo "ok: sunbird-macos.sh parses"
