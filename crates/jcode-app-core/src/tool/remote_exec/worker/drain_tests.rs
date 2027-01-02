use super::*;
use tokio::io::AsyncReadExt;
use tokio::time::{Duration, timeout};

enum Close {
    Rotate,
    Eof,
    StalledEof,
}

#[tokio::test]
async fn retiring_worker_flushes_a_backpressured_terminal_reply_before_eof() {
    check_backpressured_reply(Close::Rotate).await;
}

#[tokio::test]
async fn input_eof_flushes_a_backpressured_terminal_reply() {
    check_backpressured_reply(Close::Eof).await;
}

#[tokio::test]
async fn stalled_eof_flush_is_bounded_by_one_write_limit() {
    check_backpressured_reply(Close::StalledEof).await;
}

async fn check_backpressured_reply(close: Close) {
    let (mut input, reader) = tokio::io::duplex(1024);
    let (writer, mut output) = tokio::io::duplex(1);
    let lifecycle = WorkerLifecycle::default();
    let retire = lifecycle.retire.clone();
    let mut worker = tokio::spawn(run_worker_bound(reader, writer, false, None, lifecycle));
    // An unsupported tool gives a deterministic terminal result without
    // invoking any local tools. Only one byte can reach the peer at a time.
    let call = serde_json::json!({
        "type": "call", "id": 7, "name": "unsupported", "input": {},
        "session_id": "s", "message_id": "m", "tool_call_id": "t"
    });
    input
        .write_all(format!("{call}\n").as_bytes())
        .await
        .unwrap();
    let mut bytes = vec![0];
    timeout(Duration::from_secs(5), output.read_exact(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    if matches!(close, Close::Rotate) {
        retire.cancel();
    } else {
        input.shutdown().await.unwrap();
    }
    tokio::time::pause();
    assert!(timeout(Duration::from_secs(1), &mut worker).await.is_err());
    assert!(retire.is_cancelled(), "cannot reuse a half-closed worker");
    if matches!(close, Close::StalledEof) {
        let result = timeout(transport::WRITE_LIMIT, worker)
            .await
            .unwrap()
            .unwrap();
        assert!(result.is_err());
        return;
    }
    tokio::time::resume();
    timeout(Duration::from_secs(5), output.read_to_end(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(bytes.last(), Some(&b'\n'));
    assert!(matches!(
        serde_json::from_slice::<Frame>(&bytes).unwrap(),
        Frame::Result {
            id: 7,
            error: Some(_),
            ..
        }
    ));
}
