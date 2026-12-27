use super::*;
use crate::cli::provider_init::ProviderChoice;

#[test]
fn terminal_launch_uses_the_same_options_as_full_dispatch() {
    for argv in [
        &["jcode"][..],
        &["jcode", "--serverless", "--resume", "--no-update"],
        &["jcode", "--no-serverless", "--model", "run", "-C", "cloud"],
        &[
            "jcode",
            "--socket",
            "x.sock",
            "--no-selfdev",
            "--fresh-spawn",
        ],
        &[
            "jcode",
            "-p",
            "claude",
            "--resume",
            "session_x",
            "--tools=read,bash",
        ],
        &[
            "jcode",
            "--mcp-tools",
            "auto",
            "--mcp-tools-token-threshold",
            "42",
        ],
    ] {
        let fast = Args::terminal_from(argv).expect("terminal launch");
        let full = Args::try_parse_from(argv).unwrap();
        assert!(fast.command.is_none());
        assert_eq!(format!("{fast:?}"), format!("{full:?}"), "{argv:?}");
    }
}

#[test]
fn terminal_parser_falls_back_for_subcommands_help_and_errors() {
    for argv in [
        &["jcode", "run", "hello"][..],
        &["jcode", "--serverless", "run", "hello"],
        &["jcode", "--no-update", "serve", "--temporary-server"],
        &["jcode", "--help"],
        &["jcode", "--version"],
        &["jcode", "--serverless", "--no-serverless"],
        &["jcode", "--model"],
        &["jcode", "--unknown-option"],
    ] {
        assert!(Args::terminal_from(argv).is_none(), "{argv:?}");
    }
}

pub(super) fn on_cli_parser_stack(check: fn()) {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(check)
        .unwrap()
        .join()
        .unwrap();
}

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

#[path = "tests/menubar.rs"]
mod menubar;

#[test]
fn jarvis_is_explicitly_opt_in_and_supports_resume() {
    on_cli_parser_stack(check_jarvis_is_explicitly_opt_in_and_supports_resume);
}

fn check_jarvis_is_explicitly_opt_in_and_supports_resume() {
    assert!(!Args::try_parse_from(["jcode"]).unwrap().jarvis);
    let args = Args::try_parse_from(["jcode", "--jarvis", "--resume", "voice-session"]).unwrap();
    assert!(args.jarvis);
    assert_eq!(args.resume.as_deref(), Some("voice-session"));
    assert!(!args.jarvis_session_only);
    let restored = Args::try_parse_from([
        "jcode",
        "self-dev",
        "--resume",
        "voice-session",
        "--jarvis",
        "--jarvis-session-only",
    ])
    .unwrap();
    assert!(restored.jarvis_session_only && restored.jarvis);
    assert!(Args::try_parse_from(["jcode", "--jarvis-session-only"]).is_err());
}

#[test]
fn continuous_jarvis_and_screen_feed_are_separate_opt_ins() {
    on_cli_parser_stack(check_continuous_jarvis_and_screen_feed_are_separate_opt_ins);
}

fn check_continuous_jarvis_and_screen_feed_are_separate_opt_ins() {
    let ordinary = Args::try_parse_from(["jcode"]).unwrap();
    assert!(!ordinary.jarvis_always_on && !ordinary.jarvis_screen);
    let voice = Args::try_parse_from(["jcode", "--jarvis-always-on"]).unwrap();
    assert!(voice.jarvis_always_on && !voice.jarvis_screen);
    let both = Args::try_parse_from(["jcode", "--jarvis-always-on", "--jarvis-screen"]).unwrap();
    assert!(both.jarvis_always_on && both.jarvis_screen);
}

#[test]
fn cloud_move_selection_defaults_to_swarm_and_independent_sessions_are_explicit() {
    let args = Args::try_parse_from(["jcode", "cloud", "move"]).unwrap();
    assert!(
        matches!(args.command, Some(Command::Cloud(CloudCommand::Move {
        include_sessions, session_only: false, ..
    })) if include_sessions.is_empty())
    );

    let args = Args::try_parse_from([
        "jcode",
        "cloud",
        "move",
        "--include-session",
        "first",
        "--include-session",
        "second",
        "--dry-run",
    ])
    .unwrap();
    assert!(
        matches!(args.command, Some(Command::Cloud(CloudCommand::Move {
        include_sessions, session_only: false, dry_run: true, ..
    })) if include_sessions == ["first", "second"])
    );

    let args = Args::try_parse_from(["jcode", "cloud", "move", "--session-only"]).unwrap();
    assert!(matches!(
        args.command,
        Some(Command::Cloud(CloudCommand::Move {
            session_only: true,
            ..
        }))
    ));
    assert!(
        Args::try_parse_from([
            "jcode",
            "cloud",
            "move",
            "--session-only",
            "--include-session",
            "other"
        ])
        .is_err()
    );
}

#[inline(never)]
fn parse_update_command(argv: &[&str]) -> Result<(Option<String>, bool, bool, bool), clap::Error> {
    let owned: Vec<String> = argv.iter().map(|s| (*s).to_string()).collect();
    std::thread::Builder::new()
        .name("parse-update-cli".to_string())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let args = Args::try_parse_from(owned)?;
            match args.command {
                Some(Command::Update {
                    channel,
                    prerelease,
                    stable,
                    set_channel_only,
                }) => Ok((channel, prerelease, stable, set_channel_only)),
                other => panic!("expected Command::Update, got {other:?}"),
            }
        })
        .expect("spawn parse-update-cli thread")
        .join()
        .expect("parse-update-cli thread panicked")
}

#[test]
fn update_channel_cli_is_explicit_and_limited_to_preview_and_stable() {
    for channel in ["preview", "prerelease", "stable"] {
        assert_eq!(
            parse_update_command(&["jcode", "update", "--channel", channel]).unwrap(),
            (Some(channel.to_string()), false, false, false)
        );
    }
    for flag in ["--prerelease", "--preview"] {
        assert_eq!(
            parse_update_command(&["jcode", "update", flag]).unwrap(),
            (None, true, false, false)
        );
    }
    assert_eq!(
        parse_update_command(&["jcode", "update", "--stable"]).unwrap(),
        (None, false, true, false)
    );
    assert_eq!(
        parse_update_command(&["jcode", "update"]).unwrap(),
        (None, false, false, false)
    );
    assert_eq!(
        parse_update_command(&[
            "jcode",
            "update",
            "--channel",
            "preview",
            "--set-channel-only",
        ])
        .unwrap(),
        (Some("preview".to_string()), false, false, true)
    );
    assert!(parse_update_command(&["jcode", "update", "--prerelease", "--stable"]).is_err());
    assert!(
        parse_update_command(&["jcode", "update", "--prerelease", "--channel", "stable"]).is_err()
    );
    for channel in ["main", "nightly", "unknown"] {
        assert!(parse_update_command(&["jcode", "update", "--channel", channel]).is_err());
    }
}

#[test]
fn credential_import_cli_requires_stdin_and_preserves_explicit_provider() {
    for provider in ["openai", "claude"] {
        let args = Args::try_parse_from([
            "jcode",
            "auth",
            "import",
            "--provider",
            provider,
            "--stdin",
            "--json",
        ])
        .unwrap();
        assert_eq!(args.provider.as_arg_value(), provider);
        assert!(matches!(
            args.command,
            Some(Command::Auth(AuthCommand::Import {
                stdin: true,
                json: true
            }))
        ));
    }
    for args in [
        vec!["jcode", "auth", "import", "--provider", "openai"],
        vec!["jcode", "auth", "import", "--stdin", "--token", "secret"],
        vec!["jcode", "auth", "import", "--stdin", "--overwrite"],
    ] {
        assert!(Args::try_parse_from(args).is_err());
    }
}

#[test]
fn native_ssh_attach_arguments_parse_and_do_not_steal_local_socket() {
    let args = Args::try_parse_from([
        "jcode",
        "--ssh",
        "dev",
        "--ssh-binary",
        "/opt/jcode",
        "--ssh-server-socket",
        "/run/native/jcode.sock",
        "--remote-working-dir",
        "/srv/project",
        "self-dev",
    ])
    .unwrap();
    assert_eq!(args.ssh.as_deref(), Some("dev"));
    assert_eq!(args.ssh_binary.as_deref(), Some("/opt/jcode"));
    assert_eq!(
        args.ssh_server_socket.as_deref(),
        Some("/run/native/jcode.sock")
    );
    assert_eq!(args.remote_working_dir.as_deref(), Some("/srv/project"));
    assert!(args.socket.is_none());
    for argv in [
        vec!["jcode", "--ssh", "dev", "--socket", "/local.sock"],
        vec!["jcode", "--ssh-binary", "/opt/jcode"],
        vec!["jcode", "--ssh-server-socket", "/remote.sock"],
    ] {
        assert!(Args::try_parse_from(argv).is_err());
    }
}

#[cfg(unix)]
#[test]
fn native_server_stdio_preserves_socket_override() {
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
fn telemetry_subcommands_parse() {
    let status = Args::try_parse_from(["jcode", "telemetry", "status", "--json"])
        .expect("telemetry status should parse");
    assert!(matches!(
        status.command,
        Some(Command::Telemetry(TelemetryCommand::Status { json: true }))
    ));

    let enable = Args::try_parse_from(["jcode", "telemetry", "enable"])
        .expect("telemetry enable should parse");
    assert!(matches!(
        enable.command,
        Some(Command::Telemetry(TelemetryCommand::Enable))
    ));

    let disable = Args::try_parse_from(["jcode", "telemetry", "disable"])
        .expect("telemetry disable should parse");
    assert!(matches!(
        disable.command,
        Some(Command::Telemetry(TelemetryCommand::Disable))
    ));
}

#[test]
fn test_provider_choice_aliases_parse() {
    let args = Args::try_parse_from(["jcode", "--provider", "z.ai", "run", "smoke"]).unwrap();
    assert_eq!(args.provider, ProviderChoice::Zai);

    let args =
        Args::try_parse_from(["jcode", "--provider", "kimi-for-coding", "run", "smoke"]).unwrap();
    assert_eq!(args.provider, ProviderChoice::Kimi);

    let args =
        Args::try_parse_from(["jcode", "--provider", "cerebrascode", "run", "smoke"]).unwrap();
    assert_eq!(args.provider, ProviderChoice::Cerebras);

    let args = Args::try_parse_from(["jcode", "--provider", "compat", "run", "smoke"]).unwrap();
    assert_eq!(args.provider, ProviderChoice::OpenaiCompatible);

    let args = Args::try_parse_from(["jcode", "--provider", "bailian", "run", "smoke"]).unwrap();
    assert_eq!(args.provider, ProviderChoice::AlibabaCodingPlan);

    let args = Args::try_parse_from(["jcode", "--provider", "together", "run", "smoke"]).unwrap();
    assert_eq!(args.provider, ProviderChoice::TogetherAi);

    let args = Args::try_parse_from(["jcode", "--provider", "grok", "run", "smoke"]).unwrap();
    assert_eq!(args.provider, ProviderChoice::Xai);

    let args = Args::try_parse_from(["jcode", "--provider", "grok-build"]).unwrap();
    assert_eq!(args.provider, ProviderChoice::GrokBuild);

    let args = Args::try_parse_from(["jcode", "--provider", "cgc", "run", "smoke"]).unwrap();
    assert_eq!(args.provider, ProviderChoice::Comtegra);
}

#[test]
fn serve_server_name_option_parses() {
    let args =
        Args::try_parse_from(["jcode", "serve", "--server-name", "mount-cloud/fabian"]).unwrap();
    match args.command {
        Some(Command::Serve { server_name, .. }) => {
            assert_eq!(server_name.as_deref(), Some("mount-cloud/fabian"));
        }
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn remote_working_dir_option_parses() {
    let args = Args::try_parse_from([
        "jcode",
        "--socket",
        "/tmp/jcode.sock",
        "--remote-working-dir",
        "/home/agent/project",
    ])
    .unwrap();

    assert_eq!(
        args.remote_working_dir.as_deref(),
        Some("/home/agent/project")
    );
}

#[test]
fn model_list_subcommand_parses() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(check_model_list_subcommand)
        .unwrap()
        .join()
        .unwrap();
}

fn check_model_list_subcommand() {
    let args = Args::try_parse_from(["jcode", "model", "list", "--json", "--verbose", "--efforts"])
        .unwrap();
    match args.command {
        Some(Command::Model(ModelCommand::List {
            json,
            verbose,
            efforts,
        })) => {
            assert!(efforts);
            assert!(json);
            assert!(verbose);
        }
        other => panic!("unexpected command: {:?}", other),
    }

    let args = Args::try_parse_from([
        "jcode",
        "cloud",
        "sessions",
        "dashboard",
        "--limit",
        "10",
        "--open",
        "--with-view",
        "--user-id",
        "jeremy",
    ])
    .unwrap();

    match args.command {
        Some(Command::Cloud(CloudCommand::Sessions {
            action:
                CloudSessionsCommand::Dashboard {
                    limit,
                    output,
                    open,
                    with_view,
                    jade,
                },
        })) => {
            assert_eq!(limit, 10);
            assert!(output.is_none());
            assert!(open);
            assert!(with_view);
            assert_eq!(jade.user_id, "jeremy");
        }
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn session_rename_subcommand_parses() {
    let args = Args::try_parse_from([
        "jcode",
        "session",
        "rename",
        "fox",
        "release planning",
        "--json",
    ])
    .unwrap();
    match args.command {
        Some(Command::Session(SessionCommand::Rename {
            session,
            name,
            clear,
            json,
        })) => {
            assert_eq!(session, "fox");
            assert_eq!(name.as_deref(), Some("release planning"));
            assert!(!clear);
            assert!(json);
        }
        other => panic!("unexpected command: {:?}", other),
    }

    let args = Args::try_parse_from(["jcode", "session", "rename", "fox", "--clear"]).unwrap();
    match args.command {
        Some(Command::Session(SessionCommand::Rename {
            session,
            name,
            clear,
            json,
        })) => {
            assert_eq!(session, "fox");
            assert!(name.is_none());
            assert!(clear);
            assert!(!json);
        }
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn cloud_sessions_subcommands_parse() {
    let args = Args::try_parse_from([
        "jcode",
        "cloud",
        "sessions",
        "configure",
        "--api-base",
        "https://jade.example",
        "--api-token-env",
        "JADE_TOKEN",
        "--api-token-id",
        "dev-admin",
        "--user-id",
        "jeremy",
        "--helper",
        "/tmp/jade_sessions.py",
    ])
    .unwrap();

    match args.command {
        Some(Command::Cloud(CloudCommand::Sessions {
            action:
                CloudSessionsCommand::Configure {
                    api_base,
                    api_token_env,
                    api_token_id,
                    user_id,
                    helper,
                    clear,
                    ..
                },
        })) => {
            assert_eq!(api_base.as_deref(), Some("https://jade.example"));
            assert_eq!(api_token_env.as_deref(), Some("JADE_TOKEN"));
            assert_eq!(api_token_id.as_deref(), Some("dev-admin"));
            assert_eq!(user_id.as_deref(), Some("jeremy"));
            assert_eq!(helper.as_deref(), Some("/tmp/jade_sessions.py"));
            assert!(!clear);
        }
        other => panic!("unexpected command: {:?}", other),
    }

    let args = Args::try_parse_from(["jcode", "cloud", "sessions", "status", "--json"]).unwrap();
    match args.command {
        Some(Command::Cloud(CloudCommand::Sessions {
            action: CloudSessionsCommand::Status { json },
        })) => assert!(json),
        other => panic!("unexpected command: {:?}", other),
    }

    let args = Args::try_parse_from([
        "jcode",
        "cloud",
        "sessions",
        "upload-latest",
        "--sessions-dir",
        "/tmp/sessions",
        "--user-id",
        "jeremy",
        "--profile",
        "test-profile",
        "--region",
        "us-east-1",
    ])
    .unwrap();

    match args.command {
        Some(Command::Cloud(CloudCommand::Sessions {
            action:
                CloudSessionsCommand::UploadLatest {
                    sessions_dir,
                    raw,
                    jade,
                },
        })) => {
            assert_eq!(sessions_dir, "/tmp/sessions");
            assert!(!raw);
            assert_eq!(jade.user_id, "jeremy");
            assert_eq!(jade.profile.as_deref(), Some("test-profile"));
            assert_eq!(jade.region.as_deref(), Some("us-east-1"));
        }
        other => panic!("unexpected command: {:?}", other),
    }

    let args = Args::try_parse_from([
        "jcode",
        "cloud",
        "sessions",
        "view",
        "session_123",
        "--format",
        "html",
        "--open",
    ])
    .unwrap();

    match args.command {
        Some(Command::Cloud(CloudCommand::Sessions {
            action:
                CloudSessionsCommand::View {
                    session_id,
                    format,
                    open,
                    ..
                },
        })) => {
            assert_eq!(session_id, "session_123");
            assert!(matches!(format, CloudSessionViewFormat::Html));
            assert!(open);
        }
        other => panic!("unexpected command: {:?}", other),
    }

    let args = Args::try_parse_from([
        "jcode",
        "cloud",
        "sessions",
        "sync",
        "--all",
        "--max",
        "5",
        "--dry-run",
        "--json",
        "--user-id",
        "jeremy",
    ])
    .unwrap();

    match args.command {
        Some(Command::Cloud(CloudCommand::Sessions {
            action:
                CloudSessionsCommand::Sync {
                    sessions_dir,
                    since_days,
                    all,
                    max,
                    min_interval_mins,
                    raw,
                    dry_run,
                    force,
                    json,
                    jade,
                },
        })) => {
            assert!(sessions_dir.is_none());
            assert!(since_days.is_none());
            assert!(all);
            assert_eq!(max, 5);
            assert!(min_interval_mins.is_none());
            assert!(!raw);
            assert!(dry_run);
            assert!(!force);
            assert!(json);
            assert_eq!(jade.user_id, "jeremy");
        }
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn cloud_return_preserves_local_auth_only_when_explicit() {
    for explicit in [false, true] {
        let mut argv = vec![
            "jcode",
            "cloud",
            "return",
            "--session",
            "old-cloud-session",
            "--refs-only",
        ];
        if explicit {
            argv.push("--keep-local-auth");
        }
        let args = Args::try_parse_from(argv).unwrap();
        match args.command {
            Some(Command::Cloud(CloudCommand::Return {
                session,
                refs_only,
                keep_local_auth,
                ..
            })) => {
                assert_eq!(session.as_deref(), Some("old-cloud-session"));
                assert!(refs_only);
                assert_eq!(keep_local_auth, explicit);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }
}

#[test]
fn login_no_browser_flag_parses() {
    let args = Args::try_parse_from(["jcode", "login", "--no-browser"]).unwrap();
    match args.command {
        Some(Command::Login {
            provider,
            account,
            no_browser,
            print_auth_url,
            callback_url,
            auth_code,
            json,
            complete,
            google,
            api_base,
            api_key,
            api_key_env,
            no_validate,
            flow_id,
            cancel,
            device_code,
            region,
        }) => {
            assert!(region.is_none());
            assert!(provider.is_none());
            assert!(account.is_none());
            assert!(no_browser);
            assert!(!device_code);
            assert!(!print_auth_url);
            assert!(callback_url.is_none());
            assert!(auth_code.is_none());
            assert!(!json);
            assert!(!complete);
            assert!(google.google_access_tier.is_none());
            assert!(google.google_services.is_none());
            assert!(!google.setup);
            assert!(google.google_client_json.is_none());
            assert!(api_base.is_none());
            assert!(api_key.is_none());
            assert!(api_key_env.is_none());
            assert!(!no_validate);
            assert!(flow_id.is_none());
            assert!(!cancel);
        }
        other => panic!("unexpected command: {:?}", other),
    }

    let args = Args::try_parse_from(["jcode", "login", "--headless"]).unwrap();
    match args.command {
        Some(Command::Login { no_browser, .. }) => assert!(no_browser),
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn login_accepts_provider_positional() {
    let args = Args::try_parse_from(["jcode", "login", "google"]).unwrap();
    match args.command {
        Some(Command::Login { provider, .. }) => {
            assert_eq!(provider, Some(ProviderChoice::Google));
        }
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn login_scoped_flow_flags_parse_and_reject_unsafe_ids() {
    for action in ["--print-auth-url", "--complete", "--cancel"] {
        let args = Args::try_parse_from([
            "jcode",
            "login",
            "--provider",
            "openai",
            "--flow-id",
            "aB_09-safe",
            action,
            "--json",
        ])
        .unwrap();
        assert!(
            matches!(args.command, Some(Command::Login { flow_id: Some(id), .. }) if id == "aB_09-safe")
        );
    }
    for id in [
        "", ".", "..", "../other", "a/b", "a\\b", "a b", "a\n", "é", "a.json", "%2f", "x;touch",
    ] {
        assert!(
            Args::try_parse_from(["jcode", "login", "--flow-id", id, "--print-auth-url"]).is_err(),
            "accepted {id:?}"
        );
    }
    assert!(Args::try_parse_from(["jcode", "login", "--flow-id", &"a".repeat(65)]).is_err());
    assert!(Args::try_parse_from(["jcode", "login", "--flow-id", &"a".repeat(64)]).is_ok());
    assert!(Args::try_parse_from(["jcode", "login", "openai", "--cancel"]).is_err());
    for action in ["--print-auth-url", "--complete"] {
        assert!(
            Args::try_parse_from([
                "jcode",
                "login",
                "openai",
                "--flow-id",
                "safe",
                "--cancel",
                action
            ])
            .is_err()
        );
    }
    for input in ["--callback-url", "--auth-code"] {
        assert!(
            Args::try_parse_from([
                "jcode",
                "login",
                "openai",
                "--flow-id",
                "safe",
                "--cancel",
                input,
                "-"
            ])
            .is_err()
        );
        assert!(
            Args::try_parse_from(["jcode", "login", "openai", "--flow-id", "safe", input, "-"])
                .is_ok()
        );
    }
}

#[test]
fn login_openai_compatible_scriptable_flags_parse() {
    let args = Args::try_parse_from([
        "jcode",
        "--provider",
        "openai-compatible",
        "--model",
        "deepseek-v4-flash",
        "login",
        "--api-base",
        "https://api.deepseek.com",
        "--api-key-env",
        "DEEPSEEK_API_KEY",
    ])
    .unwrap();
    assert_eq!(args.provider, ProviderChoice::OpenaiCompatible);
    assert_eq!(args.model.as_deref(), Some("deepseek-v4-flash"));
    match args.command {
        Some(Command::Login {
            api_base,
            api_key_env,
            ..
        }) => {
            assert_eq!(api_base.as_deref(), Some("https://api.deepseek.com"));
            assert_eq!(api_key_env.as_deref(), Some("DEEPSEEK_API_KEY"));
        }
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn login_openai_compatible_accepts_global_provider_and_model_after_subcommand() {
    let args = Args::try_parse_from([
        "jcode",
        "login",
        "--provider",
        "openai-compatible",
        "--api-base",
        "https://api.deepseek.com",
        "--model",
        "deepseek-v4-flash",
    ])
    .unwrap();

    assert_eq!(args.provider, ProviderChoice::OpenaiCompatible);
    assert_eq!(args.model.as_deref(), Some("deepseek-v4-flash"));
    match args.command {
        Some(Command::Login { api_base, .. }) => {
            assert_eq!(api_base.as_deref(), Some("https://api.deepseek.com"));
        }
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn login_scriptable_flags_parse() {
    let args = Args::try_parse_from(["jcode", "login", "--print-auth-url", "--json"]).unwrap();
    match args.command {
        Some(Command::Login {
            print_auth_url,
            json,
            callback_url,
            auth_code,
            complete,
            google,
            ..
        }) => {
            assert!(print_auth_url);
            assert!(json);
            assert!(callback_url.is_none());
            assert!(auth_code.is_none());
            assert!(!complete);
            assert!(google.google_access_tier.is_none());
        }
        other => panic!("unexpected command: {:?}", other),
    }

    let args = Args::try_parse_from([
        "jcode",
        "login",
        "--callback-url",
        "http://localhost:1455/auth/callback?code=x&state=y",
    ])
    .unwrap();
    match args.command {
        Some(Command::Login { callback_url, .. }) => {
            assert_eq!(
                callback_url.as_deref(),
                Some("http://localhost:1455/auth/callback?code=x&state=y")
            );
        }
        other => panic!("unexpected command: {:?}", other),
    }

    let args = Args::try_parse_from(["jcode", "login", "--auth-code", "abc123"]).unwrap();
    match args.command {
        Some(Command::Login { auth_code, .. }) => {
            assert_eq!(auth_code.as_deref(), Some("abc123"));
        }
        other => panic!("unexpected command: {:?}", other),
    }

    let args = Args::try_parse_from([
        "jcode",
        "login",
        "--complete",
        "--google-access-tier",
        "readonly",
    ])
    .unwrap();
    match args.command {
        Some(Command::Login {
            complete, google, ..
        }) => {
            assert!(complete);
            assert_eq!(
                google.google_access_tier,
                Some(GoogleAccessTierArg::Readonly)
            );
        }
        other => panic!("unexpected command: {:?}", other),
    }

    let args = Args::try_parse_from([
        "jcode",
        "login",
        "--provider",
        "google",
        "--google-services",
        "gmail,calendar",
        "--setup",
        "--google-client-json",
        "auto",
    ])
    .unwrap();
    match args.command {
        Some(Command::Login { google, .. }) => {
            assert_eq!(google.google_services.as_deref(), Some("gmail,calendar"));
            assert!(google.setup);
            assert_eq!(google.google_client_json.as_deref(), Some("auto"));
        }
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn account_subcommands_parse() {
    let login =
        Args::try_parse_from(["jcode", "account", "login", "--no-browser"]).expect("account login");
    assert!(matches!(
        login.command,
        Some(Command::Account {
            action: AccountCommand::Login { no_browser: true }
        })
    ));

    let status =
        Args::try_parse_from(["jcode", "account", "status", "--json"]).expect("account status");
    assert!(matches!(
        status.command,
        Some(Command::Account {
            action: AccountCommand::Status { json: true }
        })
    ));

    let manage = Args::try_parse_from(["jcode", "account", "manage"]).expect("account manage");
    assert!(matches!(
        manage.command,
        Some(Command::Account {
            action: AccountCommand::Manage
        })
    ));

    let logout = Args::try_parse_from(["jcode", "account", "logout"]).expect("account logout");
    assert!(matches!(
        logout.command,
        Some(Command::Account {
            action: AccountCommand::Logout
        })
    ));
}

#[test]
fn quiet_global_flag_parses() {
    let args = Args::try_parse_from(["jcode", "--quiet", "model", "list"]).unwrap();
    assert!(args.quiet);
}

#[test]
fn acp_subcommand_parses() {
    let args = Args::try_parse_from(["jcode", "acp"]).unwrap();
    match args.command {
        Some(Command::Acp) => {}
        other => panic!("unexpected command: {:?}", other),
    }
}

#[path = "run_tests.rs"]
mod run_tests;

#[test]
fn version_subcommand_parses() {
    let args = Args::try_parse_from(["jcode", "version", "--json"]).unwrap();
    match args.command {
        Some(Command::Version { json }) => assert!(json),
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn usage_subcommand_parses() {
    let args = Args::try_parse_from(["jcode", "usage", "--json"]).unwrap();
    match args.command {
        Some(Command::Usage { json }) => assert!(json),
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn auth_status_subcommand_parses() {
    let args = Args::try_parse_from(["jcode", "auth", "status", "--json"]).unwrap();
    match args.command {
        Some(Command::Auth(AuthCommand::Status { json })) => assert!(json),
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn auth_doctor_subcommand_parses() {
    let args = Args::try_parse_from(["jcode", "auth", "doctor", "openai", "--validate", "--json"])
        .unwrap();
    match args.command {
        Some(Command::Auth(AuthCommand::Doctor {
            provider,
            validate,
            json,
        })) => {
            assert_eq!(provider.as_deref(), Some("openai"));
            assert!(validate);
            assert!(json);
        }
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn provider_list_subcommand_parses() {
    let args = Args::try_parse_from(["jcode", "provider", "list", "--json"]).unwrap();
    match args.command {
        Some(Command::Provider(ProviderCommand::List { json })) => assert!(json),
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn provider_current_subcommand_parses() {
    let args = Args::try_parse_from(["jcode", "provider", "current", "--json"]).unwrap();
    match args.command {
        Some(Command::Provider(ProviderCommand::Current { json })) => assert!(json),
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn provider_add_subcommand_parses_agent_friendly_flags() {
    on_cli_parser_stack(check_provider_add_subcommand_parses_agent_friendly_flags);
}

fn check_provider_add_subcommand_parses_agent_friendly_flags() {
    let args = Args::try_parse_from([
        "jcode",
        "provider",
        "add",
        "my-api",
        "--base-url",
        "https://llm.example.com/v1",
        "--model",
        "model-a",
        "--context-window",
        "128000",
        "--api-key-stdin",
        "--auth",
        "bearer",
        "--set-default",
        "--json",
    ])
    .unwrap();

    match args.command {
        Some(Command::Provider(ProviderCommand::Add {
            name,
            base_url,
            model,
            context_window,
            api_key_stdin,
            auth,
            set_default,
            json,
            ..
        })) => {
            assert_eq!(name, "my-api");
            assert_eq!(base_url, "https://llm.example.com/v1");
            assert_eq!(model, "model-a");
            assert_eq!(context_window, Some(128000));
            assert!(api_key_stdin);
            assert_eq!(auth, Some(ProviderAuthArg::Bearer));
            assert!(set_default);
            assert!(json);
        }
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn restart_save_subcommand_parses() {
    let args = Args::try_parse_from(["jcode", "restart", "save"]).unwrap();
    match args.command {
        Some(Command::Restart {
            action: RestartCommand::Save {
                auto_restore: false,
            },
        }) => {}
        other => panic!("unexpected command: {:?}", other),
    }
}

#[test]
fn restart_save_auto_restore_flag_parses() {
    let args = Args::try_parse_from(["jcode", "restart", "save", "--auto-restore"]).unwrap();
    match args.command {
        Some(Command::Restart {
            action: RestartCommand::Save { auto_restore: true },
        }) => {}
        other => panic!("unexpected command: {:?}", other),
    }
}

/// Contract test for the onboarding agent-repair brief (see
/// `jcode-tui::tui::app::onboarding_repair::build_repair_brief`). The brief
/// tells a coding agent to run these exact commands to diagnose and fix a
/// failed login. If any flag here stops parsing, the brief would hand the agent
/// a broken command, so this guards the agent-facing CLI contract.
#[test]
fn onboarding_repair_brief_commands_are_valid_cli() {
    // Diagnose.
    Args::try_parse_from(["jcode", "auth-test", "--provider", "openai", "--json"])
        .expect("auth-test --provider --json must parse");
    Args::try_parse_from(["jcode", "auth-test", "--all-configured", "--json"])
        .expect("auth-test --all-configured --json must parse");
    Args::try_parse_from(["jcode", "auth", "doctor"]).expect("auth doctor must parse");

    // Fix: OAuth and API-key logins.
    Args::try_parse_from(["jcode", "login", "--provider", "openai"])
        .expect("login --provider must parse");
    Args::try_parse_from(["jcode", "login", "--provider", "openai", "--api-key", "k"])
        .expect("login --provider --api-key must parse");

    // Fix: custom OpenAI-compatible endpoint via provider add + key on stdin.
    Args::try_parse_from([
        "jcode",
        "provider",
        "add",
        "my-endpoint",
        "--base-url",
        "https://api.example.com/v1",
        "--model",
        "some-model",
        "--api-key-stdin",
    ])
    .expect("provider add --base-url --model --api-key-stdin must parse");
}

/// The bridge has two sockets and the global `--socket` already owns one of
/// them. When the subcommand flag was also `--socket`, clap bound the global
/// and the bridge listened on, and dialled, the same path: it came up looking
/// healthy and every SDK client got ECONNREFUSED. Keep the names distinct.
#[cfg(unix)]
#[path = "api_socket_tests.rs"]
mod api_socket_tests;

#[path = "tests_additional_tests.rs"]
mod additional_cloud_lifecycle_commands_parse_their_contracts;
