//! Regression tests for multi-widget placement contention and degenerate
//! terminal sizes.
//!
//! These pin three invariants of [`calculate_placements_anchored`]:
//!
//! 1. Panic safety: any combination of tiny margins/areas (including margin
//!    profiles that disagree with the area size) must never panic.
//! 2. Containment: every placement stays inside the messages area, so widgets
//!    can never clobber the banner above or the input/status rows below.
//! 3. Disjointness: placed widgets never overlap each other, even when several
//!    widgets (background, overview, memory, ...) compete for the same
//!    margin pockets and lower-priority widgets are silently dropped.

use super::*;
use crate::tui::info_widget::{
    BackgroundInfo, CacheHitInfo, CompactionInfo, DirtyFile, GitInfo, InfoWidgetData, MemoryInfo,
    SwarmInfo, UsageInfo, UsageProvider,
};

/// Kitchen-sink data: all represented widgets compete for margin space.
fn contended_data() -> InfoWidgetData {
    InfoWidgetData {
        model: Some("claude-test-1".to_string()),
        provider_name: Some("anthropic".to_string()),
        session_count: Some(3),
        // Runtime facts upstream still renders, so the Runtime box has a body.
        upstream_provider: Some("openrouter".to_string()),
        tokens_per_second: Some(42.0),
        queue_mode: Some(true),
        context_info: Some(crate::prompt::ContextInfo {
            system_prompt_chars: 20_000,
            total_chars: 60_000,
            ..Default::default()
        }),
        memory_info: Some(MemoryInfo {
            total_count: 4,
            ..Default::default()
        }),
        swarm_info: Some(SwarmInfo {
            session_count: 4,
            subagent_status: Some("running subtask".to_string()),
            session_names: vec!["alpha".to_string(), "beta".to_string()],
            // Managed agents make the SwarmStatus dock eligible, adding a
            // high-priority contender to the placement contention.
            managed_members: vec![
                crate::protocol::SwarmMemberStatus {
                    session_id: "worker-1".to_string(),
                    friendly_name: Some("worker-1".to_string()),
                    status: "running".to_string(),
                    detail: None,
                    task_label: None,
                    role: Some("coordinator".to_string()),
                    is_headless: Some(true),
                    live_attachments: None,
                    status_age_secs: Some(2),
                    output_tail: Some("doing work".to_string()),
                    report_back_to_session_id: Some("parent".to_string()),
                    todo_progress: Some((1, 4)),
                    todo_items: Vec::new(),
                    runtime: crate::protocol::SwarmMemberRuntime::default(),
                },
                crate::protocol::SwarmMemberStatus {
                    session_id: "worker-2".to_string(),
                    friendly_name: Some("worker-2".to_string()),
                    status: "blocked".to_string(),
                    detail: None,
                    task_label: None,
                    role: None,
                    is_headless: Some(true),
                    live_attachments: None,
                    status_age_secs: Some(30),
                    output_tail: None,
                    report_back_to_session_id: Some("parent".to_string()),
                    todo_progress: None,
                    todo_items: Vec::new(),
                    runtime: crate::protocol::SwarmMemberRuntime::default(),
                },
            ],
            ..Default::default()
        }),
        background_info: Some(BackgroundInfo {
            running_count: 2,
            running_tasks: vec!["bash".to_string(), "task".to_string()],
            ..Default::default()
        }),
        usage_info: Some(UsageInfo {
            provider: UsageProvider::Anthropic,
            primary_limit_label: Some("5-hour".to_string()),
            five_hour: 0.4,
            secondary_limit_label: Some("Weekly".to_string()),
            seven_day: 0.6,
            available: true,
            ..Default::default()
        }),
        cache_hit_info: Some(CacheHitInfo {
            reported_input_tokens: 2_000,
            prompt_tokens: Some(2_000),
            read_tokens: 1_500,
            ..Default::default()
        }),
        compaction_info: Some(CompactionInfo {
            is_compacting: false,
            compacted_messages: 12,
            active_messages: 6,
            summary_chars: 500,
            mode: "auto".to_string(),
        }),
        git_info: Some(GitInfo {
            branch: "master".to_string(),
            modified: 2,
            staged: 1,
            untracked: 1,
            ahead: 1,
            behind: 0,
            dirty_files: vec![DirtyFile::new('M', "a.rs"), DirtyFile::new('M', "b.rs")],
            dirty_total: 2,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn rects_overlap(a: &Rect, b: &Rect) -> bool {
    let ax2 = a.x as u32 + a.width as u32;
    let ay2 = a.y as u32 + a.height as u32;
    let bx2 = b.x as u32 + b.width as u32;
    let by2 = b.y as u32 + b.height as u32;
    ((a.x as u32) < bx2 && (b.x as u32) < ax2) && ((a.y as u32) < by2 && (b.y as u32) < ay2)
}

/// All placements must be non-degenerate, inside the messages area, and
/// pairwise disjoint.
fn assert_placements_sane(label: &str, area: Rect, placements: &[WidgetPlacement]) {
    for p in placements {
        assert!(
            p.rect.width > 0 && p.rect.height > 0,
            "{label}: degenerate placement {:?}",
            p
        );
        assert!(
            p.rect.x >= area.x
                && p.rect.y >= area.y
                && p.rect.x as u32 + p.rect.width as u32 <= area.x as u32 + area.width as u32
                && p.rect.y as u32 + p.rect.height as u32 <= area.y as u32 + area.height as u32,
            "{label}: placement escapes area {area:?}: {:?}",
            p
        );
    }
    for i in 0..placements.len() {
        for j in (i + 1)..placements.len() {
            assert!(
                !rects_overlap(&placements[i].rect, &placements[j].rect),
                "{label}: placements overlap: {:?} vs {:?}",
                placements[i],
                placements[j]
            );
        }
    }
}

fn margins_for(width: u16, rows: usize, centered: bool) -> Margins {
    Margins {
        right_widths: vec![width; rows],
        left_widths: if centered {
            vec![width; rows]
        } else {
            Vec::new()
        },
        centered,
        scroll_top: 10,
        ..Default::default()
    }
}

/// (a) Panic safety and containment across degenerate terminal sizes with all
/// widgets eligible: margin widths 0-12 (plus a few placeable widths) and
/// heights 0-5 (plus a few placeable heights), fresh and with carried anchors.
#[test]
fn degenerate_sizes_with_full_contention_never_panic_or_escape() {
    let data = contended_data();

    // Anchors captured from a healthy frame, then replayed into every
    // degenerate frame to exercise the Phase 1 (pinned-anchor) paths too.
    // Note: real margins always partition free space around content, so
    // left + right widths never exceed the area width; the synthetic margins
    // here respect that invariant (40 + 40 <= 100).
    let healthy_area = Rect::new(2, 1, 100, 12);
    let healthy =
        calculate_placements_anchored(healthy_area, &margins_for(40, 12, false), &data, true, &[]);
    assert!(
        !healthy.visible.is_empty(),
        "healthy frame should place at least one widget"
    );

    let widths: Vec<u16> = (0..=12).chain([24, 30, 40]).collect();
    let heights: Vec<u16> = (0..=5).chain([6, 8, 12]).collect();
    for &margin_w in &widths {
        for &h in &heights {
            for centered in [false, true] {
                let label = format!("margin_w={margin_w} h={h} centered={centered}");
                let area = Rect::new(2, 1, 100, h);
                let margins = margins_for(margin_w, h as usize, centered);

                let fresh = calculate_placements_anchored(area, &margins, &data, true, &[]);
                assert_placements_sane(&format!("{label} (fresh)"), area, &fresh.visible);

                // Same frame with the fresh anchors fed back (steady state).
                let steady =
                    calculate_placements_anchored(area, &margins, &data, true, &fresh.anchors);
                assert_placements_sane(&format!("{label} (steady)"), area, &steady.visible);

                // Anchors recorded against a bigger frame must not let a
                // widget escape a now-smaller area.
                let shrunk =
                    calculate_placements_anchored(area, &margins, &data, true, &healthy.anchors);
                assert_placements_sane(&format!("{label} (shrunk)"), area, &shrunk.visible);
            }
        }
    }
}

/// (b) When Overview is shown, its mergeable widgets (background,
/// swarm, ...) must not also place standalone.
#[test]
fn overview_suppresses_mergeable_widgets_under_contention() {
    let data = contended_data();
    let area = Rect::new(0, 0, 100, 40);
    let outcome =
        calculate_placements_anchored(area, &margins_for(40, 40, false), &data, true, &[]);
    assert_placements_sane("overview contention", area, &outcome.visible);
    let kinds: Vec<WidgetKind> = outcome.visible.iter().map(|p| p.kind).collect();
    assert!(
        kinds.contains(&WidgetKind::Overview),
        "overview should place with ample space, got {kinds:?}"
    );
    for kind in &kinds {
        if *kind != WidgetKind::Overview {
            assert!(
                !is_overview_mergeable(*kind),
                "mergeable widget {kind:?} placed alongside overview: {kinds:?}"
            );
        }
    }
}

#[test]
fn high_usage_is_not_duplicated_when_overview_can_fit() {
    let mut data = contended_data();
    data.usage_info.as_mut().unwrap().seven_day = 0.94;
    let area = Rect::new(0, 0, 100, 60);
    let margins = margins_for(40, 60, false);
    assert!(
        data.effective_priority(WidgetKind::UsageLimits)
            < data.effective_priority(WidgetKind::Overview)
    );

    // Exercise both a fresh priority-promoted card and a standalone card
    // carried from a previous frame before Overview had a place.
    let usage_anchor = WidgetAnchor {
        placement: WidgetPlacement {
            kind: WidgetKind::UsageLimits,
            rect: Rect::new(60, 55, 40, 5),
            side: Side::Right,
        },
        hidden_frames: 0,
        content_top: margins.scroll_top + 55,
    };
    for anchors in [Vec::new(), vec![usage_anchor]] {
        let outcome = calculate_placements_anchored(area, &margins, &data, true, &anchors);
        assert_placements_sane("high usage", area, &outcome.visible);
        assert!(
            outcome
                .visible
                .iter()
                .any(|p| p.kind == WidgetKind::Overview)
        );
        assert!(
            !outcome
                .visible
                .iter()
                .any(|p| p.kind == WidgetKind::UsageLimits)
        );
        assert!(
            !outcome
                .anchors
                .iter()
                .any(|a| a.placement.kind == WidgetKind::UsageLimits)
        );
        let steady = calculate_placements_anchored(area, &margins, &data, true, &outcome.anchors);
        assert!(
            steady
                .visible
                .iter()
                .any(|p| p.kind == WidgetKind::Overview)
        );
        assert!(
            !steady
                .visible
                .iter()
                .any(|p| p.kind == WidgetKind::UsageLimits)
        );
    }
}

#[test]
fn high_usage_stays_visible_when_overview_cannot_fit() {
    let mut data = contended_data();
    data.usage_info.as_mut().unwrap().seven_day = 0.94;
    let area = Rect::new(0, 0, 100, 7);
    let outcome = calculate_placements_anchored(area, &margins_for(40, 7, false), &data, true, &[]);
    assert!(
        !outcome
            .visible
            .iter()
            .any(|p| p.kind == WidgetKind::Overview)
    );
    assert!(
        outcome
            .visible
            .iter()
            .any(|p| p.kind == WidgetKind::UsageLimits)
    );
}

/// Managed agents stay in the progress view, never in a redundant margin dock.
#[test]
fn swarm_status_widget_is_never_available() {
    let data = contended_data();
    assert!(!data.has_data_for(WidgetKind::SwarmStatus));
    assert!(!data.available_widgets().contains(&WidgetKind::SwarmStatus));
    let area = Rect::new(0, 0, 100, 40);
    let outcome = calculate_placements_anchored(area, &margins_for(40, 40, true), &data, true, &[]);
    assert!(
        outcome
            .visible
            .iter()
            .all(|p| p.kind != WidgetKind::SwarmStatus)
    );

    // Without managed members the widget stays out of layout entirely, no
    // matter how rich the rest of swarm_info is (legacy session-list data).
    let mut without = contended_data();
    without
        .swarm_info
        .as_mut()
        .expect("swarm info")
        .managed_members
        .clear();
    assert!(
        !without.has_data_for(WidgetKind::SwarmStatus),
        "SwarmStatus must stay hidden without managed agents"
    );
    assert!(
        !without
            .available_widgets()
            .contains(&WidgetKind::SwarmStatus)
    );

    let area = Rect::new(0, 0, 100, 40);
    let outcome =
        calculate_placements_anchored(area, &margins_for(40, 40, true), &without, true, &[]);
    assert!(
        outcome
            .visible
            .iter()
            .all(|p| p.kind != WidgetKind::SwarmStatus),
        "SwarmStatus should never be placed without managed agents"
    );
}

/// A margin profile longer than the messages area (caller bug or stale data)
/// must not let widgets place below the viewport, where they would draw over
/// the input and status rows.
#[test]
fn margin_profile_longer_than_area_cannot_place_below_viewport() {
    let data = contended_data();
    let area = Rect::new(0, 0, 100, 8);
    let margins = margins_for(40, 50, false);

    let fresh = calculate_placements_anchored(area, &margins, &data, true, &[]);
    assert_placements_sane("long profile (fresh)", area, &fresh.visible);

    // Anchors recorded against a 40-row frame, replayed into the 8-row frame
    // with the oversized profile: Phase 1 must not keep a placement whose rows
    // exist in the profile but not in the area.
    let tall_area = Rect::new(0, 0, 100, 40);
    let tall =
        calculate_placements_anchored(tall_area, &margins_for(40, 40, false), &data, true, &[]);
    let shrunk = calculate_placements_anchored(area, &margins, &data, true, &tall.anchors);
    assert_placements_sane("long profile (stale anchors)", area, &shrunk.visible);
}

/// When the messages area shifts down between frames (e.g. a banner appears
/// above it), anchors recorded against the old, higher area must be dropped
/// and re-homed inside the new bounds instead of rendering over the banner.
#[test]
fn stale_anchor_above_shifted_area_is_rehomed_not_drawn_out_of_bounds() {
    let data = contended_data();

    let area0 = Rect::new(0, 0, 80, 20);
    let first = calculate_placements_anchored(area0, &margins_for(40, 20, false), &data, true, &[]);
    assert!(!first.visible.is_empty());
    // Shift past an actual resident, independent of how many non-plan
    // widgets currently fit in the layout.
    let shifted_y = first.visible.iter().map(|p| p.rect.y).min().unwrap() + 1;
    assert!(shifted_y < area0.height);
    let area1 = Rect::new(0, shifted_y, 80, area0.height - shifted_y);
    let second = calculate_placements_anchored(
        area1,
        &margins_for(40, area1.height as usize, false),
        &data,
        true,
        &first.anchors,
    );
    assert_placements_sane("shifted area", area1, &second.visible);
}

/// Model + context only: the typical session data behind the right-hand box.
/// Model and context live on the status line, so the Overview is built from
/// the detail sections a typical session also has: the transport (Runtime) and
/// subscription limits.
fn model_and_context_data() -> InfoWidgetData {
    InfoWidgetData {
        model: Some("GLM-5.3".to_string()),
        provider_name: Some("e2e-mock".to_string()),
        tokens_per_second: Some(42.0),
        usage_info: Some(crate::tui::info_widget::UsageInfo {
            provider: crate::tui::info_widget::UsageProvider::Anthropic,
            five_hour: 0.2,
            seven_day: 0.4,
            available: true,
            ..Default::default()
        }),
        context_info: Some(crate::prompt::ContextInfo {
            system_prompt_chars: 20_000,
            total_chars: 200_000,
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Ragged chat: a full-width line every `period` rows, so the tallest free
/// pocket is `period - 1` rows.
fn ragged_margins(period: usize, scroll_top: usize) -> Margins {
    let free: Vec<u16> = (0..40)
        .map(|r| {
            if (scroll_top + r) % period == period - 1 {
                4
            } else {
                60
            }
        })
        .collect();
    Margins {
        right_widths: free.clone(),
        right_reliable: free,
        scroll_top,
        ..Default::default()
    }
}

fn right_kinds(placements: &[WidgetPlacement]) -> Vec<WidgetKind> {
    placements
        .iter()
        .filter(|p| p.side == Side::Right)
        .map(|p| p.kind)
        .collect()
}

/// A pocket tall enough for the combined box must get the combined box, not
/// its parts scattered as separate boxes. Previously Overview required a fixed
/// 10-row pocket even though it renders ~5 rows, so a ragged chat split it.
#[test]
fn overview_stays_whole_when_pocket_fits_its_real_height() {
    let data = model_and_context_data();
    let area = Rect::new(0, 0, 140, 40);
    let overview_h = calculate_widget_height(WidgetKind::Overview, &data, 40, 40);
    assert!(
        overview_h > 2 && overview_h < 10,
        "overview height {overview_h}"
    );
    // Pockets of 8 free rows: taller than the box, shorter than the old fixed 10.
    let out = calculate_placements_anchored(area, &ragged_margins(9, 0), &data, true, &[]);
    assert_placements_sane("ragged 9", area, &out.visible);
    assert_eq!(right_kinds(&out.visible), vec![WidgetKind::Overview]);
}

/// Split parts anchored while space was scarce must merge back into the
/// combined box once a pocket that fits it appears, instead of riding the
/// transcript as separate boxes until they scroll off.
#[test]
fn split_widgets_merge_back_into_overview_when_space_returns() {
    let data = model_and_context_data();
    let area = Rect::new(0, 0, 140, 40);
    // Anchors as a previous frame left them: model and context placed as two
    // separate right-side boxes, still on screen.
    let split = |kind: WidgetKind, y: u16, h: u16| WidgetAnchor {
        placement: WidgetPlacement {
            kind,
            rect: Rect::new(100, y, 40, h),
            side: Side::Right,
        },
        hidden_frames: 0,
        content_top: y as usize,
    };
    let anchors = vec![
        split(WidgetKind::ModelInfo, 2, 4),
        split(WidgetKind::KvCache, 20, 3),
    ];
    let roomy = Margins {
        right_widths: vec![60; 40],
        right_reliable: vec![60; 40],
        scroll_top: 0,
        ..Default::default()
    };
    let out = calculate_placements_anchored(area, &roomy, &data, true, &anchors);
    assert_placements_sane("merge back", area, &out.visible);
    assert_eq!(right_kinds(&out.visible), vec![WidgetKind::Overview]);
    assert!(
        out.anchors
            .iter()
            .all(|a| !is_overview_mergeable(a.placement.kind)),
        "split anchors must be retired once overview is placed: {:?}",
        out.anchors
            .iter()
            .map(|a| a.placement.kind)
            .collect::<Vec<_>>()
    );
}

/// Over a long ragged chat that scrolls one line per frame, the right side
/// never shows the combined box and one of its parts at the same time, and
/// shows at most one box whenever the combined box fits.
#[test]
fn growing_ragged_chat_never_shows_overview_parts_alongside_overview() {
    let data = model_and_context_data();
    let area = Rect::new(0, 0, 140, 40);
    let mut anchors: Vec<WidgetAnchor> = Vec::new();
    for frame in 0..300usize {
        let out =
            calculate_placements_anchored(area, &ragged_margins(9, frame), &data, true, &anchors);
        assert_placements_sane("growing chat", area, &out.visible);
        let kinds = right_kinds(&out.visible);
        assert!(
            kinds.len() <= 1,
            "frame {frame}: right side fragmented into {kinds:?}"
        );
        anchors = out.anchors;
    }
}

/// Re-merging must not oscillate: in a ragged chat where the combined box only
/// fits some of the time, the right side must not flip between one merged box
/// and scattered parts frame after frame.
#[test]
fn remerge_does_not_flicker_between_merged_and_split() {
    let data = contended_data();
    let area = Rect::new(0, 0, 140, 40);
    let mut anchors: Vec<WidgetAnchor> = Vec::new();
    let mut flips = 0usize;
    let mut last_had_overview: Option<bool> = None;
    for frame in 0..300usize {
        // Alternate dense and sparse stretches of transcript.
        let period = if (frame / 40) % 2 == 0 { 5 } else { 12 };
        let out = calculate_placements_anchored(
            area,
            &ragged_margins(period, frame),
            &data,
            true,
            &anchors,
        );
        assert_placements_sane("remerge flicker", area, &out.visible);
        let kinds: Vec<WidgetKind> = out.visible.iter().map(|p| p.kind).collect();
        if kinds.contains(&WidgetKind::Overview) {
            for k in &kinds {
                assert!(
                    !is_overview_mergeable(*k),
                    "frame {frame}: {k:?} shown alongside overview {kinds:?}"
                );
            }
        }
        let has = kinds.contains(&WidgetKind::Overview);
        if last_had_overview.is_some_and(|l| l != has) {
            flips += 1;
        }
        last_had_overview = Some(has);
        anchors = out.anchors;
    }
    // Seven dense/sparse transitions over the run: allow a switch per
    // transition, not per frame.
    assert!(flips <= 14, "merged/split state flipped {flips} times");
}

/// A widget that is not part of Overview (memory) keeps its own anchor when
/// the split parts are merged back.
#[test]
fn remerge_keeps_non_mergeable_anchors() {
    let data = contended_data();
    let area = Rect::new(0, 0, 140, 40);
    let anchor = |kind: WidgetKind, y: u16, h: u16| WidgetAnchor {
        placement: WidgetPlacement {
            kind,
            rect: Rect::new(100, y, 40, h),
            side: Side::Right,
        },
        hidden_frames: 0,
        content_top: y as usize,
    };
    let anchors = vec![
        anchor(WidgetKind::ModelInfo, 1, 4),
        anchor(WidgetKind::MemoryActivity, 30, 6),
    ];
    let roomy = Margins {
        right_widths: vec![60; 40],
        right_reliable: vec![60; 40],
        scroll_top: 0,
        ..Default::default()
    };
    let out = calculate_placements_anchored(area, &roomy, &data, true, &anchors);
    assert_placements_sane("keep memory", area, &out.visible);
    let kinds: Vec<WidgetKind> = out.visible.iter().map(|p| p.kind).collect();
    assert!(kinds.contains(&WidgetKind::Overview), "{kinds:?}");
    let memory = out
        .visible
        .iter()
        .find(|p| p.kind == WidgetKind::MemoryActivity)
        .expect("memory widget kept");
    assert_eq!(memory.rect.y, 30, "memory must hold its anchored slot");
}

fn right_anchor(kind: WidgetKind, y: u16, h: u16) -> WidgetAnchor {
    WidgetAnchor {
        placement: WidgetPlacement {
            kind,
            rect: Rect::new(100, y, 40, h),
            side: Side::Right,
        },
        hidden_frames: 0,
        content_top: y as usize,
    }
}

fn roomy_margins() -> Margins {
    Margins {
        right_widths: vec![60; 40],
        right_reliable: vec![60; 40],
        scroll_top: 0,
        ..Default::default()
    }
}

/// Review #1456 (1): an Overview seated in a slot sized for model + context
/// must not stay in that slot once background tasks make it taller - holding it would
/// suppress the parts and render nothing (the content no longer fits).
#[test]
fn overview_that_outgrows_its_slot_rehomes_instead_of_going_blank() {
    let mut data = model_and_context_data();
    let small = calculate_widget_height(WidgetKind::Overview, &data, 40, 40);
    let anchors = vec![right_anchor(WidgetKind::Overview, 3, small)];
    data.background_info = Some(BackgroundInfo {
        running_count: 3,
        running_tasks: vec!["compile".into(), "validate".into(), "package".into()],
        ..Default::default()
    });
    let grown = calculate_widget_height(WidgetKind::Overview, &data, 40, 40);
    assert!(
        grown > small,
        "precondition: background tasks grow overview ({small} -> {grown})"
    );
    let area = Rect::new(0, 0, 140, 40);
    let out = calculate_placements_anchored(area, &roomy_margins(), &data, true, &anchors);
    assert_placements_sane("outgrown", area, &out.visible);
    let overview = out
        .visible
        .iter()
        .find(|p| p.kind == WidgetKind::Overview)
        .expect("overview still shown");
    assert!(
        overview.rect.height >= grown,
        "overview kept a {}-row slot for {grown}-row content",
        overview.rect.height
    );
}

/// Review #1456 (2): the re-merge fit test must use space left after other
/// anchored widgets reserve their rows. If memory holds the only pocket tall
/// enough for Overview, the split context box must stay visible.
#[test]
fn remerge_keeps_split_part_when_other_anchor_holds_the_only_pocket() {
    let data = contended_data();
    let area = Rect::new(0, 0, 140, 40);
    let overview_need = super::phase2_min_height(WidgetKind::Overview, &data);
    // One tall pocket (rows 0..=17), then dense lines, then a 4-row pocket
    // (rows 30..=33) that only fits the small context box.
    let free: Vec<u16> = (0..40)
        .map(|r| {
            if r <= 17 || (30..=33).contains(&r) {
                60
            } else {
                4
            }
        })
        .collect();
    assert!(
        18 >= overview_need,
        "precondition: tall pocket fits overview"
    );
    let margins = Margins {
        right_widths: free.clone(),
        right_reliable: free,
        scroll_top: 0,
        ..Default::default()
    };
    // Memory occupies the tall pocket; context sits split in the small one.
    let anchors = vec![
        right_anchor(WidgetKind::MemoryActivity, 0, 18),
        right_anchor(WidgetKind::ModelInfo, 30, 4),
    ];
    let out = calculate_placements_anchored(area, &margins, &data, true, &anchors);
    assert_placements_sane("reserved pocket", area, &out.visible);
    let kinds: Vec<WidgetKind> = out.visible.iter().map(|p| p.kind).collect();
    assert!(
        kinds.contains(&WidgetKind::ModelInfo) || kinds.contains(&WidgetKind::Overview),
        "context information vanished: {kinds:?}"
    );
}

/// Review #1456 (3): swarm and compaction are Overview-suppressed but Overview
/// does not render them, so re-merging must keep their boxes.
#[test]
fn remerge_keeps_swarm_and_compaction_boxes() {
    let data = contended_data();
    let area = Rect::new(0, 0, 140, 40);
    {
        let kind = WidgetKind::Compaction;
        assert!(data.has_data_for(kind), "precondition: {kind:?} has data");
        let anchors = vec![
            right_anchor(WidgetKind::ModelInfo, 1, 4),
            right_anchor(kind, 30, 6),
        ];
        let out = calculate_placements_anchored(area, &roomy_margins(), &data, true, &anchors);
        assert_placements_sane("keep swarm/compaction", area, &out.visible);
        let kinds: Vec<WidgetKind> = out.visible.iter().map(|p| p.kind).collect();
        assert!(kinds.contains(&WidgetKind::Overview), "{kinds:?}");
        assert!(
            kinds.contains(&kind),
            "{kind:?} box dropped by re-merge: {kinds:?}"
        );
    }
}

/// Review #1456 (4): re-merge must not retire a split part and then lose the
/// only Overview-sized pocket to a higher-priority widget (Diagrams). The
/// retirement is only committed if Overview is actually placed.
#[test]
fn remerge_keeps_split_part_when_higher_priority_widget_takes_the_pocket() {
    let mut data = model_and_context_data();
    data.diagrams = vec![crate::tui::info_widget::DiagramInfo {
        hash: 70,
        width: 800,
        height: 400,
        label: None,
    }];
    assert!(data.available_widgets().first() == Some(&WidgetKind::Diagrams));
    let area = Rect::new(0, 0, 140, 40);
    // A single 12-row pocket (rows 0..=11) that Diagrams fills, dense lines,
    // then a 4-row pocket (rows 17..=20) holding the split context box.
    let free: Vec<u16> = (0..40)
        .map(|r| {
            if r <= 11 || (17..=20).contains(&r) {
                60
            } else {
                4
            }
        })
        .collect();
    let margins = Margins {
        right_widths: free.clone(),
        right_reliable: free,
        scroll_top: 0,
        ..Default::default()
    };
    let anchors = vec![right_anchor(WidgetKind::ModelInfo, 17, 4)];
    let out = calculate_placements_anchored(area, &margins, &data, true, &anchors);
    assert_placements_sane("diagram takes pocket", area, &out.visible);
    let kinds: Vec<WidgetKind> = out.visible.iter().map(|p| p.kind).collect();
    assert!(
        kinds.contains(&WidgetKind::ModelInfo) || kinds.contains(&WidgetKind::Overview),
        "context information vanished: {kinds:?}"
    );
}

/// Scroll the viewport over a ragged transcript like a mouse wheel does (a few
/// lines per step) and record what the right-hand box looks like each frame.
fn scroll_frames(
    data: &InfoWidgetData,
    area: Rect,
    margins_at: impl Fn(usize) -> Margins,
    scroll_tops: impl Iterator<Item = usize>,
) -> Vec<Vec<WidgetPlacement>> {
    let mut anchors: Vec<WidgetAnchor> = Vec::new();
    let mut frames = Vec::new();
    for scroll_top in scroll_tops {
        let out =
            calculate_placements_anchored(area, &margins_at(scroll_top), data, true, &anchors);
        assert_placements_sane(&format!("scroll {scroll_top}"), area, &out.visible);
        anchors = out.anchors;
        frames.push(out.visible);
    }
    frames
}

/// Reported bug: scrolling the chat broke the right-hand box apart. The box
/// rode its transcript line until that line scrolled past the viewport edge,
/// was dropped, and was re-homed from scratch into whatever pocket had settled
/// that frame, which usually only fit its parts. It came back as separate
/// Context / KV cache / Model boxes. Residents now stop at the viewport edge.
#[test]
fn scrolling_up_keeps_overview_whole_instead_of_splitting_it() {
    let data = contended_overview_data();
    let area = Rect::new(0, 0, 140, 40);
    // What the live trace showed: the text leaves room for the whole box
    // (long lines every 13 rows), but the settled space a *new* widget may be
    // placed in is scarce (pockets of 5 rows), which fits only the parts.
    let margins_at = |scroll_top: usize| {
        let wall = |r: usize, period: usize| (scroll_top + r).is_multiple_of(period);
        Margins {
            right_widths: (0..40).map(|r| if wall(r, 13) { 4 } else { 60 }).collect(),
            right_reliable: (0..40).map(|r| if wall(r, 6) { 4 } else { 60 }).collect(),
            scroll_top,
            ..Default::default()
        }
    };
    // Settle the box in a roomy frame at the bottom, then wheel up 3 lines at a time.
    let mut anchors = Vec::new();
    let roomy = calculate_placements_anchored(area, &roomy_margins_at(600), &data, true, &anchors);
    anchors = roomy.anchors;
    assert_eq!(right_kinds(&roomy.visible), vec![WidgetKind::Overview]);
    let mut scattered = 0;
    let mut shown = 0;
    for step in 1..=60 {
        let scroll_top = 600 - step * 3;
        let out =
            calculate_placements_anchored(area, &margins_at(scroll_top), &data, true, &anchors);
        assert_placements_sane(&format!("wheel {step}"), area, &out.visible);
        anchors = out.anchors;
        let kinds = right_kinds(&out.visible);
        if kinds == vec![WidgetKind::Overview] {
            shown += 1;
        } else if !kinds.is_empty() {
            scattered += 1;
        }
    }
    assert_eq!(
        scattered, 0,
        "Overview split into its parts while scrolling"
    );
    assert!(
        shown >= 50,
        "Overview visible on only {shown}/60 wheel steps"
    );
}

/// Guard for edge sticking: scrolling down (toward newer messages) pushes the
/// box past the bottom edge, and it must stay whole there.
#[test]
fn scrolling_down_keeps_overview_whole_at_bottom_edge() {
    let data = contended_overview_data();
    let area = Rect::new(0, 0, 140, 40);
    let frames = scroll_frames(&data, area, roomy_margins_at, (0..40).map(|s| 100 + s * 3));
    for (i, frame) in frames.iter().enumerate() {
        assert_eq!(
            right_kinds(frame),
            vec![WidgetKind::Overview],
            "frame {i}: {frame:?}"
        );
    }
}

/// Guard for edge sticking: a resident stuck at an edge must not bounce. An
/// earlier version of the fix re-bound it to the line it was pushed onto, so
/// it rode away from the edge and snapped back every frame.
#[test]
fn edge_stuck_overview_does_not_saw_tooth() {
    let data = contended_overview_data();
    let area = Rect::new(0, 0, 140, 40);
    let frames = scroll_frames(&data, area, roomy_margins_at, (0..30).map(|s| 900 - s * 3));
    let ys: Vec<u16> = frames
        .iter()
        .skip(15)
        .map(|f| {
            f.iter()
                .find(|p| p.kind == WidgetKind::Overview)
                .unwrap()
                .rect
                .y
        })
        .collect();
    assert!(
        ys.windows(2).all(|w| w[0] == w[1]),
        "edge-stuck overview moved: {ys:?}"
    );
}

/// Guard for edge sticking: two residents pushed toward the same edge must not
/// be drawn on top of each other (seen live while developing the fix).
#[test]
fn edge_stuck_residents_never_overlap() {
    let data = model_and_context_data();
    let area = Rect::new(0, 0, 140, 40);
    let anchors = vec![
        right_anchor(WidgetKind::KvCache, 30, 5),
        right_anchor(WidgetKind::ModelInfo, 34, 3),
    ];
    let mut prev = anchors;
    for step in 0..20 {
        let out =
            calculate_placements_anchored(area, &roomy_margins_at(step * 3), &data, true, &prev);
        assert_placements_sane(&format!("step {step}"), area, &out.visible);
        prev = out.anchors;
    }
}

fn roomy_margins_at(scroll_top: usize) -> Margins {
    Margins {
        scroll_top,
        ..roomy_margins()
    }
}

/// Model + context + KV cache + git: the Overview is ~8 rows, taller than the
/// pockets a ragged chat usually leaves, while each part fits on its own.
fn contended_overview_data() -> InfoWidgetData {
    InfoWidgetData {
        background_info: Some(BackgroundInfo {
            running_count: 2,
            running_tasks: vec!["compile".into(), "validate".into()],
            ..Default::default()
        }),
        ..model_and_context_data()
    }
}

#[test]
fn remerge_keeps_slot_of_widget_hidden_below_top_band() {
    let mut data = InfoWidgetData {
        session_name: Some("slot-review".into()),
        connection_type: Some("https".into()),
        upstream_provider: Some("openrouter".into()),
        tokens_per_second: Some(42.0),
        memory_info: Some(MemoryInfo {
            total_count: 4,
            activity: Some(crate::tui::info_widget::MemoryActivity {
                state: crate::tui::info_widget::MemoryState::Embedding,
                state_since: std::time::Instant::now(),
                pipeline: None,
                recent_events: Vec::new(),
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mem_h = calculate_widget_height(WidgetKind::MemoryActivity, &data, 40, u16::MAX) as usize;
    data.cache_hit_info = Some(CacheHitInfo {
        reported_input_tokens: 2_000,
        prompt_tokens: Some(2_000),
        read_tokens: 1_500,
        ..Default::default()
    });
    let ov = calculate_widget_height(WidgetKind::Overview, &data, 40, u16::MAX) as usize;
    assert!(
        ov > 2 && ov < mem_h,
        "natural overview {ov} must fit below natural memory {mem_h}"
    );
    let part_h = calculate_widget_height(WidgetKind::ModelInfo, &data, 40, u16::MAX) as usize;
    assert!(part_h >= 2 && part_h < ov);
    let band = mem_h + 2;
    let rows = band + ov + 1 + 5 * (part_h + 1);
    let area = Rect::new(0, 0, 140, rows as u16);
    let widths_with = |covered: bool| -> Vec<u16> {
        (0..rows)
            .map(|r| {
                let blocked = r < band
                    || (covered
                        && if r < band + ov {
                            false
                        } else {
                            r == band + ov || (r - band - ov - 1) % (part_h + 1) == part_h
                        });
                if blocked { 0 } else { 40 }
            })
            .collect()
    };
    assert_eq!(
        widths_with(true)
            .windows(ov)
            .filter(|rows| rows.iter().all(|width| *width == 40))
            .count(),
        1,
        "the only natural Overview-sized pocket must intersect held memory"
    );
    let margins = |covered: bool, scroll_top: usize| Margins {
        right_widths: widths_with(covered),
        right_reliable: widths_with(covered),
        scroll_top,
        content_start_row: band,
        content_churning: true,
        ..Default::default()
    };
    let mut initial_data = data.clone();
    initial_data.cache_hit_info = None;
    let initial = calculate_placements_anchored(area, &margins(false, 0), &initial_data, true, &[]);
    let initial_memory = initial
        .anchors
        .iter()
        .find(|a| a.placement.kind == WidgetKind::MemoryActivity)
        .expect("real first frame must place active memory");
    assert_eq!(initial_memory.placement.rect.height as usize, mem_h);
    assert!(
        initial
            .anchors
            .iter()
            .any(|a| a.placement.kind != WidgetKind::MemoryActivity),
        "real split part must trigger remerge"
    );
    let hidden =
        calculate_placements_anchored(area, &margins(true, 200), &data, true, &initial.anchors);
    assert_placements_sane("hidden frame", area, &hidden.visible);
    let held = hidden
        .anchors
        .iter()
        .find(|a| a.placement.kind == WidgetKind::MemoryActivity)
        .expect("transient obstruction must hold memory anchor");
    assert!(held.hidden_frames > 0);
    assert!(
        !hidden
            .visible
            .iter()
            .any(|p| p.kind == WidgetKind::MemoryActivity)
    );
    let slot = (band, band + mem_h);
    for p in &hidden.visible {
        let (start, end) = (p.rect.y as usize, (p.rect.y + p.rect.height) as usize);
        assert!(
            end <= slot.0 || start >= slot.1,
            "{:?} stole hidden slot {slot:?}",
            p
        );
    }
    assert!(
        hidden
            .visible
            .iter()
            .any(|p| p.kind == WidgetKind::ModelInfo),
        "held memory leaves only natural split-part pockets, not an Overview pocket"
    );
    let cleared =
        calculate_placements_anchored(area, &margins(false, 200), &data, true, &hidden.anchors);
    assert_placements_sane("cleared frame", area, &cleared.visible);
    let back = cleared
        .visible
        .iter()
        .find(|p| p.kind == WidgetKind::MemoryActivity)
        .unwrap_or_else(|| panic!("memory stayed hidden: {:?}", cleared.visible));
    assert_eq!(back.rect.y as usize, band);
}

/// Content that grows under a resident widget must not make it vanish.
///
/// Startup repro: the Overview is placed for {usage, changes}, then History
/// adds the session row, so its body needs one more line than the slot it is
/// anchored to. Phase 1 used to keep the stale-height slot, the body no longer
/// fit, and the Overview rendered nothing for the rest of the session while
/// still holding the slot (so Phase 2 never re-homed it either).
#[test]
fn resident_overview_grows_in_place_when_its_content_grows() {
    let area = Rect::new(0, 0, 80, 30);
    let margins = margins_for(40, 30, false);
    let usage = UsageInfo {
        provider: UsageProvider::Anthropic,
        primary_limit_label: Some("5-hour".to_string()),
        secondary_limit_label: Some("Weekly".to_string()),
        available: true,
        ..Default::default()
    };
    let git = GitInfo {
        branch: "master".to_string(),
        modified: 1,
        dirty_files: vec![DirtyFile::new('M', "src/main.rs")],
        dirty_total: 1,
        ..Default::default()
    };
    let before = InfoWidgetData {
        usage_info: Some(usage),
        git_info: Some(git),
        ..Default::default()
    };
    let first = calculate_placements_anchored(area, &margins, &before, true, &[]);
    let overview = first
        .visible
        .iter()
        .find(|p| p.kind == WidgetKind::Overview)
        .expect("overview placed for usage + changes")
        .rect;

    let after = InfoWidgetData {
        session_name: Some("hare".to_string()),
        ..before.clone()
    };
    let second = calculate_placements_anchored(area, &margins, &after, true, &first.anchors);
    let grown = second
        .visible
        .iter()
        .find(|p| p.kind == WidgetKind::Overview)
        .expect("overview must stay placed after its content grows")
        .rect;
    let needed = crate::tui::info_widget::calculate_widget_height(
        WidgetKind::Overview,
        &after,
        grown.width,
        30,
    );
    assert!(
        grown.height >= needed,
        "slot must grow to fit the new body: {grown:?} needs {needed} (was {overview:?})"
    );
    assert_eq!(grown.x, overview.x, "resident must not jump sideways");
    assert_placements_sane("grown overview", area, &second.visible);
}

/// A resident whose slot is permanently covered by settled content re-homes
/// right away instead of staying hidden.
///
/// Startup repro: the `mcp:` header row arrives with History and lands under
/// the bottom of the Overview's slot. An idle client draws only a handful of
/// frames, so the frame-counted hide-in-place backstop never expired and the
/// Overview stayed invisible for the whole session.
#[test]
fn covered_resident_rehomes_immediately_when_content_is_settled() {
    let area = Rect::new(0, 0, 80, 30);
    let data = InfoWidgetData {
        background_info: Some(BackgroundInfo {
            running_count: 2,
            running_tasks: vec!["bash".into(), "task".into()],
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut margins = margins_for(40, 30, false);
    let first = calculate_placements_anchored(area, &margins, &data, true, &[]);
    let anchored = first.visible.first().expect("a widget placed").clone();

    // A settled wide row now covers the anchored slot's first row, with plenty
    // of free space elsewhere in the margin.
    margins.right_widths[anchored.rect.y as usize] = 10;

    let settled = calculate_placements_anchored(area, &margins, &data, true, &first.anchors);
    let rehomed = settled
        .visible
        .iter()
        .find(|p| p.kind == anchored.kind)
        .unwrap_or_else(|| {
            panic!(
                "settled cover must re-home {:?}, not hide it",
                anchored.kind
            )
        });
    let covered = anchored.rect.y;
    assert!(
        !(rehomed.rect.y..rehomed.rect.y + rehomed.rect.height).contains(&covered),
        "re-homed slot must clear the covered row: {rehomed:?}"
    );
    assert_placements_sane("re-homed", area, &settled.visible);

    // The fork's sticky residents dodge a covered row as a whole, even
    // during churn, when another slot can fit them without splitting.
    margins.content_churning = true;
    let dodging = calculate_placements_anchored(area, &margins, &data, true, &first.anchors);
    let moved = dodging
        .visible
        .iter()
        .find(|p| p.kind == anchored.kind)
        .expect("churning cover with a nearby pocket keeps the resident visible");
    assert!(
        !(moved.rect.y..moved.rect.y + moved.rect.height).contains(&covered),
        "resident must dodge the covered row: {moved:?}"
    );
    assert!(
        moved.rect.height >= anchored.rect.height,
        "resident must stay whole while dodging"
    );
    assert_placements_sane("churning dodge", area, &dodging.visible);

    // With no nearby pocket, churn still hides in place and retains the
    // anchor, so the resident returns when the obstruction passes.
    margins.right_widths.fill(10);
    let churning = calculate_placements_anchored(area, &margins, &data, true, &first.anchors);
    assert!(
        !churning.visible.iter().any(|p| p.kind == anchored.kind),
        "churning cover hides in place"
    );
    assert!(
        churning
            .anchors
            .iter()
            .any(|a| a.placement.kind == anchored.kind),
        "and keeps its anchor to return to"
    );
}
