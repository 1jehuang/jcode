#!/usr/bin/env bash
# Update the dashboard in place. Running reload-capable windows detect the rename.
set -euo pipefail
cd "$(dirname "$0")/.."
justrust build --locked --profile selfdev -p jcode-serverless-tui
bin_dir="${JCODE_DASHBOARD_BIN_DIR:-$HOME/.local/bin}"
mkdir -p -- "$bin_dir"
stage=$(mktemp "$bin_dir/.jcode-serverless-tui.XXXXXXXX")
desktop_stage=''
trap 'rm -f -- "$stage" "$desktop_stage"' EXIT
install -m 755 -- "${CARGO_TARGET_DIR:-target}/selfdev/jcode-serverless-tui" "$stage"
mv -fT -- "$stage" "$bin_dir/jcode-serverless-tui"
printf 'Updated %s/jcode-serverless-tui\n' "$bin_dir"
# Sibling dashboards select their mode by launch name.
ln -sfnT -- jcode-serverless-tui "$bin_dir/jcode-onboarding-tui"
ln -sfnT -- jcode-serverless-tui "$bin_dir/jcode-sandbox-tui"
printf 'Updated %s/jcode-sandbox-tui\n' "$bin_dir"

# A custom bin directory stages binaries only unless given an applications dir.
if [[ "$bin_dir" == "$HOME/.local/bin" || -n ${JCODE_DASHBOARD_APPLICATIONS_DIR:-} ]]; then
    apps="${JCODE_DASHBOARD_APPLICATIONS_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/applications}"
    desktop=jcode-sandbox-dashboard.desktop
    mkdir -p -- "$apps"
    desktop_stage=$(mktemp "$apps/.$desktop.XXXXXXXX")
    # Resolve only the directory: the symlink name selects the sandbox view.
    launcher="$(realpath -- "$bin_dir")/jcode-sandbox-tui"
    # Exec also parses quoted arguments and % field codes after desktop escapes.
    desktop_string() {
        sed -z 's/\\/\\\\/g; s/\n/\\n/g; s/\r/\\r/g; s/\t/\\t/g'
    }
    try_exec=$(printf '%s' "$launcher" | desktop_string)
    exec_arg=$(printf '%s' "$launcher" | sed 's/["`$\\]/\\&/g; s/%/%%/g' | desktop_string)
    while IFS= read -r line; do
        path=$try_exec
        if [[ $line == Exec=* ]]; then path=$exec_arg; fi
        printf '%s\n' "${line/@SANDBOX_TUI@/"$path"}"
    done < "crates/jcode-serverless-tui/$desktop" > "$desktop_stage"
    chmod 644 -- "$desktop_stage"
    mv -fT -- "$desktop_stage" "$apps/$desktop"
    printf 'Updated %s/%s\n' "$apps" "$desktop"
fi
