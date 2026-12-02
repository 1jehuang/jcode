#!/usr/bin/env bash
# Purpose: Run a Cargo command through hosted justrust in CI, falling back to local cargo.
# Run a Cargo command via hosted justrust in CI when JCODE_API_KEY is available,
# falling back to local cargo on fork PRs or when hosted justrust is disabled.
set -euo pipefail

if [[ $# -lt 1 ]]; then
  echo "usage: justrust_ci_run.sh <cargo-subcommand> [args...]" >&2
  exit 1
fi

subcmd="$1"
shift

if [[ "${JUSTRUST_CI_DISABLE:-0}" != "1" ]] && [[ -n "${JCODE_API_KEY:-}" ]] && command -v justrust >/dev/null 2>&1; then
  extra=()
  prev=""
  for arg in "$@"; do
    [[ "$arg" != "--" ]] || break
    if [[ "$arg" == "--target=aarch64-apple-darwin" ]] || [[ "$prev" == "--target" && "$arg" == "aarch64-apple-darwin" ]]; then
      extra+=(--host-platform=macos)
      break
    fi
    prev="$arg"
  done
  # Large workspace rustc units exceed 5 GiB each. Serialize CI compilers
  # rather than letting hosted core-count defaults exhaust the memory slot.
  export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
  # Concurrent CI jobs share the same checkout path on hosted machines.
  # A daemon-private source tree prevents another job's sync replacing it.
  export JUSTRUST_HOSTED_MIRROR_ISOLATION=1
  exec justrust "$subcmd" --remote "${extra[@]}" "$@"
fi

exec cargo "$subcmd" "$@"
