#!/bin/bash
# Build the native macOS hwatu daemon (requires macOS + swiftc).
set -u
cd "$(dirname "$0")/.."
mkdir -p dist
swiftc -O src/hwatu-mac.swift -o dist/hwatu-mac
echo "built dist/hwatu-mac"
