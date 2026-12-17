//! Corroborating details for failed builds. A short `bg wait` tail often
//! starts *after* rustc's diagnostic or the test panic. Never use these
//! fragments alone as proof that the command failed.

#[derive(Default)]
pub(super) struct BuildTail<'a> {
    previous: &'a str,
    test: Option<&'a str>,
    package: Option<&'a str>,
    rust_error: Option<&'a str>,
    verdict: Option<&'a str>,
    log: Option<&'a str>,
    format_diff: Option<&'a str>,
}

fn test_name(s: &str) -> bool {
    s.split("::")
        .all(|part| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_'))
}

/// Only display a build ID from the runner's own `more` footer. Don't turn
/// arbitrary output or the original command line into a suggested command.
fn log_id(line: &str) -> Option<&str> {
    let rest = line
        .strip_prefix("more")?
        .trim_start()
        .strip_prefix("`justrust log ")?;
    let (id, _) = rest.split_once("` full output")?;
    let (date, rest) = id.split_once('-')?;
    let (time, pid) = rest.split_once('-')?;
    (date.len() == 8
        && time.len() == 9
        && (1..=10).contains(&pid.len())
        && [date, time, pid]
            .iter()
            .all(|s| s.bytes().all(|b| b.is_ascii_digit())))
    .then_some(id)
}

impl<'a> BuildTail<'a> {
    pub(super) fn observe(&mut self, line: &'a str) {
        if self.previous == "failures:" && test_name(line) {
            self.test.get_or_insert(line);
        } else if line.starts_with("test result: FAILED")
            && self.previous.contains("::")
            && test_name(self.previous)
        {
            // A truncated list can lose the `failures:` label. Require a
            // qualified test name immediately before the libtest verdict.
            self.test.get_or_insert(self.previous);
        } else if let Some(rest) = line.strip_prefix("could not compile `")
            && let Some((name, _)) = rest.split_once('`')
            && !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
        {
            self.package.get_or_insert(name);
        } else if line.starts_with("For more information about ")
            && let Some((_, rest)) = line.split_once("error, try `rustc --explain E")
            && let Some(number) = rest.strip_suffix("`.")
            && number.len() == 4
            && number.bytes().all(|b| b.is_ascii_digit())
        {
            self.rust_error.get_or_insert(number);
        } else if let Some(location) = line
            .strip_prefix("Diff in ")
            .and_then(|s| s.strip_suffix(':'))
            && let Some((path, row)) = location.rsplit_once(':')
            && path.ends_with(".rs")
            && row.parse::<usize>().is_ok()
        {
            self.format_diff.get_or_insert(location);
        } else if line.starts_with("justrust: FAILED") {
            self.verdict = Some(line);
            self.log = None;
        } else if line.starts_with("justrust: ok") {
            self.verdict = None;
        } else if self.verdict.is_some()
            && let Some(id) = log_id(line)
        {
            self.log = Some(id);
        }
        self.previous = line;
    }

    pub(super) fn reason(self) -> Option<String> {
        if let Some(test) = self.test {
            return Some(format!("test failed: {test}"));
        }
        if let Some(number) = self.rust_error {
            return Some(match self.package {
                Some(name) => format!("[E{number}] could not compile `{name}`"),
                None => format!("rustc --explain E{number}"),
            });
        }
        if let Some(location) = self.format_diff {
            return Some(format!("formatting differs: {location}"));
        }
        let verdict = self.verdict?;
        // Preserve more informative verdicts like a killed compiler, an
        // interrupted run or an environmental failure instead of its log ID.
        let id = self.log?;
        if verdict.starts_with("justrust: FAILED to compile (") && !verdict.contains("[not ") {
            return Some(match self.package {
                Some(name) => format!("`{name}` failed to compile · justrust log {id}"),
                None => format!("compile failed · justrust log {id}"),
            });
        }
        if let Some((failed, _)) = verdict
            .strip_prefix("justrust: FAILED: ")
            .and_then(|v| v.split_once(" of "))
            && verdict.contains(" tests failed")
            && let Ok(count) = failed.parse::<usize>()
        {
            return Some(format!(
                "{count} test{} failed · justrust log {id}",
                if count == 1 { "" } else { "s" }
            ));
        }
        let (code, _) = verdict
            .strip_prefix("justrust: FAILED (exit ")?
            .split_once(") in ")?;
        let code = super::parse_status(code)?;
        Some(format!("exit {code} · justrust log {id}"))
    }
}

pub(super) fn remote_cause(line: &str) -> Option<String> {
    let detail = line
        .strip_prefix("justrust: remote build failed: ")
        .or_else(|| line.strip_prefix("justrust: remote required, refusing local fallback: "))?;
    let cause = detail
        .strip_prefix("remote build failed mid-run: ")
        .unwrap_or(detail);
    (!cause.is_empty()).then(|| format!("remote build: {cause}"))
}
