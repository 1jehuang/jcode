fn r28_history(session: &str, extra: serde_json::Value) -> crate::protocol::ServerEvent {
    let mut event =
        serde_json::json!({"type":"history", "id":91, "session_id":session, "messages":[]});
    event
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(event).expect("valid catalog/history fixture")
}

#[test]
fn r28_catalog_history_keeps_agent_settings_but_full_history_can_clear_them() {
    for authority in ["server_name", "server_version", "is_canary", "new_session"] {
        with_temp_jcode_home(|| {
            let rt = tokio::runtime::Runtime::new().unwrap();
            let _guard = rt.enter();
            let mut app = create_test_app();
            app.is_remote = true;
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            app.handle_server_event(
                r28_history(
                    "catalog-settings",
                    serde_json::json!({
                        "server_name":"maple", "subagent_model":"future-subagent",
                        "agent_model_overrides":{"review":"future-review", "judge":"future-judge"},
                        "autoreview_enabled":true, "autojudge_enabled":true
                    }),
                ),
                &mut remote,
            );
            let overrides = app.session.agent_model_overrides.clone();
            assert_eq!(overrides.len(), 2);
            for _ in 0..2 {
                app.handle_server_event(
                    r28_history("catalog-settings", serde_json::json!({})),
                    &mut remote,
                );
                assert_eq!(
                    app.session.subagent_model.as_deref(),
                    Some("future-subagent")
                );
                assert_eq!(app.session.agent_model_overrides, overrides);
                assert_eq!(app.session.autoreview_enabled, Some(true));
                assert_eq!(app.session.autojudge_enabled, Some(true));
                assert!(app.autoreview_enabled && app.autojudge_enabled);
            }
            // A legacy/partial snapshot may still carry an explicit opt-out.
            app.handle_server_event(
                r28_history(
                    "catalog-settings",
                    serde_json::json!({"autoreview_enabled":false}),
                ),
                &mut remote,
            );
            assert_eq!(app.session.autoreview_enabled, Some(false));
            assert!(!app.autoreview_enabled);
            assert_eq!(app.session.autojudge_enabled, Some(true));
            assert!(app.autojudge_enabled);
            assert_eq!(
                app.session.subagent_model.as_deref(),
                Some("future-subagent")
            );
            assert_eq!(app.session.agent_model_overrides, overrides);
            let mut full = serde_json::json!({});
            if authority == "is_canary" {
                full[authority] = serde_json::json!(false);
            } else if authority != "new_session" {
                full[authority] = serde_json::json!("confirmed");
            }
            let session = if authority == "new_session" {
                "different-session"
            } else {
                "catalog-settings"
            };
            app.handle_server_event(r28_history(session, full), &mut remote);
            assert_eq!(
                app.session.subagent_model, None,
                "authoritative {authority}"
            );
            assert!(app.session.agent_model_overrides.is_empty());
            assert_eq!(app.session.autoreview_enabled, None);
            assert_eq!(app.session.autojudge_enabled, None);
            assert_eq!(
                app.autoreview_enabled,
                crate::config::config().autoreview.enabled
            );
            assert_eq!(
                app.autojudge_enabled,
                crate::config::config().autojudge.enabled
            );
        });
    }
}

#[test]
fn r28_upstream_names_only_catalog_already_fetches_repeated_model_routes() {
    use tokio::io::AsyncBufReadExt;
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_session_id = Some("catalog-control".into());
        rt.block_on(async {
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            remote.mark_history_loaded();
            let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
            let route = |provider: &str| crate::provider::ModelRoute {
                model: "repeated-model".into(),
                provider: provider.into(),
                api_method: format!("openai-compatible:{provider}"),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            };
            app.remote_available_entries = vec!["repeated-model".into()];
            app.remote_model_options = vec![route("old-gateway")];
            app.handle_server_event(
                crate::protocol::ServerEvent::AvailableModelsUpdated {
                    provider_name: None,
                    provider_model: None,
                    available_models: vec!["repeated-model".into()],
                    available_model_routes: vec![],
                },
                &mut remote,
            );
            assert!(app.model_catalog_after_history, "already on upstream");
            remote::handle_tick(&mut app, &mut remote).await;
            let mut request_id = None;
            for _ in 0..8 {
                let mut line = String::new();
                tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    reader.read_line(&mut line),
                )
                .await
                .unwrap()
                .unwrap();
                if let crate::protocol::Request::GetModelCatalog { id, .. } =
                    serde_json::from_str(&line).unwrap()
                {
                    request_id = Some(id);
                    break;
                }
            }
            assert!(
                request_id.is_some(),
                "names-only update must trigger full hydration"
            );
            assert!(!app.model_catalog_after_history);
            app.open_model_picker();
            app.handle_server_event(
                r28_history(
                    "catalog-control",
                    serde_json::json!({
                        "id":request_id.unwrap(), "available_models":["repeated-model"],
                        "available_model_routes":[route("old-gateway"),route("new-gateway")]
                    }),
                ),
                &mut remote,
            );
            let picker = app
                .inline_interactive_state
                .as_ref()
                .expect("model picker stays open");
            assert!(
                picker.entries.iter().any(|entry| entry
                    .options
                    .iter()
                    .any(|option| option.provider == "new-gateway")),
                "full reply adds a route for an already-known model name"
            );
        });
    });
}
