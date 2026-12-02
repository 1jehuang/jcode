// Purpose: Filter cloud command stderr into literal failure details for display.
/// Keep remote diagnostics literal so Markdown cannot fold their newlines.
pub(super) fn cloud_failure_details(stderr: &str) -> String {
    stderr
        .lines()
        .filter(|line| {
            let line = line.trim();
            !line.starts_with("[cloud ")
                && !line.starts_with(
                    "** WARNING: connection is not using a post-quantum key exchange algorithm.",
                )
                && !line.starts_with(
                    "** This session may be vulnerable to \"store now, decrypt later\" attacks.",
                )
                && !(line.starts_with("** The server may need to be upgraded.")
                    && line.contains("openssh.com/pq.html"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn cloud_failure_reason(details: &str) -> &str {
    // Remote commands often wrap the useful cause in another Error line.
    details
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("Error: "))
        .or_else(|| details.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or("No error details were returned by the cloud command.")
}
