//! Coverage for ACP cwd parameter validation: meaningful whitespace in path
//! values must survive validation, since paths can carry trailing spaces.

use super::*;

/// A cwd with trailing spaces is preserved end to end: validation only
/// blank-checks the value, it must never trim the path that reaches the
/// session (acp_parameter_validation.rs:11-43, the case missing from the
/// blank/absolute assertions in tests.rs).
#[test]
fn cwd_with_trailing_spaces_is_preserved_not_trimmed() {
    let params = json!({"cwd": "/work/tree  "});
    assert_eq!(
        required_cwd_from_params(&params).expect("trailing-space cwd is valid"),
        PathBuf::from("/work/tree  "),
        "the path value must keep its trailing spaces"
    );
    assert_eq!(
        cwd_from_params(&params).expect("trailing-space cwd is valid"),
        PathBuf::from("/work/tree  "),
        "the upstream wrapper must preserve it too"
    );
    assert_eq!(
        optional_absolute_cwd(&params).expect("trailing-space cwd is valid"),
        Some(PathBuf::from("/work/tree  ")),
        "fork cwd validation must preserve trailing spaces as well"
    );
}

/// Whitespace-only cwds are still rejected without trimming a real path into
/// one: only the blank check runs, never a trim (tests.rs:265-277 blank
/// assertions, restated here for the trailing-space boundary).
#[test]
fn whitespace_only_cwd_is_rejected_but_paths_with_inner_spaces_are_not() {
    assert!(required_cwd_from_params(&json!({"cwd": "   "})).is_err());
    assert_eq!(
        optional_absolute_cwd(&json!({"cwd": "   "})).expect("blank means omitted"),
        None
    );
    let params = json!({"cwd": "/work/inner spaces/dir"});
    assert_eq!(
        required_cwd_from_params(&params).expect("inner spaces are valid"),
        PathBuf::from("/work/inner spaces/dir")
    );
}
