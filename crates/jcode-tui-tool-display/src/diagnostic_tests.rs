use super::*;
use serde_json::json;

#[test]
fn remote_tool_labels_do_not_change_the_receipt_outcome() {
    let input = json!({"command":"cat build.log"});
    for (name, receipt, expected) in [
        (
            "bg",
            "Background task finished.\n\nTask: x\nStatus: completed\nExit code: 0\nOutput preview:\n```text\nerror: printed by a test\n```",
            None,
        ),
        (
            "bg",
            "[task x · status: completed · exit: 0]\n[stderr] fatal: from log",
            None,
        ),
        (
            "swarm",
            "Await satisfied.\n  ✗ previous worker (stopped)",
            None,
        ),
        (
            "session_search",
            "## Found 2 results for 'x'\nExit code: 1\nmore matches",
            None,
        ),
        (
            "webfetch",
            "Fetched https://example.test\nError: shown in documentation",
            None,
        ),
        (
            "bash",
            "Error: permission denied",
            Some("permission denied"),
        ),
        (
            "bg",
            "[task x · status: failed · exit: 2 · error: bad path]",
            Some("bad path"),
        ),
        (
            "bg",
            "Background task finished.\n\nTask: x\nStatus: completed\nExit code: 0\nOutput preview:\n```text\nls: missing: No such file or directory\nExit code: 2\n```",
            Some("ls: missing: No such file or directory"),
        ),
    ] {
        for prefix in [
            String::new(),
            format!("[{name}] "),
            format!("[{name}] [tool timing: duration=1ms] "),
            format!("[tool timing: duration=1ms] [{name}] "),
        ] {
            let raw = format!("{prefix}{receipt}");
            assert_eq!(
                failure_reason_for_call(name, &input, &raw).as_deref(),
                expected,
                "{raw}"
            );
        }
    }
}

#[test]
fn empty_and_multiline_error_wrappers_never_render_as_success() {
    for (raw, expected) in [
        ("Error: [read] Error:", "No diagnostic captured"),
        ("Error:\n\nPermission denied", "Permission denied"),
        (
            "Error: [read] Error:\nmissing required field",
            "missing required field",
        ),
        ("[Error] permission denied", "permission denied"),
    ] {
        assert_eq!(
            failure_reason_for_call("read", &json!(null), raw).as_deref(),
            Some(expected),
            "{raw}"
        );
    }
}

#[test]
fn printed_exits_are_not_the_outcome_of_an_inspection() {
    let input = json!({"command":"cat build.log"});
    for prior in ["log", "old run\nExit code: 1"] {
        let output = format!("{prior}\n\nFile diff:\n```diff\n+unfinished\n\nExit code: 2");
        assert_eq!(
            failure_reason_for_call("bash", &input, &output).as_deref(),
            Some("exit 2")
        );
    }
    assert_eq!(
        failure_reason_for_call(
            "bash",
            &json!({"command":"rg clue"}),
            "Exit code: 1\nold run"
        ),
        None
    );
    for output in [
        "Status: failed\nerror: logged failure\n--- Command finished with exit code: 0 ---",
        "Error:\nExit code: 0",
        "[Error] printed by the test\nExit code: 0",
        "old run\nExit code: 1\nmore log entries",
        "old run\n[stderr] fatal: saved log entry\nExit code: 1\nmore log entries",
    ] {
        assert_eq!(
            failure_reason_for_call("bash", &input, output),
            None,
            "{output}"
        );
    }
    assert_eq!(
        failure_reason_for_call(
            "bash",
            &input,
            "old run\nExit code: 1\nmore entries\n\nExit code: 2"
        )
        .as_deref(),
        Some("exit 2")
    );
}

#[test]
fn background_inspections_distinguish_terminal_failures_and_missing_receipts() {
    let input = json!({});
    let mixed = "Multi-task wait returned: all_finished\nMode: all\n\n- one · read · completed\n- two · build · failed\n";
    assert_eq!(
        failure_reason_for_call("bg", &input, mixed).as_deref(),
        Some("1 of 2 background tasks failed")
    );
    assert_eq!(
        failure_reason_for_call("bg", &input, &mixed.replace(" · failed", " · running")),
        None
    );
    assert_eq!(failure_reason_for_call("read", &input, mixed), None);
    let unknown = "Task: x\nStatus: unknown (no receipt). The command may have completed. Check the workspace and logs. Do not rerun it automatically.\n";
    for prefix in ["", "Error: [bg] ", "Task: y\nStatus: completed\n\n---\n"] {
        assert_eq!(
            failure_reason_for_call("bg", &input, &format!("{prefix}{unknown}")).as_deref(),
            Some("No receipt: verify the outcome before retrying")
        );
    }
    for prefix in [
        "[task x · status: completed · exit: 0]\n\n",
        "Task: y\nStatus: completed\nOutput preview:\n```text\n",
    ] {
        assert_eq!(
            failure_reason_for_call("bg", &input, &format!("{prefix}{unknown}")),
            None
        );
    }
}

#[test]
fn invalid_null_hints_require_a_matching_tool_field_and_error() {
    let error = "Error: invalid type: null, expected a boolean";
    let nested = json!({"edits": [
        {"replace_all": false}, {"replace_all": null, "old_string": "private text"},
        {"replace_all": null}
    ]});
    assert_eq!(
        failure_reason_for_call("functions.file_edit", &nested, error).as_deref(),
        Some("Edit 2: replace_all must be true or false, not null")
    );
    assert_eq!(
        failure_reason_for_call("Edit", &json!({"replace_all": null}), error).as_deref(),
        Some("replace_all must be true or false, not null")
    );
    assert_eq!(
        failure_reason_for_call(
            "schedule",
            &json!({"relevant_files": null}),
            "Error: invalid type: null, expected a sequence"
        )
        .as_deref(),
        Some("relevant_files must be a list, not null (use [] for none)")
    );
    for (name, input) in [
        ("edit", json!({"edits": [{}]})),
        ("edit", json!({"replace_all": true})),
        ("bash", nested.clone()),
    ] {
        assert_eq!(
            failure_reason_for_call(name, &input, error).as_deref(),
            Some("invalid type: null, expected a boolean")
        );
    }
    assert_eq!(
        failure_reason_for_call("edit", &nested, "Error: File not found").as_deref(),
        Some("File not found")
    );
    assert_eq!(
        failure_reason_for_call("edit", &nested, "Edited a.rs"),
        None
    );
}

#[test]
fn inspection_tools_do_not_inherit_a_printed_failure() {
    let log = "build log\nthread 'check' panicked at lib.rs:5:3:\nassertion failed: available";
    for (name, command) in [
        ("functions.bash", Some("cat build.log")),
        ("shell_exec", Some("git show HEAD:build.log")),
        ("bash", Some("git -C repo diff | tail")),
        ("bash", Some("cd src && cat test.log | nl | sed -n '3,9p'")),
        ("bash", Some("journalctl -n 10 | grep error || true")),
        ("read", None),
        ("agentgrep", None),
    ] {
        let input = json!({"command": command});
        assert_eq!(failure_reason_for_call(name, &input, log), None);
        assert_eq!(
            failure_reason_for_call(
                name,
                &input,
                "[tool timing: duration=3ms] Error: permission denied"
            )
            .as_deref(),
            Some("permission denied")
        );
    }
    for command in [
        "cargo test",
        "cd repo && cargo test | tail",
        "git pull | tail",
    ] {
        assert!(failure_reason_for_call("bash", &json!({"command":command}), log).is_some());
    }
    assert_eq!(
        failure_reason_for_call("Bash", &json!({"command":"rg sample"}), "Exit code: 1").as_deref(),
        Some("no matches · exit 1")
    );
    assert_eq!(
        failure_reason_for_call(
            "bash",
            &json!({"command":"cat file"}),
            "cat: file: Permission denied\nExit code: 1"
        )
        .as_deref(),
        Some("cat: file: Permission denied")
    );
    assert_eq!(
        failure_reason_for_call(
            "bash",
            &json!({"command":"false && rg foo"}),
            "Exit code: 1"
        )
        .as_deref(),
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

#[test]
fn failed_build_tails_preserve_the_best_remaining_evidence() {
    for (tail, expected) in [
        (
            "failures:\n\n    parser::handles_空\n    other::test\n\ntest result: FAILED. 2 failed",
            "test failed: parser::handles_空",
        ),
        (
            "[stderr]     parser::clipped\n[stderr]\n[stderr] test result: FAILED. 1 failed",
            "test failed: parser::clipped",
        ),
        (
            "[stderr] For more information about this error, try `rustc --explain E0308`.\n[stderr] error: could not compile `demo-app` due to 1 previous error\njustrust: FAILED to compile (1 error) in 2.0s",
            "[E0308] could not compile `demo-app`",
        ),
        (
            "justrust: remote build failed: remote build failed mid-run: disk full: build not started",
            "remote build: disk full: build not started",
        ),
        (
            "justrust: remote required, refusing local fallback: connection timed out",
            "remote build: connection timed out",
        ),
        (
            "Diff in src/文件.rs:17:\n- old\n+ new",
            "formatting differs: src/文件.rs:17",
        ),
        (
            "error: linking with `cc` failed: exit status: 1\n  = note: rust-lld: error: undefined symbol: demo",
            "rust-lld: error: undefined symbol: demo",
        ),
        (
            "fatal: invalid repository\nsubprocess.CalledProcessError: Command ['git', 'private-arg'] returned non-zero exit status 128.",
            "invalid repository",
        ),
        (
            "Traceback (most recent call last):\n  File \"runner.py\", line 2\nsubprocess.CalledProcessError: Command ['tool', 'private-arg'] returned non-zero exit status 2.",
            "subprocess exited with status 2",
        ),
    ] {
        assert_eq!(parse_known_tool_failure(tail).unwrap().reason, expected);
        let receipt = format!(
            "[tool timing: duration=2s] Background task finished.\n\nTask: t\nStatus: failed\nExit code: 1\nOutput preview:\n```text\n{tail}\n```"
        );
        assert_eq!(
            concise_tool_error_summary(&receipt).as_deref(),
            Some(expected)
        );
        assert_eq!(parse_tool_failure(&format!("{tail}\nExit code: 0")), None);
    }
}

#[test]
fn build_log_links_require_a_matching_failure_and_a_well_formed_id() {
    let lines = "justrust: FAILED (exit 101) in 2.5s\n  more    `justrust log 20260101-121212123-1234` full output";
    assert_eq!(parse_tool_failure(lines), None);
    assert_eq!(
        parse_known_tool_failure(lines).unwrap().reason,
        "exit 101 · justrust log 20260101-121212123-1234"
    );
    let compile = lines.replace("(exit 101)", "to compile (2 errors)");
    assert_eq!(
        parse_known_tool_failure(&compile).unwrap().reason,
        "compile failed · justrust log 20260101-121212123-1234"
    );
    let compiler = format!("error[E0123]: actual compiler error\n{compile}");
    assert_eq!(
        parse_known_tool_failure(&compiler).unwrap().reason,
        "[E0123]: actual compiler error"
    );
    for text in [
        lines.replace("1234`", "1234; arbitrary`"),
        lines.replace("1234`", "1234 --other`"),
        lines.replace("(exit 101)", "(exit 101) [interrupted]"),
        lines.replace("  more", "justrust: ok in 1s\n  more"),
    ] {
        assert!(
            !parse_known_tool_failure(&text)
                .unwrap()
                .reason
                .contains("justrust log")
        );
    }
}

#[test]
fn timed_successful_task_receipts_do_not_inherit_quoted_errors() {
    for receipt in [
        "[tool timing: duration=10ms] [task x · status: completed · exit: 0]\n\n[stderr] error: example",
        "[tool timing: duration=10ms]\nBackground task finished.\nTask: t\nStatus: completed\nExit code: 0\nOutput preview:\n```text\nStatus: failed\nerror: from another task\n```",
    ] {
        assert_eq!(parse_tool_failure(receipt), None);
    }
    let adopted = "[tool timing: duration=10ms] Background task finished.\nTask: t\nStatus: completed\nExit code: 0\nOutput preview:\n```text\nExit code: 2\n\nNote: this command edits files in place.\n```";
    assert_eq!(
        concise_tool_error_summary(adopted).as_deref(),
        Some("exit 2")
    );
}
