const LEGACY_UPLOAD_TIMEOUT: &str = concat!(
    "hosted turn not replayable: 408 Request Timeout: body read timeout. ",
    "Your message did not fully reach the gateway, likely because the network connection dropped. ",
    "It was not resent, so send it again once you are back online."
);

#[test]
fn serverless_upload_exhaustion_restores_the_draft_without_replaying_or_offering_f2() {
    use crate::network_retry::{HostedTurnStop, SERVERLESS_UPLOAD_EXHAUSTED, hosted_turn_stop};
    use crate::tui::app::input::PreparedInput;

    isolated(async {
        for receipt in [SERVERLESS_UPLOAD_EXHAUSTED, LEGACY_UPLOAD_TIMEOUT] {
            assert_eq!(hosted_turn_stop(receipt), Some(HostedTurnStop::RetryBudget));
            for edited in [false, true] {
                let mut app = fixture();
                let mut remote = RemoteConnection::dummy();
                remote.set_session_id(SID.into());
                handle_server_event(&mut app, history(), &mut remote);
                app.set_input_for_test("");
                let draft = "Check @file [image 1]";
                remote::submit_prepared_remote_input(
                    &mut app,
                    &mut remote,
                    PreparedInput {
                        raw_input: draft.into(),
                        expanded: "Check expanded file [image 1]".into(),
                        images: image("earlier"),
                        file_chips: vec![],
                    },
                )
                .await
                .unwrap();
                let id = app.current_message_id.unwrap();
                let next = remote.next_request_id_for_test();
                let identity = crate::protocol::TurnIdentity {
                    runtime_generation: "daemon".into(),
                    turn_id: 5,
                };
                let start = ServerEvent::TurnStarted {
                    identity: identity.clone(),
                };
                handle_server_event(&mut app, start, &mut remote);
                if edited {
                    app.input = "newer [image 1]".into();
                    app.pending_images = image("newer");
                    app.cursor_pos = 3;
                }
                let before = app.display_messages().len();
                let terminal = ServerEvent::TurnEvent {
                    identity,
                    event: Box::new(unknown_error(id, receipt)), // includes Retry-After: 0
                };
                assert!(
                    handle_server_event(&mut app, terminal, &mut remote),
                    "a settled upload must repaint without another keypress"
                );
                let notices = &app.display_messages()[before..];
                assert_eq!(notices.len(), if edited { 2 } else { 1 });
                assert_eq!(notices[0].role, "error");
                assert_eq!(notices[0].content, SERVERLESS_UPLOAD_EXHAUSTED);
                assert!(!app.is_processing && app.current_message_id.is_none());
                assert!(app.local_resume.is_none());
                assert!(app.pending_fallback_offer.is_none());
                assert!(app.pending_provider_failover.is_none());
                if edited {
                    assert!(notices[1].content.contains("Ctrl+S"));
                    assert_eq!(app.input, "newer [image 1]");
                    assert_eq!(app.pending_images, image("newer"));
                    assert_eq!(app.cursor_pos, 3);
                    app.input.clear();
                    app.pending_images.clear();
                    assert!(app.recall_hosted_draft());
                }
                assert_eq!(app.input, draft);
                assert_eq!(app.pending_images, image("earlier"));
                assert!(!app.has_hosted_draft());
                no_resend(&app);
                remote::process_remote_followups(&mut app, &mut remote).await;
                assert!(!remote::dispatch_due_remote_retry(&mut app, &mut remote).await);
                assert_eq!(remote.next_request_id_for_test(), next);
            }
        }
    });
}

#[test]
fn serverless_upload_notices_require_an_exact_error_receipt() {
    use crate::network_retry::{HostedTurnStop::*, SERVERLESS_UPLOAD_EXHAUSTED, hosted_turn_stop};

    isolated(async {
        let mut app = fixture();
        for receipt in [SERVERLESS_UPLOAD_EXHAUSTED, LEGACY_UPLOAD_TIMEOUT] {
            let nested = format!("hosted turn not replayable: tool failed: {receipt}");
            let unknown = format!("hosted turn outcome unknown: {receipt}");
            let extra = format!("{receipt} (later error)");
            assert_eq!(hosted_turn_stop(&nested), Some(CommittedWork));
            assert_eq!(hosted_turn_stop(&unknown), Some(Unknown));
            assert!(app.local_resume_target(&nested).is_some());
            for message in [&nested, &unknown, &extra] {
                assert_ne!(
                    App::compact_provider_failure(message),
                    SERVERLESS_UPLOAD_EXHAUSTED
                );
            }
            app.replace_display_messages(vec![
                DisplayMessage::error(receipt),
                DisplayMessage::user(receipt),
                DisplayMessage::error(unknown.clone()),
            ]);
            assert_eq!(
                app.display_messages()[0].content,
                SERVERLESS_UPLOAD_EXHAUSTED
            );
            assert_eq!(app.display_messages()[1].content, receipt);
            assert_eq!(app.display_messages()[2].content, unknown);
            assert!(!app.has_hosted_draft());
            assert_eq!(app.input, "unsubmitted draft");
        }
    });
}
