use super::info_widget::{
    InfoWidgetData, Side, WidgetKind, WidgetPlacement, is_overview_mergeable,
};
use ratatui::layout::Rect;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub(crate) use super::info_widget_probe::RetryMemo;
use super::info_widget_probe::reclaim_retry_signature;

/// Per-pass height probe context: the Overview section memo shared by every
/// probe at the same inner width, and an unclamped-height cache keyed by
/// (kind, width) for Phase 2's per-candidate scoring. The lookup and cache
/// logic lives in `info_widget_probe.rs`; the fields are declared here so
/// both modules share the same type.
#[derive(Default)]
pub(crate) struct ProbeCache {
    /// None until the first Overview-height probe at a given inner width.
    pub(crate) overview: Option<(u16, super::info_widget_overview::SectionHeights)>,
    /// Unclamped content heights per (kind, width), keyed by the rect's
    /// outer width. Phase 2 probes every candidate rect, but the height
    /// only depends on the width.
    pub(crate) unclamped: HashMap<(WidgetKind, u16), u16>,
}

/// Minimum width needed to show the widget.
const MIN_WIDGET_WIDTH: u16 = 24;
/// Maximum width the widget can take.
const MAX_WIDGET_WIDTH: u16 = 40;
/// Minimum height needed to show the widget.
pub(crate) const MIN_WIDGET_HEIGHT: u16 = 5;
/// Minimum transcript columns that must survive the pin's reserve.
///
/// A pin that starves the transcript is worse than no pin: at 60 columns a
/// 40-wide HUD would leave ~20 columns of text. Below this floor the pinned
/// mode declines and the Overview falls back to the legacy floating layout,
/// which only ever docks in genuinely free space.
const PINNED_MIN_TRANSCRIPT_WIDTH: u16 = 40;

/// Column the pinned Overview reserves at the viewport's right edge.
///
/// Returns the widget width the transcript must wrap before reaching, or
/// `None` when the pinned mode cannot run here: the Overview has no data, the
/// viewport is too narrow to host it (`MIN_WIDGET_WIDTH`), or pinning is
/// disabled. The transcript prepare pass and `draw_messages` both subtract
/// this width so no line ever wraps into the HUD's column, and the placement
/// engine places the Overview at exactly this width, right-flush.
///
/// Width-only by design: the HUD's height grows and shrinks with its content
/// (its rect is clamped to the viewport height each frame), so the transcript
/// keeps the full column for every row below the panel.
///
/// Production code reserves through `pinned_overview_band` now; the width-only
/// view survives for the tests that pin down the clamping rules.
#[cfg(test)]
pub(crate) fn pinned_overview_reserve(messages_area: Rect, data: &InfoWidgetData) -> Option<u16> {
    if !data.overview_pinned || !data.has_data_for(WidgetKind::Overview) {
        return None;
    }
    let width = pinned_overview_width(messages_area)?;
    Some(width)
}

/// Width the pinned Overview occupies in a viewport of this width, or `None`
/// when the viewport cannot host it without starving the transcript.
pub(crate) fn pinned_overview_width(messages_area: Rect) -> Option<u16> {
    let width = MAX_WIDGET_WIDTH.min(messages_area.width);
    // The pin needs the Overview's own minimum height, not just the generic
    // floor: a messages area too short to host even the compact panel must
    // keep the full-width transcript instead of wrapping around a band the
    // render pass would have to reject.
    let hostable =
        width >= MIN_WIDGET_WIDTH && messages_area.height >= WidgetKind::Overview.min_height();
    let transcript_kept = messages_area.width.saturating_sub(width) >= PINNED_MIN_TRANSCRIPT_WIDTH;
    (hostable && transcript_kept).then_some(width)
}

/// Rect the pinned Overview occupies this frame, or `None` when it has no
/// data or the viewport cannot host it.
///
/// The rect is right-flush at the viewport top and its height follows the
/// widget's content (clamped to the viewport height). Only the width is fixed
/// per viewport: the transcript reserves a column, not a band, so rows below a
/// short panel stay fully usable by the transcript and other widgets.
fn pinned_overview_placement_with_probe(
    messages_area: Rect,
    data: &InfoWidgetData,
    probes: &mut ProbeCache,
) -> Option<WidgetPlacement> {
    let (width, height) = pinned_overview_band_with_probe(messages_area, data, probes)?;
    let x = messages_area
        .x
        .saturating_add(messages_area.width)
        .saturating_sub(width);
    Some(WidgetPlacement {
        kind: WidgetKind::Overview,
        rect: Rect::new(x, messages_area.y, width, height),
        side: Side::Right,
    })
}

/// (width, height) the pinned Overview occupies this frame, or None.
/// Mirrors `pinned_overview_placement` exactly (same width + height
/// computation) so the reserve the transcript wraps around and the rect
/// the render pass draws can never drift. The eligibility checks mirror the
/// placement pass too (`overview_pinned` + Overview available): a reserve
/// for a panel that will not pin would narrow the transcript for nothing.
pub(crate) fn pinned_overview_band(
    messages_area: Rect,
    data: &InfoWidgetData,
) -> Option<(u16, u16)> {
    pinned_overview_band_with_probe(messages_area, data, &mut ProbeCache::default())
}

fn pinned_overview_band_with_probe(
    messages_area: Rect,
    data: &InfoWidgetData,
    probes: &mut ProbeCache,
) -> Option<(u16, u16)> {
    if !data.overview_pinned || !data.has_data_for(WidgetKind::Overview) {
        return None;
    }
    let width = pinned_overview_width(messages_area)?;
    let height = probes.overview_height(data, width, messages_area.height);
    (height > 0).then_some((width, height))
}

/// Keep a reserved band only when the messages area that will actually host
/// the panel can fit it, and clamp the reserved height to that area.
///
/// The wrap pass reserves the band against the whole chat area, but the
/// render pass places the panel inside `chunks[0]`: in packed mode that is
/// the packed content height, and in scroll mode it is the rows left after
/// the fixed chrome (composer, status, notification, inline UI, overscroll,
/// donut) take their share. The placement probe keeps the Overview even
/// when it is taller than that pocket (`calculate_widget_height_impl`
/// clamps to `max_height` and the renderer truncates), so dropping the
/// reserve here while placement still draws would leave the panel covering
/// full-width conversation text. Clamping keeps both passes in agreement:
/// the panel draws shortened, and the transcript still wraps around exactly
/// those rows. Below the Overview's own minimum both passes reject it.
pub(crate) fn overview_band_fits_host(
    band: Option<crate::tui::ui::viewport::PinnedBand>,
    host_height: u16,
) -> Option<crate::tui::ui::viewport::PinnedBand> {
    band.map(|mut band| {
        if host_height < WidgetKind::Overview.min_height() {
            return None;
        }
        band.height = band.height.min(host_height);
        Some(band)
    })
    .flatten()
}

/// How many consecutive frames a widget may stay hidden-in-place before its
/// anchor is abandoned and Phase 2 is allowed to re-home it elsewhere.
///
/// Under the resident model a widget's rows are bound to transcript lines, so
/// the content beneath it is normally invariant and hiding only happens when
/// that content actively re-renders (streaming region, collapse/expand,
/// markdown refresh). Residents wait that churn out rather than teleporting,
/// so this is generous: it exists only as a backstop for content that
/// permanently grew over the slot.
const MAX_HIDDEN_FRAMES: u16 = 120;

/// Persistent memory of where a widget lives, so it can hold a fixed screen slot
/// across frames (HUD-style) instead of being re-solved from scratch each frame.
#[derive(Debug, Clone)]
pub(crate) struct WidgetAnchor {
    pub placement: WidgetPlacement,
    /// Consecutive frames this anchor has been retained but not rendered.
    pub hidden_frames: u16,
    /// Absolute transcript line the widget's top row is pinned to. Residents
    /// always ride with this content line, so they stick to the same pocket of
    /// negative space and scroll along with the text. When the view is pinned at
    /// the bottom and new lines append, the resident drifts up with its content.
    pub content_top: usize,
}

/// Result of a placement pass: what to render now, plus the anchor memory to feed
/// back in next frame.
pub(crate) struct PlacementOutcome {
    pub visible: Vec<WidgetPlacement>,
    pub anchors: Vec<WidgetAnchor>,
}

/// Margin information for layout calculation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Margins {
    /// Free widths on the right side for each row.
    pub right_widths: Vec<u16>,
    /// Free widths on the left side for each row (only populated in centered mode).
    pub left_widths: Vec<u16>,
    /// Whether we're in centered mode.
    pub centered: bool,
    /// Look-ahead "reliable" free widths: per row, the width that stays free across
    /// a small band of upcoming/recent scroll lines. When non-empty these gate where
    /// *new* widgets may dock (Phase 2) so a freshly placed widget won't be covered
    /// by a long line a frame later. Pinned widgets (Phase 1) still size themselves
    /// to the instantaneous `right_widths`/`left_widths` for full coverage. Empty =
    /// fall back to the instantaneous widths (no look-ahead).
    pub right_reliable: Vec<u16>,
    pub left_reliable: Vec<u16>,
    /// Absolute transcript line shown on the first visible row this frame. Lets the
    /// placement engine translate a content-anchored widget by the scroll delta so
    /// it rides the transcript instead of holding a fixed screen row.
    pub scroll_top: usize,
    /// Per-row display-row-to-transcript-line binding: for display row `r`, the
    /// wide-frame transcript line that row shows. `None` means every row shows
    /// line `scroll_top + r` (the plain scrolled viewport). Producers set this
    /// when the on-screen rows are not a contiguous window of the transcript
    /// (e.g. a top band of rows re-wrapped at a narrower width).
    pub row_line_map: Option<Arc<Vec<usize>>>,
    /// Leading rows of `row_line_map` bound to the past-the-end sentinel:
    /// synthetic band rows (pinned Overview / preview) that show no transcript
    /// line. Consumers computing "the first visible transcript line" must skip
    /// them or every real anchor would compare against the sentinel.
    pub synthetic_band_rows: usize,
    /// The transcript under the widgets is still changing this frame (a turn is
    /// streaming or a scroll animation is in flight). A resident widget whose
    /// slot got covered waits that churn out in place; once content has settled
    /// a covered slot is permanent and the widget re-homes immediately.
    pub content_churning: bool,
}

impl Margins {
    /// Transcript line bound to display row `row`. Falls back to the identity
    /// binding `scroll_top + row` when no per-row map is present (or the row is
    /// beyond the map's length).
    pub fn line_at_row(&self, row: usize) -> usize {
        self.row_line_map
            .as_ref()
            .and_then(|m| m.get(row).copied())
            .unwrap_or(self.scroll_top.saturating_add(row))
    }

    /// Inverse of [`Margins::line_at_row`]: the display row currently showing
    /// transcript `line`, or `None` when the line is not on screen. Identity
    /// path is `line - scroll_top` filtered to the row count; with a per-row
    /// map, a line no row binds (displaced by a synthetic band) is `None`.
    pub fn row_of_line(&self, line: usize) -> Option<usize> {
        if let Some(map) = self.row_line_map.as_ref() {
            return map.iter().position(|&bound| bound == line);
        }
        let row = line.checked_sub(self.scroll_top)?;
        (row < self.right_widths.len()).then_some(row)
    }

    /// Reliable right-side widths for dock gating, falling back to instantaneous.
    fn right_dock_widths(&self) -> &[u16] {
        if self.right_reliable.is_empty() {
            &self.right_widths
        } else {
            &self.right_reliable
        }
    }
    /// Reliable left-side widths for dock gating, falling back to instantaneous.
    fn left_dock_widths(&self) -> &[u16] {
        if self.left_reliable.is_empty() {
            &self.left_widths
        } else {
            &self.left_reliable
        }
    }
}

/// Available margin space on one side.
#[derive(Debug, Clone)]
struct MarginSpace {
    side: Side,
    /// Free width for each row (index = row from top of messages area).
    widths: Vec<u16>,
    /// X offset where this margin starts.
    x_offset: u16,
}

/// Choose the per-row widths Phase 2 should dock against: prefer the look-ahead
/// `reliable` profile, but if it admits no placeable region at all (e.g. dense long
/// lines cover every candidate row) fall back to `instant` so we still show
/// something. Returns an owned profile to store in the `MarginSpace`.
fn dock_widths_with_fallback(reliable: &[u16], instant: &[u16]) -> Vec<u16> {
    if reliable.is_empty() {
        return instant.to_vec();
    }
    let reliable_has_dock =
        !find_all_empty_rects(reliable, MIN_WIDGET_WIDTH, MIN_WIDGET_HEIGHT).is_empty();
    if reliable_has_dock {
        reliable.to_vec()
    } else {
        instant.to_vec()
    }
}

/// Anchor-aware placement. Widgets behave like a pinned HUD: each holds the exact
/// screen slot recorded in its anchor for as long as that slot can show it, only
/// shrinking (with hysteresis) or hiding-in-place when a wide line scrolls under
/// it, and only re-homing via Phase 2 after the slot has been unusable for
/// [`MAX_HIDDEN_FRAMES`]. This is what stops widgets from jumping while scrolling.
pub(crate) fn calculate_placements_anchored(
    messages_area: Rect,
    margins: &Margins,
    data: &InfoWidgetData,
    enabled: bool,
    prev_anchors: &[WidgetAnchor],
) -> PlacementOutcome {
    // No persistent memo: standalone callers (tests) always get the retry.
    calculate_placements_anchored_with_retry_memo(
        messages_area,
        margins,
        data,
        enabled,
        prev_anchors,
        None,
    )
}

pub(crate) fn calculate_placements_anchored_with_retry_memo(
    messages_area: Rect,
    margins: &Margins,
    data: &InfoWidgetData,
    enabled: bool,
    prev_anchors: &[WidgetAnchor],
    mut memo: Option<&mut RetryMemo>,
) -> PlacementOutcome {
    // One probe cache per pass: heights only depend on (data, width), so the
    // resident pass and any retry share the memoized probes.
    let mut probes = ProbeCache::default();
    let outcome = calculate_placements_anchored_inner(
        messages_area,
        margins,
        data,
        enabled,
        prev_anchors,
        &mut probes,
    );
    // Overview reclaim: if the Overview is available but could not place
    // while an anchored *mergeable* widget holds a slot, that widget was
    // anchored before the Overview had data and its content now folds into
    // the Overview. Re-run once without those anchors so the higher-priority
    // Overview can take the pocket. The retry is only adopted when the
    // Overview actually places, so a frame that cannot host the Overview
    // anyway keeps the original outcome (and its anchors) unchanged.
    if data.available_widgets().contains(&WidgetKind::Overview)
        && !outcome
            .visible
            .iter()
            .any(|p| p.kind == WidgetKind::Overview)
    {
        let mergeable_only: Vec<WidgetAnchor> = prev_anchors
            .iter()
            .filter(|a| {
                a.placement.kind != WidgetKind::Overview && is_overview_mergeable(a.placement.kind)
            })
            .cloned()
            .collect();
        if !mergeable_only.is_empty() {
            let signature = reclaim_retry_signature(messages_area, margins, &mergeable_only);
            let already_rejected = memo
                .as_ref()
                .and_then(|m| m.reclaim_rejected.as_ref())
                .map(|prev| *prev == signature)
                .unwrap_or(false);
            if already_rejected {
                return outcome;
            }
            let non_mergeable: Vec<WidgetAnchor> = prev_anchors
                .iter()
                .filter(|a| {
                    a.placement.kind == WidgetKind::Overview
                        || !is_overview_mergeable(a.placement.kind)
                })
                .cloned()
                .collect();
            let retry = calculate_placements_anchored_inner(
                messages_area,
                margins,
                data,
                enabled,
                &non_mergeable,
                &mut probes,
            );
            if retry.visible.iter().any(|p| p.kind == WidgetKind::Overview) {
                if let Some(memo) = memo.as_mut() {
                    memo.reclaim_rejected = None;
                }
                return retry;
            }
            if let Some(memo) = memo.as_mut() {
                memo.reclaim_rejected = Some(signature);
            }
        }
    }
    outcome
}

fn calculate_placements_anchored_inner(
    messages_area: Rect,
    margins: &Margins,
    data: &InfoWidgetData,
    enabled: bool,
    prev_anchors: &[WidgetAnchor],
    probes: &mut ProbeCache,
) -> PlacementOutcome {
    if !enabled || messages_area.height == 0 || messages_area.width == 0 {
        return PlacementOutcome {
            visible: Vec::new(),
            anchors: Vec::new(),
        };
    }

    let available = data.available_widgets();
    if available.is_empty() {
        return PlacementOutcome {
            visible: Vec::new(),
            anchors: Vec::new(),
        };
    }

    // Pinned Overview HUD (`display.overview_pinned`): the Overview owns a
    // fixed right-flush rect at the viewport top, independent of the
    // transcript margins. The transcript reserves this column at prepare
    // time (wrap width) and render time, so the HUD never overlaps text and
    // no free-width row ever claims its band. Only one Overview may exist:
    // an anchored Overview is superseded by the pin (its anchor is retired
    // here, not fed through Phase 1), so the pin rect is the single source
    // of truth from the first pinned frame on.
    let pinned_overview_rect = data
        .overview_pinned
        .then(|| {
            available
                .contains(&WidgetKind::Overview)
                .then(|| pinned_overview_placement_with_probe(messages_area, data, probes))
                .flatten()
        })
        .flatten();

    // Column width the pinned Overview claims at the viewport's right edge;
    // every other right-side widget must stay left of it.
    let pinned_reserve = pinned_overview_rect
        .as_ref()
        .map(|p| p.rect.width)
        .unwrap_or(0);
    // Viewport rows the pinned Overview covers (it pins at the top edge).
    // Right-side widgets outside these rows sit below the panel and see the
    // full width measured from the viewport's right edge.
    let pinned_rows = pinned_overview_rect
        .as_ref()
        .map(|p| p.rect.height as usize)
        .unwrap_or(0);

    let mut margin_spaces: Vec<MarginSpace> = Vec::new();
    if !margins.right_widths.is_empty() {
        // Phase 2 docks on the *reliable* (look-ahead) widths so a newly placed
        // widget lands only where space stays free for a few scroll lines. But if
        // the reliable profile is so covered that it yields no dock at all (dense
        // long lines), fall back to the instantaneous widths so we still show
        // something rather than nothing. Phase 1 always sizes pinned widgets to the
        // instantaneous widths for full coverage.
        let mut dock =
            dock_widths_with_fallback(margins.right_dock_widths(), &margins.right_widths);
        // Never dock below the messages area: a margin profile longer than the
        // area (caller bug or stale data) must not let a widget escape the
        // viewport and draw over the input/status rows beneath it.
        dock.truncate(messages_area.height as usize);
        // The pinned Overview owns the rightmost columns only for the rows it
        // actually covers (its bounded height at the viewport top). Rows below
        // the pin's bottom edge see the transcript back at full width, so they
        // keep their raw free widths measured from the viewport's right edge;
        // subtracting the rail from every row would starve docks below a short
        // panel (24-63 free columns minus up-to-40 reserve) and detail widgets
        // could never dock under the pin even with plenty of free space there.
        // `MarginSpace` carries one `x_offset` for all its rows, so the pinned
        // case pushes two entries. Both profiles stay full-length and indexed
        // by viewport row (`find_all_empty_rects` maps array index to y from
        // the top), and each profile zeroes the rows it does not own: the
        // beside profile subtracts the reserve from rows [0, pin_height) and
        // zeroes the rest (its right edge is shifted left of the rail); the
        // below profile zeroes rows [0, pin_height) and keeps raw widths for
        // the rest (its right edge is the messages area edge). Zero-width rows
        // can never form a rect (`find_all_empty_rects` needs
        // MIN_WIDGET_WIDTH), so every rect keeps the correct y and the
        // correct right edge for the rows it covers.
        if pinned_reserve > 0 {
            let pin_height = pinned_overview_rect
                .as_ref()
                .map(|p| p.rect.height as usize)
                .unwrap_or(0)
                .min(dock.len());
            let mut beside = dock.clone();
            for (row, width) in beside.iter_mut().enumerate() {
                *width = if row < pin_height {
                    width.saturating_sub(pinned_reserve)
                } else {
                    0
                };
            }
            let mut below = dock.clone();
            for width in below.iter_mut().take(pin_height) {
                *width = 0;
            }
            let right_edge = messages_area.x.saturating_add(messages_area.width);
            margin_spaces.push(MarginSpace {
                side: Side::Right,
                widths: beside,
                x_offset: right_edge.saturating_sub(pinned_reserve),
            });
            margin_spaces.push(MarginSpace {
                side: Side::Right,
                widths: below,
                x_offset: right_edge,
            });
        } else {
            margin_spaces.push(MarginSpace {
                side: Side::Right,
                widths: dock,
                x_offset: messages_area
                    .x
                    .saturating_add(messages_area.width)
                    .saturating_sub(pinned_reserve),
            });
        }
    }
    if margins.centered && !margins.left_widths.is_empty() {
        let mut dock = dock_widths_with_fallback(margins.left_dock_widths(), &margins.left_widths);
        dock.truncate(messages_area.height as usize);
        margin_spaces.push(MarginSpace {
            side: Side::Left,
            widths: dock,
            x_offset: messages_area.x,
        });
    }

    // Format: (side, top, height, width, x_offset, margin_index)
    let mut all_rects: Vec<(Side, u16, u16, u16, u16, usize)> = Vec::new();
    for (margin_idx, margin) in margin_spaces.iter().enumerate() {
        let rects = find_all_empty_rects(&margin.widths, MIN_WIDGET_WIDTH, MIN_WIDGET_HEIGHT);
        for (top, height, width) in rects {
            // Clamp to the area width as well: a margin profile reporting more
            // free width than the area is wide (caller bug) must not produce a
            // rect that pokes out of the viewport and panics the renderer.
            let clamped_width = width.min(MAX_WIDGET_WIDTH).min(messages_area.width);
            let x = match margin.side {
                Side::Right => margin.x_offset.saturating_sub(clamped_width),
                Side::Left => margin.x_offset,
            };
            all_rects.push((margin.side, top, height, clamped_width, x, margin_idx));
        }
    }

    let mut placements: Vec<WidgetPlacement> = Vec::new();
    // Anchors to carry into the next frame, keyed by widget kind.
    let mut next_anchors: Vec<WidgetAnchor> = Vec::new();
    let mut kept: HashSet<WidgetKind> = HashSet::new();
    // Widgets whose anchor is still alive (visible or hidden-in-place) and which
    // therefore must NOT be re-homed by Phase 2 this frame.
    let mut anchored: HashSet<WidgetKind> = HashSet::new();
    // Overview "merges" several smaller widgets (model, context, ...). Those
    // mergeable widgets must be suppressed only when Overview is *actually shown*
    // this frame, not merely requested. While Overview is hidden-in-place (its slot
    // is temporarily covered by a wide line) the small widgets are NOT the right
    // fallback either, because Overview will pop back; but if Overview never had a
    // slot at all, the small widgets are the real content and must anchor normally.
    // We process the Overview anchor first so this flag is known before the small
    // widgets are considered.
    let mut overview_active = false;
    // Rect of an Overview actually shown this pass (kept, pinned, or fresh
    // Phase 2). A hidden-in-place Overview sets `overview_active` without a
    // rect here, so the section checks below can tell the two apart.
    let mut overview_shown_rect: Option<Rect> = None;

    // Order anchors so Overview is resolved before any mergeable widget.
    let mut ordered_anchors: Vec<&WidgetAnchor> = prev_anchors.iter().collect();
    ordered_anchors.sort_by_key(|a| match a.placement.kind {
        WidgetKind::Overview => 0,
        _ => 1,
    });

    // Phase 1: hold each anchored widget in its exact recorded slot.
    //
    // The viewport's free-width profile churns line-by-line as ragged content
    // scrolls under fixed screen rows. The old code bailed as soon as the content
    // under a widget grew a few columns, which sent the widget to Phase 2 where it
    // teleported into whatever the largest empty pocket happened to be that frame -
    // the distracting jump. Instead, a placed widget now holds its exact screen
    // slot as long as that slot can still show it at >= MIN_WIDGET_WIDTH, so it
    // never moves for width reasons. Width only *shrinks* immediately when the slot
    // narrows and *grows back* with hysteresis, so the left edge does not jitter.
    for anchor in ordered_anchors {
        let prev = &anchor.placement;
        if !available.contains(&prev.kind) || prev.rect.height <= 2 {
            continue;
        }
        // The pinned Overview owns a fixed rect this frame; any floating
        // Overview anchor is superseded (retired, not re-homed) so exactly one
        // Overview exists. Mergeable widgets stay eligible: while pinned, the
        // Overview keeps merging them the same way a placed one does.
        if pinned_overview_rect.is_some() && prev.kind == WidgetKind::Overview {
            continue;
        }
        if overview_active && is_overview_mergeable(prev.kind) {
            // A shown Overview only retires anchors whose sections its rect
            // actually renders; docks it does not cover (Runtime, Changes,
            // Commits, folded tails) keep their anchored slot instead of
            // churning to a new home. A hidden-in-place Overview has no shown
            // rect: it pops back into its own slot, and anchored docks
            // staying put is the stable frame, not churn.
            let covered = overview_shown_rect.is_some_and(|rect| {
                super::info_widget::overview_shows_section_of(
                    prev.kind,
                    data,
                    rect,
                    &probes.overview_sections(data, rect.width.saturating_sub(2)),
                )
            });
            if covered {
                continue;
            }
        }
        if kept.contains(&prev.kind) || anchored.contains(&prev.kind) {
            // Already handled (duplicate anchor for the same kind).
            continue;
        }

        // Resolve which screen row the widget occupies this frame.
        //
        // Content-anchored (the user is scrolling): the widget is pinned to a
        // transcript line (`anchor.content_top`) and rides with it, so it sticks to
        // the same pocket of negative space and simply scrolls along with the text
        // rather than churning against a fixed screen row. Because the rows it now
        // covers map back to the *same* content lines, the free-width profile under
        // it is invariant frame-to-frame, so its width is stable too. If its content
        // line has scrolled above the viewport, drop the anchor and let Phase 2 home
        // a fresh widget into the newly exposed space.
        //
        // Screen-anchored (pinned at the bottom / streaming): hold the exact screen
        // row as before, and refresh `content_top` so a later switch into scrolling
        // hands off seamlessly.
        let height = prev.rect.height as usize;
        // Resident model: every anchor is bound to a transcript line and rides
        // with it, in both scrolling and pinned-at-bottom (streaming) modes. When
        // new lines append while pinned, `scroll_top` advances and the widget
        // drifts up with the content it belongs to instead of holding a screen
        // row while text churns under it. If its content line has scrolled above
        // the viewport the resident retires, and Phase 2 may house a fresh
        // instance in newly settled space.
        let (row_start, target_y, content_top) = {
            // Retirement: a resident whose content line has scrolled above the
            // first row's bound line drops its anchor. With no per-row map this
            // is exactly `content_top < scroll_top`; with a map present, a line
            // that no visible row binds anymore (pushed off by a synthetic
            // band) also retires, since Phase 2 may then re-home a fresh
            // instance in the newly exposed space. Row 0 can be a synthetic
            // band row bound to the past-the-end sentinel; comparing against
            // it would retire every real anchor whose line is still visible.
            // Use the first bound transcript row instead (greptile 4896491523).
            let first_visible_line = margins.line_at_row(margins.synthetic_band_rows);
            if anchor.content_top < first_visible_line {
                continue;
            }
            let Some(row) = margins.row_of_line(anchor.content_top) else {
                // Bound to no visible row: the same retirement as scrolling off
                // the top, so Phase 2 may re-home the kind in the exposed space.
                continue;
            };
            (
                row,
                messages_area.y.saturating_add(row as u16),
                anchor.content_top,
            )
        };
        let row_end = row_start + height;
        let widths = match prev.side {
            Side::Right => &margins.right_widths,
            Side::Left => &margins.left_widths,
        };
        if height == 0 || row_end > widths.len() || row_end > messages_area.height as usize {
            continue;
        }

        // Widest the widget can be without overrunning the text on any of its rows.
        // Right-side residents also share the pinned Overview's rail rule: the
        // profile widths are measured from the viewport's right edge, so the
        // rail's columns must come off before the min, matching how kept_x
        // places the rect flush against the pin's left edge.
        let overlaps_pin = prev.side == Side::Right && row_start < pinned_rows;
        let rail = if overlaps_pin { pinned_reserve } else { 0 };
        let fit_width = widths[row_start..row_end]
            .iter()
            .copied()
            .min()
            .unwrap_or(0)
            .saturating_sub(rail)
            .min(MAX_WIDGET_WIDTH)
            .min(messages_area.width);
        let renderable = fit_width >= MIN_WIDGET_WIDTH;

        // Width is monotonic non-increasing for the life of an anchor: it shrinks to
        // clear newly-wide content but never grows back while pinned. Growing would
        // move a right-anchored widget's left edge inward every time the margin
        // breathed, which reads as horizontal jitter on ragged content. The widget
        // settles to the narrowest width its slot ever required and then holds. It
        // only widens again by re-homing (a fresh Phase 2 placement).
        let kept_width = if !renderable {
            prev.rect.width
        } else {
            fit_width.min(prev.rect.width)
        };

        if !renderable || kept_width < MIN_WIDGET_WIDTH {
            // The slot can't show the widget this frame (a wide line scrolled under
            // it). Keep the anchor and hide in place so it returns to the same spot
            // when the wide line passes - unless it has been hidden too long, in
            // which case we abandon the anchor and let Phase 2 re-home it.
            //
            // "Too long" is counted in frames, and an idle client draws very few:
            // a header row that permanently grew over the slot (the `mcp:` line
            // arriving with History) hid the Overview for good. Only content that
            // is still re-rendering (streaming, or a scroll in progress) is worth
            // waiting out; settled content re-homes the widget right away.
            let hidden_frames = anchor.hidden_frames.saturating_add(1);
            let content_settled = !margins.content_churning;
            if hidden_frames <= MAX_HIDDEN_FRAMES && !content_settled {
                anchored.insert(prev.kind);
                next_anchors.push(WidgetAnchor {
                    placement: prev.clone(),
                    hidden_frames,
                    content_top,
                });
                // Overview will pop back into its slot, so keep suppressing its
                // mergeable widgets while it is only transiently hidden. The
                // slot it will reclaim is the coverage rect: covered sections'
                // docks stay retired, uncovered ones (Runtime, Changes,
                // Commits) keep their anchored slot.
                if prev.kind == WidgetKind::Overview {
                    overview_active = true;
                    overview_shown_rect = Some(prev.rect);
                }
                // Reserve the hidden widget's rows so Phase 2 cannot drop another
                // widget into the slot it will reclaim next frame; otherwise the
                // returning widget would overlap whatever took its place.
                reserve_rows(&mut all_rects, prev.side, row_start, row_end);
            }
            continue;
        }

        // The slot was sized for the content at placement time, but content can
        // grow under a resident widget (History adds a session row to the
        // Overview, a todo appears, usage loads). A widget whose body no longer
        // fits its slot used to render nothing while still holding the slot,
        // which also kept Phase 2 from re-homing it: the Overview vanished for
        // good right after startup. Grow the slot in place into free rows
        // directly above or below when there are any; when both directions are
        // blocked (a neighbor resident owns the rows above, the viewport ends
        // below), drop the anchor instead and let Phase 2 re-home the kind with
        // its full new height - a stale-height slot must never hold space the
        // body can no longer fill.
        let (row_start, row_end, target_y, content_top) = {
            let needed =
                probes.widget_height(prev.kind, data, kept_width, messages_area.height) as usize;
            if needed > height {
                let extra = needed - height;
                let limit = widths.len().min(messages_area.height as usize);
                let occupied = |start: usize, end: usize| {
                    placements.iter().any(|p: &WidgetPlacement| {
                        p.side == prev.side && {
                            let top = p.rect.y.saturating_sub(messages_area.y) as usize;
                            top < end && start < top + p.rect.height as usize
                        }
                    }) || prev_anchors.iter().any(|other| {
                        other.placement.kind != prev.kind
                            && other.placement.side == prev.side
                            && margins.row_of_line(other.content_top).is_some_and(|top| {
                                top < end && start < top + other.placement.rect.height as usize
                            })
                    })
                };
                let free = |start: usize, end: usize| {
                    end <= limit
                        && widths[start..end]
                            .iter()
                            .all(|&w| w.saturating_sub(rail) >= kept_width)
                        && !occupied(start, end)
                };
                if row_start >= extra && free(row_start - extra, row_start) {
                    let start = row_start - extra;
                    (
                        start,
                        row_end,
                        messages_area.y.saturating_add(start as u16),
                        content_top - extra,
                    )
                } else if free(row_end, row_end + extra) {
                    (row_start, row_end + extra, target_y, content_top)
                } else if data.cloud_info.is_some() {
                    // No room to grow in place, and a cloud session is active:
                    // the cloud reflow pass repacks the whole rail as a unit
                    // (same frame, no dropped widget), so leave the stale-height
                    // slot to it instead of retiring here.
                    (row_start, row_end, target_y, content_top)
                } else {
                    // No room to grow and no repair coming: retire the
                    // stale-height slot so Phase 2 can re-home the widget
                    // (usually the same pocket, sized for the grown body).
                    continue;
                }
            } else {
                (row_start, row_end, target_y, content_top)
            }
        };

        let kept_x = match prev.side {
            Side::Right if row_start < pinned_rows => messages_area
                .x
                .saturating_add(messages_area.width)
                .saturating_sub(pinned_reserve)
                .saturating_sub(kept_width),
            Side::Right => messages_area
                .x
                .saturating_add(messages_area.width)
                .saturating_sub(kept_width),
            Side::Left => messages_area.x,
        };
        let placement = WidgetPlacement {
            kind: prev.kind,
            rect: Rect::new(kept_x, target_y, kept_width, (row_end - row_start) as u16),
            side: prev.side,
        };
        placements.push(placement.clone());
        kept.insert(prev.kind);
        anchored.insert(prev.kind);
        if prev.kind == WidgetKind::Overview {
            overview_active = true;
            overview_shown_rect = Some(placement.rect);
        }
        next_anchors.push(WidgetAnchor {
            placement,
            hidden_frames: 0,
            content_top,
        });

        reserve_rows(&mut all_rects, prev.side, row_start, row_end);
    }

    // Pinned Overview placement: the fixed rect joins the placements now, after
    // Phase 1 (so its band rows are already marked occupied by the residents
    // left of it) and before Phase 2 (so nothing re-homes into it). The anchor
    // carries the current `scroll_top` as `content_top`: the pin itself ignores
    // scrolling, but that value is what a Phase 1 resident would have used, so
    // if pinning is later turned off the Overview hands off to a resident at
    // the top of the current view without teleporting from elsewhere.
    if let Some(pin) = pinned_overview_rect {
        let pin_height = pin.rect.height as usize;
        placements.push(pin.clone());
        next_anchors.push(WidgetAnchor {
            placement: pin,
            hidden_frames: 0,
            content_top: margins.scroll_top,
        });
        kept.insert(WidgetKind::Overview);
        anchored.insert(WidgetKind::Overview);
        overview_active = true;
        reserve_rows(&mut all_rects, Side::Right, 0, pin_height);
    }

    // Phase 2: greedily place remaining widgets.
    //
    // `overview_active` already covers the case where Overview is shown OR only
    // hidden-in-place; in both cases its mergeable widgets (model/context/...)
    // are suppressed so they don't pop in at a *different* location while Overview
    // is momentarily covered. `overview_placed` additionally covers a brand-new
    // Overview placed within this very Phase 2 pass.
    //
    // A shown Overview only owns the sections its rect can actually render.
    // The compact page truncates at its inner height, so a small pocket whose
    // rows the front sections fill truncates the tail (Changes/Commits/Swarm)
    // away; the standalone fallbacks for those sections must stay placeable
    // or their content surfaces nowhere (greptile: a 10-row pocket hid the
    // Commits and SwarmStatus widgets while the Overview truncated both
    // sections, losing worker status and the fresh unpushed commit).
    //
    // Hidden-in-place Overview (`overview_active` set by the Phase 1 branch)
    // suppresses the sections its reclaim slot covers: it pops back into
    // that exact rect, so a fallback planted elsewhere is the churn the
    // anchors exist to prevent. Docks the Overview never covers (Runtime,
    // Changes, Commits) still place, exactly as they do beside a shown one.
    // The rect lives in a Cell: Phase 1 seeds it from the kept placement or
    // the hidden slot, and Phase 2 refreshes it the moment a fresh Overview
    // places, so even the very first frame after a re-home checks the actual
    // placed rect instead of suppressing every mergeable widget for one blind
    // frame.
    let overview_rect = Cell::new(
        placements
            .iter()
            .find(|p| p.kind == WidgetKind::Overview)
            .map(|p| p.rect)
            .or(overview_shown_rect),
    );
    let overview_shows_section = |kind: WidgetKind, probes: &mut ProbeCache| -> bool {
        let Some(rect) = overview_rect.get() else {
            return true;
        };
        let sections = probes.overview_sections(data, rect.width.saturating_sub(2));
        super::info_widget::overview_shows_section_of(kind, data, rect, &sections)
    };
    let mut overview_placed = overview_active;
    for &kind in &available {
        if kept.contains(&kind)
            || anchored.contains(&kind)
            || (overview_placed
                && is_overview_mergeable(kind)
                && overview_shows_section(kind, probes))
        {
            continue;
        }

        let min_h = kind.min_height() + 2;
        let preferred = kind.preferred_side();
        let mut best_idx: Option<usize> = None;
        let mut best_score = i32::MIN;

        for (idx, &(side, _top, height, width, _x, _margin_idx)) in all_rects.iter().enumerate() {
            if height < min_h || width < MIN_WIDGET_WIDTH {
                continue;
            }

            let mut score = -((height as i32 * width as i32) / 10);
            if side == preferred {
                score += 1000;
            }
            // Prefer a pocket that can render the widget's full content:
            // a too-short pocket truncates the widget ("+N more" footers),
            // so it only wins when no pocket hosts the whole thing. The
            // below-pin margin space adds small pockets next to tall ones,
            // and the plain smallest-area preference would truncate there
            // even with a full-height pocket free. `calculate_widget_height`
            // clamps to the pocket, so probe the unclamped content height.
            // The height only depends on the width, so cache per (kind,
            // width) instead of re-rendering the content for each candidate
            // rect in this frame.
            let needed = probes.unclamped_height(kind, data, width);
            if needed <= height {
                score += 1_000_000;
            }
            if score > best_score {
                best_score = score;
                best_idx = Some(idx);
            }
        }

        let Some(idx) = best_idx else {
            continue;
        };

        let (side, top, height, width, x, margin_idx) = all_rects[idx];
        // CloudVm shares its rail with the pending CloudDirectories card:
        // when the pocket cannot host the full card plus the directory
        // listing, cap the render budget so the compact card leaves the
        // rows the listing needs. A directories card that already has a
        // home this frame (kept, anchored, or placed) needs no reservation,
        // and a budget below CloudVm's own minimum means the rail is too
        // tight to host both, so CloudVm takes the pocket as-is.
        let height_budget = if kind == WidgetKind::CloudVm
            && available.contains(&WidgetKind::CloudDirectories)
            && !kept.contains(&WidgetKind::CloudDirectories)
            && !anchored.contains(&WidgetKind::CloudDirectories)
            && !placements
                .iter()
                .any(|p| p.kind == WidgetKind::CloudDirectories)
        {
            let directories_need =
                probes.widget_height(WidgetKind::CloudDirectories, data, width, height);
            let directories_floor =
                directories_need.max(WidgetKind::CloudDirectories.min_height() + 2);
            match height.checked_sub(directories_floor) {
                Some(reserved) if reserved >= min_h => reserved,
                _ => height,
            }
        } else {
            height
        };
        let widget_height = probes.widget_height(kind, data, width, height_budget);
        if widget_height <= 2 {
            continue;
        }

        // Seat the widget at the *bottom* of the pocket so it has the maximum
        // runway to ride upward with the transcript before scrolling off the top -
        // a widget born at the pocket's top row would fall off and re-home every
        // frame (a constant recycle). The leftover free space is the region above.
        let placed_top = top + height.saturating_sub(widget_height);

        let placement = WidgetPlacement {
            kind,
            rect: Rect::new(x, messages_area.y + placed_top, width, widget_height),
            side,
        };
        if kind == WidgetKind::Overview {
            overview_placed = true;
            overview_rect.set(Some(placement.rect));
        }
        placements.push(placement.clone());
        next_anchors.push(WidgetAnchor {
            placement,
            hidden_frames: 0,
            // Bind this fresh widget to the transcript line currently under its top
            // row, so the moment the user keeps scrolling it rides with the content.
            content_top: margins.line_at_row(placed_top as usize),
        });

        let remaining_height = height.saturating_sub(widget_height);
        if remaining_height < MIN_WIDGET_HEIGHT {
            all_rects[idx].2 = 0;
            continue;
        }

        // The leftover pocket is the region above the bottom-seated widget.
        let new_top = top;
        all_rects[idx].1 = new_top;
        all_rects[idx].2 = remaining_height;

        let margin = &margin_spaces[margin_idx];
        let new_end = (new_top as usize + remaining_height as usize).min(margin.widths.len());
        if new_top as usize >= new_end {
            all_rects[idx].2 = 0;
            continue;
        }

        let actual_min_width = margin.widths[new_top as usize..new_end]
            .iter()
            .copied()
            .min()
            .unwrap_or(0);
        let new_min_width = actual_min_width
            .min(MAX_WIDGET_WIDTH)
            .min(messages_area.width);
        all_rects[idx].3 = new_min_width;
        all_rects[idx].4 = match side {
            Side::Right => margin.x_offset.saturating_sub(new_min_width),
            Side::Left => margin.x_offset,
        };
    }

    // A high-priority mergeable card can be seated before Overview, either
    // from an existing anchor or earlier in Phase 2 (notably usage >= 80%).
    // Once Overview has a home, retire those standalone cards and their anchors
    // so the same information is not rendered twice on this or the next frame.
    // A section the Overview's rect cannot render (folded or truncated tail)
    // keeps its standalone card: retiring it would hide that content
    // everywhere, the exact loss the Phase 2 section check above prevents.
    // A hidden-in-place Overview has no shown rect: Phase 2 already
    // suppressed fresh mergeables, and anchored docks it does not cover
    // keep their slots, so there is nothing to sweep here.
    if overview_placed && let Some(rect) = overview_rect.get() {
        let sections = probes.overview_sections(data, rect.width.saturating_sub(2));
        let uncovered = |kind: WidgetKind| {
            !super::info_widget::overview_shows_section_of(kind, data, rect, &sections)
        };
        placements.retain(|p| !is_overview_mergeable(p.kind) || uncovered(p.kind));
        next_anchors
            .retain(|a| !is_overview_mergeable(a.placement.kind) || uncovered(a.placement.kind));
    }

    // Emit in priority order regardless of how the kinds were resolved:
    // Phase 1 keeps anchored slots before Phase 2 seats fresh widgets, so
    // the vec order otherwise depends on which widgets were anchored last
    // frame. Consumers read by kind, but tests and visual debug compare the
    // sequence, so a stable contract beats incidental insertion order.
    let priority_of: HashMap<WidgetKind, usize> = WidgetKind::all_by_priority()
        .iter()
        .enumerate()
        .map(|(rank, &kind)| (kind, rank))
        .collect();
    placements.sort_by_key(|p| priority_of.get(&p.kind).copied().unwrap_or(usize::MAX));

    PlacementOutcome {
        visible: placements,
        anchors: next_anchors,
    }
}

/// Carve the rows `[row_start, row_end)` on `side` out of the candidate empty
/// rectangles so Phase 2 cannot place another widget into space already claimed by
/// an anchored widget - whether that widget is visible this frame or only
/// hidden-in-place. `all_rects` entries are `(side, top, height, width, x, margin)`.
/// A reservation in the middle of a rect splits it: both the rows above and the
/// rows below stay placeable, so a resident anchored mid-viewport never strands
/// the free space beneath it.
fn reserve_rows(
    all_rects: &mut Vec<(Side, u16, u16, u16, u16, usize)>,
    side: Side,
    row_start: usize,
    row_end: usize,
) {
    let mut extra: Vec<(Side, u16, u16, u16, u16, usize)> = Vec::new();
    for rect in all_rects.iter_mut() {
        if rect.2 == 0 || rect.0 != side {
            continue;
        }
        let rect_start = rect.1 as usize;
        let rect_end = rect_start + rect.2 as usize;
        if row_start >= rect_end || row_end <= rect_start {
            continue;
        }

        if row_start <= rect_start && row_end >= rect_end {
            // Fully covered: remove the rect.
            rect.2 = 0;
        } else if row_start <= rect_start {
            // Covered from the top: push the top down past the reserved rows.
            let trim = (row_end - rect_start) as u16;
            rect.1 += trim;
            rect.2 = rect.2.saturating_sub(trim);
        } else if row_end >= rect_end {
            // Covered through the bottom: keep only the top portion.
            rect.2 = (row_start - rect_start) as u16;
        } else {
            // Covered in the middle: keep the top portion here, and push the
            // bottom remainder as its own rect.
            rect.2 = (row_start - rect_start) as u16;
            let bottom_top = row_end as u16;
            let bottom_height = (rect_end - row_end) as u16;
            let mut bottom = *rect;
            bottom.1 = bottom_top;
            bottom.2 = bottom_height;
            extra.push(bottom);
        }
    }
    all_rects.extend(extra);
}

/// Find all valid empty rectangles in the margin.
/// Returns a list of `(top_row, height, width)`.
fn find_all_empty_rects(
    free_widths: &[u16],
    min_width: u16,
    min_height: u16,
) -> Vec<(u16, u16, u16)> {
    let mut rects: Vec<(u16, u16, u16)> = Vec::new();
    if free_widths.is_empty() {
        return rects;
    }

    let mut region_start: Option<usize> = None;
    for (i, &width) in free_widths.iter().enumerate() {
        if width >= min_width {
            if region_start.is_none() {
                region_start = Some(i);
            }
        } else if let Some(start) = region_start {
            add_region_rects(&mut rects, free_widths, start, i, min_width, min_height);
            region_start = None;
        }
    }

    if let Some(start) = region_start {
        add_region_rects(
            &mut rects,
            free_widths,
            start,
            free_widths.len(),
            min_width,
            min_height,
        );
    }

    rects
}

fn add_region_rects(
    rects: &mut Vec<(u16, u16, u16)>,
    free_widths: &[u16],
    start: usize,
    end: usize,
    min_width: u16,
    min_height: u16,
) {
    let region_height = end - start;
    if region_height < min_height as usize {
        return;
    }

    let min_w = free_widths[start..end]
        .iter()
        .copied()
        .min()
        .unwrap_or(0)
        .min(MAX_WIDGET_WIDTH);
    if min_w >= min_width {
        rects.push((start as u16, region_height as u16, min_w));
    }
}

#[cfg(test)]
#[path = "info_widget_layout_tests.rs"]
mod tests;
