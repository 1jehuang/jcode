use super::*;

#[test]
fn inspection_tools_do_not_inherit_a_printed_failure() {
    let log = "build log\nthread 'check' panicked at lib.rs:5:3:\nassertion failed: available";
    for (name, command) in [
        ("functions.bash", Some("cat build.log")),
        ("shell_exec", Some("git show HEAD:build.log")),
        ("read", None),
        ("agentgrep", None),
    ] {
        assert_eq!(failure_reason_for_call(name, command, log), None);
        assert_eq!(
            failure_reason_for_call(
                name,
                command,
                "[tool timing: duration=3ms] Error: permission denied"
            )
            .as_deref(),
            Some("permission denied")
        );
    }
    assert!(failure_reason_for_call("bash", Some("cargo test"), log).is_some());
    assert_eq!(
        failure_reason_for_call("Bash", Some("rg sample"), "Exit code: 1").as_deref(),
        Some("no matches · exit 1")
    );
    assert_eq!(
        failure_reason_for_call(
            "bash",
            Some("cat file"),
            "cat: file: Permission denied\nExit code: 1"
        )
        .as_deref(),
        Some("cat: file: Permission denied")
    );
    assert_eq!(
        failure_reason_for_call("bash", Some("false && rg foo"), "Exit code: 1").as_deref(),
        Some("exit 1")
    );
}

#[test]
fn printed_source_and_nested_receipts_do_not_fail_the_tool() {
    for content in [
        "struct Reply {\n    error: Option<String>,\n    failed: bool,\n}",
        "error: None,\n  failed: false,\n  error: payload.error.clone(),",
        "Error::new(\"message\")\nParseError::Invalid => return Err(e),",
        "error: Option<&'a str>\nSomeError::from_message(&err)",
        "    7\tlet note = \"Compile terminated by signal\";",
        "Edited a.rs\n\nFile diff:\n```diff\n@@ -1 +1 @@\n error: something\n```",
        "✓ a.rs: modified\n\nFile diff:\n```diff\n fatal: data\n(truncated)",
        "error[E0308]: printed\nExit code: 1\n--- Command finished with exit code: 0 ---\n",
        "Await satisfied. Done\n\nMember statuses:\n  ✓ a (done)\n  ✗ b (working)",
        "## Found 2 results for 'x'\nError: reported by another session",
        "[task x · status: completed · exit: 0]\n\n[stderr] fatal: nested",
        "Background task finished.\n\nTask: x\nStatus: completed\nExit code: 0\nOutput preview:\n```text\nerror: printed by a test\n```",
    ] {
        assert_eq!(parse_tool_failure(content), None, "{content}");
    }
}

#[test]
fn explicit_errors_survive_source_and_mixed_success() {
    for (content, expected) in [
        (
            "[tool timing: duration=10ms] Error: [read] unavailable",
            "unavailable",
        ),
        ("Error: Error::new() failed", "Error::new() failed"),
        (
            "Error: missing assert_eq!(items, [1, 2]);",
            "missing assert_eq!(items, [1, 2]);",
        ),
        (
            "Background task finished.\n\nTask: x\nStatus: completed\nExit code: 0\nOutput preview:\n```text\nls: missing: No such file or directory\nExit code: 2\n```",
            "ls: missing: No such file or directory",
        ),
        ("timeout: None,\nusage: None,\nExit code: 1", "exit 1"),
        (
            "error: Option<String>,\n[stderr] error: missing file\nExit code: 2",
            "missing file",
        ),
        ("error: None,\nExit code: 1", "exit 1"),
        (
            "✓ a: modified\n✗ b: Failed to find expected lines in b:\nError::new()\n\nFile diff:\n```diff\n fatal: data\n```",
            "Failed to find expected lines in b",
        ),
        (
            "Edited a\n\nFile diff:\n```diff\n error: old\n```\nError: hook failed",
            "hook failed",
        ),
        (
            "Task: x\nStatus: completed\nExit code: 0\n---\nTask: y\nStatus: failed\nExit code: 2\nError: second task crashed",
            "second task crashed",
        ),
        ("[Skipped: user interrupted]", "Skipped: user interrupted"),
        (
            "[Tool 'read' interrupted by server reload after 1.3s]",
            "Tool 'read' interrupted by server reload after 1.3s",
        ),
        (
            "Await incomplete. Timed out.\n\nMember statuses:\n  ✗ b (working)",
            "Await incomplete. Timed out.",
        ),
    ] {
        assert_eq!(
            concise_tool_error_summary(content).as_deref(),
            Some(expected),
            "{content}"
        );
    }
}

#[test]
fn wrapper_headers_yield_to_the_first_specific_problem() {
    for (input, expected) in [
        (
            "Error: This command was not run. It could overwrite or delete data:\n\n- target contains a glob\n- second issue\n\nNext steps",
            "Blocked: target contains a glob",
        ),
        (
            "error: Error: bash: This command is blocked and cannot be confirmed.\n\n- protected directory",
            "Blocked: protected directory",
        ),
        (
            "Error: No changes written to f. 2 of 3 edits failed:\n  ✗ Edit 1: old_string found 4 times. Either:\n  ✗ Edit 3: old_string not found",
            "Edit 1: old_string found 4 times",
        ),
        (
            "console:\nnotice\n\nerror: Error: edit: No changes written to f. 1 of 2 edits failed:\n  ✗ Edit 2: old_string not found in f",
            "Edit 2: old_string not found in f",
        ),
        (
            "Error: invalid regex: regex parse error:\n  (abc\n  ^\nerror: unclosed group",
            "unclosed group",
        ),
        (
            "  ! [rejected] main -> main (fetch first)\nerror: failed to push some refs to 'remote'\nExit code: 1",
            "! [rejected] main -> main (fetch first)",
        ),
        (
            "not ok 2 - updates\n   error: |-\n     Expected data to be valid\nExit code: 1",
            "Expected data to be valid",
        ),
        (
            "test foo::update ... FAILED\nerror: test failed, to rerun pass --lib\nExit code: 101",
            "test foo::update ... FAILED",
        ),
        (
            "thread 'test' panicked at src/lib.rs:4:2:\ntest result: FAILED. 1 failed",
            "thread 'test' panicked at src/lib.rs:4:2:",
        ),
    ] {
        assert_eq!(
            concise_tool_error_summary(input).as_deref(),
            Some(expected),
            "{input}"
        );
    }
}

#[test]
fn supplemental_diagnostics_require_independent_evidence_of_failure() {
    for cause in [
        "bash: line 2: tool-x: command not found",
        "ls: cannot access 'missing': No such file or directory",
        "rg: src/文件.rs: No such file or directory (os error 2)",
        "demo.c:5:6: error: unknown identifier",
        "file.lean:10:2: error(check): unknown identifier",
        "ssh: connect to host example.test port 22: Connection refused",
        "Cancelled by user",
    ] {
        let preview = format!("warning: unrelated\n    error: None,\n[stderr] {cause}\n");
        assert_eq!(parse_tool_failure(&preview), None, "{cause}");
        assert_eq!(parse_known_tool_failure(&preview).unwrap().reason, cause);
        for output in [
            format!("{preview}\nExit code: 2"),
            format!(
                "[task id · status: failed · exit: 2 · error: Command exited with code 2]\n{preview}"
            ),
            format!("Status: failed\nError: Command exited with code 2\n{preview}"),
        ] {
            assert_eq!(
                parse_tool_failure(&output),
                Some(ToolFailureSummary {
                    reason: cause.into(),
                    exit_code: Some(2)
                }),
                "{output}"
            );
        }
    }
    for (input, expected) in [
        (
            "Status: failed\nExit code: 1\nError: Command exited with code 1",
            "exit 1",
        ),
        (
            "Traceback (most recent call last):\n  File \"t.py\", line 3\nAssertionError\nExit code: 1",
            "AssertionError: File \"t.py\", line 3",
        ),
        (
            "--- Command timed out after 2s ---\nExit code: 124",
            "Command timed out after 2s",
        ),
        (
            "warning: unable to read config\n\nincidental stdout\nExit code: 42",
            "exit 42",
        ),
    ] {
        assert_eq!(
            concise_tool_error_summary(input).as_deref(),
            Some(expected),
            "{input}"
        );
    }
}
