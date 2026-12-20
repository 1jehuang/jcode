use super::*;

fn image_sizes(messages: &[Message]) -> Vec<usize> {
    messages
        .iter()
        .flat_map(|m| m.content.iter())
        .filter_map(|block| match block {
            ContentBlock::Image { data, .. } => Some(data.len()),
            _ => None,
        })
        .collect()
}

#[test]
fn screenshot_heavy_tail_is_bounded_before_and_after_compaction_and_restore() {
    // Five recent prompts, each with two 4 MiB screenshots. Even after text
    // compaction the last ten messages alone exceed a 32 MiB request limit.
    let shot = ("image/png".to_owned(), "A".repeat(4 * 1024 * 1024));
    let prompt = Message::user_with_images("compare these", vec![shot.clone(), shot]);
    let mut history = vec![Message::user("earlier turn"); 800];
    for _ in 0..5 {
        history.push(Message::assistant_text("done"));
        history.push(prompt.clone());
    }
    // The retained tail fits 6k tokens only after image compaction.
    let mut manager = CompactionManager::new().with_budget(6_000);
    manager.seed_restored_messages_with(&history);
    assert!(!manager.should_compact_with(&history));
    for pass in 0..3 {
        let request = manager.messages_for_api_with(&history);
        let bytes = image_sizes(&request).iter().sum::<usize>();
        assert!(
            bytes <= PAYLOAD_IMAGE_CHAR_BUDGET,
            "sent {bytes} image bytes"
        );
        assert!(
            request
                .last()
                .unwrap()
                .content
                .shares_storage_with(&prompt.content)
        );
        assert_eq!(image_sizes(&history).len(), 10, "saved images must survive");
        let durable = manager.messages_for_continuation_with(&history);
        assert_eq!(image_sizes(&durable).len(), 10);
        if pass == 0 {
            assert_eq!(manager.hard_compact_with(&history).unwrap(), 800);
        } else if pass == 1 {
            assert_eq!(request.len(), RECENT_TURNS_TO_KEEP + 1);
            let state = manager.persisted_state().unwrap();
            manager = CompactionManager::new();
            manager.restore_persisted_state_with(&state, &history);
        }
    }
}

#[test]
fn current_attachment_set_is_not_split_or_erased_but_older_replay_is_limited() {
    let images = vec![("image/png".to_owned(), "A".repeat(40)); 24];
    let current = Message::user_with_images("check every frame", images);
    let reminder = Message::user("<system-reminder>context</system-reminder>");
    let mut history = vec![current.clone(), reminder];
    let mut manager = CompactionManager::new();
    let request = manager.messages_for_api_with(&history);
    assert!(request[0].content.shares_storage_with(&current.content));
    let mut summary = history.clone();
    crate::compaction::image_history::ImageWindow::compact_summary(&mut summary);
    assert!(image_sizes(&summary).len() <= 20);

    history.push(Message::assistant_text("checked"));
    let request = manager.messages_for_api_with(&history);
    assert_eq!(image_sizes(&request), image_sizes(&summary));
    assert_eq!(image_sizes(&history).len(), 24);
}

#[test]
fn exact_byte_budget_is_shared_and_old_images_do_not_displace_new_tools() {
    let image = ContentBlock::Image {
        media_type: "image/png".into(),
        data: "A".repeat(PAYLOAD_IMAGE_CHAR_BUDGET),
    };
    let mut original = Message::user("keep this text");
    original.content.push(image);
    original.content.push(ContentBlock::Video {
        media_type: "video/mp4".into(),
        data: "clip".into(),
    });
    let mut manager = CompactionManager::new();
    let mut history = vec![original.clone()];
    assert!(
        manager.messages_for_api_with(&history)[0]
            .content
            .shares_storage_with(&original.content)
    );
    let mut tool = Message::tool_result("latest", "new", false);
    tool.content.push(ContentBlock::Image {
        media_type: "image/png".into(),
        data: "BBBB".into(),
    });
    history.push(tool.clone());
    let request = manager.messages_for_api_with(&history);
    assert_eq!(image_sizes(&request), [4]);
    assert!(
        matches!(&request[0].content[0], ContentBlock::Text { text, .. } if text == "keep this text")
    );
    assert!(matches!(&request[0].content[2], ContentBlock::Video { data, .. } if data == "clip"));
    assert!(request[1].content.shares_storage_with(&tool.content));
    assert!(history[0].content.shares_storage_with(&original.content));
}

#[test]
fn omitted_screenshots_do_not_trigger_repeated_text_compaction() {
    let shot = Message::user_with_images("see", vec![("image/png".into(), "AAAA".into())]);
    let history = vec![shot; 200];
    let mut manager = CompactionManager::new();
    for message in &history {
        manager.notify_message_added_with(message);
    }
    let request = manager.messages_for_api_with(&history);
    let projected = request.iter().map(message_char_count).sum::<usize>();
    let estimated = manager.active_message_chars_with(&history);
    assert!(estimated.abs_diff(projected) <= history.len());
    assert!(!manager.should_compact_with(&history));
    manager.seed_restored_messages_with(&history);
    assert_eq!(manager.active_message_chars_with(&history), estimated);
    manager.seed_restored_messages(history.len() - 1);
    manager.notify_message_added_with(history.last().unwrap());
    assert_eq!(manager.active_message_chars_with(&history), estimated);
}

#[test]
fn many_small_screenshots_are_batched_without_splitting_parallel_results() {
    let mut tools = Message::tool_result("one", "captured", false);
    tools.content.extend([
        ContentBlock::Image {
            media_type: "image/png".into(),
            data: "A".repeat(400),
        },
        ContentBlock::Text {
            text: "[Attached image associated with the preceding tool result: scene.png]".into(),
            cache_control: None,
        },
        ContentBlock::ToolResult {
            tool_use_id: "two".into(),
            content: "next".into(),
            is_error: None,
        },
    ]);
    let mut history = vec![tools.clone(); 21];
    let mut manager = CompactionManager::new();
    let request = manager.messages_for_api_with(&history);
    assert!(image_sizes(&request).len() < 20);
    assert!(matches!(request[0].content.as_slice(), [
        ContentBlock::ToolResult { tool_use_id, content, .. },
        ContentBlock::ToolResult { tool_use_id: next, .. }
    ] if tool_use_id == "one" && next == "two" && content.contains("captured")
        && content.contains("omitted") && content.contains("scene.png")));
    assert!(
        request
            .last()
            .unwrap()
            .content
            .shares_storage_with(&tools.content)
    );
    history.push(tools);
    let next = manager.messages_for_api_with(&history);
    assert_eq!(image_sizes(&next).len(), image_sizes(&request).len() + 1);
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        serde_json::to_value(&next[..request.len()]).unwrap()
    );
    assert_eq!(image_sizes(&history).len(), 22);
}
