use jcode_command_risk::Token;

/// The risk tokenizer understands quoted separators, but isn't a shell. Don't
/// infer which command ran through control flow, comments or redirections.
fn final_command(command: &str) -> Option<Vec<Token>> {
    if command.contains(['#', '`', '<', '>']) {
        return None;
    }
    let mut tokens =
        jcode_command_risk::tokenize(command.trim_end_matches([';', ' ', '\t', '\n', '\r']));
    let mut last = 0;
    for (index, token) in tokens.iter().enumerate() {
        if token.is_operator {
            match token.text.as_str() {
                ";" | "\n" | "|" => last = index + 1,
                // The final command may never have run, or may be a subshell.
                _ => return None,
            }
        } else if matches!(
            token.text.as_str(),
            "set" | "!" | "exit" | "return" | "exec"
        ) && index == last
        {
            return None;
        }
    }
    tokens.drain(..last);
    Some(tokens)
}

/// A successful inspection can print a whole failing run. Bash appends a
/// nonzero footer on failure but often prints no success footer at all.
pub(super) fn prints_data(command: &str) -> bool {
    let Some(tokens) = final_command(command) else {
        return false;
    };
    let Some((program, args)) = tokens.split_first() else {
        return false;
    };
    match program.basename().as_str() {
        "cat" | "head" | "tail" | "sed" | "rg" | "grep" | "egrep" | "fgrep" | "echo" | "printf"
        | "cut" | "sort" | "less" | "bat" => true,
        "git" => args.first().is_some_and(|arg| {
            matches!(
                arg.text.as_str(),
                "log" | "show" | "diff" | "grep" | "blame"
            )
        }),
        _ => false,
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
        ("git", 1) if args.first()?.text == "grep" => Some("no matches"),
        ("pgrep", 1) => Some("no matching process"),
        ("which", 1) => Some("command not found on PATH"),
        ("test" | "[" | "[[", 1) => Some("condition was false"),
        ("diff" | "cmp", 1) => Some("files differ"),
        ("git", 1)
            if args.first()?.text == "diff"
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
fn quiet_exit_hints_require_unambiguous_command_and_status() {
    for command in [
        "rg -n 'foo|bar' src",
        "cat a; /usr/bin/grep -q 'a;b' b",
        "git grep foo",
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
