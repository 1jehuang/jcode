use super::*;
use crate::tool::{self, bash::BashTool, read::ReadTool};

const TASK: &str = "123456a9bc";
const STATUS: &str = "/device/tmp/jcode-bg-tasks/123456a9bc.status.json";
const OUTPUT: &str = "/device/tmp/jcode-bg-tasks/123456a9bc.output";
const PROOF: &str = "first\tline\n    1\tstill output\n\nExit code: 17";

async fn registry() -> Registry {
    let registry = Registry::empty();
    registry
        .register("bash".into(), Arc::new(BashTool::new()))
        .await;
    registry
        .register("read".into(), Arc::new(ReadTool::new()))
        .await;
    registry
}

fn promotion() -> Value {
    json!({"background":true,"timeout_promoted":true,"task_id":TASK,
        "display_name":"canary","output_file":OUTPUT,"status_file":STATUS,
        "foreground_timeout_ms":600_000})
}

fn status(session: &str) -> Value {
    let now = chrono::Utc::now().to_rfc3339();
    json!({"task_id":TASK,"tool_name":"bash","display_name":"canary",
        "session_id":session.split_once("::").unwrap().1,
        "started_at":now,"owner_pid":27,"owner_instance":"a".repeat(32),
        "status":"completed","exit_code":0,"completed_at":now,
        "event_history":[{"kind":"completed","status":"completed","exit_code":0,"timestamp":now}]})
}

fn reply(id: u64, output: String) -> Frame {
    Frame::Result {
        id,
        output,
        title: None,
        metadata: None,
        error: None,
        images: vec![],
    }
}

async fn promote(peer: &mut Peer, meta: Value) {
    let Frame::Call {
        id,
        name,
        input,
        bash_terminal_v1: None,
        ..
    } = read(peer).await
    else {
        panic!()
    };
    assert_eq!(name, "bash");
    assert_eq!(input["command"], "run once");
    assert_eq!(input["timeout"], 600_000);
    assert_eq!(input["run_in_background"], false);
    assert_eq!(input["notify"], false);
    assert_eq!(input["wake"], false);
    send(
        peer,
        Frame::Result {
            id,
            output: "private device handoff".into(),
            title: Some("canary".into()),
            metadata: Some(meta),
            error: None,
            images: vec![],
        },
    )
    .await;
}

async fn read_id(peer: &mut Peer, session: &str, path: &str) -> u64 {
    let Frame::Call {
        id,
        name,
        input,
        session_id,
        working_dir: None,
        bash_terminal_v1: None,
        ..
    } = read(peer).await
    else {
        panic!()
    };
    assert_eq!(
        name, "read",
        "never reissue a command or ask the device to run a helper"
    );
    assert_eq!(session_id, session);
    assert_eq!(
        input,
        json!({"file_path":path,"limit":if path == STATUS {2048} else {30010}})
    );
    id
}

async fn file(peer: &mut Peer, session: &str, path: &str, text: &str) {
    let id = read_id(peer, session, path).await;
    let numbered = text
        .lines()
        .enumerate()
        .map(|(i, s)| format!("{:>5}\t{s}\n", i + 1))
        .collect();
    send(peer, reply(id, numbered)).await;
}

fn input() -> Value {
    json!({"command":"run once", "intent":"canary", "timeout":600_000, "wake":true})
}

fn unknown(out: Result<ToolOutput>) {
    let mut err = out.unwrap_err();
    assert!(err.is::<UnknownToolOutcome>(), "{err:#}");
    assert!(!err.to_string().contains("private") && !err.to_string().contains(PROOF));
    assert!(
        err.downcast_mut::<UnknownToolOutcome>()
            .unwrap()
            .take_partial()
            .is_none()
    );
}

#[tokio::test]
async fn verified_device_result_preserves_text_but_never_invents_an_exit() -> Result<()> {
    let registry = registry().await;
    let session = "tenant::legacy-done";
    let (client, mut peer) = attach(session).await;
    for change_owner in [false, true] {
        let (out, ()) = tokio::join!(registry.execute("bash", input(), context(session)), async {
            let mut row = status(session);
            promote(&mut peer, promotion()).await;
            file(
                &mut peer,
                session,
                STATUS,
                &serde_json::to_string_pretty(&row).unwrap(),
            )
            .await;
            file(&mut peer, session, OUTPUT, PROOF).await;
            if change_owner {
                row["owner_pid"] = 99.into();
            }
            file(
                &mut peer,
                session,
                STATUS,
                &serde_json::to_string_pretty(&row).unwrap(),
            )
            .await;
        });
        if change_owner {
            unknown(out);
        } else {
            let out = out?;
            assert_eq!(out.output, PROOF);
            assert!(out.metadata.is_none());
            assert_eq!(out.title.as_deref(), Some("canary"));
        }
        assert_eq!(client.pending_count(), 0);
    }
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn accepts_only_a_buffered_checkpoint_after_a_verified_completion() -> Result<()> {
    let registry = registry().await;
    let session = "tenant::legacy-buffered";
    let (client, mut peer) = attach(session).await;
    for case in [
        "progress",
        "checkpoint",
        "new",
        "stale",
        "different",
        "duplicate",
        "conflict",
        "no-proof",
        "wrong-exit",
    ] {
        let mut row = status(session);
        let timestamp = row["started_at"].clone();
        let pending = json!({"kind":"determinate", "percent":35, "message":"private update",
            "updated_at":timestamp,"source":"parsed_output"});
        row["progress"] = pending.clone();
        let mut late = json!({"kind":"progress","status":"running", "message":"private update",
            "progress":pending, "timestamp":timestamp});
        let mut terminal = row["event_history"][0].clone();
        match case {
            "checkpoint" => late["kind"] = "checkpoint".into(),
            "new" => {
                let future = json!("2099-01-01T00:00:00Z");
                late["progress"]["updated_at"] = future.clone();
                row["progress"]["updated_at"] = future;
            }
            "stale" => late["timestamp"] = "2000-01-01T00:00:00Z".into(),
            "different" => row["progress"]["percent"] = 90.into(),
            "wrong-exit" => terminal["exit_code"] = 1.into(),
            "conflict" => late["kind"] = "failed".into(),
            _ => {}
        }
        row["event_history"] = match case {
            "duplicate" => json!([terminal, late, late]),
            "no-proof" => json!([late]),
            _ => json!([terminal, late]),
        };
        let accept = matches!(case, "progress" | "checkpoint");
        let snapshot = serde_json::to_string_pretty(&row)?;
        let (out, ()) = tokio::join!(registry.execute("bash", input(), context(session)), async {
            promote(&mut peer, promotion()).await;
            file(&mut peer, session, STATUS, &snapshot).await;
            if accept {
                file(&mut peer, session, OUTPUT, PROOF).await;
                file(&mut peer, session, STATUS, &snapshot).await;
            }
        });
        if accept {
            let result = out?;
            assert_eq!(result.output, PROOF);
            assert!(result.metadata.is_none());
        } else {
            unknown(out);
        }
        assert_eq!(client.pending_count(), 0);
        assert!(
            timeout(Duration::from_millis(1), transport::read_frame(&mut peer))
                .await
                .is_err(),
            "{case}"
        );
    }
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test]
async fn confirmed_running_hands_off_only_a_gateway_id_and_keeps_the_same_observation() -> Result<()>
{
    let registry = registry().await;
    let session = "tenant::legacy-wait";
    let (client, mut peer) = attach(session).await;
    let terminal = status(session);
    let mut row = terminal.clone();
    row["status"] = "running".into();
    row["completed_at"] = Value::Null;
    row["exit_code"] = Value::Null;
    row["event_history"] = json!([]);
    let (out, ()) = tokio::join!(registry.execute("bash", input(), context(session)), async {
        promote(&mut peer, promotion()).await;
        file(&mut peer, session, STATUS, &row.to_string()).await;
    });
    let out = out?;
    let meta = out.metadata.unwrap();
    let task = meta["task_id"].as_str().unwrap();
    assert_ne!(task, TASK);
    assert!(!out.output.contains(STATUS) && !out.output.contains(TASK));
    let manager = crate::background::global();
    assert!(manager.owned_by(session, task).await);
    // A hosted turn releases its Agent before a later turn inspects the task.
    drop(registry);
    file(&mut peer, session, STATUS, &terminal.to_string()).await;
    file(&mut peer, session, OUTPUT, PROOF).await;
    file(&mut peer, session, STATUS, &terminal.to_string()).await;
    let saved = manager.wait(task, LIMIT, false).await.unwrap().task;
    assert_eq!(saved.status, crate::bus::BackgroundTaskStatus::Completed);
    assert!(!saved.outcome_unknown() && saved.wake);
    assert_eq!(saved.exit_code, None);
    assert_eq!(
        std::fs::read_to_string(manager.output_path_for(task))?,
        PROOF
    );
    assert_eq!(client.pending_count(), 0);
    bash::clean(task);
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test]
async fn rotated_worker_during_observation_keeps_a_private_no_replay_hint() -> Result<()> {
    let registry = registry().await;
    registry
        .register("bg".into(), Arc::new(tool::bg::BgTool::new()))
        .await;
    let session = "tenant::legacy-rotation";
    let (client, mut peer) = attach(session).await;
    let mut cmd = input();
    cmd["run_in_background"] = true.into();
    let result = registry.execute("bash", cmd, context(session)).await?;
    let meta = result.metadata.unwrap();
    let task = meta["task_id"].as_str().unwrap();
    let mut promotion = promotion();
    let status_path =
        format!(r"C:\Users\test user\AppData\Local\Temp\jcode-bg-tasks\{TASK}.status.json");
    promotion["status_file"] = json!(status_path);
    promotion["output_file"] = json!(status_path.replace(".status.json", ".output"));
    promote(&mut peer, promotion).await;
    let Frame::Call {
        id, name, input, ..
    } = read(&mut peer).await
    else {
        panic!()
    };
    assert_eq!(name, "read");
    assert_eq!(input["file_path"], status_path);
    let (new, mut other) = attach(session).await;
    send(
        &mut peer,
        reply(id, format!("    1\t{}\n", status(session))),
    )
    .await;
    let saved = crate::background::global()
        .wait(task, LIMIT, false)
        .await
        .unwrap()
        .task;
    assert!(saved.outcome_unknown() && !saved.wake);
    let raw = saved.error.as_deref().unwrap();
    let hint = receipt_hint(raw).unwrap();
    assert!(hint.contains("original worker"));
    assert!(receipt_hint(&format!("{raw} secret")).is_none());
    for action in ["status", "output", "tail", "wait"] {
        let result = registry
            .execute(
                "bg",
                json!({"action":action,"intent":"inspect","task_id":task}),
                context(session),
            )
            .await;
        let notice = if action == "wait" {
            let error = result.unwrap_err();
            assert!(error.is::<UnknownToolOutcome>());
            error.to_string()
        } else {
            result?.output
        };
        assert!(
            notice.contains(hint) && notice.contains("Do not rerun"),
            "{notice}"
        );
        for secret in [TASK, "test user", "private device", "status.json"] {
            assert!(!notice.contains(secret), "{notice}");
        }
    }
    assert_eq!((client.pending_count(), new.pending_count()), (0, 0));
    assert!(
        timeout(Duration::from_millis(30), transport::read_frame(&mut other))
            .await
            .is_err()
    );
    bash::clean(task);
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test]
async fn cancelling_a_receipt_read_does_not_claim_the_command_stopped() -> Result<()> {
    use crate::bus::{Bus, BusEvent};
    let registry = registry().await;
    registry
        .register("bg".into(), Arc::new(tool::bg::BgTool::new()))
        .await;
    let session = "tenant::legacy-cancel";
    let (client, mut peer) = attach(session).await;
    let mut cmd = input();
    cmd["run_in_background"] = true.into();
    let out = registry.execute("bash", cmd, context(session)).await?;
    let meta = out.metadata.unwrap();
    let task = meta["task_id"].as_str().unwrap();
    promote(&mut peer, promotion()).await;
    let read_request = read_id(&mut peer, session, STATUS).await;
    let mut events = Bus::global().subscribe();
    let bg = |action: &str| {
        registry.execute(
            "bg",
            json!({"action":action,"intent":"check task","task_id":task}),
            context(session),
        )
    };
    let cancel = bg("cancel").await?;
    assert!(
        cancel.output.contains("may still be running") && cancel.output.contains("Do not rerun")
    );
    let meta = cancel.metadata.unwrap();
    assert_eq!(meta["cancelled"], false);
    assert_eq!(meta["outcome_unknown"], true);
    assert!(matches!(read(&mut peer).await, Frame::Cancel { id } if id == read_request));
    let saved = crate::background::global().status(task).await.unwrap();
    assert!(
        saved.outcome_unknown() && saved.notify && !saved.wake,
        "{saved:?}"
    );
    timeout(LIMIT, async {
        loop {
            if let Ok(BusEvent::BackgroundTaskCompleted(ev)) = events.recv().await
                && ev.task_id == task
            {
                assert!(ev.notify && !ev.wake && ev.exit_code.is_none());
                assert!(ev.output_preview.contains("Do not rerun"));
                break;
            }
        }
    })
    .await?;
    unknown(bg("wait").await);
    assert_eq!(client.pending_count(), 0);
    bash::clean(task);
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn rejects_unowned_stale_or_nonterminal_evidence_before_reading_output() {
    let registry = registry().await;
    let session = "tenant::legacy-owner";
    let (client, mut peer) = attach(session).await;
    for (key, value) in [
        ("session_id", json!("other::legacy-owner")),
        ("task_id", json!("123456aaaa")),
        ("display_name", json!("other")),
        ("tool_name", json!("read")),
        ("owner_instance", Value::Null),
        ("detached", json!(true)),
        ("started_at", json!("2020-01-01T00:00:00Z")),
        ("started_at", json!("not a timestamp")),
        ("status", json!("failed")),
        ("status", json!("private malformed status")),
        ("completed_at", Value::Null),
        ("completed_at", json!("not a timestamp")),
        ("completed_at", json!("2020-01-01T00:00:00Z")),
        ("event_history", json!([])),
        ("error", json!("private failure")),
        ("exit_code", Value::Null),
    ] {
        let mut row = status(session);
        row[key] = value;
        let (out, ()) = tokio::join!(registry.execute("bash", input(), context(session)), async {
            promote(&mut peer, promotion()).await;
            file(&mut peer, session, STATUS, &row.to_string()).await;
        });
        unknown(out);
        assert_eq!(client.pending_count(), 0);
        assert!(
            timeout(Duration::from_millis(1), transport::read_frame(&mut peer))
                .await
                .is_err()
        );
    }
    unregister_session_worker(session).await;
}

#[tokio::test(start_paused = true)]
async fn invalid_promotion_paths_and_read_restrictions_never_send_probes() {
    let mut registry = registry().await;
    let session = "tenant::legacy-scope";
    let (_, mut peer) = attach(session).await;
    for (key, value) in [
        ("output_file", json!("/etc/passwd")),
        ("task_id", json!("../other")),
        ("foreground_timeout_ms", json!(5)),
        ("exit_code", json!(0)),
        ("background", json!(false)),
        ("traversal", Value::Null),
        ("session", Value::Null),
        ("turn", Value::Null),
    ] {
        let mut meta = promotion();
        let mut policy = None;
        match key {
            "turn" => {
                registry.turn_scope =
                    Some(Arc::new(jcode_serverless::gateway::ToolScope::Only(vec![
                        "bash".into(),
                    ])))
            }
            "session" => {
                policy = Some(tool::register_session_tool_policy(
                    session,
                    None,
                    ["read".to_owned()].into(),
                ))
            }
            "traversal" => {
                meta["status_file"] = STATUS.replace("tmp", "..").into();
                meta["output_file"] = OUTPUT.replace("tmp", "..").into();
            }
            _ => meta[key] = value,
        }
        let (out, ()) = tokio::join!(
            registry.execute("bash", input(), context(session)),
            promote(&mut peer, meta)
        );
        unknown(out);
        assert!(
            timeout(Duration::from_millis(1), transport::read_frame(&mut peer))
                .await
                .is_err()
        );
        drop(policy);
    }
    unregister_session_worker(session).await;
}

#[tokio::test(start_paused = true)]
async fn interrupted_or_revoked_observation_never_follows_a_replacement() {
    let registry = registry().await;
    let session = "tenant::legacy-lost";
    let (client, mut peer) = attach(session).await;
    for case in [
        "timeout", "missing", "partial", "clipped", "utf8", "denied", "replaced",
    ] {
        let mut replacement = None;
        let mut policy = None;
        let (out, ()) = tokio::join!(registry.execute("bash", input(), context(session)), async {
            promote(&mut peer, promotion()).await;
            if case == "timeout" {
                let id = read_id(&mut peer, session, STATUS).await;
                advance(Duration::from_secs(16)).await;
                assert!(matches!(read(&mut peer).await, Frame::Cancel { id:i } if i == id));
                return;
            }
            let id = read_id(&mut peer, session, STATUS).await;
            if case == "denied" {
                policy = Some(tool::register_session_tool_policy(
                    session,
                    None,
                    ["read".to_owned()].into(),
                ));
            } else if case == "replaced" {
                replacement = Some(attach(session).await);
            }
            send(
                &mut peer,
                reply(id, format!("    1\t{}\n", status(session))),
            )
            .await;
            if case == "clipped" || case == "utf8" {
                let len = if case == "clipped" { 2000 } else { 1997 };
                file(
                    &mut peer,
                    session,
                    OUTPUT,
                    &format!("{}...", "a".repeat(len)),
                )
                .await;
            } else if matches!(case, "missing" | "partial") {
                let id = read_id(&mut peer, session, OUTPUT).await;
                let body = if case == "missing" {
                    "(empty file)"
                } else {
                    "    1\tprivate\n\n... 3 more lines\n"
                };
                send(&mut peer, reply(id, body.into())).await;
            }
        });
        let error = out.as_ref().unwrap_err().to_string();
        let expected = match case {
            "timeout" => "receipt read",
            "denied" | "replaced" => "original worker",
            _ => "missing, clipped or incomplete",
        };
        assert!(error.contains(expected), "{case}: {error}");
        unknown(out);
        assert_eq!(client.pending_count(), 0);
        assert!(
            timeout(Duration::from_millis(1), transport::read_frame(&mut peer))
                .await
                .is_err()
        );
        if let Some((new, mut other)) = replacement {
            assert_eq!(new.pending_count(), 0);
            assert!(
                timeout(Duration::from_millis(1), transport::read_frame(&mut other))
                    .await
                    .is_err()
            );
        }
        drop(policy);
    }
    unregister_session_worker(session).await;
}
