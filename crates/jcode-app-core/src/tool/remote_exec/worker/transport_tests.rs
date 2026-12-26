use super::*;
use jcode_serverless::auth_proxy::GRANT_HEADER;
use jcode_serverless::gateway::{TURN_ID_HEADER, WORKDIR_HEADER};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::time::timeout;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Idle,
    Closed,
    Dirty,
    OtherGateway,
    Recovery,
}

#[tokio::test]
async fn prepared_socket_is_silent_until_the_real_upgrade() {
    timeout(Duration::from_secs(5), check_upgrade(Case::Idle))
        .await
        .unwrap();
}

#[tokio::test]
async fn unusable_or_ineligible_sockets_are_discarded_before_sending_authority() {
    for case in [
        Case::Closed,
        Case::Dirty,
        Case::OtherGateway,
        Case::Recovery,
    ] {
        timeout(Duration::from_secs(5), check_upgrade(case))
            .await
            .unwrap_or_else(|_| panic!("worker upgrade stalled for {case:?}"));
    }
}

async fn check_upgrade(case: Case) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut gateway = format!("http://{addr}");
    let prepared = WorkerTransport::connect(&gateway).await.unwrap();
    let (mut first, _) = listener.accept().await.unwrap();
    match case {
        Case::Idle => {
            assert!(
                timeout(Duration::from_millis(25), first.read(&mut [0]))
                    .await
                    .is_err()
            );
        }
        Case::Closed | Case::Dirty => {
            if case == Case::Closed {
                first.shutdown().await.unwrap();
            } else {
                first.write_all(b"x").await.unwrap();
            }
            // Wait for client-side readiness without consuming the byte or
            // relying on the reactor having observed the peer write yet.
            let Either::Left(tcp) = &prepared.stream else {
                panic!("expected TCP")
            };
            assert_eq!(
                tcp.peek(&mut [0]).await.unwrap(),
                usize::from(case == Case::Dirty)
            );
        }
        // Even with identical TCP destinations, the full gateway must match.
        Case::OtherGateway => gateway.push_str("/other"),
        Case::Recovery => {}
    }

    let lifecycle = WorkerLifecycle {
        prepared: Some(prepared),
        recovery: (case == Case::Recovery).then(|| ("turn".to_owned(), oneshot::channel().1)),
        ..Default::default()
    };
    let worker = connect_worker_to_gateway_controlled(
        &gateway,
        "session",
        "grant",
        Some(std::path::Path::new("/workspace")),
        uuid::Uuid::nil(),
        lifecycle,
    );
    let server = async {
        let socket = if case == Case::Idle {
            first
        } else {
            assert_eq!(first.read(&mut [0]).await.unwrap(), 0, "{case:?}");
            listener.accept().await.unwrap().0
        };
        let mut peer = BufReader::new(socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(peer.read_line(&mut headers).await.unwrap(), 0);
        }
        assert!(headers.starts_with(&format!(
            "POST /v1/sessions/session/worker HTTP/1.1\r\nHost: {addr}\r\n"
        )));
        assert!(headers.contains(&format!("{GRANT_HEADER}: grant\r\n")));
        assert!(headers.contains(&format!("{WORKDIR_HEADER}: /workspace\r\n")));
        assert_eq!(
            headers.contains(&format!("{TURN_ID_HEADER}: turn\r\n")),
            case == Case::Recovery
        );
        // Stop at the upgrade boundary without initializing tools or executing RPCs.
        peer.get_mut()
            .write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n")
            .await
            .unwrap();
    };
    let (result, ()) = tokio::join!(worker, server);
    assert!(result.unwrap_err().to_string().contains("403 Forbidden"));
}
