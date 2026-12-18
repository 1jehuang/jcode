#!/usr/bin/env bash
# Render one PNG per release "Visual & UI" bullet from real TUI frames.
# Usage: scripts/render_release_screenshots.sh <out-dir> [version-prefix]
set -euo pipefail
out="${1:?out dir}"; prefix="${2:-}"
mkdir -p "$out"
root="$(cd "$(dirname "$0")/.." && pwd)"
cargo test -p jcode-tui --lib release_screenshots -- --ignored --nocapture 2>&1 \
  | grep '^RELEASE_SHOT ' | while read -r _ name json; do
      printf '%s' "$json" > "$out/$name.json"
      cargo run --quiet --locked --manifest-path "$root/crates/jcode-compose/Cargo.toml" -- --cells "$out/$name.json" \
        --output "$out/${prefix}${name}.png"
      rm "$out/$name.json"
      echo "$out/${prefix}${name}.png"
    done
