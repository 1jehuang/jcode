#!/usr/bin/env bash
# Pinned upstream release, never vendor the jar or write state into the checkout.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
version=1.7.4
sha256=936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88
cache="${TLC_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/jcode-tlc}"
mkdir -p -- "$cache"
jar="$cache/tla2tools-$version.jar"
verify() { printf '%s  %s\n' "$sha256" "$1" | sha256sum --check --status; }
if [[ ! -f "$jar" ]]; then
  download=$(mktemp "$cache/download.XXXXXX")
  trap 'rm -f -- "$download"' EXIT
  curl --fail --location --retry 2 --proto '=https' \
    "https://github.com/tlaplus/tlaplus/releases/download/v$version/tla2tools.jar" \
    --output "$download"
  verify "$download" || { echo 'TLC download SHA-256 mismatch' >&2; exit 1; }
  mv -- "$download" "$jar"
  trap - EXIT
fi
verify "$jar" || { echo "TLC cache SHA-256 mismatch: $jar" >&2; exit 1; }
work=$(mktemp -d "${TMPDIR:-/tmp}/jcode-tlc.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
if [[ -n ${TLC_RESULTS_DIR:-} ]]; then
  mkdir -p -- "$TLC_RESULTS_DIR"
  logs=$(realpath "$TLC_RESULTS_DIR")
else
  logs="$work"
fi
run() {
  local config=$1 invariant=${2:-} action=${3:-} status=0
  java -Xmx1g -XX:+UseParallelGC -cp "$jar" tlc2.TLC \
    -workers 1 -seed 1 -fp 0 -config "$config.cfg" \
    -metadir "$work/$config" ReloadRecovery.tla >"$logs/$config.log" 2>&1 || status=$?
  cat -- "$logs/$config.log"
  if [[ -z $invariant ]]; then
    [[ $status == 0 ]] && grep -q 'Model checking completed. No error has been found.' "$logs/$config.log"
  else
    # TLC exit 12 is an invariant violation, not a parser/network/Java failure.
    [[ $status == 12 ]] &&
      grep -q "Invariant $invariant is violated" "$logs/$config.log" &&
      grep -q 'State 1: <Initial predicate>' "$logs/$config.log" &&
      grep -q "last |-> \"$action\"" "$logs/$config.log"
  fi
}
run fixed
run recovered-upgrade
run legacy-reload RemoteIsolation LegacyLocalFallback
run legacy-upgrade RemoteIsolation LegacyLocalFallback
# This counterexample must actually cross the daemon upgrade boundary while
# the old client remains alive, not merely repeat the old/old reload case.
grep -q 'last |-> "UpgradeDaemon"' "$logs/legacy-upgrade.log"
grep -q 'daemonVersion |-> "new"' "$logs/legacy-upgrade.log"
run account-loss SavedAccountsSafe ExecNewClient
printf '\nPASS: fixed/recovered models and all three expected counterexamples checked.\n'
