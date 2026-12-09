use super::*;

async fn child_environment(
    interactive: bool,
    explicit: bool,
    credential: Option<&str>,
) -> Vec<String> {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("environment");
    let script = r#"
printf '%s\n' "$DISPLAY" "$WAYLAND_DISPLAY" "$TERM" "$TMUX" "$YARAN_SESSION_ID" "$JCODE_CLIENT_YARAN_SESSION_ID" "$JCODE_MCP_FIXTURE_API_KEY" > "$FIXTURE_LOG"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[]}}\n' "$id" ;;
  esac
done
"#;
    let mut env = HashMap::from([
        ("FIXTURE_LOG".into(), log.to_string_lossy().into_owned()),
        ("YARAN_SESSION_ID".into(), "stale-config".into()),
        ("JCODE_CLIENT_YARAN_SESSION_ID".into(), "stale-alias".into()),
    ]);
    if let Some(credential) = credential {
        env.insert("JCODE_MCP_FIXTURE_API_KEY".into(), credential.into());
    }
    if explicit {
        env.extend(
            [
                ("DISPLAY", "explicit-display"),
                ("TERM", "explicit-term"),
                ("TMUX", "explicit-tmux"),
            ]
            .map(|(key, value)| (key.into(), value.into())),
        );
    }
    let config = McpServerConfig {
        command: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        env,
        timeout_secs: Some(5),
        ..serde_json::from_str("{\"command\":\"unused\"}").unwrap()
    };
    let connect =
        McpClient::connect_for_session("env".into(), &config, Some(root.path()), Some("owner"));
    let client = crate::hooks::with_client_terminal_env(
        vec![
            ("DISPLAY".into(), "client-display".into()),
            ("WAYLAND_DISPLAY".into(), "client-wayland".into()),
            ("TERM".into(), "client-term".into()),
            ("YARAN_SESSION_ID".into(), "client-b".into()),
        ],
        async {
            if interactive {
                interactive_connect(connect).await
            } else {
                connect.await
            }
        },
    )
    .await
    .unwrap();
    let values = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    drop(client);
    values
}

#[test]
fn explicit_nonidentity_environment_survives_client_snapshot() {
    let _env_lock = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for interactive in [true, false] {
                let env = child_environment(interactive, true, None).await;
                assert_eq!(
                    env,
                    [
                        "explicit-display",
                        if interactive { "client-wayland" } else { "" },
                        "explicit-term",
                        "explicit-tmux",
                        "client-b",
                        "client-b",
                        ""
                    ]
                );
            }
        });
}

#[test]
fn background_connection_suppresses_client_display_after_snapshot() {
    let _env_lock = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let env = child_environment(false, false, None).await;
            assert_eq!(&env[..2], ["", ""]);
            assert_eq!(&env[4..6], ["client-b", "client-b"]);
            let interactive = child_environment(true, false, None).await;
            assert_eq!(&interactive[..2], ["client-display", "client-wayland"]);
        });
}

#[test]
fn actual_child_receives_credentials_only_by_explicit_config() {
    let _env_lock = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let _credential =
                jcode_env::EnvVarGuard::set("JCODE_MCP_FIXTURE_API_KEY", "fixture-inherited");
            let inherited = child_environment(false, false, None).await;
            assert_eq!(inherited[6], "");
            let explicit = child_environment(false, false, Some("fixture-explicit")).await;
            assert_eq!(explicit[6], "fixture-explicit");
        });
}
