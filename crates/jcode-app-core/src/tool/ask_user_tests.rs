use super::*;
use jcode_message_types::user_question::UserQuestionAnswer;
use tokio::sync::mpsc;

fn context(tx: Option<mpsc::UnboundedSender<StdinInputRequest>>) -> ToolContext {
    ToolContext {
        session_id: "ask-user-test".into(),
        message_id: "msg".into(),
        tool_call_id: "call-1".into(),
        working_dir: None,
        stdin_request_tx: tx,
        graceful_shutdown_signal: None,
        execution_mode: crate::tool::ToolExecutionMode::AgentTurn,
    }
}

fn question() -> Value {
    json!({
        "question": "Which layout?",
        "options": [
            {"label": "Keep the folder", "description": "Adds SKILL.md in place"},
            {"label": "  Move   the repo\nout  "},
            "Plain string option"
        ],
        "intent": "Ask layout"
    })
}

/// Run the tool, answer the forwarded request with `reply`, and return the
/// request the client saw together with the tool output.
async fn answer_with(
    input: Value,
    reply: Option<String>,
) -> (StdinInputRequest, Result<ToolOutput>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<StdinInputRequest>();
    let tool = AskUserTool::new();
    let run = tokio::spawn(async move { tool.execute(input, context(Some(tx))).await });
    let request = rx.recv().await.expect("question forwarded to client");
    let (probe_tx, _probe_rx) = tokio::sync::oneshot::channel();
    let seen = StdinInputRequest {
        request_id: request.request_id.clone(),
        prompt: request.prompt.clone(),
        is_password: request.is_password,
        options: request.options.clone(),
        allow_custom: request.allow_custom,
        response_tx: probe_tx,
    };
    match reply {
        Some(reply) => request.response_tx.send(reply).unwrap(),
        None => drop(request.response_tx),
    }
    (seen, run.await.unwrap())
}

#[tokio::test]
async fn forwards_normalized_question_and_reports_choice() {
    let reply = UserQuestionAnswer::Choice {
        index: 1,
        label: "spoofed label".into(),
    }
    .encode();
    let (seen, output) = answer_with(question(), Some(reply)).await;
    assert_eq!(seen.prompt, "Which layout?");
    assert!(!seen.is_password);
    assert!(seen.allow_custom);
    assert!(seen.request_id.starts_with("ask_user-call-1-"));
    let labels: Vec<&str> = seen.options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "Keep the folder",
            "Move the repo out",
            "Plain string option"
        ]
    );
    assert_eq!(seen.options[0].description, "Adds SKILL.md in place");
    let output = output.unwrap();
    // The label comes from the server's own option list, not the reply.
    assert_eq!(
        output.output,
        "The user selected option 2: Move the repo out"
    );
    assert_eq!(output.metadata.unwrap()["answer"]["kind"], "choice");
}

#[tokio::test]
async fn reports_custom_text_and_dismissal() {
    let custom = UserQuestionAnswer::Custom {
        text: "Do both".into(),
    }
    .encode();
    let (_, output) = answer_with(question(), Some(custom)).await;
    assert_eq!(
        output.unwrap().output,
        "The user typed their own answer: Do both"
    );

    let dismissed = UserQuestionAnswer::Dismissed.encode();
    let (_, output) = answer_with(question(), Some(dismissed)).await;
    assert!(output.unwrap().output.contains("dismissed the question"));

    // A legacy client replying with a raw line is treated as a typed answer.
    let (_, output) = answer_with(question(), Some("third\n".into())).await;
    assert_eq!(
        output.unwrap().output,
        "The user typed their own answer: third"
    );
}

#[tokio::test]
async fn rejects_out_of_range_choice_and_disallowed_custom_answers() {
    let out_of_range = UserQuestionAnswer::Choice {
        index: 7,
        label: "x".into(),
    }
    .encode();
    let (_, output) = answer_with(question(), Some(out_of_range)).await;
    assert!(output.unwrap().output.contains("dismissed"));

    let mut strict = question();
    strict["allow_custom"] = json!(false);
    let custom = UserQuestionAnswer::Custom { text: "x".into() }.encode();
    let (seen, output) = answer_with(strict, Some(custom)).await;
    assert!(!seen.allow_custom);
    assert!(output.unwrap().output.contains("dismissed"));
}

#[tokio::test]
async fn fails_fast_without_a_client_or_when_the_client_goes_away() {
    let error = AskUserTool::new()
        .execute(question(), context(None))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("numbered list"));

    let (tx, rx) = mpsc::unbounded_channel::<StdinInputRequest>();
    drop(rx);
    let error = AskUserTool::new()
        .execute(question(), context(Some(tx)))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("No interactive client"));

    let (_, output) = answer_with(question(), None).await;
    assert!(output.unwrap_err().to_string().contains("disconnected"));
}

#[tokio::test]
async fn times_out_instead_of_waiting_forever() {
    let (tx, mut rx) = mpsc::unbounded_channel::<StdinInputRequest>();
    let tool = AskUserTool {
        timeout: Duration::from_millis(20),
    };
    let run = tokio::spawn(async move { tool.execute(question(), context(Some(tx))).await });
    let _pending = rx.recv().await.unwrap();
    let error = run.await.unwrap().unwrap_err();
    assert!(error.to_string().contains("No answer within"));
}

#[tokio::test]
async fn validates_input() {
    for input in [
        json!({"question": "q", "options": []}),
        json!({"question": "  ", "options": ["a"]}),
        json!({"question": "q", "options": ["a", "a "]}),
        json!({"question": "q", "options": [" "]}),
        json!({"question": "q", "options": ["1","2","3","4","5","6","7","8","9","10"]}),
        json!({"question": "q", "options": ["a"], "unexpected": true}),
        json!({"options": ["a"]}),
    ] {
        let (tx, _rx) = mpsc::unbounded_channel::<StdinInputRequest>();
        assert!(
            AskUserTool::new()
                .execute(input.clone(), context(Some(tx)))
                .await
                .is_err(),
            "{input}"
        );
    }
}

#[test]
fn long_labels_are_truncated_to_one_line() {
    let label = single_line(&"word ".repeat(100), MAX_LABEL_CHARS);
    assert_eq!(label.chars().count(), MAX_LABEL_CHARS);
    assert!(label.ends_with('…'));
    assert!(!label.contains('\n'));
}
