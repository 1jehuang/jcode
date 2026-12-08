// Purpose: check the real stdio child environment at the sanitized spawn boundary.
use super::{McpClient, interactive_connect};
use crate::mcp::protocol::McpServerConfig;
use std::collections::HashMap;

async fn child_environment(
    interactive: bool,
    explicit: bool,
    credential: Option<&str>,
) -> Vec<String> {
    let _environment: Vec<_> = [
        ("DISPLAY", "fixture-display"),
        ("WAYLAND_DISPLAY", "fixture-wayland"),
        ("TERM", "fixture-term"),
        ("TMUX", "fixture-tmux"),
        ("PATH", "/usr/bin:/bin"),
        ("YARAN_SESSION_ID", "fixture-current"),
        ("JCODE_CLIENT_YARAN_SESSION_ID", "fixture-current"),
        ("BROWSER", "fixture-browser"),
    ]
    .into_iter()
    .map(|(key, value)| jcode_env::EnvVarGuard::set(key, value))
    .collect();
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("environment");
    let script = r#"
printf '%s\n' "$DISPLAY" "$WAYLAND_DISPLAY" "$TERM" "$TMUX" "$PATH" "$YARAN_SESSION_ID" "$JCODE_CLIENT_YARAN_SESSION_ID" "$BROWSER" "$JCODE_MCP_FIXTURE_API_KEY" > "$FIXTURE_LOG"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[]}}\n' "$id" ;;
  esac
done
"#;
    let mut env = HashMap::from([("FIXTURE_LOG".into(), log.to_string_lossy().into_owned())]);
    if let Some(value) = credential {
        env.insert("JCODE_MCP_FIXTURE_API_KEY".into(), value.into());
    }
    if explicit {
        env.extend(
            [
                ("DISPLAY", "explicit-display"),
                ("TERM", "explicit-term"),
                ("TMUX", "explicit-tmux"),
                ("BROWSER", "explicit-browser"),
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
    let connect = McpClient::connect_in_dir("env".into(), &config, Some(root.path()));
    let client = if interactive {
        interactive_connect(connect).await
    } else {
        connect.await
    }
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
fn actual_child_receives_credentials_only_by_explicit_config() {
    let _env_guard = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let _credential =
                jcode_env::EnvVarGuard::set("JCODE_MCP_FIXTURE_API_KEY", "fixture-inherited");
            let inherited = child_environment(false, false, None).await;
            assert_eq!(inherited[8], "");
            let explicit = child_environment(false, false, Some("fixture-explicit")).await;
            assert_eq!(explicit[8], "fixture-explicit");
            assert_eq!(
                &inherited[4..7],
                ["/usr/bin:/bin", "fixture-current", "fixture-current"]
            );
            assert_eq!(&explicit[4..7], &inherited[4..7]);
        });
}

#[test]
fn actual_child_keeps_explicit_terminal_environment() {
    let _env_guard = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for interactive in [true, false] {
                assert_eq!(
                    child_environment(interactive, true, None).await,
                    [
                        "explicit-display",
                        if interactive { "fixture-wayland" } else { "" },
                        "explicit-term",
                        "explicit-tmux",
                        "/usr/bin:/bin",
                        "fixture-current",
                        "fixture-current",
                        "explicit-browser",
                        ""
                    ]
                );
            }
        });
}

#[test]
fn actual_child_background_environment_keeps_path_and_identity() {
    let _env_guard = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for interactive in [true, false] {
                assert_eq!(
                    child_environment(interactive, false, None).await,
                    [
                        if interactive { "fixture-display" } else { "" },
                        if interactive { "fixture-wayland" } else { "" },
                        "fixture-term",
                        "fixture-tmux",
                        "/usr/bin:/bin",
                        "fixture-current",
                        "fixture-current",
                        if interactive {
                            "fixture-browser"
                        } else {
                            "true"
                        },
                        ""
                    ]
                );
            }
        });
}
