# Changelog entries

User-facing changelog entries for jcode releases. One JSON file per release,
written by the agent during `/cut-release`, reviewed in the release diff, and
consumed by jcode.sh and the GitHub release body.

## Files

- `v<version>.json` - one entry per release (e.g. `v0.34.0.json`).
- `index.json` - newest-first list of released versions with dates, so
  consumers can discover entries without directory listings.
- `visuals/v<version>/<bullet-slug>.json` - a reproducible, synthetic session
  for a [Kitty before/after comparison](../scripts/release_visuals/README.md).
  Keep scene inputs here, not the generated website files.
- `discord/v<version>.json` - optional custom Discord announcement override.
  Omit it unless you need custom copy or before/after images. If an override
  exists when editing `v<version>.json`, update or remove it in the same commit
  so Discord never posts stale notes.

Discord gets **one message per release**. Put the most important changes first.
The sender uses the GitHub notes or joins the override's `messages` sections
in order. Do not split notes to fit Discord or add continuation headings. If
the result exceeds 2,000 UTF-16 units, the post keeps a short digest and a link
to the full release. The full changelog belongs on GitHub.

## Entry schema

```json
{
  "version": "0.34.0",
  "date": "2026-07-02",
  "title": "Optional short release name",
  "highlights": [
    "One-sentence, user-facing description of the most important change."
  ],
  "visual_ui": [
    "Visual and interface changes, such as clearer status indicators."
  ],
  "improvements": [
    "Smaller user-visible improvements."
  ],
  "fixes": [
    "Bug fixes described by their user-visible effect."
  ]
}
```

## index.json schema

```json
{
  "entries": [
    { "version": "0.34.0", "date": "2026-07-02" }
  ]
}
```

## Writing guidelines

- Write for users of jcode, not contributors. Describe the effect, not the
  implementation ("swarm agents no longer lose retried commands", not
  "close mutation-dedup races").
- Skip internal-only changes entirely: refactors, CI, test-only, code moves.
  If a release is purely internal, say so in a single `improvements` item like
  "Internal reliability and performance work."
- One sentence per item. No trailing periods needed, but be consistent within
  an entry.
- `highlights` is for the 1-3 changes a user would actually notice or care
  about. Other visual/interface changes go in `visual_ui`, and remaining changes
  go in `improvements` or `fixes`. Omit empty arrays.
- `visual_ui` is optional and contains user-visible visual or interface changes.
  It renders as a dedicated **Visual & UI** section after **Highlights** and
  before **Improvements**. Like the other sections, it is an array of strings.
  Older entries without it render unchanged. Avoid repeating an item across
  sections.
- For each visible CLI change, including ones in `highlights`, add one scene
  to the release metadata. Use matching example data, keys and terminal size.
  Show the **whole terminal** (normally 80×24, minimum 64×24). Assert each
  state and outline the changed rows with `focus.first` and `focus.last`. Keep
  the prompt, surrounding output and status line visible. Do not publish strips.
  See the [scene examples and capture instructions](../scripts/release_visuals/README.md).
  Do not invent a visible difference for nonvisual changes.
- For Discord, each `visual_ui` bullet still needs a separate reviewed PNG
  **before tagging**. When both versioned executables are already available,
  the Kitty renderer's `--bin-dir` and `--discord-dir changelog/discord`
  can generate it from the same scene. Otherwise, capture matching TUI frames
  (e.g. `client:cells:80x24`) at the scene size in an isolated example session.
  Use `jcode-compose --before-cells OLD --after-cells NEW --sanitize` with a
  short `--title`, versioned `--before-label` and `--after-label`, and **both**
  `--before-focus LEFT TOP RIGHT BOTTOM` and `--after-focus LEFT TOP RIGHT BOTTOM`.
  Measure each rectangle in that panel's rendered pixels, excluding right and
  bottom. Leave room for a thin inside stroke. Never crop the terminal to hide
  unrelated activity. Settle it and recapture. Inspect every row for private
  data and check both outlines in the final
  `--output changelog/discord/v<version>-<bullet-slug>-before-after.png`.
  Create `changelog/discord/v<version>.json` with the current `changelog_sha256`
  and full notes. Use `{"content": "...", "attachments": ["...png"]}` entries
  in `messages`. Copy visual bullets verbatim and attach one distinct comparison
  per bullet in order on the entry containing it. Top-level attachments come
  first. Up to ten files appear directly. For larger sets, the first nine
  previews and a ZIP of the remaining comparisons share the same post.
  Check with `python3 -m unittest scripts/test_post_discord_release.py`.
- **After verifying publication**, render the website comparisons from the
  actual published releases, not drafts, development builds or Discord PNGs:
  `python3 scripts/release_visuals/render.py --output "$out" changelog/visuals/v<version>/*.json`
  (set `out` to a scratch directory and substitute the tag). Inspect each
  pair and follow the [website publication checklist](../scripts/release_visuals/README.md#publish-after-the-release-is-public).
  Verify the live [Visual changes](https://jcode.sh/releases#visual-changes)
  links on desktop and mobile. Skip this step if there are no scenes.
- `title` is optional. Use it only when a release has an obvious theme.
- Keep the full commit log as the source of truth; the changelog is a
  user-facing layer over it, never a replacement.

## Discord after website review

New public stable posts also embed every reviewed `jcode` comparison for the
exact tag from `https://jcode.sh/release-visuals/discord.json`. This does not
replace the pre-tag attachments. A missing or unavailable gallery never blocks
posting. Only new deliveries receive a `jcode-discord-gallery` receipt alongside
the existing single-message acknowledgement.

Every six hours `discord-gallery.yml` checks up to five matching opted-in stable
releases on the most recent GitHub releases page. For faster review or a tag
outside that page, dispatch **Refresh stable CLI Discord comparisons** on
`master` with `tag=vX.Y.Z`. It can only edit the acknowledged message's embeds,
not create a post, rewrite its text or replace files. It skips unchanged cards
and refuses mismatched receipts, webhooks or changed text. Never add a receipt
to a historical post or rerun the announcement workflow to attach late images.
