#!/bin/bash
# Install hwatu-mac: binary to ~/.jcode/bin, launchd KeepAlive service.
# The jcode hwatu provider prefers ~/.hwatu/hwatu.sock (native) when it
# answers, so no client config changes are needed.
set -u
cd "$(dirname "$0")/.."
BIN="$HOME/.jcode/bin/hwatu-mac"
PLIST="$HOME/Library/LaunchAgents/com.jcode.hwatu-mac.plist"
mkdir -p "$HOME/.jcode/bin" dist
[ -x dist/hwatu-mac ] || ./scripts/build.sh
cp dist/hwatu-mac "$BIN"
sed "s|/tmp/jcode-hwatu-mac/hwatu-mac|$BIN|" src/launchd.plist > "$PLIST"
launchctl unload "$PLIST" 2>/dev/null || true
launchctl load "$PLIST"
sleep 2
printf '{"cmd":"ping"}\n' | socat -t 5 STDIO UNIX-CONNECT:"$HOME/.hwatu/hwatu.sock"
echo
echo "installed $BIN"
