#!/bin/sh
# Starts Sunbird's launcher, installing Discord and Sunbird on the first run.
set -eu

data=$XDG_DATA_HOME
home=$data/sunbird
discord=$data/discord

say() {
   echo "$1"
   notify-send -a Sunbird Sunbird "$1" 2>/dev/null || true
}

# The launcher alone is not enough: a first run can stop before the loader.
if [ ! -f "$home/libphoenix.so" ]; then
   say "Downloading Discord and Sunbird. The first start takes a few minutes."
   mkdir -p "$home"
   # The sandbox has no login from an older Discord to carry over, so the
   # launcher must not warn that it couldn't.
   : >"$home/login-copied"
   # --update installs the build Sunbird supports without asking.
   if sh /app/share/sunbird/install-discord.sh --update "$discord"; then
      for exe in "$discord/bin/discord-phoenix" "$discord/bin/DiscordDevelopment"; do
         [ ! -x "$exe" ] || break
      done
      sh /app/share/sunbird/sunbird-linux.sh "$exe" || true
   fi
   if [ ! -f "$home/libphoenix.so" ]; then
      say "Sunbird couldn't be installed. Check your connection and open Sunbird again."
      exit 1
   fi
fi
python3 -I /app/share/sunbird/rpc-bridge.py &
exec "$home/sunbird" "$@"
