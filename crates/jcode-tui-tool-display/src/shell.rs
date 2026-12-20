use jcode_command_risk::Token;

/// The risk tokenizer understands quoted separators, but isn't a shell. Don't
/// infer which command ran through control flow, comments or redirections.
fn shell_tokens(command: &str) -> Option<Vec<Token>> {
    // Display compaction may have removed an entire trailing command.
    if command.ends_with('…') || command.contains(['#', '`', '<', '>']) {
        return None;
    }
    Some(jcode_command_risk::tokenize(
        command.trim_end_matches([';', ' ', '\t', '\n', '\r']),
    ))
}

fn changes_control_flow(token: &Token) -> bool {
    matches!(
        token.text.as_str(),
        "set" | "!" | "exit" | "return" | "exec"
    )
}

fn final_command(command: &str) -> Option<Vec<Token>> {
    let mut tokens = shell_tokens(command)?;
    let mut last = 0;
    for (index, token) in tokens.iter().enumerate() {
        if token.is_operator {
            match token.text.as_str() {
                ";" | "\n" | "|" => last = index + 1,
                // The final command may never have run, or may be a subshell.
                _ => return None,
            }
        } else if index == last && changes_control_flow(token) {
            return None;
        }
    }
    tokens.drain(..last);
    Some(tokens)
}

/// A successful inspection can print a whole failing run. Bash appends a
/// nonzero footer on failure but often prints no success footer at all.
pub(super) fn prints_data(command: &str) -> bool {
    let Some(tokens) = shell_tokens(command) else {
        return false;
    };
    // A directory guard is common. A build piped into tail is not a pure
    // inspection, however: without a terminal status its diagnostics matter.
    let mut start = 0;
    let mut inspection_pipeline = true;
    for (i, token) in tokens.iter().enumerate().filter(|(_, t)| t.is_operator) {
        let part = &tokens[start..i];
        match token.text.as_str() {
            "\n" if part.is_empty() => {}
            // A new, independent pipeline. Keep the older last-command rule
            // for scripts that prepare a workspace and then read a log.
            ";" | "\n" if !part.first().is_some_and(changes_control_flow) => {
                inspection_pipeline = true;
            }
            "&&" if part.first().is_some_and(|p| p.text == "cd") => {}
            "&&" | "|" => inspection_pipeline &= inspection(part),
            "||" if matches!(&tokens[i + 1..], [t] if t.text == "true") => {
                return inspection_pipeline && inspection(part);
            }
            _ => return false,
        }
        start = i + 1;
    }
    inspection_pipeline && inspection(&tokens[start..])
}

fn inspection(tokens: &[Token]) -> bool {
    let Some((program, args)) = tokens.split_first() else {
        return false;
    };
    match program.basename().as_str() {
        "cat" | "head" | "tail" | "sed" | "rg" | "grep" | "egrep" | "fgrep" | "echo" | "printf"
        | "cut" | "sort" | "less" | "bat" | "tr" | "nl" | "uniq" | "tac" | "wc" | "ls"
        | "journalctl" | "dmesg" | "strings" | "zcat" | "zgrep" | "ps" => true,
        "find" => !args.iter().any(|arg| {
            matches!(
                arg.text.as_str(),
                "-exec" | "-execdir" | "-ok" | "-okdir" | "-delete"
            )
        }),
        "git" => matches!(
            git_subcommand(args),
            Some("log" | "show" | "diff" | "grep" | "blame" | "status" | "ls-files")
        ),
        _ => false,
    }
}

fn git_subcommand(mut args: &[Token]) -> Option<&str> {
    loop {
        args = match args {
            [flag, _, rest @ ..] if flag.text == "-C" => rest,
            [flag, rest @ ..] if flag.text == "--no-pager" => rest,
            [subcommand, ..] => return Some(&subcommand.text),
            [] => return None,
        };
    }
}

/// Only explain a nonzero status when the command is unambiguous. Never echo
/// its arguments (which may contain private data) into the compact row.
pub(super) fn shell_exit_hint(command: &str, code: i32) -> Option<&'static str> {
    if !matches!(code, 1 | 124) {
        return None;
    }
    let tokens = final_command(command)?;
    let (program, args) = tokens.split_first()?;
    let name = program.text.rsplit('/').next()?;
    match (name, code) {
        ("rg", 1) if args.iter().any(|t| t.text == "--files") => Some("no matching files"),
        ("rg" | "grep" | "egrep" | "fgrep" | "git-grep", 1) => Some("no matches"),
        ("git", 1) if git_subcommand(args)? == "grep" => Some("no matches"),
        ("pgrep", 1) => Some("no matching process"),
        ("which", 1) => Some("command not found on PATH"),
        ("test" | "[" | "[[", 1) => Some("condition was false"),
        ("diff" | "cmp", 1) => Some("files differ"),
        ("git", 1)
            if git_subcommand(args)? == "diff"
                && args
                    .iter()
                    .any(|t| matches!(t.text.as_str(), "--quiet" | "--exit-code")) =>
        {
            Some("differences found")
        }
        ("timeout", 124) => Some("timed out"),
        _ => None,
    }
}

#[test]
fn guarded_inspections_do_not_mask_build_or_test_failures() {
    for command in [
        "cd 'a && b' && cat test.log",
        "pwd; cat test.log | head",
        "cd repo\n\ngit log | tail",
        "cd repo && rg failure | head",
        "git --no-pager -C repo status | head",
        "find . -name '*.rs' | sort | tail",
        "git show HEAD:file || true",
    ] {
        assert!(prints_data(command), "{command}");
        assert_eq!(shell_exit_hint(command, 1), None);
    }
    for command in [
        "cd repo && cargo test | tail",
        "cargo check | head",
        "find . -exec cargo check + | tail",
        "git -C repo pull | head",
        "set -e; false; cat output",
        "build || cat output",
        "cd x && rg clipped…",
    ] {
        assert!(!prints_data(command), "{command}");
    }
}

#[test]
fn quiet_exit_hints_require_unambiguous_command_and_status() {
    for command in [
        "rg -n 'foo|bar' src",
        "cat a; /usr/bin/grep -q 'a;b' b",
        "git grep foo",
        "git -C repo grep foo",
        "printf data | grep xyz",
    ] {
        assert_eq!(shell_exit_hint(command, 1), Some("no matches"), "{command}");
        assert_eq!(shell_exit_hint(command, 2), None);
    }
    for command in [
        "grep x | other",
        "false && rg foo",
        "! grep foo",
        "false # ; rg foo",
        "exec another; rg foo",
        "rg foo > output",
        "set -e; false; rg foo",
        "printf 'a; rg foo'",
        "cat <<'EOF'\nrg foo\nEOF",
        "script.sh",
    ] {
        assert_eq!(shell_exit_hint(command, 1), None, "{command}");
    }
    assert_eq!(shell_exit_hint("diff a b", 1), Some("files differ"));
    assert_eq!(shell_exit_hint("timeout 10 cmd", 124), Some("timed out"));
}
