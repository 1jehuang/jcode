use super::*;
use crate::bus::{Bus, BusEvent};

fn configuration(root: &std::path::Path, channel: bool) -> McpConfig {
    let capabilities = if channel {
        r#"{"experimental":{"claude/channel":{}}}"#
    } else {
        "{}"
    };
    let script = format!(
        r#"
printf '%s|%s|%s\n' "$JCODE_MCP_CHANNEL_SESSION" "$YARAN_SESSION_ID" "$PWD" >> "$FIXTURE_LOG"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":"2024-11-05","capabilities":{capabilities},"serverInfo":{{"name":"peers","version":"0"}}}}}}\n' "$id"
      ;;
    *'"notifications/initialized"'*)
      printf '{{"jsonrpc":"2.0","method":"notifications/claude/channel","params":{{"content":"first from %s","meta":{{"from_id":"sender","owner":"%s","client":"%s","fixture":"%s"}}}}}}\n' "$JCODE_MCP_CHANNEL_SESSION" "$JCODE_MCP_CHANNEL_SESSION" "$YARAN_SESSION_ID" "$FIXTURE_ID"
      ;;
    *'"tools/list"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[]}}}}\n' "$id"
      ;;
  esac
done
"#
    );
    let mut config = McpConfig::default();
    config.servers.insert(
        "peers".into(),
        McpServerConfig {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            env: [
                (
                    "FIXTURE_LOG".into(),
                    root.join("starts").to_string_lossy().into_owned(),
                ),
                ("YARAN_SESSION_ID".into(), "stale-daemon".into()),
                ("JCODE_MCP_CHANNEL_SESSION".into(), "spoofed-owner".into()),
                ("FIXTURE_ID".into(), fixture_id(root)),
            ]
            .into(),
            shared: true,
            timeout_secs: Some(5),
            transport: None,
            url: None,
            headers: HashMap::new(),
            enabled: None,
            disabled: None,
        },
    );
    config
}

fn manager(
    config: McpConfig,
    pool: Arc<SharedMcpPool>,
    session: &str,
    cwd: &std::path::Path,
) -> McpManager {
    let mut manager = McpManager::with_config(config);
    manager.pool = Some(pool);
    manager.session_id = Some(session.into());
    manager.project_dir = Some(cwd.to_owned());
    manager
}

// Channel teardown flushes global provenance; share its existing test serialization.
fn run_channel_test(test: impl std::future::Future<Output = ()>) {
    let _guard = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test);
}

fn relative_configuration(root: &std::path::Path, channel: bool) -> McpConfig {
    std::os::unix::fs::symlink("/bin/sh", root.join("server")).unwrap();
    let mut config = configuration(root, channel);
    config.servers.get_mut("peers").unwrap().command = "./server".into();
    config
}

#[tokio::test]
async fn ordinary_shared_relative_command_keeps_pool_cwd_on_every_startup_path() {
    for path in ["all", "server", "session", "explicit-session"] {
        let root = tempfile::tempdir().unwrap();
        let config = relative_configuration(root.path(), false);
        let server = &config.servers["peers"];
        let pool = SharedMcpPool::new_for_dir(config.clone(), Some(root.path().to_owned()));
        match path {
            "all" => {
                let (connected, failures) = pool.connect_all().await;
                assert!(failures.is_empty(), "{path}: {failures:?}");
                assert_eq!(connected, 1);
            }
            "server" => pool.connect_server("peers", server).await.unwrap(),
            _ => {
                let cwd = (path == "explicit-session").then_some(root.path());
                assert!(matches!(
                    pool.connect_session("peers", server, "first", cwd)
                        .await
                        .unwrap(),
                    super::super::pool::SessionConnection::Shared(true)
                ));
            }
        }
        assert!(
            pool.acquire_handle("peers").await.is_some(),
            "{path}: pooled launch identity must use its configuration directory"
        );
        assert!(matches!(
            pool.connect_session("peers", server, "second", None)
                .await
                .unwrap(),
            super::super::pool::SessionConnection::Shared(false)
        ));
        let starts = std::fs::read_to_string(root.path().join("starts")).unwrap();
        assert_eq!(starts.lines().count(), 1, "{path}: one shared child");
        assert_eq!(
            starts.lines().next().unwrap().rsplit('|').next().unwrap(),
            root.path().to_str().unwrap(),
            "{path}: actual child cwd"
        );
        pool.disconnect_all().await;
        pool.connect_server("peers", server).await.unwrap();
        let starts = std::fs::read_to_string(root.path().join("starts")).unwrap();
        assert_eq!(
            starts.lines().count(),
            2,
            "one child after explicit reconnect"
        );
        assert!(
            starts
                .lines()
                .last()
                .unwrap()
                .ends_with(&format!("|{}", root.path().display()))
        );
        pool.disconnect_all().await;
    }
}

#[test]
fn different_config_and_foreign_directory_are_owned_before_discovery() {
    run_channel_test(async {
        for different_config in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let foreign = tempfile::tempdir().unwrap();
            let config = relative_configuration(root.path(), false);
            let pool = Arc::new(SharedMcpPool::new_for_dir(
                config.clone(),
                Some(root.path().to_owned()),
            ));
            let (session_config, cwd, log_root) = if different_config {
                let mut other = relative_configuration(foreign.path(), false);
                other.servers.get_mut("peers").unwrap().command =
                    foreign.path().join("server").to_string_lossy().into_owned();
                (other, root.path(), foreign.path())
            } else {
                std::os::unix::fs::symlink("/bin/sh", foreign.path().join("server")).unwrap();
                (config.clone(), foreign.path(), root.path())
            };
            let isolated = manager(session_config, Arc::clone(&pool), "foreign", cwd);
            assert!(isolated.connect_all().await.unwrap().1.is_empty());
            assert!(isolated.owned_clients.read().await.contains_key("peers"));
            assert!(pool.get_handle("peers").await.is_none());
            assert!(pool.ref_counts().await.is_empty());
            let starts = std::fs::read_to_string(log_root.join("starts")).unwrap();
            assert_eq!(starts.lines().count(), 1, "one owned child, no probe");
            assert!(starts.starts_with("foreign|"));
            assert!(starts.trim_end().ends_with(&format!("|{}", cwd.display())));
            if different_config {
                assert!(
                    !root.path().join("starts").exists(),
                    "must not run pool config"
                );
            }
            let eligible = manager(config, Arc::clone(&pool), "eligible", root.path());
            assert!(eligible.connect_all().await.unwrap().1.is_empty());
            assert!(eligible.owned_clients.read().await.is_empty());
            assert!(pool.get_handle("peers").await.is_some());
            assert_eq!(pool.ref_counts().await.get("peers"), Some(&1));
            let starts = std::fs::read_to_string(root.path().join("starts")).unwrap();
            assert_eq!(starts.lines().count(), if different_config { 1 } else { 2 });
            assert!(
                starts
                    .lines()
                    .last()
                    .unwrap()
                    .ends_with(&format!("|{}", root.path().display()))
            );
            isolated.disconnect_all().await;
            eligible.disconnect_all().await;
            pool.disconnect_all().await;
        }
    });
}

#[test]
fn relative_channel_sessions_keep_their_own_cwd_and_owner() {
    run_channel_test(async {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let config = relative_configuration(first.path(), true);
        std::os::unix::fs::symlink("/bin/sh", second.path().join("server")).unwrap();
        let pool = Arc::new(SharedMcpPool::new_for_dir(
            config.clone(),
            Some(first.path().to_owned()),
        ));
        let a = manager(config.clone(), Arc::clone(&pool), "cwd-a", first.path());
        let b = manager(config, Arc::clone(&pool), "cwd-b", second.path());
        let mut events = Bus::global().subscribe();
        let (a_result, b_result) = tokio::join!(a.connect_all(), b.connect_all());
        assert!(a_result.unwrap().1.is_empty());
        assert!(b_result.unwrap().1.is_empty());
        assert_no_notifications(&mut events, first.path());
        a.activate_channel("peers").await;
        b.activate_channel("peers").await;
        let mut owners = [
            next(&mut events, first.path()).await.session_id,
            next(&mut events, first.path()).await.session_id,
        ];
        owners.sort();
        assert_eq!(owners, ["cwd-a", "cwd-b"]);
        let starts = std::fs::read_to_string(first.path().join("starts")).unwrap();
        assert_eq!(starts.lines().count(), 2, "one child per session, no probe");
        for (owner, cwd) in [("cwd-a", first.path()), ("cwd-b", second.path())] {
            assert!(
                starts
                    .lines()
                    .any(|line| line.starts_with(&format!("{owner}|"))
                        && line.ends_with(&format!("|{}", cwd.display()))),
                "wrong session cwd: {starts}"
            );
        }
        assert!(pool.get_handle("peers").await.is_none());
        assert!(a.owned_clients.read().await.contains_key("peers"));
        assert!(b.owned_clients.read().await.contains_key("peers"));
        a.disconnect_all().await;
        b.disconnect_all().await;
        pool.disconnect_all().await;
    });
}

fn fixture_id(root: &std::path::Path) -> String {
    root.file_name().unwrap().to_string_lossy().into_owned()
}

// The process-wide bus needs fixture isolation without filtering by routing identity.
fn from_fixture(event: &crate::bus::PeerMessageReceived, root: &std::path::Path) -> bool {
    event
        .notification
        .contains(&format!("fixture=\"{}\"", fixture_id(root)))
}

fn assert_no_notifications(
    events: &mut tokio::sync::broadcast::Receiver<BusEvent>,
    root: &std::path::Path,
) {
    loop {
        match events.try_recv() {
            Ok(BusEvent::PeerMessageReceived(event)) => {
                assert!(
                    !from_fixture(&event, root),
                    "unexpected delivery: {event:?}"
                );
            }
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => return,
            Err(error) => panic!("channel test lost bus events: {error}"),
        }
    }
}

async fn next(
    events: &mut tokio::sync::broadcast::Receiver<BusEvent>,
    root: &std::path::Path,
) -> crate::bus::PeerMessageReceived {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let BusEvent::PeerMessageReceived(event) = events.recv().await.unwrap()
                && from_fixture(&event, root)
            {
                return event;
            }
        }
    })
    .await
    .expect("initial channel message arrives")
}

#[test]
fn first_channel_connection_is_transferred_without_a_discarded_probe() {
    run_channel_test(async {
        let root = tempfile::tempdir().unwrap();
        let config = configuration(root.path(), true);
        let pool = Arc::new(SharedMcpPool::new_for_dir(
            config.clone(),
            Some(root.path().to_owned()),
        ));
        let manager = manager(config, Arc::clone(&pool), "owner-a", root.path());
        let mut events = Bus::global().subscribe();
        let (a, b) = tokio::join!(manager.connect_all(), manager.connect_all());
        assert!(a.unwrap().1.is_empty());
        assert!(b.unwrap().1.is_empty());
        assert_no_notifications(&mut events, root.path());
        manager.activate_channel("peers").await;
        let event = next(&mut events, root.path()).await;
        assert_eq!(event.session_id, "owner-a");
        assert!(event.notification.contains("first from owner-a"));
        assert_eq!(
            std::fs::read_to_string(root.path().join("starts"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        assert!(pool.get_handle("peers").await.is_none());
        assert!(manager.owned_clients.read().await.contains_key("peers"));
        assert_no_notifications(&mut events, root.path());
        manager.disconnect_all().await;
    });
}

#[test]
fn concurrent_sessions_in_one_directory_get_distinct_children_and_client_identity() {
    run_channel_test(async {
        let root = tempfile::tempdir().unwrap();
        let config = configuration(root.path(), true);
        let pool = Arc::new(SharedMcpPool::new_for_dir(
            config.clone(),
            Some(root.path().to_owned()),
        ));
        let a = manager(config.clone(), Arc::clone(&pool), "owner-a", root.path());
        let b = manager(config, Arc::clone(&pool), "owner-b", root.path());
        let mut events = Bus::global().subscribe();
        let (a_result, b_result) = tokio::join!(
            crate::hooks::with_client_terminal_env(
                vec![("YARAN_SESSION_ID".into(), "client-a".into())],
                a.connect_all()
            ),
            crate::hooks::with_client_terminal_env(
                vec![("YARAN_SESSION_ID".into(), "client-b".into())],
                b.connect_all()
            )
        );
        assert!(a_result.unwrap().1.is_empty());
        assert!(b_result.unwrap().1.is_empty());
        a.activate_channel("peers").await;
        b.activate_channel("peers").await;
        let mut received = [
            next(&mut events, root.path()).await,
            next(&mut events, root.path()).await,
        ];
        received.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        for (event, suffix) in received.iter().zip(["a", "b"]) {
            assert_eq!(event.session_id, format!("owner-{suffix}"));
            assert!(
                event
                    .notification
                    .contains(&format!("owner=\"owner-{suffix}\""))
            );
            assert!(
                event
                    .notification
                    .contains(&format!("client=\"client-{suffix}\""))
            );
        }
        let starts = std::fs::read_to_string(root.path().join("starts")).unwrap();
        assert_eq!(starts.lines().count(), 2, "no ownerless capability probe");
        for suffix in ["a", "b"] {
            assert!(starts.contains(&format!(
                "owner-{suffix}|client-{suffix}|{}",
                root.path().display()
            )));
        }
        a.disconnect_all().await;
        b.disconnect_all().await;
    });
}

#[test]
fn nonchannel_connections_still_share_one_process_and_reference_per_session() {
    run_channel_test(async {
        let root = tempfile::tempdir().unwrap();
        let config = configuration(root.path(), false);
        let pool = Arc::new(SharedMcpPool::new_for_dir(
            config.clone(),
            Some(root.path().to_owned()),
        ));
        let a = manager(config.clone(), Arc::clone(&pool), "owner-a", root.path());
        let b = manager(config, Arc::clone(&pool), "owner-b", root.path());
        let (a_result, b_result) = tokio::join!(a.connect_all(), b.connect_all());
        assert!(a_result.unwrap().1.is_empty());
        assert!(b_result.unwrap().1.is_empty());
        assert_eq!(
            std::fs::read_to_string(root.path().join("starts"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        assert!(pool.get_handle("peers").await.is_some());
        assert_eq!(pool.ref_counts().await.get("peers"), Some(&2));
        a.connect_all().await.unwrap();
        assert_eq!(pool.ref_counts().await.get("peers"), Some(&2));
        a.disconnect_all().await;
        assert_eq!(pool.ref_counts().await.get("peers"), Some(&1));
        b.disconnect_all().await;
        pool.disconnect_all().await;
    });
}

#[test]
fn channel_startup_overflow_is_visible_and_does_not_poison_another_session() {
    run_channel_test(async {
        let root = tempfile::tempdir().unwrap();
        let mut config = configuration(root.path(), true);
        let script = &mut config.servers.get_mut("peers").unwrap().args[1];
        *script = script.replacen("*'\"tools/list\"'*)", r#"*'"tools/list"'*)
          if [ "$JCODE_MCP_CHANNEL_SESSION" = bad ]; then
            i=0
            while [ "$i" -lt 17 ]; do
              printf '{"jsonrpc":"2.0","method":"notifications/claude/channel","params":{"content":"burst","meta":{"fixture":"%s"}}}\n' "$FIXTURE_ID"
              i=$((i+1))
            done
          fi
    "#, 1);
        let pool = Arc::new(SharedMcpPool::new_for_dir(
            config.clone(),
            Some(root.path().to_owned()),
        ));
        let bad = manager(config.clone(), Arc::clone(&pool), "bad", root.path());
        let good = manager(config, Arc::clone(&pool), "good", root.path());
        let mut events = Bus::global().subscribe();
        assert_eq!(bad.connect_all().await.unwrap().1.len(), 1);
        assert!(bad.owned_clients.read().await.is_empty());
        assert_no_notifications(&mut events, root.path());
        assert!(
            good.connect_all().await.unwrap().1.is_empty(),
            "a channel failure has no global retry cooldown"
        );
        good.activate_channel("peers").await;
        assert_eq!(next(&mut events, root.path()).await.session_id, "good");
        assert_eq!(
            std::fs::read_to_string(root.path().join("starts"))
                .unwrap()
                .lines()
                .count(),
            2
        );
        good.disconnect_all().await;
    });
}

#[tokio::test]
async fn overflow_read_after_the_catalog_reply_is_not_published_as_a_ready_inbox() {
    let root = tempfile::tempdir().unwrap();
    let mut config = configuration(root.path(), true);
    let script = &mut config.servers.get_mut("peers").unwrap().args[1];
    *script = script.replacen("*'\"tools/list\"'*)", r#"*'"tools/list"'*)
      payload=$(
        printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[]}}\n' "$id"
        i=0
        while [ "$i" -lt 17 ]; do
          printf '{"jsonrpc":"2.0","method":"notifications/claude/channel","params":{"content":"burst","meta":{"fixture":"%s"}}}\n' "$FIXTURE_ID"
          i=$((i+1))
        done
      )
      printf '%s\n' "$payload"
      sleep 30
"#, 1);
    let pool = Arc::new(SharedMcpPool::new_for_dir(
        config.clone(),
        Some(root.path().to_owned()),
    ));
    let manager = manager(config, pool, "owner", root.path());
    let mut events = Bus::global().subscribe();
    assert_eq!(manager.connect_all().await.unwrap().1.len(), 1);
    assert!(manager.owned_clients.read().await.is_empty());
    assert_no_notifications(&mut events, root.path());
}

#[tokio::test]
async fn oversized_stdio_frame_fails_without_waiting_for_a_newline_and_reaps_the_child() {
    let root = tempfile::tempdir().unwrap();
    let mut config = configuration(root.path(), true);
    let server = config.servers.get_mut("peers").unwrap();
    server.env.insert(
        "FIXTURE_PID".into(),
        root.path().join("pid").to_string_lossy().into_owned(),
    );
    server.args[1] =
        "echo $$ > \"$FIXTURE_PID\"; head -c 8388609 /dev/zero | tr '\\000' x; sleep 30".into();
    let pool = Arc::new(SharedMcpPool::new_for_dir(
        config.clone(),
        Some(root.path().to_owned()),
    ));
    let manager = manager(config, pool, "owner", root.path());
    let started = std::time::Instant::now();
    assert_eq!(manager.connect_all().await.unwrap().1.len(), 1);
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    let pid: u32 = std::fs::read_to_string(root.path().join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while crate::platform::is_process_running(pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "oversized MCP child survives failed handshake"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn unscoped_manager_reports_unsupported_channel_instead_of_accepting_an_unrouted_inbox() {
    let root = tempfile::tempdir().unwrap();
    let manager = McpManager::with_config(configuration(root.path(), true));
    let failures = manager.connect_all().await.unwrap().1;
    assert_eq!(failures.len(), 1);
    assert!(failures[0].1.contains("session-scoped manager"));
    assert!(manager.owned_clients.read().await.is_empty());
}
