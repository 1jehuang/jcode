/// Return (added, removed) lines confirmed by a successful file tool's output.
/// Callers must check success first. Inputs are proposals, not receipts, and
/// incomplete or ambiguous output must not be counted as a change.
pub fn confirmed_line_changes(name: &str, output: &str) -> Option<(usize, usize)> {
    let name = name.strip_prefix("functions.").unwrap_or(name);
    let receipt = match name {
        "edit" | "Edit" | "multiedit" | "MultiEdit" | "replace" | "file_edit" | "edit_file" => {
            output.starts_with("Edited ")
        }
        "write" | "Write" | "file_write" | "write_file" => {
            output.starts_with("Created ") || output.starts_with("Updated ")
        }
        "patch" | "Patch" | "apply_patch" | "ApplyPatch" => {
            output.starts_with("✓ ") || (output.starts_with("✗ ") && output.contains("\n✓ "))
        }
        _ => return None,
    };

    // Replayed cloud history may lack an error flag. Only trust a diff
    // appended to a known receipt, never one quoted in an error message.
    let diff = if receipt {
        output
            .split_once("\n\nFile diff:\n```diff\n")
            .map(|(_, d)| d)
    } else {
        output.strip_prefix("File diff:\n```diff\n")
    };
    // The whole-file diff wins even if the preview is truncated, shows just
    // one replacement or includes edits that ultimately canceled each other.
    let changes = if let Some(diff) = diff {
        unified(diff.trim_end().strip_suffix("\n```")?)?
    } else if output.starts_with("--- ") || output.starts_with("@@ -") {
        unified(output)?
    } else if receipt {
        numbered(output)?
    } else {
        return None;
    };
    (changes != (0, 0)).then_some(changes)
}

/// Consume the declared hunk lengths. This rejects incomplete results and
/// distinguishes +/- source lines that look like ---/+++ file headers.
fn unified(diff: &str) -> Option<(usize, usize)> {
    fn length(range: &str, sign: char) -> Option<usize> {
        let range = range.strip_prefix(sign)?;
        // Unified diffs may omit a count of one, but never the start line.
        let (start, count) = range.split_once(',').unwrap_or((range, "1"));
        match (start.parse::<usize>(), count.parse::<usize>()) {
            (Ok(_), Ok(count)) => Some(count),
            _ => None,
        }
    }

    let (mut added, mut removed) = (0, 0);
    let mut lines = diff
        .lines()
        .filter(|line| *line != "\\ No newline at end of file");
    while let Some(line) = lines.next() {
        if line.starts_with("--- ") {
            lines.next()?.strip_prefix("+++ ")?;
            continue;
        }
        let mut ranges = line.strip_prefix("@@ ")?.split_whitespace();
        let mut old = length(ranges.next()?, '-')?;
        let mut new = length(ranges.next()?, '+')?;
        if ranges.next()? != "@@" {
            return None;
        }
        while old > 0 || new > 0 {
            match lines.next()?.as_bytes().first()? {
                b'+' => {
                    new = new.checked_sub(1)?;
                    added += 1;
                }
                b'-' => {
                    old = old.checked_sub(1)?;
                    removed += 1;
                }
                b' ' => {
                    old = old.checked_sub(1)?;
                    new = new.checked_sub(1)?;
                }
                _ => return None,
            }
        }
    }
    Some((added, removed))
}

/// Older tools and the unified patch applier return numbered receipts only.
/// Exclude failed files, context excerpts and incomplete previews.
fn numbered(output: &str) -> Option<(usize, usize)> {
    let header = output.lines().next()?;
    // Unlike an overwrite, a new file's total is also its addition count.
    if header.starts_with("Created ")
        && let Some(prefix) = header.strip_suffix(" lines):")
        && let Some((_, lines)) = prefix.rsplit_once(" (")
    {
        // Never fall back to a partial preview if the declared size is invalid.
        let Ok(count) = lines.parse::<usize>() else {
            return None;
        };
        return Some((count, 0));
    }
    if header.starts_with("Edited ")
        && header.ends_with(" occurrence(s)")
        && !header.ends_with(": replaced 1 occurrence(s)")
    {
        // replace_all previews describe just one occurrence.
        return None;
    }
    let (mut added, mut removed) = (0, 0);
    let mut applied = true;
    for line in output.lines() {
        if line.starts_with("✓ ") || line.starts_with("✗ ") {
            applied = line.starts_with("✓ ");
            continue;
        }
        if !applied {
            continue;
        }
        if line.starts_with("Context after edit ") {
            break;
        }
        if matches!(line, "..." | "... (diff truncated)" | "… (truncated)")
            || line.starts_with("[Tool output truncated")
        {
            return None;
        }
        let digits = line.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            match &line.as_bytes()[digits..] {
                [b'+', b' ', ..] => added += 1,
                [b'-', b' ', ..] => removed += 1,
                _ => (),
            }
        }
    }
    // An unreadable preimage also produces an all-additions write preview.
    if header.starts_with("Updated ") && removed == 0 {
        return None;
    }
    Some((added, removed))
}

#[cfg(test)]
mod tests {
    use super::confirmed_line_changes;

    #[test]
    fn invalid_receipt_numbers_do_not_fall_back_to_preview_counts() {
        for range in ["x,1", "1,x", "1,1,1", "1,", "18446744073709551616,1"] {
            let output = format!("@@ -{range} +1 @@\n-old\n+new");
            assert_eq!(confirmed_line_changes("patch", &output), None, "{range}");
        }
        for size in ["many", "-1", "18446744073709551616"] {
            let output = format!("Created file ({size} lines):\n1+ preview");
            assert_eq!(confirmed_line_changes("write", &output), None, "{size}");
        }
    }

    #[test]
    fn authoritative_diff_beats_preview_and_ignores_headers_and_context() {
        let output = "✓ first: modified (2 hunks)\n1- old\n1+ new\n... (diff truncated)\n\n\
                      File diff:\n```diff\n--- a/first\n+++ b/first\n\
                      @@ -1,3 +1,4 @@\n -context\n--- deleted source\n+++ added source\n+\n +context\n\
                      @@ -20 +21 @@\n-🦀\n+界\n\\ No newline at end of file\n\
                      --- /dev/null\n+++ b/second\n@@ -0,0 +1,2 @@\n+one\n+two\n```\n";
        assert_eq!(
            confirmed_line_changes("functions.apply_patch", output),
            Some((5, 2))
        );
        let noop = "Edited f: applied 2 edits\n1- old\n1+ new\n\nFile diff:\n```diff\n--- a/f\n+++ b/f\n```";
        assert_eq!(confirmed_line_changes("Edit", noop), None);
        let raw = "--- a/old\n+++ /dev/null\n@@ -1 +0,0 @@\n-last";
        assert_eq!(confirmed_line_changes("patch", raw), Some((0, 1)));
        let error = format!("Error: could not edit\n\nFile diff:\n```diff\n{raw}\n```");
        assert_eq!(confirmed_line_changes("edit", &error), None);
    }

    #[test]
    fn numbered_receipts_ignore_failed_sections_context_and_incomplete_previews() {
        for (name, output, expected) in [
            (
                "edit",
                "Edited f: replaced 1 occurrence(s)\n42- old\n42+ new\n43+ more\n\nContext after edit (lines 40-50):\n99+ context",
                Some((2, 1)),
            ),
            (
                "MultiEdit",
                "Edited f: applied 2 edits\n  ✓ Edit 1: replaced 1 occurrence at line 2\n\nDiff:\n2- old\n3- second",
                Some((0, 2)),
            ),
            (
                "patch",
                "✓ a: created\n1+ yes\n✗ b: failed\n2- no\n✓ c: deleted\n1- yes",
                Some((1, 1)),
            ),
            (
                "edit",
                "Edited f: replaced 2 occurrence(s)\n1- old\n1+ new",
                None,
            ),
            ("edit", "Edited f\n1+ one\n… (truncated)", None),
            ("Write", "Created f (50 lines):\n1+ one\n...", Some((50, 0))),
            ("write", "Updated f (1 lines):\n1+ one", None),
            ("write", "Updated f (50 lines):\n1+ one\n...", None),
            (
                "apply_patch",
                "✓ f: created\n1+ one\n... (diff truncated)",
                None,
            ),
            ("apply_patch", "✗ f: missing\n1+ not applied", None),
            (
                "edit",
                "Edited f\n1+ old\n\nFile diff:\n```diff\n@@ -1 +1 @@\n-old\n+new\n… (truncated)",
                None,
            ),
            (
                "edit",
                "File diff:\n```diff\n@@ -1 +1,2 @@\n-old\n+new\n```",
                None,
            ),
            ("bash", "Edited f\n1+ source", None),
        ] {
            assert_eq!(
                confirmed_line_changes(name, output),
                expected,
                "{name}: {output}"
            );
        }
    }
}
