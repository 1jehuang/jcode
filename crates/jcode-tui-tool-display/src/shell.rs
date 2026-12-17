/// Some commands use a nonzero exit to communicate a normal negative result
/// and emit no diagnostic. Only explain it when the final command is clear.
/// Never echo arguments (which may contain private data) into the compact row.
pub fn shell_exit_hint(command: &str, code: i32) -> Option<&'static str> {
    if !matches!(code, 1 | 124) {
        return None;
    }
    let tokens =
        jcode_command_risk::tokenize(command.trim_end_matches([';', ' ', '\t', '\n', '\r']));
    let mut last = 0;
    for (index, token) in tokens.iter().enumerate() {
        if token.is_operator {
            match token.text.as_str() {
                ";" | "\n" | "|" => last = index + 1,
                // The final command may never have run, or may be a subshell.
                _ => return None,
            }
        } else if matches!(token.text.as_str(), "set" | "!" | "exit" | "return") && index == last {
            return None;
        }
    }
    let (program, args) = tokens.get(last..)?.split_first()?;
    let name = program.text.rsplit('/').next()?;
    match (name, code) {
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
