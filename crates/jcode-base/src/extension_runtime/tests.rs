//! Purpose: Exercise generation atomicity, failed-refresh retention, the trust gate, attenuation and unenforceable restriction blocking.
//! Invariants: Only disposable temp directories are written; nothing is executed and ~/.jcode is never touched.
//! Outbound module/file tree:
//! crates/jcode-base/src/extension_runtime/tests.rs
//! ├── crates/jcode-base/src/extension_ports.rs
//! ├── crates/jcode-base/src/extension_runtime/mod.rs
//! ├── crates/jcode-base/src/skill.rs
//! ├── crates/jcode-import-core/src/staging.rs
//! ├── external: std [test]
//! └── external: tempfile [test]

use super::*;
use crate::extension_ports::Scope;
use jcode_import_core::staging::stage_import;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn context() -> StageContext {
    StageContext {
        tenant: "tenant-a".into(),
        scope: Scope::Project,
        namespace: "imported".into(),
    }
}

fn tools(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

/// Writes fixture files into a fresh source dir and stages them.
fn stage(files: &[(&str, &str)]) -> (tempfile::TempDir, Candidate) {
    let dir = tempfile::tempdir().unwrap();
    // Staging rejects symlinked ancestors such as macOS /var, so use the canonical root.
    let root = dir.path().canonicalize().unwrap();
    let source = root.join("source");
    for (path, content) in files {
        let target = source.join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, content).unwrap();
    }
    let plan = stage_import(&source, &root.join("dest"), files.iter().map(|(p, _)| *p)).unwrap();
    let mut candidate = Candidate::default();
    candidate.add_plan(&plan, &context());
    (dir, candidate)
}

fn trusted(dir: &tempfile::TempDir) -> TrustCommit {
    let mut trust = TrustCommit::default();
    trust.commit(&dir.path().join("source")).unwrap();
    trust
}

fn codes(diagnostics: &[Diagnostic]) -> Vec<&'static str> {
    diagnostics.iter().map(|d| d.code).collect()
}

const HOST: &[&str] = &["bash", "grep", "read", "write"];

#[test]
fn declared_restrictions_attenuate_exposed_tools() {
    let (dir, candidate) = stage(&[
        (
            "skills/look/SKILL.md",
            "---\nname: look\ndescription: d\nallowed-tools: read, grep\ndisable-model-invocation: true\n---\nLook at $ARGUMENTS\n",
        ),
        (
            "agents/reviewer.md",
            "---\nname: reviewer\ndescription: d\ntools: [read, bash]\ndisallowedTools: [bash]\n---\nReview.\n",
        ),
        ("README.md", "not a contribution"),
    ]);
    assert_eq!(codes(candidate.diagnostics()), vec!["not-activatable"]);
    let runtime = ExtensionRuntime::default();
    let generation = runtime
        .refresh(0, &candidate, &trusted(&dir), &tools(HOST))
        .unwrap();
    assert_eq!(generation.revision(), 1);

    let available = tools(&["bash", "read", "write"]);
    let skill = generation
        .prepare(
            ContributionKind::Skill,
            "look",
            "src",
            InvocationCaller::User,
            &available,
        )
        .unwrap();
    assert_eq!(skill.exposed_tools, tools(&["read"]));
    assert_eq!(skill.preparation.expanded_prompt, "Look at src");
    assert_eq!(
        skill.preparation.required_capabilities,
        tools(&["skill.allowed-tools", "skill.user-invocation-only"])
    );
    assert!(
        skill
            .preparation
            .validate_against(generation.snapshot())
            .is_ok()
    );
    assert!(
        generation
            .prepare(
                ContributionKind::Skill,
                "look",
                "",
                InvocationCaller::Model,
                &available
            )
            .is_err()
    );

    let agent = generation
        .prepare(
            ContributionKind::Agent,
            "reviewer",
            "",
            InvocationCaller::Model,
            &available,
        )
        .unwrap();
    assert_eq!(agent.exposed_tools, tools(&["read"]));
    // A ceiling never widens what the caller exposed.
    assert!(
        agent
            .ceiling
            .attenuate(&ToolCeiling::new(
                Some(["write".to_string()].into()),
                Default::default()
            ))
            .expose(&available)
            .is_empty()
    );
}

#[test]
fn unenforceable_restriction_blocks_activation() {
    let (dir, candidate) = stage(&[(
        "skills/git/SKILL.md",
        "---\nname: git\ndescription: d\nallowed-tools: Bash(git status:*)\n---\nbody\n",
    )]);
    assert_eq!(
        codes(candidate.diagnostics()),
        vec!["unenforceable-restriction"]
    );
    assert!(candidate.contributions().is_empty());
    let runtime = ExtensionRuntime::default();
    let failure = runtime
        .refresh(0, &candidate, &trusted(&dir), &tools(HOST))
        .unwrap_err();
    assert_eq!(failure.retained_revision, 0);
    assert_eq!(runtime.current().revision(), 0);
}

#[test]
fn untrusted_directory_stages_but_does_not_activate() {
    let (dir, candidate) = stage(&[(
        "skills/a/SKILL.md",
        "---\nname: a\ndescription: d\n---\nbody\n",
    )]);
    assert_eq!(candidate.contributions().len(), 1);
    let runtime = ExtensionRuntime::default();
    let failure = runtime
        .refresh(
            0,
            &candidate,
            &TrustCommit::default(),
            &tools(&["edit", "read"]),
        )
        .unwrap_err();
    assert_eq!(codes(&failure.diagnostics), vec!["untrusted-root"]);
    assert_eq!(runtime.current().revision(), 0);
    assert_eq!(runtime.last_failure(), Some(failure));
    runtime
        .refresh(0, &candidate, &trusted(&dir), &tools(HOST))
        .unwrap();
    assert_eq!(runtime.current().revision(), 1);
    assert_eq!(runtime.last_failure(), None);
}

#[test]
fn failed_refresh_retains_last_good_generation() {
    let (dir, good) = stage(&[(
        "skills/a/SKILL.md",
        "---\nname: a\ndescription: d\n---\nbody\n",
    )]);
    let runtime = ExtensionRuntime::default();
    let published = runtime
        .refresh(0, &good, &trusted(&dir), &tools(HOST))
        .unwrap();

    let (bad_dir, bad) = stage(&[
        (
            "skills/b/SKILL.md",
            "---\nname: b\ndescription: d\nhooks: {PreToolUse: run.sh}\n---\nbody\n",
        ),
        ("skills/c/SKILL.md", "---\nname: [unclosed\n---\nbody\n"),
        ("skills/d/SKILL.md", "no frontmatter"),
    ]);
    let failure = runtime
        .refresh(1, &bad, &trusted(&bad_dir), &tools(HOST))
        .unwrap_err();
    assert_eq!(
        codes(&failure.diagnostics),
        vec![
            "unsupported-field",
            "frontmatter-invalid",
            "frontmatter-invalid"
        ]
    );
    assert_eq!(failure.diagnostics[0].field.as_deref(), Some("hooks"));
    assert!(failure.diagnostics[0].message.contains("run.sh"));
    assert_eq!(failure.retained_revision, 1);
    assert!(Arc::ptr_eq(&runtime.current(), &published));
    assert!(runtime.last_failure().is_some());

    // A stale expected revision conflicts instead of overwriting.
    let conflict = runtime
        .refresh(0, &good, &trusted(&dir), &tools(HOST))
        .unwrap_err();
    assert_eq!(codes(&conflict.diagnostics), vec!["revision-conflict"]);
    assert!(Arc::ptr_eq(&runtime.current(), &published));
}

#[test]
fn concurrent_reader_sees_whole_generations_only() {
    let (dir_a, set_a) = stage(&[
        (
            "skills/a1/SKILL.md",
            "---\nname: a1\ndescription: d\n---\nTAG-A\n",
        ),
        (
            "skills/a2/SKILL.md",
            "---\nname: a2\ndescription: d\n---\nTAG-A\n",
        ),
    ]);
    let (dir_b, set_b) = stage(&[
        (
            "skills/b1/SKILL.md",
            "---\nname: b1\ndescription: d\n---\nTAG-B\n",
        ),
        (
            "skills/b2/SKILL.md",
            "---\nname: b2\ndescription: d\n---\nTAG-B\n",
        ),
        (
            "skills/b3/SKILL.md",
            "---\nname: b3\ndescription: d\n---\nTAG-B\n",
        ),
    ]);
    let mut trust = trusted(&dir_a);
    trust.commit(&dir_b.path().join("source")).unwrap();
    let runtime = ExtensionRuntime::default();
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let (mut last, mut seen) = (0, 0);
            loop {
                let finished = done.load(Ordering::Acquire);
                let generation = runtime.current();
                assert!(generation.revision() >= last);
                last = generation.revision();
                let bodies: Vec<&str> = generation
                    .contributions()
                    .iter()
                    .map(|c| c.body())
                    .collect();
                let expected = match bodies.first() {
                    None => 0,
                    Some(&"TAG-A") => 2,
                    Some(_) => 3,
                };
                assert_eq!(bodies.len(), expected);
                assert!(bodies.iter().all(|body| *body == bodies[0]));
                assert_eq!(generation.snapshot().contributions.len(), expected);
                seen += 1;
                if finished {
                    break;
                }
            }
            seen
        });
        for round in 0..400u64 {
            let set = if round % 2 == 0 { &set_a } else { &set_b };
            runtime.refresh(round, set, &trust, &tools(HOST)).unwrap();
        }
        done.store(true, Ordering::Release);
        assert!(reader.join().unwrap() > 0);
    });
    assert_eq!(runtime.current().revision(), 400);
}

#[test]
fn vendor_tool_names_map_and_unknown_names_still_warn() {
    let (dir, candidate) = stage(&[(
        "skills/look/SKILL.md",
        "---\nname: look\ndescription: d\nallowed-tools: Read, Bash, Frobnicate\n---\nLook.\n",
    )]);
    let runtime = ExtensionRuntime::default();
    let generation = runtime
        .refresh(0, &candidate, &trusted(&dir), &tools(HOST))
        .unwrap();
    assert_eq!(codes(generation.diagnostics()), vec!["unknown-tool"]);
    assert!(generation.diagnostics()[0].message.contains("Frobnicate"));
    let prepared = generation
        .prepare(
            ContributionKind::Skill,
            "look",
            "",
            InvocationCaller::User,
            &tools(HOST),
        )
        .unwrap();
    assert_eq!(prepared.exposed_tools, tools(&["bash", "read"]));
}

fn write_project_skill(workspace: &std::path::Path, name: &str, frontmatter: &str) {
    let dir = workspace.join(".claude/skills").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!(
        "---\nname: {name}\ndescription: d\n{frontmatter}---\nRun {name} in ${{CLAUDE_SKILL_DIR}}\n"
    );
    std::fs::write(dir.join("SKILL.md"), text).unwrap();
}

fn registry_candidate(workspace: &std::path::Path) -> Candidate {
    let registry = crate::skill::SkillRegistry::load_project_overlay(Some(workspace)).unwrap();
    let mut candidate = Candidate::default();
    candidate.add_registry(&registry, &context());
    candidate
}

#[test]
fn native_registry_skills_publish_and_failed_refresh_keeps_last_good() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().canonicalize().unwrap();
    write_project_skill(
        &workspace,
        "tidy",
        "allowed-tools: [Read, Edit]\ndisable-model-invocation: true\n",
    );
    let mut trust = TrustCommit::default();
    trust.commit(&workspace).unwrap();
    let runtime = ExtensionRuntime::default();

    // Untrusted: staged, not activated.
    let candidate = registry_candidate(&workspace);
    let untrusted = runtime.refresh(
        0,
        &candidate,
        &TrustCommit::default(),
        &tools(&["edit", "read"]),
    );
    assert_eq!(
        codes(&untrusted.unwrap_err().diagnostics),
        vec!["untrusted-root"]
    );

    let generation = runtime
        .refresh(0, &candidate, &trust, &tools(&["edit", "read"]))
        .unwrap();
    assert!(generation.diagnostics().is_empty());
    let contribution = &generation.contributions()[0];
    assert_eq!(
        contribution.descriptor().identity.canonical_source,
        "tidy/SKILL.md"
    );
    assert_eq!(
        contribution.descriptor().identity.source_kind,
        crate::extension_ports::SourceKind::Local
    );
    assert!(
        generation
            .prepare(
                ContributionKind::Skill,
                "tidy",
                "",
                InvocationCaller::Model,
                &tools(HOST)
            )
            .is_err()
    );
    let prepared = generation
        .prepare(
            ContributionKind::Skill,
            "tidy",
            "",
            InvocationCaller::User,
            &tools(&["bash", "edit", "read"]),
        )
        .unwrap();
    assert_eq!(prepared.exposed_tools, tools(&["edit", "read"]));
    let skill_dir = workspace.join(".claude/skills/tidy");
    assert_eq!(
        prepared.preparation.expanded_prompt,
        format!("Run tidy in {}", skill_dir.display())
    );

    // An argument-scoped native rule blocks the refresh; revision 1 stays published.
    write_project_skill(&workspace, "push", "allowed-tools: Bash(git:*)\n");
    let failure = runtime
        .refresh(
            1,
            &registry_candidate(&workspace),
            &trust,
            &tools(&["edit", "read"]),
        )
        .unwrap_err();
    assert_eq!(failure.retained_revision, 1);
    assert_eq!(
        codes(&failure.diagnostics),
        vec!["unenforceable-restriction"]
    );
    assert_eq!(runtime.current().revision(), 1);
    assert_eq!(runtime.current().contributions().len(), 1);
}
