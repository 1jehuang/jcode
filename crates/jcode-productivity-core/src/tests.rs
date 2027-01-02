use crate::model::SessionSummary;
use crate::{render_markdown, render_png, render_svg, report_from_summaries};
use serde_json::json;
use std::collections::BTreeMap;

fn snapshot(messages: serde_json::Value) -> SessionSummary {
    let bytes =
        serde_json::to_vec(&json!({"model":"unrelated-model", "messages":messages})).unwrap();
    crate::scan::parse_session(&bytes).unwrap()
}

#[test]
fn productivity_counts_mixed_prompts_once_across_cached_snapshots() {
    let s = snapshot(json!([
        {"role":"user", "token_usage":{"input_tokens":500,"output_tokens":400}},
        {"role":"assistant", "token_usage":{"input_tokens":100,"output_tokens":7,
            "prompt_tokens":100,"cache_read_input_tokens":60,"cache_creation_input_tokens":10}},
        {"role":"assistant", "token_usage":{"input_tokens":30,"output_tokens":3,
            "prompt_tokens":100,"cache_read_input_tokens":60,"cache_creation_input_tokens":10}}
    ]));
    let cached = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    let r = report_from_summaries(vec![cached]);
    assert!(r.token_usage_complete && r.cache_reads_complete);
    assert_eq!(
        (r.input_tokens, r.prompt_tokens, r.output_tokens),
        (130, 200, 10)
    );
    assert_eq!((r.cache_read_tokens, r.cache_creation_tokens), (120, 20));
    assert!(render_markdown(&r).contains("Tokens out / in | 10 / 200 |"));
    let svg = render_svg(&r);
    assert!(svg.contains(">200</text>") && !svg.contains("(partial)"));
}

#[test]
fn productivity_omitted_responses_only_count_for_surviving_anchors() {
    let known = snapshot(json!([{"role":"assistant", "token_usage":{
        "input_tokens":20,"output_tokens":3,"prompt_tokens":20,"cache_read_input_tokens":10
    }}]));
    for (anchor, complete) in [("gone", true), ("prompt", false)] {
        let bytes = serde_json::to_vec(&json!({
            "omitted_response_after":[anchor], "messages":[{"role":"user", "id":"prompt"}]
        }))
        .unwrap();
        let partial = crate::scan::parse_session(&bytes).unwrap();
        let cached = serde_json::from_slice(&serde_json::to_vec(&partial).unwrap()).unwrap();
        let report = report_from_summaries(vec![known.clone(), cached]);
        assert_eq!(report.assistant_messages, 1);
        assert_eq!((report.prompt_tokens, report.output_tokens), (20, 3));
        assert_eq!(report.token_usage_complete, complete);
        assert_eq!(report.cache_reads_complete, complete);
    }
}

#[test]
fn productivity_incomplete_rows_keep_observations_and_mark_both_renderers() {
    let known = snapshot(json!([{"role":"assistant", "token_usage":{
        "input_tokens":20,"output_tokens":3,"prompt_tokens":20,"cache_read_input_tokens":10
    }}]));
    for (usage, prompt, output) in [
        (json!(null), 0, 0),
        (
            json!({"input_tokens":0,"output_tokens":5,"partial":true}),
            0,
            5,
        ),
        (
            json!({"input_tokens":7,"output_tokens":4,"response_only":true}),
            7,
            4,
        ),
        (json!({"input_tokens":11}), 11, 0),
        (json!({"output_tokens":2}), 0, 2),
        (
            json!({"input_tokens":50,"output_tokens":2,"cache_read_input_tokens":30}),
            50,
            2,
        ),
        (
            json!({"input_tokens":5,"output_tokens":1,"cache_read_input_tokens":30,
            "cache_creation_input_tokens":10}),
            40,
            1,
        ),
    ] {
        let other = snapshot(json!([{"role":"assistant","token_usage":usage}]));
        let r = report_from_summaries(vec![known.clone(), other]);
        assert!(!r.token_usage_complete && !r.cache_reads_complete);
        assert_eq!(
            (r.prompt_tokens, r.output_tokens),
            (20 + prompt, 3 + output)
        );
        let md = render_markdown(&r);
        assert!(md.contains("Tokens out / in (partial)"));
        assert!(md.contains("Cache reads (partial)"));
        let svg = render_svg(&r);
        assert!(svg.contains("Tokens in (partial)") && svg.contains("Tokens out (partial)"));
        assert!(svg.contains("Cache reads (partial)"));
    }
}

#[test]
fn productivity_missing_usage_differs_from_reported_zero() {
    let missing = snapshot(json!([{"role":"assistant"}]));
    let r = report_from_summaries(vec![missing]);
    assert!(render_markdown(&r).contains("n/a / n/a"));
    assert!(render_svg(&r).contains(">n/a</text>"));
    let zero =
        snapshot(json!([{"role":"assistant","token_usage":{"input_tokens":0,"output_tokens":0}}]));
    let md = render_markdown(&report_from_summaries(vec![zero]));
    assert!(md.contains("Tokens out / in | 0 / 0 |"));
    assert!(md.contains("Cache reads (partial) | n/a |"));
}

#[test]
fn productivity_token_overflow_saturates_and_marks_coverage_incomplete() {
    let row = |n: u64| {
        json!({"role":"assistant","token_usage":{
            "prompt_tokens":n, "input_tokens":n, "output_tokens":n, "cache_read_input_tokens":n
        }})
    };
    for summaries in [
        vec![snapshot(json!([row(u64::MAX), row(1)]))],
        vec![snapshot(json!([row(u64::MAX)])), snapshot(json!([row(1)]))],
    ] {
        let r = report_from_summaries(summaries);
        assert!(!r.token_usage_complete && !r.cache_reads_complete);
        assert_eq!(
            [
                r.input_tokens,
                r.prompt_tokens,
                r.output_tokens,
                r.cache_read_tokens
            ],
            [u64::MAX; 4]
        );
    }
}

fn summary(project: &str, user: u32, asst: u32, tools: &[(&str, u32)]) -> SessionSummary {
    let mut t = BTreeMap::new();
    for (k, v) in tools {
        t.insert(k.to_string(), *v);
    }
    SessionSummary {
        project: Some(project.to_string()),
        working_dir: Some(format!("/home/u/{project}")),
        provider_key: Some("openai".to_string()),
        model: Some("gpt-5.5".to_string()),
        user_msgs: user,
        assistant_msgs: asst,
        user_chars: (user as u64) * 50,
        assistant_chars: (asst as u64) * 200,
        tools: t,
        input_tokens: 1000,
        output_tokens: 500,
        cache_read_tokens: 2000,
        active_dates: vec!["2026-06-01".to_string(), "2026-06-02".to_string()],
        ..Default::default()
    }
}

#[test]
fn aggregates_basic_totals() {
    let summaries = vec![
        summary("alpha", 3, 3, &[("read", 5), ("edit", 2), ("bash", 4)]),
        summary("alpha", 2, 2, &[("read", 1), ("apply_patch", 3)]),
        summary("beta", 5, 5, &[("agentgrep", 7), ("browser", 1)]),
    ];
    let r = report_from_summaries(summaries);

    assert_eq!(r.total_sessions, 3);
    assert_eq!(r.user_prompts, 10);
    assert_eq!(r.assistant_messages, 10);
    // read 6 + edit 2 + bash 4 + apply_patch 3 + agentgrep 7 + browser 1 = 23
    assert_eq!(r.total_tool_calls, 23);
    // edit 2 + apply_patch 3 = 5
    assert_eq!(r.code_edits, 5);
    assert_eq!(r.commands_run, 4);
    assert_eq!(r.searches, 7);
    assert_eq!(r.web_actions, 1);
    assert_eq!(r.distinct_projects, 2);
    assert!(r.power_score > 0);
    assert!(!r.archetype.is_empty());
}

#[test]
fn top_lists_sorted_desc() {
    let summaries = vec![
        summary("alpha", 1, 1, &[("read", 10)]),
        summary("alpha", 1, 1, &[("read", 5)]),
        summary("gamma", 1, 1, &[("bash", 1)]),
    ];
    let r = report_from_summaries(summaries);
    assert_eq!(r.top_projects.first().unwrap().name, "alpha");
    assert_eq!(r.top_projects.first().unwrap().count, 2);
    assert_eq!(r.top_tools.first().unwrap().name, "read");
    assert_eq!(r.top_tools.first().unwrap().count, 15);
}

#[test]
fn streaks_and_active_days_dedup() {
    let mut s = summary("alpha", 1, 1, &[("read", 1)]);
    s.active_dates = vec![
        "2026-05-10".to_string(),
        "2026-05-11".to_string(),
        "2026-05-12".to_string(),
        "2026-05-20".to_string(),
    ];
    let r = report_from_summaries(vec![s]);
    assert_eq!(r.active_days, 4);
    assert_eq!(r.longest_streak, 3);
    assert_eq!(r.first_day.as_deref(), Some("2026-05-10"));
    assert_eq!(r.last_day.as_deref(), Some("2026-05-20"));
}

#[test]
fn renders_markdown_and_png() {
    let summaries = vec![summary(
        "alpha",
        4,
        4,
        &[("read", 5), ("edit", 3), ("bash", 2)],
    )];
    let r = report_from_summaries(summaries);

    let md = render_markdown(&r);
    assert!(md.contains("Productivity Report"));
    assert!(md.contains("Power Score"));

    let svg = render_svg(&r);
    assert!(svg.starts_with("<svg"));
    assert!(svg.contains("</text>"));

    // PNG rendering depends on system fonts; ensure it produces a valid PNG.
    let png = render_png(&r).expect("png render");
    assert!(png.len() > 1000, "png too small: {}", png.len());
    assert_eq!(&png[1..4], b"PNG");
}

#[test]
fn empty_report_is_safe() {
    let r = report_from_summaries(vec![]);
    assert_eq!(r.total_sessions, 0);
    let md = render_markdown(&r);
    assert!(md.contains("Productivity Report"));
    let png = render_png(&r).expect("png render");
    assert_eq!(&png[1..4], b"PNG");
}
