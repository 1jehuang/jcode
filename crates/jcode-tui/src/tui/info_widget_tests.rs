use super::memory_render::render_memory_compact;
use super::usage_render::render_usage_compact;
use super::{
    BackgroundInfo, CacheHitInfo, CacheMissAttribution, GraphEdge, GraphNode, InfoWidgetData,
    Margins, MemoryActivity, MemoryEvent, MemoryEventKind, MemoryInfo, MemoryState, PipelineState,
    StepStatus, SwarmInfo, TodoRow, UsageInfo, UsageProvider, WidgetKind, calculate_placements,
    calculate_widget_height, effective_prompt_tokens, occasional_status_tip,
    render_kv_cache_widget, render_memory_widget, render_model_widget, render_todo_list,
    render_usage_widget,
};
use crate::protocol::SwarmMemberStatus;
use jcode_tui_style::color::rgb;
use ratatui::layout::Rect;
use std::time::{Duration, Instant};

#[path = "info_widget_runtime_tests.rs"]
mod runtime_tests;

fn lines_text_concat(lines: &[ratatui::text::Line<'_>]) -> String {
    lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn widget_selection_has_no_plan_or_todo_variants() {
    let names: Vec<_> = WidgetKind::all_by_priority()
        .iter()
        .map(|kind| kind.as_str())
        .collect();
    assert!(
        !names
            .iter()
            .any(|name| name.contains("todo") || name.contains("plan"))
    );
    for retained in ["overview", "memory", "swarm", "background", "usage", "git"] {
        assert!(
            names.contains(&retained),
            "missing non-plan widget {retained}"
        );
    }
}

#[test]
fn effective_prompt_tokens_handles_split_and_subset_accounting() {
    // Anthropic-style split accounting: `input` is only the uncached remainder,
    // so cache_read pushed beyond input means the true prompt is the sum.
    assert_eq!(
        effective_prompt_tokens("anthropic", 2449, 19499, 684),
        22632
    );
    // OpenAI-style subset accounting: cached tokens are inside `input`.
    assert_eq!(effective_prompt_tokens("openai", 10000, 6000, 0), 10000);
    // No cache telemetry at all behaves like a plain input count.
    assert_eq!(effective_prompt_tokens("openai", 5000, 0, 0), 5000);
}

#[test]
fn cache_hit_ratio_uses_effective_prompt_for_split_providers() {
    // Mirrors a real Anthropic log line where read >> input and the old code
    // clamped the ratio to 100%.
    let cache = CacheHitInfo {
        reported_input_tokens: 2449,
        prompt_tokens: Some(22632),
        read_tokens: 19499,
        creation_tokens: 684,
        ..Default::default()
    };
    // 19499 / (2449 + 19499 + 684) = 0.8616...
    let ratio = cache.hit_ratio().expect("ratio");
    assert!((ratio - 0.8616).abs() < 0.01, "ratio was {ratio}");
}

#[test]
fn occasional_status_tip_only_shows_during_part_of_cycle() {
    assert!(occasional_status_tip(60, 5).is_none());
    assert!(occasional_status_tip(60, 27).is_none());
    assert!(occasional_status_tip(60, 28).is_some());
    assert!(occasional_status_tip(60, 39).is_some());
    assert!(occasional_status_tip(60, 40).is_none());
    assert!(occasional_status_tip(60, 89).is_none());
}

#[path = "info_widget_cache_overview_tests.rs"]
mod cache_overview;

#[test]
fn kv_cache_without_reuse_baseline_shows_observed_hit_rate() {
    let cache = CacheHitInfo {
        prompt_tokens: Some(100_000),
        read_tokens: 4_000,
        last_prompt_tokens: Some(100_000),
        last_read_tokens: Some(4_000),
        ..Default::default()
    };
    let data = InfoWidgetData {
        cache_hit_info: Some(cache.clone()),
        ..Default::default()
    };
    let framed = render_kv_cache_widget(&data, Rect::new(0, 0, 50, 5));
    let text = lines_text_concat(&framed.all_lines());
    assert!(text.contains("4% hit"), "{text}");
    assert!(!text.contains("priming"), "{text}");
    let compact = lines_text_concat(&[super::cache_render::render_kv_cache_summary_line(&cache)]);
    assert!(compact.contains("hit 4%"), "{compact}");
    assert!(compact.contains("last 4%"), "{compact}");
    assert!(!compact.contains("priming"), "{compact}");
}

#[test]
fn openai_limit_reached_overrides_nonexhausted_usage_windows() {
    let usage = UsageInfo {
        provider: UsageProvider::OpenAI,
        primary_limit_label: Some("5-hour".to_string()),
        five_hour: 0.18,
        secondary_limit_label: Some("Weekly".to_string()),
        seven_day: 0.03,
        available: true,
        limit_reached: true,
        ..Default::default()
    };
    assert_usage_limit_warning(usage);
}

#[test]
fn openai_limit_reached_without_snapshot_or_windows_is_visible() {
    let usage = UsageInfo {
        provider: UsageProvider::OpenAI,
        limit_reached: true,
        ..Default::default()
    };
    assert!(!usage.available);
    assert_usage_limit_warning(usage);
}

#[test]
fn usage_limit_reached_defaults_to_false() {
    assert!(!UsageInfo::default().limit_reached);
}

fn assert_usage_limit_warning(usage: UsageInfo) {
    assert_eq!(usage.max_usage_pct(), 100);
    let data = InfoWidgetData {
        usage_info: Some(usage.clone()),
        ..Default::default()
    };
    assert!(data.has_data_for(WidgetKind::UsageLimits));
    for display_used in [false, true] {
        let data = InfoWidgetData {
            usage_display_used: display_used,
            ..data.clone()
        };
        let expanded = render_usage_widget(&data, Rect::new(0, 0, 40, 4));
        let compact = render_usage_compact(&usage, 40, display_used, None);
        let overview = super::render_sections(&data, Rect::new(0, 0, 40, 10), super::now_secs());
        for text in [
            lines_text(&expanded.all_lines()),
            lines_text(&compact),
            lines_text(&overview),
        ] {
            assert!(text.contains("Usage limit reached"), "{text}");
            assert!(!text.contains('%'), "{text}");
            assert!(!text.contains('▰') && !text.contains('▱'), "{text}");
            assert!(!text.contains("Usage unavailable"), "{text}");
        }
    }
}

#[test]
fn cost_based_usage_widgets_show_price_and_tokens() {
    let usage = UsageInfo {
        provider: UsageProvider::CostBased,
        total_cost: 0.01234,
        input_tokens: 12_345,
        output_tokens: 678,
        available: true,
        ..Default::default()
    };
    let data = InfoWidgetData {
        usage_info: Some(usage.clone()),
        ..Default::default()
    };

    assert!(data.has_data_for(WidgetKind::UsageLimits));

    let expanded_text = lines_text(&render_usage_widget(&data, Rect::new(0, 0, 40, 4)).all_lines());
    assert!(expanded_text.contains("$0.0123"));
    assert!(expanded_text.contains("12.3K in + 678 out"));

    let compact_text = lines_text(&render_usage_compact(&usage, 40, false, None));
    assert!(compact_text.contains("$0.0123"));
    assert!(compact_text.contains("12.3K in + 678 out"));
}

fn node(kind: &str, label: &str, degree: usize) -> GraphNode {
    GraphNode {
        id: format!("{}:{}", kind, label.replace(' ', "_")),
        label: label.to_string(),
        kind: kind.to_string(),
        is_memory: kind != "tag" && kind != "cluster",
        is_active: true,
        confidence: 0.9,
        degree,
    }
}

fn edge(source: usize, target: usize, kind: &str) -> GraphEdge {
    GraphEdge {
        source,
        target,
        kind: kind.to_string(),
    }
}

fn lines_text(lines: &[ratatui::text::Line<'_>]) -> String {
    lines
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.as_ref())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn memory_widget_hides_sidecar_model_when_idle() {
    let info = MemoryInfo {
        total_count: 3,
        project_count: 2,
        global_count: 1,
        sidecar_available: true,
        sidecar_model: Some("openai · gpt-5.3-codex-spark".to_string()),
        ..Default::default()
    };
    let data = InfoWidgetData {
        memory_info: Some(info),
        ..Default::default()
    };

    let text = render_memory_widget(&data, Rect::new(0, 0, 40, 5))
        .all_lines()
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.as_ref())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();

    assert!(text.contains("3 memories"));
    assert!(!text.contains("model:"));
    assert!(!text.contains("gpt-5.3"));
    assert!(text.contains("3 memories"));
}

#[test]
fn memory_widget_renders_current_cycle_activity() {
    let now = Instant::now();
    let mut pipeline = PipelineState::new();
    pipeline.search = StepStatus::Done;
    pipeline.verify = StepStatus::Running;
    pipeline.verify_progress = Some((1, 3));

    let data = InfoWidgetData {
        memory_info: Some(MemoryInfo {
            total_count: 7,
            project_count: 4,
            global_count: 3,
            sidecar_model: Some("openai · gpt-5.3-codex-spark".to_string()),
            activity: Some(MemoryActivity {
                state: MemoryState::SidecarChecking { count: 3 },
                state_since: now - Duration::from_secs(12),
                pipeline: Some(pipeline),
                recent_events: vec![
                    MemoryEvent {
                        kind: MemoryEventKind::MemoryInjected {
                            count: 2,
                            prompt_chars: 318,
                            age_ms: 44,
                            preview: "prefers terse answers".to_string(),
                            items: Vec::new(),
                        },
                        timestamp: now - Duration::from_secs(11),
                        detail: None,
                    },
                    MemoryEvent {
                        kind: MemoryEventKind::EmbeddingComplete {
                            latency_ms: 71,
                            hits: 9,
                        },
                        timestamp: now - Duration::from_secs(12),
                        detail: None,
                    },
                ],
            }),
            graph_nodes: vec![node("fact", "release build", 2), node("tag", "rust", 1)],
            graph_edges: vec![edge(0, 1, "has_tag")],
            ..Default::default()
        }),
        ..Default::default()
    };

    let text = render_memory_widget(&data, Rect::new(0, 0, 40, 8))
        .all_lines()
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.as_ref())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();

    assert!(text.contains("7 memories"));
    assert!(text.contains("load memories"));
    assert!(text.contains("jev relevance"));
    assert!(text.contains("1/3"));
    assert!(text.contains("inject context"));
    assert!(text.contains("update memory"));
    assert!(text.contains("now:"));
    assert!(text.contains("jev relevance: 3"));
    assert!(!text.contains("model:"));
    assert!(!text.contains("gpt-5.3"));
    assert!(!text.contains("4 project"));
    assert!(!text.contains("3 global"));
}

#[test]
fn memory_widget_marks_completed_pipeline_even_when_state_is_idle() {
    let now = Instant::now();
    let mut pipeline = PipelineState::new();
    pipeline.search = StepStatus::Done;
    pipeline.verify = StepStatus::Done;
    pipeline.inject = StepStatus::Done;
    pipeline.maintain = StepStatus::Done;

    let data = InfoWidgetData {
        memory_info: Some(MemoryInfo {
            sidecar_model: Some("openai · gpt-5.3-codex-spark".to_string()),
            activity: Some(MemoryActivity {
                state: MemoryState::Idle,
                state_since: now - Duration::from_secs(4),
                pipeline: Some(pipeline),
                recent_events: vec![MemoryEvent {
                    kind: MemoryEventKind::MemoryInjected {
                        count: 1,
                        prompt_chars: 42,
                        age_ms: 12,
                        preview: "prefers terse answers".to_string(),
                        items: Vec::new(),
                    },
                    timestamp: now - Duration::from_secs(3),
                    detail: None,
                }],
            }),
            ..Default::default()
        }),
        ..Default::default()
    };

    let text = render_memory_widget(&data, Rect::new(0, 0, 40, 4))
        .all_lines()
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.as_ref())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();

    assert!(text.contains("done"));
    assert!(text.contains("last:"));
}

#[test]
fn memory_widget_does_not_stay_done_after_idle_settles() {
    let now = Instant::now();
    let mut pipeline = PipelineState::new();
    pipeline.search = StepStatus::Done;
    pipeline.verify = StepStatus::Done;
    pipeline.inject = StepStatus::Done;
    pipeline.maintain = StepStatus::Done;

    let data = InfoWidgetData {
        memory_info: Some(MemoryInfo {
            total_count: 128,
            activity: Some(MemoryActivity {
                state: MemoryState::Idle,
                state_since: now - Duration::from_secs(12),
                pipeline: Some(pipeline),
                recent_events: vec![MemoryEvent {
                    kind: MemoryEventKind::MemoryInjected {
                        count: 1,
                        prompt_chars: 42,
                        age_ms: 12,
                        preview: "prefers terse answers".to_string(),
                        items: Vec::new(),
                    },
                    timestamp: now - Duration::from_secs(11),
                    detail: None,
                }],
            }),
            ..Default::default()
        }),
        ..Default::default()
    };

    let text = render_memory_widget(&data, Rect::new(0, 0, 50, 6))
        .all_lines()
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.as_ref())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();

    assert!(text.contains("128 memories"), "{text}");
    assert!(!text.contains("done"), "{text}");
    assert!(!text.contains("idle"), "{text}");
    assert!(!text.contains("trace:"), "{text}");
}

#[test]
fn memory_widget_never_renders_uppercase_state_badges() {
    let data = InfoWidgetData {
        memory_info: Some(MemoryInfo {
            total_count: 128,
            activity: Some(MemoryActivity {
                state: MemoryState::SidecarChecking { count: 3 },
                state_since: Instant::now(),
                pipeline: None,
                recent_events: Vec::new(),
            }),
            ..Default::default()
        }),
        ..Default::default()
    };

    let text = render_memory_widget(&data, Rect::new(0, 0, 40, 8))
        .all_lines()
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.as_ref())
        .collect::<String>();

    assert!(text.contains("128 memories"), "{text}");
    for badge in [
        "IDLE", "SEARCH", "JEV", "READY", "INJECT", "SAVE", "UPDATE", "TOOL", "DONE", "FAILED",
        "DISABLED",
    ] {
        assert!(!text.contains(badge), "unexpected badge {badge}: {text}");
    }
}

#[test]
fn memory_widget_uses_distinct_trace_label_when_idle() {
    let now = Instant::now();
    let mut pipeline = PipelineState::new();
    pipeline.search = StepStatus::Done;
    pipeline.verify = StepStatus::Done;
    pipeline.inject = StepStatus::Done;
    pipeline.maintain = StepStatus::Done;

    let data = InfoWidgetData {
        memory_info: Some(MemoryInfo {
            sidecar_model: Some("openai · gpt-5.3-codex-spark".to_string()),
            activity: Some(MemoryActivity {
                state: MemoryState::Idle,
                state_since: now - Duration::from_secs(4),
                pipeline: Some(pipeline),
                recent_events: vec![MemoryEvent {
                    kind: MemoryEventKind::MemoryInjected {
                        count: 1,
                        prompt_chars: 42,
                        age_ms: 12,
                        preview: "prefers terse answers".to_string(),
                        items: Vec::new(),
                    },
                    timestamp: now - Duration::from_secs(3),
                    detail: None,
                }],
            }),
            ..Default::default()
        }),
        ..Default::default()
    };

    let text = render_memory_widget(&data, Rect::new(0, 0, 60, 8))
        .all_lines()
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.as_ref())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();

    assert_eq!(text.matches("last:").count(), 1, "{text}");
    assert!(text.contains("trace:"), "{text}");
}

#[test]
fn memory_compact_does_not_show_model() {
    let lines = render_memory_compact(
        &MemoryInfo {
            sidecar_model: Some("openai · gpt-5.3-codex-spark".to_string()),
            ..Default::default()
        },
        30,
    );

    let text = lines
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.as_ref())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();

    assert!(!text.contains("gpt-5.3"), "{text}");
    assert!(!text.contains("codex-spark"), "{text}");
}

#[test]
fn memory_compact_shows_memory_count_before_status() {
    let lines = render_memory_compact(
        &MemoryInfo {
            total_count: 128,
            activity: Some(MemoryActivity {
                state: MemoryState::Idle,
                state_since: Instant::now() - Duration::from_secs(8),
                pipeline: None,
                recent_events: Vec::new(),
            }),
            ..Default::default()
        },
        30,
    );

    let text = lines
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.as_ref())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();

    assert!(text.contains("128 memories"), "{text}");
    assert!(!text.contains("idle"), "{text}");
    assert!(!text.contains(" · "), "{text}");
    assert!(!text.contains("memory ·"), "{text}");
}

#[test]
fn memory_widget_is_hidden_when_disabled() {
    let data = InfoWidgetData {
        memory_info: Some(MemoryInfo {
            total_count: 12,
            project_count: 8,
            global_count: 4,
            disabled: true,
            ..Default::default()
        }),
        ..Default::default()
    };

    assert!(render_memory_widget(&data, Rect::new(0, 0, 40, 5)).is_empty());
    assert!(render_memory_compact(data.memory_info.as_ref().unwrap(), 40).is_empty());
    assert!(!data.has_data_for(WidgetKind::MemoryActivity));
}

#[test]
fn memory_widget_shows_option_a_steps_without_pipeline_object() {
    let data = InfoWidgetData {
        memory_info: Some(MemoryInfo {
            sidecar_model: Some("openai · gpt-5.3-codex-spark".to_string()),
            activity: Some(MemoryActivity {
                state: MemoryState::SidecarChecking { count: 3 },
                state_since: Instant::now(),
                pipeline: None,
                recent_events: Vec::new(),
            }),
            ..Default::default()
        }),
        ..Default::default()
    };

    let text = render_memory_widget(&data, Rect::new(0, 0, 40, 8))
        .all_lines()
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.as_ref())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();

    assert!(text.contains("load memories"), "{text}");
    assert!(text.contains("jev relevance"), "{text}");
    assert!(text.contains("inject context"), "{text}");
    assert!(text.contains("update memory"), "{text}");
    assert!(text.contains("jev relevance: 3"), "{text}");
}

#[test]
fn memory_activity_priority_is_elevated_while_processing() {
    let mut idle_data = InfoWidgetData {
        memory_info: Some(MemoryInfo {
            total_count: 2,
            activity: Some(MemoryActivity {
                state: MemoryState::Idle,
                state_since: Instant::now(),
                pipeline: None,
                recent_events: Vec::new(),
            }),
            ..Default::default()
        }),
        ..Default::default()
    };

    assert_eq!(
        idle_data.effective_priority(WidgetKind::MemoryActivity),
        WidgetKind::MemoryActivity.priority()
    );

    idle_data.memory_info.as_mut().unwrap().activity = Some(MemoryActivity {
        state: MemoryState::Embedding,
        state_since: Instant::now(),
        pipeline: None,
        recent_events: Vec::new(),
    });

    assert_eq!(idle_data.effective_priority(WidgetKind::MemoryActivity), 0);
}

#[test]
fn contextual_subgraph_prefers_memory_hub() {
    let mut nodes = vec![
        node("fact", "core build flow", 6),
        node("preference", "use cargo test", 4),
        node("tag", "rust", 5),
        node("tag", "testing", 3),
        node("fact", "docs in readme", 1),
    ];
    nodes[0].is_active = true;
    nodes[0].confidence = 0.95;

    let info = MemoryInfo {
        total_count: 5,
        graph_nodes: nodes,
        graph_edges: vec![
            edge(0, 1, "relates_to"),
            edge(0, 2, "has_tag"),
            edge(1, 3, "has_tag"),
            edge(4, 2, "has_tag"),
        ],
        ..Default::default()
    };

    let subgraph = super::select_contextual_subgraph(&info, 3, 6).expect("subgraph");
    assert_eq!(subgraph.nodes.len(), 3);
    assert!(
        subgraph
            .nodes
            .iter()
            .any(|n| n.label.contains("core build flow"))
    );
}

#[test]
fn overview_requires_multiple_sections() {
    // Only a "join" of multiple detail sections places the overview. The
    // fork's Runtime panel owns the selected model + effort row (🏠), so
    // model data counts as a section; queue mode adds the second one here.
    // Since the queue-mode runtime row landed, `queue_mode: Some(true)` also
    // makes `runtime_has_data` true on its own, so it can no longer stand in
    // for a lone section; `session_name` renders a runtime row only.
    let identity_only = InfoWidgetData {
        model: Some("gpt-test".to_string()),
        session_name: Some("sauropod".to_string()),
        connection_type: Some("websocket".to_string()),
        queue_mode: Some(true),
        ..Default::default()
    };
    assert!(identity_only.has_data_for(WidgetKind::Overview));

    // A lone section still does not place the overview.
    let one_section = InfoWidgetData {
        tokens_per_second: Some(42.0),
        ..Default::default()
    };
    assert!(!one_section.has_data_for(WidgetKind::Overview));

    let two_sections = InfoWidgetData {
        tokens_per_second: Some(42.0),
        queue_mode: Some(true),
        ..Default::default()
    };
    assert!(two_sections.has_data_for(WidgetKind::Overview));

    // A disabled memory feature is not an overview section: `disabled` means
    // no recall/extraction activity, so there is no detail to join.
    let disabled_memory = InfoWidgetData {
        memory_info: Some(MemoryInfo {
            disabled: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(!disabled_memory.has_data_for(WidgetKind::Overview));
    assert!(!disabled_memory.has_data_for(WidgetKind::MemoryActivity));

    // End-to-end through the real public render path: place the overview
    // dock with calculate_placements and render_all into a TestBackend,
    // then assert at the cell level what the user would actually see.
    // A disabled memory feature must not paint a 🧠 row; an enabled one
    // must.
    {
        let _lock = crate::tui::ui::render_state_test_lock();
        // Stateless placement (`calculate_placements_anchored`) instead of the
        // shared-state `calculate_placements`: parallel tests mutate the
        // global widget state, which would blank this draw non-deterministically.
        let area = Rect::new(0, 0, 38, 24);
        let margins = super::Margins {
            right_widths: vec![38; 24],
            ..Default::default()
        };

        let draw_overview = |data: &InfoWidgetData| -> String {
            let outcome = super::super::info_widget_layout::calculate_placements_anchored(
                area,
                &margins,
                data,
                true,
                &[],
            );
            let backend = ratatui::backend::TestBackend::new(38, 24);
            let mut terminal = ratatui::Terminal::new(backend).expect("test terminal");
            terminal
                .draw(|frame| {
                    super::render_all(frame, &outcome.visible, data);
                })
                .expect("overview draw should not panic");
            let buf = terminal.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let mut disabled = disabled_memory.clone();
        disabled.queue_mode = Some(true);
        let rendered = draw_overview(&disabled);
        assert!(
            !rendered.contains('🧠'),
            "disabled memory must not render a 🧠 row in the overview, got: {rendered:?}"
        );

        let mut enabled = disabled_memory.clone();
        enabled.queue_mode = Some(true);
        enabled.memory_info = Some(MemoryInfo {
            total_count: 4,
            ..Default::default()
        });
        let rendered = draw_overview(&enabled);
        assert!(
            rendered.contains('🧠'),
            "enabled memory must render its 🧠 row in the overview, got: {rendered:?}"
        );
    }

    // A lone MCP section is still worth an overview: without this the widget
    // hides the only populated detail a session has.
    let mcp_only = InfoWidgetData {
        mcp_servers: vec![("fetch".to_string(), 3)],
        ..Default::default()
    };
    assert!(mcp_only.has_data_for(WidgetKind::Overview));
}

#[test]
fn overview_widget_is_placed_when_space_allows() {
    {
        let mut guard = super::get_or_init_state();
        if let Some(state) = guard.as_mut() {
            state.enabled = true;
            state.placements.clear();
            state.anchors.clear();
            state.widget_states.clear();
        }
    }

    let data = InfoWidgetData {
        tokens_per_second: Some(42.0),
        queue_mode: Some(true),
        ..Default::default()
    };
    let margins = Margins {
        right_widths: vec![40; 20],
        left_widths: Vec::new(),
        centered: false,
        ..Default::default()
    };
    let placements = calculate_placements(Rect::new(0, 0, 80, 20), &margins, &data);
    assert!(
        placements.iter().any(|p| p.kind == WidgetKind::Overview),
        "expected overview widget placement"
    );
}

#[test]
fn overview_renders_enabled_mcp_servers_only_when_present() {
    let data = InfoWidgetData {
        model: Some("gpt-test".to_string()),
        background_info: Some(BackgroundInfo {
            running_count: 1,
            running_tasks: vec!["bash".to_string()],
            ..Default::default()
        }),
        mcp_servers: vec![("filesystem".to_string(), 5), ("github".to_string(), 2)],
        ..Default::default()
    };

    assert!(data.has_data_for(WidgetKind::Overview));
    let lines = super::render_page(
        super::InfoPageKind::CompactOnly,
        &data,
        Rect::new(0, 0, 48, 10),
    );
    let text = lines_text(&lines);

    assert!(text.contains("mcp: filesystem (5 tools), github (2 tools)"));
    assert!(!text.contains("7 tools"));
    let mcp_span = lines
        .iter()
        .flat_map(|line| line.spans.iter())
        .find(|span| span.content.as_ref().starts_with("mcp:"))
        .expect("missing MCP span");
    assert_eq!(mcp_span.style.fg, Some(rgb(100, 180, 220)));
}

#[test]
fn overview_skips_mcp_line_when_no_servers_are_enabled() {
    let data = InfoWidgetData {
        model: Some("gpt-test".to_string()),
        context_info: Some(crate::prompt::ContextInfo {
            total_chars: 100,
            ..Default::default()
        }),
        mcp_servers: Vec::new(),
        ..Default::default()
    };

    let lines = super::render_page(
        super::InfoPageKind::CompactOnly,
        &data,
        Rect::new(0, 0, 48, 10),
    );
    let text = lines_text(&lines);

    assert!(!text.contains("MCP:"));
}

#[test]
fn mcp_row_width_checks_count_display_cells_not_chars() {
    // Each CJK name renders in 2 cells per char, so "mcp: 项目项目(3)" is 4 +
    // 8 + 3 = 15 cells but only 11 chars. At width 12 it must NOT take the
    // single-line path even though the old chars().count() check passed it.
    let lines =
        super::render_mcp_servers_line(&[("\u{9879}\u{76ee}\u{9879}\u{76ee}".to_string(), 3)], 12);
    let text = lines_text(&lines);
    assert!(
        !text.contains("mcp: 项目项目(3)"),
        "wide names must not use the single-line path beyond the width"
    );

    // At a width the display cells actually fit, the single-line path returns
    // exactly one line. "mcp: 项目项目(3)" is 5 + 8 + 3 = 16 cells.
    let fits =
        super::render_mcp_servers_line(&[("\u{9879}\u{76ee}\u{9879}\u{76ee}".to_string(), 3)], 16);
    assert_eq!(fits.len(), 1);
    assert!(lines_text(&fits).contains("mcp: 项目项目(3)"));

    // The multiline header must be truncated to display cells too, so a very
    // narrow widget never overflows its row.
    let multiline = super::render_mcp_servers_line(
        &[
            ("\u{9879}\u{76ee}".to_string(), 0),
            ("\u{6d4b}".to_string(), 0),
        ],
        6,
    );
    assert!(multiline.len() > 1);
    for line in &multiline {
        let cells =
            unicode_width::UnicodeWidthStr::width(lines_text(std::slice::from_ref(line)).as_str());
        assert!(
            cells <= 6,
            "line exceeds width: {}",
            lines_text(std::slice::from_ref(line))
        );
    }
}

#[test]
fn workspace_widget_has_high_priority_when_enabled() {
    {
        let mut guard = super::get_or_init_state();
        if let Some(state) = guard.as_mut() {
            state.enabled = true;
            state.placements.clear();
            state.anchors.clear();
            state.widget_states.clear();
        }
    }

    let data = InfoWidgetData {
        workspace_rows: vec![crate::tui::workspace_map::VisibleWorkspaceRow {
            workspace: 0,
            is_current: true,
            focused_index: Some(0),
            sessions: vec![crate::tui::workspace_map::WorkspaceSessionTile::new("fox")],
        }],
        session_name: Some("sauropod".to_string()),
        queue_mode: Some(true),
        ..Default::default()
    };

    let available = data.available_widgets();
    assert_eq!(available.first(), Some(&WidgetKind::WorkspaceMap));

    let margins = Margins {
        right_widths: vec![40; 20],
        left_widths: Vec::new(),
        centered: false,
        ..Default::default()
    };
    let placements = {
        // Stateless placement (`calculate_placements_anchored`) instead of the
        // shared-state `calculate_placements`: parallel tests mutate the
        // global widget state (anchors survive between tests), which would
        // flake the priority assertion.
        let outcome = super::super::info_widget_layout::calculate_placements_anchored(
            Rect::new(0, 0, 80, 20),
            &margins,
            &data,
            true,
            &[],
        );
        outcome.visible
    };
    assert_eq!(
        placements.first().map(|p| p.kind),
        Some(WidgetKind::WorkspaceMap)
    );
}

#[test]
fn model_widget_shows_connection_type() {
    // The runtime widget owns the connection row (↔ icon, fix/info_fields
    // layout): the status line keeps the icon, the widget keeps the label.
    let data = InfoWidgetData {
        model: Some("gpt-5.3-codex".to_string()),
        provider_name: Some("openai".to_string()),
        connection_type: Some("websocket".to_string()),
        ..Default::default()
    };
    let text = render_model_widget(&data, Rect::new(0, 0, 40, 10))
        .all_lines()
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.as_ref())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    assert!(text.contains("websocket"), "{text}");
}

fn managed_member(id: &str, status: &str, role: Option<&str>) -> SwarmMemberStatus {
    SwarmMemberStatus {
        session_id: id.to_string(),
        friendly_name: Some(id.to_string()),
        status: status.to_string(),
        detail: None,
        task_label: None,
        role: role.map(str::to_string),
        is_headless: Some(true),
        live_attachments: None,
        status_age_secs: Some(3),
        output_tail: Some("streaming some work".to_string()),
        report_back_to_session_id: Some("parent".to_string()),
        todo_progress: Some((2, 5)),
        todo_items: Vec::new(),
        runtime: crate::protocol::SwarmMemberRuntime::default(),
    }
}

/// The legacy renderer remains usable, but managed agents no longer make
/// the redundant swarm margin widget eligible for layout.
#[test]
fn swarm_widget_dock_mode_lists_managed_agents() {
    let data = InfoWidgetData {
        swarm_info: Some(SwarmInfo {
            managed_members: vec![
                managed_member("researcher", "running", Some("coordinator")),
                managed_member("reviewer", "completed", None),
            ],
            selected: 0,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(!data.has_data_for(WidgetKind::SwarmStatus));
    // Managing agents bumps the dock's effective priority near the top.
    assert!(data.effective_priority(WidgetKind::SwarmStatus) < WidgetKind::SwarmStatus.priority());

    let framed = super::render_swarm_widget(&data, Rect::new(0, 0, 34, 10));
    let title = lines_text_concat(framed.title.as_slice());
    assert!(title.contains("1/2 active"), "got: {title}");
    let footer = lines_text_concat(framed.footer_right.as_slice());
    assert!(footer.is_empty(), "plan meter must not render: {footer}");
    assert!(!lines_text_concat(&framed.lines).contains("2/5"));
    // One row per agent: working agents before finished ones.
    assert_eq!(framed.lines.len(), 2, "one row per agent");
    let rows: Vec<String> = framed
        .lines
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    assert!(rows[0].contains("★ researcher"), "{rows:?}");
    assert!(
        !rows[0].contains("2/5"),
        "todo progress must not appear on the row: {rows:?}"
    );
    assert!(rows[1].starts_with("✓ reviewer"), "{rows:?}");
    for line in &framed.lines {
        assert!(line.width() <= 34, "row too wide: {rows:?}");
    }
    let h = calculate_widget_height(WidgetKind::SwarmStatus, &data, 36, 20);
    assert_eq!(h, 0, "removed swarm widget must not reserve space");
}

#[test]
fn swarm_dock_surfaces_attention_and_collapses_overflow() {
    let mut failed = managed_member("reviewer", "failed", None);
    failed.detail = Some("cargo test failed".to_string());
    let mut members: Vec<_> = (0..8)
        .map(|i| managed_member(&format!("w{i}"), "completed", None))
        .collect();
    members.push(failed);
    let data = InfoWidgetData {
        swarm_info: Some(SwarmInfo {
            managed_members: members,
            ..Default::default()
        }),
        ..Default::default()
    };
    let framed = super::render_swarm_widget(&data, Rect::new(0, 0, 40, 20));
    let first: String = framed.lines[0]
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(
        first.contains("reviewer") && first.contains("cargo test failed"),
        "{first}"
    );
    assert!(lines_text(framed.title_right.as_slice()).contains("⚠ 1"));
    assert_eq!(framed.lines.len(), 6, "rows capped");
    assert!(lines_text(framed.footer.as_slice()).contains("+3 more"));
    // Tiny sizes never panic or overflow.
    for (w, h) in [(0, 0), (1, 1), (8, 2), (14, 3)] {
        let f = super::render_swarm_widget(&data, Rect::new(0, 0, w, h));
        for line in &f.lines {
            assert!(line.width() <= usize::from(w), "w={w}");
        }
    }
}

#[test]
fn swarm_dock_shows_health_without_repeating_todo_activity() {
    let mut worker = managed_member("blowfish", "running", None);
    worker.detail = Some("You work across the toolchain and compiler runtime".to_string());
    worker.todo_items = vec![
        crate::protocol::SwarmTodoItem {
            content: "Measure baseline".to_string(),
            status: "completed".to_string(),
            tool_intents: Vec::new(),
        },
        crate::protocol::SwarmTodoItem {
            content: "Build the per-step ranking script for rustc passes".to_string(),
            status: "in_progress".to_string(),
            tool_intents: Vec::new(),
        },
    ];
    let data = InfoWidgetData {
        swarm_info: Some(SwarmInfo {
            managed_members: vec![worker],
            ..Default::default()
        }),
        ..Default::default()
    };
    let width = 40u16;
    let framed = super::render_swarm_widget(&data, Rect::new(0, 0, width, 10));
    let title = lines_text_concat(framed.title.as_slice());
    assert!(title.starts_with("🐝 1/1 active"), "icon only: {title}");
    assert!(!title.contains("Swarm"), "no spelled-out label: {title}");
    let row: String = framed.lines[0]
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(
        row.contains(crate::id::session_icon("blowfish")),
        "agent icon: {row}"
    );
    assert!(
        !row.contains("blowfish"),
        "no spelled-out agent name: {row}"
    );
    assert!(row.contains("running"), "lifecycle health: {row}");
    assert!(
        !row.contains("You work across"),
        "no duplicate activity: {row}"
    );
    assert!(
        !row.contains("Build the per-step"),
        "todo must stay out: {row}"
    );
    assert!(
        !row.contains("...") && !row.contains('…'),
        "no ellipsis: {row}"
    );
    // The compact health row still respects the available display cells.
    assert!(
        unicode_width::UnicodeWidthStr::width(row.as_str()) <= usize::from(width),
        "{row}"
    );
}

#[test]
fn swarm_dock_preserves_messages_blockers_and_quiet_health() {
    for (status, detail, activity_age, expected) in [
        (
            "running",
            "DM from fox: tests ready",
            0,
            "DM from fox: tests ready",
        ),
        (
            "running",
            "Cross-swarm DM from fox: hello",
            0,
            "Cross-swarm DM from fox: hello",
        ),
        (
            "blocked",
            "Need approval to proceed",
            0,
            "Need approval to proceed",
        ),
        ("failed", "Tests failed", 0, "Tests failed"),
        ("running", "Implement parser", 180, "quiet 3m"),
        ("completed", "Implement parser", 180, "completed"),
    ] {
        let mut worker = managed_member("fox", status, None);
        worker.detail = Some(detail.to_string());
        worker.runtime.activity_age_secs = Some(activity_age);
        let data = InfoWidgetData {
            swarm_info: Some(SwarmInfo {
                managed_members: vec![worker],
                ..Default::default()
            }),
            ..Default::default()
        };
        let framed = super::render_swarm_widget(&data, Rect::new(0, 0, 80, 5));
        let row = lines_text_concat(&framed.lines);
        assert!(row.contains(expected), "{status}: {row}");
        assert!(!row.contains("streaming some work"), "{row}");
        for width in [0, 1, 8, 14, 24] {
            let narrow = super::render_swarm_widget(&data, Rect::new(0, 0, width, 5));
            assert!(
                narrow
                    .lines
                    .iter()
                    .all(|line| line.width() <= width as usize)
            );
        }
    }
}

/// Without managed members the legacy session-list rendering is preserved and
/// the widget stays out of layout (has_data_for is false).
#[test]
fn swarm_widget_without_managed_agents_stays_hidden_from_layout() {
    let data = InfoWidgetData {
        swarm_info: Some(SwarmInfo {
            session_count: 4,
            session_names: vec!["alpha".to_string()],
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(!data.has_data_for(WidgetKind::SwarmStatus));
    assert_eq!(
        calculate_widget_height(WidgetKind::SwarmStatus, &data, 34, 20),
        0
    );
}

#[test]
fn swarm_widget_renders_member_roles_and_details() {
    let data = InfoWidgetData {
        swarm_info: Some(SwarmInfo {
            session_count: 3,
            client_count: Some(1),
            members: vec![
                SwarmMemberStatus {
                    session_id: "coord-12345678".to_string(),
                    friendly_name: Some("coord".to_string()),
                    status: "running".to_string(),
                    detail: Some("orchestrating patch".to_string()),
                    task_label: None,
                    role: Some("coordinator".to_string()),
                    is_headless: None,
                    live_attachments: None,
                    status_age_secs: None,
                    output_tail: None,
                    report_back_to_session_id: None,
                    todo_progress: None,
                    todo_items: Vec::new(),
                    runtime: crate::protocol::SwarmMemberRuntime::default(),
                },
                SwarmMemberStatus {
                    session_id: "tree-12345678".to_string(),
                    friendly_name: Some("trees".to_string()),
                    status: "ready".to_string(),
                    detail: Some("worktree synced".to_string()),
                    task_label: None,
                    role: Some("agent".to_string()),
                    is_headless: None,
                    live_attachments: None,
                    status_age_secs: None,
                    output_tail: None,
                    report_back_to_session_id: None,
                    todo_progress: None,
                    todo_items: Vec::new(),
                    runtime: crate::protocol::SwarmMemberRuntime::default(),
                },
            ],
            ..Default::default()
        }),
        ..Default::default()
    };

    let text = lines_text(&super::render_swarm_widget(&data, Rect::new(0, 0, 80, 4)).all_lines());

    assert!(text.contains("3s"), "got: {text}");
    assert!(text.contains("1 client"), "got: {text}");
    assert!(text.contains("★"), "got: {text}");
    assert!(
        text.contains("coord running - orchestrating patch"),
        "got: {text}"
    );
    assert!(
        text.contains("trees ready - worktree synced"),
        "got: {text}"
    );
}

#[test]
fn swarm_widget_handles_empty_swarm_and_zero_area_without_panic() {
    // No swarm info at all: renders nothing.
    let data = InfoWidgetData::default();
    assert!(super::render_swarm_widget(&data, Rect::new(0, 0, 40, 4)).is_empty());

    // Empty swarm (no members, no names, no subagent status): only the stats line.
    let data = InfoWidgetData {
        swarm_info: Some(SwarmInfo::default()),
        ..Default::default()
    };
    let framed = super::render_swarm_widget(&data, Rect::new(0, 0, 40, 4)).settle();
    assert_eq!(framed.lines.len(), 1, "expected only the stats line");
    // session_count == 0 and client_count == None: stats line is just the bee icon.
    let text = lines_text(&framed.all_lines());
    assert!(
        !text.contains("0s"),
        "zero sessions must not render: {text}"
    );

    // Zero-size rect must not panic or underflow.
    let _ = super::render_swarm_widget(&data, Rect::new(0, 0, 0, 0));
    let mut member_data = data.clone();
    member_data.swarm_info.as_mut().unwrap().members = vec![SwarmMemberStatus {
        session_id: "abc".to_string(),
        friendly_name: None,
        status: "running".to_string(),
        detail: None,
        task_label: None,
        role: None,
        is_headless: None,
        live_attachments: None,
        status_age_secs: None,
        output_tail: None,
        report_back_to_session_id: None,
        todo_progress: None,
        todo_items: Vec::new(),
        runtime: crate::protocol::SwarmMemberRuntime::default(),
    }];
    let _ = super::render_swarm_widget(&member_data, Rect::new(0, 0, 0, 0));
    let _ = super::render_swarm_widget(&member_data, Rect::new(0, 0, 3, 1));
}

#[test]
fn swarm_widget_caps_member_rows_for_large_swarms() {
    let members: Vec<SwarmMemberStatus> = (0..500)
        .map(|i| SwarmMemberStatus {
            session_id: format!("session-{i:04}"),
            friendly_name: Some(format!("worker-{i}")),
            status: "running".to_string(),
            detail: Some("very long detail text that should be truncated".repeat(4)),
            task_label: None,
            role: None,
            is_headless: None,
            live_attachments: None,
            status_age_secs: None,
            output_tail: None,
            report_back_to_session_id: None,
            todo_progress: None,
            todo_items: Vec::new(),
            runtime: crate::protocol::SwarmMemberRuntime::default(),
        })
        .collect();
    let data = InfoWidgetData {
        swarm_info: Some(SwarmInfo {
            session_count: 500,
            client_count: Some(3),
            members,
            session_names: (0..500).map(|i| format!("worker-{i}")).collect(),
            ..Default::default()
        }),
        ..Default::default()
    };

    let framed = super::render_swarm_widget(&data, Rect::new(0, 0, 30, 10));
    // Stats on the border, at most 3 member rows regardless of swarm size.
    assert_eq!(framed.lines.len(), 3, "expected capped member rows");
    let text = lines_text(&framed.all_lines());
    assert!(text.contains("500s"), "got: {text}");
    assert!(text.contains("3 clients"), "got: {text}");
}

#[test]
fn background_widget_handles_empty_and_large_task_lists() {
    // No background info: renders nothing.
    let data = InfoWidgetData::default();
    assert!(super::render_background_widget(&data, Rect::new(0, 0, 40, 4)).is_empty());

    // running_count == 0: the summary row is suppressed even if stale task
    // names linger.
    let info = BackgroundInfo {
        running_count: 0,
        running_tasks: vec!["stale".to_string()],
        ..Default::default()
    };
    let zero = InfoWidgetData {
        background_info: Some(info),
        ..Default::default()
    };
    assert!(super::render_background_summary_row(&zero, 40).is_empty());

    // Large task list: summary + 3 rows + overflow line, no panic at tiny width.
    let info = BackgroundInfo {
        running_count: 200,
        running_tasks: (0..200).map(|i| format!("task-{i}")).collect(),
        progress_detail: Some("42% · working".to_string()),
        ..Default::default()
    };
    let data = InfoWidgetData {
        background_info: Some(info.clone()),
        ..Default::default()
    };
    let framed = super::render_background_widget(&data, Rect::new(0, 0, 40, 8));
    assert_eq!(
        framed.lines.len(),
        6,
        "6 task rows; summary and overflow on the border"
    );
    let text = lines_text(&framed.all_lines());
    assert!(text.contains("200 running"), "got: {text}");
    assert!(text.contains("+194 more"), "got: {text}");
    // Zero-size rect must not panic (row width clamps to a minimum).
    let _ = super::render_background_widget(&data, Rect::new(0, 0, 0, 0));
}

#[test]
fn background_widget_renders_session_task_rows_with_progress() {
    use crate::tui::{BackgroundTaskRow, BackgroundTaskRowStatus};
    let row = |id: &str, label: &str, percent: Option<f32>, status| BackgroundTaskRow {
        task_id: id.to_string(),
        label: label.to_string(),
        percent,
        status,
        completed_at: None,
    };
    let info = BackgroundInfo {
        rows: vec![
            row(
                "a",
                "integration tests",
                Some(30.0),
                BackgroundTaskRowStatus::Failed,
            ),
            row(
                "b",
                "release build",
                Some(100.0),
                BackgroundTaskRowStatus::Completed,
            ),
            row(
                "c",
                "cargo test",
                Some(50.0),
                BackgroundTaskRowStatus::Running,
            ),
        ],
        ..Default::default()
    };
    let data = InfoWidgetData {
        background_info: Some(info.clone()),
        ..Default::default()
    };
    assert!(data.has_data_for(WidgetKind::BackgroundTasks));

    let framed = super::render_background_widget(&data, Rect::new(0, 0, 40, 8));
    let rows: Vec<String> = framed
        .lines
        .iter()
        .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    assert_eq!(
        rows,
        vec![
            "◌ cargo test  ━━━╺── 50%",
            "✓ release build  ━━━━━━ 100%",
            "× integration tests  ━━──── failed",
        ]
    );
    let title = lines_text(framed.title.as_slice());
    assert!(title.contains("Background · 1 running"), "got: {title}");

    // Height-limited: newest rows first, the rest collapse into the footer.
    let framed = super::render_background_widget(&data, Rect::new(0, 0, 40, 1));
    assert_eq!(framed.lines.len(), 1);
    assert!(lines_text(&framed.all_lines()).contains("+2 more"));

    // Only finished tasks: still renders, without a running count.
    let finished = InfoWidgetData {
        background_info: Some(BackgroundInfo {
            rows: vec![row(
                "b",
                "release build",
                None,
                BackgroundTaskRowStatus::Completed,
            )],
            ..Default::default()
        }),
        ..Default::default()
    };
    let framed = super::render_background_widget(&finished, Rect::new(0, 0, 40, 4));
    assert_eq!(lines_text(framed.title.as_slice()), "⏳ \nBackground");

    // Overview form: exactly one summary row, height mirror agrees.
    assert_eq!(super::render_background_summary_row(&data, 40).len(), 1);
    assert_eq!(
        crate::tui::info_widget_overview::compact_background_summary_height(&data),
        1
    );
}

#[test]
fn running_background_task_outranks_passive_stat_widgets() {
    use crate::tui::{BackgroundTaskRow, BackgroundTaskRowStatus};
    let row = |status| BackgroundTaskRow {
        task_id: "t".to_string(),
        label: "cargo test".to_string(),
        percent: Some(10.0),
        status,
        completed_at: None,
    };
    let with = |status| InfoWidgetData {
        background_info: Some(BackgroundInfo {
            rows: vec![row(status)],
            ..Default::default()
        }),
        ..Default::default()
    };
    for status in [
        BackgroundTaskRowStatus::Running,
        BackgroundTaskRowStatus::Failed,
    ] {
        let data = with(status);
        let bg = data.effective_priority(WidgetKind::BackgroundTasks);
        assert!(bg < data.effective_priority(WidgetKind::KvCache));
        assert!(bg < data.effective_priority(WidgetKind::ModelInfo));
        assert!(bg < data.effective_priority(WidgetKind::UsageLimits));
    }
    let done = with(BackgroundTaskRowStatus::Completed);
    assert_eq!(
        done.effective_priority(WidgetKind::BackgroundTasks),
        WidgetKind::BackgroundTasks.priority()
    );
}

#[test]
fn background_widget_and_overview_row_share_summary_format() {
    let info = BackgroundInfo {
        running_count: 4,
        running_tasks: vec![
            "selfdev build".to_string(),
            "train.py".to_string(),
            "cargo test".to_string(),
            "download".to_string(),
        ],
        progress_summary: Some("selfdev build".to_string()),
        progress_detail: Some("[#####-------] 42% · Building (parsed)".to_string()),
        memory_agent_active: false,
        memory_agent_turns: 0,
        rows: Vec::new(),
    };
    let data = InfoWidgetData {
        background_info: Some(info.clone()),
        ..Default::default()
    };

    let framed = super::render_background_widget(&data, Rect::new(0, 0, 40, 1));
    let widget_text = lines_text(&framed.all_lines());

    // The framed widget carries the summary on its top border and the task
    // rows in its body; the Overview carries the same summary as one row.
    let title = lines_text(framed.title.as_slice());
    assert!(title.contains("Background · 4 running"), "got: {title}");
    let summary_row = super::render_background_summary_row(&data, 40);
    assert_eq!(summary_row.len(), 1, "one summary row in the Overview");
    let summary_text = lines_text(&summary_row);
    assert!(
        summary_text.contains("Background · 4 running"),
        "got: {summary_text}"
    );
    assert!(widget_text.contains("+3 more"), "got: {widget_text}");
    assert!(widget_text.contains("Background"), "got: {widget_text}");
    assert!(widget_text.contains("4"), "got: {widget_text}");
    assert!(!widget_text.contains("mem:"), "got: {widget_text}");
    assert!(widget_text.contains("selfdev build"), "got: {widget_text}");
    assert!(widget_text.contains("[#####-------]"), "got: {widget_text}");
    // Task names and the progress bar stay in the standalone widget: the
    // Overview row is a one-row summary.
    assert!(!summary_text.contains("train.py"), "got: {summary_text}");
    assert!(!summary_text.contains("cargo test"), "got: {summary_text}");
    assert!(
        !summary_text.contains("[#####-------]"),
        "got: {summary_text}"
    );
}

#[test]
fn sticky_placement_clamps_width_to_current_margin() {
    {
        let mut guard = super::get_or_init_state();
        if let Some(state) = guard.as_mut() {
            state.enabled = true;
            state.placements.clear();
            state.anchors.clear();
            state.widget_states.clear();
        }
    }

    let data = InfoWidgetData {
        tokens_per_second: Some(42.0),
        queue_mode: Some(true),
        ..Default::default()
    };
    let area = Rect::new(0, 0, 100, 10);

    // First frame places a wide widget.
    let first = calculate_placements(
        area,
        &Margins {
            right_widths: vec![30; 10],
            left_widths: Vec::new(),
            centered: false,
            ..Default::default()
        },
        &data,
    );
    assert!(!first.is_empty(), "expected initial placement");
    assert_eq!(first[0].rect.width, 30);

    // Second frame shrinks margin by 4 columns (within sticky tolerance).
    let second_margins = vec![26; 10];
    let second = calculate_placements(
        area,
        &Margins {
            right_widths: second_margins.clone(),
            left_widths: Vec::new(),
            centered: false,
            ..Default::default()
        },
        &data,
    );
    assert!(!second.is_empty(), "expected sticky placement");

    let p = &second[0];
    let row_start = p.rect.y.saturating_sub(area.y) as usize;
    let row_end = row_start + p.rect.height as usize;
    let min_margin = second_margins[row_start..row_end]
        .iter()
        .copied()
        .min()
        .unwrap_or(0);
    assert!(
        p.rect.width <= min_margin,
        "sticky width {} exceeded current margin {}",
        p.rect.width,
        min_margin
    );
}

#[test]
fn placements_never_include_border_only_widgets() {
    {
        let mut guard = super::get_or_init_state();
        if let Some(state) = guard.as_mut() {
            state.enabled = true;
            state.placements.clear();
            state.anchors.clear();
            state.widget_states.clear();
        }
    }

    let data = InfoWidgetData {
        model: Some("gpt-test".to_string()),
        session_count: Some(2),
        context_info: Some(crate::prompt::ContextInfo {
            system_prompt_chars: 24_000,
            total_chars: 40_000,
            ..Default::default()
        }),
        queue_mode: Some(true),
        memory_info: Some(MemoryInfo {
            total_count: 1,
            ..Default::default()
        }),
        swarm_info: Some(SwarmInfo {
            session_count: 2,
            ..Default::default()
        }),
        background_info: Some(BackgroundInfo {
            running_count: 1,
            running_tasks: vec!["bash".to_string()],
            ..Default::default()
        }),
        usage_info: Some(UsageInfo {
            provider: UsageProvider::Anthropic,
            primary_limit_label: Some("5-hour".to_string()),
            five_hour: 0.35,
            secondary_limit_label: Some("Weekly".to_string()),
            seven_day: 0.62,
            available: true,
            ..Default::default()
        }),
        ..Default::default()
    };

    let placements = calculate_placements(
        Rect::new(0, 0, 100, 10),
        &Margins {
            right_widths: vec![40; 10],
            left_widths: Vec::new(),
            centered: false,
            ..Default::default()
        },
        &data,
    );

    assert!(
        placements.iter().all(|p| p.rect.height > 2),
        "found border-only widget placement: {:?}",
        placements
    );
}

/// The compact overview page must render exactly as many lines as
/// `compute_page_layout` reserved for it. A mismatch either clips the last
/// sections (background tasks were the historical victim, since they render
/// last) or leaves blank reserved rows.
#[test]
fn compact_page_height_estimate_matches_rendered_lines() {
    use super::InfoPageKind;

    // No memory so the only candidate page is CompactOnly, and the
    // background section (rendered last) is included.
    let data = InfoWidgetData {
        model: Some("claude-test-1".to_string()),
        provider_name: Some("anthropic".to_string()),
        session_count: Some(2),
        context_info: Some(crate::prompt::ContextInfo {
            system_prompt_chars: 10_000,
            total_chars: 30_000,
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
            five_hour: 0.3,
            secondary_limit_label: Some("Weekly".to_string()),
            seven_day: 0.5,
            available: true,
            ..Default::default()
        }),
        cache_hit_info: Some(CacheHitInfo {
            reported_input_tokens: 1_000,
            prompt_tokens: Some(1_000),
            read_tokens: 800,
            ..Default::default()
        }),
        ..Default::default()
    };

    let inner = Rect::new(0, 0, 38, 30);
    let layout = super::compute_page_layout(&data, inner.width as usize, inner.height);
    assert_eq!(layout.pages.len(), 1, "expected a single compact page");
    assert_eq!(layout.pages[0].kind, InfoPageKind::CompactOnly);

    let lines = super::render_page(InfoPageKind::CompactOnly, &data, inner);
    assert_eq!(
        lines.len() as u16,
        layout.pages[0].height,
        "compact page height estimate must match rendered line count \
         (background section is rendered last and gets clipped on mismatch)"
    );
}

/// Same consistency check for a cost-based (API key) provider, whose usage
/// section renders a single line.
#[test]
fn compact_page_height_matches_for_cost_based_usage() {
    use super::InfoPageKind;

    let data = InfoWidgetData {
        model: Some("gpt-test".to_string()),
        background_info: Some(BackgroundInfo {
            running_count: 1,
            running_tasks: vec!["bash".to_string()],
            ..Default::default()
        }),
        usage_info: Some(UsageInfo {
            provider: UsageProvider::CostBased,
            total_cost: 0.42,
            input_tokens: 10_000,
            output_tokens: 2_000,
            available: true,
            ..Default::default()
        }),
        ..Default::default()
    };

    let inner = Rect::new(0, 0, 38, 30);
    let layout = super::compute_page_layout(&data, inner.width as usize, inner.height);
    assert_eq!(layout.pages.len(), 1);
    assert_eq!(layout.pages[0].kind, InfoPageKind::CompactOnly);

    let lines = super::render_page(InfoPageKind::CompactOnly, &data, inner);
    assert_eq!(lines.len() as u16, layout.pages[0].height);
}

/// Visual gallery: draws every text widget through the real
/// `render_single_widget` path. Run with
/// `justrust test -p jcode-tui --lib widget_gallery -- --nocapture`.
#[test]
fn widget_gallery() {
    use super::{
        AmbientWidgetData, CompactionInfo, DirtyFile, GitInfo, Side, WidgetPlacement,
        render_single_widget,
    };
    let now = Instant::now();
    let agent_file = std::path::PathBuf::from("/repo/src/tui/info_widget.rs");
    let data = InfoWidgetData {
        memory_info: Some(MemoryInfo {
            total_count: 42,
            project_count: 30,
            global_count: 12,
            activity: Some(MemoryActivity {
                state: MemoryState::Idle,
                state_since: now - Duration::from_secs(40),
                pipeline: None,
                recent_events: vec![MemoryEvent {
                    kind: MemoryEventKind::MemoryInjected {
                        count: 2,
                        prompt_chars: 318,
                        age_ms: 44,
                        preview: "prefers terse answers".to_string(),
                        items: Vec::new(),
                    },
                    timestamp: now - Duration::from_secs(30),
                    detail: None,
                }],
            }),
            ..Default::default()
        }),
        swarm_info: Some(SwarmInfo {
            managed_members: {
                let m = |id: &str, status: &str, role, detail: Option<&str>, todo, age| {
                    let mut s = managed_member(id, status, role);
                    s.detail = detail.map(str::to_string);
                    s.output_tail = None;
                    s.todo_progress = todo;
                    s.status_age_secs = Some(age);
                    s
                };
                vec![
                    m(
                        "lead",
                        "running",
                        Some("coordinator"),
                        Some("waiting on reviewer"),
                        Some((1, 3)),
                        4,
                    ),
                    m(
                        "builder",
                        "running",
                        None,
                        Some("wiring commits widget"),
                        Some((2, 5)),
                        2,
                    ),
                    m(
                        "reviewer",
                        "failed",
                        None,
                        Some("cargo test failed: 3 tests"),
                        None,
                        40,
                    ),
                    m(
                        "research",
                        "completed",
                        None,
                        Some("mapped the swarm code"),
                        None,
                        300,
                    ),
                    m("docs", "ready", None, None, None, 90),
                    m("lint", "completed", None, Some("clippy clean"), None, 600),
                    m(
                        "bench",
                        "completed",
                        None,
                        Some("no regressions"),
                        None,
                        900,
                    ),
                ]
            },
            ..Default::default()
        }),
        background_info: Some(BackgroundInfo {
            running_count: 5,
            running_tasks: vec![
                "selfdev build".into(),
                "cargo test -p jcode-tui".into(),
                "train.py".into(),
                "download weights".into(),
                "lint".into(),
            ],
            progress_summary: Some("selfdev build".into()),
            progress_detail: Some("[#####-------] 42% · Building".into()),
            ..Default::default()
        }),
        compaction_info: Some(CompactionInfo {
            is_compacting: false,
            compacted_messages: 184,
            active_messages: 36,
            summary_chars: 9_800,
            mode: "semantic".into(),
        }),
        ambient_info: Some(AmbientWidgetData {
            show_widget: true,
            status: crate::ambient::AmbientStatus::Running {
                detail: "triaging issues".into(),
            },
            queue_count: 3,
            next_queue_preview: Some("check CI on master".into()),
            last_run_ago: Some("12m ago".into()),
            next_wake: Some("in 18m".into()),
            budget_percent: Some(0.62),
            reminder_count: 0,
            next_reminder_preview: None,
            last_summary: None,
            next_reminder_wake: None,
        }),
        usage_info: Some(UsageInfo {
            provider: UsageProvider::Anthropic,
            primary_limit_label: Some("5h".into()),
            secondary_limit_label: Some("7d".into()),
            five_hour: 0.34,
            five_hour_resets_at: Some("2h 10m".into()),
            seven_day: 0.61,
            seven_day_resets_at: Some("3d".into()),
            available: true,
            ..Default::default()
        }),
        cache_hit_info: Some(CacheHitInfo {
            reported_input_tokens: 20_000,
            prompt_tokens: Some(38_000),
            last_prompt_tokens: Some(10_000),
            read_tokens: 15_000,
            creation_tokens: 3_000,
            optimal_input_tokens: 16_667,
            last_reported_input_tokens: Some(10_000),
            last_read_tokens: Some(9_400),
            last_creation_tokens: Some(0),
            last_optimal_input_tokens: Some(9_895),
            miss_attributions: vec![
                CacheMissAttribution {
                    turn_number: 20,
                    call_index: 1,
                    missed_tokens: 69_000,
                    reason: "provider switch".into(),
                },
                CacheMissAttribution {
                    turn_number: 27,
                    call_index: 2,
                    missed_tokens: 12_000,
                    reason: "system prompt changed".into(),
                },
            ],
        }),
        provider_name: Some("openai".into()),
        service_tier: Some("priority".into()),
        connection_type: Some("websocket".into()),
        tokens_per_second: Some(61.7),
        upstream_provider: Some("fireworks".into()),
        session_name: Some("sunflower".into()),
        session_count: Some(3),
        git_info: Some(GitInfo {
            branch: "master".into(),
            modified: 9,
            dirty_files: [
                ('M', "src/tui/info_widget.rs", 240, 180),
                ('A', "src/tui/info_widget_frame.rs", 274, 0),
                ('M', "src/tui/info_widget_todos.rs", 40, 23),
                ('M', "src/tui/info_widget_git.rs", 120, 46),
                ('D', "src/tui/old_widget.rs", 0, 88),
                ('M', "src/tui/info_widget_usage.rs", 30, 16),
                ('M', "src/tui/info_widget_model.rs", 20, 12),
            ]
            .into_iter()
            .map(|(status, path, a, r)| DirtyFile {
                status,
                path: path.into(),
                added: Some(a),
                removed: Some(r),
                ..Default::default()
            })
            .collect(),
            dirty_total: 9,
            added_total: 760,
            removed_total: 380,
            repo_root: Some("/repo".into()),
            ahead: 2,
            recent_commits: {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs() as i64;
                [
                    (
                        "e4b4d3a",
                        "tui: swarm dock lists each agent",
                        120,
                        true,
                        363,
                        35,
                    ),
                    (
                        "fdad464",
                        "tui: add info widget gallery test",
                        480,
                        true,
                        209,
                        0,
                    ),
                    (
                        "e205d0f",
                        "tui: widgets put headers on borders",
                        900,
                        false,
                        906,
                        503,
                    ),
                    (
                        "4f6bf8e",
                        "replay reasoning before its text",
                        4200,
                        false,
                        40,
                        12,
                    ),
                    ("a526dd5", "tui: drop dot separators", 9000, false, 6, 9),
                    ("e34070a", "Revert diagram pane cycle", 12000, false, 30, 44),
                ]
                .into_iter()
                .map(|(hash, subject, ago, unpushed, a, r)| super::RecentCommit {
                    hash: hash.into(),
                    subject: subject.into(),
                    timestamp: now - ago,
                    unpushed,
                    added: Some(a),
                    removed: Some(r),
                })
                .collect()
            },
            ..Default::default()
        }),
        agent_edited: std::sync::Arc::new([agent_file].into_iter().collect()),
        ..Default::default()
    };

    let kinds = [
        WidgetKind::MemoryActivity,
        WidgetKind::SwarmStatus,
        WidgetKind::BackgroundTasks,
        WidgetKind::Compaction,
        WidgetKind::AmbientMode,
        WidgetKind::UsageLimits,
        WidgetKind::KvCache,
        WidgetKind::ModelInfo,
        WidgetKind::Tips,
        WidgetKind::GitStatus,
        WidgetKind::Commits,
        WidgetKind::Overview,
    ];
    for width in [12u16, 24, 44] {
        for kind in kinds {
            let cap = if kind == WidgetKind::Overview { 40 } else { 12 };
            let mut h = calculate_widget_height(kind, &data, width, cap);
            if h <= 2 {
                // Ambient/Tips are gated off in layout; draw them anyway.
                h = 8;
            }
            let backend = ratatui::backend::TestBackend::new(width, h);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal
                .draw(|f| {
                    let placement = WidgetPlacement {
                        kind,
                        rect: f.area(),
                        side: Side::Left,
                    };
                    render_single_widget(f, &placement, &data);
                })
                .unwrap();
            let buf = terminal.backend().buffer().clone();
            let bottom = (0..h)
                .find(|&y| buf[(0, y)].symbol() == "╰")
                .unwrap_or_else(|| panic!("{kind:?} at width {width} has no bottom border"));
            let footer: String = (1..width - 1).map(|x| buf[(x, bottom)].symbol()).collect();
            assert!(
                footer.chars().any(|ch| ch != '─' && !ch.is_whitespace()),
                "{kind:?} at width {width} has an empty footer: {footer}"
            );
            for redundant in [
                "Runtime details",
                "Session overview",
                "Working tree",
                "Recent history",
                "Provider limits",
                "Scheduled activity",
                "Background work",
                "Agent sessions",
                "Memory activity",
            ] {
                assert!(
                    !footer.contains(redundant),
                    "{kind:?} has redundant footer: {footer}"
                );
            }
            println!("{kind:?}");
            for y in 0..h {
                let row: String = (0..width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect();
                println!("{}", row.trim_end());
            }
            println!();
        }
    }
}

#[path = "info_widget_footer_tests.rs"]
mod footers;

#[test]
fn narrow_overview_background_row_keeps_progress_visible() {
    use crate::tui::{BackgroundTaskRow, BackgroundTaskRowStatus};
    use ratatui::{Terminal, backend::TestBackend};
    let data = InfoWidgetData {
        model: Some("claude-opus-5-5".into()),
        background_info: Some(BackgroundInfo {
            rows: vec![BackgroundTaskRow {
                task_id: "t".into(),
                label: "Live verification task".into(),
                percent: Some(20.0),
                status: BackgroundTaskRowStatus::Running,
                completed_at: None,
            }],
            ..Default::default()
        }),
        usage_info: Some(UsageInfo {
            provider: UsageProvider::Anthropic,
            five_hour: 0.3,
            seven_day: 0.5,
            available: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    let (w, h) = (24u16, 9u16);
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| {
        super::render_all(
            f,
            &[super::WidgetPlacement {
                kind: WidgetKind::Overview,
                rect: Rect::new(0, 0, w, h),
                side: super::Side::Right,
            }],
            &data,
        )
    })
    .unwrap();
    let buf = term.backend().buffer().clone();
    let mut out = String::new();
    for y in 0..h {
        for x in 0..w {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    // The Overview carries the one-row background summary; per-task names
    // and progress bars live in the dedicated BackgroundTasks dock.
    assert!(out.contains("Background"), "{out}");
    assert!(
        out.contains("1 running"),
        "running count must fit at overview width:\n{out}"
    );
    // Every rendered row stays inside the panel: the summary row keeps the
    // right border column intact.
    for line in out.lines() {
        if line.contains("Background") {
            assert!(
                line.ends_with('│'),
                "summary row must keep the right border column: {line:?}"
            );
        }
    }
}

#[test]
fn overview_never_hides_memory_data() {
    // The overview strips `memory_info` (the dedicated MemoryActivity widget
    // owns that content, matching master). Regression: MemoryActivity must NOT
    // be overview-mergeable, or placing the overview would suppress the only
    // renderer of memory data.
    let _lock = crate::tui::ui::render_state_test_lock();
    let area = Rect::new(0, 0, 38, 24);
    let margins = super::Margins {
        right_widths: vec![38; 24],
        ..Default::default()
    };
    let data = super::InfoWidgetData {
        queue_mode: Some(true),
        memory_info: Some(MemoryInfo {
            total_count: 4,
            ..Default::default()
        }),
        // A second section so the overview has content beyond memory and places.
        usage_info: Some(super::UsageInfo {
            provider: super::UsageProvider::CostBased,
            available: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(!super::is_overview_mergeable(super::WidgetKind::Overview));
    assert!(!super::is_overview_mergeable(
        super::WidgetKind::MemoryActivity
    ));

    let outcome = super::super::info_widget_layout::calculate_placements_anchored(
        area,
        &margins,
        &data,
        true,
        &[],
    );
    assert!(
        outcome
            .visible
            .iter()
            .any(|p| p.kind == super::WidgetKind::Overview),
        "overview should place (queue_mode + usage sections): {:?}",
        outcome.visible.iter().map(|p| p.kind).collect::<Vec<_>>()
    );
    assert!(
        outcome
            .visible
            .iter()
            .any(|p| p.kind == super::WidgetKind::MemoryActivity),
        "memory activity must still place alongside the overview"
    );

    let backend = ratatui::backend::TestBackend::new(38, 24);
    let mut terminal = ratatui::Terminal::new(backend).expect("test terminal");
    terminal
        .draw(|frame| {
            super::render_all(frame, &outcome.visible, &data);
        })
        .expect("draw should not panic");
    let buf = terminal.backend().buffer();
    let rendered = (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rendered.contains('🧠'),
        "memory row must be visible somewhere while the overview is placed, got:\n{rendered}"
    );
}

#[test]
fn mergeable_anchor_yields_when_overview_arrives() {
    // `calculate_placements` mutates process-wide widget state (anchors,
    // placements, swarm stand-down). Hold the shared render-state lock for the
    // whole test so concurrent render tests (e.g.
    // `swarm_strip_stands_down_through_dock_blinks`) cannot interleave their
    // own placement calls between these frames.
    let _lock = crate::tui::ui::render_state_test_lock();
    use super::{GitInfo, RecentCommit, WidgetKind, calculate_placements};
    crate::tui::info_widget::clear_widget_placements_for_tests();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let data = super::InfoWidgetData {
        git_info: Some(GitInfo {
            branch: "fix/info_fields".into(),
            ahead: 2,
            recent_commits: [
                (
                    "e4b4d3a",
                    "tui: overview folds swarm and commits",
                    120,
                    true,
                ),
                ("fdad464", "tui: compact swarm rows", 300, true),
            ]
            .into_iter()
            .map(|(hash, subject, ago, unpushed)| RecentCommit {
                hash: hash.into(),
                subject: subject.into(),
                timestamp: now - ago,
                unpushed,
                added: None,
                removed: None,
            })
            .collect(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let area = ratatui::layout::Rect::new(0, 0, 120, 30);
    let kinds = |p: &[super::WidgetPlacement]| p.iter().map(|p| p.kind).collect::<Vec<_>>();

    // Frame A: only a shallow pocket exists. Overview (min 8 rows) cannot
    // fit, but a lone Commits dock (min 1 + chrome) can, so Commits anchors.
    let shallow = super::Margins {
        right_widths: vec![44, 44, 44, 44, 44, 44, 44, 0, 0, 0, 0, 0, 0],
        scroll_top: 10,
        ..Default::default()
    };
    let mut pa = Vec::new();
    for _ in 0..6 {
        pa = calculate_placements(area, &shallow, &data);
    }
    assert_eq!(
        kinds(&pa),
        vec![WidgetKind::Commits],
        "frame A: only the shallow commits dock fits"
    );

    // Frame B: a deep pocket opens (terminal scrolled / wide lines gone) and
    // usage data arrives. The Overview takes over the deep pocket. The
    // Commits dock keeps its anchored slot: the Overview renders no commit
    // rows, so the dock always places alongside when it has data.
    let mut data2 = data.clone();
    data2.usage_info = Some(super::UsageInfo {
        provider: super::UsageProvider::CostBased,
        available: true,
        ..Default::default()
    });
    let deep = super::Margins {
        right_widths: vec![44; 30],
        scroll_top: 10,
        ..Default::default()
    };
    let pb = calculate_placements(area, &deep, &data2);
    assert_eq!(
        kinds(&pb),
        vec![WidgetKind::Overview, WidgetKind::Commits],
        "frame B: overview reclaims the deep pocket and the commits dock keeps its slot, got: {:?}",
        kinds(&pb)
    );
}

/// Regression (PR review): an anchored Overview must not silently swallow new
/// sections it can no longer fit.
///
/// Frame A anchors a model-only Overview in a small pocket. Frame B adds
/// commits (a section that grows `compact_overview_height` beyond the
/// anchor's height while the terminal geometry stays the same). The anchor
/// must not hold its stale three-row rectangle: `render_overview_framed`
/// would draw nothing (the compact page no longer fits the inner height) and
/// the mergeable standalone widgets stay suppressed - the user loses the
/// panel and recent commits, persisting on subsequent frames.
///
/// Expected behavior: either the anchor reflows to the new required height,
/// or it yields so the standalone widgets can carry the content.
#[test]
fn anchored_overview_outgrown_by_new_activity_yields_or_reflows() {
    let _lock = crate::tui::ui::render_state_test_lock();
    use super::{GitInfo, RecentCommit, WidgetKind, calculate_placements, calculate_widget_height};
    crate::tui::info_widget::clear_widget_placements_for_tests();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let commit = |hash: &str, subject: &str, ago: i64| RecentCommit {
        hash: hash.into(),
        subject: subject.into(),
        timestamp: now - ago,
        unpushed: true,
        added: None,
        removed: None,
    };

    // Frame A: a two-section Overview (model identity row + background
    // summary row + borders = 4 rows). Task names live in the dedicated
    // BackgroundTasks dock; the panel keeps the one-row summary.
    let data = super::InfoWidgetData {
        model: Some("gpt-test".to_string()),
        background_info: Some(super::BackgroundInfo {
            running_count: 1,
            running_tasks: vec!["bash".to_string()],
            ..Default::default()
        }),
        ..Default::default()
    };
    let area = ratatui::layout::Rect::new(0, 0, 120, 30);
    let margins = super::Margins {
        right_widths: vec![44; 30],
        scroll_top: 10,
        ..Default::default()
    };
    let mut pa = Vec::new();
    for _ in 0..3 {
        pa = calculate_placements(area, &margins, &data);
    }
    let overview_a = pa
        .iter()
        .find(|p| p.kind == WidgetKind::Overview)
        .expect("frame A: model-only overview should anchor in the wide margin");
    assert_eq!(
        overview_a.rect.height, 4,
        "frame A: two-section overview is a 4-row panel"
    );

    // Frame B: commits arrive. The same geometry keeps a 30-row pocket, but
    // the compact overview now needs more rows.
    let mut data2 = data.clone();
    data2.git_info = Some(GitInfo {
        branch: "fix/info_fields".into(),
        ahead: 1,
        recent_commits: vec![commit("e4b4d3a", "tui: overview folds commits", 120)],
        ..Default::default()
    });
    let required = calculate_widget_height(WidgetKind::Overview, &data2, overview_a.rect.width, 30);
    assert!(
        required > overview_a.rect.height,
        "frame B: new sections must grow the required overview height"
    );

    let pb = calculate_placements(area, &margins, &data2);
    if let Some(overview_b) = pb.iter().find(|p| p.kind == WidgetKind::Overview) {
        // Path 1: the anchor reflowed to a height that can actually show the
        // (at least compact) overview content.
        let inner = overview_b.rect.height.saturating_sub(2);
        let mut overview_data = data2.clone();
        overview_data.memory_info = None;
        let compact = super::super::info_widget_overview::compute_page_layout(
            &overview_data,
            overview_b.rect.width.saturating_sub(2) as usize,
            inner,
        );
        assert!(
            compact.max_page_height > 0 && compact.max_page_height <= inner,
            "kept overview must fit a page: rect {:?} max_page_height {} inner {}",
            overview_b.rect,
            compact.max_page_height,
            inner
        );
    } else {
        // Path 2: no renderable Overview could be placed, so the mergeable
        // standalone widgets must come back and carry the content.
        assert!(
            pb.iter().any(|p| p.kind == WidgetKind::Commits),
            "frame B: without a placeable overview the commits dock must return, got {:?}",
            pb.iter().map(|p| p.kind).collect::<Vec<_>>()
        );
    }
}

/// Regression (greptile P1, PR 1709): a placed Overview whose pocket fits
/// only the front sections of the compact page must not suppress the
/// standalone fallbacks for the tail sections it truncates away.
///
/// A 10-row margin pocket hosts the Overview; Runtime + Background + Usage
/// rows fill its whole body, so the compact page truncates before the
/// Changes/Commits sections. Before the fix, Phase 2 still suppressed the
/// Commits dock, so a fresh unpushed commit was visible nowhere (another
/// pocket was available for it).
///
/// Expected, phase 1: with a second pocket free, the Commits fallback places
/// into it even though the placed Overview truncates its section away.
/// Expected, phase 2: with no other pocket at all, no dock can place.
#[test]
fn overview_truncated_tail_keeps_fallbacks_and_strip() {
    let _lock = crate::tui::ui::render_state_test_lock();
    use super::{GitInfo, RecentCommit, WidgetKind, calculate_placements};
    use crate::tui::info_widget_overview::section_visibility;
    crate::tui::info_widget::clear_widget_placements_for_tests();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let commit = |hash: &str, subject: &str, ago: i64| RecentCommit {
        hash: hash.into(),
        subject: subject.into(),
        timestamp: now - ago,
        unpushed: true,
        added: None,
        removed: None,
    };

    // Front sections: models (1) + session identity (1) + background
    // summary (1) + tier (1) + usage (label + primary + secondary) +
    // compaction (1) fill the 10-row pocket's 8 body rows exactly, so
    // the tail (Changes) is truncated away.
    let data = super::InfoWidgetData {
        model: Some("gpt-test".to_string()),
        session_name: Some("overview-tail".to_string()),
        provider_name: Some("openai".to_string()),
        service_tier: Some("priority".to_string()),
        background_info: Some(super::BackgroundInfo {
            running_count: 1,
            running_tasks: vec!["bash".to_string()],
            ..Default::default()
        }),
        usage_info: Some(super::UsageInfo {
            provider: super::UsageProvider::Anthropic,
            available: true,
            primary_limit_label: Some("5h".to_string()),
            secondary_limit_label: Some("7d".to_string()),
            ..Default::default()
        }),
        compaction_info: Some(super::CompactionInfo {
            is_compacting: false,
            compacted_messages: 184,
            active_messages: 36,
            summary_chars: 9_800,
            mode: "semantic".into(),
        }),
        git_info: Some(GitInfo {
            branch: "fix/info_fields".into(),
            ahead: 1,
            recent_commits: vec![commit("e4b4d3a", "tui: overview folds commits", 120)],
            ..Default::default()
        }),
        ..Default::default()
    };

    // Right margin: a 10-row pocket (rows 0..10) and a second free pocket
    // (rows 14..24) so the fallbacks have somewhere to place.
    let area = ratatui::layout::Rect::new(0, 0, 120, 30);
    let mut right_widths = vec![0u16; 30];
    for w in right_widths.iter_mut().take(10) {
        *w = 44;
    }
    for w in right_widths.iter_mut().skip(14).take(10) {
        *w = 44;
    }
    let margins = super::Margins {
        right_widths,
        scroll_top: 10,
        ..Default::default()
    };

    let mut placements = Vec::new();
    for _ in 0..3 {
        placements = calculate_placements(area, &margins, &data);
    }

    let overview = placements
        .iter()
        .find(|p| p.kind == WidgetKind::Overview)
        .expect("the overview should anchor in the 10-row pocket");
    let vis = section_visibility(&data, overview.rect);
    assert!(
        !vis.changes,
        "pocket must truncate the tail sections before the fix's scenario, got {:?} for {:?}",
        vis, overview.rect
    );

    // Phase 1 - fallbacks released: with a second pocket free, Commits must
    // place there even though the placed Overview truncates its tail
    // sections. Before the fix it was suppressed and the commit was visible
    // nowhere despite the free pocket.
    assert!(
        placements.iter().any(|p| p.kind == WidgetKind::Commits),
        "the truncated overview must not suppress the Commits dock, got {:?}",
        placements.iter().map(|p| p.kind).collect::<Vec<_>>()
    );

    // Phase 2 - no room anywhere: keep only the single 10-row pocket so no
    // dock can place, and clear the anchors so the truncated Overview cannot
    // linger as one either.
    crate::tui::info_widget::clear_widget_placements_for_tests();
    let mut right_widths = vec![0u16; 30];
    for w in right_widths.iter_mut().take(10) {
        *w = 44;
    }
    let margins = super::Margins {
        right_widths,
        scroll_top: 10,
        ..Default::default()
    };
    let placements = calculate_placements(area, &margins, &data);
    assert!(
        placements.iter().any(|p| p.kind == WidgetKind::Overview),
        "single-pocket frame: the truncated overview keeps its pocket, got {:?}",
        placements.iter().map(|p| p.kind).collect::<Vec<_>>()
    );
    assert!(
        !placements.iter().any(|p| p.kind == WidgetKind::Commits),
        "single-pocket frame: no room for the commits dock, it must not phantom-place"
    );
}

#[test]
fn overview_todos_summary_row_renders_counts_and_gates_on_content() {
    use super::TodosSummary;

    let summary = |total, completed, in_progress, pending, blocked| TodosSummary {
        total,
        completed,
        in_progress,
        pending,
        blocked,
    };

    // No todos: no row, no availability contribution.
    let empty = InfoWidgetData {
        queue_mode: Some(true),
        todos_summary: None,
        ..Default::default()
    };
    let vis = crate::tui::info_widget_overview::section_visibility(&empty, Rect::new(0, 0, 40, 30));
    assert!(!vis.todos);

    // Full row through the real overview render path. Width 60 keeps the
    // 48-char row from truncating before the blocked segment.
    let data = InfoWidgetData {
        queue_mode: Some(true),
        todos_summary: Some(summary(7, 3, 2, 2, 1)),
        ..Default::default()
    };
    assert!(data.has_data_for(WidgetKind::Overview));
    let framed = super::render_overview_framed(&data, Rect::new(0, 0, 60, 30))
        .expect("overview renders with todos + queue");
    let text = lines_text(&framed.all_lines());
    assert!(text.contains("3/7 done (43%)"), "{text}");
    assert!(text.contains("2 doing"), "{text}");
    assert!(text.contains("2 pending"), "{text}");
    assert!(text.contains("1 blocked"), "{text}");

    // Height mirror: exactly one row for the section.
    let vis = crate::tui::info_widget_overview::section_visibility(&data, Rect::new(0, 0, 40, 30));
    assert!(vis.todos, "30-row rect must fit the single todos row");

    // Memory counts: one row whenever any scope has memories, none when
    // the list is empty. One row per active scope, so counts sum the rows.
    let zero = InfoWidgetData {
        queue_mode: Some(true),
        memory_items: Vec::new(),
        ..Default::default()
    };
    assert_eq!(
        crate::tui::info_widget_overview::compact_memory_list_height(&zero),
        0,
        "no memories: no rows"
    );

    let memory = InfoWidgetData {
        queue_mode: Some(true),
        memory_items: vec![
            super::MemoryRow {
                preview: "1".into(),
                scope: super::MemoryScope::Project,
            },
            super::MemoryRow {
                preview: "2".into(),
                scope: super::MemoryScope::Global,
            },
        ],
        ..Default::default()
    };
    assert_eq!(
        crate::tui::info_widget_overview::compact_memory_list_height(&memory),
        1,
        "counts row: exactly one row"
    );
    let framed = super::render_overview_framed(&memory, Rect::new(0, 0, 60, 30))
        .expect("overview renders with memory counts");
    let text = lines_text(&framed.all_lines());
    assert!(text.contains("1 project · 2 global"), "{text}");

    // Single-scope data: only the scope in use appears in the row.
    let project_only = InfoWidgetData {
        queue_mode: Some(true),
        memory_items: vec![super::MemoryRow {
            preview: "3".into(),
            scope: super::MemoryScope::Project,
        }],
        ..Default::default()
    };
    let framed = super::render_overview_framed(&project_only, Rect::new(0, 0, 60, 30))
        .expect("overview renders with project-only memory counts");
    let text = lines_text(&framed.all_lines());
    assert!(text.contains("3 project"), "{text}");
    assert!(!text.contains("global"), "{text}");
}

#[test]
fn overview_swarm_agent_names_rows_render_names_and_cap() {
    let data = InfoWidgetData {
        queue_mode: Some(true),
        swarm_agent_names: vec!["worker-1".into(), "worker-2".into(), "reviewer".into()],
        ..Default::default()
    };
    assert!(data.has_data_for(WidgetKind::Overview));
    let framed = super::render_overview_framed(&data, Rect::new(0, 0, 60, 30))
        .expect("overview renders with swarm agents");
    let text = lines_text(&framed.all_lines());
    assert!(text.contains("worker-1"), "{text}");
    assert!(text.contains("worker-2"), "{text}");
    assert!(text.contains("reviewer"), "{text}");

    // Cap: six name rows plus one "+N more" row.
    let many = InfoWidgetData {
        queue_mode: Some(true),
        swarm_agent_names: (0..9).map(|i| format!("agent-{i}")).collect(),
        ..Default::default()
    };
    let framed = super::render_overview_framed(&many, Rect::new(0, 0, 60, 30))
        .expect("overview renders with many swarm agents");
    let text = lines_text(&framed.all_lines());
    assert!(text.contains("agent-5"), "{text}");
    assert!(text.contains("+3 more"), "{text}");
    assert!(!text.contains("agent-6"), "{text}");

    // No managed agents: no rows, no availability contribution.
    let none = InfoWidgetData {
        queue_mode: Some(true),
        swarm_agent_names: Vec::new(),
        ..Default::default()
    };
    assert!(!none.has_data_for(WidgetKind::Overview));
}

#[test]
fn overview_todo_list_orders_active_first_and_overflows_completed() {
    let todo = |content: &str, status: &str, blocked: bool| TodoRow {
        content: content.to_string(),
        status: status.to_string(),
        blocked,
    };
    // Eight items: two completed, one blocked, one in-progress, four pending.
    // The cap is six rows plus one `+N more`, so the completed items must be
    // the ones pushed into the overflow row.
    let mut items = vec![
        todo("done-early", "completed", false),
        todo("pending-1", "pending", false),
        todo("done-late", "completed", false),
        todo("doing", "in_progress", false),
        todo("blocked", "pending", true),
        todo("pending-2", "pending", false),
        todo("pending-3", "pending", false),
        todo("pending-4", "pending", false),
    ];
    let data = InfoWidgetData {
        todos_items: items.clone(),
        ..Default::default()
    };
    let text = lines_text_concat(&render_todo_list(&data, 40));
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(lines.len(), 7, "six rows plus overflow: {text}");
    assert!(lines[0].contains("blocked"), "{text}");
    assert!(lines[1].contains("doing"), "{text}");
    for line in &lines[..6] {
        assert!(
            !line.contains("done-"),
            "completed leaked into visible rows: {text}"
        );
    }
    assert!(lines[6].contains("+2 more"), "{text}");
    // Stable within a rank: original order preserved among same-status items.
    items.reverse();
    let data = InfoWidgetData {
        todos_items: items,
        ..Default::default()
    };
    let reversed = lines_text_concat(&render_todo_list(&data, 40));
    let reversed_lines: Vec<&str> = reversed.split('\n').collect();
    assert!(reversed_lines[0].contains("blocked"), "{reversed}");
    assert!(reversed_lines[1].contains("doing"), "{reversed}");
}

#[test]
fn cost_based_usage_row_carries_session_tokens_and_tok_s_without_a_spend_row() {
    // Cost-based usage row already renders cost + tokens in/out; the session
    // avg tok/s rides the same row, and the Overview drops its separate spend
    // row so the tokens fields appear exactly once.
    let info = UsageInfo {
        provider: UsageProvider::CostBased,
        input_tokens: 12_000,
        output_tokens: 3_400,
        total_cost: 0.0421,
        available: true,
        ..Default::default()
    };
    let lines = render_usage_compact(&info, 60, false, Some(42.0));
    assert_eq!(lines.len(), 1);
    let text = lines_text_concat(&lines);
    assert!(
        text.contains("$0.0421 · 12.0K in + 3.4K out · 42 avg tok/s"),
        "{text}"
    );
    assert!(unicode_width::UnicodeWidthStr::width(text.as_str()) <= 60);

    // Narrow width: the tok/s suffix drops instead of wrapping mid-word.
    let narrow = render_usage_compact(&info, 30, false, Some(42.0));
    assert_eq!(narrow.len(), 1);
    let narrow_text = lines_text_concat(&narrow);
    assert!(
        narrow_text.contains("$0.0421 · 12.0K in + 3.4K out"),
        "{narrow_text}"
    );
    assert!(!narrow_text.contains("tok/s"), "{narrow_text}");

    // And the Overview height/render agree: the spend row reserves nothing
    // when the cost-based usage row carries the facts.
    let data = InfoWidgetData {
        usage_info: Some(info),
        session_input_tokens: Some(12_000),
        session_output_tokens: Some(3_400),
        avg_tokens_per_second: Some(42.0),
        ..Default::default()
    };
    assert!(crate::tui::info_widget_overview::usage_carries_session_spend(&data));
    assert_eq!(
        crate::tui::info_widget_overview::compact_session_usage_height(&data),
        0
    );

    // Without usage info the spend row still renders on its own.
    let fallback = InfoWidgetData {
        session_input_tokens: Some(12_000),
        session_output_tokens: Some(3_400),
        ..Default::default()
    };
    assert_eq!(
        crate::tui::info_widget_overview::compact_session_usage_height(&fallback),
        1
    );
}
