# Release visuals in Kitty

[Visual changes](https://jcode.sh/releases#visual-changes) compares the **same example session** in two real Jcode CLI releases. A local Unix socket supplies example history and events, not rendered text. Each unmodified TUI runs in a PTY. Kitty parses its output, measures the font cells and draws the terminal into an offscreen EGL surface. No desktop screenshot, model call, real chat, or hand-painted terminal is involved.

## Render a comparison

Use x86-64 Linux with unprivileged user, network and PID namespaces (`unshare`), Mesa software OpenGL/EGL, Noto Sans Mono, Symbols Nerd Font Mono and emoji fallback fonts. Use Python 3.12+ with Pillow and WebP support visible to `python3 -I`. Install Git, `gh` with public release read access, Kitty's system build dependencies (see `docs/build.rst` at the pinned revision), a C compiler, `pkg-config`, SIMDe headers and the Slang shader compiler (`slangc`). The build does not install or replace a terminal, and does not need Go, a GPU, a display or root.

From the Jcode repository root:

```sh
# Once per build directory. Includes a render smoke test.
scripts/release_visuals/build-kitty.sh

out=$(mktemp -d "${JCODE_SCRATCH_DIR:-${TMPDIR:-/tmp}}/visuals.XXXXXXXX")
scene=changelog/visuals/v1.10.1/model-picker.json
python3 scripts/release_visuals/render.py --output "$out" "$scene"
python3 scripts/release_visuals/render.py --check --output "$out" "$scene"
```

- `build-kitty.sh` applies the offscreen changes from Jeremy Huang's Kitty fork to upstream `kovidgoyal/kitty` at `d471f2968e7828dcfec15e021d44ae0b1ca8e733`. The Kitty changes are GPLv3, see [COPYING](COPYING). Build and capture with the same Python interpreter. The default tree is `${XDG_CACHE_HOME:-~/.cache}/jcode/kitty-render`. For a separate build, pass a **new** directory to the builder and `--kitty DIR` to the renderer. `KITTY_SOURCE` can point at a local Git checkout containing the pin. `KITTY_SYMBOLS_FONT` can supply the TTF directly. `KITTY_DEPS` optionally names a directory containing `slang/bin/slangc` and `simde/simde/`.
- The default path checks stable release metadata with `gh`, verifies the archive SHA-256 against GitHub on each run, and extracts only the Linux executable under the `jcode/visual-releases` cache. It never installs a CLI. For offline development, `--bin-dir DIR` reads trusted raw executables at `DIR/1.10.0/jcode` and `DIR/1.10.1/jcode` for the example above. This bypasses download verification, not version or process identity checks. Use the default path for publication.
- The child gets a fresh home, isolated Jcode data and socket, no inherited credentials and no external network. This is not a filesystem sandbox. Use only trusted executables and synthetic fixtures. Do not disable isolation if namespaces are unavailable. Keep the scratch path short enough for a Unix socket.
- `--check` compares all three output files byte for byte without writing the destination. Run with the same fonts, Mesa, Kitty, Pillow and WebP versions. To verify the full archive, use `--check --output ../jcode-website/public/release-visuals changelog/visuals/v*/*.json` instead of a single scene. `python3 -m unittest scripts/release_visuals/test_render.py` runs the offline unit tests without Kitty or downloads.

## Write a scene

Create `changelog/visuals/vX.Y.Z/<short-slug>.json` with the release metadata. Start from [a static tool result](../../changelog/visuals/v1.10.0/quiet-search.json), [a keyboard-driven queue](../../changelog/visuals/v1.9.0/numbered-queue.json), or [a hosted error with an unsent draft](../../changelog/visuals/v1.11.0/resume-local.json).

1. Set `before` and `after` to the previous and new stable tags. Write a short `title`, a one-sentence `caption`, and `alt_before` and `alt_after` that tell a reader what differs. The filename becomes a permanent URL slug.
2. Give both versions the same `size` in columns and rows, `history` object, and a `ready` regex for the initial screen. Optional `queue_mode: true` changes the starting config for both clients.
3. Optional `steps` each contain one action: `{"event": {...}}` sends a server event, `{"keys": "Check docs\r"}` writes PTY input, and `{"wait": "queued"}` waits for visible text. Use the actual public UI, not a separate script for each side. Do not put private examples, paths or account data anywhere in the scene.
4. Set `expect.before` and `expect.after` to regexes for the final visible states. Use `crop.first` and `crop.last` to include a range of whole rows, anchored independently by regex on each screen. Include the assertions, but exclude unrelated timestamps, usage counters, session chrome and animation. Never fix a bad capture by retouching pixels.

Both sides are run twice. The renderer rejects unstable frames, different geometry, missing state assertions, suspected private content and empty diffs. Only the crop and surrounding padding are saved. The lossless WebPs have no overlays. `comparison.json` records the caption, alt text, changed rectangles, geometry, release versions, executable digests and scene digest. Review the images and highlights yourself. Automated privacy checks are not exhaustive.

## Publish after the release is public

1. Keep the pre-release [Discord requirements](../../changelog/README.md) separate. If both correctly versioned trusted binaries are already available, `--bin-dir DIR --discord-dir changelog/discord` can also compose a PNG for each scene using an existing `target/debug/jcode-compose` or `--composer PATH`. `highlight_side` can be `before`, `after` or `both` for that PNG. Do not relabel a development binary or build a release locally for a remote-only release.
2. After verifying publication, render the new `changelog/visuals/vX.Y.Z/*.json` into scratch using the **published** binaries. Inspect both frames, the text, and the diff for each scene. If necessary, fix a fixture in a follow-up commit, never move a tag.
3. In a clean website checkout based on the deployed branch, copy only the reviewed `vX.Y.Z/<slug>/{before.webp,after.webp,comparison.json}` into `public/release-visuals/`. Preserve `gallery.css`, `gallery.js`, existing scenes and unrelated work. Never copy raw frames, logs, binaries or caches. Run `python3 tools/changelog/generate.py` and `python3 -m unittest discover -s tools/changelog` there, then verify the gallery with the website's browser tests.
4. Publish through the website's normal deployment workflow. Verify the production link `https://jcode.sh/releases#visual-vX.Y.Z-<slug>` on desktop and mobile, including **Show diff**, **Enlarge**, and the link from the matching release. A CLI tag or website build alone does not verify the live gallery.
