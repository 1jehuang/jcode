#![allow(clippy::await_holding_lock)]
use super::*;

fn context() -> ToolContext {
    ToolContext {
        session_id: "a2a-test".into(),
        message_id: "message".into(),
        tool_call_id: "call".into(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: crate::tool::ToolExecutionMode::Direct,
    }
}

fn configure(home: &Path, peer: Value) {
    let path = home.join("a2a.json");
    fs::write(&path, json!({"agents":{"example":peer}}).to_string()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[test]
fn reject_unsafe_aliases_credentials_and_urls() {
    let dir = tempfile::tempdir().unwrap();
    for key in [".", "..", "../other", "a/b", "a\\b", "https://other", ""] {
        assert!(check_alias(key).is_err());
    }
    for peer in [
        json!({"endpoint":"http://example.org"}),
        json!({"endpoint":"https://user:pass@example.org"}),
        json!({"endpoint":"https://example.org/?token=hidden"}),
        json!({"endpoint":"https://example.org","token_env":"PATH"}),
    ] {
        configure(dir.path(), peer);
        assert!(resolve(dir.path(), "example").is_err());
    }
    for extra in [
        "endpoint",
        "token_env",
        "token",
        "confirmed",
        "allowed_actions",
    ] {
        let input = json!({"action":"send","alias":"example","message":"test",(extra):"invalid"});
        assert!(serde_json::from_value::<Args>(input).is_err());
    }
}

#[cfg(unix)]
#[test]
fn token_files_are_private_and_not_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    configure(home, json!({"endpoint":"http://127.0.0.1:8080"}));
    assert!(resolve(home, "example").unwrap().1.is_none());
    configure(
        home,
        json!({"endpoint":"http://127.0.0.1:8080","default_context_id":"chat"}),
    );
    assert_eq!(
        resolve(home, "example")
            .unwrap()
            .0
            .default_context_id
            .as_deref(),
        Some("chat")
    );
    fs::create_dir(home.join("a2a-tokens")).unwrap();
    let path = home.join("a2a-tokens/example");
    fs::write(&path, "sample\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(resolve(home, "example").is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        resolve(home, "example").unwrap().1.as_deref(),
        Some("sample")
    );
    fs::rename(&path, home.join("elsewhere")).unwrap();
    symlink(home.join("elsewhere"), &path).unwrap();
    assert!(resolve(home, "example").is_err());
}

#[tokio::test]
async fn approval_is_scoped_to_action_and_call() {
    let _guard = crate::storage::lock_test_env();
    let dir = tempfile::tempdir().unwrap();
    let _home = crate::tool::tests::TestHomeGuard::new(dir.path());
    let ctx = context();
    let peer: Peer = serde_json::from_value(
        json!({"endpoint":"https://example.org","allowed_actions":["discover","*"]}),
    )
    .unwrap();
    let mut args: Args =
        serde_json::from_value(json!({"action":"discover","alias":"example"})).unwrap();
    approve(&ctx, "example", &peer, &args).await.unwrap();
    assert!(SafetySystem::new().pending_requests().is_empty());
    args.action = "send".into();
    args.message = Some("hello".into());
    for allowed in [true, false] {
        let check = approve(&ctx, "example", &peer, &args);
        let decide = async {
            tokio::task::yield_now().await;
            let queue = SafetySystem::new().pending_requests();
            assert_eq!(queue.len(), 1);
            assert_eq!(queue[0].action, "a2a.send");
            safety::record_permission_via_file(&queue[0].id, allowed, "permissions_tui", None)
                .unwrap();
        };
        let (decision, ()) = tokio::join!(check, decide);
        assert_eq!(decision.is_ok(), allowed);
    }
}

#[tokio::test]
async fn sync_plan_uses_local_ids_and_rejects_stale_results() {
    let _guard = crate::storage::lock_test_env();
    let dir = tempfile::tempdir().unwrap();
    let _home = crate::tool::tests::TestHomeGuard::new(dir.path());
    let ctx = context();
    let todos = json!({"todos":[{"id":"local","content":"Delegate","priority":"high","status":"pending"},{"id":"other","content":"Review","priority":"high","status":"pending"}]});
    crate::tool::todo::TodoTool
        .execute(todos, ctx.clone())
        .await
        .unwrap();
    let original = local_task(&ctx, "Delegate").unwrap();
    let remote = |state: &str| json!({"id":"other","status":{"state":state}});
    sync_plan(&ctx, &original, &remote("input-required"))
        .await
        .unwrap();
    assert_eq!(local_task(&ctx, "local").unwrap().status, "in_progress");
    assert!(
        sync_plan(&ctx, &original, &remote("completed"))
            .await
            .is_err()
    );
    let current = local_task(&ctx, "local").unwrap();
    sync_plan(&ctx, &current, &remote("completed"))
        .await
        .unwrap();
    let saved = crate::todo::load_todos(&ctx.session_id).unwrap();
    assert_eq!(saved[0].status, "completed");
    assert_eq!(saved[1].status, "pending");
    for state in ["failed", "rejected", "canceled"] {
        assert_eq!(lifecycle(&remote(state)), Some("pending"));
    }
    assert_eq!(lifecycle(&remote("unknown")), None);
}

#[tokio::test]
async fn large_submissions_keep_a_receipt_without_inviting_duplicate_work() {
    let registry = crate::tool::Registry::empty();
    *registry.compaction().write().await =
        crate::compaction::CompactionManager::new().with_budget(1000);
    let body = json!({"result":{"id":"remote-123","artifacts":[{"text":"x".repeat(8000)}]}});
    for action in ["send", "stream"] {
        let output = remote_output("demo", action, body.clone());
        let guarded = registry.guard_context_overflow("a2a", output, false).await;
        assert_eq!(
            guarded.metadata.unwrap()["a2a_submission"]["task_id"],
            "remote-123"
        );
        assert!(guarded.output.contains("remote-123"));
        assert!(guarded.output.contains("a2a get"));
        assert!(!guarded.output.contains("repeat the same"));
        assert!(guarded.output.len() < 512);
    }
    assert!(remote_output("demo", "get", body).metadata.is_none());
}

#[tokio::test]
async fn accepted_direct_message_includes_a_bounded_utf8_prefix() {
    let registry = crate::tool::Registry::empty();
    *registry.compaction().write().await =
        crate::compaction::CompactionManager::new().with_budget(1000);
    let message = json!({"result":{"parts":[{"text":"📦".repeat(2000)}]}});
    let output = remote_output("demo", "send", message);
    let withheld = registry
        .guard_context_overflow("a2a", output.clone(), false)
        .await;
    assert!(!withheld.output.contains('📦'));
    let accepted = registry.guard_context_overflow("a2a", output, true).await;
    assert!(accepted.output.contains('📦'));
    assert!(accepted.output.contains("Do not resubmit"));
    assert!(accepted.output.len() <= 1200);
    assert_eq!(accepted.metadata, withheld.metadata);
}
