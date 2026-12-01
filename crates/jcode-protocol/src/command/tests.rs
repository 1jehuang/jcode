//! Purpose: kernel grammar/catalog/recovery conformance and legacy compatibility fixtures.
//! Invariants: Tests exercise conformance without executing application commands.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/command/tests.rs
//! ├── crates/jcode-protocol/src/command/catalog.rs
//! ├── crates/jcode-protocol/src/command/contracts.rs
//! ├── crates/jcode-protocol/src/command/event.rs
//! ├── crates/jcode-protocol/src/command/fixtures/legacy.json
//! ├── crates/jcode-protocol/src/command/legacy.rs
//! ├── crates/jcode-protocol/src/command/parse.rs
//! ├── crates/jcode-protocol/src/command/validate.rs
//! ├── external: serde_json [test]
//! └── external: std [test]
use super::*;

fn descriptor(id: &str, name: &str) -> CommandDescriptor {
    CommandDescriptor {
        schema_version: 1,
        id: CommandId(id.into()),
        owner: "test".into(),
        handler: id.into(),
        canonical: name.into(),
        aliases: vec![],
        arguments: vec![],
        visibility: Visibility::Public,
        effect: EffectClass::ReadOnly,
        targets: vec![TargetKind::Client],
        setting_scopes: vec![],
        busy: BusyPolicy::Immediate,
        cancellation: CancellationModel::None,
        required_capabilities: vec![],
        help_key: id.into(),
        error_schema: "command.error.v1".into(),
        compatibility: CompatibilityDisposition::Harmonized,
    }
}
#[test]
fn legacy_compatibility_fixture_matrix() {
    let fixtures: Vec<(String, Vec<usize>)> =
        serde_json::from_str(include_str!("fixtures/legacy.json")).unwrap();
    for (input, expected) in fixtures {
        let actual: Vec<_> = legacy::find_known_commands(&input, &["/help", "/plan", "/review"])
            .into_iter()
            .map(|m| m.start)
            .collect();
        assert_eq!(actual, expected, "{input:?}");
    }
    assert_eq!(
        legacy::active_token_before_cursor("é /hel", 7),
        Some((3, 7))
    );
    assert_eq!(legacy::active_token_before_cursor("é /hel", 1), None);
    assert_eq!(
        legacy::active_token_before_cursor("/help", usize::MAX),
        Some((0, 5))
    );
}
#[test]
fn harmonized_leading_escape_paths_and_longest_name() {
    let catalog = CommandCatalog::new([
        descriptor("jcode.help", "/help"),
        descriptor("skill.long", "/help me"),
    ])
    .unwrap();
    for text in [
        " /help",
        "prefix /help",
        "\\/help",
        "`/help`",
        "'/help'",
        "/help/file",
        "/tmp/file.png",
        "//help",
    ] {
        assert_eq!(
            parse_command(text, &catalog, ParsePolicy::Harmonized),
            ParseResult::Prompt,
            "{text}"
        );
    }
    let ParseResult::Command(parsed) = parse_command("/help me", &catalog, ParsePolicy::Harmonized)
    else {
        panic!()
    };
    assert_eq!(parsed.command_id.0, "skill.long");
    assert_eq!(
        parse_command("/unknown", &catalog, ParsePolicy::Harmonized),
        ParseResult::Rejected(ErrorCode::UnknownCommand)
    );
    assert!(matches!(
        parse_command(" /help", &catalog, ParsePolicy::LegacyLeading),
        ParseResult::Command(_)
    ));
}
#[test]
fn typed_quoted_arguments_and_rejection() {
    let mut d = descriptor("jcode.open", "/open");
    d.arguments = vec![
        ArgumentSpec {
            name: "path".into(),
            kind: ArgumentKind::Path,
            required: true,
            repeated: false,
        },
        ArgumentSpec {
            name: "count".into(),
            kind: ArgumentKind::Integer,
            required: false,
            repeated: false,
        },
    ];
    let catalog = CommandCatalog::new([d]).unwrap();
    let ParseResult::Command(parsed) =
        parse_command("/open 'a b' 12", &catalog, ParsePolicy::Harmonized)
    else {
        panic!()
    };
    assert_eq!(
        parsed.arguments["path"],
        vec![ArgumentValue::Path("a b".into())]
    );
    assert_eq!(parsed.arguments["count"], vec![ArgumentValue::Integer(12)]);
    for text in [
        r#"/open "C:\Users\Name\file.txt""#,
        r"/open C:\Users\Name\file.txt",
    ] {
        let ParseResult::Command(parsed) = parse_command(text, &catalog, ParsePolicy::Harmonized)
        else {
            panic!()
        };
        assert_eq!(
            parsed.arguments["path"],
            vec![ArgumentValue::Path(r"C:\Users\Name\file.txt".into())]
        );
    }
    for text in [
        "/open",
        "/open 'unterminated",
        "/open a nope",
        "/open a 1 extra",
    ] {
        assert_eq!(
            parse_command(text, &catalog, ParsePolicy::Harmonized),
            ParseResult::Rejected(ErrorCode::InvalidArguments)
        );
    }
}
#[test]
fn catalog_rejects_collisions_versions_and_invalid_grammar() {
    let mut a = descriptor("jcode.a", "/a");
    let mut b = descriptor("jcode.b", "/b");
    b.aliases.push("/a".into());
    assert!(matches!(
        CommandCatalog::new([a.clone(), b]),
        Err(CatalogError::Collision(_))
    ));
    assert!(matches!(
        CommandCatalog::new([a.clone(), a.clone()]),
        Err(CatalogError::DuplicateId(_))
    ));
    a.schema_version = 99;
    assert!(matches!(
        CommandCatalog::new([a]),
        Err(CatalogError::UnsupportedVersion(_))
    ));
    let mut a = descriptor("jcode.a", "/a");
    a.arguments = vec![
        ArgumentSpec {
            name: "a".into(),
            kind: ArgumentKind::String,
            required: false,
            repeated: false,
        },
        ArgumentSpec {
            name: "b".into(),
            kind: ArgumentKind::String,
            required: true,
            repeated: false,
        },
    ];
    assert!(matches!(
        CommandCatalog::new([a]),
        Err(CatalogError::InvalidGrammar(_))
    ));
}
#[test]
fn deterministic_public_projection_hides_internal_names() {
    let a = descriptor("jcode.a", "/a");
    let mut b = descriptor("jcode.b", "/secret");
    b.visibility = Visibility::Hidden;
    let mut c = descriptor("jcode.c", "/c");
    c.required_capabilities.push("future.capability".into());
    let first = CommandCatalog::new([a.clone(), b.clone(), c.clone()]).unwrap();
    let second = CommandCatalog::new([c, b, a]).unwrap();
    let json = first.export_public_json(&[]).unwrap();
    assert_eq!(json, second.export_public_json(&[]).unwrap());
    assert!(!json.contains("secret"));
    assert!(!first.public_help(&[])[1].1.callable);
    assert!(
        first.public_help(&["future.capability".into()])[1]
            .1
            .callable
    );
}
#[test]
fn authoritative_admission_rejects_client_claims_and_stale_targets() {
    let mut d = descriptor("jcode.read", "/read");
    d.required_capabilities = vec!["read".into()];
    let target = CommandTarget::Client {
        client_id: "client".into(),
    };
    let mut invocation = CommandInvocation {
        schema_version: 1,
        invocation_id: InvocationId("request".into()),
        command_id: d.id.clone(),
        command_version: 1,
        arguments: Default::default(),
        target: target.clone(),
        expected_revision: Some("rev1".into()),
        caller_identity: "caller".into(),
        capabilities: vec!["read".into()],
        request_scope: "scope".into(),
        idempotency: None,
    };
    let mut context = InvocationContext {
        target: &target,
        caller_identity: "caller",
        capabilities: &[],
        current_revision: Some("rev1"),
        busy: false,
        allow_internal: false,
    };
    assert_eq!(
        validate_invocation(&invocation, &d, &context),
        Err(ErrorCode::UnsupportedCapability)
    );
    let caps = vec!["read".into()];
    context.capabilities = &caps;
    assert_eq!(validate_invocation(&invocation, &d, &context), Ok(()));
    context.current_revision = Some("rev2");
    assert_eq!(
        validate_invocation(&invocation, &d, &context),
        Err(ErrorCode::Conflict)
    );
    invocation.target = CommandTarget::Host {
        authority: AuthorityId("remote".into()),
    };
    assert_eq!(
        validate_invocation(&invocation, &d, &context),
        Err(ErrorCode::InvalidTarget)
    );
}

#[test]
fn typed_admission_requires_harmonized_handler_disposition() {
    let mut d = descriptor("jcode.migration", "/migration");
    let target = CommandTarget::Client {
        client_id: "client".into(),
    };
    let invocation = CommandInvocation {
        schema_version: COMMAND_SCHEMA_VERSION,
        invocation_id: InvocationId("request".into()),
        command_id: d.id.clone(),
        command_version: COMMAND_SCHEMA_VERSION,
        arguments: Default::default(),
        target: target.clone(),
        expected_revision: None,
        caller_identity: "caller".into(),
        capabilities: vec![],
        request_scope: "scope".into(),
        idempotency: None,
    };
    let context = InvocationContext {
        target: &target,
        caller_identity: "caller",
        capabilities: &[],
        current_revision: None,
        busy: false,
        allow_internal: false,
    };
    for disposition in [
        CompatibilityDisposition::LegacyOnly,
        CompatibilityDisposition::MigrationPending,
        CompatibilityDisposition::Removed,
    ] {
        d.compatibility = disposition;
        assert!(!availability(&d, &[], false).callable);
        assert_eq!(
            validate_invocation(&invocation, &d, &context),
            Err(ErrorCode::UnsupportedCapability)
        );
    }
    d.compatibility = CompatibilityDisposition::Harmonized;
    assert_eq!(validate_invocation(&invocation, &d, &context), Ok(()));
}
#[test]
fn operation_replay_gap_and_terminal_uniqueness() {
    let mut cursor = OperationCursor::new(OperationId("op".into()), 0, false);
    let mut event = OperationEvent {
        schema_version: 1,
        operation_id: OperationId("op".into()),
        cursor: 1,
        body: OperationEventBody::Terminal {
            outcome: CommandOutcome::CancelledBeforeEffect {
                display_key: "cancelled".into(),
            },
        },
    };
    event.cursor = 2;
    assert_eq!(cursor.accept(&event), Err(EventError::Gap { expected: 1 }));
    event.cursor = 1;
    assert_eq!(cursor.accept(&event), Ok(true));
    assert_eq!(cursor.accept(&event), Ok(false));
    event.cursor = 2;
    assert_eq!(cursor.accept(&event), Err(EventError::AfterTerminal));
    let encoded = serde_json::to_string(&event).unwrap();
    assert_eq!(
        serde_json::from_str::<OperationEvent>(&encoded).unwrap(),
        event
    );
}

#[test]
fn cursor_at_maximum_rejects_further_events_without_overflow() {
    let mut cursor = OperationCursor::new(OperationId("op".into()), u64::MAX, false);
    let event = OperationEvent {
        schema_version: COMMAND_SCHEMA_VERSION,
        operation_id: OperationId("op".into()),
        cursor: u64::MAX,
        body: OperationEventBody::Progress {
            completed: 1,
            total: None,
            message_key: "done".into(),
        },
    };
    assert_eq!(cursor.accept(&event), Ok(false));
    let mut next = event;
    next.cursor = 0;
    assert_eq!(cursor.accept(&next), Ok(false));
}

fn recovery_snapshot() -> OperationSnapshot {
    OperationSnapshot {
        handle: OperationHandle {
            schema_version: COMMAND_SCHEMA_VERSION,
            authority: AuthorityId("host-a".into()),
            operation_id: OperationId("op".into()),
            cursor: 7,
            cancellation: CancellationState::Cooperative,
            lookup_key: "private-lookup".into(),
        },
        latest: Some(OperationEvent {
            schema_version: COMMAND_SCHEMA_VERSION,
            operation_id: OperationId("op".into()),
            cursor: 7,
            body: OperationEventBody::Progress {
                completed: 2,
                total: Some(3),
                message_key: "working".into(),
            },
        }),
        terminal: None,
    }
}

#[test]
fn gap_recovery_binds_authority_operation_and_exact_snapshot_cursor() {
    let mut snapshot = recovery_snapshot();
    let mut original = OperationCursor::new(OperationId("op".into()), 1, false);
    assert_eq!(
        original.accept(snapshot.latest.as_ref().unwrap()),
        Err(EventError::Gap { expected: 2 })
    );
    assert_eq!(
        OperationCursor::from_snapshot(
            &AuthorityId("host-b".into()),
            &snapshot.handle.operation_id,
            &snapshot
        )
        .unwrap_err(),
        EventError::WrongAuthority
    );
    assert_eq!(
        OperationCursor::from_snapshot(
            &snapshot.handle.authority,
            &OperationId("other".into()),
            &snapshot
        )
        .unwrap_err(),
        EventError::WrongOperation
    );
    let mut recovered = OperationCursor::from_snapshot(
        &snapshot.handle.authority,
        &snapshot.handle.operation_id,
        &snapshot,
    )
    .unwrap();
    assert_eq!(
        recovered.accept(snapshot.latest.as_ref().unwrap()),
        Ok(false)
    );
    snapshot.latest.as_mut().unwrap().cursor = 8;
    assert_eq!(
        validate_operation_snapshot(&snapshot),
        Err(EventError::InvalidSnapshot)
    );
    assert_eq!(
        recovered.accept(snapshot.latest.as_ref().unwrap()),
        Ok(true)
    );
}

#[test]
fn recovery_rejects_missing_mismatched_and_nonterminal_receipts() {
    let mut snapshot = recovery_snapshot();
    snapshot.latest = None;
    assert_eq!(
        validate_operation_snapshot(&snapshot),
        Err(EventError::InvalidSnapshot)
    );
    snapshot.handle.cursor = 0;
    assert_eq!(validate_operation_snapshot(&snapshot), Ok(()));
    snapshot = recovery_snapshot();
    snapshot.latest.as_mut().unwrap().schema_version = 99;
    assert_eq!(
        validate_operation_snapshot(&snapshot),
        Err(EventError::UnsupportedVersion)
    );
    snapshot.latest.as_mut().unwrap().schema_version = COMMAND_SCHEMA_VERSION;
    snapshot.latest.as_mut().unwrap().operation_id = OperationId("other".into());
    assert_eq!(
        validate_operation_snapshot(&snapshot),
        Err(EventError::InvalidSnapshot)
    );
    snapshot = recovery_snapshot();
    let outcome = CommandOutcome::CancelledBeforeEffect {
        display_key: "cancelled".into(),
    };
    snapshot.terminal = Some(outcome.clone());
    assert_eq!(
        validate_operation_snapshot(&snapshot),
        Err(EventError::InvalidSnapshot)
    );
    snapshot.latest.as_mut().unwrap().body = OperationEventBody::Terminal { outcome };
    assert_eq!(validate_operation_snapshot(&snapshot), Ok(()));
    snapshot.terminal = None;
    assert_eq!(
        validate_operation_snapshot(&snapshot),
        Err(EventError::InvalidSnapshot)
    );
    let accepted = CommandOutcome::Accepted {
        operation: snapshot.handle.clone(),
        display_key: "accepted".into(),
    };
    snapshot.latest.as_mut().unwrap().body = OperationEventBody::Terminal {
        outcome: accepted.clone(),
    };
    snapshot.terminal = Some(accepted);
    assert_eq!(
        validate_operation_snapshot(&snapshot),
        Err(EventError::InvalidSnapshot)
    );
}

#[test]
fn recovered_terminal_keeps_receipt_final_and_serializes_consistently() {
    let mut snapshot = recovery_snapshot();
    let outcome = CommandOutcome::Completed {
        data: serde_json::json!({"revision": "r2"}),
        receipts: vec![],
        display_key: "completed".into(),
    };
    snapshot.latest.as_mut().unwrap().body = OperationEventBody::Terminal {
        outcome: outcome.clone(),
    };
    snapshot.terminal = Some(outcome);
    let encoded = serde_json::to_string(&snapshot).unwrap();
    let decoded: OperationSnapshot = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, snapshot);
    let mut cursor = OperationCursor::from_snapshot(
        &decoded.handle.authority,
        &decoded.handle.operation_id,
        &decoded,
    )
    .unwrap();
    assert_eq!(cursor.accept(decoded.latest.as_ref().unwrap()), Ok(false));
    let mut event = decoded.latest.unwrap();
    event.cursor += 1;
    assert_eq!(cursor.accept(&event), Err(EventError::AfterTerminal));
    snapshot.terminal = Some(CommandOutcome::CancelledBeforeEffect {
        display_key: "cancelled".into(),
    });
    assert_eq!(
        validate_operation_snapshot(&snapshot),
        Err(EventError::InvalidSnapshot)
    );
}
