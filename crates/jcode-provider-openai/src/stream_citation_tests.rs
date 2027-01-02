use super::*;
use futures::StreamExt;
use serde_json::json;

const MARKER: &str = "\u{e200}cite\u{e202}turn0search12\u{e201}";

fn annotated_part(prefix: &str, title: &str) -> Value {
    json!({"type":"output_text", "text":format!("{prefix}{MARKER}"), "annotations":[{
        "type":"url_citation", "start_index":prefix.chars().count(),
        "end_index":prefix.chars().count() + MARKER.chars().count(),
        "url":"https://www.apple.com/legal/sla/docs/macOSTahoe.pdf", "title":title,
    }]})
}

fn done(parts: Vec<Value>) -> Value {
    json!({"type":"response.output_item.done", "item":{
        "id":"msg_1", "type":"message", "role":"assistant", "content":parts,
    }})
}

fn http_events(frames: Vec<Value>) -> Vec<StreamEvent> {
    // Exercise the public HTTP SSE stream, not just the rendering helper.
    let bytes = frames
        .into_iter()
        .map(|frame| Ok::<_, reqwest::Error>(Bytes::from(format!("data: {frame}\n\n"))));
    futures::executor::block_on(async {
        OpenAIResponsesStream::new(futures::stream::iter(bytes.collect::<Vec<_>>()))
            .map(|event| event.unwrap())
            .collect()
            .await
    })
}

fn presentation(events: &[StreamEvent]) -> String {
    let mut text = String::new();
    for event in events {
        match event {
            StreamEvent::TextDelta(delta) => text.push_str(delta),
            StreamEvent::TextSuffixReplace { old_text, new_text } => {
                assert!(
                    jcode_message_types::replace_text_suffix(&mut text, old_text, new_text)
                        .is_some()
                );
            }
            _ => {}
        }
        assert!(!text.contains('\u{e200}'), "opaque marker leaked: {text:?}");
    }
    text
}

#[test]
fn hosted_search_starts_before_completion_and_only_replays_final_item() {
    use jcode_message_types::provider_native::{
        ProviderNativeItems, ProviderNativeToolEvent, ProviderNativeTracker,
    };

    let start = json!({"type":"web_search_call", "id":"ws_timed", "status":"in_progress"});
    let done = json!({"type":"web_search_call", "id":"ws_timed", "status":"completed",
        "action":{"type":"search", "query":"jcode"}});
    let events = http_events(vec![
        json!({"type":"response.output_item.added", "item":start}),
        json!({"type":"response.output_item.done", "item":done}),
    ]);
    assert_eq!(events.len(), 2);
    let mut tracker = ProviderNativeTracker::default();
    let mut items = ProviderNativeItems::default();
    for (index, event) in events.into_iter().enumerate() {
        let StreamEvent::ProviderNative { provider, item } = event else {
            panic!("expected native search event");
        };
        let lifecycle = tracker.observe(&provider, &item).unwrap();
        if index == 0 {
            assert!(matches!(lifecycle, ProviderNativeToolEvent::Started { .. }));
            assert!(tracker.is_started("ws_timed"));
        } else {
            assert!(
                matches!(lifecycle, ProviderNativeToolEvent::Completed { input, .. }
                if input["query"] == "jcode")
            );
            assert!(!tracker.is_started("ws_timed"));
        }
        items.push(0, provider, item);
        if index == 0 {
            assert!(items.is_empty(), "transient start must not enter replay");
        }
    }
    assert!(!items.is_empty());
}

#[test]
fn streamed_citation_is_corrected_from_completed_item_before_text_done() {
    let prefix = "许可 🦀. ";
    let events = http_events(vec![
        json!({"type":"response.output_text.delta", "delta":prefix}),
        json!({"type":"response.output_text.delta", "delta":"\u{e200}ci"}),
        json!({"type":"response.output_text.delta", "delta":"te\u{e202}turn0search12\u{e201}"}),
        // Streaming annotation events are optional. The completed item is the
        // authoritative fallback even when this frame wasn't delivered.
        json!({"type":"response.output_text.annotation.added", "annotation":
            annotated_part(prefix, "macOS license")["annotations"][0]}),
        done(vec![annotated_part(prefix, "macOS license")]),
        json!({"type":"response.completed", "response":{"status":"completed"}}),
    ]);
    assert!(matches!(events.first(), Some(StreamEvent::TextDelta(a)) if a == prefix));
    assert!(matches!(
        &events[..],
        [.., StreamEvent::TextDone, StreamEvent::MessageEnd { .. }]
    ));
    assert_eq!(
        presentation(&events),
        "许可 🦀. [macOS license](<https://www.apple.com/legal/sla/docs/macOSTahoe.pdf>)"
    );
}

#[test]
fn fallback_text_and_per_content_part_character_offsets_are_supported() {
    let events = http_events(vec![done(vec![
        annotated_part("First. ", "A"),
        annotated_part(" 第二. ", "B"),
    ])]);
    assert!(
        matches!(&events[..], [StreamEvent::TextDelta(text), StreamEvent::TextDone]
        if text == "First. [A](<https://www.apple.com/legal/sla/docs/macOSTahoe.pdf>) 第二. [B](<https://www.apple.com/legal/sla/docs/macOSTahoe.pdf>)")
    );
}

#[test]
fn split_view_marker_without_metadata_never_reaches_the_user() {
    let marker = "\u{e200}cite\u{e202}turn0view0\u{e201}";
    let raw = format!("Read 🦀 {marker}. More.");
    let mut frames: Vec<_> = raw
        .chars()
        .map(|ch| json!({"type":"response.output_text.delta", "delta":ch.to_string()}))
        .collect();
    assert_eq!(presentation(&http_events(frames.clone())), "Read 🦀. More.");
    frames.push(done(vec![
        json!({"type":"output_text", "text":raw, "annotations":[]}),
    ]));
    let events = http_events(frames);
    assert_eq!(presentation(&events), "Read 🦀. More.");
    assert!(matches!(events.last(), Some(StreamEvent::TextDone)));
}

#[test]
fn optional_and_late_annotation_frames_supply_real_sources() {
    let prefix = "Read 🦀. ";
    let part = annotated_part(prefix, "Source");
    let delta = json!({"type":"response.output_text.delta", "delta":part["text"], "item_id":"msg_1", "content_index":0});
    let bare = done(vec![
        json!({"type":"output_text", "text":part["text"], "annotations":[]}),
    ]);
    let annotation = json!({"type":"response.output_text.annotation.added", "item_id":"msg_1", "content_index":0, "annotation":part["annotations"][0]});
    let completed = json!({"type":"response.completed", "response":{"status":"completed", "output":[done(vec![part.clone()])["item"]]}});
    for frames in [
        vec![delta.clone(), annotation.clone(), bare.clone()],
        vec![
            delta.clone(),
            json!({"type":"response.content_part.done", "item_id":"msg_1", "content_index":0, "part":part}),
            bare.clone(),
        ],
        vec![
            delta.clone(),
            bare.clone(),
            annotation.clone(),
            json!({"type":"response.completed", "response":{}}),
        ],
        vec![
            delta.clone(),
            annotation,
            json!({"type":"response.completed", "response":{}}),
        ],
        vec![
            delta.clone(),
            json!({"type":"response.output_text.done", "text":part["text"], "annotations":part["annotations"]}),
            json!({"type":"response.incomplete","response":{}}),
        ],
        vec![delta.clone(), bare, completed.clone()],
        vec![delta, completed],
    ] {
        let events = http_events(frames);
        assert_eq!(
            presentation(&events),
            "Read 🦀. [Source](<https://www.apple.com/legal/sla/docs/macOSTahoe.pdf>)"
        );
        if let Some(boundary) = events
            .iter()
            .position(|event| matches!(event, StreamEvent::TextDone))
        {
            assert_eq!(presentation(&events[..boundary]), presentation(&events));
        }
    }
}

#[test]
fn late_metadata_survives_status_frames_and_updates_one_source() {
    let part = annotated_part("Read. ", "Source");
    let mut untitled = part["annotations"][0].clone();
    untitled["title"] = Value::Null;
    let events = http_events(vec![
        json!({"type":"response.output_text.delta", "delta":part["text"]}),
        json!({"type":"response.output_text.annotation.added", "annotation":untitled}),
        done(vec![json!({"type":"output_text", "text":part["text"]})]),
        json!({"type":"response.in_progress", "response":{"status":"in_progress"}}),
        json!({"type":"response.completed", "response":{"output":[done(vec![part])["item"]]}}),
    ]);
    assert_eq!(
        presentation(&events),
        "Read. [Source](<https://www.apple.com/legal/sla/docs/macOSTahoe.pdf>)"
    );
}

#[test]
fn fallback_removes_markers_split_across_content_parts() {
    let events = http_events(vec![done(vec![
        json!({"type":"output_text", "text":"Read. \u{e200}ci"}),
        json!({"type":"output_text", "text":"te\u{e202}turn0view0\u{e201}"}),
    ])]);
    assert_eq!(presentation(&events), "Read.");
}

#[test]
fn stale_or_malformed_metadata_cannot_attach_an_unrelated_source() {
    let part = annotated_part("Read. ", "Not this item");
    let events = http_events(vec![
        json!({"type":"response.output_text.delta", "delta":part["text"], "content_index":"bad"}),
        json!({"type":"response.output_text.annotation.added", "item_id":"other", "annotation":part["annotations"][0]}),
        done(vec![
            json!({"type":"output_text", "text":part["text"], "annotations":false}),
        ]),
    ]);
    assert_eq!(presentation(&events), "Read.");
}

#[test]
fn complete_snapshot_can_supply_missing_part_indexes_or_the_entire_citation() {
    let parts = vec![
        json!({"type":"output_text", "text":"前 "}),
        annotated_part("Read. ", "A"),
    ];
    let item = done(parts);
    for frames in [
        vec![
            json!({"type":"response.output_text.delta", "delta":format!("前 Read. {MARKER}")}),
            item.clone(),
        ],
        vec![json!({"type":"response.completed", "response":{"output":[item["item"]]}})],
    ] {
        assert_eq!(
            presentation(&http_events(frames)),
            "前 Read. [A](<https://www.apple.com/legal/sla/docs/macOSTahoe.pdf>)"
        );
    }
}

#[test]
fn literal_code_survives_split_deltas_even_with_no_item_snapshot() {
    let raw = format!("`{MARKER}`\n\n```rust\nlet marker = \"{MARKER}\";\n```");
    let events = http_events(
        raw.chars()
            .map(|ch| json!({"type":"response.output_text.delta", "delta":ch.to_string()}))
            .collect(),
    );
    let mut text = String::new();
    for event in events {
        match event {
            StreamEvent::TextDelta(delta) => text.push_str(&delta),
            StreamEvent::TextSuffixReplace { old_text, new_text } => {
                assert!(
                    jcode_message_types::replace_text_suffix(&mut text, &old_text, &new_text)
                        .is_some()
                );
            }
            _ => {}
        }
    }
    assert_eq!(text, raw);
}

#[test]
fn websocket_parser_keeps_metadata_scoped_and_resumes_after_split_markers() {
    let mut text = ResponseText::default();
    let mut thinking = false;
    let mut tools = HashMap::new();
    let mut completed = HashSet::new();
    let mut pending = VecDeque::new();
    let mut events = Vec::new();
    let annotation = json!({"type":"url_citation", "start_index":0, "end_index":MARKER.chars().count(), "title":"Source", "url":"http://example.org"});
    let mut push = |frame: Value| {
        let first = parse_openai_response_event(
            &frame.to_string(),
            &mut text,
            &mut thinking,
            &mut tools,
            &mut completed,
            &mut pending,
        );
        let delta = match &first {
            Some(StreamEvent::TextDelta(delta)) => Some(delta.clone()),
            _ => None,
        };
        events.extend(first);
        events.extend(pending.drain(..));
        delta
    };
    assert_eq!(
        push(json!({"type":"response.output_text.delta", "item_id":"msg_1", "delta":"Read 🦀 "}))
            .as_deref(),
        Some("Read 🦀 ")
    );
    for chunk in ["\u{e200}", "cite\u{e202}turn0search12", "\u{e201}"] {
        assert!(push(json!({"type":"response.output_text.delta", "item_id":"msg_1", "content_index":1, "delta":chunk})).is_none());
    }
    assert_eq!(push(json!({"type":"response.output_text.delta", "item_id":"msg_1", "content_index":1, "delta":". More."})).as_deref(), Some(". More."));
    for (id, url) in [
        ("other", "https://stale.example"),
        ("msg_1", "javascript:alert(1)"),
        ("msg_1", "http://example.org"),
    ] {
        let mut source = annotation.clone();
        source["url"] = json!(url);
        push(
            json!({"type":"response.output_text.annotation.added", "item_id":id, "content_index":1, "annotation":source}),
        );
    }
    push(done(vec![
        json!({"type":"output_text", "text":"Read 🦀 "}),
        json!({"type":"output_text", "text":format!("{MARKER}. More."), "annotations":false}),
    ]));
    push(json!({"type":"response.completed", "response":{"output":[]}}));
    assert_eq!(
        presentation(&events),
        "Read 🦀 [Source](<http://example.org>). More."
    );
    assert!(matches!(
        &events[..],
        [.., StreamEvent::TextDone, StreamEvent::MessageEnd { .. }]
    ));
}

#[test]
fn late_terminal_annotations_do_not_modify_raw_replay_or_phase_order() {
    let part = annotated_part("Read. ", "Source");
    let mut item = done(vec![part.clone()])["item"].clone();
    item["phase"] = json!("final_answer");
    let mut bare = item.clone();
    bare["content"][0]["annotations"] = json!([]);
    let frames = [
        json!({"type":"response.output_text.delta", "delta":part["text"]}),
        json!({"type":"response.output_item.done", "item":bare}),
        json!({"type":"response.completed", "response":{"output":[item]}}),
    ];
    // Split the UTF-8 control characters as well as splitting SSE frames.
    let sse: String = frames
        .iter()
        .map(|frame| format!("data: {frame}\n\n"))
        .collect();
    let input = sse
        .into_bytes()
        .into_iter()
        .map(|byte| Ok(Bytes::from(vec![byte])));
    let mut stream =
        OpenAIResponsesStream::new(futures::stream::iter(input)).with_persistent_reasoning(true);
    stream.capture_output();
    let events: Vec<_> = futures::executor::block_on(stream.by_ref().map(Result::unwrap).collect());
    assert!(matches!(
        events.as_slice(),
        [
            ..,
            StreamEvent::ProviderNative { .. },
            StreamEvent::TextDone,
            StreamEvent::MessageEnd { .. }
        ]
    ));
    assert_eq!(
        presentation(&events),
        "Read. [Source](<https://www.apple.com/legal/sla/docs/macOSTahoe.pdf>)"
    );
    assert_eq!(stream.take_completed_output(), Some(vec![item]));
}

#[test]
fn sequential_messages_apply_late_metadata_to_only_their_own_suffix() {
    let events = http_events(vec![
        json!({"type":"response.output_text.delta", "delta":"Earlier commentary."}),
        done(vec![
            json!({"type":"output_text", "text":"Earlier commentary."}),
        ]),
        json!({"type":"response.output_item.done", "item":{
            "type":"web_search_call", "id":"ws_1", "status":"completed",
            "action":{"type":"open_page", "url":"https://www.apple.com/legal/sla/docs/macOSTahoe.pdf"},
        }}),
        json!({"type":"response.output_text.delta", "delta":format!("B. {MARKER}")}),
        done(vec![annotated_part("B. ", "B")]),
        json!({"type":"response.output_text.delta", "delta":format!("C. {MARKER}")}),
        done(vec![annotated_part("C. ", "C")]),
    ]);
    let mut text = String::new();
    let mut native = jcode_message_types::provider_native::ProviderNativeItems::default();
    for event in events {
        match event {
            StreamEvent::TextDelta(delta) => text.push_str(&delta),
            StreamEvent::TextSuffixReplace { old_text, new_text } => {
                assert!(native.replace_text_suffix(&mut text, &old_text, &new_text));
            }
            StreamEvent::ProviderNative { provider, item } => {
                native.push(text.len(), provider, item)
            }
            _ => {}
        }
    }
    let blocks = native.interleave(&text);
    assert!(matches!(&blocks[..], [
        jcode_message_types::ContentBlock::Text { text: a, .. },
        jcode_message_types::ContentBlock::ProviderNative { .. },
        jcode_message_types::ContentBlock::Text { text: bc, .. },
    ] if a == "Earlier commentary." && bc ==
        "B. [B](<https://www.apple.com/legal/sla/docs/macOSTahoe.pdf>)C. [C](<https://www.apple.com/legal/sla/docs/macOSTahoe.pdf>)"));
}
