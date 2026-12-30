# What an extra jcode terminal costs, December 21, 2026

After five identical turns, client RAM per additional serverless terminal fell from **7.87 to 6.92 MiB**. Local went from **7.09 to 6.95 MiB**. The two new ranges overlap. Treat the modes as effectively tied for this workload. Fresh serverless terminals still cost about 210 KiB more than local ones.

## Why was serverless higher?

Local terminals share a daemon. Each new terminal does not pay for another full local harness. Serverless terminals did pay for pages left resident after gateway setup.

- A diagnostic heap profile on the [previously measured build](session-pss-2026-12-20.md) (`9e33c884f`) attributed 1,140 bytes of allocations to collecting the routing manifest, versus 4,567,752 bytes cumulatively to loading native certificate roots. None of those root-loader allocations were live at the snapshot. The second serverless terminal actually had *less* live heap (440,353 vs 484,812 bytes). This profile used a separate allocator for attribution only. The 4.57 MB was allocation traffic, not retained RAM.
- With normal Linux glibc, allocator caches and touched stack pages on a long-lived worker can stay resident after the HTTP client is dropped. Running just pooled bootstrap on a short-lived thread using the existing Tokio reactor reduced mean anonymous memory in terminals 2 through 8 from 6,281 to 5,783 KiB. This isolated change (`e86aadd62`) retained certificate verification, auth, cancellation and timeouts. It does not apply to other platforms or jemalloc builds.
- Both modes paid for duplicate immutable tables. Loading the executable dirtied 3,600 KiB of pages per process before, 3,376 KiB after. The login catalog went from eight copies to one, the compatible-provider catalog from twelve to one and the Unicode case table from two to one. The 224 KiB drop predicted by counting relocation destinations matched the anonymous pages of the executable in `/proc/<pid>/smaps`.
- Terminal launches skip constructing unused subcommands. Help, errors and subcommands still use the full parser. The companion limits scheduler workers to four unless explicitly configured. On this 16-CPU host it went from 18 threads to 6. This is a shared saving, not a saving per terminal.

In a separate mapping check, mean anonymous memory across terminals 2 through 10 fell from 6,321 to 5,455 KiB serverless and from 5,641 to 5,324 KiB local. These diagnostics explain the changes. They are **not** the whole-client PSS numbers below and must not be added to them.

## MiB per additional session

For each repetition, subtract the one-session client proportional set size (PSS) from the ten-session PSS and divide by nine. Report the median of five paired differences. Ranges are the observed minimum and maximum. Changes use unrounded values.

| Workload | Before | Range | After | Range | Change |
|:--|--:|--:|--:|--:|--:|
| Local headless, five turns | 0.61 | 0.58 to 0.71 | 0.62 | 0.61 to 0.64 | +0.02 |
| Serverless headless, five turns | 0.49 | 0.42 to 0.56 | 0.48 | 0.43 to 0.52 | -0.01 |
| Local terminal, five turns | 7.09 | 7.05 to 7.20 | 6.95 | 6.83 to 7.14 | -0.14 |
| Serverless terminal, five turns | 7.87 | 7.67 to 7.89 | 6.92 | 6.86 to 7.10 | -0.95 |
| Local terminal, no turns | 6.39 | 6.26 to 6.49 | 6.10 | 6.05 to 6.18 | -0.29 |
| Serverless terminal, no turns | 7.08 | 7.07 to 7.27 | 6.31 | 6.22 to 6.33 | -0.77 |

Headless runs have no terminal processes. Local marginal PSS was slightly higher and serverless slightly lower, both within the observed variation. There is no clear headless marginal gain.

## Total client PSS in MiB

| Workload | Before, 1 | Before, 10 | After, 1 | After, 10 | Change at 10 |
|:--|--:|--:|--:|--:|--:|
| Local headless, five turns | 56.76 | 62.51 | 56.24 | 61.84 | -0.67 |
| Serverless headless, five turns | 53.92 | 58.03 | 52.93 | 57.64 | -0.39 |
| Local terminal, five turns | 95.03 | 158.85 | 93.98 | 156.32 | -2.53 |
| Serverless terminal, five turns | 93.93 | 164.26 | 92.99 | 155.06 | -9.20 |
| Local terminal, no turns | 86.57 | 144.21 | 85.19 | 140.66 | -3.55 |
| Serverless terminal, no turns | 84.99 | 148.98 | 84.13 | 140.56 | -8.43 |

These are independent column medians. Subtracting the displayed columns need not reproduce the median paired change. At ten active serverless sessions, the terminals alone fell from 117.25 to 107.91 MiB, while the daemon moved from 37.75 to 38.01 and the companion from 8.67 to 8.62. Total client PSS still fell by 9.20 MiB. The corresponding local reduction was 2.53 MiB.

The [raw CSV](session-pss-2026-12-21.csv) includes all 120 samples: two builds, three workloads, two modes, five repeats and two session counts. The totals include the daemon, all terminal clients, any companion and every other live client process. Even short-lived children count: the five local interactive ten-session samples after the change included 888 to 918 KiB each in `other_kib`. Only the test driver with its synthetic APIs and the separate gateway are excluded. The latter has its own column. This measures client RAM, not total infrastructure RAM, peak memory or an arbitrarily long transcript.

## Workload and controls

- Five turns with scripted model replies and real `bash`, `read` and `agentgrep` tools. Sessions counted directory entries, read a README, found a Rust entry point, summarized the fixture and answered `done`. All 2,200 answers and 1,320 tool results were checked. One and ten sessions used separate runs. We sampled one second after the final turn, before reading histories.
- Fresh terminals used no model turns. We opened one terminal and then nine more in the same namespace, checking raw mode, post-attach input echo and ready sessions. Each arm used a single daemon. Interactive trials included one companion and real 80×24 pseudo-terminals.
- Private homes, tmpfs, PID, network and mount namespaces. No external inference, updates or telemetry. Optional memory off. Each client build had its own executable inode. The gateway had a separate executable. For active runs its workspace was empty and only its test model endpoint was changed. We checked the provider, model and attachment count to reject local fallback.
- Each A/B pair ran concurrently in separate namespaces. We alternated order across repeats. No filtering by memory size. An independent reducer verified process charges, pairs and medians. The before column here is a fresh run on the parent of the optimizations, not the numbers from December 20.

Host: Intel Core Ultra X9 388H, 16 logical CPUs, Linux 7.3.6-arch1-2 x86-64, glibc 2.44, Rust 1.99.1, Python 3.14.10. Default features, release optimization level 3, incremental compilation off. SHA-256 identifies these particular executables, not all rebuilds.

| Role | Revision | SHA-256 |
|:--|:--|:--|
| Before | `0e21bac71` | `4bac168172906da7887b611b4a42f176ffba182028e99f7c26ce9991dbf6562a` |
| After | `a0e9d2a13` | `076ba28eec65da57b9c76f0066ef1ae18e8a000177b08703059ec3d8130dbfa8` |
| Active test gateway | `9e33c884f` + fixture change below | `cb3db9fb567d37bcad4885fb69ae6a75f319dbd839eca5f87ee47bf70e09608c` |

## Reproduce

Run from a checkout containing this note, the referenced commits and the new [workload helper](../../scripts/bench_workload_pss.py). Use Python 3.11+, Linux with user namespaces, `unshare`, `ip`, `mount`, `smaps_rollup` and the usual build dependencies. Builds can download dependencies. The measurements themselves are offline. The commands below group by executable for convenience. The published sessions were interleaved as described above.

The **fixture gateway is for this isolated test only**. Build it in a separate source tree and target directory. Never install or deploy it. The normal client, local daemon and fresh-session gateway need no source changes.

```bash
set -euo pipefail
d=$(mktemp -d)
for rev in 0e21bac71 a0e9d2a13 9e33c884f; do
  mkdir "$d/$rev"
  git archive "$rev" | tar -x -C "$d/$rev"
  if [ "$rev" = 9e33c884f ]; then
    python3 -I - "$d/$rev/crates/jcode-app-core/src/serverless_runtime.rs" <<'PY'
from pathlib import Path
import sys
p = Path(sys.argv[1])
s = p.read_text()
assert s.count('native_endpoint: None,') == 1
p.write_text(s.replace('native_endpoint: None,',
    'native_endpoint: Some("http://127.0.0.1:8124/v1/messages".into()),'))
PY
  fi
  (
    export JCODE_BUILD_GIT_HASH="$rev" JCODE_BUILD_GIT_DATE="$(git log -1 --format=%ci "$rev")"
    export CARGO_TARGET_DIR="$d/target-$rev" CARGO_INCREMENTAL=0
    export CARGO_PROFILE_RELEASE_OPT_LEVEL=3 JCODE_RELEASE_BUILD=1
    cd "$d/$rev"
    cargo build --locked --release -p jcode --bin jcode -j 7
  )
done
for rev in 0e21bac71 a0e9d2a13; do
  bin="$d/target-$rev/release/jcode"
  python3 -I scripts/bench_session_pss.py "$bin" --repeats 5 >"$d/$rev-fresh.json"
  for mode in headless interactive; do
    opt=()
    if [ "$mode" = interactive ]; then opt+=(--interactive); fi
    run=(python3 -I scripts/bench_workload_pss.py "$bin" --repeats 5 "${opt[@]}")
    "${run[@]}" >"$d/$rev-$mode-local.json"
    "${run[@]}" --fixture-gateway "$d/target-9e33c884f/release/jcode" >"$d/$rev-$mode-serverless.json"
  done
done
echo "Builds and JSON: $d"
```

The published measurements used the original local and fresh harnesses plus a separate serverless driver. The `--fixture-gateway` option packages that driver for reproduction. It shares the local turn and history checks. A replay checked both counts and modes against both routes. Replay data is not mixed into the table.

### Recalculate from the CSV without building

```python
from collections import defaultdict
import csv
from statistics import median

pairs = defaultdict(dict)
with open('docs/benchmarks/session-pss-2026-12-21.csv') as f:
    for row in csv.DictReader(f):
        group = (row['revision'], row['mode'], row['arm'])
        key = int(row['repeat']), int(row['sessions'])
        assert key not in pairs[group]
        total = sum(int(row[k + '_kib']) for k in ('daemon', 'tui', 'companion', 'other'))
        assert total == int(row['total_kib'])
        pairs[group][key] = total
assert len(pairs) == 12
for group, p in pairs.items():
    assert len(p) == 10
    one, ten = ([p[i, n] for i in range(1, 6)] for n in (1, 10))
    delta = median(b - a for a, b in zip(one, ten))
    print(*group, f'1={median(one)/1024:.2f} 10={median(ten)/1024:.2f} extra={delta/9216:.2f} MiB')
```
