use super::info_widget::model::overview_models_height;
use super::info_widget::{
    AuthMethod, InfoWidgetData, TodosSummary, compact_usage_rows, short_tier_label,
};
#[cfg(test)]
use ratatui::layout::Rect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InfoPageKind {
    CompactOnly,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct InfoPage {
    pub kind: InfoPageKind,
    /// Body rows the page renders at its section heights. Production code
    /// sizes pockets from `max_page_height`; tests pin this against the
    /// rendered line count.
    #[allow(dead_code)]
    pub height: u16,
}

pub(crate) struct PageLayout {
    pub pages: Vec<InfoPage>,
    pub max_page_height: u16,
    /// Page dots, drawn on the widget's bottom border (they take no row).
    pub show_dots: bool,
}

/// Which sections of the compact Overview page a placed rect can actually
/// show. The compact page renders sections in a fixed order (Project →
/// Models → Session spend → KV one-liner → Session identity → Todos counts →
/// Background → Service tier → Usage → Compaction → Memory list → Git
/// summary → Agent names → Todo list → Cloud) and `render_overview_framed`
/// truncates whatever the inner height cannot fit. A section that lands
/// entirely in the truncated tail is *not* shown by that Overview.
///
/// Commits carry no flag: the Overview renders no commit rows at all, so it
/// never covers the Commits dock and that dock keeps placing regardless of
/// this rect. The `model_info` and `changes` flags still say whether those
/// sections fit (tests pin the fold order), but placement no longer reads
/// them: the Runtime and Changes docks always place alongside the Overview,
/// which carries only their summary rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SectionVisibility {
    /// The Models section fits fully in the rect. Placement no longer reads
    /// this flag (the Runtime dock always places); tests pin the fold order.
    #[allow(dead_code)]
    pub model_info: bool,
    /// The Todos summary row fits fully in the rect.
    pub todos: bool,
    /// The Background summary row fits fully in the rect.
    pub background: bool,
    /// The Usage section fits fully in the rect.
    pub usage: bool,
    /// The Compaction row fits fully in the rect.
    pub compaction: bool,
    /// The git summary rows (dirty, unpushed, totals) fit fully in the rect.
    /// Placement no longer reads this flag (the Changes dock always places);
    /// tests pin the fold order.
    #[allow(dead_code)]
    pub changes: bool,
    /// The KV-cache one-liner fits fully in the rect.
    pub kv_cache: bool,
}

/// Sections that stand in for a standalone mergeable widget. The variant
/// order mirrors the `shown` array `section_visibility` fills.
#[derive(Clone, Copy)]
enum Flag {
    Models,
    Todos,
    Background,
    Usage,
    Compaction,
    Changes,
    KvCache,
}

/// Section heights of the compact Overview page in render order. One entry
/// per rendered section, each height mirroring its renderer; computing them
/// once per pass lets the layout reuse the numbers for both the visibility
/// fold and the height probes instead of re-walking every section per call.
#[derive(Clone, Copy)]
pub(crate) struct SectionHeights {
    /// Inner width the entries were computed at, so probes can tell a
    /// matching memo from a stale one.
    inner_width: u16,
    /// (height, section flag) pairs in the same order `render_sections`
    /// emits them. `front` walks the same truncating render, so a flag is
    /// set only when the section and everything before it fits the rect.
    /// The MCP entry rides unflagged: it is a summary row, not a section
    /// whose partial visibility must downgrade placement.
    entries: [(u16, Option<Flag>); 16],
}

/// Compute all section heights for one placement pass. The expensive parts
/// (models rows) are frame-constant given (data, width), so callers memoize
/// this per pass rather than per rect probe.
pub(crate) fn section_heights(data: &InfoWidgetData, inner_width: u16) -> SectionHeights {
    SectionHeights {
        inner_width,
        entries: [
            (compact_project_height(data), None),
            (
                overview_models_height(data, inner_width),
                Some(Flag::Models),
            ),
            (compact_session_usage_height(data), None),
            (compact_kv_one_line_height(data), Some(Flag::KvCache)),
            (compact_session_identity_height(data), None),
            (compact_todos_summary_height(data), Some(Flag::Todos)),
            (
                compact_background_summary_height(data),
                Some(Flag::Background),
            ),
            (compact_service_tier_height(data), None),
            (compact_mcp_height(data, inner_width as usize), None),
            (compact_usage_height(data), Some(Flag::Usage)),
            (compact_compaction_height(data), Some(Flag::Compaction)),
            (compact_memory_list_height(data), None),
            (compact_git_summary_height(data), Some(Flag::Changes)),
            (compact_agent_names_height(data), None),
            (compact_todo_list_height(data), None),
            (u16::from(data.cloud_info.is_some()), None),
        ],
    }
}

impl SectionHeights {
    /// Inner width the heights were computed for; a caller threading these
    /// through per-pass height probes must recompute when the probe width
    /// differs (wrapped model rows make heights width-dependent).
    pub(crate) fn width(&self) -> u16 {
        self.inner_width
    }

    pub(crate) fn total(&self) -> u16 {
        self.entries.iter().fold(0u16, |acc, &(h, _)| acc + h)
    }

    pub(crate) fn visibility(&self, inner_height: u16) -> SectionVisibility {
        let mut shown = [false; 7];
        let mut front = 0u16;
        for &(height, flag) in &self.entries {
            if let Some(flag) = flag {
                shown[flag as usize] = height > 0
                    && front
                        .checked_add(height)
                        .is_some_and(|end| end <= inner_height);
            }
            front = front.saturating_add(height);
        }
        let [
            models,
            todos,
            background,
            usage,
            compaction,
            changes,
            kv_cache,
        ] = shown;
        SectionVisibility {
            model_info: models,
            todos,
            background,
            usage,
            compaction,
            changes,
            kv_cache,
        }
    }
}

/// Which sections a placed Overview rect (outer rect, borders included) can
/// show. Sections that would only be partially visible count as not shown:
/// the render truncates at inner height, and a half-drawn section row is
/// worse than the standalone fallback that shows the content in full.
// Tests pin the visibility fold through this entry point; production code
// threads the pass-wide `SectionHeights` memo instead.
#[cfg(test)]
pub(crate) fn section_visibility(data: &InfoWidgetData, rect: Rect) -> SectionVisibility {
    section_heights(data, rect.width.saturating_sub(2)).visibility(rect.height.saturating_sub(2))
}

pub(crate) fn compute_page_layout(
    data: &InfoWidgetData,
    inner_width: usize,
    inner_height: u16,
) -> PageLayout {
    let compact_height = compact_overview_height(data, inner_width as u16);
    if compact_height == 0 || compact_height > inner_height {
        return PageLayout {
            pages: Vec::new(),
            max_page_height: 0,
            show_dots: false,
        };
    }
    PageLayout {
        pages: vec![InfoPage {
            kind: InfoPageKind::CompactOnly,
            height: compact_height,
        }],
        max_page_height: compact_height,
        show_dots: false,
    }
}

/// Overview rows used by the Todos summary section, mirroring
/// [`render_todos_summary_row`].
pub(super) fn compact_todos_summary_height(data: &InfoWidgetData) -> u16 {
    u16::from(
        data.todos_summary
            .as_ref()
            .is_some_and(TodosSummary::should_render),
    )
}

/// Overview rows used by the Background summary row, mirroring
/// [`render_background_summary_row`]: one row whenever any task content
/// exists, the dock keeps the per-task detail.
pub(super) fn compact_background_summary_height(data: &InfoWidgetData) -> u16 {
    u16::from(
        data.background_info
            .as_ref()
            .is_some_and(|info| info.has_content()),
    )
}

/// Only a genuine pending first snapshot reserves space. An absent snapshot
/// after initialization is not evidence that this account supports quota data.
pub(super) fn startup_usage_pending(data: &InfoWidgetData) -> bool {
    data.startup_usage_pending
        && matches!(data.auth_method, AuthMethod::OpenAIOAuth)
        && !data
            .usage_info
            .as_ref()
            .is_some_and(|info| info.available || info.limit_reached)
}

pub(super) fn render_overview_usage(
    data: &InfoWidgetData,
    width: u16,
) -> Vec<ratatui::text::Line<'static>> {
    if startup_usage_pending(data) {
        return super::info_widget::startup_usage_lines(width);
    }
    let mut rows = data
        .usage_info
        .as_ref()
        .filter(|info| info.available || info.limit_reached)
        .map(|info| {
            compact_usage_rows(
                info,
                width,
                data.usage_display_used,
                data.avg_tokens_per_second,
            )
        })
        .unwrap_or_default();
    // Hosted models can change billing mid-turn. Token counts alone don't
    // explain why the subscription windows just disappeared.
    if data.provider_name.as_deref() == Some("serverless")
        && matches!(
            data.auth_method,
            AuthMethod::OpenAIApiKey | AuthMethod::AnthropicApiKey
        )
        && let Some(row) = rows.first_mut()
    {
        row.spans.insert(0, ratatui::text::Span::raw("API key · "));
        *row = jcode_tui_render::truncate_line_with_ellipsis_to_width(row, usize::from(width));
    }
    rows
}

/// True when the usage section's rows already carry the session spend facts
/// (cost + tokens in/out): the cost-based compact row renders them, so the
/// separate spend row must not render and duplicate them.
pub(super) fn usage_carries_session_spend(data: &InfoWidgetData) -> bool {
    data.usage_info.as_ref().is_some_and(|info| {
        matches!(info.provider, super::info_widget::UsageProvider::CostBased)
            && info.available
            && !info.limit_reached
    })
}

fn compact_usage_height(data: &InfoWidgetData) -> u16 {
    if startup_usage_pending(data) {
        return 2;
    }
    let Some(info) = data.usage_info.as_ref() else {
        return 0;
    };
    if info.limit_reached {
        // Banner plus the optional reset and account rows.
        return 1
            + u16::from(info.five_hour_resets_at.is_some() || info.seven_day_resets_at.is_some())
            + u16::from(
                info.account_hint
                    .as_ref()
                    .is_some_and(|hint| !hint.is_empty()),
            );
    }
    if !info.available {
        return 0;
    }
    if matches!(info.provider, super::info_widget::UsageProvider::CostBased) {
        return 1;
    }
    if matches!(info.provider, super::info_widget::UsageProvider::Copilot) {
        return 1;
    }
    // Mirror render_usage_compact without formatting bars during measurement.
    u16::from(!info.provider.label().is_empty())
        + u16::from(info.primary_limit_label.is_some())
        + u16::from(info.secondary_limit_label.is_some())
        + u16::from(info.spark.is_some())
}

/// Overview rows used by the Compaction section, mirroring [`render_sections`].
fn compact_compaction_height(data: &InfoWidgetData) -> u16 {
    u16::from(data.compaction_info.is_some())
}

/// Overview rows used by the Project row, mirroring [`render_project_row`].
pub(super) fn compact_project_height(data: &InfoWidgetData) -> u16 {
    u16::from(
        data.working_dir
            .as_deref()
            .map(|dir| std::path::Path::new(dir).file_name().is_some())
            .unwrap_or(false)
            && data
                .git_info
                .as_ref()
                .is_some_and(|git| !git.branch.trim().is_empty()),
    )
}

/// Overview rows used by the session spend row, mirroring
/// [`render_session_usage_row`]. Zero and non-finite costs render nothing,
/// so they reserve nothing. When the cost-based usage row already carries
/// the spend facts, this row does not render at all.
pub(super) fn compact_session_usage_height(data: &InfoWidgetData) -> u16 {
    u16::from(
        !usage_carries_session_spend(data)
            && (data
                .session_cost
                .is_some_and(|cost| cost.is_finite() && cost > 0.0)
                || data.session_input_tokens.is_some()
                || data.session_output_tokens.is_some()
                || data
                    .avg_tokens_per_second
                    .is_some_and(|tps| tps.is_finite() && tps > 0.0)),
    )
}

/// Overview rows used by the KV-cache one-liner, mirroring
/// [`render_kv_cache_one_line`]. Drops the row when no ratio and no session
/// totals exist.
pub(super) fn compact_kv_one_line_height(data: &InfoWidgetData) -> u16 {
    let Some(cache) = data.cache_hit_info.as_ref() else {
        return 0;
    };
    u16::from(
        cache.hit_ratio().is_some()
            || cache.last_ratio().is_some()
            || cache.read_tokens > 0
            || cache.creation_tokens > 0,
    )
}

/// Overview rows used by the session identity row, mirroring
/// [`render_session_identity_row`], including its "Loading…" reservation
/// while the startup runtime snapshot is pending.
pub(super) fn compact_session_identity_height(data: &InfoWidgetData) -> u16 {
    u16::from(
        data.session_name
            .as_deref()
            .is_some_and(|name| !name.trim().is_empty())
            || data.session_count.is_some_and(|count| count > 1)
            || data.startup_runtime_pending,
    )
}

/// Overview rows used by the service tier row, mirroring
/// [`render_service_tier_row`]: a real, distinct tier label (never
/// "default"/"off"), or the "Loading…" reservation while the startup
/// runtime snapshot is pending.
pub(super) fn compact_service_tier_height(data: &InfoWidgetData) -> u16 {
    u16::from(
        data.service_tier
            .as_deref()
            .and_then(short_tier_label)
            .is_some()
            || data.startup_runtime_pending,
    )
}

/// Overview rows used by the memory counts row, mirroring
/// [`render_memory_list`]: one row whenever any scope is in active use.
pub(super) fn compact_memory_list_height(data: &InfoWidgetData) -> u16 {
    u16::from(!data.memory_items.is_empty())
}

/// Overview rows used by the git summary rows, mirroring
/// [`render_git_summary_rows`]. Dual-repo (SSH attachment) keeps its richer
/// standalone widget and renders no summary here.
pub(super) fn compact_git_summary_height(data: &InfoWidgetData) -> u16 {
    if data.dual_git_info.is_some() {
        return 0;
    }
    let Some(git) = data.git_info.as_ref() else {
        return 0;
    };
    let unpushed = git
        .recent_commits
        .iter()
        .filter(|commit| commit.unpushed)
        .count();
    u16::from(unpushed > 0 || git.ahead > 0)
        + u16::from(git.dirty_total > 0)
        + u16::from(git.total_commits.is_some_and(|total| total > 0))
}

fn compact_mcp_height(data: &InfoWidgetData, inner_width: usize) -> u16 {
    if data.mcp_servers.is_empty() {
        return 0;
    }
    u16::try_from(
        super::info_widget::render_mcp_servers_line(&data.mcp_servers, inner_width as u16).len(),
    )
    .unwrap_or(u16::MAX)
}

/// Overview rows used by the agent-name list, mirroring
/// [`render_swarm_agent_names`].
pub(super) fn compact_agent_names_height(data: &InfoWidgetData) -> u16 {
    let len = data.swarm_agent_names.len();
    if len > 0 {
        len.min(6) as u16 + u16::from(len > 6)
    } else {
        0
    }
}

/// Overview rows used by the closing todo list, mirroring [`render_todo_list`].
pub(super) fn compact_todo_list_height(data: &InfoWidgetData) -> u16 {
    let len = data.todos_items.len();
    if len > 0 {
        len.min(6) as u16 + u16::from(len > 6)
    } else {
        0
    }
}

/// Overview height. Mirrors [`render_sections`] row-for-row in the fixed
/// section order: project row, models, session spend, KV one-liner, session
/// identity, todos counts, background summary, service tier, usage,
/// compaction, memory list, git summary, agent names, todo list, cloud.
/// Width-aware because wrapped model rows occupy continuation lines.
pub(super) fn compact_overview_height(data: &InfoWidgetData, width: u16) -> u16 {
    section_heights(data, width).total()
}

#[cfg(test)]
mod tests {
    use super::{InfoPageKind, compute_page_layout};
    use crate::tui::info_widget::MemoryScope;
    use crate::tui::info_widget::{BackgroundInfo, InfoWidgetData, MemoryInfo, MemoryRow};
    use std::collections::HashMap;

    #[test]
    fn mcp_section_height_mirrors_the_one_line_renderer() {
        let data = InfoWidgetData {
            model: Some("gpt-test".to_string()),
            mcp_servers: vec![("filesystem".to_string(), 5), ("github".to_string(), 2)],
            ..Default::default()
        };
        // Wide widget: the model occupies one row and the joined MCP line fits.
        let wide = compute_page_layout(&data, 60, 10);
        assert_eq!(wide.max_page_height, 2, "model(1) + mcp(1) = 2");
        // Narrow widget: the model stays on one row and MCP falls back to a
        // header plus one row per server.
        let narrow = compute_page_layout(&data, 20, 10);
        assert_eq!(narrow.max_page_height, 4, "model(1) + mcp(3) = 4");
    }

    #[test]
    fn compute_page_layout_falls_back_to_compact_page() {
        let data = InfoWidgetData {
            upstream_provider: Some("upstream".into()),
            queue_mode: Some(true),
            ..Default::default()
        };

        let layout = compute_page_layout(&data, 40, 8);

        assert_eq!(layout.pages.len(), 1);
        assert_eq!(layout.pages[0].kind, InfoPageKind::CompactOnly);
        assert!(!layout.show_dots);
    }

    #[test]
    fn copilot_usage_counts_toward_compact_overview_height() {
        // The height mirror must agree so the layout reserves exactly the
        // rows the render draws and a Copilot overview fits its anchor.
        use crate::tui::info_widget::{UsageInfo, UsageProvider};
        use ratatui::layout::Rect;

        let data = InfoWidgetData {
            usage_info: Some(UsageInfo {
                provider: UsageProvider::Copilot,
                input_tokens: 12_000,
                output_tokens: 3_400,
                available: true,
                ..Default::default()
            }),
            ..Default::default()
        };

        let layout = compute_page_layout(&data, 40, 8);
        assert_eq!(layout.pages.len(), 1);
        assert_eq!(layout.pages[0].kind, InfoPageKind::CompactOnly);
        assert_eq!(layout.pages[0].height, 1, "usage row only");

        // A placed overview rect of exactly that height shows the section.
        let vis = super::section_visibility(&data, Rect::new(0, 0, 40, 3));
        assert!(vis.usage, "border rows excluded, one body row fits");
    }

    #[test]
    fn compute_page_layout_offers_no_memory_page() {
        // Memory lives in the dedicated MemoryActivity widget plus the
        // Overview's preview list, not a `memory_info` page. Every production
        // caller strips `memory_info` before layout, so memory-only data
        // must offer no Overview page at all.
        let data = InfoWidgetData {
            memory_info: Some(MemoryInfo {
                total_count: 3,
                project_count: 2,
                global_count: 1,
                by_category: HashMap::from([("fact".to_string(), 3usize)]),
                sidecar_model: Some("openai · gpt-5.3-codex-spark".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let layout = compute_page_layout(&data, 40, 8);

        assert!(layout.pages.is_empty(), "memory-only data offers no page");
        assert!(!layout.show_dots);
        assert_eq!(layout.max_page_height, 0);

        // The counts row is the Overview's only memory surface, and it
        // comes from `memory_items`, not `memory_info`.
        let data = InfoWidgetData {
            memory_items: vec![MemoryRow {
                preview: "2".to_string(),
                scope: MemoryScope::Project,
            }],
            ..Default::default()
        };
        let layout = compute_page_layout(&data, 40, 8);
        assert_eq!(layout.pages.len(), 1);
        assert_eq!(layout.pages[0].kind, InfoPageKind::CompactOnly);
        assert_eq!(layout.pages[0].height, 1, "one counts row");
    }

    #[test]
    fn startup_reservations_and_empty_values_keep_height_honest() {
        // The identity and tier "Loading…" rows reserve layout space while
        // the first remote snapshot is pending, so it lands in place.
        let mut data = InfoWidgetData {
            startup_runtime_pending: true,
            ..Default::default()
        };
        assert_eq!(super::compact_overview_height(&data, 40), 2);

        // Zero spend facts render nothing, so they reserve nothing.
        data.session_cost = Some(0.0);
        data.avg_tokens_per_second = Some(0.0);
        assert_eq!(super::compact_session_usage_height(&data), 0);
        assert_eq!(super::compact_overview_height(&data, 40), 2);

        // Any background task content is exactly one summary row.
        data.background_info = Some(BackgroundInfo {
            running_count: 4,
            ..Default::default()
        });
        assert_eq!(super::compact_background_summary_height(&data), 1);
        assert_eq!(super::compact_overview_height(&data, 40), 3);

        // Clearing pending drops both reservations; nothing lingers.
        data.startup_runtime_pending = false;
        assert_eq!(super::compact_overview_height(&data, 40), 1);
    }
}
