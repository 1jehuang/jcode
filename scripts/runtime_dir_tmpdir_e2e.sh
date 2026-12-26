#!/usr/bin/env bash
# End-to-end check that TMPDIR never moves the daemon socket.
#
# Resolves the socket with the given jcode binary under TMPDIR unset, /tmp
# and a scratch dir, and with the TypeScript SDK under yet another TMPDIR,
# and requires one answer. It only resolves: no server is started or dialled
# and no directory is created.
#
# usage: scripts/runtime_dir_tmpdir_e2e.sh <jcode-binary> [scratch-dir]
set -euo pipefail

bin=${1:?path to a built jcode binary}
scratch=${2:-$(mktemp -d)}
root=$(cd "$(dirname "$0")/.." && pwd)
clean=(env -u JCODE_RUNTIME_DIR -u XDG_RUNTIME_DIR -u JCODE_SOCKET -u JCODE_API_SOCKET)

resolve() { "${clean[@]}" "$@" "$bin" debug socket-path | sed -n 2p; }

unset_tmp=$(resolve env -u TMPDIR)
slash_tmp=$(resolve env TMPDIR=/tmp)
scratch_tmp=$(resolve env TMPDIR="$scratch")
sdk=$("${clean[@]}" TMPDIR="$scratch/sdk" node --input-type=module -e \
  "import { legacySocketPath } from '$root/sdk/typescript/dist/index.js'; console.log(legacySocketPath());")

printf 'TMPDIR unset    %s\nTMPDIR=/tmp     %s\nTMPDIR=scratch  %s\nSDK TMPDIR=C    %s\n' \
  "$unset_tmp" "$slash_tmp" "$scratch_tmp" "$sdk"
if [ "$unset_tmp" != "$slash_tmp" ] || [ "$unset_tmp" != "$scratch_tmp" ] || [ "$unset_tmp" != "$sdk" ]; then
  echo "FAIL: the socket path depends on TMPDIR" >&2
  exit 1
fi
case "$unset_tmp" in
  "$scratch"*) echo "FAIL: the socket follows the scratch TMPDIR" >&2; exit 1 ;;
esac
echo "OK: one socket under every TMPDIR: $unset_tmp"
