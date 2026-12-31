use super::*;
use jcode_env::EnvVarGuard as Env;
use serde_json::{Value, json};
use std::path::Path;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

const CHAT: &str = "session_exec-chat-v1_1790191044353_621ff7b98fbf962b";
const OWNER: &str = "owner-a";

fn device(dir: &Path) -> Device {
    Device::new(
        Some("xps14".into()),
        Some(dir.into()),
        Some(CHAT.into()),
        false,
    )
    .unwrap()
}

#[test]
fn requires_explicit_scope_and_a_real_header_safe_directory() {
    let dir = tempfile::tempdir().unwrap();
    let make = |scope: Option<&str>, all| {
        Device::new(
            Some("xps14".into()),
            Some(dir.path().into()),
            scope.map(str::to_owned),
            all,
        )
    };
    for (scope, all) in [
        (None, false),
        (Some(CHAT), true),
        (Some("*"), false),
        (Some("@owner-v1"), false),
        (Some("session_exec-"), false),
    ] {
        assert!(make(scope, all).is_err());
    }
    let device = make(Some(CHAT), false).unwrap();
    assert_eq!(
        device.workdir,
        dir.path().canonicalize().unwrap().to_str().unwrap()
    );
    for text in [
        CHAT,
        "full local shell access as your user",
        "NOT a sandbox",
        "Ctrl-C",
    ] {
        assert!(device.warning().contains(text));
    }
    assert!(
        make(None, true)
            .unwrap()
            .warning()
            .contains("ALL current and future")
    );
    let path = dir.path().join("file");
    std::fs::write(&path, "not a directory").unwrap();
    assert!(Device::new(Some("dev".into()), Some(path), None, true).is_err());
    #[cfg(unix)]
    for name in ["bad\r\nheader", "trailing ", "tab\tname"] {
        let path = dir.path().join(name);
        std::fs::create_dir(&path).unwrap();
        assert!(Device::new(Some("dev".into()), Some(path), None, true).is_err());
    }
}

fn call(dir: &str, name: &str, input: Value) -> Value {
    json!({
        "type":"call", "id":1, "name":name, "input":input, "message_id":"m", "tool_call_id":"t",
        "session_id": format!("{OWNER}::mobile::{CHAT}"), "working_dir":dir
    })
}

#[test]
fn only_six_tools_exact_namespace_and_directory_plus_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let mut device = device(dir.path());
    let mut request = call(&device.workdir, "read", json!({}));
    let allowed = |device: &Device, request: &Value| {
        let frame: Frame = serde_json::from_value(request.clone()).unwrap();
        Access {
            device,
            lease: Lease::Fixture(OWNER),
        }
        .admit(&frame)
        .is_ok()
    };
    assert_eq!(
        ROUTED,
        &["bash", "read", "write", "edit", "apply_patch", "agentgrep"]
    );
    let metrics = |sid: &str| json!({"type":"env_resources", "id":1, "session_id":sid});
    assert!(allowed(&device, &json!({"type":"env_ping", "id":1})));
    assert!(allowed(
        &device,
        &metrics(&format!("{OWNER}::mobile::{CHAT}"))
    ));
    assert!(!allowed(
        &device,
        &metrics("owner-a::mobile::session_exec-other")
    ));
    assert!(!allowed(
        &device,
        &metrics(&format!("owner-b::mobile::{CHAT}"))
    ));
    for name in ROUTED {
        request["name"] = json!(name);
        assert!(allowed(&device, &request));
    }
    for name in [
        "__video_sample",
        "__jarvis_speak",
        "bg",
        "swarm",
        "batch",
        "env",
        "Read",
    ] {
        request["name"] = json!(name);
        assert!(!allowed(&device, &request));
    }
    request["name"] = json!("read");
    for path in [
        Value::Null,
        json!("."),
        json!(format!("{}/.", device.workdir)),
    ] {
        request["working_dir"] = path;
        assert!(!allowed(&device, &request));
    }
    request["working_dir"] = json!(&device.workdir);
    request["session_id"] = json!("owner-a::mobile::session_exec-other");
    assert!(!allowed(&device, &request));
    device.scope = DeviceScope::AllMobile;
    assert!(allowed(&device, &request));
    for session in [
        CHAT,
        "owner-b::mobile::session_exec-other",
        "owner-a2::mobile::session_exec-other",
        "owner-a::session_exec-other",
        "owner-a::owner::session_exec-other",
        "owner-a::owner::mobile::session_exec-other",
        "owner-a::mobile::native",
        "owner-a::mobile::session_exec-",
        "owner-a::mobile::session_exec-a::other",
        "owner-a::mobile::session_exec-../bad",
    ] {
        request["session_id"] = json!(session);
        assert!(!allowed(&device, &request));
    }
    device.scope = DeviceScope::Owner;
    assert!(!allowed(
        &device,
        &metrics(&format!("{OWNER}::mobile::{CHAT}"))
    ));
    assert!(allowed(&device, &metrics("owner-a::owner::native")));
    for session in [
        "owner-a::owner::native",
        "owner-a::owner::mobile::session_exec-other",
    ] {
        request["session_id"] = json!(session);
        assert!(allowed(&device, &request));
    }
    for session in [
        "owner-b::owner::native",
        "owner-a2::owner::native",
        "owner-a::mobile::session_exec-other",
        "owner-a::owner::",
        "owner-a::owner::mobile::",
        "owner-a::owner::../bad",
        "owner-a::owner::native::extra",
    ] {
        request["session_id"] = json!(session);
        assert!(!allowed(&device, &request));
    }
    assert!(allowed(&device, &json!({"type":"cancel","id":1})));
    for request in [
        json!({"type":"probe_env", "id":1}),
        json!({"type":"run_hook", "id":1, "command":"true", "stdin_json":"", "timeout_ms":1}),
        json!({"type":"infer", "id":1, "binding":"x", "messages":[], "tools":[], "system":""}),
        json!({"type":"infer_callback", "id":1, "request_id":"r", "tool_name":"read", "input":{}}),
        json!({"type":"infer_receipt", "id":1, "request_id":"r", "content":"x", "is_error":false}),
        json!({"type":"result", "id":1, "output":"x"}),
    ] {
        assert!(!allowed(&device, &request));
    }
}

fn start(device: Device) -> (BufReader<DuplexStream>, tokio::task::JoinHandle<Result<()>>) {
    let (peer, worker) = tokio::io::duplex(8192);
    let task = tokio::spawn(async move {
        device
            .serve(worker, Wire::Json, Lease::Fixture(OWNER))
            .await
    });
    (BufReader::new(peer), task)
}

async fn send(peer: &mut BufReader<DuplexStream>, frame: Value) {
    peer.write_all(format!("{frame}\n").as_bytes())
        .await
        .unwrap();
}

async fn receive(peer: &mut BufReader<DuplexStream>) -> Value {
    let mut line = String::new();
    timeout(Duration::from_secs(10), peer.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

#[tokio::test]
async fn worker_reads_local_cwd_but_closes_before_a_forged_write() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("test.txt"), "scoped-local-content").unwrap();
    let device = device(dir.path());
    let read = call(&device.workdir, "read", json!({"file_path":"test.txt"}));
    let mut write = call(
        &device.workdir,
        "write",
        json!({"file_path":"forged", "content":"not allowed"}),
    );
    write["id"] = json!(2);
    write["session_id"] = json!(format!("other::mobile::{CHAT}"));
    let (mut peer, task) = start(device);
    send(&mut peer, read).await;
    let reply = receive(&mut peer).await;
    assert!(
        reply["output"]
            .as_str()
            .unwrap()
            .contains("scoped-local-content"),
        "{reply}"
    );
    send(&mut peer, write).await;
    assert!(
        timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(!dir.path().join("forged").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn shared_shell_does_not_detach_or_promote_a_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let device = device(dir.path());
    let mut request = call(
        &device.workdir,
        "bash",
        json!({
            "command":"echo denied > marker", "run_in_background":true,
        }),
    );
    let (mut peer, task) = start(device);
    send(&mut peer, request.clone()).await;
    let denied = receive(&mut peer).await;
    assert!(
        denied["error"]
            .as_str()
            .unwrap()
            .contains("managed by the runtime")
    );
    assert!(!dir.path().join("marker").exists());
    request["id"] = json!(2);
    request["input"] = json!({"command":"sleep 60", "timeout":50});
    send(&mut peer, request).await;
    let reply = receive(&mut peer).await;
    assert!(reply["error"].as_str().unwrap().contains("timed out"));
    assert!(reply["metadata"].is_null());
    drop(peer);
    task.await.unwrap().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_and_disconnect_terminate_the_shared_shell_group() {
    for disconnect in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let device = device(dir.path());
        let mut bash = call(
            &device.workdir,
            "bash",
            json!({"command":"sleep 60 & echo $! > child; wait"}),
        );
        let (mut peer, task) = start(device);
        send(&mut peer, bash.clone()).await;
        let child: u32 = timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(s) = std::fs::read_to_string(dir.path().join("child"))
                    && let Ok(pid) = s.trim().parse()
                {
                    break pid;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("shared shell did not start");
        if disconnect {
            peer.shutdown().await.unwrap();
        } else {
            send(&mut peer, json!({"type":"cancel", "id":1})).await;
            bash["id"] = json!(2);
            bash["input"] = json!({"command":"echo still-connected"});
            send(&mut peer, bash).await;
            assert_eq!(receive(&mut peer).await["output"], "still-connected\n");
        }
        timeout(Duration::from_secs(10), async {
            while crate::platform::is_process_running(child) {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("shared descendant survived cancellation");
        drop(peer);
        task.await.unwrap().unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn reconnects_with_bounded_backoff_but_never_follows_a_login_change() -> Result<()> {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let _env = [
        catalog::JCODE_ACCOUNT_ID_ENV,
        catalog::JCODE_API_KEY_ENV,
        catalog::JCODE_API_BASE_ENV,
        SERVERLESS_URL_ENV,
        "JCODE_EXECUTION_ACCOUNT_SHA256",
        "JCODE_MOBILE_EXECUTION",
        "JCODE_SERVERLESS_VAULT_READ_ONLY",
    ]
    .map(Env::remove);
    assert!(Login::load().is_err());
    let path = home.env_file_path(catalog::JCODE_ENV_FILE);
    let saved = "JCODE_ACCOUNT_ID=owner-a\nJCODE_API_KEY=fake-only\n";
    std::fs::write(&path, saved)?;
    let (login, _) = Login::load()?;
    for (key, value) in [
        (SERVERLESS_URL_ENV, "http://runtime.jcode.sh"),
        (SERVERLESS_URL_ENV, "https://runtime.jcode.sh.example"),
        (catalog::JCODE_API_BASE_ENV, "https://other.example"),
        ("JCODE_MOBILE_EXECUTION", "1"),
    ] {
        let _changed = Env::set(key, value);
        assert!(login.refresh().is_err());
    }
    // An initial collision is actionable, not a reason to spin forever. After
    // a successful connection the old socket may briefly own the same slot.
    let conflict = timeout(
        Duration::from_secs(1),
        device(home.root()).run(&login, async |_| {
            Err::<(DuplexStream, Wire, DeviceLease), _>(http::Failure::Conflict)
        }),
    )
    .await?
    .unwrap_err();
    assert!(conflict.to_string().contains("--name"));
    let mut attempts = Vec::new();
    let start = Instant::now();
    let stopped = device(home.root())
        .run(&login, async |token: SecretString| {
            assert_eq!(token.expose(), "fake-only");
            attempts.push(start.elapsed().as_secs());
            match attempts.len() {
                1 => Ok((
                    tokio::io::duplex(256).0,
                    Wire::Json,
                    DeviceLease::new(SystemTime::now() + Duration::from_secs(60), false),
                )),
                2 => Err(http::Failure::Conflict), // old slot not yet released
                8 => Err(http::Failure::Stop("denied")),
                _ => Err(http::Failure::Retry),
            }
        })
        .await
        .unwrap_err();
    assert_eq!(stopped.to_string(), "denied");
    assert_eq!(attempts, [0, 1, 3, 7, 15, 31, 61, 91]);
    for changed in [
        saved.replace("owner-a", "owner-b"),
        saved.replace("fake-only", "different"),
    ] {
        std::fs::write(&path, changed)?;
        assert!(login.refresh().is_err());
    }
    std::fs::write(&path, saved)?;
    let _tenant = Env::set(catalog::JCODE_ACCOUNT_ID_ENV, OWNER);
    let _token = Env::set(catalog::JCODE_API_KEY_ENV, "fake-only");
    login.refresh()?;
    std::fs::remove_file(&path)?;
    let error = timeout(LOGIN_INTERVAL * 2, login.monitor(Awake::default()))
        .await?
        .unwrap_err();
    assert_eq!(error.to_string(), SIGN_IN_CHANGED);
    Ok(())
}
