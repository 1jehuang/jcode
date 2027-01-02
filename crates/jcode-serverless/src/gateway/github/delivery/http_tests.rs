//! Real HTTP on both sides of a computer delivery. Nothing uses an upstream
//! service or a real GitHub login.
use super::*;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

const COMMAND: &str = "1204ba03-61ac-4e86-86bc-9731a83e20d7";
const TOKEN: &str = "gho_example_access_fixture_only";
const PATH: &str = "/v1/sessions/session_chat/turn";
const LINK: &str = "X-Jcode-Capabilities: sandbox.github.relay.v1\r\n";

fn envelope() -> String {
    json!({"github":{"token":TOKEN,"login":"linked-user","id":37},
           "request":{"session_id":"session_chat","command_id":COMMAND}})
    .to_string()
}

async fn grant(f: &Fixture, headers: &str, body: &str, expected: u16) {
    let response = http_call_with_headers(
        f.gateway.addr(),
        "POST",
        git_delivery::PATH,
        None,
        body,
        headers,
    )
    .await;
    assert!(
        response.starts_with(&format!("HTTP/1.1 {expected} ")),
        "{response}"
    );
    assert!(response.contains("Cache-Control: no-store") && response.ends_with("\r\n\r\n{}"));
    for private in [TOKEN, COMMAND, "linked-user", "canary", "private verifier"] {
        assert!(!response.contains(private));
    }
}

#[tokio::test]
async fn native_and_phone_may_arrive_in_either_order_but_never_reauthorize() {
    for phone_first in [true, false] {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let f = Fixture::start(|handlers| {
            handlers.mobile_models = Some(|_| vec![]);
            let inner = handlers.turn_executor.take().unwrap();
            handlers.turn_executor = Some(Arc::new(move |ctx, session, req| {
                let workspace = ctx.sandbox_workspace(&session).unwrap().clone();
                assert!(ctx.mobile_workspace(&session).is_none());
                assert_eq!(req.prompt, "hello");
                assert!(!format!("{req:?}{ctx:?}").contains(COMMAND));
                let (finish, finished) = oneshot::channel::<()>();
                tx.send((workspace, finish)).unwrap();
                let result = inner(ctx, session, req);
                Box::pin(async move {
                    finished.await.unwrap();
                    result.await
                })
            }));
        })
        .await;
        assert!(
            http_call(f.gateway.addr(), "GET", "/health", None, "")
                .await
                .contains(CAP_SANDBOX_GITHUB_RELAY_V1)
        );
        let phone = || async { grant(&f, &format!("{AUTH}{LINK}"), &envelope(), 202).await };
        let headers = format!("{CAPS}{AUTH}{ID}X-Jcode-Mobile-Command: {COMMAND}\r\n");
        if phone_first {
            phone().await;
        }
        let denied = f
            .post(
                PATH,
                "openai",
                &headers.replace("account-canary", "other-canary"),
                BODY,
            )
            .await;
        assert!(denied.starts_with("HTTP/1.1 403"));
        let live = async {
            let (workspace, finish) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            if !phone_first {
                phone().await;
            }
            assert_eq!(workspace.session(), "alice::session_chat");
            let guest = workspace.github_guest([192, 0, 2, 1].into());
            let mut script = "git push --dry-run".to_string();
            assert!(workspace.github_enabled());
            let ticket = workspace.github_command(&guest, &mut script).unwrap();
            assert!(script.contains("37+linked-user@users.noreply.github.com"));
            assert!(!script.contains(TOKEN) && !script.contains(COMMAND));
            finish.send(()).unwrap();
            (workspace, ticket)
        };
        let (reply, (workspace, _ticket)) =
            tokio::join!(f.post(PATH, "openai", &headers, BODY), live);
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert!(!workspace.is_live() && !workspace.github_enabled());
        grant(&f, &format!("{AUTH}{LINK}"), &envelope(), 409).await;
        let ctx = TenantContext::remote(
            TenantId::remote("alice").unwrap(),
            f.root.path(),
            "unused",
            SecretString::new("test"),
        )
        .unwrap();
        for name in [
            "sessions/session_chat.json",
            "sessions/session_chat.checkpoint.json",
        ] {
            let saved = String::from_utf8(ctx.store().read_scoped(name).unwrap()).unwrap();
            for private in [TOKEN, COMMAND, "linked-user", "canary", "jcgit_"] {
                assert!(!saved.contains(private) && !reply.contains(private));
            }
        }
    }
}

#[tokio::test]
async fn malformed_or_ambiguous_authority_never_reaches_the_executor() {
    let mut f = Fixture::start(|handlers| handlers.mobile_models = Some(|_| vec![])).await;
    let valid = format!("{AUTH}{LINK}");
    for (headers, code) in [
        (LINK.into(), 401),
        (valid.replace("account-canary", "bad-canary"), 401),
        (AUTH.into(), 400),
        (valid.replace("v1", "v10"), 400),
        (format!("{valid}{LINK}"), 400),
        (format!("{valid}X-Jcode-Tenant-Grant: bad\r\n"), 400),
    ] {
        grant(&f, &headers, &envelope(), code).await;
    }
    for body in [
        envelope().replace(COMMAND, &COMMAND.to_ascii_uppercase()),
        envelope().replace("-4e86-", "-5e86-"),
        envelope().replace("-86bc-", "-46bc-"),
        envelope().replace("session_chat", "session_exec-cloud"),
        envelope().replace("session_chat", "../other"),
        envelope().replace("gho_", "ghr_"),
        envelope().replace("\"request\":{", "\"request\":{\"text\":\"hi\","),
    ] {
        grant(&f, &valid, &body, 400).await;
    }
    let id = format!("X-Jcode-Mobile-Command: {COMMAND}\r\n");
    for (path, extra) in [
        (PATH, id.clone()),
        (PATH, "X-Jcode-Resume: bad\r\n".into()),
        (TURN, String::new()),
    ] {
        let reply = f
            .post(
                path,
                "openai",
                &format!("{CAPS}{AUTH}{ID}{id}{extra}"),
                BODY,
            )
            .await;
        assert!(reply.starts_with("HTTP/1.1 400"));
    }
    assert!(f.executed.try_recv().is_err());
}
