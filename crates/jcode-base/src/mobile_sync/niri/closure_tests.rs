use super::*;
use crate::mobile_sync::{
    MobileSyncState,
    mobile_http_tests::read_request,
    niri::{Account, upload},
    save_state,
};
use jcode_env::EnvVarGuard;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

fn isolated_home() -> (tempfile::TempDir, EnvVarGuard, EnvVarGuard) {
    let home = tempfile::tempdir().unwrap();
    crate::storage::ensure_private_runtime_dir(home.path()).unwrap();
    let root = EnvVarGuard::set("JCODE_HOME", home.path());
    let runtime = EnvVarGuard::set("JCODE_RUNTIME_DIR", home.path());
    for dir in [
        "client_sessions",
        "sessions",
        "active_pids",
        "streaming_pids",
    ] {
        fs::create_dir(home.path().join(dir)).unwrap();
    }
    (home, root, runtime)
}

fn position(id: &str) -> Placement {
    Placement {
        session_id: id.into(),
        layout: Some(
            serde_json::from_value(json!({
                "workspace":1,"column":1,"row":1,"focused":false,"active":true,"output":1
            }))
            .unwrap(),
        ),
        window_closed_at_ms: None,
    }
}

fn previously_mapped(ids: &[&str], now: DateTime<Utc>) -> Tracker {
    let mut tracker = Tracker::default();
    let clients: Vec<_> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| (std::process::id() + i as u32, id.to_string()))
        .collect();
    let mut placements = ids.iter().map(|id| position(id)).collect();
    tracker.observe(&mut placements, &clients, now - TimeDelta::seconds(15));
    tracker
}

fn no_windows(tracker: &mut Tracker, now: DateTime<Utc>) -> Vec<Placement> {
    let mut events = vec![];
    tracker.observe(&mut events, &[], now);
    events
}

fn save(id: &str, status: SessionStatus, at: DateTime<Utc>) {
    fs::write(
        session::session_path(id).unwrap(),
        json!({
            "id":id,"status":status,"updated_at":at,"messages":["private"]
        })
        .to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn final_transport_and_closed_save_retry_the_same_event_only_until_ack() {
    let _guard = storage::lock_test_env();
    let (home, _home, _runtime) = isolated_home();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let _base = EnvVarGuard::set("JCODE_API_BASE", &base);
    let _key = EnvVarGuard::set("JCODE_API_KEY", "fixture");
    save_state(&MobileSyncState {
        enabled: true,
        ..Default::default()
    })
    .unwrap();
    let account = Account {
        home: home.path().into(),
        base,
        key: "fixture".into(),
        enabled_at: super::super::generation().await.unwrap().unwrap(),
    };
    session::record_window_closed("a");
    save("a", SessionStatus::Closed, Utc::now());
    let now = Utc::now() + TimeDelta::seconds(6);
    let mut tracker = previously_mapped(&["a"], now);
    assert!(no_windows(&mut tracker, now - TimeDelta::seconds(5)).is_empty());
    let client = reqwest::Client::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        for (delay, accept) in [(0, false), (30, true)] {
            let batch = no_windows(&mut tracker, now + TimeDelta::seconds(delay));
            assert_eq!(batch.len(), 1);
            let (sent, ()) = tokio::join!(upload(&client, &account, "machine", &batch, &mut tracker), async {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = read_request(&mut socket).await;
                let (_, body) = request.split_once("\r\n\r\n").unwrap();
                assert_eq!(serde_json::from_str::<Value>(body).unwrap(), json!({
                    "machine":"machine", "sessions":[{"session_id":"a", "window_closed_at_ms":now.timestamp_millis()}]
                }));
                let reply = json!({"ok":accept}).to_string();
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).as_bytes()).await.unwrap();
            });
            assert_eq!(sent.is_ok(), accept);
        }
    }).await.unwrap();
    assert!(no_windows(&mut tracker, now + TimeDelta::seconds(35)).is_empty());
}

#[test]
fn only_fresh_final_closed_metadata_after_eof_is_evidence() {
    let _guard = storage::lock_test_env();
    let (home, _home, _runtime) = isolated_home();
    let ids = [
        "missing_eof",
        "missing_status",
        "busy",
        "active",
        "crashed",
        "reload",
        "stale",
        "future",
        "torn",
        "journal",
        "reopened",
        "other_client",
    ];
    for id in ids.iter().copied().chain(["not_mapped"]) {
        if id != "missing_eof" {
            session::record_window_closed(id);
        }
        let status = match id {
            "crashed" => SessionStatus::Crashed { message: None },
            "reload" => SessionStatus::Reloaded,
            "journal" => SessionStatus::Active,
            _ => SessionStatus::Closed,
        };
        let at = match id {
            "stale" => Utc::now() - TimeDelta::minutes(5),
            "future" => Utc::now() + TimeDelta::minutes(5),
            _ => Utc::now(),
        };
        if id != "missing_status" {
            save(id, status, at);
        }
    }
    fs::write(home.path().join("active_pids/active"), "1").unwrap();
    fs::write(home.path().join("streaming_pids/busy"), "1").unwrap();
    fs::write(
        home.path()
            .join("client_sessions")
            .join(std::process::id().to_string()),
        "other_client",
    )
    .unwrap();
    fs::write(session::session_journal_path("torn").unwrap(), "{\"meta\":").unwrap();
    for (id, status) in [("journal", "Closed"), ("reopened", "Active")] {
        let entry = json!({"meta":{"status":status,"updated_at":Utc::now()}});
        fs::write(
            session::session_journal_path(id).unwrap(),
            format!("{entry}\n"),
        )
        .unwrap();
    }
    let now = Utc::now() + TimeDelta::seconds(6);
    let mut tracker = previously_mapped(&ids, now);
    assert!(no_windows(&mut tracker, now - TimeDelta::seconds(5)).is_empty());
    let events = no_windows(&mut tracker, now);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].session_id, "journal");
    assert!(no_windows(&mut tracker, now + TimeDelta::seconds(601)).is_empty());
}

#[test]
fn reconnect_partial_reads_and_floating_or_ambiguous_remaps_never_close() {
    let _guard = storage::lock_test_env();
    let (home, _home, _runtime) = isolated_home();
    session::record_window_closed("a");
    save("a", SessionStatus::Closed, Utc::now());
    let now = Utc::now() + TimeDelta::seconds(6);
    let pending = || {
        let mut tracker = previously_mapped(&["a"], now);
        assert!(no_windows(&mut tracker, now - TimeDelta::seconds(5)).is_empty());
        tracker
    };
    for mut placement in [Some(position("a")), None] {
        let mut tracker = pending();
        if let Some(p) = &mut placement {
            p.layout = None;
        }
        tracker.observe(
            &mut placement.into_iter().collect(),
            &[(100, "a".into())],
            now,
        );
        assert!(no_windows(&mut tracker, now + TimeDelta::seconds(10)).is_empty());
    }
    let marker = home
        .path()
        .join("client_sessions")
        .join(std::process::id().to_string());
    for path in [marker, home.path().join("jcode.reload")] {
        fs::write(&path, "").unwrap();
        assert!(no_windows(&mut pending(), now).is_empty());
        fs::remove_file(path).unwrap();
    }
    let mut tracker = pending();
    assert_eq!(no_windows(&mut tracker, now).len(), 1);
    session::clear_window_closed("a");
    assert!(no_windows(&mut tracker, now + TimeDelta::seconds(5)).is_empty());
    assert!(no_windows(&mut pending(), now).is_empty());
}

#[test]
fn wait_out_disconnect_grace_then_retire_a_retry_if_ownership_returns() {
    let _guard = storage::lock_test_env();
    let (home, _home, _runtime) = isolated_home();
    session::record_window_closed("a");
    let now = Utc::now() + TimeDelta::seconds(6);
    let mut tracker = previously_mapped(&["a"], now);
    let owner = home.path().join("active_pids/a");
    fs::write(&owner, "1").unwrap();
    assert!(no_windows(&mut tracker, now - TimeDelta::seconds(5)).is_empty());
    assert!(no_windows(&mut tracker, now).is_empty());
    fs::remove_file(&owner).unwrap();
    let settled = now + TimeDelta::seconds(30);
    save("a", SessionStatus::Closed, settled);
    assert_eq!(no_windows(&mut tracker, settled).len(), 1);
    fs::write(&owner, "2").unwrap();
    assert!(no_windows(&mut tracker, settled + TimeDelta::seconds(5)).is_empty());
    fs::remove_file(&owner).unwrap();
    assert!(no_windows(&mut tracker, settled + TimeDelta::seconds(10)).is_empty());

    // A new mapping after the original EOF cannot play back that close.
    let mut reopened = previously_mapped(&["a"], settled);
    assert!(no_windows(&mut reopened, settled - TimeDelta::seconds(5)).is_empty());
    assert!(no_windows(&mut reopened, settled).is_empty());
}

#[test]
fn switch_needs_a_unique_tiled_successor_on_the_same_client_and_closed_source() {
    let _guard = storage::lock_test_env();
    let (home, _home, _runtime) = isolated_home();
    let pid = std::process::id();
    fs::write(
        home.path().join("client_sessions").join(pid.to_string()),
        "b",
    )
    .unwrap();
    for (client, tiled, status, expected) in [
        (pid, true, SessionStatus::Closed, true),
        (pid + 1, true, SessionStatus::Closed, false),
        (pid, false, SessionStatus::Closed, false),
        (pid, true, SessionStatus::Active, false),
    ] {
        save("a", status, Utc::now());
        let now = Utc::now() + TimeDelta::seconds(6);
        let mut tracker = previously_mapped(&["a"], now);
        for seconds in [5, 0] {
            let mut positions = vec![position("b")];
            if !tiled {
                positions[0].layout = None;
            }
            tracker.observe(
                &mut positions,
                &[(client, "b".into())],
                now - TimeDelta::seconds(seconds),
            );
            let closed = positions.iter().any(|p| {
                p.session_id == "a" && p.window_closed_at_ms.is_some() && p.layout.is_none()
            });
            assert_eq!(closed, expected && seconds == 0);
        }
    }
}
