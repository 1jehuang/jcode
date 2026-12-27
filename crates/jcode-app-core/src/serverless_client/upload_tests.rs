//! Exercise the real native preflight, POST, cursor and Stop paths. Only this
//! task's loopback listener may stand in for the canonical upload endpoint.
use super::*;
use crate::message::Role;
use crate::network_retry::test_hooks::{TestNetworkHooks, with_test_network_hooks};
use crate::session::Session;
use continuity::tests::{GRANT, SID};
use jcode_env::EnvVarGuard;

tokio::task_local! { static ORIGIN: String; }

pub(in super::super) fn is_fixture(gateway: &str) -> bool {
    ORIGIN.try_with(|url| url == gateway).unwrap_or(false)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Case {
    Success,
    Exhausted,
    Cancel,
    ChangedWitness,
    OtherOrigin,
    StreamError,
    AmbiguousRetry,
}

#[tokio::test]
async fn retry_only_one_proven_pre_dispatch_refusal() -> Result<()> {
    for case in [Case::Success, Case::Exhausted, Case::AmbiguousRetry] {
        check(case).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_408_is_not_authority_to_overwrite_a_witness_or_replay_work() -> Result<()> {
    for case in [
        Case::OtherOrigin,
        Case::StreamError,
        Case::ChangedWitness,
        Case::Cancel,
    ] {
        check(case).await?;
    }
    Ok(())
}

async fn check(case: Case) -> Result<()> {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let gateway = format!("http://{}", listener.local_addr()?);
    let _env = [
        EnvVarGuard::set("JCODE_RUNTIME_DIR", home.root().join("runtime")),
        EnvVarGuard::set(SERVERLESS_URL_ENV, &gateway),
        EnvVarGuard::set(SERVERLESS_GRANT_ENV, GRANT),
        EnvVarGuard::set(SERVERLESS_TENANT_ENV, "desktop-fixture"),
        EnvVarGuard::set(SERVERLESS_PROVIDER_ENV, "anthropic"),
        EnvVarGuard::remove(mobile_relay::READ_ONLY),
        EnvVarGuard::remove("JCODE_MOBILE_EXECUTION"),
    ];
    let mut session = Session::create_with_id(SID.to_owned(), None, None);
    session.provider_key = Some("serverless".into());
    let permit = continuity::admit(&session, "serverless")?;
    session.add_message(Role::User, Message::user("once").content);
    session.save()?;
    let tracking = continuity::Tracking::new(&session, "serverless", permit.as_ref())?;
    let execution = exec_worker::ExecutionWorker::new(home.root().to_owned());
    execution.set_session_id(SID);
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let mut hooks = TestNetworkHooks::from_probe_sequence(vec![]);
    hooks.wait = Arc::new(move |delay| {
        assert_eq!(delay, Duration::from_secs(2));
        assert!(pending_turn_id(SID).is_none());
        if case == Case::Cancel {
            crate::turn_cancel_registry::remote::fire(SID);
            return Box::pin(std::future::pending());
        }
        Box::pin(async { false })
    });
    let client = tracking.bind(async {
        let input = continuity::Tracking::current().unwrap();
        let native = NativeTurn {
            local_input: Some(&input),
            execution: &execution,
            generation: execution.generation(),
            grant_lifecycle: None,
            progress: &tx,
            interleaves: None,
        };
        let request = serde_json::from_value(json!({
            "prompt":"once", "provider":"anthropic", "context":{"tool_scope":{"only":["read"]}}
        }))?;
        let origin = if case == Case::OtherOrigin {
            String::new()
        } else {
            gateway.clone()
        };
        ORIGIN
            .scope(origin, submit(&gateway, SID, GRANT, request, Some(&native)))
            .await
    });
    let peer = async {
        let mut first = None;
        let mut workers = vec![];
        loop {
            let (mut worker, headers) = next_request(&listener).await;
            assert!(headers.starts_with(&format!("POST /v1/sessions/{SID}/worker ")));
            assert_eq!(header(&headers, GRANT_HEADER), GRANT);
            worker.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n").await?;
            workers.push(worker);
            let (mut health, headers) = next_request(&listener).await;
            assert!(headers.starts_with("GET /health "));
            reply(&mut health, "application/json", r#"{"capabilities":["turn_context.v1","turns.cancel.v1","turns.stream.v1","native.continuity.v1","tool_scope.v1"]}"#).await;
            let (mut post, headers) = next_request(&listener).await;
            assert!(headers.starts_with(&format!("POST /v1/sessions/{SID}/scoped-turn ")));
            let id = header(&headers, TURN_ID_HEADER).to_owned();
            assert_eq!(header(&headers, GRANT_HEADER), GRANT);
            let mut body = vec![0; header(&headers, "content-length").parse()?];
            post.read_exact(&mut body).await?;
            assert_eq!(pending_turn_id(SID).as_deref(), Some(id.as_str()));
            if let Some(original) = &first {
                assert_eq!(original, &(id.clone(), body.clone()));
                if case == Case::Success {
                    reply(&mut post, "application/json", r#"{"response":"answered"}"#).await;
                    break;
                }
            }
            if case == Case::StreamError {
                let end = json!({"type":"end","status":"408 Request Timeout","body":BODY_REFUSAL});
                reply(&mut post, "text/event-stream", &format!("data: {end}\n\n")).await;
                break;
            }
            if case == Case::ChangedWitness {
                let path = home.root().join("cloud/native-turns");
                let file = std::fs::read_dir(path)?.next().unwrap()?.path();
                let data = std::fs::read_to_string(&file)?;
                std::fs::write(file, data.replace(&id, continuity::tests::SECOND))?;
            }
            let text = if first.is_some() && case == Case::AmbiguousRetry {
                "body read timeout!"
            } else {
                BODY_REFUSAL
            };
            post.get_mut().write_all(format!("HTTP/1.1 408 Request Timeout\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len()).as_bytes()).await?;
            if case == Case::Cancel {
                let (mut cancel, headers) = next_request(&listener).await;
                assert!(
                    headers.starts_with(&format!("POST /v1/sessions/{SID}/turns/{id}/cancel "))
                );
                reply(&mut cancel, "application/json", "{}").await;
                break;
            }
            if first.is_some() || matches!(case, Case::ChangedWitness | Case::OtherOrigin) {
                break;
            }
            first = Some((id, body));
        }
        Ok::<_, anyhow::Error>(())
    };
    let (server, result) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(peer, with_test_network_hooks(hooks, client))
    })
    .await
    .unwrap_or_else(|_| panic!("unexpected request or missing reply: {case:?}"));
    server?;
    let pending = pending_turn_id(SID);
    match case {
        Case::Success => {
            assert_eq!(result?.response, "answered");
            assert_eq!(
                tracking.reply_id(&session)?.unwrap(),
                format!("message_hosted_{}_reply", pending.unwrap())
            );
        }
        Case::Exhausted | Case::Cancel => {
            let expected = if case == Case::Cancel {
                jcode_provider_core::recovery::CANCELLED
            } else {
                crate::network_retry::SERVERLESS_UPLOAD_EXHAUSTED
            };
            assert_eq!(result.err().unwrap().to_string(), expected);
            assert!(pending.is_none());
            drop(tracking);
            drop(permit);
            assert!(continuity::admit(&session, "serverless")?.is_some());
        }
        _ => {
            assert_unknown(result.err().unwrap());
            assert!(pending.is_some());
            if case == Case::ChangedWitness {
                assert_eq!(pending.as_deref(), Some(continuity::tests::SECOND));
            }
        }
    }
    let retry_expected = matches!(
        case,
        Case::Success | Case::Exhausted | Case::AmbiguousRetry | Case::Cancel
    );
    assert_eq!(
        matches!(rx.try_recv(), Ok(Progress::Connection(_, _))),
        retry_expected
    );
    assert!(rx.try_recv().is_err());
    Ok(())
}
