# jcode-browser-mac: native macOS hwatu daemon (M1)

Offscreen `WKWebView` speaking the same newline-delimited JSON socket
protocol as Linux `hwatud`, so jcode's `browser_hwatu` provider routes to
it with zero protocol changes. Headless by construction: activation
policy `.prohibited`, every window a borderless `NSWindow` at
(-10000,-10000) never ordered front. There is no focus/hand-off path;
humans hand off through the Linux daemon's `focus` verb, never here.

## Layout

- `src/hwatu-mac.swift`: the whole daemon, one `swiftc` file (no Xcode
  project, no bundle, no signature), mirroring the probe style in
  `hwatu/scripts/probes/macos/`.
- `src/launchd.plist`: `com.jcode.hwatu-mac` KeepAlive service.
- `scripts/build.sh`: compile to `dist/hwatu-mac`.
- `scripts/install.sh`: install binary + launchd plist, kickstart.

## M1 verbs

`ping` (reports `engine: wkwebview, transport: native, headless: true`
plus `caps`), `open`, `list`, `close`, `eval`, `navigate`, `wait_load`,
`snapshot`, `get_content`, `screenshot`, `check`. Everything else is an
`err` naming the M1 set, so agents degrade cleanly to the relay daemon.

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

## Known M1 gaps (fall back to relay)

- No `click`/`type`/`scroll`/`press` yet (JS-synthesized input is next),
  no `console`/`net` capture, no persistent profiles, no `motion`/`seek`
  (WAAPI seek renders correctly offscreen per probes; just unwired).
- `check` with `shot_data` writes a daemon-side PNG path instead of
  returning inline base64 (fine locally; remote TCP needs the inline
  form).
- Gap fallback is honest but narrow: a native "unsupported" err on an
  input verb attempts the relay once, but window ids are daemon-scoped,
  so input bound to a native window id still fails (relay answers
  unknown window) and the original native err is surfaced. Full
  input flows need M2 native input verbs, not routing tricks.
- `motion.realtime` is degraded: rAF throttles to 0-1fps offscreen.
- Windows are in-memory only; a daemon restart drops them.
