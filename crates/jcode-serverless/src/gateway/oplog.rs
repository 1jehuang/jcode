//! In-memory operator log: the gateway's recent stderr lines, served to
//! admins over `GET /v1/admin/logs` so diagnosing production does not need
//! host (AWS/SSH) access. Lines are redacted and bounded. Nothing is persisted.

use std::collections::VecDeque;
use std::sync::Mutex;

const MAX_LINES: usize = 2000;
const MAX_LINE_BYTES: usize = 2000;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct LogLine {
    /// Monotonic per-process sequence number, for `?after=` polling.
    pub seq: u64,
    pub at_unix_s: u64,
    pub line: String,
}

struct Ring {
    next_seq: u64,
    lines: VecDeque<LogLine>,
}

static RING: Mutex<Ring> = Mutex::new(Ring {
    next_seq: 1,
    lines: VecDeque::new(),
});

/// Redact before writing either stderr (journal) or the admin API ring.
pub fn log(line: impl Into<String>) {
    let mut line = redact(&line.into());
    eprintln!("{line}");
    if line.len() > MAX_LINE_BYTES {
        let mut end = MAX_LINE_BYTES;
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
        line.push('…');
    }
    let at_unix_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
    let seq = ring.next_seq;
    ring.next_seq += 1;
    if ring.lines.len() >= MAX_LINES {
        ring.lines.pop_front();
    }
    ring.lines.push_back(LogLine {
        seq,
        at_unix_s,
        line,
    });
}

/// Lines with `seq > after`, newest last, at most `limit`.
pub fn tail(after: u64, limit: usize) -> Vec<LogLine> {
    let ring = RING.lock().unwrap_or_else(|e| e.into_inner());
    let matching: Vec<&LogLine> = ring.lines.iter().filter(|l| l.seq > after).collect();
    let skip = matching.len().saturating_sub(limit);
    matching.into_iter().skip(skip).cloned().collect()
}

/// Parse `after` and `limit` from a raw query string.
pub fn parse_query(query: &str) -> (u64, usize) {
    let (mut after, mut limit) = (0, 500);
    for pair in query.split('&') {
        match pair.split_once('=') {
            Some(("after", v)) => after = v.parse().unwrap_or(0),
            Some(("limit", v)) => limit = v.parse().unwrap_or(500),
            _ => {}
        }
    }
    (after, limit.clamp(1, MAX_LINES))
}

fn redact(line: &str) -> String {
    let line = jcode_provider_metadata::redact_key_tokens(line);
    let mut out = Vec::new();
    let mut hide_next = false;
    for word in line.split(' ') {
        if hide_next {
            out.push("<redacted>");
            hide_next = false;
            continue;
        }
        let lower = word.to_ascii_lowercase();
        if lower == "bearer" {
            out.push(word);
            hide_next = true;
        } else if ["sk-", "sk_", "jck_", "eyj", "ghp_", "xoxb-"]
            .iter()
            .any(|p| lower.trim_start_matches(['"', '\'', '(']).starts_with(p))
        {
            out.push("<redacted>");
        } else {
            out.push(word);
        }
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_and_tails_in_order() {
        log("gateway turn failed: key sk-abc Bearer xyz ok");
        let lines = tail(0, MAX_LINES);
        let ours = lines
            .iter()
            .find(|l| l.line.starts_with("gateway turn failed: key"))
            .unwrap();
        assert_eq!(
            ours.line,
            "gateway turn failed: key <redacted> Bearer <redacted> ok"
        );
        assert!(tail(ours.seq, MAX_LINES).iter().all(|l| l.seq > ours.seq));
        assert_eq!(parse_query("after=5&limit=0"), (5, 1));
    }
}
