# jcode-browser-mac: native macOS hwatu daemon (M1 read path, M2 input)

Offscreen `WKWebView` speaking the same newline-delimited JSON socket
protocol as Linux `hwatud`, so jcode's `browser_hwatu` provider routes to
it with zero protocol changes. Headless by construction: activation
policy `.prohibited`, every window a borderless `NSWindow` at
(-10000,-10000) never ordered front. There is no focus/hand-off verb;
a page that needs a human (MIT Touchstone, CAPTCHA, Duo) is answered
with the SSO/login page as data, and the human completes auth in their
own browser or through the Linux relay's `focus` verb, never here.

## Layout

- `src/hwatu-mac.swift`: the whole daemon, one `swiftc` file (no Xcode
  project, no bundle, no signature), mirroring the probe style in
  `hwatu/scripts/probes/macos/`.
- `src/launchd.plist`: `com.jcode.hwatu-mac` KeepAlive service.
- `scripts/build.sh`: compile to `dist/hwatu-mac`.
- `scripts/install.sh`: install binary + launchd plist, kickstart.

## M1/M2/M3/M4/M5/M6/M7 verbs

`ping` (reports `engine: wkwebview, transport: native, headless: true`
plus `caps`), `open`, `list`, `close`, `eval`, `navigate`, `wait_load`,
`snapshot`, `get_content`, `screenshot`, `check`, M2 input verbs
`click`, `type`, `scroll`, `press`, M3 `console`, M4 `motion`, `seek`,
`expect`, `resize`, `diff`, M5 `net`, M6 `clear_site_data`, and M7
`clock`. Everything else is an `err` naming what is missing, so agents
degrade cleanly to the relay daemon.

M2 input is JS-synthesized and therefore untrusted
(`isTrusted === false`): click dispatches the full pointer sequence
after scrollIntoView, type sets values through the native setter with
`input`/`change` events (select/checkbox/contenteditable handled),
scroll supports selector/to_y/by_pages with landing reports, press
covers Tab/Enter/Escape/ArrowLeft/ArrowRight with DOM focus semantics.
`trusted: true` is honestly rejected (needs compositor injection);
use the relay for trusted input.

M3 console capture closes the verify loop: a document-start user script
wraps `console.*` and listens for errors/unhandled rejections, posting
to a per-window 500-entry buffer; navigation failures and HTTP >= 400
come from the navigation delegate. `clear` drains, `limit` tails. The
jcode browser tool exposes it as first-class `action: console`
(hwatu-only; Firefox errors honestly).

M4 verification verbs close the measurement loop: `motion` reads the
declared animation inventory with the same JS as Linux verify.rs
(`observe` honestly rejected: rAF throttles offscreen); `seek` pauses
and pins `currentTime` (probe-proven to render correctly offscreen);
`expect` polls existence/text/absence plus layout visibility
hit-testing; `resize` sets the offscreen frame and reports measured
size plus dpr; `diff` compares window-vs-window or window-vs-baseline
with tolerance, match percent, flood-filled regions, worst region, and
optional heatmap. Gate on `significant_regions == 0`.

Crash lesson: animation timings can be non-finite (`iterations:
Infinity`), and `try! JSONSerialization` turns that into a daemon
SIGABRT. Motion sanitizes non-finite values to strings, and the reply
encoder answers err instead of crashing on anything unserializable.

M5 net answers "did the request fire": the navigation delegate logs
every navigation (method, URL, start) and completes entries on
response (status, MIME, duration) or failure; Performance API resource
entries merge typed subresources (stylesheet, script, image, xhr) that
WKWebView never reports to the delegate. `clear` drains, `limit`
tails. First-class `action: net` in the browser tool. Honest limit:
redirect-chain entries may lack status when the response URL no longer
matches the request URL; documents always carry status.

M6 profiles match the Linux contract: same name shares cookies and
storage, different names isolate, absent is the persistent default.
Each name maps to a stable `WKWebsiteDataStore` identifier in
`~/.hwatu/profiles/manifest.json`, so persistent cookies survive
daemon restarts (session cookies correctly expire). `clear_site_data`
wipes a whole profile or one host. Live verified: profA/profB cookie
isolation, same-name sharing, post-clear empty, post-restart
persistence with `max-age`.

M7 virtual clock ports Linux hwatud clock.rs verbatim: the wrapper
(src/clock.js, embedded at build time) is installed document-start on
every view, dormant passthrough until first pause/step/set. pause,
resume, step, set, status, and seedRandom dispatch to
`window.__hwatu_clock`. Live verified: step 1000ms fired exactly 60
rAF ticks offscreen (native rAF never ticks headless; the clock drives
it), timers fired, performance.now tracked virtual, seed 42 fixed
Math.random. This is also what makes script-driven animation testable
headless where seek cannot reach.

## Measured latency (2026-09-23, Mac17,8, n=10 warm, same method)

| verb | native (`~/.hwatu/hwatu.sock`) | relay (`/tmp/hwatu-501.sock` via Docker) |
|---|---|---|
| `eval` | median 0.3ms | median 39.2ms |
| `snapshot` | median 0.6ms | median 31.8ms |

The gap is transport, not engine: direct Unix socket versus socat relay
plus Docker/Xvfb hops. Page loads remain network-bound on both.

## Threading (load-bearing)

- The socket accept loop runs on a GCD worker; `handle()` runs there.
- Every WebKit/AppKit touch hops to main via `mainSync` while `app.run`
  keeps the main runloop free. Completions wake worker semaphores.
- Never spin `RunLoop.current` from a handler: two threads pumping one
  runloop starves sources on long loads (measured: `check` eval timed
  out at 45s), and the first `WKWebView` init must run on main
  (`EXC_BREAKPOINT` in `runInitializationCode` otherwise), hence the
  prewarm view at startup.

## Known gaps (fall back to relay)

- `trusted: true` input needs compositor injection; JS synthesis covers
  the untrusted default the agent tool sends.
- `check` with `shot_data` writes a daemon-side PNG path instead of
  returning inline base64 (fine locally; remote TCP needs the inline
  form).
- `motion.realtime` is degraded: rAF throttles to 0-1fps offscreen.
- Windows are in-memory only; a daemon restart drops them.

## Proven boundary: canvas.mit.edu (2026-09-23)

Public pages work headless in one call: `check` on canvas.mit.edu
returns the login page title plus link structure as JSON, no window.
Clicking the MIT Students entry drives the flow natively to the
Touchstone SSO landing (`Touchstone@MIT : Please Authenticate`), where
headless ends: personal certificates are retired and auth needs the
human. Authenticated Canvas remains relay plus human cert flow or a
logged-in profile, which does not exist yet on native.
