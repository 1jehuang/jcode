use super::*;

#[test]
fn api_bridge_socket_flags_do_not_collide() {
    on_cli_parser_stack(check_api_bridge_socket_flags_do_not_collide);
}

fn check_api_bridge_socket_flags_do_not_collide() {
    let args = Args::try_parse_from([
        "jcode",
        "--socket",
        "/tmp/daemon.sock",
        "api-bridge",
        "--api-socket",
        "/tmp/api.sock",
    ])
    .expect("api-bridge should accept both socket flags");
    assert_eq!(args.socket.as_deref(), Some("/tmp/daemon.sock"));
    assert!(matches!(
        args.command,
        Some(Command::ApiBridge { api_socket: Some(ref path), stdio: false, cleanup_on_eof: false, require_serverless_context: false }) if path == "/tmp/api.sock"
    ));

    // The bare form must resolve both paths from the environment.
    let bare = Args::try_parse_from(["jcode", "api-bridge"]).expect("bare api-bridge should parse");
    assert!(matches!(
        bare.command,
        Some(Command::ApiBridge {
            api_socket: None,
            stdio: false,
            cleanup_on_eof: false,
            require_serverless_context: false
        })
    ));

    // `--socket` after the subcommand must not be silently accepted as the
    // API socket, which is the exact confusion this test exists to prevent.
    let ambiguous = Args::try_parse_from(["jcode", "api-bridge", "--socket", "/tmp/x.sock"]).ok();
    assert!(
        matches!(
            ambiguous.map(|args| (args.socket, args.command)),
            None | Some((
                Some(_),
                Some(Command::ApiBridge {
                    api_socket: None,
                    stdio: false,
                    cleanup_on_eof: false,
                    require_serverless_context: false
                })
            ))
        ),
        "`--socket` after api-bridge must bind the daemon socket, never the API socket"
    );
}

#[cfg(unix)]
#[test]
fn api_stdio_accepts_alias_and_daemon_socket_but_not_api_socket() {
    std::thread::Builder::new()
        .name("parse-api-stdio-cli".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(api_stdio_parser_assertions)
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(unix)]
#[inline(never)]
fn api_stdio_parser_assertions() {
    for command in ["api", "api-bridge"] {
        let args = Args::try_parse_from([
            "jcode",
            "--no-update",
            "--socket",
            "/isolated/daemon.sock",
            command,
            "--stdio",
        ])
        .expect("stdio bridge must accept the API alias and daemon override");
        assert_eq!(args.socket.as_deref(), Some("/isolated/daemon.sock"));
        assert!(args.no_update);
        assert!(matches!(
            args.command,
            Some(Command::ApiBridge {
                api_socket: None,
                stdio: true,
                cleanup_on_eof: false,
                require_serverless_context: false
            })
        ));
        assert!(
            Args::try_parse_from([
                "jcode",
                command,
                "--stdio",
                "--api-socket",
                "/isolated/api.sock",
            ])
            .is_err(),
            "stdio must not silently ignore an API socket override"
        );
    }
}
