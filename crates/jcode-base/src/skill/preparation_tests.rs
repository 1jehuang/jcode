//! Purpose: Exercise actual skill parsing, deleted-source capture, metadata identity and capability consistency.
//! Invariants: Only disposable fixture files are read or removed; preparation itself performs no I/O or execution.
//! Outbound module/file tree:
//! crates/jcode-base/src/skill/preparation_tests.rs
//! ├── crates/jcode-base/src/extension_ports.rs
//! ├── crates/jcode-base/src/skill.rs
//! ├── crates/jcode-base/src/skill/preparation.rs
//! ├── external: std [test]
//! └── external: tempfile [test]

use super::*;
use crate::skill::SkillRegistry;

fn fixture() -> (tempfile::TempDir, Skill) {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join(".jcode/skills/example");
    std::fs::create_dir_all(&skill_dir).unwrap();
    let path = skill_dir.join("SKILL.md");
    std::fs::write(&path, "---\nname: example\ndescription: Captured fixture\nallowed-tools: [Read, Grep]\ndisable-model-invocation: true\n---\n${CLAUDE_SKILL_DIR}\n$ARGUMENTS\n${CLAUDE_PLUGIN_ROOT}\n").unwrap();
    let registry = SkillRegistry::load_project_overlay(Some(dir.path())).unwrap();
    let skill = registry.get("example").unwrap().clone();
    (dir, skill)
}

fn context() -> SkillPreparationContext {
    SkillPreparationContext {
        tenant: "tenant-a".into(),
        source_kind: SourceKind::Local,
        scope: Scope::Project,
        canonical_source: "skills/example/SKILL.md".into(),
        namespace: "local".into(),
        plugin_root: Some("/captured/plugin".into()),
        source_path: Some("example/SKILL.md".into()),
        capabilities: vec![CapabilityDeclaration {
            name: "reference.read".into(),
            required: true,
            reason: "Reference input".into(),
        }],
        model_request: Some("future-model".into()),
        fork_request: Some("isolated".into()),
        inline_actions: vec!["printf inert".into()],
    }
}

fn supported(captured: &CapturedSkillPreparation) -> Vec<String> {
    captured
        .descriptor()
        .capabilities
        .iter()
        .map(|cap| cap.name.clone())
        .collect()
}

#[test]
fn capture_survives_deleted_source_and_preserves_substitution_order() {
    let (_dir, skill) = fixture();
    let captured = CapturedSkillPreparation::capture(&skill, context()).unwrap();
    let snapshot = captured.snapshot(supported(&captured)).unwrap();
    std::fs::remove_file(&skill.path).unwrap();
    let arguments = " \tλ 日本語\n\"two words\" ${CLAUDE_PLUGIN_ROOT} $ARGUMENTS ";
    let prepared = captured.prepare(arguments, &snapshot).unwrap();
    assert_eq!(prepared.original_arguments, arguments);
    assert_eq!(
        prepared.parsed_arguments,
        vec![
            "λ",
            "日本語",
            "\"two",
            "words\"",
            "${CLAUDE_PLUGIN_ROOT}",
            "$ARGUMENTS"
        ]
    );
    let directory = skill.path.parent().unwrap().display().to_string();
    let expected = skill
        .content
        .replace("${CLAUDE_SKILL_DIR}", &directory)
        .replace("$ARGUMENTS", arguments)
        .replace("${CLAUDE_PLUGIN_ROOT}", "/captured/plugin");
    assert_eq!(
        prepared.expanded_prompt,
        format!("Base directory for this skill: {directory}\n\n{expected}")
    );
    assert_eq!(
        captured.restrictions().allowed_tools,
        Some(vec!["Read".into(), "Grep".into()])
    );
    assert!(captured.restrictions().disable_model_invocation);
    assert_eq!(prepared.inline_actions, vec!["printf inert"]);
}

#[test]
fn every_skill_field_changes_identity() {
    let (_dir, skill) = fixture();
    let original = CapturedSkillPreparation::capture(&skill, context()).unwrap();
    let mut variants = Vec::new();
    let mut changed = skill.clone();
    changed.content.push('!');
    variants.push(changed);
    let mut changed = skill.clone();
    changed.description.push('!');
    variants.push(changed);
    let mut changed = skill.clone();
    changed.name.push('x');
    variants.push(changed);
    let mut changed = skill.clone();
    changed.path = changed.path.with_file_name("OTHER.md");
    variants.push(changed);
    let mut changed = skill.clone();
    changed.allowed_tools = Some(vec![]);
    variants.push(changed);
    let mut changed = skill.clone();
    changed.disable_model_invocation = false;
    variants.push(changed);
    for variant in variants {
        assert_ne!(
            original.descriptor().identity.content_digest,
            CapturedSkillPreparation::capture(&variant, context())
                .unwrap()
                .descriptor()
                .identity
                .content_digest
        );
    }
    let mut contexts = Vec::new();
    let mut changed = context();
    changed.tenant.push('x');
    contexts.push(changed);
    let mut changed = context();
    changed.namespace.push('x');
    contexts.push(changed);
    let mut changed = context();
    changed.canonical_source.push('x');
    contexts.push(changed);
    let mut changed = context();
    changed.source_kind = SourceKind::Plugin;
    contexts.push(changed);
    let mut changed = context();
    changed.scope = Scope::Session;
    contexts.push(changed);
    let mut changed = context();
    changed.plugin_root = None;
    contexts.push(changed);
    let mut changed = context();
    changed.source_path = None;
    contexts.push(changed);
    let mut changed = context();
    changed.model_request = None;
    contexts.push(changed);
    let mut changed = context();
    changed.fork_request = None;
    contexts.push(changed);
    let mut changed = context();
    changed.inline_actions.clear();
    contexts.push(changed);
    let mut changed = context();
    changed.capabilities[0].reason.push('!');
    contexts.push(changed);
    for variant in contexts {
        assert_ne!(
            original.descriptor().identity.content_digest,
            CapturedSkillPreparation::capture(&skill, variant)
                .unwrap()
                .descriptor()
                .identity
                .content_digest
        );
    }
}

#[test]
fn rejects_stripped_required_capabilities_unsupported_requests_and_snapshot_mismatch() {
    let (_dir, skill) = fixture();
    let captured = CapturedSkillPreparation::capture(&skill, context()).unwrap();
    let snapshot = captured.snapshot(supported(&captured)).unwrap();
    let prepared = captured.prepare("", &snapshot).unwrap();
    let mut stripped = prepared.clone();
    stripped.required_capabilities.clear();
    assert!(captured.validate_against(&stripped, &snapshot).is_err());
    for capability in supported(&captured) {
        let mut unsupported = snapshot.clone();
        unsupported
            .supported_capabilities
            .retain(|name| name != &capability);
        assert!(captured.prepare("", &unsupported).is_err());
    }
    let mut changed = snapshot.clone();
    changed.revision = changed.revision.wrapping_add(1).max(1);
    assert!(captured.validate_against(&prepared, &changed).is_err());
    let mut changed = snapshot.clone();
    changed.contributions[0].capabilities.clear();
    assert!(captured.validate_against(&prepared, &changed).is_err());
    let mut changed = prepared.clone();
    changed.model_request = None;
    assert!(captured.validate_against(&changed, &snapshot).is_err());
    let mut changed = prepared.clone();
    changed.expanded_prompt.push('!');
    assert!(captured.validate_against(&changed, &snapshot).is_err());
    let mut reversed = supported(&captured);
    reversed.reverse();
    assert_eq!(snapshot, captured.snapshot(reversed).unwrap());
}
