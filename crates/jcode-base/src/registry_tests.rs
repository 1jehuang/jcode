use super::*;
use crate::storage::lock_test_env;
#[cfg(unix)]
use crate::transport::Listener;
use std::ffi::OsString;

fn test_server_info(name: &str) -> ServerInfo {
    ServerInfo {
        id: format!("server_{}_123", name),
        name: name.to_string(),
        icon: "🔥".to_string(),
        socket: PathBuf::from(format!("/tmp/{}.sock", name)),
        debug_socket: PathBuf::from(format!("/tmp/{}-debug.sock", name)),
        git_hash: "abc1234".to_string(),
        version: "v0.1.123".to_string(),
        pid: std::process::id(),
        started_at: "2025-01-01T00:00:00Z".to_string(),
        sessions: Vec::new(),
    }
}

#[test]
fn test_server_info_display_name() {
    let info = test_server_info("blazing");
    assert_eq!(info.display_name(), "🔥 blazing");
}

#[test]
fn test_registry_find_by_name() {
    let mut registry = ServerRegistry::default();
    let info = test_server_info("blazing");
    registry.register(info);

    assert!(registry.find_by_name("blazing").is_some());
    assert!(registry.find_by_name("frozen").is_none());
}

#[test]
fn registry_keys_never_clobber_another_daemons_id() {
    let mut registry = ServerRegistry::default();
    let first = test_server_info("shared");
    let mut second = first.clone();
    second.id = "another-id".into();
    second.socket = PathBuf::from("/test/second.sock");
    let mut third = test_server_info(&first.id);
    third.socket = PathBuf::from("/test/third.sock");
    for info in [first.clone(), second.clone(), third.clone()] {
        registry.register(info);
    }
    assert_eq!(registry.servers.len(), 3);
    for info in [&first, &second, &third] {
        assert_eq!(registry.find_by_name(&info.id).unwrap().socket, info.socket);
    }
    assert!(registry.find_by_name("shared").is_none());
    registry.add_session("shared", "ambiguous");
    assert!(
        registry
            .servers
            .values()
            .all(|info| info.sessions.is_empty())
    );
    registry.add_session(&second.id, "worker");
    assert_eq!(
        registry.find_by_name(&second.id).unwrap().sessions,
        ["worker"]
    );
    registry.remove_session(&second.id, "worker");
    registry.unregister(&first.id);
    assert_eq!(registry.find_by_name("shared").unwrap().id, second.id);
    assert_eq!(registry.servers.len(), 2);
}

#[test]
fn registry_registration_preserves_ids_for_both_name_collision_orders() {
    let mut first = test_server_info("id-b");
    first.id = "id-a".into();
    first.socket = PathBuf::from("/test/first.sock");
    let mut second = test_server_info("other");
    second.id = "id-b".into();
    second.socket = PathBuf::from("/test/second.sock");
    for entries in [
        [first.clone(), second.clone()],
        [second.clone(), first.clone()],
    ] {
        let mut registry = ServerRegistry::default();
        for entry in entries {
            registry.register(entry);
        }
        assert_eq!(
            registry.servers.len(),
            2,
            "friendly keys must not consume incoming IDs"
        );
        assert_eq!(
            registry.find_by_name(&first.id).unwrap().socket,
            first.socket
        );
        assert_eq!(
            registry.find_by_name(&second.id).unwrap().socket,
            second.socket
        );
        assert_eq!(registry.find_by_name("other").unwrap().id, second.id);
    }
}

#[tokio::test]
async fn concurrent_registry_publishers_and_stale_cleanup_preserve_each_other() {
    let _guard = lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    let mut primary = test_server_info("shared");
    primary.socket = home.path().join("primary.sock");
    primary.sessions = vec!["primary-session".into()];
    let mut secondary = primary.clone();
    secondary.id = "server_secondary".into();
    secondary.socket = home.path().join("secondary.sock");
    secondary.sessions = vec!["secondary-session".into()];
    let mut legacy = ServerRegistry::default();
    legacy.servers.insert(primary.name.clone(), primary.clone());
    legacy.save().await.unwrap();
    let mut stale_snapshot = ServerRegistry::load().await.unwrap();
    let (a, b) = tokio::join!(
        register_server(primary.clone()),
        register_server(secondary.clone())
    );
    a.unwrap();
    b.unwrap();
    stale_snapshot.cleanup_stale().await.unwrap();
    let live = list_servers().await.unwrap();
    assert_eq!(live.len(), 2);
    for info in [&primary, &secondary] {
        assert_eq!(
            find_server_by_socket_sync(&info.socket).unwrap().sessions,
            info.sessions
        );
    }
    let registry = ServerRegistry::load().await.unwrap();
    assert!(!registry.servers.contains_key("shared"));
    assert!(registry.find_by_name("shared").is_none());
    primary.git_hash = "reloaded".into();
    register_server(primary.clone()).await.unwrap();
    assert_eq!(list_servers().await.unwrap().len(), 2);
    unregister_server(&primary.id).await.unwrap();
    let survivor = list_servers().await.unwrap();
    assert_eq!(survivor.len(), 1);
    assert_eq!(survivor[0].id, secondary.id);
    assert!(
        ServerRegistry::load()
            .await
            .unwrap()
            .servers
            .contains_key("shared")
    );
    // A shutdown from a retired ID cannot remove the surviving namesake.
    unregister_server(&primary.id).await.unwrap();
    assert_eq!(list_servers().await.unwrap().len(), 1);
}

#[test]
fn find_server_by_socket_sync_returns_matching_server() {
    let _guard = lock_test_env();
    let temp_home = tempfile::tempdir().expect("temp home");
    let prev_home: Option<OsString> = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp_home.path());

    let socket = PathBuf::from("/tmp/blazing.sock");
    let mut registry = ServerRegistry::default();
    let mut info = test_server_info("blazing");
    info.socket = socket.clone();
    registry.register(info.clone());
    std::fs::create_dir_all(temp_home.path()).expect("create temp home");
    std::fs::write(
        registry_path().expect("registry path"),
        serde_json::to_string(&registry).expect("serialize registry"),
    )
    .expect("write registry");

    let found = find_server_by_socket_sync(&socket).expect("find server by socket");
    assert_eq!(found.name, info.name);
    assert_eq!(found.icon, info.icon);

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cleanup_stale_preserves_live_socket_paths() {
    let _guard = lock_test_env();
    let temp_home = tempfile::tempdir().expect("temp home");
    let prev_home: Option<OsString> = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp_home.path());

    let temp_runtime = tempfile::tempdir().expect("temp runtime");
    let socket = temp_runtime.path().join("jcode.sock");
    let debug_socket = temp_runtime.path().join("jcode-debug.sock");
    let _listener = Listener::bind(&socket).expect("bind live socket");
    let _debug_listener = Listener::bind(&debug_socket).expect("bind live debug socket");
    let dead_pid = {
        let mut child = jcode_env::command("sh")
            .args(["-c", "exit 0"])
            .spawn()
            .expect("spawn short-lived child");
        let pid = child.id();
        let _ = child.wait().expect("wait for short-lived child");
        pid
    };

    let mut registry = ServerRegistry::default();
    registry.register(ServerInfo {
        id: "server_old_1".to_string(),
        name: "old".to_string(),
        icon: "🪦".to_string(),
        socket: socket.clone(),
        debug_socket: debug_socket.clone(),
        git_hash: "deadbeef".to_string(),
        version: "v0.0.0".to_string(),
        pid: dead_pid,
        started_at: "2026-01-01T00:00:00Z".to_string(),
        sessions: Vec::new(),
    });

    registry.save().await.expect("save stale registry");
    let removed = registry.cleanup_stale().await.expect("cleanup stale");
    assert_eq!(removed, vec!["old".to_string()]);
    assert!(
        socket.exists(),
        "cleanup_stale must not unlink a live server socket path"
    );
    assert!(
        debug_socket.exists(),
        "cleanup_stale must not unlink a live debug socket path"
    );

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}
