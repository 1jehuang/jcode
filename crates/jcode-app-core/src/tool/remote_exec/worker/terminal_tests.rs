use super::*;
use crate::tool::bash::MAX_TERMINAL_TIMEOUT_MS;
use jcode_serverless::gateway::{CAP_BASH_TERMINAL_V1, SERVER_SUPPORTED_CAPABILITIES};
use serde_json::json;
use tokio::io::DuplexStream;
use tokio::time::{sleep, timeout};

type Peer = BufReader<DuplexStream>;

async fn attach(
    dir: &std::path::Path,
) -> (Peer, CancellationToken, tokio::task::JoinHandle<Result<()>>) {
    let (stream, gateway) = tokio::io::duplex(65536);
    let mut peer = BufReader::new(gateway);
    let lifecycle = WorkerLifecycle::default();
    let retire = lifecycle.retire.clone();
    let dir = dir.to_owned();
    let worker = tokio::spawn(async move {
        upgrade_and_serve_ready(
            stream,
            "host",
            "session",
            "test",
            Some(&dir),
            uuid::Uuid::nil(),
            lifecycle,
        )
        .await
    });
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(peer.read_line(&mut headers).await.unwrap(), 0);
    }
    assert!(
        headers
            .lines()
            .any(|line| line.split(',').any(|s| s == CAP_BASH_TERMINAL_V1))
    );
    assert!(SERVER_SUPPORTED_CAPABILITIES.contains(&CAP_BASH_TERMINAL_V1));
    peer.get_mut()
        .write_all(b"HTTP/1.1 101 Switching Protocols\r\n\r\n")
        .await
        .unwrap();
    (peer, retire, worker)
}

fn call(id: u64, command: &str) -> Value {
    json!({"type":"call", "id":id, "name":"bash", "session_id":"session", "message_id":"m",
        "tool_call_id":"t", "input":{"command":command, "timeout":600000},
        "bash_terminal_v1":MAX_TERMINAL_TIMEOUT_MS})
}

async fn send(peer: &mut Peer, frame: Value) {
    peer.get_mut()
        .write_all(format!("{frame}\n").as_bytes())
        .await
        .unwrap();
}

async fn receipt(peer: &mut Peer) -> Value {
    let mut line = String::new();
    timeout(Duration::from_secs(8), peer.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

#[tokio::test]
async fn only_an_explicit_valid_frame_flag_can_request_terminal_bash() {
    let dir = tempfile::tempdir().unwrap();
    let (mut peer, _, worker) = attach(dir.path()).await;
    let mut legacy = call(1, "sleep .03; exit 124");
    legacy.as_object_mut().unwrap().remove("bash_terminal_v1");
    legacy["input"]["bash_terminal_v1"] = json!(1);
    let legacy = json!(serde_json::from_value::<Frame>(legacy).unwrap());
    assert!(legacy.get("bash_terminal_v1").is_none());
    send(&mut peer, legacy).await;
    assert_eq!(
        receipt(&mut peer).await["metadata"],
        json!({"exit_code":124})
    );
    for (id, ms) in [
        (2, 0),
        (3, MAX_TERMINAL_TIMEOUT_MS + 1),
        (4, u64::MAX),
        (5, 1_000),
    ] {
        let mut invalid = call(id, "touch not-started");
        invalid["bash_terminal_v1"] = json!(ms);
        invalid["input"]["run_in_background"] = json!(id == 5);
        send(&mut peer, invalid).await;
        assert!(receipt(&mut peer).await["error"].is_string());
    }
    assert!(!dir.path().join("not-started").exists());
    drop(peer);
    worker.await.unwrap().unwrap();

    let (gateway, stream) = tokio::io::duplex(4096);
    let (reader, writer) = tokio::io::split(stream);
    let worker = tokio::spawn(run_worker_inner(reader, writer, false));
    let mut peer = BufReader::new(gateway);
    send(&mut peer, call(1, "exit 0")).await;
    assert!(receipt(&mut peer).await["error"].is_string());
    drop(peer);
    worker.await.unwrap().unwrap();
}

async fn wait_for_file(path: PathBuf) {
    timeout(Duration::from_secs(5), async {
        while !path.exists() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("shell reached barrier");
}

#[tokio::test]
async fn one_bounded_receipt_survives_legacy_foreground_and_rotation_limits() {
    let dir = tempfile::tempdir().unwrap();
    let (mut peer, retire, worker) = attach(dir.path()).await;
    send(&mut peer, call(7, "echo once >> launches; touch ready; while ! test -f release; do sleep .01; done; printf 'start%100000s' ''; printf '%100000s' '' >&2; exit 124")).await;
    wait_for_file(dir.path().join("ready")).await;
    retire.cancel();
    sleep(Duration::from_millis(10)).await;
    tokio::time::pause();
    tokio::time::advance(TOOL_REPLY_TIMEOUT + Duration::from_secs(1)).await;
    tokio::time::resume();
    tokio::task::yield_now().await;
    assert!(!worker.is_finished());
    std::fs::write(dir.path().join("release"), "").unwrap();
    let reply = receipt(&mut peer).await;
    assert_eq!(reply["id"], 7);
    assert_eq!(reply["metadata"], json!({"exit_code":124}));
    let text = reply["output"].as_str().unwrap();
    assert!(text.starts_with("start") && text.contains("output truncated") && text.len() < 31_000);
    worker.await.unwrap().unwrap();
    assert!(transport::read_frame(&mut peer).await.unwrap().is_none());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("launches")).unwrap(),
        "once\n"
    );
}

#[tokio::test]
async fn hard_cap_cancel_and_eof_kill_the_group_and_reap_its_leader() {
    for stop in ["hard cap", "cancel", "eof"] {
        let dir = tempfile::tempdir().unwrap();
        let (mut peer, _, worker) = attach(dir.path()).await;
        send(&mut peer, call(1, "printf partial; printf detail >&2; echo $$ > leader; (touch ready; while ! test -f release; do sleep .01; done; touch leaked) & wait")).await;
        wait_for_file(dir.path().join("ready")).await;
        let pid = std::fs::read_to_string(dir.path().join("leader"))
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap();
        match stop {
            "hard cap" => {
                tokio::time::pause();
                tokio::time::advance(Duration::from_millis(MAX_TERMINAL_TIMEOUT_MS + 1)).await;
                tokio::time::resume();
                let reply = receipt(&mut peer).await;
                assert_eq!(
                    reply["metadata"],
                    json!({"timed_out":true,"timeout_ms":MAX_TERMINAL_TIMEOUT_MS,"exit_code":null})
                );
                let text = reply["output"].as_str().unwrap();
                assert!(text.contains("partial\ndetail") && text.contains("Do not replay"));
                assert_eq!(
                    jcode_sys::kill(pid, 0).unwrap_err().raw_os_error(),
                    Some(libc::ESRCH)
                );
            }
            "cancel" => {
                send(&mut peer, json!({"type":"cancel", "id":1})).await;
                send(
                    &mut peer,
                    json!({"type":"probe_env", "id":2, "health_only":true}),
                )
                .await;
                assert_eq!(receipt(&mut peer).await["id"], 2);
            }
            _ => peer.get_mut().shutdown().await.unwrap(),
        }
        timeout(Duration::from_secs(5), async {
            while jcode_sys::kill(pid, 0).is_ok() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("shell was reaped");
        std::fs::write(dir.path().join("release"), "").unwrap();
        sleep(Duration::from_millis(100)).await;
        assert!(!dir.path().join("leaked").exists(), "{stop}");
        drop(peer);
        worker.await.unwrap().unwrap();
    }
}
