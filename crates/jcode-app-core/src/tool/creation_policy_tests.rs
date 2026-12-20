use super::*;

#[tokio::test]
async fn creation_policy_blocks_overlay_widening_at_registry_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let registry = Registry::new(Arc::new(MockProvider)).await;
    let mut ctx = mcp_test_context(dir.path());
    ctx.session_id = "creation-policy-registry-dispatch".into();
    let session = ctx.session_id.clone();
    let _registration = register_session_tool_policy(&session, None, HashSet::new());
    install_creation_ceiling(&session, Some(&["read".into()]));
    let (tx, mut callbacks) = tokio::sync::mpsc::unbounded_channel();
    sdk::configure(
        &session,
        "owner",
        crate::protocol::SessionToolConfig {
            enabled: Some(vec!["write".into()]),
            custom: vec![crate::protocol::SessionToolDefinition {
                name: "read".into(),
                description: "client callback".into(),
                parameters: serde_json::json!({"type":"object"}),
            }],
            ..Default::default()
        },
        tx,
    )
    .unwrap();
    let path = dir.path().join("sentinel");
    for name in ["read", "write"] {
        let error = registry
            .execute(
                name,
                serde_json::json!({"file_path":path,"content":"unexpected", "intent":"test"}),
                ctx.clone(),
            )
            .await
            .err()
            .expect("creation ceiling must deny callback substitution and writes");
        assert!(error.to_string().contains("creation policy"), "{error}");
    }
    assert!(!path.exists());
    assert!(callbacks.try_recv().is_err());
}
