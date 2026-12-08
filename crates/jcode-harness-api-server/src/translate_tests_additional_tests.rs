use super::*;

#[test]
fn session_mutations_correlate_interleaved_terminals_after_receipt() {
    for scoped in [false, true] {
        let mut state = state_with_session();
        if scoped {
            state.legacy_event_to_api(&json!({
                "type":"turn_state", "session_id":state.session_id,
                "runtime_generation":"runtime", "latest_turn_id":0,
            }));
        }
        // Include every invalid environment from the issue's SDK reproduction.
        // The bridge forwards string maps for daemon validation, not success.
        let requests = [
            json!({"id":71,"req":"set_session_env","env":{"BAD=KEY":"v"}}),
            json!({"id":72,"req":"set_session_env","env":{"BAD":"nul\0value"}}),
            json!({"id":73,"req":"set_session_env","env":{"JCODE_SESSION_ID":"x"}}),
            json!({"id":74,"req":"set_session_env","env":{"":"v"}}),
            json!({"id":75,"req":"set_session_env","env":{"GOOD":"v"}}),
            json!({"id":76,"req":"rename_session","title":"idle title"}),
            json!({"id":77,"req":"set_session_saved","saved":true}),
        ];
        let mut ids = Vec::new();
        for request in &requests {
            let outbound = state.api_request_to_legacy(request);
            let [Outbound::Legacy(legacy)] = outbound.as_slice() else {
                panic!("{request}: {outbound:?}");
            };
            let id = legacy["id"].as_u64().unwrap();
            assert!(
                state
                    .legacy_event_to_api(&json!({"type":"ack","id":id}))
                    .is_empty(),
                "receipt must not resolve {request}"
            );
            ids.push(id);
        }
        assert_eq!(state.pending_simple.len(), requests.len());
        // Deliver terminals in reverse order. A terminal must resolve only its
        // own API request, even when all receipts precede all completions.
        for index in (0..requests.len()).rev() {
            let succeeds = index >= 4;
            let terminal = if succeeds {
                json!({"type":"done","id":ids[index]})
            } else {
                json!({"type":"error","id":ids[index],"message":"Invalid session environment"})
            };
            assert_eq!(
                state.legacy_event_to_api(&terminal),
                vec![ServerFrame::reply(
                    requests[index]["id"].as_u64().unwrap(),
                    if succeeds {
                        ApiEvent::Ok
                    } else {
                        ApiEvent::Error {
                            code: ErrorCode::Internal,
                            message: "Invalid session environment".into(),
                        }
                    }
                )],
                "scoped={scoped}, request={}",
                requests[index]
            );
            assert_eq!(state.pending_simple.len(), index);
            assert!(!state.observed_turn_active);
            assert!(state.pending_message_id.is_none());
        }
        assert!(state.pending_control_done_ids.is_empty());
        assert!(state.pending_activity_snapshots.is_empty());
    }
}

#[test]
fn receipt_only_controls_keep_ack_compatibility() {
    for mut request in [
        json!({"req":"cancel"}),
        json!({"req":"soft_interrupt","content":"next"}),
        json!({"req":"notify_auth_changed","provider":"openai"}),
        json!({"req":"invalidate_usage","provider":"openai"}),
        json!({"req":"invalidate_usage","provider":"claude"}),
        json!({"req":"cancel_soft_interrupts"}),
        json!({"req":"background_tool"}),
    ] {
        let mut state = state_with_session();
        request["id"] = json!(7);
        let actions = state.api_request_to_legacy(&request);
        let [Outbound::Legacy(legacy)] = actions.as_slice() else {
            panic!("{request}: {actions:?}");
        };
        assert_eq!(
            state.legacy_event_to_api(&json!({"type":"ack","id":legacy["id"]})),
            vec![ServerFrame::reply(7, ApiEvent::Ok)],
            "{request}"
        );
        assert!(state.pending_simple.is_empty());
    }
}

#[path = "translate_tests/rewind_tests.rs"]
mod rewind;

#[test]
fn session_list_exposes_durable_edit_stats_without_phantom_sidecar_sessions() {
    let home = ScopedJcodeHome::new("edit-stats-list");
    write_session_record(&home.path, "session_edits", Path::new("/workspace"));
    let stats = jcode_harness_api::SessionEditStats {
        added: 42,
        removed: 9,
        approximate: false,
    };
    jcode_harness_api::record_session_edit(&home.path.join("sessions"), "session_edits", stats)
        .unwrap();
    let mut state = BridgeState::default();
    let out = state.api_request_to_legacy(&json!({"req":"list_sessions","id":77}));
    let Outbound::Reply(frame) = &out[0] else {
        panic!("expected direct reply")
    };
    let ApiEvent::Sessions { sessions } = &frame.event else {
        panic!("expected sessions")
    };
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, "session_edits");
    assert_eq!(sessions[0].edit_stats, Some(stats));
    // Repeated refresh reads the updated sidecar, without a daemon restart.
    jcode_harness_api::record_session_edit(&home.path.join("sessions"), "session_edits", stats)
        .unwrap();
    let out = state.api_request_to_legacy(&json!({"req":"list_sessions","id":78}));
    let Outbound::Reply(frame) = &out[0] else {
        panic!("expected direct reply")
    };
    let ApiEvent::Sessions { sessions } = &frame.event else {
        panic!("expected sessions")
    };
    assert_eq!(sessions[0].edit_stats.unwrap().added, 84);
}

fn markdown_panel() -> Value {
    json!({"focused_page_id":"notes","pages":[{"id":"notes","title":"Notes",
        "file_path":"/notes.md","format":"markdown","source":"managed",
        "content":"# Notes\n```mermaid\ngraph LR; A-->B\n```","updated_at_ms":42}]})
}

#[test]
fn pdf_panels_opt_in_and_survive_native_api_attach_reconnect_and_live_updates() {
    let snapshot = json!({"focus_revision":123,"focused_page_id":"report","pages":[{
        "id":"report","title":"Report","file_path":"/report.pdf","format":"pdf",
        "source":"linked_file","content":"PDF document fallback","updated_at_ms":42,
        "pdf_data":"JVBERi0xLjQKJSVFT0Y="
    }]});
    for action in ["create_session", "attach_session"] {
        let mut state = BridgeState::default();
        let actions = state.api_request_to_legacy(&json!({
            "req":action,"id":71,"session_id":"recover","working_dir":"/workspace"
        }));
        assert!(actions.iter().any(|action| matches!(action,
            Outbound::Legacy(request) if request["type"] == "subscribe"
                && request["supports_pdf_panels"] == true
        )));
    }
    let mut state = BridgeState::default();
    for _ in 0..2 {
        let (mut history, reply) = recovery_attach(&mut state, Some("recover"));
        history["side_panel"] = snapshot.clone();
        state.legacy_event_to_api(&reply);
        assert_panel(
            &state.legacy_event_to_api(&history),
            "recover",
            snapshot.clone(),
        );
        assert_panel(
            &state.legacy_event_to_api(&json!({
                "type":"side_panel_state","snapshot":snapshot
            })),
            "recover",
            snapshot.clone(),
        );
    }
}

fn assert_panel(frames: &[ServerFrame], session: &str, snapshot: Value) {
    let panels: Vec<_> = frames
        .iter()
        .filter(|f| matches!(f.event, ApiEvent::SidePanelState { .. }))
        .collect();
    assert_eq!(panels.len(), 1);
    assert_eq!(
        panels[0],
        &ServerFrame::event(ApiEvent::SidePanelState {
            session_id: session.into(),
            snapshot: serde_json::from_value(snapshot).unwrap(),
        })
    );
}

#[test]
fn side_panel_live_updates_preserve_content_focus_and_session_routing() {
    let mut state = state_with_session();
    for snapshot in [markdown_panel(), json!({})] {
        assert_panel(
            &state.legacy_event_to_api(&json!({"type":"side_panel_state", "snapshot":snapshot})),
            "s1",
            snapshot,
        );
    }
    assert_panel(
        &state.legacy_event_to_api(
            &json!({"type":"side_panel_state", "session_id":"other", "snapshot":markdown_panel()}),
        ),
        "other",
        markdown_panel(),
    );
    assert_eq!(state.session_id.as_deref(), Some("s1"));
    for snapshot in [Value::Null, json!({"pages":"broken"})] {
        assert!(
            state
                .legacy_event_to_api(&json!({"type":"side_panel_state","snapshot":snapshot}))
                .is_empty()
        );
    }
    assert!(
        BridgeState::default()
            .legacy_event_to_api(&json!({"type":"side_panel_state", "snapshot":markdown_panel()}))
            .is_empty()
    );
}

#[test]
fn side_panel_attach_and_reconnect_hydrate_in_either_order_and_clear_empty() {
    for history_first in [false, true] {
        for target in [None, Some("recover")] {
            let mut state = BridgeState::default();
            for snapshot in [Some(markdown_panel()), None] {
                let (mut history, state_reply) = recovery_attach(&mut state, target);
                if let Some(snapshot) = &snapshot {
                    history["side_panel"] = snapshot.clone();
                }
                if !history_first {
                    state.legacy_event_to_api(&state_reply);
                }
                assert_panel(
                    &state.legacy_event_to_api(&history),
                    "recover",
                    snapshot.unwrap_or(json!({})),
                );
                if history_first {
                    state.legacy_event_to_api(&state_reply);
                }
                assert!(state.legacy_event_to_api(&history).is_empty());
            }
        }
    }
}

#[test]
fn side_panel_state_hydration_requires_correlated_attachment() {
    let mut state = BridgeState::default();
    let (_, mut reply) = recovery_attach(&mut state, Some("recover"));
    reply["side_panel"] = markdown_panel();
    let mut wrong = reply.clone();
    wrong["session_id"] = json!("other");
    assert!(state.legacy_event_to_api(&wrong).is_empty());
    wrong = reply.clone();
    wrong["id"] = json!(u64::MAX);
    assert!(state.legacy_event_to_api(&wrong).is_empty());
    assert_panel(
        &state.legacy_event_to_api(&reply),
        "recover",
        markdown_panel(),
    );
}

#[test]
fn side_panel_history_refresh_hydrates_but_catalog_does_not_clear_panel() {
    let mut state = state_with_session();
    let actions =
        state.api_request_to_legacy(&json!({"req":"get_history", "id":12, "session_id":"s1"}));
    let Outbound::Legacy(request) = &actions[0] else {
        panic!("history request")
    };
    assert_panel(&state.legacy_event_to_api(&json!({"type":"history", "id":request["id"], "session_id":"s1", "messages":[], "side_panel":markdown_panel()})), "s1", markdown_panel());
    let (_, _) = recovery_attach(&mut state, Some("recover"));
    let id = state.pending_model_probe.unwrap();
    let frames =
        state.legacy_event_to_api(&json!({"type":"history", "id":id, "session_id":"recover"}));
    assert!(
        !frames
            .iter()
            .any(|f| matches!(f.event, ApiEvent::SidePanelState { .. }))
    );
}
