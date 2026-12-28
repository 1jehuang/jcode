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
  local config=$1 invariant=${2:-} action=${3:-} model=${4:-ReloadRecovery} status=0
  local log="$logs/$config.log" evidence
  [[ ! -e "$work/$config.checked" ]] || { echo "Duplicate TLC case: $config" >&2; exit 1; }
  printf '\nRunning %s with %s.cfg\n' "$model" "$config"
  java -Xmx1g -XX:+UseParallelGC -cp "$jar" tlc2.TLC \
    -workers 1 -seed 1 -fp 0 -config "$config.cfg" \
    -metadir "$work/$config" "$model.tla" >"$log" 2>&1 || status=$?
  cat -- "$log"
  if [[ -z $invariant ]]; then
    [[ $status == 0 ]]
    grep -Fq 'Model checking completed. No error has been found.' "$log"
    grep -Fq ', 0 states left on queue.' "$log"
  else
    # TLC exit 12 is an invariant violation, not a parser/network/Java failure.
    [[ $status == 12 ]]
    grep -Fxq "Error: Invariant $invariant is violated." "$log"
    grep -Fq 'State 1: <Initial predicate>' "$log"
    if [[ -n $action ]]; then grep -Fq "last |-> \"$action\"" "$log"; fi
    # Additional literal trace evidence distinguishes mutations of one invariant.
    for evidence in "${@:5}"; do grep -Fq -- "$evidence" "$log"; done
  fi
  touch "$work/$config.checked"
}
run fixed
run recovered-upgrade
run legacy-upgrade RuntimePreserved ExecNewClient
# Require the actual bug direction and omitted-mode/default interaction.
grep -q 'runtime |-> "Serverless"' "$logs/legacy-upgrade.log"
grep -q 'intended |-> "Local"' "$logs/legacy-upgrade.log"
grep -q 'reexecMode |-> "unspecified"' "$logs/legacy-upgrade.log"
grep -q 'defaultServerless |-> TRUE' "$logs/legacy-upgrade.log"
grep -q 'clientVersion |-> "Old"' "$logs/legacy-upgrade.log"
grep -q 'clientVersion |-> "New"' "$logs/legacy-upgrade.log"
run fail-open-account NoWrongAccountTurn RunTurn
grep -q 'turnAccount |-> "personal"' "$logs/fail-open-account.log"
grep -q 'expected |-> "work"' "$logs/fail-open-account.log"
printf '\nPASS: corrected/recovered models and both scoped counterexamples checked.\n'
run hosted-fixed '' '' HostedIsolation
run hosted-worker NoForeignResult '' HostedIsolation
run hosted-recovery NoForeignTurn '' HostedIsolation
printf '\nPASS: hosted ownership and both isolation counterexamples checked.\n'
run turn-fixed '' '' TurnIsolation
run turn-cancel SameTurn '' TurnIsolation
run turn-inject SameTurn '' TurnIsolation
printf '\nPASS: solo/shared turn equivalence and both interference controls checked.\n'

# The witness configurations use the fixed protocol and negate a desired
# reachable state. A dead or always-denying protocol cannot pass these checks.
run owner-fixed '' '' OwnerDevice
run owner-witness NoOwnerWitness FinishAfterCancel OwnerDevice \
  '<Replace ' '<NewTurn ' '<Select ' '<Dispatch ' '<Cancel '
run owner-tenant OwnerDispatchAuthorized Dispatch OwnerDevice \
  'caller |-> "B"' 'used |-> [owner |-> "A"'
run owner-implicit OwnerDispatchAuthorized Dispatch OwnerDevice 'State 2: <Dispatch '
run owner-name OwnerDispatchAuthorized Dispatch OwnerDevice '<Replace '
run owner-expired OwnerDispatchAuthorized Dispatch OwnerDevice '<Expire '
run owner-cancelled OwnerDispatchAuthorized Dispatch OwnerDevice '<Cancel '
run owner-ended OwnerDispatchAuthorized Dispatch OwnerDevice '<EndTurn '
run owner-inherit OwnerDispatchAuthorized Dispatch OwnerDevice '<NewTurn '
printf '\nPASS: owner dispatch, late completion witness and seven controls checked.\n'

run github-fixed '' '' GitHubCommand
run github-witness NoGitWitness FinishAfterEnd GitHubCommand \
  'last |-> "BeginUpload"' '<Forward ' '<EndTurn '
run github-owner PrivateSandboxOnly Issue GitHubCommand 'target |-> "owner"'
run github-unverified PrivateSandboxOnly Issue GitHubCommand 'target |-> "unverified"'
run github-egress GitUseAuthorized BeginUpload GitHubCommand \
  'guest |-> "192.0.2.1"' 'peer |-> "192.0.2.2"'
run github-turn GitUseAuthorized BeginUpload GitHubCommand '<NewTurn '
run github-command GitUseAuthorized BeginUpload GitHubCommand '<DropCommand ' 'command |-> 2'
run github-post-command GitUseAuthorized Forward GitHubCommand 'last |-> "BeginUpload"' '<DropCommand '
run github-post-turn GitUseAuthorized Forward GitHubCommand 'last |-> "BeginUpload"' '<Cancel '
printf '\nPASS: GitHub issue and use, late completion witness and seven controls checked.\n'

# A stale artifact from an earlier run is not evidence for this checkout.
for cfg in *.cfg; do
  if [[ ! -e "$work/${cfg%.cfg}.checked" ]]; then
    echo "Missing TLC case: $cfg" >&2
    exit 1
  fi
done
