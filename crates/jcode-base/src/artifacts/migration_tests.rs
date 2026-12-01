//! Purpose: Import real persisted panels and applets and prove original content and identities survive.
//! Invariants: The temporary JCODE_HOME is serialized and restored after each fixture.
//! Outbound module/file tree:
//! crates/jcode-base/src/artifacts/migration_tests.rs
//! ├── crates/jcode-applet-types/src/lib.rs
//! ├── crates/jcode-base/src/applets.rs
//! ├── crates/jcode-base/src/artifacts/mod.rs
//! ├── crates/jcode-base/src/artifacts/tests.rs
//! ├── crates/jcode-base/src/env.rs
//! ├── crates/jcode-base/src/side_panel.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: serde_json [test]
//! └── external: std [test]
use super::{tests::IsolatedTempDir, *};
use std::fs;

#[test]
fn actual_panel_and_applet_import_preserves_originals_and_local_identities() {
    let _guard = crate::storage::lock_test_env();
    let home = IsolatedTempDir::new();
    let previous = std::env::var_os("JCODE_HOME");
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            match &self.0 {
                Some(v) => crate::env::set_var("JCODE_HOME", v),
                None => crate::env::remove_var("JCODE_HOME"),
            }
        }
    }
    let _restore = Restore(previous);
    crate::env::set_var("JCODE_HOME", home.path());
    let repository = Repository::open(home.path().join("objects")).unwrap();
    let (principal, _) = repository.enroll_local().unwrap();
    crate::side_panel::write_markdown_page("session", "page", Some("Panel"), "# original", true)
        .unwrap();
    let before = crate::side_panel::snapshot_for_session("session").unwrap();
    let original = fs::read(&before.pages[0].file_path).unwrap();
    let imported =
        crate::side_panel::import_artifact(&repository, &principal, "session", "page", false)
            .unwrap();
    assert_eq!(
        crate::side_panel::import_artifact(&repository, &principal, "session", "page", false)
            .unwrap(),
        imported
    );
    let revision = repository.revision(&principal, &imported.revision).unwrap();
    assert_eq!(
        revision.legacy_identity.as_deref(),
        Some("side-panel://session/page")
    );
    assert_eq!(
        repository
            .read_blob(&principal, &imported.revision, &revision.content)
            .unwrap(),
        original
    );
    assert_eq!(
        crate::side_panel::snapshot_for_session("session").unwrap(),
        before
    );
    assert_eq!(fs::read(&before.pages[0].file_path).unwrap(), original);
    let linked = home.path().join("linked.md");
    fs::write(&linked, "linked").unwrap();
    crate::side_panel::load_file("session", "linked", None, &linked, false).unwrap();
    assert!(
        crate::side_panel::import_artifact(&repository, &principal, "session", "linked", false)
            .is_err()
    );
    crate::side_panel::import_artifact(&repository, &principal, "session", "linked", true).unwrap();
    assert_eq!(fs::read_to_string(&linked).unwrap(), "linked");
    let instance: jcode_applet_types::Instance = serde_json::from_value(serde_json::json!({
        "id":"widget", "applet":"agent", "placement":{"kind":"sidebar"},
        "scope":{"kind":"session","session_id":"session"}, "lifetime":"session",
        "document":{"revision":1,"title":"Widget","view":{"type":"text","text":"hello"}}
    }))
    .unwrap();
    crate::applets::mount("session", instance).unwrap();
    let before = crate::applets::snapshot_for_session("session").unwrap();
    let imported =
        crate::applets::import_artifact(&repository, &principal, "session", "widget").unwrap();
    let revision = repository.revision(&principal, &imported.revision).unwrap();
    assert_eq!(
        revision.legacy_identity.as_deref(),
        Some("applet://session/widget")
    );
    let copied: jcode_applet_types::Instance = serde_json::from_slice(
        &repository
            .read_blob(&principal, &imported.revision, &revision.content)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(copied, before.instances[0]);
    assert_eq!(
        crate::applets::snapshot_for_session("session").unwrap(),
        before
    );
    assert!(
        crate::side_panel::import_artifact(&repository, &principal, "../escape", "page", true)
            .is_err()
    );
}
