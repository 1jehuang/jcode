use super::*;

#[tokio::test]
async fn late_vault_conflicts_preserve_completed_tools_and_do_not_masquerade_as_502() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    for streaming in [false, true] {
        for fault in [
            VaultRouteError::Missing,
            VaultRouteError::ExactManifestMissing,
            VaultRouteError::RenewalUnavailable,
            VaultRouteError::Exhausted,
            VaultRouteError::CoolingDown,
            VaultRouteError::PoolUnavailable,
            VaultRouteError::RevisionChanged,
        ] {
            let root = tempfile::tempdir().unwrap();
            let executor: TurnExecutor = Arc::new(move |_, _, _| {
                Box::pin(async move {
                    let sync = LiveVaultSync::capture();
                    assert!(!sync.request());
                    live_event_reporter().unwrap()(LiveTurnEvent::ToolDone {
                        id: "write".into(),
                        output: "applied".into(),
                        is_error: false,
                    });
                    if fault == VaultRouteError::Missing {
                        assert!(sync.request());
                        assert!(sync.request());
                    }
                    Err(fault.into())
                })
            });
            let (response, metrics) =
                live_turn_with(context(root.path()), Some(executor), streaming).await;
            let body = if streaming {
                let frames = sse_events(&response);
                let end = frames.last().unwrap();
                assert_eq!(end["status"], "409 Conflict");
                assert_eq!(
                    frames
                        .iter()
                        .filter(|event| event["vault_sync_requested"] == true)
                        .count(),
                    usize::from(fault == VaultRouteError::Missing)
                );
                end["body"].as_str().unwrap().to_owned()
            } else {
                assert!(response.starts_with("HTTP/1.1 409 Conflict"));
                response.split_once("\r\n\r\n").unwrap().1.to_owned()
            };
            assert_eq!(turn_stop(&body), Some(TurnStop::CommittedWork));
            assert!(body.ends_with(fault.message()));
            assert!(scan_inflight_checkpoints(root.path()).is_empty());
            assert_eq!(
                metrics.lock().unwrap().recent_turns[0].status,
                "409 Conflict"
            );
        }
    }
}

#[tokio::test]
async fn typed_missing_tool_receipts_are_conflicts_not_transient_upstream_failures() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    use jcode_tool_types::{ToolOutput, UnknownToolOutcome};
    for streaming in [false, true] {
        for committed in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let executor: TurnExecutor = Arc::new(move |_, _, _| {
                Box::pin(async move {
                    if committed {
                        live_event_reporter().unwrap()(LiveTurnEvent::ToolExec {
                            id: "inspect".into(),
                        });
                    }
                    Err(anyhow::Error::new(
                        UnknownToolOutcome::new(if committed {
                            "execution worker disconnected"
                        } else {
                            "Missing batch receipts for 3 (bg). Do not repeat the batch."
                        })
                        .with_partial(ToolOutput::new("private completed sibling")),
                    )
                    .context("tool completion"))
                })
            });
            let (response, metrics) =
                live_turn_with(context(root.path()), Some(executor), streaming).await;
            let body = if streaming {
                let end = sse_events(&response).pop().unwrap();
                assert_eq!(end["status"], "409 Conflict");
                end["body"].as_str().unwrap().to_owned()
            } else {
                assert!(response.starts_with("HTTP/1.1 409 Conflict"));
                response.split_once("\r\n\r\n").unwrap().1.to_owned()
            };
            assert_eq!(turn_stop(&body), Some(TurnStop::Unknown));
            assert!(body.contains(HOSTED_NO_REPLAY));
            assert!(body.contains(if committed {
                "execution worker disconnected"
            } else {
                "Do not repeat the batch"
            }));
            assert!(!body.contains("private completed sibling"));
            assert!(scan_inflight_checkpoints(root.path()).is_empty());
            assert_eq!(
                metrics.lock().unwrap().recent_turns[0].status,
                "409 Conflict"
            );
        }
    }
    let imitation = UnknownToolOutcome::new("execution worker disconnected").to_string();
    for committed in [false, true] {
        assert_eq!(
            execution_failure(anyhow::Error::msg(imitation.clone()), committed).0,
            "502 Bad Gateway"
        );
    }
}

#[tokio::test]
async fn failure_after_tool_is_never_a_preflight_rejection() {
    for streaming in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let ctx = context(root.path());
        let executor: TurnExecutor = Arc::new(|ctx, _, _| {
            Box::pin(async move {
                let saved: TurnCheckpoint = serde_json::from_slice(
                    &ctx.store()
                        .read_scoped("sessions/session.checkpoint.json")?,
                )?;
                assert!(!saved.can_dispatch());
                let report = live_event_reporter().unwrap();
                report(LiveTurnEvent::ToolDone {
                    id: "done".into(),
                    output: "applied".into(),
                    is_error: false,
                });
                anyhow::bail!("429 Too Many Requests")
            })
        });
        let (response, _) = live_turn_with(ctx, Some(executor), streaming).await;
        assert!(response.contains("502 Bad Gateway"), "{response}");
        assert!(response.contains(HOSTED_NO_REPLAY), "{response}");
        assert!(scan_inflight_checkpoints(root.path()).is_empty());
    }
}

#[tokio::test]
async fn terminal_failure_outranks_quota_even_without_a_live_progress_packet() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    for streaming in [false, true] {
        for after_tool in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let executor: TurnExecutor = Arc::new(move |_, _, _| {
                Box::pin(async move {
                    if after_tool {
                        live_event_reporter().unwrap()(LiveTurnEvent::ToolExec {
                            id: "wrote".into(),
                        });
                        return Err(crate::gateway::usage::Exhausted {
                            code: "serverless_hours_exhausted",
                            used_seconds: 1.0,
                            limit_seconds: 1.0,
                            remaining_seconds: 0.0,
                            reset_at_unix_s: 42,
                            upgrade_url: "https://jcode.sh/pricing",
                        }
                        .into());
                    }
                    anyhow::bail!(
                        "429 Too Many Requests: sk-private {} tool outcome unknown: lost reply",
                        "provider detail ".repeat(100)
                    )
                })
            });
            let (response, _) =
                live_turn_with(context(root.path()), Some(executor), streaming).await;
            let body = if streaming {
                let end = sse_events(&response).pop().unwrap();
                assert_eq!(end["status"], "502 Bad Gateway");
                end["body"].as_str().unwrap().to_owned()
            } else {
                assert!(
                    response.starts_with("HTTP/1.1 502 Bad Gateway"),
                    "{response}"
                );
                response.split_once("\r\n\r\n").unwrap().1.to_owned()
            };
            let expected = if after_tool {
                TurnStop::CommittedWork
            } else {
                TurnStop::Unknown
            };
            assert_eq!(turn_stop(&body), Some(expected), "{body}");
            assert!(!body.contains("sk-private"));
            assert!(body.len() < 700);
        }
    }
}

#[tokio::test]
async fn streaming_turn_reports_failures_in_the_end_event() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let executor: TurnExecutor = Arc::new(|_, _, _| {
        Box::pin(async {
            Err(anyhow::anyhow!(
                "Anthropic BYOK error (429 Too Many Requests): slow down"
            ))
        })
    });
    let (response, metrics) = live_turn_with(ctx, Some(executor), true).await;
    let end = sse_events(&response).pop().unwrap();
    assert_eq!(end["type"], "end");
    assert_eq!(end["status"], "429 Too Many Requests");
    assert!(end["body"].as_str().unwrap().contains("slow down"));
    let metrics = metrics.lock().unwrap();
    assert_eq!(metrics.failed_turns, 1);
    assert_eq!(metrics.active_turns, 0);
}
