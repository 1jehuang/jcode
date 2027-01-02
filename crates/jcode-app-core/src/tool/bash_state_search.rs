//! Keep accidental full-state walks out of Bash. This is not a shell sandbox.

use std::path::{Path, PathBuf};

pub(super) fn ensure_bounded(command: &str, cwd: Option<&Path>) -> anyhow::Result<()> {
    if !command.contains("grep") && !command.contains("rg") {
        return Ok(());
    }

    // The tokenizer leaves shell variables unexpanded. Also recognize literal
    // absolute paths, including installations with a non-default state home.
    let mut roots = Vec::new();
    let homes = ["~", "$HOME", "${HOME}"].map(PathBuf::from);
    for home in homes.into_iter().chain(jcode_env::home_dir()) {
        roots.extend([home.join(".jcode"), home.join(".codex")]);
    }
    for key in ["JCODE_HOME", "CODEX_HOME"] {
        roots.push(format!("${key}").into());
        roots.push(format!("${{{key}}}").into());
        if let Some(path) = jcode_env::var_os(key).filter(|v| !v.is_empty()) {
            roots.push(path.into());
        }
    }
    let broad = |path: &Path| {
        roots.iter().any(|root| {
            path.strip_prefix(root).is_ok_and(|suffix| {
                suffix.as_os_str().is_empty()
                    || matches!(
                        suffix.to_str(),
                        Some("log" | "logs" | "sessions" | "archived_sessions")
                    )
            })
        })
    };
    let is_target = |word: &str| {
        let path = Path::new(word.strip_suffix("/*").unwrap_or(word));
        broad(path) || (path.is_relative() && cwd.is_some_and(|dir| broad(&dir.join(path))))
    };
    anyhow::ensure!(
        !searches_state(command, &is_target, false),
        "Refused recursive grep/rg over Jcode or Codex state, logs, or sessions: a full walk can \
         exhaust memory. Search a specific file, use `tail -n 200 FILE | grep PATTERN`, \
         `session_search`, or AgentGrep with a narrow path."
    );
    Ok(())
}

fn searches_state(command: &str, is_target: &impl Fn(&str) -> bool, nested: bool) -> bool {
    let tokens = jcode_command_risk::tokenize(command);
    let mut pipe = false;
    tokens.split_inclusive(|t| t.is_operator).any(|segment| {
        let piped = pipe;
        pipe = segment
            .last()
            .is_some_and(|t| t.is_operator && t.text == "|");
        let mut words = segment
            .iter()
            .filter(|t| !t.is_operator && !t.is_truncating_redirect_target)
            .map(|t| t.text.as_str())
            .peekable();
        while let Some(word) = words.next() {
            if word.contains('=') {
                continue; // leading environment assignment
            }
            let program = word.rsplit('/').next().unwrap_or(word);
            match program {
                "grep" | "rg" => return recursive_search(program == "rg", words, is_target, piped),
                "sh" | "bash" if !nested => {
                    return matches!(words.next(), Some("-c" | "-lc"))
                        && words
                            .next()
                            .is_some_and(|script| searches_state(script, is_target, true));
                }
                "command" if matches!(words.peek(), Some(&"-v" | &"-V")) => return false,
                "env" | "command" | "time" | "exec" | "nohup" | "sudo" | "timeout" => {
                    while words.next_if(|w| w.starts_with('-')).is_some() {}
                    if program == "timeout" {
                        words.next(); // duration
                    }
                }
                _ => return false,
            }
        }
        false
    })
}

// -e, -f and rg --files make the first positional word a path rather than
// the pattern, even when the option comes after it. Skip option values too.
fn recursive_search<'a>(
    rg: bool,
    mut words: impl Iterator<Item = &'a str>,
    is_target: &impl Fn(&str) -> bool,
    piped: bool,
) -> bool {
    let mut recursive = rg;
    let mut options = true;
    let value_flags = if rg { "efABCmgGtrTjEdM" } else { "efABCmdD" };
    let mut first_operand = None;
    let mut first_is_path = false;
    let mut has_path = false;
    let mut state = false;
    while let Some(word) = words.next() {
        if options && word.starts_with("--") {
            let (name, value) = word
                .split_once('=')
                .map_or((word, None), |(k, v)| (k, Some(v)));
            match name {
                "--" => options = false,
                "--recursive" | "--dereference-recursive" => recursive = true,
                "--directories" if !rg => {
                    recursive = value.or_else(|| words.next()) == Some("recurse")
                }
                "--files" if rg => first_is_path = true,
                "--color" if !rg => (), // GNU grep accepts only --color=WHEN
                "--regexp" | "--file" | "--max-count" | "--context" | "--before-context"
                | "--after-context" | "--include" | "--exclude" | "--exclude-dir"
                | "--exclude-from" | "--binary-files" | "--devices" | "--label"
                | "--group-separator" | "--color" | "--colors" | "--glob" | "--glob-not"
                | "--iglob" | "--ignore-file" | "--type" | "--type-not" | "--type-add"
                | "--type-clear" | "--replace" | "--max-depth" | "--max-filesize"
                | "--max-columns" | "--threads" | "--encoding" | "--engine" | "--sort"
                | "--sortr" => {
                    first_is_path |= matches!(name, "--regexp" | "--file");
                    if value.is_none() {
                        words.next();
                    }
                }
                _ => (),
            }
        } else if options && word.starts_with('-') && word != "-" {
            let mut flags = word[1..].chars();
            while let Some(flag) = flags.next() {
                if !rg && matches!(flag, 'r' | 'R') {
                    recursive = true;
                }
                if value_flags.contains(flag) {
                    first_is_path |= matches!(flag, 'e' | 'f');
                    let value = if flags.as_str().is_empty() {
                        words.next()
                    } else {
                        Some(flags.as_str())
                    };
                    if !rg && flag == 'd' {
                        recursive = value == Some("recurse");
                    }
                    break; // the rest of the bundle belongs to this option
                }
            }
        } else if first_operand.is_none() {
            first_operand = Some(word);
        } else {
            has_path = true;
            state |= is_target(word);
        }
    }
    if first_is_path && let Some(word) = first_operand {
        has_path = true;
        state |= is_target(word);
    }
    recursive && (state || (!has_path && !(rg && piped) && is_target(".")))
}

#[cfg(test)]
mod tests {
    use super::ensure_bounded;

    #[test]
    fn refuses_recursive_root_operands() {
        // Classify only. Never execute these against the real home directories.
        for command in [
            "grep -Rin needle ~/.jcode ~/.codex 2>/dev/null | head -n 20",
            "grep -r needle ~/.codex/",
            "rg needle ~/.codex/log",
            "rg needle ~/.codex/archived_sessions",
            "grep --directories=recurse needle ~/.jcode/logs/",
            "rg needle ~/.codex/sessions",
            r#"LC_ALL=C /usr/bin/grep --recursive -- 'one|two' "$HOME/.jcode/logs""#,
            r#"printf ok && timeout 5s grep --dereference-recursive -e word "${HOME}/.codex/sessions""#,
            r#"env LANG=C command grep -nReword "$JCODE_HOME""#,
            r#"bash -lc 'rg --hidden -g "*.jsonl" needle "${JCODE_HOME}/sessions" | head'"#,
            r#"sh -c 'rg -e needle "$CODEX_HOME/logs"'"#,
            "rg ~/.codex/sessions --files",
            "rg --regexp=needle src ~/.jcode/*",
        ] {
            assert!(ensure_bounded(command, None).is_err(), "{command}");
        }
    }

    #[test]
    fn respects_working_directory_for_relative_and_implicit_searches() {
        let home = std::path::Path::new("$JCODE_HOME");
        for command in [
            "grep -r needle",
            "rg needle .",
            "rg --files",
            "rg needle logs",
        ] {
            assert!(ensure_bounded(command, Some(home)).is_err(), "{command}");
        }
        for command in [
            "rg needle skills",
            "grep -r needle logs/today.log",
            "rg -e needle config.toml",
            "tail -n 20 today.log | rg needle",
        ] {
            assert!(ensure_bounded(command, Some(home)).is_ok(), "{command}");
        }
    }

    #[test]
    fn leaves_patterns_files_and_scoped_searches_alone() {
        for command in [
            "grep -n needle ~/.jcode",
            "grep -eerror ~/.codex",
            "grep -R '~/.jcode' src",
            "grep -r -e ~/.codex src",
            "grep --recursive --exclude-dir .git -- ~/.jcode src",
            "rg --color never --glob '*.rs' '$JCODE_HOME' src",
            "rg --regexp ~/.jcode src",
            "rg --replace ~/.jcode needle src",
            "grep -r needle ~/.jcode/skills",
            "grep -R needle ~/.jcode/logs/server.log",
            "rg needle .jcode/skills ~/.jcode/logs/server.log ~/.codex/sessions/one.jsonl",
            "grep -R needle project/.jcode ~/.codex-backup",
            "tail -n 200 ~/.jcode/logs/server.log | grep needle",
            "echo 'grep -r needle ~/.jcode'",
            "cat <<'EOF'\nrg needle ~/.codex\nEOF",
            "command -v rg && rg needle src",
        ] {
            assert!(ensure_bounded(command, None).is_ok(), "{command}");
        }
    }
}
