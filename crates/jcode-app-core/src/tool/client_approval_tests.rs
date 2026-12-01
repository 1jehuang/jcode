//! Purpose: Verify that gated tool calls wait for the routed client and that unrouted sessions run unasked.
//! Invariants: Routes are per test session id; no daemon or provider runs.
use super::*;
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;

fn ctx(session: &str) -> ToolContext {
    ToolContext {
        session_id: session.into(),
        message_id: session.into(),
        tool_call_id: "call-1".into(),
        working_dir: None,
        // Another attached client's channel must not receive approvals.
        stdin_request_tx: Some(unbounded_channel().0),
        graceful_shutdown_signal: None,
        execution_mode: ToolExecutionMode::AgentTurn,
    }
}

#[test]
fn gates_effects_but_not_reads_or_bookkeeping() {
    use super::super::policy::requires_client_approval as gated;
    for name in [
        "bash",
        "write",
        "edit",
        "apply_patch",
        "webfetch",
        "swarm",
        "mcp__x__y",
    ] {
        assert!(gated(name, &json!({}), false), "{name} must ask");
    }
    assert!(gated("read", &json!({}), true), "custom tools must ask");
    for name in ["read", "agentgrep", "batch", "todo", "ask_user"] {
        assert!(!gated(name, &json!({}), false), "{name} must not ask");
    }
    assert!(!gated("memory", &json!({"action": "recall"}), false));
    assert!(gated("memory", &json!({"action": "remember"}), false));
}

#[tokio::test]
async fn admit_waits_for_the_routed_client_and_honours_reject() {
    let session = "client-approval-roundtrip";
    let (client, mut requests) = unbounded_channel();
    let ctx = ctx(session);
    let call = |ctx: ToolContext| async move {
        admit("bash", &json!({"command": "touch x"}), &ctx, false).await
    };
    // Unrouted: nothing is asked.
    call(ctx.clone()).await.unwrap();

    route(session, client.clone());
    for allow in [false, true] {
        let gate = tokio::spawn(call(ctx.clone()));
        let Some(ClientInputRequest::ToolApproval(request)) = requests.recv().await else {
            panic!("expected a tool approval request");
        };
        assert_eq!(request.tool_name, "bash");
        assert_eq!(request.tool_call_id, "call-1");
        assert_eq!(request.input["command"], "touch x");
        request.response_tx.send(allow).unwrap();
        let result = gate.await.unwrap();
        assert_eq!(result.is_ok(), allow, "{result:?}");
    }
    // Reads never ask.
    admit("read", &json!({}), &ctx, false).await.unwrap();
    assert!(requests.try_recv().is_err());

    // A newer connection keeps its route when the old one leaves.
    let (newer, _newer_requests) = unbounded_channel();
    route(session, newer.clone());
    unroute(session, &client);
    assert!(approver(session).is_some());
    unroute(session, &newer);
    assert!(approver(session).is_none());

    // A routed client that is gone rejects.
    route(session, client);
    drop(requests);
    assert!(call(ctx).await.is_err());
    ROUTES.write().unwrap().remove(session);
}

#[tokio::test]
async fn provider_approver_exists_only_while_routed() {
    let session = "client-approval-approver";
    let (client, mut requests) = unbounded_channel();
    assert!(approver(session).is_none());
    route(session, client.clone());
    let approve = approver(session).unwrap();
    let answer = tokio::spawn(async move {
        let Some(ClientInputRequest::ToolApproval(request)) = requests.recv().await else {
            panic!("expected a tool approval request");
        };
        assert_eq!(request.tool_name, "Bash");
        assert_eq!(request.tool_call_id, "toolu_1");
        request.response_tx.send(false).unwrap();
    });
    assert!(!approve("toolu_1".into(), "Bash".into(), json!({"command": "rm x"})).await);
    answer.await.unwrap();
    unroute(session, &client);
}
