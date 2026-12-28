use super::*;

#[cfg(target_os = "linux")]
#[test]
fn laptop_sharing_requires_explicit_local_enablement() {
    on_cli_parser_stack(|| {
        let parse = |args: &[&str]| {
            Args::try_parse_from(
                ["jcode", "server", "laptop"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
            .ok()
            .and_then(|args| match args.command {
                Some(Command::Server {
                    action: ServerCommand::Laptop { action },
                }) => Some(action),
                _ => None,
            })
        };
        assert!(
            matches!(parse(&["enable"]), Some(LaptopCommand::Enable { name, workdir: None }) if name == "laptop")
        );
        assert!(
            matches!(parse(&["enable", "--name", "work", "--workdir", "./repo"]),
            Some(LaptopCommand::Enable { name, workdir: Some(dir) }) if name == "work" && dir == std::path::Path::new("./repo"))
        );
        assert!(matches!(parse(&["disable"]), Some(LaptopCommand::Disable)));
        assert!(matches!(parse(&["status"]), Some(LaptopCommand::Status)));
        assert!(matches!(parse(&["run"]), Some(LaptopCommand::Run)));
        for invalid in [
            &[][..],
            &["--name", "laptop"],
            &["enable", "--name", "Sandbox"],
            &["enable", "--session", "session_exec-test"],
            &["enable", "--all-chats"],
            &["enable", "--grant", "fake"],
            &["run", "--name", "other"],
            &["run", "--workdir", "."],
            &["run", "--connect", "localhost"],
            &["run", "--tenant", "other"],
        ] {
            assert!(parse(invalid).is_none(), "accepted {invalid:?}");
        }
        assert!(
            Args::try_parse_from(["jcode", "server", "share", "--session", "@owner-v1"]).is_err()
        );
    });
}

#[cfg(unix)]
#[test]
fn native_server_stdio_preserves_socket_override() {
    on_cli_parser_stack(check_native_stdio);
}

#[cfg(unix)]
fn check_native_stdio() {
    let args =
        Args::try_parse_from(["jcode", "--socket", "/run/native.sock", "server", "stdio"]).unwrap();
    assert_eq!(args.socket.as_deref(), Some("/run/native.sock"));
    assert!(matches!(
        args.command,
        Some(Command::Server {
            action: ServerCommand::Stdio
        })
    ));
}

#[test]
fn server_start_and_internal_keepalive_parse() {
    on_cli_parser_stack(check_server_start);
}

fn check_server_start() {
    let args = Args::try_parse_from(["jcode", "server", "start", "--json"])
        .expect("server start should parse");
    assert!(matches!(
        args.command,
        Some(Command::Server {
            action: ServerCommand::Start { json: true }
        })
    ));

    let keepalive = Args::try_parse_from(["jcode", "server", "keepalive"])
        .expect("internal server keepalive should parse");
    assert!(matches!(
        keepalive.command,
        Some(Command::Server {
            action: ServerCommand::Keepalive
        })
    ));
}

#[test]
fn server_promote_parses_default_and_explicit_version() {
    on_cli_parser_stack(check_server_promote);
}

fn check_server_promote() {
    let current = Args::try_parse_from(["jcode", "server", "promote", "--json"])
        .expect("server promote should default to current");
    assert!(matches!(
        current.command,
        Some(Command::Server {
            action: ServerCommand::Promote {
                version: None,
                json: true,
            }
        })
    ));

    let explicit = Args::try_parse_from(["jcode", "server", "promote", "abc1234-dirty-deadbeef"])
        .expect("server promote should accept an installed version label");
    assert!(matches!(
        explicit.command,
        Some(Command::Server {
            action: ServerCommand::Promote {
                version: Some(ref version),
                json: false,
            }
        }) if version == "abc1234-dirty-deadbeef"
    ));
}

#[test]
fn share_mobile_requires_an_explicit_unambiguous_scope() {
    // As with the other CLI parser tests, the full Clap tree needs a larger
    // stack in unoptimized test builds.
    on_cli_parser_stack(check_share_scope);
}

fn check_share_scope() {
    let parse = |args: &[&str]| {
        Args::try_parse_from(
            ["jcode", "server", "share"]
                .into_iter()
                .chain(args.iter().copied()),
        )
        .map(|args| args.command)
    };
    assert!(matches!(
        parse(&["--session", "session_exec-abc", "--name", "xps14", "--workdir", "."]),
        Ok(Some(Command::Server {
            action: ServerCommand::Share {
                session: Some(id), all_chats: false, name: Some(name), workdir: Some(dir),
            },
        })) if id == "session_exec-abc" && name == "xps14" && dir == std::path::Path::new(".")
    ));
    assert!(matches!(
        parse(&["--all-chats"]),
        Ok(Some(Command::Server {
            action: ServerCommand::Share {
                session: None,
                all_chats: true,
                name: None,
                workdir: None,
            },
        }))
    ));
    for invalid in [
        &[][..],
        &["--session", "session_exec-abc", "--all-chats"],
        &["--session", "*"],
        &["--session", "session_exec-"],
        &["--session", "tenant::mobile::session_exec-abc"],
        &["--all-chats", "--name", "Sandbox"],
        &["--all-chats", "--name", "device\nheader"],
        &["--all-chats", "--connect", "http://localhost"],
        &["--all-chats", "--grant", "not-accepted"],
    ] {
        assert!(parse(invalid).is_err(), "accepted {invalid:?}");
    }
}
