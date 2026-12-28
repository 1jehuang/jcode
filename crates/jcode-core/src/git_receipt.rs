//! Evidence that a session created a commit, not just that it read a Git log.
//! Match a successful shell tool's creation command AND Git's bracketed receipt.

/// A command may use `git -C dir`, a chained shell or a batch of tools. Only
/// look at command text, never a tool's display label or the prompt.
pub fn creates_commit(command: &str) -> bool {
    command.split(['\n', ';', '|', '&']).any(|part| {
        let mut words = part.split_whitespace();
        words.any(|word| word == "git" || word.ends_with("/git"))
            && words
                .take(24)
                .any(|word| matches!(word, "commit" | "cherry-pick" | "revert" | "am"))
    })
}

/// The prefix is abbreviated according to the repository's core.abbrev.
/// Do not accept log lines, push ranges, arbitrary prose or a naked SHA.
pub fn hashes(output: &str) -> impl Iterator<Item = &str> {
    output.lines().filter_map(|line| {
        let (header, _) = line.trim_start().strip_prefix('[')?.split_once("] ")?;
        let (branch, hash) = header.rsplit_once(' ')?;
        let branch = branch.strip_suffix(" (root-commit)").unwrap_or(branch);
        if branch.is_empty()
            || (branch != "detached HEAD" && branch.contains(char::is_whitespace))
            || !(7..=64).contains(&hash.len())
            || !hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return None;
        }
        Some(hash)
    })
}

pub fn matches(receipt: &str, hash: &str) -> bool {
    receipt.len().min(hash.len()) >= 7 && (hash.starts_with(receipt) || receipt.starts_with(hash))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipts_do_not_mean_ahead_or_recent() {
        assert!(creates_commit(
            "git add a && git -C 'my project' commit -m ok"
        ));
        assert!(!creates_commit("git log --oneline; echo commit"));
        let output = "[topic/work (root-commit) 9876543] First\n[detached HEAD 1212121ab] Fix\n\
                      3adab82 Some other commit\n  1b0d262..fa902e1 main -> main\n\
                      [main bad] short\n[main 1abb434567ff] Subject";
        assert_eq!(
            hashes(output).collect::<Vec<_>>(),
            ["9876543", "1212121ab", "1abb434567ff"]
        );
        assert!(matches("9876543", "9876543af2"));
        assert!(matches("1abb434567ff", "1abb434567"));
        assert!(!matches("9876543", "9876544af2"));
    }
}
