//! Purpose: Exercise partial publication of blocked items and native refresh last-good and revision rules.
//! Invariants: Only disposable temp directories are written; nothing is executed and ~/.jcode is never touched.
//! Outbound module/file tree:
//! crates/jcode-base/src/extension_runtime/native_tests.rs
//! ├── crates/jcode-base/src/extension_ports.rs
//! ├── crates/jcode-base/src/extension_runtime/mod.rs
//! ├── crates/jcode-base/src/skill.rs
//! ├── crates/jcode-import-core/src/staging.rs
//! ├── external: std [test]
//! └── external: tempfile [test]
use super::*;
use crate::extension_ports::Scope;
use crate::skill::SkillRegistry;
use jcode_import_core::staging::stage_import;
use std::path::Path;
use std::sync::Arc;

fn context() -> StageContext {
    StageContext {
        tenant: "tenant-a".into(),
        scope: Scope::Project,
        namespace: "native".into(),
    }
}

fn tools() -> Vec<String> {
    vec!["edit".into(), "read".into()]
}

fn write_skill(workspace: &Path, name: &str, frontmatter: &str, body: &str) {
    let dir = workspace.join(".claude/skills").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!("---\nname: {name}\ndescription: d\n{frontmatter}---\n{body}\n");
    std::fs::write(dir.join("SKILL.md"), text).unwrap();
}

fn registry(workspace: &Path) -> SkillRegistry {
    SkillRegistry::load_project_overlay(Some(workspace)).unwrap()
}

fn names(generation: &Generation) -> Vec<&str> {
    generation
        .contributions()
        .iter()
        .map(|c| c.name())
        .collect()
}

/// Fresh canonical workspace with one trusted skill "tidy".
fn workspace() -> (tempfile::TempDir, std::path::PathBuf, TrustCommit) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().canonicalize().unwrap();
    write_skill(&workspace, "tidy", "allowed-tools: [Read]\n", "Tidy.");
    let mut trust = TrustCommit::default();
    trust.commit(&workspace).unwrap();
    (dir, workspace, trust)
}

#[test]
fn bad_native_skill_blocks_only_itself() {
    let (_dir, workspace, trust) = workspace();
    write_skill(&workspace, "push", "allowed-tools: Bash(git:*)\n", "Push.");
    let service = NativeRefresh::new(context());
    let generation = service
        .refresh_from(&registry(&workspace), &trust, &tools())
        .unwrap();
    assert_eq!(names(&generation), vec!["tidy"]);
    let blocked: Vec<_> = generation
        .diagnostics()
        .iter()
        .filter(|d| d.severity == Severity::Blocking)
        .collect();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].code, "unenforceable-restriction");
    assert_eq!(blocked[0].path, "push/SKILL.md");
}

#[test]
fn bad_imported_item_blocks_only_itself() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let source = root.join("source");
    let files = [
        (
            "skills/ok/SKILL.md",
            "---\nname: ok\ndescription: d\n---\nok\n",
        ),
        (
            "skills/bad/SKILL.md",
            "---\nname: bad\ndescription: d\nhooks: x\n---\nbad\n",
        ),
    ];
    for (path, text) in files {
        std::fs::create_dir_all(source.join(path).parent().unwrap()).unwrap();
        std::fs::write(source.join(path), text).unwrap();
    }
    let plan = stage_import(&source, &root.join("dest"), files.map(|(p, _)| p)).unwrap();
    let mut candidate = Candidate::default();
    candidate.add_plan(&plan, &context());
    let mut trust = TrustCommit::default();
    trust.commit(&source).unwrap();
    let generation = ExtensionRuntime::default()
        .refresh(0, &candidate, &trust, &tools())
        .unwrap();
    assert_eq!(names(&generation), vec!["ok"]);
    assert_eq!(generation.diagnostics()[0].path, "skills/bad/SKILL.md");
}

#[test]
fn failed_native_refresh_keeps_last_good() {
    let (_dir, workspace, trust) = workspace();
    let service = NativeRefresh::new(context());
    let good = service
        .refresh_from(&registry(&workspace), &trust, &tools())
        .unwrap();
    assert_eq!(good.revision(), 1);
    // Untrusted: every skill is blocked, so nothing publishes and revision 1 stays.
    let failure = service
        .refresh_from(&registry(&workspace), &TrustCommit::default(), &tools())
        .unwrap_err();
    assert_eq!(failure.retained_revision, 1);
    assert!(Arc::ptr_eq(&service.runtime().current(), &good));
    assert!(service.runtime().last_failure().is_some());
}

#[test]
fn revision_moves_only_when_digest_set_changes() {
    let (_dir, workspace, trust) = workspace();
    let service = NativeRefresh::new(context());
    let first = service
        .refresh_from(&registry(&workspace), &trust, &tools())
        .unwrap();
    let same = service
        .refresh_from(&registry(&workspace), &trust, &tools())
        .unwrap();
    assert_eq!(same.revision(), 1);
    // A newly blocked skill keeps the revision but is still reported.
    write_skill(&workspace, "push", "allowed-tools: Bash(git:*)\n", "Push.");
    let reported = service
        .refresh_from(&registry(&workspace), &trust, &tools())
        .unwrap();
    assert_eq!(reported.revision(), 1);
    assert!(
        reported
            .diagnostics()
            .iter()
            .any(|d| d.path == "push/SKILL.md")
    );
    std::fs::remove_dir_all(workspace.join(".claude/skills/push")).unwrap();

    write_skill(
        &workspace,
        "tidy",
        "allowed-tools: [Read]\n",
        "Tidy harder.",
    );
    let changed = service
        .refresh_from(&registry(&workspace), &trust, &tools())
        .unwrap();
    assert_eq!(changed.revision(), 2);
    assert_ne!(
        changed.contributions()[0]
            .descriptor()
            .identity
            .content_digest,
        first.contributions()[0]
            .descriptor()
            .identity
            .content_digest
    );
}

#[test]
fn name_collision_withholds_both_sides() {
    let (_dir, workspace, mut trust) = workspace();
    write_skill(&workspace, "keep", "", "Keep.");
    let source = workspace.join("import");
    let path = "skills/tidy/SKILL.md";
    std::fs::create_dir_all(source.join("skills/tidy")).unwrap();
    std::fs::write(
        source.join(path),
        "---\nname: tidy\ndescription: d\n---\nx\n",
    )
    .unwrap();
    let plan = stage_import(&source, &workspace.join("dest"), [path]).unwrap();
    trust.commit(&source).unwrap();
    let mut candidate = Candidate::default();
    candidate.add_registry(&registry(&workspace), &context());
    candidate.add_plan(&plan, &context());
    let generation = ExtensionRuntime::default()
        .refresh(0, &candidate, &trust, &tools())
        .unwrap();
    assert_eq!(names(&generation), vec!["keep"]);
}
