use super::notices::{markdown_to_plain_text, notification_title, strip_repeated_heading};
use super::*;
use crate::protocol::NotificationType;

const BACKGROUND_DONE: &str = "**Background task** `abc123` · `bash` · ✓ completed · 754.2s · exit 0\n\n```text\nCompiling...\ntest result: ok. 42 passed\n```\n\n_Full output:_ `bg action=\"output\" task_id=\"abc123\"`";

fn background_notification(message: &str) -> ServerEvent {
    ServerEvent::Notification {
        from_session: "background_task".into(),
        from_name: Some("background task".into()),
        notification_type: NotificationType::Message {
            scope: Some("background_task".into()),
            channel: None,
            tldr: None,
        },
        message: message.into(),
    }
}

fn notice_mapper() -> EventMapper {
    EventMapper::new("root".into(), AcpProfile::Standard, true, false, false)
        .with_client_capabilities(AcpClientCapabilities {
            notices: true,
            ..AcpClientCapabilities::default()
        })
}

#[test]
fn initialize_reads_session_notices_client_capability() {
    let caps = |params: Value| AcpClientCapabilities::from_initialize_params(&params);
    assert!(caps(json!({"clientCapabilities": {"session": {"notices": {}}}})).notices);
    assert!(!caps(json!({"clientCapabilities": {"session": {"notices": null}}})).notices);
    assert!(!caps(json!({"clientCapabilities": {"session": {}}})).notices);
    assert!(!caps(json!({"clientCapabilities": {"notices": {}}})).notices);
}

#[test]
fn background_task_notification_becomes_a_notice_without_repeating_its_title() {
    let updates = notice_mapper().map_event(background_notification(BACKGROUND_DONE));
    assert_eq!(updates.len(), 1);
    let notice = &updates[0];
    assert_eq!(notice["sessionUpdate"], "notice");
    assert_eq!(notice["severity"], "info");
    assert_eq!(notice["title"], "Background task");
    let description = notice["description"].as_str().unwrap();
    assert!(
        !description.contains("Background task"),
        "description repeats the title: {description}"
    );
    assert!(description.contains("abc123"), "{description}");
    assert!(description.contains("completed · 754.2s · exit 0"));
    assert_eq!(
        notice["_meta"]["com.jcode/backgroundTask"]["taskId"],
        "abc123"
    );
    assert_eq!(
        notice["_meta"]["com.jcode/backgroundTask"]["state"], "completed",
        "a completion notice keeps its terminal state"
    );
}

#[test]
fn progress_notice_meta_reports_a_running_task() {
    let progress = "**Background task progress** `abc123` · `bash`\n\n[#####-------] 42% · Running tests (reported)";
    let updates = notice_mapper().map_event(background_notification(progress));
    assert_eq!(updates.len(), 1);
    let notice = &updates[0];
    assert_eq!(
        notice["_meta"]["com.jcode/backgroundTask"]["taskId"],
        "abc123"
    );
    assert_eq!(
        notice["_meta"]["com.jcode/backgroundTask"]["state"], "running",
        "a progress notice must not report a completion state"
    );
}

#[test]
fn started_and_stalled_notice_meta_report_a_running_task() {
    let started =
        "**Background task started** `abc123` · `bash`\n\nJcode is running this in the background.";
    let stalled = "**Background task stalled** `abc123` · `bash` · no output or progress for 30s (running 120s total)";
    for message in [started, stalled] {
        let updates = notice_mapper().map_event(background_notification(message));
        assert_eq!(updates.len(), 1, "notice for: {message}");
        let notice = &updates[0];
        assert_eq!(
            notice["_meta"]["com.jcode/backgroundTask"]["taskId"],
            "abc123"
        );
        assert_eq!(
            notice["_meta"]["com.jcode/backgroundTask"]["state"], "running",
            "a non-terminal notice must not look completed: {message}"
        );
    }
}

#[test]
fn failed_completion_notice_meta_keeps_its_terminal_state() {
    let failed = "**Background task** `abc123` · `bash` · ✗ failed · 12.0s · exit 1";
    let updates = notice_mapper().map_event(background_notification(failed));
    assert_eq!(updates.len(), 1);
    let notice = &updates[0];
    assert_eq!(
        notice["_meta"]["com.jcode/backgroundTask"]["state"],
        "failed"
    );
}

#[test]
fn heading_strip_only_drops_an_exact_title_heading() {
    assert_eq!(
        strip_repeated_heading("**Background task**\n\nDone in 3s", "Background task"),
        "Done in 3s"
    );
    assert_eq!(
        strip_repeated_heading("**Background task**", "Background task"),
        ""
    );
    let stalled = "**Background task stalled** `abc` · no output for 300s";
    assert_eq!(strip_repeated_heading(stalled, "Background task"), stalled);
}

#[test]
fn identical_consecutive_notifications_are_deduplicated() {
    let mut mapper = notice_mapper();
    let progress = "**Background task progress** `build` · 42% · Running tests";
    assert_eq!(mapper.map_event(background_notification(progress)).len(), 1);
    assert!(
        mapper
            .map_event(background_notification(progress))
            .is_empty()
    );
    let next = "**Background task progress** `build` · 43% · Running tests";
    assert_eq!(mapper.map_event(background_notification(next)).len(), 1);
}

#[test]
fn notifications_fall_back_to_message_chunks_without_the_notices_capability() {
    let updates = EventMapper::new("root".into(), AcpProfile::Standard, false, false, false)
        .map_event(background_notification(BACKGROUND_DONE));
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["sessionUpdate"], "agent_message_chunk");
    let text = updates[0]["content"]["text"].as_str().unwrap();
    assert!(
        text.starts_with("\n[Jcode: Background task] `abc123`"),
        "{text}"
    );
}

#[test]
fn notice_titles_follow_scope_or_sender() {
    let title = |scope: Option<&str>, channel: Option<&str>| {
        notification_title(
            "session_fox_123",
            Some("fox"),
            &NotificationType::Message {
                scope: scope.map(str::to_string),
                channel: channel.map(str::to_string),
                tldr: None,
            },
        )
    };
    assert_eq!(title(Some("dm"), None), "Message from fox");
    assert_eq!(
        title(Some("channel"), Some("parser")),
        "#parser message from fox"
    );
    assert_eq!(title(Some("broadcast"), None), "Broadcast from fox");
    assert_eq!(title(Some("catalog_activity"), None), "Catalog activity");
    assert_eq!(title(Some("background_activity"), None), "Background task");
}

#[test]
fn markdown_to_plain_text_keeps_words_and_drops_markup() {
    assert_eq!(
        markdown_to_plain_text(
            "**Background task stalled** `build_7` · see [the log](https://example.com/log)"
        ),
        "Background task stalled build_7 · see the log"
    );
    // Intraword underscores, globs, and lone asterisks are text, not emphasis.
    assert_eq!(
        markdown_to_plain_text("edit my_file_name.rs and src/**/*.rs * 2*3"),
        "edit my_file_name.rs and src/**/*.rs * 2*3"
    );
    assert_eq!(
        markdown_to_plain_text("_No output captured._\n\n~~~\n**raw** `kept`\n~~~"),
        "No output captured.\n\n**raw** `kept`"
    );
    assert_eq!(
        markdown_to_plain_text("## Status\n\\*literal\\*"),
        "Status\n*literal*"
    );
    // A glob inside a code span is text even when it contains asterisks.
    assert_eq!(
        markdown_to_plain_text("**Use `**/*.rs` files**"),
        "Use **/*.rs files"
    );
    // An escaped marker is text too, and cannot close the emphasis.
    assert_eq!(markdown_to_plain_text("*a \\* b*"), "a * b");
}

#[test]
fn notice_descriptions_are_plain_text() {
    let updates = notice_mapper().map_event(background_notification(BACKGROUND_DONE));
    assert_eq!(
        updates[0]["description"],
        "abc123 · bash · ✓ completed · 754.2s · exit 0\n\n\
         Compiling...\n\
         test result: ok. 42 passed\n\n\
         Full output: bg action=\"output\" task_id=\"abc123\""
    );
}
