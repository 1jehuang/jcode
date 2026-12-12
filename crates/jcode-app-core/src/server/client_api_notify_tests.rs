//! Regression tests for `Client::notify_auth_changed_for_provider`.
//!
//! The daemon acknowledges a lightweight control request *before* dispatching
//! it, and dispatch happens only if that `Ack` write succeeds. A client that
//! writes the frame and drops the socket immediately therefore races the
//! daemon: the `Ack` hits a closed peer, the handler returns early, and the
//! renewed login never clears the runtime cooldown. The client must wait for
//! the `Ack` before its connection goes away.

use super::*;
use crate::server::Client;
use crate::transport::Listener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Fake daemon that mirrors the real lightweight-control ordering: read one
/// request, try to write the `Ack`, and only record the dispatch if that write
/// succeeded. `ok` on a closed peer is what the real handler relies on.
async fn fake_daemon(mut listener: Listener, dispatched: Arc<AtomicUsize>) {
    let (stream, _) = listener.accept().await.expect("accept");
    let (reader, mut writer) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(reader);
    let mut line = String::new();
    reader.read_line(&mut line).await.expect("read request");
    let id = serde_json::from_str::<serde_json::Value>(&line).expect("json")["id"]
        .as_u64()
        .expect("id");
    let ack = format!(r#"{{"type":"ack","id":{id}}}"#) + "\n";
    // Same `?` semantics as `handle_lightweight_control_request`: a failed
    // `Ack` write aborts before dispatch.
    if tokio::io::AsyncWriteExt::write_all(&mut writer, ack.as_bytes())
        .await
        .is_err()
    {
        return;
    }
    dispatched.fetch_add(1, Ordering::SeqCst);
    // Keep the stream alive until the client is done with its read.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
}

fn client_paths(dir: &tempfile::TempDir) -> (std::path::PathBuf, Listener) {
    let path = dir.path().join("notify.sock");
    let listener = Listener::bind(&path).expect("bind");
    (path, listener)
}

#[tokio::test]
async fn notify_auth_changed_waits_for_daemon_ack_before_returning() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (path, listener) = client_paths(&dir);
    let dispatched = Arc::new(AtomicUsize::new(0));
    let server = tokio::spawn(fake_daemon(listener, Arc::clone(&dispatched)));

    let mut client = Client::connect_with_path(path).await.expect("connect");
    let id = client
        .notify_auth_changed_for_provider(Some("openai-compatible"))
        .await
        .expect("notify ok");
    assert_eq!(id, 1, "the request id is returned once the daemon acked");
    // The client may now be dropped (as `jcode login` does right after the
    // call); the dispatch must already have happened.
    drop(client);
    server.await.expect("server task");
    assert_eq!(
        dispatched.load(Ordering::SeqCst),
        1,
        "the daemon must have dispatched the renewal before the client disconnected"
    );
}

#[tokio::test]
async fn notify_auth_changed_rejects_error_reply_for_same_id() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("notify.sock");
    let listener = Listener::bind(&path).expect("bind");
    tokio::spawn(async move {
        // Windows' `accept` takes `&mut self`; Unix' does not need the `mut`.
        #[allow(unused_mut)]
        let mut listener = listener;
        let (stream, _) = listener.accept().await.expect("accept");
        let (reader, mut writer) = stream.into_split();
        let mut reader = tokio::io::BufReader::new(reader);
        let mut line = String::new();
        reader.read_line(&mut line).await.expect("read request");
        let id = serde_json::from_str::<serde_json::Value>(&line).expect("json")["id"]
            .as_u64()
            .expect("id");
        let err = format!(r#"{{"type":"error","id":{id},"message":"nope"}}"#) + "\n";
        tokio::io::AsyncWriteExt::write_all(&mut writer, err.as_bytes())
            .await
            .expect("write error");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    });

    let mut client = Client::connect_with_path(path).await.expect("connect");
    let err = client
        .notify_auth_changed_for_provider(Some("openai-compatible"))
        .await
        .expect_err("an explicit rejection must surface");
    assert!(
        err.to_string().contains("nope"),
        "error text should carry the daemon message, got: {err}"
    );
}

#[tokio::test]
async fn notify_auth_changed_tolerates_silent_daemon() {
    // Older daemons may not ack lightweight requests at all. The frame is on
    // the wire already, so the call must still succeed (best-effort) instead
    // of hanging or failing the login.
    let dir = tempfile::tempdir().expect("tempdir");
    let (path, listener) = client_paths(&dir);
    tokio::spawn(async move {
        // Windows' `accept` takes `&mut self`; Unix' does not need the `mut`.
        #[allow(unused_mut)]
        let mut listener = listener;
        let (stream, _) = listener.accept().await.expect("accept");
        let (reader, _writer) = stream.into_split();
        let mut reader = tokio::io::BufReader::new(reader);
        let mut line = String::new();
        reader.read_line(&mut line).await.expect("read request");
        // Never reply; hold the stream open longer than the client timeout.
        tokio::time::sleep(NOTIFY_AUTH_CHANGED_ACK_TIMEOUT + std::time::Duration::from_secs(2))
            .await;
    });

    let started = std::time::Instant::now();
    let mut client = Client::connect_with_path(path).await.expect("connect");
    let id = client
        .notify_auth_changed_for_provider(Some("openai-compatible"))
        .await
        .expect("silent daemon must not fail the notify");
    assert_eq!(id, 1);
    assert!(
        started.elapsed() >= NOTIFY_AUTH_CHANGED_ACK_TIMEOUT,
        "the client should have waited for the ack timeout"
    );
}
