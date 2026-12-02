use super::*;
use crate::message::{ContentBlock, Role};
use crate::session::{Session, StoredDisplayRole};
use chrono::Duration;
use serde_json::json;
use std::path::Path;
use std::time::Instant;

fn with_temp_home<T>(f: impl FnOnce(&Path) -> T) -> T {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("create temp dir");
    let previous_home = std::env::var("JCODE_HOME").ok();
    crate::env::set_var("JCODE_HOME", temp.path());
    std::fs::create_dir_all(temp.path().join("sessions")).expect("create sessions dir");

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(temp.path())));

    if let Some(previous_home) = previous_home {
        crate::env::set_var("JCODE_HOME", previous_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }

    result.unwrap_or_else(|payload| std::panic::resume_unwind(payload))
}

fn text(text: &str) -> ContentBlock {
    ContentBlock::Text {
        text: text.to_string(),
        cache_control: None,
    }
}

fn save_test_session(id: &str, messages: Vec<(Role, Vec<ContentBlock>)>) -> Session {
    let mut session = Session::create_with_id(id.to_string(), None, None);
    session.short_name = Some(format!("short-{id}"));
    session.working_dir = Some("/tmp/project".to_string());
    for (role, content) in messages {
        session.add_message(role, content);
    }
    session.save().expect("save test session");
    session
}

fn run_report(home: &Path, query: &str, options: &SearchOptions) -> SearchReport {
    search_sessions_blocking(
        &home.join("sessions"),
        &QueryProfile::new(query),
        options,
        "test-log-session",
    )
    .expect("search succeeds")
}

fn run_search(home: &Path, query: &str, options: &SearchOptions) -> Vec<SearchResult> {
    run_report(home, query, options).results
}

#[test]
fn token_overlap_matches_when_exact_phrase_is_absent() {
    with_temp_home(|home| {
        save_test_session(
            "airpods-session",
            vec![(
                Role::Assistant,
                vec![text(
                    "Try reconnecting your AirPods after the Bluetooth audio drops.",
                )],
            )],
        );

        let options = SearchOptions::for_test("current-session");
        let results = run_search(home, "airpods reconnect bluetooth", &options);

        assert!(!results.is_empty(), "expected token-overlap match");
        assert!(results[0].snippet.to_lowercase().contains("airpods"));
        assert_eq!(results[0].kind, SearchResultKind::Message);
        assert_eq!(results[0].message_index, Some(0));
    });
}

#[test]
fn tool_use_input_is_hidden_by_default_and_searchable_when_requested() {
    with_temp_home(|home| {
        save_test_session(
            "tool-session",
            vec![(
                Role::Assistant,
                vec![ContentBlock::ToolUse {
                    id: "tool-1".to_string(),
                    name: "websearch".to_string(),
                    input: json!({
                        "query": "best time post hackernews visibility upvotes"
                    }),
                    thought_signature: None,
                }],
            )],
        );

        let options = SearchOptions::for_test("current-session");
        let hidden_results = run_search(home, "hackernews visibility upvotes", &options);
        assert!(
            hidden_results.is_empty(),
            "tool-only messages should be hidden by default"
        );

        let mut options = SearchOptions::for_test("current-session");
        options.include_tools = true;
        let results = run_search(home, "hackernews visibility upvotes", &options);
        assert!(!results.is_empty(), "expected tool input match");
        assert!(results[0].snippet.to_lowercase().contains("hackernews"));
    });
}

#[test]
fn tool_intents_are_searchable_by_default_without_raw_arguments() {
    with_temp_home(|home| {
        save_test_session(
            "todo-intent-session",
            vec![(
                Role::Assistant,
                vec![ContentBlock::ToolUse {
                    id: "todo-1".to_string(),
                    name: "todo".to_string(),
                    input: json!({
                        "intent": "Investigate marmalade synchronization",
                        "plan": {"user_intention": "hiddenrawneedle"}
                    }),
                    thought_signature: None,
                }],
            )],
        );
        let options = SearchOptions::for_test("current-session");
        let results = run_search(home, "marmalade synchronization", &options);
        assert_eq!(results.len(), 1);
        assert!(results[0].snippet.contains("marmalade"));
        assert!(!results[0].snippet.contains("hiddenrawneedle"));
        assert!(run_search(home, "hiddenrawneedle", &options).is_empty());
    });
}

#[test]
fn todo_task_names_and_descriptions_are_searchable_by_default() {
    with_temp_home(|home| {
        let inputs = [
            json!({"phases": [{"lanes": [{"items": [{"name": "plannameprobe", "description": "plandescriptionprobe", "priority": "hiddenpriorityprobe"}]}]}]}),
            json!({"add": [{"name": "addnameprobe", "description": "adddescriptionprobe"}]}),
            json!({"update": [{"name": "updatenameprobe", "rename_to": "renamednameprobe", "description": "updatedescriptionprobe"}]}),
        ];
        save_test_session(
            "todo-tasks-session",
            inputs
                .into_iter()
                .enumerate()
                .map(|(i, input)| {
                    (
                        Role::Assistant,
                        vec![ContentBlock::ToolUse {
                            id: format!("todo-{i}"),
                            name: "todo".to_string(),
                            input,
                            thought_signature: None,
                        }],
                    )
                })
                .collect(),
        );
        let options = SearchOptions::for_test("current-session");
        for query in [
            "plannameprobe",
            "plandescriptionprobe",
            "addnameprobe",
            "adddescriptionprobe",
            "updatenameprobe",
            "renamednameprobe",
            "updatedescriptionprobe",
        ] {
            let results = run_search(home, query, &options);
            assert_eq!(results.len(), 1, "expected default match for {query}");
            assert!(results[0].snippet.contains(query));
        }
        assert!(run_search(home, "hiddenpriorityprobe", &options).is_empty());
        let mut raw_options = options;
        raw_options.include_tools = true;
        assert_eq!(
            run_search(home, "hiddenpriorityprobe", &raw_options).len(),
            1
        );
    });
}

#[test]
fn journal_entries_are_searchable() {
    with_temp_home(|home| {
        let mut session = Session::create_with_id("journal-session".to_string(), None, None);
        session.short_name = Some("journal-test".to_string());
        session.working_dir = Some("/tmp/project".to_string());
        session.add_message(Role::User, vec![text("snapshot-only baseline message")]);
        session.save().expect("save snapshot");
        session.add_message(
            Role::Assistant,
            vec![text(
                "journal-only-needle appears after the snapshot checkpoint",
            )],
        );
        session.save().expect("append journal entry");

        let snapshot = std::fs::read_to_string(home.join("sessions/journal-session.json"))
            .expect("read snapshot");
        assert!(
            !snapshot.contains("journal-only-needle"),
            "test should prove the hit lives only in the journal"
        );

        let options = SearchOptions::for_test("current-session");
        let results = run_search(home, "journal-only-needle", &options);
        assert!(!results.is_empty(), "expected journal-backed match");
        assert_eq!(results[0].message_index, Some(1));
    });
}

#[test]
fn empty_sessions_dir_returns_no_results_instead_of_panicking() {
    with_temp_home(|home| {
        let options = SearchOptions::for_test("current-session");
        let results = run_search(home, "anything distinctive", &options);
        assert!(results.is_empty());
    });
}

#[test]
fn timestamped_session_collection_respects_recent_limit_without_mtime_stat() {
    with_temp_home(|home| {
        save_test_session(
            "session_1760000000000_old",
            vec![(Role::User, vec![text("old-needle")])],
        );
        save_test_session(
            "session_1760000001000_mid",
            vec![(Role::User, vec![text("mid-needle")])],
        );
        save_test_session(
            "session_1760000002000_new",
            vec![(Role::User, vec![text("new-needle")])],
        );

        let collection = collect_session_files(&home.join("sessions"), 2).expect("collect files");
        assert!(collection.truncated);
        let ids = collection
            .files
            .iter()
            .map(|candidate| candidate.session_id_hint.as_str())
            .collect::<Vec<_>>();

        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&"session_1760000002000_new"));
        assert!(ids.contains(&"session_1760000001000_mid"));
        assert!(!ids.contains(&"session_1760000000000_old"));
    });
}

#[test]
#[ignore = "local performance benchmark over the real ~/.jcode session corpus"]
fn bench_real_session_search_corpus() {
    if std::env::var("JCODE_SESSION_SEARCH_BENCH_REAL")
        .ok()
        .as_deref()
        != Some("1")
    {
        eprintln!("set JCODE_SESSION_SEARCH_BENCH_REAL=1 to run against the real session corpus");
        return;
    }

    let sessions_dir = crate::storage::jcode_dir()
        .expect("jcode dir")
        .join("sessions");
    let mut options = SearchOptions::for_test("benchmark-current-session");
    options.include_external = false;
    options.max_scan_sessions = 1000;

    for query in ["session_search", "optimization", "nonexistentneedle123"] {
        let start = Instant::now();
        let report = search_sessions_blocking(
            &sessions_dir,
            &QueryProfile::new(query),
            &options,
            "benchmark-log-session",
        )
        .expect("search succeeds");
        eprintln!(
            "BENCH query={query} elapsed_ms={} scanned={} candidates={} results={} truncated={}",
            start.elapsed().as_millis(),
            report.scanned_jcode_sessions,
            report.candidate_jcode_sessions,
            report.results.len(),
            report.truncated
        );
    }

    // Repeat with external sources included; on real machines the external
    // stores (codex/claude/etc.) are the dominant IO cost.
    options.include_external = true;
    for query in ["session_search", "nonexistentneedle123"] {
        let start = Instant::now();
        let report = search_sessions_blocking(
            &sessions_dir,
            &QueryProfile::new(query),
            &options,
            "benchmark-log-session",
        )
        .expect("search succeeds");
        eprintln!(
            "BENCH_EXTERNAL query={query} elapsed_ms={} scanned_jcode={} scanned_external={} sources={:?} results={} truncated={}",
            start.elapsed().as_millis(),
            report.scanned_jcode_sessions,
            report.scanned_external_sessions,
            report.external_sources,
            report.results.len(),
            report.truncated
        );
    }
}

#[test]
fn stop_word_only_query_is_not_actionable() {
    with_temp_home(|home| {
        save_test_session(
            "generic-session",
            vec![(
                Role::User,
                vec![text("This message should never be returned.")],
            )],
        );

        let query = QueryProfile::new("the and of");
        assert!(!query.is_actionable());

        let options = SearchOptions::for_test("current-session");
        let results =
            search_sessions_blocking(&home.join("sessions"), &query, &options, "test-log-session")
                .expect("search succeeds");
        assert!(results.results.is_empty());
    });
}

#[test]
fn current_session_is_excluded_by_default_but_can_be_included() {
    with_temp_home(|home| {
        save_test_session(
            "current-session",
            vec![(Role::User, vec![text("current-only-needle")])],
        );

        let options = SearchOptions::for_test("current-session");
        assert!(run_search(home, "current-only-needle", &options).is_empty());

        let mut options = SearchOptions::for_test("current-session");
        options.include_current = true;
        let results = run_search(home, "current-only-needle", &options);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].session_id, "current-session");
    });
}

#[test]
fn metadata_is_searchable_and_returned_with_locator() {
    with_temp_home(|home| {
        let mut session = save_test_session(
            "metadata-session",
            vec![(Role::User, vec![text("ordinary content without the label")])],
        );
        session.short_name = Some("pegasus".to_string());
        session.title = Some("Saved architecture discussion".to_string());
        session.save_label = Some("project-pegasus".to_string());
        session.save().expect("save metadata update");

        let options = SearchOptions::for_test("current-session");
        let results = run_search(home, "project-pegasus", &options);
        assert!(!results.is_empty(), "metadata should be searchable");
        assert_eq!(results[0].kind, SearchResultKind::Metadata);
        assert_eq!(results[0].message_index, None);
        assert!(results[0].snippet.contains("Save label: project-pegasus"));
    });
}

#[test]
fn session_search_prefers_todo_plan_title_over_prompt_title() {
    with_temp_home(|home| {
        let mut session = save_test_session(
            "todo-title-session",
            vec![(
                Role::User,
                vec![text("tel lme baotu os architecutre unique-needle-xyz")],
            )],
        );
        session.save().expect("save session");
        assert!(
            session
                .title
                .as_deref()
                .is_some_and(|t| t.contains("tel lme baotu")),
            "expected prompt fallback title"
        );

        let plan = crate::todo::TodoPlan {
            title: Some("Bootstrap rust-kernel Repository".to_string()),
            user_intention: Some("Scaffold a Rust framekernel".to_string()),
            ..Default::default()
        };
        crate::todo::save_plan(&session.id, &plan).expect("save todo plan");

        let options = SearchOptions::for_test("current-session");
        let results = run_search(home, "unique-needle-xyz", &options);
        assert_eq!(results.len(), 1);
        assert_eq!(
            results[0].title.as_deref(),
            Some("Bootstrap rust-kernel Repository")
        );

        // Metadata hits should render the todo plan title as Title:.
        let meta_results = run_search(home, "todo-title-session", &options);
        assert!(
            meta_results
                .iter()
                .any(|r| r.kind == SearchResultKind::Metadata
                    && r.title.as_deref() == Some("Bootstrap rust-kernel Repository")
                    && r.snippet
                        .contains("Title: Bootstrap rust-kernel Repository")),
            "expected todo plan title in metadata snippet"
        );

        // Explicit custom_title still takes precedence over todo plan title.
        session.custom_title = Some("Explicit Custom Name".to_string());
        session.save().expect("save custom title");
        let custom_results = run_search(home, "unique-needle-xyz", &options);
        assert_eq!(
            custom_results[0].title.as_deref(),
            Some("Explicit Custom Name")
        );
    });
}

#[test]
fn system_reminders_are_hidden_by_default_and_opt_in_searchable() {
    with_temp_home(|home| {
        let mut session = Session::create_with_id("system-session".to_string(), None, None);
        session.working_dir = Some("/tmp/project".to_string());
        session.add_message(
            Role::User,
            vec![text(
                "<system-reminder>\nsecret-system-needle\n</system-reminder>",
            )],
        );
        session.add_message_with_display_role(
            Role::Assistant,
            vec![text("display-role-needle")],
            Some(StoredDisplayRole::System),
        );
        // Only hidden messages here, so bypass the untouched-session gate
        // (783c979a0) to exercise search over persisted hidden content.
        session.save_prepared().expect("save system session");

        let options = SearchOptions::for_test("current-session");
        assert!(run_search(home, "secret-system-needle", &options).is_empty());
        assert!(run_search(home, "display-role-needle", &options).is_empty());

        let mut options = SearchOptions::for_test("current-session");
        options.include_system = true;
        assert!(!run_search(home, "secret-system-needle", &options).is_empty());
        assert!(!run_search(home, "display-role-needle", &options).is_empty());
    });
}

#[test]
fn working_dir_filter_is_case_insensitive_and_prefix_based() {
    with_temp_home(|home| {
        let mut session = save_test_session(
            "dir-session",
            vec![(Role::Assistant, vec![text("directory-filter-needle")])],
        );
        session.working_dir = Some("/tmp/Project/Subdir".to_string());
        session.save().expect("save working dir update");

        let mut options = SearchOptions::for_test("current-session");
        options.working_dir_filter = Some("/TMP/project".to_string());
        let results = run_search(home, "directory-filter-needle", &options);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].session_id, "dir-session");
    });
}

#[test]
fn results_are_grouped_by_session_by_default() {
    with_temp_home(|home| {
        save_test_session(
            "many-hit-session",
            vec![
                (Role::User, vec![text("duplicate-needle alpha")]),
                (Role::Assistant, vec![text("duplicate-needle beta")]),
            ],
        );
        save_test_session(
            "single-hit-session",
            vec![(Role::User, vec![text("duplicate-needle gamma")])],
        );

        let mut options = SearchOptions::for_test("current-session");
        options.limit = 10;
        let results = run_search(home, "duplicate-needle", &options);
        let many_count = results
            .iter()
            .filter(|result| result.session_id == "many-hit-session")
            .count();
        assert_eq!(many_count, 1, "default max_per_session should be 1");
        assert_eq!(results.len(), 2);
    });
}

#[test]
fn formatter_emits_stable_locators_and_safe_code_fences() {
    with_temp_home(|home| {
        save_test_session(
            "format-session",
            vec![(
                Role::Assistant,
                vec![text("format-needle with a markdown fence ``` inside")],
            )],
        );

        let options = SearchOptions::for_test("current-session");
        let report = run_report(home, "format-needle", &options);
        let output = format_results("format-needle", &report, &options);
        assert!(output.contains("Session ID: `format-session`"));
        assert!(output.contains("Match: message #1"));
        assert!(
            output.contains("````text"),
            "fence should grow when snippet contains ```"
        );
    });
}

#[test]
fn filters_cover_role_provider_model_flags_and_dates() {
    with_temp_home(|home| {
        let mut session = save_test_session(
            "filter-session",
            vec![
                (Role::User, vec![text("filterable-needle from the user")]),
                (
                    Role::Assistant,
                    vec![text("filterable-needle from the assistant")],
                ),
            ],
        );
        session.provider_key = Some("anthropic".to_string());
        session.model = Some("claude-sonnet-4".to_string());
        session.saved = true;
        session.is_debug = true;
        session.is_canary = true;
        session.save().expect("save filter metadata");

        let mut options = SearchOptions::for_test("current-session");
        options.limit = 10;
        options.max_per_session = 10;
        options.role_filter = Some(RoleFilter::User);
        let results = run_search(home, "filterable-needle", &options);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].role, "user");

        options.role_filter = Some(RoleFilter::Assistant);
        let results = run_search(home, "filterable-needle", &options);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].role, "assistant");

        options.role_filter = None;
        options.provider_filter = Some("anthropic".to_string());
        options.model_filter = Some("sonnet".to_string());
        options.saved_filter = Some(true);
        options.debug_filter = Some(true);
        options.canary_filter = Some(true);
        options.before = Some(Utc::now() + Duration::days(1));
        assert!(!run_search(home, "filterable-needle", &options).is_empty());

        options.model_filter = Some("nonexistent-model".to_string());
        assert!(run_search(home, "filterable-needle", &options).is_empty());

        options.model_filter = Some("sonnet".to_string());
        options.saved_filter = Some(false);
        assert!(run_search(home, "filterable-needle", &options).is_empty());

        options.saved_filter = Some(true);
        options.after = Some(Utc::now() + Duration::days(1));
        assert!(run_search(home, "filterable-needle", &options).is_empty());
    });
}

#[test]
fn role_all_searches_user_assistant_and_metadata() {
    with_temp_home(|home| {
        let mut session = save_test_session(
            "role-all-session",
            vec![
                (Role::User, vec![text("shared-needle from the user")]),
                (
                    Role::Assistant,
                    vec![text("shared-needle from the assistant")],
                ),
            ],
        );
        session.save_label = Some("shared-needle metadata".to_string());
        session.save().expect("save metadata update");

        let mut options = SearchOptions::for_test("current-session");
        options.limit = 10;
        options.max_per_session = 10;
        options.role_filter = parse_role_filter(Some("all")).expect("parse all role");

        let results = run_search(home, "shared-needle", &options);
        let roles = results
            .iter()
            .map(|result| result.role.as_str())
            .collect::<Vec<_>>();
        assert!(roles.contains(&"user"), "all should include user messages");
        assert!(
            roles.contains(&"assistant"),
            "all should include assistant messages"
        );
        assert!(roles.contains(&"metadata"), "all should include metadata");

        options.role_filter = Some(RoleFilter::User);
        let user_results = run_search(home, "shared-needle", &options);
        assert_eq!(user_results.len(), 1);
        assert_eq!(user_results[0].role, "user");
    });
}

#[test]
fn role_parser_accepts_all_as_default_all_roles_filter() {
    assert_eq!(parse_role_filter(None).unwrap(), None);
    assert_eq!(parse_role_filter(Some("all")).unwrap(), None);
    assert_eq!(parse_role_filter(Some(" ALL ")).unwrap(), None);
    assert_eq!(
        parse_role_filter(Some("assistant")).unwrap(),
        Some(RoleFilter::Assistant)
    );
    let err = parse_role_filter(Some("browser")).expect_err("invalid role should fail");
    assert!(err.contains("all, user, assistant, or metadata"));
}

#[test]
fn context_expansion_returns_neighboring_messages_without_matching_hit() {
    with_temp_home(|home| {
        save_test_session(
            "context-session",
            vec![
                (Role::User, vec![text("context-before-line")]),
                (Role::Assistant, vec![text("context-hit-needle")]),
                (Role::User, vec![text("context-after-line")]),
            ],
        );

        let mut options = SearchOptions::for_test("current-session");
        options.context_before = 1;
        options.context_after = 1;
        let results = run_search(home, "context-hit-needle", &options);

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].message_index, Some(1));
        assert_eq!(results[0].context.len(), 2);
        assert!(results[0].context[0].text.contains("context-before-line"));
        assert!(results[0].context[1].text.contains("context-after-line"));
    });
}

#[test]
fn external_codex_sessions_are_searchable_without_jcode_session_dir() {
    with_temp_home(|home| {
        let codex_dir = home.join("external/.codex/sessions/2026/05/01");
        std::fs::create_dir_all(&codex_dir).expect("create codex dir");
        let lines = [
            json!({
                "type": "session_meta",
                "payload": {
                    "id": "codex-test",
                    "timestamp": "2026-05-01T00:00:00Z",
                    "cwd": "/tmp/external-project"
                }
            }),
            json!({
                "type": "message",
                "id": "m1",
                "role": "user",
                "timestamp": "2026-05-01T00:01:00Z",
                "content": [{"type": "input_text", "text": "external before context"}]
            }),
            json!({
                "type": "message",
                "id": "m2",
                "role": "assistant",
                "timestamp": "2026-05-01T00:02:00Z",
                "content": [{"type": "output_text", "text": "external-codex-needle answer"}]
            }),
            json!({
                "type": "message",
                "id": "m3",
                "role": "user",
                "timestamp": "2026-05-01T00:03:00Z",
                "content": [{"type": "input_text", "text": "external after context"}]
            }),
        ];
        let body = lines
            .iter()
            .map(|line| serde_json::to_string(line).expect("serialize codex line"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(codex_dir.join("codex-test.jsonl"), body).expect("write codex jsonl");
        std::fs::remove_dir_all(home.join("sessions")).expect("remove jcode sessions dir");

        let mut options = SearchOptions::for_test("current-session");
        options.source_filter = Some("codex".to_string());
        options.context_before = 1;
        options.context_after = 1;
        let report = run_report(home, "external-codex-needle", &options);

        assert_eq!(report.scanned_jcode_sessions, 0);
        assert!(report.scanned_external_sessions >= 1);
        assert_eq!(report.external_sources, vec!["codex"]);
        assert_eq!(report.results.len(), 1);
        let result = &report.results[0];
        assert_eq!(result.source, "codex");
        assert_eq!(result.session_id, "codex:codex-test");
        assert_eq!(result.working_dir.as_deref(), Some("/tmp/external-project"));
        assert_eq!(result.message_id.as_deref(), Some("m2"));
        assert!(
            result
                .context
                .iter()
                .any(|line| line.text.contains("external before context"))
        );
        assert!(
            result
                .context
                .iter()
                .any(|line| line.text.contains("external after context"))
        );
    });
}

#[test]
fn external_cursor_sessions_are_searchable_without_jcode_session_dir() {
    with_temp_home(|home| {
        let session_id = "11111111-2222-3333-4444-555555555555";
        let cursor_dir = home.join(format!(
            "external/.cursor/projects/tmp-proj/agent-transcripts/{session_id}"
        ));
        std::fs::create_dir_all(&cursor_dir).expect("create cursor dir");
        let lines = [
            json!({
                "role": "user",
                "message": {"content": [{"type": "text", "text": "cursor before context"}]}
            }),
            json!({
                "role": "assistant",
                "message": {"content": [{"type": "text", "text": "external-cursor-needle answer"}]}
            }),
            json!({
                "role": "user",
                "message": {"content": [{"type": "text", "text": "cursor after context"}]}
            }),
        ];
        let body = lines
            .iter()
            .map(|line| serde_json::to_string(line).expect("serialize cursor line"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(cursor_dir.join(format!("{session_id}.jsonl")), body)
            .expect("write cursor jsonl");
        std::fs::remove_dir_all(home.join("sessions")).expect("remove jcode sessions dir");

        let mut options = SearchOptions::for_test("current-session");
        options.source_filter = Some("cursor".to_string());
        let report = run_report(home, "external-cursor-needle", &options);

        assert_eq!(report.scanned_jcode_sessions, 0);
        assert!(report.scanned_external_sessions >= 1);
        assert_eq!(report.external_sources, vec!["cursor"]);
        assert_eq!(report.results.len(), 1);
        let result = &report.results[0];
        assert_eq!(result.source, "cursor");
        assert_eq!(result.session_id, format!("cursor:{session_id}"));
    });
}

#[test]
fn limit_validation_reports_friendly_errors() {
    assert_eq!(
        validate_bounded_usize(Some(3), DEFAULT_LIMIT, 1, MAX_LIMIT, "limit").unwrap(),
        3
    );
    let err = validate_bounded_usize(Some(0), DEFAULT_LIMIT, 1, MAX_LIMIT, "limit")
        .expect_err("zero limit should be rejected");
    assert!(err.contains("limit must be between 1"));
    let err = validate_bounded_usize(Some(-1), DEFAULT_LIMIT, 1, MAX_LIMIT, "limit")
        .expect_err("negative limit should be rejected");
    assert!(err.contains("received -1"));
}

#[test]
fn external_opencode_sqlite_sessions_are_searchable() {
    with_temp_home(|home| {
        let db = home.join("external/.local/share/opencode/opencode.db");
        drop(crate::opencode_db::fixture::standard(&db));

        let mut options = SearchOptions::for_test("current-session");
        options.source_filter = Some("opencode".to_string());
        let report = run_report(home, "hi from assistant", &options);
        assert_eq!(report.external_sources, vec!["opencode"]);
        let result = report
            .results
            .iter()
            .find(|r| r.message_id.as_deref() == Some("msg_b"))
            .expect("assistant text hit");
        assert_eq!(result.session_id, "opencode:ses_main");
        assert_eq!(result.working_dir.as_deref(), Some("/tmp/oc-main"));
        assert_eq!(result.provider_key.as_deref(), Some("anthropic"));

        // Subagent children, archived sessions and non-text parts stay out.
        let report = run_report(home, "THINKING", &options);
        assert!(report.results.is_empty(), "reasoning parts must not match");
        let report = run_report(home, "Subagent", &options);
        assert!(report.results.is_empty(), "child sessions must be excluded");
    });
}

fn opencode_db_fixture(home: &Path) -> crate::opencode_db::fixture::Fixture {
    crate::opencode_db::fixture::Fixture::create(
        &home.join("external/.local/share/opencode/opencode.db"),
    )
}

// These fixtures go through the public Tool::execute boundary, including input
// parsing, blocking dispatch, source discovery, loading, grouping and rendering.
// JCODE_HOME redirects both Jcode and external stores into disposable files.
#[derive(Clone, Copy)]
enum OpenCodePublicFixture {
    Restored,
    Duplicates,
    EqualTimeCopies,
    DatabasePrecedence,
}

fn write_opencode_public_metadata(home: &Path, file: &str, id: &str, title: &str, updated: i64) {
    let path = home
        .join("external/.local/share/opencode/storage/session/proj")
        .join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        json!({"id": id, "title": title, "time": {"created": 1, "updated": updated}}).to_string(),
    )
    .unwrap();
    // All copied old records appear newer on disk than the restored newest one.
    let modified = if id == "ses_restored" { 1 } else { 100 };
    std::fs::File::open(path)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(modified)),
        )
        .unwrap();
}

fn run_opencode_public_search(fixture: OpenCodePublicFixture) -> String {
    with_temp_home(|home| {
        match fixture {
            OpenCodePublicFixture::Restored => {
                // cap=2 used to produce an mtime window of 18. This fixture is
                // deliberately larger, so the stored-newest file lies outside it.
                for i in 0..19 {
                    write_opencode_public_metadata(
                        home,
                        &format!("old-{i:02}.json"),
                        &format!("ses_old_{i:02}"),
                        "recallneedle copied-old",
                        1_000 + i,
                    );
                }
                write_opencode_public_metadata(
                    home,
                    "restored.json",
                    "ses_restored",
                    "recallneedle restored-newest",
                    9_000,
                );
            }
            OpenCodePublicFixture::Duplicates | OpenCodePublicFixture::EqualTimeCopies => {
                let equal_time = matches!(fixture, OpenCodePublicFixture::EqualTimeCopies);
                // Insert the rejected copy first so normal directory traversal
                // also exercises replacement, not only first-entry selection.
                write_opencode_public_metadata(
                    home,
                    if equal_time {
                        "z-copy.json"
                    } else {
                        "a-copy.json"
                    },
                    "ses_copied",
                    "recallneedle rejected-copy",
                    if equal_time { 4_000 } else { 3_000 },
                );
                write_opencode_public_metadata(
                    home,
                    if equal_time {
                        "a-copy.json"
                    } else {
                        "z-copy.json"
                    },
                    "ses_copied",
                    "recallneedle selected-copy",
                    4_000,
                );
                write_opencode_public_metadata(
                    home,
                    "distinct.json",
                    "ses_distinct",
                    "recallneedle distinct",
                    2_000,
                );
            }
            OpenCodePublicFixture::DatabasePrecedence => {
                let f = opencode_db_fixture(home);
                f.session(
                    "ses_shared",
                    None,
                    "recallneedle database-authoritative",
                    "/tmp/c",
                    "p",
                    "m",
                    1_000,
                    None,
                );
                drop(f);
                write_opencode_public_metadata(
                    home,
                    "shared.json",
                    "ses_shared",
                    "recallneedle rejected-legacy",
                    9_000,
                );
                write_opencode_public_metadata(
                    home,
                    "distinct.json",
                    "ses_distinct",
                    "recallneedle distinct",
                    2_000,
                );
            }
        }

        let ctx = ToolContext {
            session_id: "public-search-current".to_string(),
            message_id: "public-search-message".to_string(),
            tool_call_id: "public-search-call".to_string(),
            working_dir: Some(home.to_path_buf()),
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: crate::tool::ToolExecutionMode::Direct,
        };
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(SessionSearchTool::new().execute(
                json!({
                    "query": "recallneedle",
                    "source": "opencode",
                    "role": "metadata",
                    "max_scan_sessions": 2,
                    "limit": 10
                }),
                ctx,
            ))
            .expect("public session_search should succeed")
            .output
    })
}

#[test]
fn public_opencode_search_keeps_restored_stored_newest_beyond_mtime_window() {
    let output = run_opencode_public_search(OpenCodePublicFixture::Restored);
    assert!(
        output.contains("- Session ID: `opencode:ses_restored`"),
        "{output}"
    );
}

#[test]
fn public_opencode_search_reports_two_selected_sessions_from_twenty_metadata_files() {
    let output = run_opencode_public_search(OpenCodePublicFixture::Restored);
    assert!(
        output.contains("2 external sessions from opencode; scan truncated"),
        "{output}"
    );
}

#[test]
fn public_opencode_search_duplicate_copies_do_not_displace_distinct_session() {
    let output = run_opencode_public_search(OpenCodePublicFixture::Duplicates);
    assert!(
        output.contains("- Session ID: `opencode:ses_distinct`"),
        "{output}"
    );
}

#[test]
fn public_opencode_search_duplicate_copies_consume_one_result_slot() {
    let output = run_opencode_public_search(OpenCodePublicFixture::Duplicates);
    assert_eq!(
        output
            .matches("- Session ID: `opencode:ses_copied`")
            .count(),
        1,
        "{output}"
    );
}

#[test]
fn public_opencode_search_duplicate_copies_do_not_report_false_truncation() {
    let output = run_opencode_public_search(OpenCodePublicFixture::Duplicates);
    assert!(!output.contains("scan truncated"), "{output}");
}

#[test]
fn public_opencode_search_duplicate_copies_report_two_unique_scanned_sessions() {
    let output = run_opencode_public_search(OpenCodePublicFixture::Duplicates);
    assert!(
        output.contains("2 external sessions from opencode._"),
        "{output}"
    );
}

#[test]
fn public_opencode_search_chooses_newest_stored_update_for_duplicate_id() {
    let output = run_opencode_public_search(OpenCodePublicFixture::Duplicates);
    assert!(!output.contains("rejected-copy"), "{output}");
}

#[test]
fn public_opencode_search_equal_time_copies_choose_lexically_first_path() {
    let output = run_opencode_public_search(OpenCodePublicFixture::EqualTimeCopies);
    assert!(
        output.contains("- Title: recallneedle selected-copy"),
        "{output}"
    );
}

#[test]
fn public_opencode_search_database_wins_over_newer_legacy_copy() {
    let output = run_opencode_public_search(OpenCodePublicFixture::DatabasePrecedence);
    assert!(
        output.contains("- Title: recallneedle database-authoritative"),
        "{output}"
    );
}

#[test]
fn public_opencode_search_database_duplicate_does_not_consume_extra_scan_slot() {
    let output = run_opencode_public_search(OpenCodePublicFixture::DatabasePrecedence);
    assert!(
        output.contains("2 external sessions from opencode._"),
        "{output}"
    );
}

#[test]
fn opencode_sqlite_search_preserves_unicode_case_matches() {
    with_temp_home(|home| {
        let f = opencode_db_fixture(home);
        f.session(
            "ses_unicode",
            None,
            "Chat",
            "/tmp/c",
            "p",
            "m",
            3_000_000,
            None,
        )
        .message("ses_unicode", "msg_unicode", "user", 100)
        .text(
            "ses_unicode",
            "msg_unicode",
            "prt_unicode",
            "Kubernetes deployment",
        );
        drop(f);
        let mut options = SearchOptions::for_test("current-session");
        options.source_filter = Some("opencode".to_string());
        for include_tools in [false, true] {
            options.include_tools = include_tools;
            let results = run_search(home, "kubernetes deployment", &options);
            assert!(
                results
                    .iter()
                    .any(|r| r.message_id.as_deref() == Some("msg_unicode")),
                "Unicode case match must reach integrated search results"
            );
        }
    });
}

#[test]
fn opencode_sources_rank_stored_updates_before_applying_scan_cap() {
    with_temp_home(|home| {
        let f = opencode_db_fixture(home);
        f.session("ses_db", None, "Chat", "/tmp/c", "p", "m", 3_000_000, None)
            .message("ses_db", "msg_db", "user", 100)
            .text("ses_db", "msg_db", "prt_db", "recency-needle");
        drop(f);
        let legacy = home.join("external/.local/share/opencode/storage/session/proj");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("ses_old.json"), json!({"id": "ses_old", "title": "Old copied file", "time": {"created": 1, "updated": 2_000_000}}).to_string()).unwrap();
        let mut options = SearchOptions::for_test("current-session");
        options.source_filter = Some("opencode".to_string());
        options.max_scan_sessions = 1;
        let report = run_report(home, "recency-needle", &options);
        assert!(report.truncated);
        assert_eq!(report.scanned_external_sessions, 1);
        assert!(
            report
                .results
                .iter()
                .any(|r| r.session_id == "opencode:ses_db"),
            "A copied old JSON file must not displace the newer database session"
        );

        // The legacy-only preselection must also use stored update time, not mtime.
        let newest = legacy.join("ses_newest.json");
        std::fs::write(&newest, json!({"id": "ses_newest", "title": "recency-needle", "time": {"created": 1, "updated": 4_000_000}}).to_string()).unwrap();
        std::fs::File::open(&newest)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)),
            )
            .unwrap();
        let results = run_search(home, "recency-needle", &options);
        assert!(
            results
                .iter()
                .any(|r| r.session_id == "opencode:ses_newest"),
            "Stored timestamps must determine selection even within the legacy store"
        );
        assert!(!results.iter().any(|r| r.session_id == "opencode:ses_db"));
    });
}

#[test]
fn opencode_sqlite_tool_output_is_searchable_with_include_tools() {
    with_temp_home(|home| {
        let f = opencode_db_fixture(home);
        f.session(
            "ses_tool", None, "Tool run", "/tmp/t", "p", "m", 3_000_000, None,
        )
        .message("ses_tool", "msg_t", "assistant", 100)
        .text("ses_tool", "msg_t", "prt_t0", "running a command")
        .part(
            "ses_tool",
            "msg_t",
            "prt_t1",
            json!({"type": "tool", "tool": "bash", "state": {
                    "input": {"command": "ls toolinputneedle"},
                    "output": "zebraquartz-output-needle"}}),
        )
        .part(
            "ses_tool",
            "msg_t",
            "prt_t2",
            json!({"type": "reasoning", "text": "reasonneedle pondering"}),
        );
        drop(f);
        let mut options = SearchOptions::for_test("current-session");
        options.source_filter = Some("opencode".to_string());
        for query in [
            "zebraquartz-output-needle",
            "toolinputneedle",
            "reasonneedle",
        ] {
            options.include_tools = false;
            assert!(
                run_search(home, query, &options).is_empty(),
                "{query} must not match without include_tools"
            );
            options.include_tools = true;
            let results = run_search(home, query, &options);
            assert!(
                results
                    .iter()
                    .any(|r| r.message_id.as_deref() == Some("msg_t")),
                "{query} must match inside tool/reasoning parts with include_tools"
            );
        }
    });
}

#[test]
fn opencode_sqlite_search_loads_only_matching_histories() {
    with_temp_home(|home| {
        let f = opencode_db_fixture(home);
        for i in 0..12 {
            let id = format!("ses_{i:02}");
            let msg = format!("msg_{i:02}");
            let text = if i == 7 {
                "the Unique-Needle lives here".to_string()
            } else {
                format!("ordinary chatter number {i}")
            };
            f.session(&id, None, "Chat", "/tmp/c", "p", "m", 3_000_000 + i, None)
                .message(&id, &msg, "user", 100)
                .text(&id, &msg, &format!("prt_{i:02}"), &text);
        }
        // Only a tool part matches: must not load without include_tools.
        f.part(
            "ses_03",
            "msg_03",
            "prt_03t",
            json!({"type": "tool", "state": {"output": "unique-needle in tool"}}),
        );
        drop(f);
        let mut options = SearchOptions::for_test("current-session");
        options.source_filter = Some("opencode".to_string());
        OPENCODE_DB_LOADS.with(|loads| loads.set(0));
        let results = run_search(home, "unique-needle", &options);
        assert!(results.iter().any(|r| r.session_id == "opencode:ses_07"));
        assert_eq!(OPENCODE_DB_LOADS.with(|loads| loads.get()), 1);

        OPENCODE_DB_LOADS.with(|loads| loads.set(0));
        assert!(run_search(home, "nothing-matches-this", &options).is_empty());
        assert_eq!(OPENCODE_DB_LOADS.with(|loads| loads.get()), 0);

        options.include_tools = true;
        OPENCODE_DB_LOADS.with(|loads| loads.set(0));
        run_search(home, "unique-needle", &options);
        assert_eq!(OPENCODE_DB_LOADS.with(|loads| loads.get()), 2);
    });
}

#[test]
fn opencode_sources_share_one_scan_allowance_and_keep_cursor_matches() {
    with_temp_home(|home| {
        let f = opencode_db_fixture(home);
        f.session("ses_db", None, "Db", "/tmp/d", "p", "m", 3_000_000, None)
            .message("ses_db", "msg_d", "user", 100)
            .text("ses_db", "msg_d", "prt_d", "database chatter");
        drop(f);
        let legacy = home.join("external/.local/share/opencode/storage/session/proj");
        std::fs::create_dir_all(&legacy).expect("legacy dir");
        std::fs::write(
            legacy.join("ses_legacy.json"),
            json!({"id": "ses_legacy", "title": "Legacy", "directory": "/tmp/l",
                   "time": {"created": 1, "updated": 2}})
            .to_string(),
        )
        .expect("legacy session");
        let session_id = "99999999-2222-3333-4444-555555555555";
        let cursor_dir = home.join(format!(
            "external/.cursor/projects/tmp-proj/agent-transcripts/{session_id}"
        ));
        std::fs::create_dir_all(&cursor_dir).expect("cursor dir");
        std::fs::write(
            cursor_dir.join(format!("{session_id}.jsonl")),
            json!({"role": "user",
                   "message": {"content": [{"type": "text", "text": "cursor-cap-needle here"}]}})
            .to_string(),
        )
        .expect("cursor jsonl");
        // Earlier sources also match, so they fill any combined pre-match cap.
        let claude = home.join("external/.claude/projects/demo");
        std::fs::create_dir_all(&claude).expect("claude dir");
        std::fs::write(
            claude.join("claude-cap.jsonl"),
            json!({"type": "user", "uuid": "u1", "sessionId": "claude-cap", "cwd": "/tmp/c",
                   "message": {"role": "user", "content": "cursor-cap-needle claude"},
                   "timestamp": "2026-04-04T12:00:00Z"})
            .to_string(),
        )
        .expect("claude jsonl");
        let codex = home.join("external/.codex/sessions/2026/05/01");
        std::fs::create_dir_all(&codex).expect("codex dir");
        std::fs::write(
            codex.join("codex-cap.jsonl"),
            [
                json!({"type": "session_meta", "payload": {"id": "codex-cap",
                       "timestamp": "2026-05-01T00:00:00Z", "cwd": "/tmp/x"}}),
                json!({"type": "message", "id": "m1", "role": "user",
                       "timestamp": "2026-05-01T00:01:00Z",
                       "content": [{"type": "input_text", "text": "cursor-cap-needle codex"}]}),
            ]
            .map(|v| v.to_string())
            .join("\n"),
        )
        .expect("codex jsonl");
        let pi = home.join("external/.pi/agent/sessions/proj");
        std::fs::create_dir_all(&pi).expect("pi dir");
        std::fs::write(
            pi.join("pi-cap.jsonl"),
            [
                json!({"type": "session", "id": "pi-cap", "timestamp": "2026-05-01T00:00:00Z",
                       "cwd": "/tmp/p"}),
                json!({"type": "message", "timestamp": "2026-05-01T00:01:00Z",
                       "message": {"role": "user", "content": "cursor-cap-needle pi"}}),
            ]
            .map(|v| v.to_string())
            .join("\n"),
        )
        .expect("pi jsonl");
        std::fs::remove_dir_all(home.join("sessions")).expect("remove jcode sessions dir");

        let mut options = SearchOptions::for_test("current-session");
        options.max_scan_sessions = 1;
        let report = run_report(home, "cursor-cap-needle", &options);
        assert!(
            report
                .results
                .iter()
                .any(|r| r.session_id == format!("cursor:{session_id}")),
            "cursor match dropped: {:?}",
            report.results
        );
        for source in ["claude", "codex", "pi"] {
            assert!(
                report.results.iter().any(|r| r.source == source),
                "{source} fixture must match too: {:?}",
                report.results
            );
        }
    });
}
