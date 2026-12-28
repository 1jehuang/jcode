# Release visuals in Kitty

[Visual changes](https://jcode.sh/releases#visual-changes) compares the **same example session** in two real Jcode CLI releases. A local Unix socket supplies example history and events, not rendered text. Each unmodified TUI runs in a PTY. Kitty parses its output, measures the font cells and draws the terminal into an offscreen EGL surface. No desktop screenshot, model call, real chat, or hand-painted terminal is involved.

## Render a comparison

Use x86-64 Linux with unprivileged user, network and PID namespaces (`unshare`), Mesa software OpenGL/EGL, Noto Sans Mono, Symbols Nerd Font Mono and emoji fallback fonts. Use Python 3.12+ with Pillow and WebP support visible to `python3 -I`. Install Git, `gh` with public release read access, Kitty's system build dependencies (see `docs/build.rst` at the pinned revision), a C compiler, `pkg-config`, SIMDe headers and the Slang shader compiler (`slangc`). The build does not install or replace a terminal, and does not need Go, a GPU, a display or root.

From the Jcode repository root:

```sh
# Once per build directory. Includes a render smoke test.
scripts/release_visuals/build-kitty.sh

out=$(mktemp -d "${JCODE_SCRATCH_DIR:-${TMPDIR:-/tmp}}/visuals.XXXXXXXX")
scene=changelog/visuals/v1.12.0/usage-header.json
python3 scripts/release_visuals/render.py --output "$out" "$scene"
python3 scripts/release_visuals/render.py --check --output "$out" "$scene"
```

- `build-kitty.sh` applies the offscreen changes from Jeremy Huang's Kitty fork to upstream `kovidgoyal/kitty` at `d471f2968e7828dcfec15e021d44ae0b1ca8e733`. The Kitty changes are GPLv3, see [COPYING](COPYING). Build and capture with the same Python interpreter. The default tree is `${XDG_CACHE_HOME:-~/.cache}/jcode/kitty-render`. For a separate build, pass a **new** directory to the builder and `--kitty DIR` to the renderer. `KITTY_SOURCE` can point at a local Git checkout containing the pin. `KITTY_SYMBOLS_FONT` can supply the TTF directly. `KITTY_DEPS` optionally names a directory containing `slang/bin/slangc` and `simde/simde/`.
- The default path checks stable release metadata with `gh`, verifies the archive SHA-256 against GitHub on each run, and extracts only the Linux executable under the `jcode/visual-releases` cache. It never installs a CLI. For offline development, `--bin-dir DIR` reads trusted raw executables at `DIR/1.11.7/jcode` and `DIR/1.12.0/jcode` for the example above. This bypasses download verification, not version or process identity checks. Use the default path for publication.
- The child gets a fresh home, isolated Jcode data and socket, no inherited credentials and no external network. This is not a filesystem sandbox. Use only trusted executables and synthetic fixtures. Do not disable isolation if namespaces are unavailable. Keep the scratch path short enough for a Unix socket.
- `--check` compares all three output files byte for byte without writing the destination. Run with the same fonts, Mesa, Kitty, Pillow and WebP versions. To verify the full archive, use `--check --output ../jcode-website/public/release-visuals changelog/visuals/v*/*.json` instead of a single scene. `python3 -m unittest scripts/release_visuals/test_render.py` runs the offline unit tests without Kitty or downloads.

## Write a scene

Show the **whole terminal**, just as Mobile shows the whole phone. Start from the [usage card](../../changelog/visuals/v1.12.0/usage-header.json), [held follow-up](../../changelog/visuals/v1.12.0/held-input.json), or [scrolled diagnostics](../../changelog/visuals/v1.12.0/missing-count.json). Save the recipe as `changelog/visuals/vX.Y.Z/<short-slug>.json`.

1. Set `before` and `after` to the previous and new stable tags. Write a short `title`, a one-sentence `caption`, and `alt_before` and `alt_after` that tell a reader what differs. The filename becomes a permanent URL slug.
2. Give both versions the same `size` in columns and rows, `history` and `ready` regex. Start at **80×24**, or **64×24** for narrow layouts. Pick a short, specific example that gives the change context. Both clients get an empty `~/atlas` project under a disposable home, with the performance tier fixed and startup updates marked as seen. Set `queue_mode: true` for queues.
3. Optional `steps` each contain one action. `{"event": {...}}` sends a server event, `{"keys": "Check docs\r"}` writes PTY input, and `{"wait": "queued"}` waits for visible text. Adjacent events arrive together. Separate them with a wait when the intermediate state matters. In the [completed search](../../changelog/visuals/v1.12.0/search-time.json), standard terminal focus-out (`\u001b[O`) and focus-in (`\u001b[I`) reports let the client drain the receipt in one batch before resuming input. Do not use real accounts, paths, or private data.
4. Set `expect.before` and `expect.after` to regexes for the final visible states. Use `focus.first` and `focus.last` to bracket the relevant rows. Each frame must contain its assertion **inside** these anchors. The same regexes locate each side independently, so a reflow moves the outline, never the screenshot. For example:

   ```json
   {"focus": {"first": "╭─ Usage", "last": "Design team"}}
   ```

5. For moving elements, optional `capture_when` selects a visible animation phase **after** the state has settled. Never mask timers, substitute text or retouch pixels.

From v1.12.0, strips and viewports smaller than 64×24 are rejected. Earlier `crop` recipes remain reproducible. Each side runs twice. The whole frame must pass privacy and pixel-stability checks, and the aligned focus areas must actually differ. Review every row yourself, including account names and the footer.

Each lossless WebP contains the original terminal plus one cell of padding per edge, without a baked-in outline. `comparison.json` records `source.viewport: "full"`, geometry, version and digest evidence. `before_regions` and `regions` are the before and after outlines, respectively, each a single `[x, y, width, height]` rectangle in padded image pixels.

## Publish after the release is public

1. Keep the pre-release [Discord requirements](../../changelog/README.md) separate. If both correctly versioned trusted binaries are already available, `--bin-dir DIR --discord-dir changelog/discord` can also compose a PNG for each scene using an existing `target/debug/jcode-compose` or `--composer PATH`. Use a current composer. The renderer passes `--before-focus` and `--after-focus` automatically. Check both full frames and both outlines. Do not relabel a development binary or build a release locally for a remote-only release.
2. After verifying publication, render the new `changelog/visuals/vX.Y.Z/*.json` into scratch using the **published** binaries. Inspect both frames, the text, and the diff for each scene. If necessary, fix a fixture in a follow-up commit, never move a tag.
3. In a clean website checkout based on the deployed branch, copy only the reviewed `vX.Y.Z/<slug>/{before.webp,after.webp,comparison.json}` into `public/release-visuals/`. Preserve `gallery.css`, `gallery.js`, existing scenes and unrelated work. Never copy raw frames, logs, binaries or caches. Run `python3 tools/changelog/generate.py --render-discord`, review the grouped PNGs and generated index, run `python3 -m unittest discover -s tools/changelog` there, and verify the gallery with the website's browser tests.
4. Publish through the website's normal deployment workflow. Verify the production link `https://jcode.sh/releases#visual-vX.Y.Z-<slug>` on desktop and mobile, including **Show diff**, **Enlarge**, and the link from the matching release. A CLI tag or website build alone does not verify the live gallery.
