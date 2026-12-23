# RAM per additional Jcode terminal, December 23, 2026

After five turns, the median cost of another interactive terminal went from **6.91 to 6.46 MiB local** and **7.07 to 6.72 MiB serverless**. The largest saving came in a separate workload that loaded a long formatted reply at 160×50 and shrank the terminals to 80×24: **14.95 to 9.82 MiB local** and **14.31 to 9.98 MiB serverless**.

These are client-side measurements of two matched Linux release builds. The baseline is a new run on `92d6e3683`, not the [December 21 results](session-pss-2026-12-21.md). The candidate is `492f9513b`. Neither column mixes in earlier candidates, workstation-built clients or live production traffic.

## Cost per extra session

Proportional set size (PSS) divides shared memory among the processes that map it. For each build, route, workload and repetition, compute **(PSS for ten sessions − PSS for one session) / 9**. The table shows the median of seven such values in MiB and the observed range. Changes use unrounded values. “Lower” counts paired repetitions where the candidate used less. The four long-reply rows on each route are checkpoints of the same sessions, not independent trials.

| Workload | Before (min to max) | After (min to max) | Change, MiB | Change, % | Lower |
|:--|--:|--:|--:|--:|--:|
| Local, five turns | 6.91 (6.82 to 7.17) | 6.46 (6.33 to 6.57) | -0.457 | -6.6% | 7/7 |
| Serverless, five turns | 7.07 (6.81 to 7.44) | 6.72 (6.41 to 6.98) | -0.358 | -5.1% | 6/7 |
| Local, fresh | 6.19 (6.12 to 6.23) | 5.68 (5.54 to 5.76) | -0.511 | -8.3% | 7/7 |
| Serverless, fresh | 6.34 (6.27 to 6.47) | 5.89 (5.82 to 5.98) | -0.444 | -7.0% | 7/7 |
| Local, long, 160×50 | 10.38 (9.99 to 10.57) | 8.85 (8.36 to 9.01) | -1.530 | -14.7% | 7/7 |
| Serverless, long, 160×50 | 9.79 (9.59 to 9.90) | 8.52 (8.41 to 8.67) | -1.269 | -13.0% | 7/7 |
| Local, long, 133×42 | 11.91 (11.52 to 12.10) | 9.68 (9.24 to 9.85) | -2.228 | -18.7% | 7/7 |
| Serverless, long, 133×42 | 11.21 (11.11 to 11.30) | 9.34 (9.24 to 9.49) | -1.875 | -16.7% | 7/7 |
| Local, long, 102×32 | 13.33 (12.96 to 13.51) | 9.59 (9.40 to 9.92) | -3.747 | -28.1% | 7/7 |
| Serverless, long, 102×32 | 12.69 (12.55 to 12.75) | 9.75 (9.62 to 9.89) | -2.944 | -23.2% | 7/7 |
| Local, long, 80×24 | 14.95 (14.58 to 15.13) | 9.82 (9.64 to 10.17) | -5.131 | -34.3% | 7/7 |
| Serverless, long, 80×24 | 14.31 (14.17 to 14.38) | 9.98 (9.87 to 10.11) | -4.331 | -30.3% | 7/7 |
| Local, headless | 0.62 (0.52 to 0.76) | 0.69 (0.68 to 0.83) | +0.071 | +11.5% | 1/7 |
| Serverless, headless | 0.53 (0.45 to 0.65) | 0.53 (0.40 to 0.64) | -0.002 | -0.4% | 4/7 |

The candidate used less per additional terminal at **83 of 84** paired interactive checkpoints. In serverless five-turn repetition 5, the one-session total fell by 4.46 MiB, more than the 3.10 MiB drop at ten. That made the marginal cost 0.15 MiB higher. In that pair, `other_kib` contributed 869 KiB at one session before and 895 KiB at ten after, and zero in the other two snapshots.

Headless sessions are a control, not a terminal saving. Their marginal changes were +0.071 MiB local and -0.002 MiB serverless.

## Total client PSS in MiB

| Workload | Before, 1 | Before, 10 | After, 1 | After, 10 | Change at 10 |
|:--|--:|--:|--:|--:|--:|
| Local, five turns | 93.46 | 156.38 | 91.62 | 149.63 | -6.75 |
| Serverless, five turns | 93.09 | 156.77 | 91.28 | 151.72 | -5.05 |
| Local, fresh | 85.28 | 140.82 | 83.35 | 134.36 | -6.46 |
| Serverless, fresh | 83.12 | 140.18 | 81.93 | 134.85 | -5.33 |
| Local, long, 160×50 | 96.65 | 190.07 | 94.03 | 172.55 | -17.52 |
| Serverless, long, 160×50 | 96.12 | 184.52 | 93.54 | 169.95 | -14.57 |
| Local, long, 133×42 | 98.17 | 205.33 | 95.00 | 181.45 | -23.89 |
| Serverless, long, 133×42 | 97.64 | 198.80 | 94.53 | 178.56 | -20.24 |
| Local, long, 102×32 | 99.69 | 219.48 | 95.53 | 181.85 | -37.63 |
| Serverless, long, 102×32 | 99.09 | 213.24 | 94.95 | 182.67 | -30.57 |
| Local, long, 80×24 | 101.31 | 235.68 | 95.73 | 184.29 | -51.39 |
| Serverless, long, 80×24 | 100.71 | 229.44 | 95.17 | 184.99 | -44.45 |
| Local, headless | 56.56 | 61.93 | 55.87 | 62.52 | +0.58 |
| Serverless, headless | 53.66 | 58.41 | 54.80 | 59.86 | +1.45 |

Each total is a column median. Subtracting those medians need not reproduce the within-repetition calculation above. At ten regular active sessions, the terminal processes alone went from 101.18 to 96.41 MiB local and 109.13 to 104.24 MiB serverless. With ten sessions resized to 80×24 after the long reply, total client PSS fell by 51.39 MiB locally and 44.45 MiB in serverless mode.

The [raw CSV](session-pss-2026-12-23.csv) has **392 snapshots from 196 isolated runs**, in KiB. Each total includes one shared daemon, every terminal, the companion when interactive, and any other live client processes, including short-lived children. We read Linux `smaps_rollup` across the private PID namespace, not a sum of RSS or just a walk of direct children. Only the test driver with its synthetic APIs and the separate gateway are excluded. The latter has its own column. This is settled client memory, not a peak, system-wide RAM or the cost of the remote service.

## What changed

- **Every terminal:** release codegen units went from 256 to 16. Self-development builds retain 256. The CLI builds large SSH, replay and ambient command futures outside the main dispatcher. The terminal keeps the same boxed app from startup through the remote event loop. In a separate mapping check, anonymous pages in the executable fell from 3,368 to 3,156 KiB per terminal, matching the pages targeted by loader relocations. Median anonymous resident memory in the main stack mapping after five turns went from 302 to 152 KiB. These are diagnostics from terminals 2 through 10 in two runs per route, not savings to add to PSS.
- **Replies:** the terminal decodes a protocol line directly in its receive buffer. It releases excess capacity after large bursts. Markdown can borrow unchanged text, move fitting spans and wrap other lines from borrowed runs instead of making a copy per word.
- **When resizing:** the renderer leaves modest growth room in both frame buffers and trims them after large shrinks. Oversized rendered messages and selection rows can move into the prepared transcript rather than leaving a duplicate in each width's cache. Large histories preferentially keep two recent layouts under the existing hard limits. These policies affect derived data, not the retained conversation.
- **Selection:** wrapping, highlighting, keyboard movement and copying use the widths of the displayed cells. An unpainted tab no longer shifts the selection. If a Markdown style change splits a joined emoji, the whole grapheme keeps its first style.

## Workload and checks

- **Fresh:** open one 80×24 pseudo-terminal, then add nine more to that daemon. Each must enter raw mode, attach, echo input and report a ready session with no turns.
- **Five turns:** separate one- and ten-session runs. A scripted model exercises real `bash`, `read` and `agentgrep` calls, a short project summary and a final reply. Check the provider, model, attachments, complete histories and tool outputs. Sample one second after the last reply before fetching history. The regular interactive case uses 80×24. Headless runs use no TUI or companion.
- **Long reply:** replace turn four with 850 numbered Markdown items (116,339 UTF-8 bytes). Start at 160×50. At each smaller size scroll up and down, add a draft fragment, wait for its echo and settle for a second. At 80×24 check all draft fragments, the cursor, scroll offsets, final layout and clearing without sending another turn. The matrix verified 4,620 answers and 2,772 tool results in total.
- **Isolation:** private PID, network and mount namespaces, tmpfs, homes, runtime paths, sockets and executable inodes. No live inference, updates or telemetry. Optional memory off. Only serverless runs start a gateway and check for local fallback. They use the same test gateway for both builds in active runs and a separate copy of the corresponding unmodified client in fresh runs.
- **Pairing:** both builds ran concurrently in distinct namespaces. We alternated launch order, route order and the order of one versus ten active sessions between repetitions. No outliers removed. A second calculation checked each recorded process, role, total and pairing.

### Rendering and input checks

Separate PTY tests compared 120 pairs of styled frames across lists, rich text, dense formatting, code, tables and chat. Of 4,752 row pairs, 4,490 matched exactly. The other 262 differed only in elapsed times, information panel placement or padding, or both. The check covered the panel borders where they join the scrollbar. All 150 clipboard captures on the candidate passed, including reverse drags, tabs in fenced code, combining marks and joined emoji crossing a style boundary. The tests also checked that the highlighted cells agreed with copied text.

All 1,440 idle input echoes and 768 mid-stream echoes arrived. The streaming check sent the long reply as 127 paced deltas, resized three times and verified the draft and cursor after each of eight inputs in 24 runs per build and route. The sender paused 35 ms per delta and waited for each input echo and state check before continuing. Across routes, the median / p95 echo time went from 4.98 / 15.95 to 5.35 / 16.71 ms idle and from 4.96 / 14.34 to 4.77 / 12.12 ms while streaming.

These probes use the same builds but are not part of the PSS samples. The timings measure local input to PTY echo on a shared machine, not network latency. They do not establish a speedup.

## Reproduce

Host: Intel Core Ultra X9 388H, 16 logical CPUs, x86-64 Linux 7.3.6-arch1-2, glibc 2.44, Python 3.14.10. Both clients were built on the same hosted toolchain with Rust 1.99.1, LLD 23.1.1, default features, release optimization level 3 and incremental compilation off. SHA-256 identifies the particular binaries, not every rebuild.

| Role | Revision | SHA-256 |
|:--|:--|:--|
| Before | `92d6e3683` | `f57449a0861932db597cafe32ce903721e489daaa557e849c8a5d9be2e67e199` |
| After | `492f9513b` | `0b9e6b92fc661c83b3eff4624529abdf3619cbdbb958b6cef07eb43e099a01f3` |
| Active fixture gateway | `9e33c884f` plus the test-only change below | `cb3db9fb567d37bcad4885fb69ae6a75f319dbd839eca5f87ee47bf70e09608c` |

For a quick local check, run `python3 -I scripts/bench_workload_pss.py PATH_TO_JCODE --interactive --resize --repeats 1`. The JSON includes `median_by_size_mib`. Omit `--resize` for the ordinary five turns. See the [workload](../../scripts/bench_workload_pss.py), [resize steps](../../scripts/bench_workload_resize.py) and [fresh trial](../../scripts/bench_session_pss.py).

<details>
<summary>Recalculate the tables from the checked-in CSV without building Jcode</summary>

Run from the repository root. For a new run, substitute the generated `charges.csv` path.

```python
from collections import defaultdict
from statistics import median
import csv

samples = defaultdict(dict)
with open('docs/benchmarks/session-pss-2026-12-23.csv', newline='') as f:
    for row in csv.DictReader(f):
        group = row['mode'], row['arm'], row['revision']
        key = int(row['repeat']), int(row['sessions'])
        assert key not in samples[group]
        total = sum(int(row[k + '_kib']) for k in ('daemon', 'tui', 'companion', 'other'))
        assert total == int(row['total_kib'])  # gateway is separate
        samples[group][key] = total / 1024
assert len(samples) == 28
for mode, arm in sorted({(m, a) for m, a, _ in samples}):
    parts = []
    for rev in ('92d6e3683', '492f9513b'):
        p = samples[mode, arm, rev]
        assert len(p) == 14
        one, ten = ([p[i, n] for i in range(1, 8)] for n in (1, 10))
        extra = [(b - a) / 9 for a, b in zip(one, ten)]
        parts.append((extra, median(extra), median(ten)))
        print(mode, arm, rev, f'1={median(one):.2f} 10={median(ten):.2f}',
              f'extra={median(extra):.2f} ({min(extra):.2f} to {max(extra):.2f}) MiB')
    (xs, x, t), (ys, y, u) = parts
    print(f'change={y-x:+.3f} MiB ({100*(y-x)/x:+.1f}%), at ten={u-t:+.2f} MiB,',
          sum(b < a for a, b in zip(xs, ys)), 'of 7 lower')
```

</details>

<details>
<summary>Build the matched pair and reproduce the complete matrix</summary>

Run from a checkout containing the three commits. Use Bash, Python 3.11+, Linux user namespaces, readable `/proc/<pid>/smaps_rollup`, `unshare`, `mount`, `ip` and the normal build dependencies. Set `TMPDIR` to an absolute path on an executable, disk-backed filesystem with space for three Cargo target directories. Build both clients in the same environment. Dependency downloads may require network access, but the trials are offline. **Never install or deploy the fixture gateway.** Its only source change points the model endpoint to loopback in a disposable source archive. The driver calls the pinned scripts' single-run options to interleave builds at every session count. CSV row order is immaterial.

```bash
set -euo pipefail
d=$(mktemp -d)
for rev in 92d6e3683 492f9513b 9e33c884f; do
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
    cargo build --locked --release -p jcode --bin jcode -j 6
  )
done

python3 -I - "$d" <<'PY'
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import csv, hashlib, json, os, subprocess, sys

root = Path(sys.argv[1])
builds = ['92d6e3683', '492f9513b']
scripts = root / builds[1] / 'scripts'
bins = {r: root / f'target-{r}/release/jcode' for r in [*builds, '9e33c884f']}
ids = {}
for r, path in bins.items():
    with path.open('rb') as f:
        ids[r] = hashlib.file_digest(f, 'sha256').hexdigest()
assert len(set(ids.values())) == 3

def trial(rev):
    fresh = mode == 'fresh'
    script = 'bench_session_pss.py' if fresh else 'bench_workload_pss.py'
    args = [sys.executable, '-I', '-B', scripts / script, bins[rev]]
    args += ['--_arm', arm] if fresh else ['--_count', str(n)]
    if not fresh and mode != 'headless':
        args += ['--interactive']
    if not fresh and arm == 'serverless':
        args += ['--fixture-gateway', bins['9e33c884f']]
    if mode == 'long':
        args += ['--resize']
    data = subprocess.check_output(args, timeout=200, env={'PATH': os.defpath})
    result = json.loads(data)
    assert result['sha256'] == ids[rev]
    assert result['provider'] == ('Claude' if arm == 'local' else 'serverless')
    if not fresh:
        assert result['sessions'] == n and result['verified_answers'] == 5*n and result['tool_results'] == 3*n
        assert result.get('gateway_sha256') == (ids['9e33c884f'] if arm == 'serverless' else None)
    (root / f'{rev}-{mode}-{arm}-{i}-{n}.json').write_bytes(data)
    return rev, result

roles = ['daemon', 'tui', 'companion', 'other', 'gateway']
with (root / 'charges.csv').open('x', newline='') as f, ThreadPoolExecutor(2) as pool:
    out = csv.writer(f, lineterminator='\n')
    out.writerow('revision mode arm repeat sessions total_kib daemon_kib tui_kib companion_kib other_kib gateway_excluded_kib'.split())
    for i in range(1, 8):
        step = 1 if i % 2 else -1
        for arm in ['local', 'serverless'][::step]:
            for mode in ['interactive', 'long', 'fresh', 'headless']:
                for n in ([0] if mode == 'fresh' else [1, 10][::step]):
                    for rev, result in pool.map(trial, builds[::step]):
                        for count in ([n] if n else [1, 10]):
                            sample = result if n else result[f'p{count}']
                            for snap in [sample, *sample.get('resize', [])]:
                                label = 'long-%dx%d' % tuple(snap['size']) if mode == 'long' else mode
                                charge = Counter()
                                for p in snap['processes'].values():
                                    charge[p['role']] += int(p['pss_mib'] * 1024)
                                total = sum(charge[k] for k in roles[:-1])
                                assert total == snap['total_mib'] * 1024
                                out.writerow([rev, label, arm, i, count, total, *(charge[k] for k in roles)])
PY
echo "Builds, JSON and charges.csv: $d"
```

</details>
