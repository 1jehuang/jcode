#[test]
fn manual_subagent_local_command_routes_spawn_and_continuation_through_swarm() {
    struct CaptureSwarm(tokio::sync::mpsc::UnboundedSender<serde_json::Value>);
    #[async_trait::async_trait]
    impl crate::tool::Tool for CaptureSwarm {
        fn name(&self) -> &str {
            "swarm"
        }
        fn description(&self) -> &str {
            "capture manual routing"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type":"object"})
        }
        async fn execute(
            &self,
            input: serde_json::Value,
            _: crate::tool::ToolContext,
        ) -> Result<crate::tool::ToolOutput> {
            self.0.send(input).unwrap();
            Ok(crate::tool::ToolOutput::new("captured"))
        }
    }
    with_temp_jcode_home(|| {
        let runtime_dir = tempfile::tempdir().unwrap();
        let _tmp = EnvRestoreGuard::set("TMPDIR", runtime_dir.path());
        let _test = EnvRestoreGuard::set("JCODE_TEST_SESSION", "1");
        let _socket = EnvRestoreGuard::capture(["JCODE_SOCKET"]);
        crate::env::remove_var("JCODE_SOCKET");
        let mut app = create_test_app();
        app.session.subagent_model = Some("user-pinned-model".into());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            app.registry.register("swarm".into(), Arc::new(CaptureSwarm(tx))).await;
            for (command, expected) in [
                ("--model profile:model review changes", serde_json::json!({
                    "action":"spawn", "label":"review changes", "prompt":"review changes", "model":"profile:model"
                })),
                ("review defaults", serde_json::json!({
                    "action":"spawn", "label":"review defaults", "prompt":"review defaults", "model":null
                })),
                ("--continue worker inspect tests", serde_json::json!({
                    "action":"message", "to_session":"worker", "message":"inspect tests", "delivery":"wake"
                })),
            ] {
                assert!(super::commands::handle_session_command(
                    &mut app, &format!("/subagent {command}"),
                ));
                let input = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
                assert_eq!(input, expected);
            }
        });
    });
}

#[test]
fn test_subagent_model_command_sets_and_resets_session_preference() {
    let mut app = create_test_app();

    assert!(super::commands::handle_session_command(
        &mut app,
        "/subagent-model gpt-5.4"
    ));
    assert_eq!(app.session.subagent_model.as_deref(), Some("gpt-5.4"));

    assert!(super::commands::handle_session_command(
        &mut app,
        "/subagent-model inherit"
    ));
    assert_eq!(app.session.subagent_model, None);
}
