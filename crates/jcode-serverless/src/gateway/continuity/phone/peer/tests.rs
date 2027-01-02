use super::*;
use serde_json::json;
use tokio::net::TcpListener;

const ID: &str = "13a99a7b-1aac-44bd-aa55-2573df6c6281";

#[test]
fn reject_ambiguous_or_recycled_listener_pins() {
    let parse = |s| Peers::configured(Some(s), 8822);
    assert!(parse("").unwrap().0.is_empty());
    let pid = std::process::id() + 1;
    let pin = format!("{pid}:1122:8820:4:123");
    assert_eq!(parse(&pin).unwrap().0.len(), 1);
    for bad in [
        "0:12:8820:4:123",
        "2:12:80:4:123",
        "2:12:8788:4:123",
        "2:12:8822:4:123",
        "2:12:9000:2:123",
        "2:12:9000:4:0123",
        "2:+12:9000:4:123",
        "2:12:9000:4:123:3",
        "2:12:9000:4:123,",
        &format!("{pin},{pin}"),
        &format!("{}:12:9000:4:123", std::process::id()),
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
    let lock = "lock:\t1: FLOCK  ADVISORY  WRITE 444 00:33:1234 0 EOF\n";
    assert!(exclusive(lock, 444, 1234));
    for invalid in [
        lock.replace("WRITE", "READ"),
        lock.replace("444", "445"),
        lock.replace("FLOCK", "POSIX"),
        lock.replace("1234", "01235"),
        lock.replace("FLOCK", "-> FLOCK"),
        lock.replace("0 EOF", "0 10"),
    ] {
        assert!(!exclusive(&invalid, 444, 1234));
    }

    // A concurrent fork can briefly retain the socket, or another test can
    // claim its port after close. Retry the whole pair, never just the pin check.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match check_recycled_listener() {
            Ok(()) => break,
            Err(err)
                if err.kind() == std::io::ErrorKind::AddrInUse
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(err) => panic!("could not rebind the pinned listener's port: {err}"),
        }
    }
}

fn check_recycled_listener() -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let fd = listener.as_raw_fd() as u32;
    let peer = Peer {
        pid: std::process::id(),
        port: listener.local_addr().unwrap().port(),
        started: fs::read_to_string("/proc/self/stat")
            .unwrap()
            .rsplit_once(')')
            .unwrap()
            .1
            .split_whitespace()
            .nth(19)
            .unwrap()
            .parse()
            .unwrap(),
        fd,
        inode: fs::metadata(format!("/proc/self/fd/{fd}")).unwrap().ino(),
    };
    assert!(peer.current());
    assert!(
        !Peer {
            started: peer.started + 1,
            ..peer
        }
        .current()
    );
    assert!(
        !Peer {
            inode: peer.inode + 1,
            ..peer
        }
        .current()
    );
    drop(listener);
    let replacement = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, peer.port))?;
    assert_eq!(replacement.local_addr().unwrap().port(), peer.port);
    assert!(!peer.current());
    Ok(())
}

#[test]
fn project_legacy_progress_without_text_or_non_user_receipts() {
    let full = json!({"seq":9, "text":"private", "events":[
        {"kind":"tool_start", "name":"private", "client_ids":[ID]},
        {"kind":"interleaved", "content":"private", "client_ids":[ID]},
        {"kind":"interleaved", "display_role":"system", "client_ids":[ID]},
        {"kind":"interleaved", "display_role":"user", "content":"private", "client_ids":["private",ID]}
    ]}).to_string();
    let packet = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{full}",
        full.len()
    );
    let Reply::Progress(data) = response("GET", packet.as_bytes(), 1024).unwrap() else {
        panic!()
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&data).unwrap(),
        json!({"seq":9,"events":[{"kind":"interleaved", "display_role":"user", "client_ids":[ID]}]})
    );
    assert!(response("GET", packet.as_bytes(), 3).is_err());
    assert!(response("GET", &packet.as_bytes()[..packet.len() - 1], 1024).is_err());
    assert!(
        response(
            "GET",
            packet
                .replace("Connection:", "Location: /redirect\r\nConnection:")
                .as_bytes(),
            1024
        )
        .is_err()
    );
}

#[tokio::test]
async fn a_lost_queue_ack_is_never_a_refusal_or_a_second_attempt() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut socket = TcpStream::connect(listener.local_addr()?).await?;
    let (incoming, _) = listener.accept().await?;
    let owner = tokio::spawn(async move {
        use tokio::io::AsyncBufReadExt;
        let mut input = tokio::io::BufReader::new(incoming);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(input.read_line(&mut headers).await.unwrap() > 0);
        }
        assert!(headers.starts_with(&format!(
            "POST /v1/sessions/session_test/turns/{ID}/interleave HTTP/1.1\r\n"
        )));
        assert!(headers.contains("X-Jcode-Phone-Local: 1\r\n"));
        assert!(!headers.to_ascii_lowercase().contains("authorization:"));
        let size = headers
            .lines()
            .find_map(|s| s.strip_prefix("Content-Length: "))
            .unwrap();
        let mut input_body = vec![0; size.parse().unwrap()];
        input.read_exact(&mut input_body).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&input_body).unwrap()["content"],
            "hello"
        );
        // The owner consumes the request and drops the response.
    });
    let input = crate::gateway::InterleaveRequest {
        content: "hello".into(),
        display_role: Some("user".into()),
        images: vec![],
        client_id: Some("a57c7591-f4e0-45ab-bc30-1c5af41f2092".into()),
    };
    assert!(
        exchange(
            &mut socket,
            "session_test",
            ID,
            "fixture",
            Some(Write::Interleave(input))
        )
        .await
        .is_err()
    );
    owner.await?;
    assert!(
        tokio::time::timeout(Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn background_peer_needs_the_same_call_and_a_terminal_ack() -> Result<()> {
    use tokio::io::AsyncBufReadExt;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    for (session, status, body, moved) in [
        (
            "session_test",
            "200 OK",
            r#"{"moved":true,"tool_call_id":"call"}"#,
            true,
        ),
        (
            "session_exec-chat",
            "200 OK",
            r#"{"moved":true,"tool_call_id":"other"}"#,
            false,
        ),
        ("session_test", "202 Accepted", r#"{"queued":true}"#, false),
    ] {
        let mut socket = TcpStream::connect(listener.local_addr()?).await?;
        let (incoming, _) = listener.accept().await?;
        let owner = tokio::spawn(async move {
            let mut io = tokio::io::BufReader::new(incoming);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(io.read_line(&mut headers).await.unwrap() > 0);
            }
            assert!(headers.starts_with(&format!(
                "POST /v1/sessions/{session}/turns/{ID}/background HTTP/1.1\r\n"
            )));
            assert!(headers.contains("X-Jcode-Phone-Local: 1\r\n"));
            assert_eq!(
                headers.contains("X-Jcode-Continuity-View: mobile\r\n"),
                session == "session_test"
            );
            let expected = br#"{"tool_call_id":"call"}"#;
            let mut input = vec![0; expected.len()];
            io.read_exact(&mut input).await.unwrap();
            assert_eq!(input, expected);
            io.get_mut().write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        });
        let input = Write::Background(super::super::Background {
            tool_call_id: "call".into(),
        });
        let reply = exchange(&mut socket, session, ID, "fixture", Some(input)).await?;
        owner.await?;
        assert!(matches!(
            (reply, moved),
            (Reply::Moved(_), true) | (Reply::Unavailable, false)
        ));
    }
    Ok(())
}
