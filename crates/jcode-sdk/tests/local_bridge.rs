#![cfg(all(unix, feature = "local-bridge"))]

use jcode_sdk::{ApiEvent, ConnectOptions, ErrorKind, JcodeClient};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(5);

fn receive(reader: &mut BufReader<UnixStream>) -> Value {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn reply_to_probe(listener: &UnixListener, reply: Value) {
    let (mut probe, _) = listener.accept().unwrap();
    probe.set_read_timeout(Some(TIMEOUT)).unwrap();
    assert_eq!(
        receive(&mut BufReader::new(probe.try_clone().unwrap()))["type"],
        "ping"
    );
    writeln!(probe, "{reply}").unwrap();
}

fn serve(listener: UnixListener, label: &str, guarded: bool) {
    let (mut stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    let capability = if guarded {
        "live_attach"
    } else {
        "session_connections"
    };
    reply_to_probe(
        &listener,
        json!({"type":"pong","id":0,"capabilities":[capability]}),
    );
    if !guarded {
        reply_to_probe(
            &listener,
            json!({"type":"pong","id":0,"user_connected_session_ids":["session_shared_id"]}),
        );
    }
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let subscribe = receive(&mut reader);
    assert_eq!(subscribe["type"], "subscribe");
    assert_eq!(subscribe["target_session_id"], "session_shared_id");
    if guarded {
        assert_eq!(subscribe["require_live"], true);
    }
    let state = receive(&mut reader);
    assert_eq!(state["type"], "state");
    assert_eq!(receive(&mut reader)["type"], "get_model_catalog");
    for frame in [
        json!({"type":"state", "id":state["id"], "session_id":"session_shared_id", "is_processing":false}),
        json!({"type":"peer_user_message", "content":label}),
        json!({"type":"text_delta", "text":"answer"}),
    ] {
        writeln!(stream, "{frame}").unwrap();
    }
    let message = receive(&mut reader);
    assert_eq!(message["type"], "message");
    assert_eq!(message["content"], label);
    let ping = receive(&mut reader);
    assert_eq!(ping["type"], "ping");
    writeln!(stream, "{}", json!({"type":"pong", "id":ping["id"]})).unwrap();
    // The last SDK handle must also release the native attachment.
    assert_eq!(reader.read_line(&mut String::new()).unwrap(), 0);
}

#[test]
fn same_session_id_on_two_daemons_never_crosses_connections() {
    let root = tempfile::tempdir().unwrap();
    let mut servers = Vec::new();
    let mut panels = Vec::new();
    for label in ["first", "second"] {
        let socket = root.path().join(label);
        let listener = UnixListener::bind(&socket).unwrap();
        servers.push(std::thread::spawn(move || {
            serve(listener, label, label == "first")
        }));
        let client = JcodeClient::connect_to_daemon(
            &socket,
            ConnectOptions {
                request_timeout: Some(TIMEOUT),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(client.socket_path(), socket);
        let events = client.events(Some("session_shared_id"));
        let other = client.events(Some("session_unrelated"));
        let session = client.attach_session("session_shared_id").unwrap();
        assert_eq!(session.session_id, "session_shared_id");
        panels.push((label, client, events, other));
    }
    for (label, client, events, other) in panels {
        let mut mirrored = Vec::new();
        loop {
            match events.next_timeout(TIMEOUT).expect("live event") {
                ApiEvent::PeerUserMessage { content, .. } => mirrored.push(content),
                ApiEvent::TextDelta { text, .. } if text == "answer" => break,
                _ => {}
            }
        }
        assert_eq!(mirrored, [label]);
        assert!(other.next_timeout(Duration::ZERO).is_none());
        client
            .send_message("session_shared_id", label, vec![], None)
            .unwrap();
        // A round trip ensures the preceding send reached the translator.
        client.ping().unwrap();
    }
    for server in servers {
        server.join().unwrap();
    }
}

#[test]
fn legacy_daemon_without_a_connected_target_never_receives_subscribe() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("reused");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        reply_to_probe(
            &listener,
            json!({"type":"pong","id":0,"capabilities":["session_connections"]}),
        );
        reply_to_probe(
            &listener,
            json!({"type":"pong","id":0,"user_connected_session_ids":["other_session"]}),
        );
        assert_eq!(
            BufReader::new(stream)
                .read_line(&mut String::new())
                .unwrap(),
            0
        );
    });
    let client = JcodeClient::connect_to_daemon(
        &socket,
        ConnectOptions {
            request_timeout: Some(TIMEOUT),
            ..Default::default()
        },
    )
    .unwrap();
    let error = client.attach_session("saved_on_disk").unwrap_err();
    assert_eq!(error.code(), "unknown_session");
    drop(client);
    server.join().unwrap();
}

#[test]
fn missing_target_does_not_start_or_use_another_runtime() {
    let root = tempfile::tempdir().unwrap();
    let other = root.path().join("unrelated-api");
    let listener = UnixListener::bind(&other).unwrap();
    listener.set_nonblocking(true).unwrap();
    let result = JcodeClient::connect_to_daemon(
        &root.path().join("missing"),
        ConnectOptions {
            socket_path: Some(other),
            request_timeout: Some(TIMEOUT),
            ..Default::default()
        },
    );
    assert!(matches!(result, Err(e) if e.kind == ErrorKind::ConnectFailed));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
