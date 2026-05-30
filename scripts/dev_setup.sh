#!/bin/bash
# CarpAI Developer Setup — installs optimized toolchain
# Run: source scripts/dev_setup.sh

echo "=== CarpAI Dev Toolchain Setup ==="

# 1. sccache: shared compilation cache (2-10x speedup)
if ! command -v sccache &>/dev/null; then
    echo "Installing sccache..."
    cargo install sccache
fi
export RUSTC_WRAPPER=sccache
export SCCACHE_DIR="$HOME/.cache/sccache"
mkdir -p "$SCCACHE_DIR"
echo "  sccache: enabled ($SCCACHE_DIR)"

# 2. cargo-nextest: 2-3x faster test runner
if ! command -v cargo-nextest &>/dev/null; then
    echo "Installing cargo-nextest..."
    cargo install cargo-nextest
fi
echo "  cargo-nextest: enabled"

# 3. bacon: background auto-check on save
if ! command -v bacon &>/dev/null; then
    echo "Installing bacon (optional: cargo install bacon)"
fi

echo ""
echo "=== Quick Commands ==="
echo "  cargo check -p carpai-core       # verify core compiles"
echo "  cargo nextest run -p carpai-core --lib  # fast tests"
echo "  cargo bench --bench performance_baseline  # benchmarks"
echo "  bacon check -p carpai-core      # background auto-check"
echo ""
echo "=== Setup Complete ==="
