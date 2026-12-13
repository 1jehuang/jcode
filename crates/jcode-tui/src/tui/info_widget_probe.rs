//! Per-frame probe memoization for the info widget placement engine.
//! Heights and visibility folds depend only on (data, width), so a whole
//! placement pass (and its retries) reuses the results instead of
//! re-walking every Overview section per probe.

use super::info_widget::{
    InfoWidgetData, WidgetKind, calculate_widget_height, calculate_widget_height_with_sections,
    is_overview_mergeable, overview_shows_section_of,
};
use super::info_widget_layout::{Margins, ProbeCache, WidgetAnchor};
use super::info_widget_overview::section_heights;
use ratatui::layout::Rect;

impl ProbeCache {
    /// Section heights at `inner_width`, memoized: one compute per distinct
    /// width per pass instead of one per probe.
    pub(crate) fn overview_sections(
        &mut self,
        data: &InfoWidgetData,
        inner_width: u16,
    ) -> super::info_widget_overview::SectionHeights {
        if !self
            .overview
            .as_ref()
            .is_some_and(|(w, _)| *w == inner_width)
        {
            self.overview = Some((inner_width, section_heights(data, inner_width)));
        }
        // Copy, not a borrow: the memoized entry stays valid for the pass,
        // and callers never need to juggle lifetimes against `&mut self`.
        match self.overview {
            Some((_, sections)) => sections,
            // Unreachable: the branch above populates the memo, but a
            // zero-width fallback keeps this total instead of panicking.
            None => section_heights(data, inner_width),
        }
    }

    pub(crate) fn overview_height(
        &mut self,
        data: &InfoWidgetData,
        width: u16,
        max_height: u16,
    ) -> u16 {
        let sections = self.overview_sections(data, width.saturating_sub(2));
        calculate_widget_height_with_sections(
            WidgetKind::Overview,
            data,
            width,
            max_height,
            &sections,
        )
    }

    /// Kind-aware height probe: only the Overview reuses the section memo.
    pub(crate) fn widget_height(
        &mut self,
        kind: WidgetKind,
        data: &InfoWidgetData,
        width: u16,
        max_height: u16,
    ) -> u16 {
        if kind != WidgetKind::Overview {
            return calculate_widget_height(kind, data, width, max_height);
        }
        self.overview_height(data, width, max_height)
    }

    /// Unclamped content height, cached per (kind, width): Phase 2 probes
    /// every candidate rect, but the height only depends on the width.
    pub(crate) fn unclamped_height(
        &mut self,
        kind: WidgetKind,
        data: &InfoWidgetData,
        width: u16,
    ) -> u16 {
        if let Some(&h) = self.unclamped.get(&(kind, width)) {
            return h;
        }
        let h = calculate_widget_height(kind, data, width, u16::MAX);
        self.unclamped.insert((kind, width), h);
        h
    }
}

/// Cross-frame memo for the placement retries. Both retry passes re-run a
/// complete placement; when the frame's relevant inputs did not change
/// since the last attempt was rejected, the retry would reject identically,
/// so the memo skips it until those inputs move again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RetryMemo {
    /// Signature (viewport, margins, and mergeable anchor kinds and rect
    /// dims) of the last rejected Overview reclaim retry. The margins carry
    /// the scroll position and free rows, so a scroll that opens or closes
    /// pocket space invalidates a saved rejection.
    pub(crate) reclaim_rejected: Option<ReclaimSignature>,
    /// (resident Overview width, height, needed height, margins) of the last
    /// rejected cloud reflow repack.
    pub(crate) reflow_rejected: Option<(u16, u16, u16, Margins)>,
}

/// Inputs a reclaim retry depends on: the viewport, the margins (free rows
/// and scroll position), and which anchored mergeable widgets (kind and
/// rect dims) held the slots.
pub(super) type ReclaimSignature = (Rect, Margins, Vec<(WidgetKind, u16, u16)>);

pub(super) fn reclaim_retry_signature(
    messages_area: Rect,
    margins: &Margins,
    mergeable_only: &[WidgetAnchor],
) -> ReclaimSignature {
    (
        messages_area,
        margins.clone(),
        mergeable_only
            .iter()
            .map(|a| {
                (
                    a.placement.kind,
                    a.placement.rect.width,
                    a.placement.rect.height,
                )
            })
            .collect(),
    )
}

/// Repack cloud details only when asynchronously loaded Overview rows cannot
/// grow inside their original anchor. Keep the resident layout unless a fresh
/// priority pass fits the full Overview without losing primary visible widgets.
/// The supplemental directory inventory may yield when the viewport is short.
pub(crate) fn calculate_placements_with_cloud_reflow(
    area: Rect,
    margins: &Margins,
    data: &InfoWidgetData,
    enabled: bool,
    anchors: &[WidgetAnchor],
    memo: Option<&mut RetryMemo>,
) -> super::info_widget_layout::PlacementOutcome {
    use super::info_widget_layout::calculate_placements_anchored_with_retry_memo;
    let mut memo = memo;
    let resident = calculate_placements_anchored_with_retry_memo(
        area,
        margins,
        data,
        enabled,
        anchors,
        memo.as_deref_mut(),
    );
    if data.cloud_info.is_none() || anchors.is_empty() {
        return resident;
    }
    let Some(overview) = resident
        .visible
        .iter()
        .find(|p| p.kind == WidgetKind::Overview)
    else {
        return resident;
    };
    let mut probes = ProbeCache::default();
    let needed = probes.overview_height(data, overview.rect.width, area.height);
    if overview.rect.height >= needed {
        return resident;
    }
    // Same repack, same answer: a height-starved Overview whose inputs have
    // not moved would re-run the full placement every frame, so memo the
    // rejected (width, height, needed, margins) and skip until one of them
    // changes. The margins carry the scroll position and free rows, so a
    // scroll or new output can free the rows the repack needs and must
    // invalidate a saved rejection.
    let signature = (
        overview.rect.width,
        overview.rect.height,
        needed,
        margins.clone(),
    );
    let already_rejected = memo
        .as_ref()
        .and_then(|m| m.reflow_rejected.as_ref())
        .map(|prev| *prev == signature)
        .unwrap_or(false);
    if already_rejected {
        return resident;
    }
    let fresh =
        calculate_placements_anchored_with_retry_memo(area, margins, data, enabled, &[], None);
    let fits = fresh.visible.iter().any(|p| {
        p.kind == WidgetKind::Overview
            && p.rect.height >= probes.overview_height(data, p.rect.width, area.height)
    });
    let fresh_overview_rect = fresh
        .visible
        .iter()
        .find(|p| p.kind == WidgetKind::Overview)
        .map(|p| p.rect);
    // CloudDirectories is a standalone side widget, not an Overview section,
    // so a resident one must survive the repack even though the fresh layout
    // does not re-home it; everything else is preserved by kind or by
    // folding back into a fresh Overview tall enough to show the section.
    let preserves = resident.visible.iter().all(|old| {
        old.kind == WidgetKind::CloudDirectories
            || fresh.visible.iter().any(|new| new.kind == old.kind)
            || (is_overview_mergeable(old.kind)
                && fresh_overview_rect
                    .map(|rect| {
                        let sections = probes.overview_sections(data, rect.width.saturating_sub(2));
                        overview_shows_section_of(old.kind, data, rect, &sections)
                    })
                    .unwrap_or(false))
    });
    if fits && preserves {
        if let Some(memo) = memo.as_mut() {
            memo.reflow_rejected = None;
        }
        fresh
    } else {
        if let Some(memo) = memo.as_mut() {
            memo.reflow_rejected = Some(signature);
        }
        resident
    }
}
