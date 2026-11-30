//! Purpose: freeze native command ordering, help, visibility and legacy route parity.
//! Invariants: Compatibility metadata does not claim typed execution support.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/command/native/tests.rs
//! ├── crates/jcode-protocol/src/command/contracts.rs
//! ├── crates/jcode-protocol/src/command/native.rs
//! ├── crates/jcode-protocol/src/command/validate.rs
//! ├── docs/audits/slashcommands/jcode-evidence/registry.json
//! ├── external: serde_json [test]
//! └── external: std [test]
use super::*;

#[test]
fn all_141_native_spellings_match_audited_order_visibility_help_and_route() {
    let inventory: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../docs/audits/slashcommands/jcode-evidence/registry.json"
    ))
    .unwrap();
    let expected = inventory["commands"].as_array().unwrap();
    assert_eq!(expected.len(), 141);
    assert_eq!(NATIVE_COMMANDS.len(), expected.len());
    for (actual, expected) in NATIVE_COMMANDS.iter().zip(expected) {
        assert_eq!(actual.name, expected["name"].as_str().unwrap());
        let class = expected["registration"].as_str().unwrap();
        assert_eq!(actual.hidden, class == "hidden", "{}", actual.name);
        assert_eq!(
            actual.route,
            match class {
                "public" => NativeRouteClass::LegacyPublic,
                "remote" => NativeRouteClass::LegacyRemote,
                "hidden" => NativeRouteClass::LegacyHidden,
                _ => panic!("unknown audited class"),
            }
        );
        // Audit records the source constant expression for this platform-specific help.
        if actual.name != "/effort" {
            assert_eq!(
                actual.help,
                expected["behavior"].as_str().unwrap(),
                "{}",
                actual.name
            );
        }
        assert_eq!(
            actual.compatibility(),
            CompatibilityDisposition::MigrationPending
        );
        assert!(!actual.has_typed_handler());
    }
    assert_eq!(native_command_entries().count(), 124);
    assert_eq!(native_command_names().count(), 141);
    validate_native_catalog().unwrap();
}
#[test]
fn aliases_share_identity_without_exposing_hidden_spellings() {
    for (alias, canonical) in [
        ("/?", "/help"),
        ("/color", "/colors"),
        ("/resume-all", "/continue"),
        ("/commit-push-release", "/fast-release"),
    ] {
        let alias = NATIVE_COMMANDS.iter().find(|d| d.name == alias).unwrap();
        let canonical = NATIVE_COMMANDS
            .iter()
            .find(|d| d.name == canonical)
            .unwrap();
        assert_eq!(alias.command_id(), canonical.command_id());
    }
    assert!(!native_command_entries().any(|(n, _)| n == "/color"));
    assert!(native_command_names().any(|n| n == "/color"));
    // Premium spellings are distinct actions, not aliases inferred from similar names.
    let premium: std::collections::BTreeSet<_> = NATIVE_COMMANDS
        .iter()
        .filter(|d| ["/z", "/zz", "/zzz", "/zstatus"].contains(&d.name))
        .map(|d| d.command_id())
        .collect();
    assert_eq!(premium.len(), 4);
}
#[test]
fn admission_rejects_unsupported_descriptor_even_when_invocation_matches_it() {
    use crate::command::*;
    let descriptor = CommandDescriptor {
        schema_version: 99,
        id: CommandId("test.unsupported".into()),
        owner: "test".into(),
        handler: "test".into(),
        canonical: "/test".into(),
        aliases: vec![],
        arguments: vec![],
        visibility: Visibility::Public,
        effect: EffectClass::ReadOnly,
        targets: vec![TargetKind::Client],
        setting_scopes: vec![],
        busy: BusyPolicy::Immediate,
        cancellation: CancellationModel::None,
        required_capabilities: vec![],
        help_key: "test".into(),
        error_schema: "test".into(),
        compatibility: CompatibilityDisposition::MigrationPending,
    };
    let target = CommandTarget::Client {
        client_id: "client".into(),
    };
    let invocation = CommandInvocation {
        schema_version: 1,
        invocation_id: InvocationId("request".into()),
        command_id: descriptor.id.clone(),
        command_version: 99,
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
    assert_eq!(
        validate_invocation(&invocation, &descriptor, &context),
        Err(ErrorCode::UnsupportedVersion)
    );
}
