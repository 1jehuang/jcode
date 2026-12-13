# TUI Colors and Palette Harmony

Every color the jcode TUI renders is user-configurable, and palettes can be
measured objectively rather than eyeballed.

## The default palette is fixed

jcode's built-in palette is hand-tuned and is **not** derived from the harmony
metric. It stays the default. `default_palette_is_frozen` in `palette.rs` holds a
redundant copy of every value and fails if any of them change, because the
generator, scorer, and repair pass all read those constants and it would be easy
to "improve" one while tuning the tooling. Changing a default changes what every
existing user sees on launch, so it has to be a deliberate edit to that table.

A low harmony score on the default palette is not a reason to change it. The
metric is there to help users evaluate palettes *they* choose, and to let
`/colors generate` build one on request.

## Configuring colors

Colors live in `~/.jcode/config.toml`:

```toml
[display.colors]
user = "#8ab4f8"
ai = "#81c784"
accent = "#ba8bff"
error = "#ff6464"
```

Run `/colors` in the TUI to list every role with its current value. Changes
apply immediately; no restart.

| Command | Effect |
| --- | --- |
| `/colors` | List every configurable role |
| `/colors <role> <#rrggbb>` | Set one role (saved to config) |
| `/colors generate <#rrggbb>` | Derive a whole harmonious palette from one seed |
| `/colors preset <name>` | Apply a named whole-palette preset |
| `/colors preset` / `/colors presets` | List the presets |
| `/colors harmony` | Score the palette and list specific fixes |
| `/colors export` | Print the palette as config TOML |
| `/colors reset [role]` | Reset one role, or all of them |

## How every color became configurable

The TUI does not have one palette. It has ~22 named semantic roles plus roughly
250 distinct ad hoc `rgb(...)` literals spread across widgets, plus ratatui's
named colors (`Color::Red`, `Color::White`, ...). Editing every call site would
have been a large, permanently fragile change.

Instead, substitution happens at the single point every color must pass through
to reach the terminal: the rendered frame buffer.

```mermaid
flowchart TD
    A["Widgets: rgb() literals,<br/>role accessors, named colors"] --> B["Rendered frame buffer"]
    B --> C["Attribute configured roles<br/>from original colors"]
    C --> D["Adapt unconfigured colors<br/>for theme and surface contrast"]
    D --> E["Terminal: chosen overrides stay exact"]
```

The order matters. The light/dark pass exists because jcode's *built-in* palette
is designed for dark terminals. On light terminals it flips luminance, then
repairs foreground and underline colors to meet a **7:1 enhanced contrast target** on
their cell's adapted background. Default terminal backgrounds use a conservative
off-white reference (`#e0e0e0`), so muted labels stay readable on tinted and
inactive light panes, not only pure white. Panel fills keep their light tints.
Reverse-video cells use their visible foreground/background roles, and the
contrast check includes 256-color quantization. If neither black nor white can
reach 7:1 on an intermediate-tone surface, the best available endpoint is used.
Dark themes are unchanged.

This avoids simple inversion turning muted `#505050` text into washed-out
`#afafaf` text. The default-surface muted ink is now `#474747` instead.

A color the user configured is already the color they want. The combined
`adapt_buffer_for_display` pass matches overrides against the original native
colors, then adapts only colors that were not substituted. Matching must happen
before contrast repair: otherwise different muted grays can converge to the same
readable ink, making `tool`, `dim`, and `pending` overrides indistinguishable.
Explicit overrides remain exact, even if a user deliberately chooses a
low-contrast color. Unconfigured text uses its final surface, including a
configured panel background. Partial animation/spinner redraws use the same order.

Three consequences worth knowing:

- **Role accessors return defaults.** `theme::user_color()` deliberately returns
  the role's *default* color, not the configured one. If it returned the
  configured color, a cell would be remapped twice (once by the accessor, once
  by the buffer pass) and the hue/lightness offsets would compound.
- **Only role-tagged colors are configurable.** A buffer color that *is* a
  role's default is replaced by that role's configured color, and ratatui's
  named colors map to the role they conventionally stand for. An ad hoc
  `rgb(...)` literal carries no role, so recoloring a role leaves it alone: give
  a shade a role if it should follow `/colors`. There is no guessing by color
  proximity, so an override can never bleed into another role's output.

- **Configured colors are used exactly as given**, on light and dark terminals
  alike, so what you put in the config is what the terminal receives.

An unconfigured palette is a byte-identical no-op, guarded by tests, so existing
users see no change.

### Which colors are configurable?

Every role, plus every ratatui named color the TUI uses. Named colors are mapped
explicitly and a test requires each used one to map to a role; `Color::Reset` is
never substituted, since it is how the terminal's own background shows through.
`palette_literals.rs` is a corpus for the light-contrast tests, not a
configurability claim; regenerate it when adding widgets with new shades.

## Measuring harmony

`/colors harmony` scores a palette 0-100 across five criteria and reports the
specific offenders. All math is in Oklab, a perceptually uniform space, so
"distance" and "lightness" match what the eye reports rather than what the RGB
numbers suggest.

| Criterion | Weight | Critical | What it measures |
| --- | --- | --- | --- |
| readability | 3.0 | yes | Lightness contrast of each foreground role against the real terminal background |
| distinctness | 2.0 | yes | Perceptual distance between roles that must never be confused (`success`/`error`, `user`/`ai`, ...) |
| hue harmony | 2.0 | no | Fit to a recognized scheme (analogous, complementary, triadic, tetradic, split-complementary) |
| chroma coherence | 1.5 | yes | Saturation consistency, plus whether the palette sits in a comfortable-reading saturation band |
| colorblind safety | 1.0 | no | Distinctness re-measured under simulated deuteranopia and protanopia |

Two design decisions matter here:

**Only critical criteria can sink the score.** The overall score blends the
weighted mean with the *worst critical* criterion. Unreadable text is a defect.
An unconventional hue scheme is a style choice: Solarized deliberately breaks
textbook hue rules and is still one of the most loved palettes ever made.
Treating taste as a defect made the metric disagree with its own users.

**Aggregation is worst-weighted.** Within a criterion, the score is
`0.4 * mean + 0.6 * worst`, so one unreadable role or one colliding pair cannot
hide behind twenty fine ones. That single broken thing is exactly what the user
wants to hear about.

### Calibration

A harmony score is only useful if it agrees with human judgement, so the test
suite pins that agreement against palettes thousands of developers chose on
purpose. Current scores on a dark background:

| Palette | Score |
| --- | --- |
| Dracula | 76 |
| Solarized Dark | 70 |
| Nord | 69 |
| Gruvbox Dark | 67 |
| Neon chaos (hostile) | 56 |
| Unreadable mud (hostile) | 38 |

If a scoring change inverts any of these orderings, the metric has drifted away
from what people mean by "harmonious" and the change is wrong. Calibrating
against real palettes caught three genuine miscalibrations that a
self-consistent test suite would have happily accepted forever.

## Named style presets

A preset is a complete, pre-tuned `[display.colors]` map under a memorable name.
`/colors preset <name>` writes it and it applies immediately; `/colors
preset` (or `/colors presets`) lists them.

| Preset | Look |
| --- | --- |
| `default` | jcode's built-in palette (applying it clears the overrides) |
| `warm` | Low-glare amber and green, reads like a 90s terminal |
| `cool` | High-contrast blues and cyans, for bright rooms and OLED |
| `forest` | Emerald and teal accents |
| `violet` | Purple and violet, calmer than the default accent |
| `rose` | Bold pink and rose accents |
| `mono` | Near-neutral grays with one saturated accent |
| `terracotta` | Warm sand and terracotta on dark |
| `nocturne` | Everything a shade of gray |

A preset is the same map `/colors generate` writes, so it rides one canonical
persistence path and needs no new machinery to save or reload. Every preset
overrides all 22 roles, which keeps frame-time role substitution, light-mode
adaptation, and harmony scoring working unchanged.

A preset is only recognized as such when the saved map matches it *exactly*. A
palette you hand-tuned afterwards reads as `custom` rather than silently
claiming membership of the preset it started from, because the honest answer to
"which preset is this?" after a manual edit is "none".

Each preset scores at least 55/100 on its own dark background, gated by
`every_preset_scores_acceptably_on_its_own_background`. That bar is deliberately
low: presets are a starting point you are expected to edit, not a score to chase.

## Generating a palette

Hand-tuning 22 roles is what stops most people from theming at all, so
`/colors generate <#rrggbb>` derives a complete palette from one seed color and
reports the resulting score.

- Roles are placed on the seed's hue wheel in a split-complementary layout.
- Chroma is pulled into the comfortable-reading band, so even a neon seed yields
  a usable palette.
- Lightness targets the *active* terminal background, because a palette tuned
  for dark is usually wrong on light.
- `success`, `warning`, and `error` keep their conventional hues. Users depend on
  red meaning error far more than they value novelty.
- Must-distinguish pairs are separated by **lightness as well as hue**. Under
  red-green color vision deficiency, hue separation largely collapses onto a
  blue-yellow axis while lightness survives every type, which is why accessible
  palettes lean on lightness. `success`, `warning`, and `error` are placed on
  three distinct lightness levels for exactly this reason: green, amber, and red
  all project toward yellow under deuteranopia, so hue cannot separate them at
  all there.
- A **repair pass** then fixes any pair still confusable, scoring candidate moves
  by the palette's *global* weakest pair. This matters more than it sounds: the
  constraints are coupled (success, warning, and error form a triangle), so
  greedy pairwise repair provably cycles, and a trace confirmed it did, fixing
  one edge by breaking another until the iteration budget ran out. Candidates are
  bounded to keep contrast, chroma, and the conventional hues intact, so the pass
  can never buy distinctness by making a role unreadable or colorless.

Both limits are honest ones. Within the readable lightness band and the hue
budget that keeps red meaning error, an amber warning and a red error cannot be
pushed past ~0.7 of the distinctness target under protanopia. Going further would
require giving up either contrast or the semantic convention, and both cost the
user more than the extra margin buys.

Tests hold the generator to the metric itself: every seed, including pure red,
pure gray, and near-black, must score at least 70 on both light and dark
backgrounds.

## Adding a role

1. Add the variant to `Role` in `crates/jcode-tui-style/src/palette.rs`, list it
   in `ALL_ROLES`, and give it a `key()` and a `default_rgb()` equal to the value
   currently hard-coded at its call sites. Defaults must preserve today's look.
2. If it is a background, say so in `is_background()`; backgrounds are graded on
   different readability criteria than text.
3. If it must be distinguishable from another role, add the pair to
   `MUST_DISTINGUISH` in `harmony.rs`. Do not add pairs that good palettes
   legitimately make similar (`dim`/`tool` are both low-emphasis grays in nearly
   every real palette).
4. Add an accessor in `theme.rs` and use it at the call sites.

`ALL_ROLES` drives the `/colors` listing, completions, export, and harmony
analysis, so a new role is automatically covered by all of them.
