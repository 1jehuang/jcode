//! Purpose: Prove the shadow skill generation reports patterned allowed-tools as blocked, keeps revisions stable, and ignores project overlays.
//! Invariants: Runs under AuthTestSandbox, so JCODE_HOME is a disposable temp dir and the test env lock is held; ~/.jcode is never touched.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/skill_generation_tests.rs
//! ├── crates/jcode-app-core/src/agent.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/skill_generation.rs
//! ├── crates/jcode-base/src/auth/test_sandbox.rs
//! ├── crates/jcode-base/src/message.rs
//! ├── crates/jcode-base/src/provider/mod.rs
//! ├── external: anyhow [test]
//! ├── external: async_trait [test]
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! └── external: tempfile [test]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/skill_generation_tests.rs
//! └── crates/jcode-app-core/src/tool/skill_generation.rs

use crate::agent::Agent;
use crate::auth::test_sandbox::AuthTestSandbox;
use crate::message::{Message, ToolDefinition};
use crate::provider::{EventStream, Provider};
use crate::tool::Registry;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;

struct TestProvider;

#[async_trait::async_trait]
impl Provider for TestProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        anyhow::bail!("skill snapshots must not invoke the provider")
    }
    fn name(&self) -> &str {
        "skill-generation-test"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }
}

fn write_skill(skills_dir: &Path, name: &str, frontmatter: &str, body: &str) {
    let dir = skills_dir.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!("---\nname: {name}\ndescription: d\n{frontmatter}---\n{body}\n");
    std::fs::write(dir.join("SKILL.md"), text).unwrap();
}

/// Mirrors `/skills`: reload the global registry, then read the snapshot.
fn skills_snapshot(agent: &Agent) -> Value {
    agent
        .registry()
        .skills()
        .blocking_write()
        .reload_global()
        .unwrap();
    agent.runtime_skills_snapshot()
}

fn skill_names(snapshot: &Value) -> Vec<&str> {
    snapshot["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect()
}

fn blocked_paths(snapshot: &Value) -> Vec<&str> {
    snapshot["generation"]["blocked"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["path"].as_str().unwrap())
        .collect()
}

fn revision(snapshot: &Value) -> u64 {
    snapshot["generation"]["revision"].as_u64().unwrap()
}

#[test]
fn patterned_allowed_tools_still_load_and_show_as_blocked() {
    let sandbox = AuthTestSandbox::new().unwrap();
    let skills_dir = sandbox.root().join("skills");
    write_skill(&skills_dir, "tidy", "allowed-tools: [Read]\n", "Tidy.");
    write_skill(&skills_dir, "push", "allowed-tools: Bash(git:*)\n", "Push.");
    let agent = Agent::new(Arc::new(TestProvider), Registry::empty());

    let snapshot = skills_snapshot(&agent);

    assert_eq!(skill_names(&snapshot), vec!["push", "tidy"]);
    assert_eq!(blocked_paths(&snapshot), vec!["push/SKILL.md"]);
    assert_eq!(
        snapshot["generation"]["blocked"][0]["code"],
        "unenforceable-restriction"
    );
    assert!(revision(&snapshot) > 0);
}

#[test]
fn revision_is_stable_until_a_skill_changes() {
    let sandbox = AuthTestSandbox::new().unwrap();
    let skills_dir = sandbox.root().join("skills");
    write_skill(&skills_dir, "tidy", "", "Tidy.");
    let agent = Agent::new(Arc::new(TestProvider), Registry::empty());

    let first = revision(&skills_snapshot(&agent));
    assert_eq!(revision(&skills_snapshot(&agent)), first);

    write_skill(&skills_dir, "tidy", "", "Tidy harder.");
    assert_eq!(revision(&skills_snapshot(&agent)), first + 1);
}

#[test]
fn project_overlay_skills_never_enter_the_generation() {
    let sandbox = AuthTestSandbox::new().unwrap();
    write_skill(&sandbox.root().join("skills"), "tidy", "", "Tidy.");
    let workspace = tempfile::tempdir().unwrap();
    let overlay = workspace.path().join(".claude/skills");
    write_skill(
        &overlay,
        "repo-push",
        "allowed-tools: Bash(git:*)\n",
        "Push.",
    );
    write_skill(&overlay, "repo-lint", "", "Lint.");
    let mut agent = Agent::new(Arc::new(TestProvider), Registry::empty());
    let global_only = revision(&skills_snapshot(&agent));

    agent.set_working_dir(workspace.path().to_str().unwrap());
    let snapshot = skills_snapshot(&agent);

    assert_eq!(
        skill_names(&snapshot),
        vec!["repo-lint", "repo-push", "tidy"]
    );
    assert!(blocked_paths(&snapshot).is_empty());
    assert_eq!(revision(&snapshot), global_only);
}
