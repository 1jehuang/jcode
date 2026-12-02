// Purpose: Test that registry touched-path extraction covers patch headers and path keys.
use super::*;

#[test]
fn touched_paths_include_patch_headers_and_path_keys() {
    let ctx = mcp_test_context(std::path::Path::new("/work"));
    let input = serde_json::json!({
        "file_path": "notes.md",
        "patch_text": "*** Begin Patch\n*** Update File: docs/a.md\n@@\n-x\n+y\n*** Add File: /abs/b.txt\n+hi\n*** Update File: notes.md\n*** End Patch",
    });
    let paths: Vec<String> = Registry::touched_paths(&input, &ctx)
        .into_iter()
        .map(|(key, path)| format!("{key}:{}", path.display()))
        .collect();
    assert_eq!(
        paths,
        vec![
            "file_path:/work/notes.md",
            "patch:/work/docs/a.md",
            "patch:/abs/b.txt",
        ]
    );

    let diff = "--- a/src/x.rs\n+++ b/src/x.rs\n@@ -1 +1 @@\n-a\n+b\n--- /dev/null\n+++ b/new.md\n";
    assert_eq!(Registry::patch_paths(diff), vec!["src/x.rs", "new.md"]);
}
