#!/bin/bash
# Screenshot Watcher - monitors for jcode screenshot signals
#
# This script watches the signal directory and captures screenshots
# when jcode signals that a specific UI state is ready.
#
# Usage: ./screenshot_watcher.sh [window_id]
#
# Start jcode with: /screenshot-mode on

set -e

resolve_runtime_dir() {
    if [ -n "${JCODE_RUNTIME_DIR:-}" ]; then
        printf '%s\n' "$JCODE_RUNTIME_DIR"
        return
    fi
    if [ -n "${XDG_RUNTIME_DIR:-}" ]; then
        printf '%s\n' "$XDG_RUNTIME_DIR"
        return
    fi
    if [ "$(uname -s)" = "Darwin" ] && [ -x /usr/bin/getconf ]; then
        local darwin_tmp
        if darwin_tmp="$(/usr/bin/getconf DARWIN_USER_TEMP_DIR 2>/dev/null)" && [ -n "$darwin_tmp" ]; then
            darwin_tmp="${darwin_tmp%/}"
            case "$darwin_tmp" in
                /*)
                    printf '%s/jcode\n' "$darwin_tmp"
                    return
                    ;;
            esac
        fi
    fi
    printf '/tmp/jcode-%s\n' "$(id -u)"
}

RUNTIME_DIR="$(resolve_runtime_dir)"
SIGNAL_DIR="${RUNTIME_DIR}/jcode-screenshots"
OUTPUT_DIR="$(dirname "$0")/../docs/screenshots"
WINDOW_ID="${1:-}"

mkdir -p "$OUTPUT_DIR"
mkdir -p -m 700 "$RUNTIME_DIR" "$SIGNAL_DIR"

# Get window ID if not provided
if [ -z "$WINDOW_ID" ]; then
    echo "Tip: Pass window ID as argument, or we'll use focused window for each capture"
fi

echo "🎬 Screenshot Watcher"
echo "   Signal dir: $SIGNAL_DIR"
echo "   Output dir: $OUTPUT_DIR"
echo "   Window ID: ${WINDOW_ID:-<focused>}"
echo ""
echo "Waiting for signals... (Ctrl+C to stop)"
echo "Enable in jcode with: /screenshot-mode on"
echo ""

capture_signal() {
    local file="$1"
    local state_name="${file%.ready}"
    local signal_path="$SIGNAL_DIR/$file"
    local output_path="$OUTPUT_DIR/${state_name}.png"

    echo "📸 Signal: $state_name"

    # Read metadata from signal file
    if [ -f "$signal_path" ]; then
        cat "$signal_path" | jq . 2>/dev/null || true
    fi

    # Small delay to ensure UI is fully rendered
    sleep 0.15

    # Focus window if ID provided, otherwise use current focus
    if [ -n "$WINDOW_ID" ]; then
        niri msg action focus-window --id "$WINDOW_ID"
        sleep 0.1
    fi

    # Capture screenshot
    niri msg action screenshot-window --path "$output_path"

    # Clear the signal
    rm -f "$signal_path"

    echo "   ✅ Saved: $output_path"
    echo ""
}

# Try inotifywait first, fall back to polling
if command -v inotifywait &>/dev/null; then
    echo "Using inotifywait for efficient watching..."
    inotifywait -m -e create -e modify "$SIGNAL_DIR" 2>/dev/null | while read -r dir event file; do
        if [[ "$file" == *.ready ]]; then
            capture_signal "$file"
        fi
    done
else
    echo "Using polling (install inotify-tools for better performance)..."
    SEEN_FILES=""
    shopt -s nullglob
    while true; do
        for file in "$SIGNAL_DIR"/*.ready; do
            [ -e "$file" ] || continue
            basename_file=$(basename "$file")
            if [[ ! " $SEEN_FILES " =~ " $basename_file " ]]; then
                capture_signal "$basename_file"
                SEEN_FILES="$SEEN_FILES $basename_file"
            fi
        done
        sleep 0.2
    done
fi
