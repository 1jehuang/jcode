use super::*;

#[test]
fn cloud_lifecycle_commands_parse_their_contracts() {
    on_cli_parser_stack(check_cloud_lifecycle_commands_parse_their_contracts);
}

fn check_cloud_lifecycle_commands_parse_their_contracts() {
    for command in ["send", "status", "wait", "logs", "inspect", "run-detached"] {
        let mut argv = vec!["jcode", "cloud", command, "--session", "session_test"];
        if matches!(command, "send" | "run-detached") {
            argv.push("continue the task");
        }
        assert!(Args::try_parse_from(argv).is_ok(), "{command}");
        assert!(
            Args::try_parse_from(["jcode", "cloud", command]).is_err(),
            "{command} requires a session"
        );
    }
    let args = Args::try_parse_from([
        "jcode",
        "cloud",
        "wait",
        "--session",
        "s",
        "--timeout",
        "0",
        "--messages",
        "3",
        "--json",
    ])
    .unwrap();
    assert!(
        matches!(args.command, Some(Command::Cloud(CloudCommand::Wait { session, timeout: 0, messages: 3, json: true })) if session == "s")
    );
    let args = Args::try_parse_from([
        "jcode",
        "cloud",
        "fork",
        "--session",
        "parent",
        "--prompt",
        "child task",
        "--host",
        "my-box",
        "--json",
    ])
    .unwrap();
    assert!(
        matches!(args.command, Some(Command::Cloud(CloudCommand::Fork { session: Some(parent), prompt: Some(prompt), target, json: true })) if parent == "parent" && prompt == "child task" && target.host.as_deref() == Some("my-box"))
    );
    assert!(Args::try_parse_from(["jcode", "cloud", "fork"]).is_ok());
    assert!(Args::try_parse_from(["jcode", "cloud", "doctor", "--json"]).is_ok());
    let args =
        Args::try_parse_from(["jcode", "cloud", "problems", "--limit", "0", "--json"]).unwrap();
    assert!(matches!(
        args.command,
        Some(Command::Cloud(CloudCommand::Problems {
            limit: 0,
            json: true
        }))
    ));
}

#[test]
fn run_account_selectors_are_repeatable_without_stealing_login_account() {
    on_cli_parser_stack(check_run_account_selectors_are_repeatable_without_stealing_login_account);
}

fn check_run_account_selectors_are_repeatable_without_stealing_login_account() {
    let args = Args::try_parse_from([
        "jcode",
        "run",
        "--account",
        "claude-work",
        "--account",
        "openai-home",
        "--effort",
        "high",
        "hello",
    ])
    .unwrap();
    let Some(Command::Run {
        accounts,
        effort,
        message,
        ..
    }) = args.command
    else {
        panic!("expected run")
    };
    assert_eq!(accounts, ["claude-work", "openai-home"]);
    assert_eq!(message, "hello");
    assert_eq!(effort.as_deref(), Some("high"));
    let login =
        Args::try_parse_from(["jcode", "login", "claude", "--account", "new-label"]).unwrap();
    assert!(
        matches!(login.command, Some(Command::Login { account: Some(account), .. }) if account == "new-label")
    );
    let headed = Args::try_parse_from(["jcode", "--account", "work"]).unwrap();
    assert_eq!(headed.startup_accounts, ["work"]);
    assert!(headed.command.is_none());
}

pub(super) fn check_login_scriptable_flags_parse() {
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

pub(super) fn check_cloud_sessions_subcommands_parse() {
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
