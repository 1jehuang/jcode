use super::*;
use crate::message::ToolCall;
use jcode_serverless::auth_proxy::TenantGrantSigner;
use jcode_serverless::{SecretString, TenantId};

fn assert_restored(
    baseline: &[Message],
    native: &[Message],
    submitted: &[Message],
    expected: &[Message],
) {
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let ctx = TenantContext::hosted(
        TenantId::remote("checkpoint").unwrap(),
        sandbox.root(),
        "http://127.0.0.1:1",
        &TenantGrantSigner::new(SecretString::new("test")),
        "test",
        60,
    )
    .unwrap();
    ctx.store()
        .write_scoped(
            "sessions/echo.json",
            &serde_json::to_vec(&serde_json::json!({
                "turns": [], "context": {"history": native}, "relay_history": baseline,
            }))
            .unwrap(),
        )
        .unwrap();
    let (prompt, context) =
        crate::serverless_client::conversation::prepare_turn(submitted, "current system").unwrap();
    let req = TurnRequest {
        plan_title: None,
        provider: "anthropic".into(),
        prompt,
        context: Some(context),
    };
    let mut session = Session::create(None, None);
    restore(&ctx, "echo", &req, &mut session).unwrap();
    assert_eq!(session.system_prompt.as_deref(), Some("current system"));
    assert_eq!(session.messages.len(), expected.len());
    assert_eq!(
        serde_json::to_value(session.provider_messages()).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
}

#[test]
fn streamed_tool_echo_keeps_gateway_compaction() {
    let mut submitted: Vec<_> = (0..3835)
        .map(|index| {
            let role = if index % 2 == 0 {
                Role::User
            } else {
                Role::Assistant
            };
            text_message(role, format!("message {index}"))
        })
        .collect();
    let mut baseline = submitted.clone();
    baseline.push(text_message(Role::Assistant, "done".into()));

    // The native checkpoint kept a summary and the last ten messages through
    // the previous prompt. Its final answer followed a real tool round.
    let mut native = vec![Message::user(
        "## Previous Conversation Summary\n\nearlier\n\n---\n\n",
    )];
    native.extend_from_slice(&submitted[submitted.len() - 10..]);
    let call = ToolCall {
        id: "read-1".into(),
        name: "read".into(),
        input: serde_json::json!({"file_path":"notes"}),
        ..Default::default()
    };
    native.push(Message {
        role: Role::Assistant,
        content: vec![call.to_tool_use_block()].into(),
        timestamp: Some(chrono::Utc::now()),
        tool_duration_ms: None,
    });
    native.push(Message::tool_result_with_duration(
        "read-1",
        "contents",
        false,
        Some(15),
    ));
    native.push(Message::assistant_text("done"));

    // Streamed clients persist the receipts with their own timing metadata,
    // unlike the gateway's text-only baseline for this turn.
    let (assistant, user) = crate::agent::take_relayed_round(
        "checkpoint-test",
        &mut String::new(),
        &mut vec![call],
        &mut [("read-1".into(), ("contents".into(), false))].into(),
        |_, _| {},
    )
    .unwrap();
    for (role, blocks) in [(Role::Assistant, assistant), (Role::User, user)] {
        submitted.push(Message {
            role,
            content: blocks.into(),
            timestamp: None,
            tool_duration_ms: None,
        });
    }
    submitted.push(Message::assistant_text("done"));
    let suffix = [Message::user("new reminder"), Message::user("next prompt")];
    submitted.extend_from_slice(&suffix);
    let mut expected = native.clone();
    expected.extend_from_slice(&suffix);
    assert_restored(&baseline, &native, &submitted, &expected);
}

#[test]
fn streamed_turn_requires_the_whole_prefix_and_every_receipt_in_order() {
    let baseline = [
        Message::user("repeat"),
        Message::assistant_text("done"),
        Message::user("repeat"),
        Message::assistant_text("done"),
    ];
    let native: Vec<Message> = serde_json::from_value(serde_json::json!([
        {"role":"user", "content":[{"type":"text", "text":"summary"}]},
        baseline[2],
        {"role":"assistant", "content":[{"type":"text", "text":"Checking."}, {"type":"tool_use", "id":"one", "name":"read", "input":{"file_path":"notes"}}]},
        Message::tool_result("one", "notes", false),
        {"role":"assistant", "content":[{"type":"tool_use", "id":"two", "name":"read", "input":{"file_path":"other"}}]},
        Message::tool_result("two", "missing", true),
        baseline[3],
    ]))
    .unwrap();
    let submitted = [&baseline[..3], &native[2..]].concat();
    let matches = |history: &[Message]| relay_prefix_len(history, &baseline, &native).unwrap();
    assert_eq!(matches(&baseline), Some(baseline.len()));
    assert_eq!(matches(&submitted), Some(submitted.len()));
    assert_eq!(
        relay_prefix_len(&submitted, &baseline, &native[2..]).unwrap(),
        None,
        "missing native prompt"
    );
    for (index, replacement) in [
        (1, Message::user("different prompt")),
        (6, Message::assistant_text("different answer")),
    ] {
        let mut unrelated = native.clone();
        unrelated[index] = replacement;
        assert_eq!(
            relay_prefix_len(&submitted, &baseline, &unrelated).unwrap(),
            None,
            "different native turn"
        );
    }
    for len in 0..submitted.len() {
        assert_eq!(matches(&submitted[..len]), None, "truncated at {len}");
    }
    assert_eq!(matches(&submitted[2..]), None, "missing old prefix");
    assert_eq!(
        matches(&[&submitted[..3], &submitted[5..]].concat()),
        None,
        "skipped first round"
    );
    let mut reordered = submitted.clone();
    reordered[3..7].rotate_left(2);
    assert_eq!(matches(&reordered), None, "reordered rounds");

    // A single native inference can request both calls. The streaming relay
    // checkpoints each receipt as it arrives, with text only on the first.
    let mut parallel = native.clone();
    let second = parallel.remove(4);
    parallel[2].content.extend(second.content.into_vec());
    let mut next = submitted.clone();
    let follow_up = Message::user("follow-up");
    next.push(follow_up.clone());
    let mut expected = parallel.clone();
    expected.push(follow_up);
    assert_restored(&baseline, &parallel, &next, &expected);
    assert_eq!(
        relay_prefix_len(&reordered, &baseline, &parallel).unwrap(),
        None
    );

    for (path, value) in [
        ("/0/content/0/text", "edited early history".into()),
        ("/2/content/0/text", "edited prompt".into()),
        ("/3/content/0/text", "edited commentary".into()),
        ("/3/content/1/id", "other-id".into()),
        ("/3/content/1/name", "write".into()),
        ("/3/content/1/input/file_path", "other".into()),
        ("/4/content/0/tool_use_id", "two".into()),
        ("/4/content/0/content", "changed".into()),
        ("/5/role", "user".into()),
        ("/6/content/0/is_error", false.into()),
        ("/7/content/0/text", "edited final answer".into()),
    ] {
        let mut edited = serde_json::to_value(&submitted).unwrap();
        *edited.pointer_mut(path).unwrap() = value;
        let edited: Vec<Message> = serde_json::from_value(edited).unwrap();
        assert_eq!(matches(&edited), None, "edited {path}");
        assert_eq!(
            relay_prefix_len(&edited, &baseline, &parallel).unwrap(),
            None,
            "edited parallel {path}"
        );
    }
    let mut edited = submitted;
    edited[4] = Message::tool_result("one", "changed", false);
    edited.push(Message::user("next prompt"));
    assert_restored(&baseline, &native, &edited, &edited);
}
