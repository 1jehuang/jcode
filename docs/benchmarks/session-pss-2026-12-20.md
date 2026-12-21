# jcode session memory, December 20, 2026

How much RAM does another session add when jcode is already running? We compared two jcode commits on one Linux host. **These are not standalone process sizes, peak usage, or a new comparison with other agents.** Model replies were scripted. The agent loop, tool execution, terminal clients and daemon were real.

## Additional memory per session

For each trial, subtract total proportional set size (PSS) with one session from the total with ten and divide by nine. Report the **median of five such differences** in MiB (1 MiB = 1,024 KiB). Ranges are the smallest and largest of those five observations. Percentages use the unrounded medians.

| Workload | Before (MiB) | Range | After (MiB) | Range | Reduction |
|:--|--:|--:|--:|--:|--:|
| Headless, five turns | 1.41 | 1.34 to 1.42 | **0.67** | 0.46 to 0.85 | 52% |
| Local terminal, five turns | 8.89 | 8.65 to 8.97 | **7.21** | 7.08 to 7.52 | 19% |
| Fresh local terminal | 7.49 | 7.39 to 7.58 | **6.55** | 6.47 to 6.58 | 13% |
| Fresh serverless terminal | 8.01 | 7.92 to 8.18 | **7.19** | 7.16 to 7.21 | 10% |

## Total memory, including shared processes

| Workload | Before, 1 session | Before, 10 | After, 1 session | After, 10 |
|:--|--:|--:|--:|--:|
| Headless, five turns | 58.27 | 70.93 | 56.09 | 62.02 |
| Local terminal, five turns | 96.91 | 176.87 | 94.25 | 159.09 |
| Fresh local terminal | 87.79 | 155.39 | 86.12 | 145.01 |
| Fresh serverless terminal | 86.06 | 158.20 | 84.00 | 148.90 |

All totals are medians in MiB. Each column is summarized independently, so subtracting two displayed totals may not reproduce the additional-session figure. Use the pairs in the [raw KiB data](session-pss-2026-12-20.csv) instead. The results describe the interval from one to ten sessions, not a prediction for arbitrary concurrency or a long transcript.

## What ran

- **Five turns:** one or ten concurrent local sessions in separate, fresh runs. A loopback endpoint returned fixed responses using the Claude provider format. Each session counted files with `bash`, read a README, searched for `fn main` with `agentgrep`, summarized the fixture and answered `done`. The next round waited for every session. We sampled one second after the last round, before inspecting full histories. The harness checked the answers, all three tool results, session identities, live counts, model choice and attachments. Headless sessions used the daemon directly. Interactive sessions used real 80×24 pseudo-terminals.
- **Fresh terminals:** one then ten 80×24 terminals in the same run. Each had a distinct ready session on the same daemon. The harness checked raw terminal mode, typed a probe without Enter, waited for visible echo and allowed one second to settle. No model turns or token usage. The serverless case used the real gateway on loopback with fixture account and vault endpoints.
- **Accounting:** sum `Pss:` in `/proc/<pid>/smaps_rollup` across the private PID namespace. PSS divides shared pages among processes that map them. Count the daemon, each terminal, one companion for terminal runs and any other client-side processes, including detached children. Exclude only the Python harness (which hosts the HTTP fixtures) and the simulated remote gateway process. The latter has its own column and separate executable inode. No external inference or remote infrastructure memory is included.
- **Controls:** clean configuration, isolated temporary filesystem, private PID and network namespaces, loopback only, updates and telemetry off, `JCODE_TEST_SESSION=1` and `JCODE_MEMORY_ENABLED=0` (optional memory feature off). Both builds used the `claude-sonnet-4-6` model identifier without contacting the service. Terminal emulators, editors and other programs outside the namespace are not part of the totals. Workload, history, build profile, terminal dimensions and library sharing can change these results.

## Reproduce

Before: [`c9516e5e0`](https://github.com/1jehuang/jcode/commit/c9516e5e02b762d86a71e24423815136ecf3a412). After: [`9e33c884f`](https://github.com/1jehuang/jcode/commit/9e33c884f319f459d396fad8b8042fb84c720549). Local daemons now share tool definitions only after comparing the complete session-specific catalogs. Clients avoid keeping duplicate transcripts and use the terminal’s existing previous frame instead of keeping a third copy. The changes also defer buffers until needed and limit per-terminal worker threads. They preserve the observer’s 256-event window and do not shorten saved histories. See the [source comparison](https://github.com/1jehuang/jcode/compare/c9516e5e0...9e33c884f).

Host: Intel Core Ultra X9 388H, 16 logical CPUs, x86-64 Linux 7.3.6-arch1-2, glibc 2.44, Rust 1.99.1, Python 3.14.10. Both are default-feature release builds with optimization level 3 and incremental compilation off, in separate, initially empty target directories. The measured executable SHA-256 values identify these particular builds. Rebuilding elsewhere need not produce identical hashes.

| Revision | SHA-256 |
|:--|:--|
| `c9516e5e0` | `79789249cc460d39218e4c92d0a042a379a659666c04550fe00c5743a0296704` |
| `9e33c884f` | `7cd1e42b4c09c5dbc6ac9b01ff43c626df00bd9470e7998f8ab9870cb8cdbd2b` |

Run from a full checkout with the two commits, Cargo build dependencies, Python 3.11+, `unshare` with user namespaces enabled, `mount`, `ip` and readable `smaps_rollup`. The build may download dependencies. The benchmarks themselves are offline. Both versions use the **after** revision's [terminal harness](../../scripts/bench_session_pss.py) and [workload harness](../../scripts/bench_workload_pss.py).

```bash
set -eu
d=$(mktemp -d)
git worktree add --detach "$d/before" c9516e5e02b762d86a71e24423815136ecf3a412
git worktree add --detach "$d/after" 9e33c884f319f459d396fad8b8042fb84c720549
for build in before after; do
  (
    cd "$d/$build"
    export CARGO_TARGET_DIR="$d/target-$build" CARGO_INCREMENTAL=0
    export CARGO_PROFILE_RELEASE_OPT_LEVEL=3 JCODE_RELEASE_BUILD=1
    export JCODE_BUILD_GIT_HASH=$(git rev-parse --short HEAD)
    export JCODE_BUILD_GIT_DATE=$(git log -1 --format=%ci)
    cargo build --locked --release -p jcode --bin jcode -j 7
    "$CARGO_TARGET_DIR/release/jcode" --no-selfdev --no-update --version
  )
done
for build in before after; do
  bin="$d/target-$build/release/jcode"
  python3 -I "$d/after/scripts/bench_workload_pss.py" "$bin" --repeats 5 > "$d/$build-headless.json"
  python3 -I "$d/after/scripts/bench_workload_pss.py" "$bin" --interactive --repeats 5 > "$d/$build-interactive.json"
  python3 -I "$d/after/scripts/bench_session_pss.py" "$bin" --repeats 5 > "$d/$build-fresh.json"
done
echo "Worktrees, builds and JSON results: $d"
```

The commands group runs by executable for convenience. For the published sample we interleaved the two executables, reversing the order of modes on even repeats. Within the five-turn tests we alternated whether one or ten sessions ran first. Each sample had to match the expected executable hash and process topology. There was no filtering by memory size.

### Check the published table without rebuilding

Run this from the repository root. The CSV records 80 samples: two revisions × four modes × five trials × two session counts. `tui_kib` sums terminal clients, `other_kib` counts any extra children, and `gateway_excluded_kib` is not part of `total_kib`.

```python
import csv
from collections import defaultdict
from statistics import median

pairs = defaultdict(dict)
with open('docs/benchmarks/session-pss-2026-12-20.csv') as f:
    for row in csv.DictReader(f):
        key = row['mode'], row['revision'], int(row['repeat'])
        n = int(row['sessions'])
        total = int(row['total_kib'])
        assert total == sum(int(row[k + '_kib']) for k in ('daemon', 'tui', 'companion', 'other'))
        assert n not in pairs[key]
        pairs[key][n] = total
assert len(pairs) == 40
for mode in ('headless', 'interactive', 'local', 'serverless'):
    extra = []
    for rev in ('c9516e5e0', '9e33c884f'):
        trials = [pairs[mode, rev, i] for i in range(1, 6)]
        totals = [median(t[n] for t in trials) / 1024 for n in (1, 10)]
        costs = [(t[10] - t[1]) / (9 * 1024) for t in trials]
        extra.append(median(costs))
        print(mode, rev, '1, 10, extra, min, max (MiB):',
              *(f'{v:.2f}' for v in [*totals, extra[-1], min(costs), max(costs)]))
    print(f'Reduction: {1 - extra[1] / extra[0]:.0%}')
```
