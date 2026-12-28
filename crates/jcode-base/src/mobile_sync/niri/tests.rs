use super::*;
use crate::mobile_sync::{
    MobileSyncState, mobile_http_tests::read_request, save_state, set_phone_messages_off,
};
use jcode_env::EnvVarGuard;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::time::timeout;

#[test]
fn one_layout_owner_per_home_without_blocking_transcript_sync() {
    let home = tempfile::tempdir().unwrap();
    let _transcripts = locks::try_background_lock(home.path()).unwrap().unwrap();
    let lease = locks::try_layout_lock(home.path()).unwrap().unwrap();
    assert!(locks::try_layout_lock(home.path()).unwrap().is_none());
    drop(lease);
    assert!(locks::try_layout_lock(home.path()).unwrap().is_some());
}

#[tokio::test]
async fn disabled_signed_out_cloud_and_secondary_reporters_never_open_niri() {
    let _guard = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let _key = EnvVarGuard::remove("JCODE_API_KEY");
    let mut focus = desktop::FocusTimes::default();
    let no_socket = home.path().join("not-running");
    report_while_owner(&no_socket, &mut focus).await.unwrap();
    save_state(&MobileSyncState {
        enabled: true,
        ..Default::default()
    })
    .unwrap();
    report_while_owner(&no_socket, &mut focus).await.unwrap();
    let _key = EnvVarGuard::set("JCODE_API_KEY", "fixture");
    let cloud = EnvVarGuard::set("JCODE_CLOUD_MACHINE", "1");
    report_while_owner(&no_socket, &mut focus).await.unwrap();
    drop(cloud);
    set_phone_messages_off(true).unwrap();
    report_while_owner(&no_socket, &mut focus).await.unwrap();
    set_phone_messages_off(false).unwrap();
    let owner = locks::try_layout_lock(home.path()).unwrap().unwrap();
    report_while_owner(&no_socket, &mut focus).await.unwrap();
    drop(owner);
    // The enabled, signed-in owner is the only one reaching the missing socket.
    assert!(report_while_owner(&no_socket, &mut focus).await.is_err());
}

#[tokio::test]
async fn layout_only_wire_batches_and_rechecks_account_and_opt_out() {
    let _guard = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let _base = EnvVarGuard::set("JCODE_API_BASE", &base);
    let _key = EnvVarGuard::set("JCODE_API_KEY", "fixture");
    let enabled = MobileSyncState {
        enabled: true,
        ..Default::default()
    };
    save_state(&enabled).unwrap();
    let initial = generation().await.unwrap().unwrap();
    let layout = json!({"workspace":2,"column":7,"row":3,"focused":false,"active":true,"output":1,"focused_at_ms":1_780_000_000_001_u64});
    let entries: Vec<_> = (0..91)
        .map(|i| Placement {
            session_id: format!("session_{i}"),
            layout: (i > 1).then(|| serde_json::from_value(layout.clone()).unwrap()),
            window_closed_at_ms: (i == 1).then_some(NonZeroU64::new(1_780_000_020_123).unwrap()),
        })
        .collect();
    let client = reqwest::Client::new();
    let account = Account {
        home: home.path().to_owned(),
        base,
        key: "fixture".into(),
        enabled_at: initial,
    };
    let send = || async {
        upload(
            &client,
            &account,
            "machine",
            &entries,
            &mut closures::Tracker::default(),
        )
        .await
    };
    timeout(Duration::from_secs(5), async {
        let (sent, ()) = tokio::join!(send(), async {
            for range in [0..90, 90..91] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = read_request(&mut socket).await;
                let (headers, body) = request.split_once("\r\n\r\n").unwrap();
                assert!(headers.starts_with("POST /v1/mobile/commands/layout-local HTTP/1.1\r\n"));
                assert!(headers.contains("authorization: Bearer fixture\r\n"));
                let sessions: Vec<_> = range.map(|i| if i == 0 {
                    json!({"session_id":"session_0"})
                } else if i == 1 {
                    json!({"session_id":"session_1", "window_closed_at_ms":1_780_000_020_123_u64})
                } else {
                    json!({"session_id":format!("session_{i}"), "layout":layout})
                }).collect();
                assert_eq!(serde_json::from_str::<Value>(body).unwrap(), json!({"machine":"machine", "sessions":sessions}));
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}").await.unwrap();
            }
        });
        assert!(sent.unwrap());
        drop(listener);
        // Any stale attempt to upload would now fail with connection refused.
        let changed = EnvVarGuard::set("JCODE_API_KEY", "different-fixture");
        assert!(!send().await.unwrap());
        drop(changed);
        save_state(&MobileSyncState::default()).unwrap();
        assert!(!send().await.unwrap());
        save_state(&enabled).unwrap();
        assert!(!send().await.unwrap());
    }).await.unwrap();
}
