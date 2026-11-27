use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

fn repo() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    assert!(
        git(temp.path())
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    fs::create_dir(temp.path().join("src")).unwrap();
    fs::write(temp.path().join("src/source"), "first\noriginal\nlast").unwrap();
    fs::write(temp.path().join("reference"), "read-only\n").unwrap();
    temp
}

fn paths(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}

fn edit(path: &str, old: &str, new: &str) -> Edit {
    Edit {
        path: path.into(),
        old: old.into(),
        new: new.into(),
    }
}

#[test]
fn applies_reviewed_diff_only_after_explicit_apply() {
    fn send<T: Send>() {}
    send::<Snapshot>();
    send::<Proposal>();
    let repo = repo();
    let root = repo.path();
    let snapshot = Snapshot::capture(
        &root.join("src"),
        &paths(&["src/source", "src/new"]),
        &paths(&["reference"]),
        &[],
    )
    .unwrap();
    assert_eq!(
        snapshot.context(),
        serde_json::json!({
            "src/source": {"content": "first\noriginal\nlast", "writable": true},
            "src/new": {"content": null, "writable": true},
            "reference": {"content": "read-only\n", "writable": false}
        })
    );
    let proposal = snapshot
        .propose(&[
            edit("src/source", "original", "replacement"),
            edit("src/new", "", "new file"),
        ])
        .unwrap();
    assert_eq!(proposal.modified_files(), paths(&["src/new", "src/source"]));
    assert!(proposal.diff().contains("-original\n+replacement\n"));
    assert!(proposal.diff().contains("--- /dev/null\n+++ b/src/new\n"));
    assert!(!root.join("src/new").exists());
    assert_eq!(
        fs::read_to_string(root.join("src/source")).unwrap(),
        "first\noriginal\nlast"
    );
    proposal.apply().unwrap();
    assert_eq!(
        fs::read_to_string(root.join("src/source")).unwrap(),
        "first\nreplacement\nlast"
    );
    assert_eq!(
        fs::read_to_string(root.join("src/new")).unwrap(),
        "new file"
    );
    assert_eq!(
        fs::read_to_string(root.join("reference")).unwrap(),
        "read-only\n"
    );
    assert!(
        git(root)
            .args(["ls-files"])
            .output()
            .unwrap()
            .stdout
            .is_empty()
    );
    assert!(proposal.apply().is_err());
}

#[test]
fn rejects_conflicts_without_partial_integration() {
    let repo = repo();
    let root = repo.path();
    let snapshot = Snapshot::capture(
        root,
        &paths(&["src/source", "src/new"]),
        &paths(&["reference"]),
        &[],
    )
    .unwrap();
    let proposal = snapshot
        .propose(&[
            edit("src/source", "original", "replacement"),
            edit("src/new", "", "new file"),
        ])
        .unwrap();
    fs::write(root.join("reference"), "changed input").unwrap();
    assert!(proposal.apply().is_err());
    fs::write(root.join("reference"), "read-only\n").unwrap();
    fs::write(root.join("src/source"), "first\noriginal\nchanged").unwrap();
    assert!(proposal.apply().is_err());
    assert!(!root.join("src/new").exists());
    assert_eq!(
        fs::read_to_string(root.join("src/source")).unwrap(),
        "first\noriginal\nchanged"
    );
}

#[test]
fn rejects_malformed_or_out_of_scope_edits() {
    let repo = repo();
    let root = repo.path();
    let snapshot =
        Snapshot::capture(root, &paths(&["src/source"]), &paths(&["reference"]), &[]).unwrap();
    for bad in [
        edit("other", "", "new"),
        edit("reference", "read-only", "oops"),
        edit("src/source", "", "prefix"),
        edit("src/source", "i", "I"),
        edit("src/source", "no match", "anything"),
        edit("src/source", "original", "\x1b[0m"),
        edit("src/source", "original", &"x".repeat(MAX_FILE)),
    ] {
        assert!(snapshot.propose(&[bad]).is_err());
    }
    assert!(
        snapshot
            .propose(&[
                edit("src/source", "original", "changed"),
                edit("src/source", "changed", "original")
            ])
            .is_err()
    );
    assert!(
        serde_json::from_str::<Edit>(r#"{"path":"src/source","old":"a","new":"b","command":"ls"}"#)
            .is_err()
    );
}

#[test]
fn rejects_unsafe_paths_and_oversized_inputs() {
    let repo = repo();
    let root = repo.path();
    let outside = tempfile::tempdir().unwrap();
    assert!(Snapshot::capture(outside.path(), &paths(&["new"]), &[], &[]).is_err());
    fs::write(outside.path().join("secret"), "not in project").unwrap();
    symlink(outside.path(), root.join("external")).unwrap();
    symlink(outside.path().join("secret"), root.join("alias")).unwrap();
    fs::hard_link(outside.path().join("secret"), root.join("hard-alias")).unwrap();
    fs::write(root.join("large"), "x".repeat(MAX_FILE + 1)).unwrap();
    fs::write(root.join("bad-utf8"), [0xff]).unwrap();
    for bad in [
        "../escape",
        "/absolute",
        "src/./source",
        "src//source",
        ".Git/config",
        "src\\source",
        "has space",
        "external/secret",
        "alias",
        "hard-alias",
        "missing/new",
        "large",
        "bad-utf8",
        "src",
    ] {
        assert!(
            Snapshot::capture(root, &paths(&[bad]), &[], &[]).is_err(),
            "accepted {bad}"
        );
    }
    assert!(
        Snapshot::capture(
            root,
            &paths(&["src/source"]),
            &paths(&["reference"]),
            &paths(&["Reference"])
        )
        .is_err()
    );
    assert!(Snapshot::capture(root, &paths(&["src/source"]), &[], &paths(&["src"])).is_err());
    assert!(
        Snapshot::capture(root, &paths(&["src/source"]), &paths(&["src/source"]), &[]).is_err()
    );
}

#[test]
fn handles_empty_files_and_preserves_executability() {
    let repo = repo();
    let root = repo.path();
    fs::write(root.join("empty"), "").unwrap();
    fs::set_permissions(root.join("src/source"), fs::Permissions::from_mode(0o755)).unwrap();
    let snapshot = Snapshot::capture(
        root,
        &paths(&["empty", "empty_new", "src/source"]),
        &[],
        &[],
    )
    .unwrap();
    let proposal = snapshot
        .propose(&[
            edit("empty", "", "filled\n"),
            edit("empty_new", "", "temporary"),
            edit("empty_new", "temporary", ""),
            edit("src/source", "first\noriginal\nlast", ""),
        ])
        .unwrap();
    proposal.apply().unwrap();
    assert_eq!(fs::read_to_string(root.join("empty")).unwrap(), "filled\n");
    assert_eq!(fs::read_to_string(root.join("empty_new")).unwrap(), "");
    assert_eq!(fs::read_to_string(root.join("src/source")).unwrap(), "");
    assert_eq!(
        fs::metadata(root.join("src/source"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0o111
    );
}

#[test]
fn ignores_repository_filters_and_line_ending_attributes() {
    let repo = repo();
    let root = repo.path();
    fs::write(
        root.join(".gitattributes"),
        "src/source filter=probe text eol=crlf\n",
    )
    .unwrap();
    assert!(
        git(root)
            .args(["config", "filter.probe.clean", "touch filter-ran; cat"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        git(root)
            .args(["config", "filter.probe.smudge", "touch filter-ran; cat"])
            .status()
            .unwrap()
            .success()
    );
    let snapshot = Snapshot::capture(root, &paths(&["src/source"]), &[], &[]).unwrap();
    let proposal = snapshot
        .propose(&[edit("src/source", "original", "reviewed")])
        .unwrap();
    proposal.apply().unwrap();
    assert!(!root.join("filter-ran").exists());
    assert_eq!(
        fs::read(root.join("src/source")).unwrap(),
        b"first\nreviewed\nlast"
    );
}

#[test]
fn rejects_edits_that_would_broaden_private_file_permissions() {
    let repo = repo();
    let root = repo.path();
    let path = root.join("src/source");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let snapshot = Snapshot::capture(root, &paths(&["src/source"]), &[], &[]).unwrap();
    assert!(
        snapshot
            .propose(&[edit("src/source", "original", "changed")])
            .is_err()
    );
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn rejects_replaced_parent_even_when_new_file_is_still_absent() {
    let repo = repo();
    let root = repo.path();
    let snapshot = Snapshot::capture(root, &paths(&["src/new"]), &[], &[]).unwrap();
    let proposal = snapshot
        .propose(&[edit("src/new", "", "new file")])
        .unwrap();
    fs::rename(root.join("src"), root.join("old_src")).unwrap();
    fs::create_dir(root.join("src")).unwrap();
    assert!(proposal.apply().is_err());
    assert!(!root.join("src/new").exists());
    assert!(!root.join("old_src/new").exists());
}
