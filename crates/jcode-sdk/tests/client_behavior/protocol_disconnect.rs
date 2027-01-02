use super::*;

#[test]
fn malformed_frames_fail_pending_requests_and_preserve_protocol_reason() {
    for bytes in [b"not JSON\n".as_slice(), b"\xff\n".as_slice()] {
        let client = fake_harness(move |_, writer| {
            writer.write_all(bytes).unwrap();
            writer.flush().unwrap();
        });
        let events = client.events(None);
        assert!(client.disconnect_reason().is_none());
        let error = client
            .ping()
            .expect_err("malformed frame must fail the waiter");
        assert_eq!(error.kind, jcode_sdk::ErrorKind::Protocol);
        assert_eq!(error.code(), "protocol");
        assert_eq!(
            client.disconnect_reason().unwrap().kind,
            jcode_sdk::ErrorKind::Protocol
        );
        assert!(client.is_closed());
        assert!(events.next_timeout(Duration::from_secs(1)).is_none());
        assert_eq!(
            client.ping().unwrap_err().kind,
            jcode_sdk::ErrorKind::Protocol
        );
    }
}

#[test]
fn events_opened_after_a_disconnect_end_at_once() {
    let client = fake_harness(|_, writer| {
        writer.write_all(b"not JSON\n").unwrap();
        writer.flush().unwrap();
    });
    let before = client.events(None);
    client.ping().expect_err("the malformed frame disconnects");
    assert!(before.next().is_none());

    let after = client.events(None);
    let (ended, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || drop(ended.send(after.next())));
    assert_eq!(wait.recv_timeout(Duration::from_secs(5)), Ok(None));
}
