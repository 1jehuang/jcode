#!/usr/bin/env bash
# Update the dashboard in place. Running reload-capable windows detect the rename.
set -euo pipefail
cd "$(dirname "$0")/.."
justrust build --profile selfdev -p jcode-serverless-tui
bin_dir="${JCODE_DASHBOARD_BIN_DIR:-$HOME/.local/bin}"
mkdir -p -- "$bin_dir"
stage=$(mktemp "$bin_dir/.jcode-serverless-tui.XXXXXXXX")
trap 'rm -f -- "$stage"' EXIT
install -m 755 -- "${CARGO_TARGET_DIR:-target}/selfdev/jcode-serverless-tui" "$stage"
mv -fT -- "$stage" "$bin_dir/jcode-serverless-tui"
printf 'Updated %s/jcode-serverless-tui\n' "$bin_dir"
# The onboarding dashboard is the same binary selected by its launch name.
ln -sfnT -- jcode-serverless-tui "$bin_dir/jcode-onboarding-tui"
