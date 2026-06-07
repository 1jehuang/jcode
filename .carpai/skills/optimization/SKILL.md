---
name: optimization
description: Performance optimization — measure first, then improve. Target latency, throughput, memory, or CPU.
allowed-tools: bash, read, write, grep, cargo-bench, cargo-test
version: "1.0"
category: development
---

# Optimization — Measure First, Then Improve

## Process
1. **Benchmark baseline**: `cargo bench` — record current numbers
2. **Profile hotspot**: use `perf`/`flamegraph` to find bottleneck
3. **Hypothesize**: "X is slow because Y"
4. **Optimize**: make targeted change
5. **Re-benchmark**: confirm improvement
6. **Verify correctness**: `cargo test`

## Common Patterns
- Algorithmic: O(n²) → O(n log n)
- Allocation: pre-allocate, reuse buffers
- Caching: memoize expensive computations
- Parallelism: `rayon` or `tokio::spawn` for independent work
- I/O: batch reads, async streaming

## Rules
- Never optimize without a benchmark
- Target the bottleneck, not random code
- Verify correctness after every optimization
- Document the trade-off (speed vs readability)
