//! Native tool-output folding for session history.
//!
//! Large tool results are folded once, at capture time (see
//! `agent::tools::cap_tool_output_for_history`), and the folded form is what
//! gets stored and resent on later turns, so provider prompt caches stay
//! valid. The original output is kept in a content-addressed ledger under
//! jcode's data dir and the model recovers it with the `fold_expand` tool.

use std::path::{Path, PathBuf};

/// Below this char count folding never runs.
const MIN_OUTPUT_CHARS: usize = 2000;
/// JSON arrays with at least this many items are sampled.
const JSON_ARRAY_MIN_ITEMS: usize = 30;
/// Kept at the head of a sampled JSON array before the evenly spaced picks.
const JSON_ARRAY_HEAD: usize = 10;
/// Total kept entries (head plus evenly spaced) when sampling an array.
const JSON_ARRAY_KEEP: usize = 20;
/// Consecutive identical-line runs of at least this count fold to one line.
const IDENTICAL_LINE_RUN_MIN: usize = 3;
/// Folded text must be under this fraction of the original bytes and tokens.
const MAX_FOLD_RATIO: f64 = 0.6;
/// Numeric rows this many MADs from the median are outliers and always kept.
const OUTLIER_MAD_FACTOR: f64 = 3.5;
/// Ledger cap before oldest entries get pruned.
const LEDGER_PRUNE_TRIGGER_BYTES: u64 = 256 * 1024 * 1024;
const LEDGER_PRUNE_TARGET_BYTES: u64 = 200 * 1024 * 1024;
/// Cap on content returned by `expand_ref`.
const EXPAND_CAP_BYTES: usize = 512 * 1024;
/// Secret-shaped keys that block a fold when paired with a 12+ char value.
const SECRET_KEY_FRAGMENTS: [&str; 7] = [
    "password",
    "secret",
    "token",
    "api_key",
    "auth",
    "credential",
    "bearer",
];
/// Two or fewer secret lines can be incidental; three means credentials.
const SECRET_BLOCK_MIN_LINES: usize = 3;

/// Result of folding a tool output for session history.
pub struct FoldedOutput {
    pub text: String,
    pub folded: bool,
    pub bytes_original: usize,
    pub bytes_folded: usize,
    pub ref_id: Option<String>,
}

/// Whether `features.output_folding` is on.
pub fn enabled() -> bool {
    crate::config::config().features.output_folding
}

/// Fold a tool output for history. Fail-closed: any error keeps the original.
pub fn fold_tool_output(tool_name: &str, output: &str, is_error: bool) -> FoldedOutput {
    let dir = match ledger_dir() {
        Some(dir) => dir,
        None => return untouched(output),
    };
    fold_with_ledger(&dir, tool_name, output, is_error)
}

/// Recover the original behind a ref id. `None` on unknown or malformed refs.
pub fn expand_ref(ref_id: &str) -> Option<String> {
    expand_ref_in(&ledger_dir()?, ref_id)
}

/// Core fold pipeline with an explicit ledger dir, so tests need no env.
fn fold_with_ledger(dir: &Path, tool_name: &str, output: &str, is_error: bool) -> FoldedOutput {
    let original_len = output.len();
    let give_up = || untouched(output);
    if is_error || output.chars().count() < MIN_OUTPUT_CHARS {
        return give_up();
    }
    // Credential-bearing output is never folded and never written to disk.
    if count_secret_shaped_lines(output) >= SECRET_BLOCK_MIN_LINES {
        return give_up();
    }
    let cleaned = strip_ansi_and_progress(output);
    let reduced = reduce_text(&cleaned);
    if !should_ship(&cleaned, &reduced) {
        return give_up();
    }
    let Some(ref_id) = store_original(dir, output) else {
        return give_up();
    };
    let text = format!(
        "{reduced}\n[folded {ref_id} (original {original_len} bytes). Use the fold_expand tool \
         with ref {ref_id} to recover the full output.]"
    );
    let bytes_folded = text.len();
    crate::logging::info(&format!(
        "folded tool `{}` output: {} -> {} bytes",
        tool_name, original_len, bytes_folded
    ));
    FoldedOutput {
        text,
        folded: true,
        bytes_original: original_len,
        bytes_folded,
        ref_id: Some(ref_id),
    }
}

fn untouched(output: &str) -> FoldedOutput {
    FoldedOutput {
        text: output.to_string(),
        folded: false,
        bytes_original: output.len(),
        bytes_folded: output.len(),
        ref_id: None,
    }
}

/// Approximate token count; fold must save tokens, not just bytes.
fn est_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

/// Ship only folds that win on both bytes and estimated tokens.
fn should_ship(cleaned: &str, reduced: &str) -> bool {
    (reduced.len() as f64) < (cleaned.len() as f64) * MAX_FOLD_RATIO
        && est_tokens(reduced) < est_tokens(cleaned)
}

/// Count lines shaped like credentials (KEY=VALUE or JSON "key": "value").
fn count_secret_shaped_lines(text: &str) -> usize {
    let mut count = 0;
    for line in text.lines() {
        if let Some((key, value)) = parse_shaped_pair(line) {
            if is_secret_key(key) && value.chars().count() >= 12 {
                count += 1;
            }
        }
    }
    count
}

/// Split a line into key/value for KEY=VALUE or JSON "key": "value" shapes.
fn parse_shaped_pair(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if let Some((key, value)) = line.split_once('=') {
        return Some((key.trim(), value.trim().trim_matches('"')));
    }
    let Some((key, value)) = line.split_once(':') else {
        return None;
    };
    let key = key.trim().trim_start_matches('"').trim_end_matches('"');
    let value = value.trim().trim_start_matches('"').trim_end_matches('"');
    Some((key, value))
}

fn is_secret_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    SECRET_KEY_FRAGMENTS.iter().any(|frag| key.contains(frag))
}

fn expand_ref_in(base: &Path, ref_id: &str) -> Option<String> {
    if !valid_ref_id(ref_id) {
        return None;
    }
    let content = std::fs::read(base.join(ref_id)).ok()?;
    if content.len() <= EXPAND_CAP_BYTES {
        return String::from_utf8(content).ok();
    }
    let mut bytes = content;
    bytes.truncate(EXPAND_CAP_BYTES);
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Some(format!(
        "{text}\n[fold_expand output truncated at {EXPAND_CAP_BYTES} bytes; the ledger \
         entry is larger.]"
    ))
}

/// Ref ids are `<16 hex>-<digits>.txt`, nothing else.
fn valid_ref_id(ref_id: &str) -> bool {
    let Some((hash, rest)) = ref_id.split_once('-') else {
        return false;
    };
    let Some((len, ext)) = rest.split_once('.') else {
        return false;
    };
    hash.len() == 16
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
        && !len.is_empty()
        && len.bytes().all(|b| b.is_ascii_digit())
        && ext == "txt"
}

fn ledger_dir() -> Option<PathBuf> {
    let dir = crate::storage::jcode_dir().ok()?.join("folding");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Store the original under its content address, then prune best-effort.
fn store_original(base: &Path, output: &str) -> Option<String> {
    let digest = sha256_hex(output.as_bytes());
    let ref_id = format!("{}-{}.txt", &digest[..16], output.len());
    let path = base.join(&ref_id);
    if !path.exists() {
        std::fs::write(&path, output).ok()?;
    }
    prune_ledger(base);
    Some(ref_id)
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// Best-effort prune: never fails the fold, never propagates errors.
fn prune_ledger(base: &Path) {
    let entries = {
        let Ok(rd) = std::fs::read_dir(base) else {
            return;
        };
        let mut entries: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
        let mut total: u64 = 0;
        for entry in rd.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            total = total.saturating_add(meta.len());
            let Ok(mtime) = meta.modified() else {
                continue;
            };
            entries.push((entry.path(), meta.len(), mtime));
        }
        if total <= LEDGER_PRUNE_TRIGGER_BYTES {
            return;
        }
        entries.sort_by_key(|(_, _, mtime)| *mtime);
        entries
    };
    let mut total: u64 = entries.iter().map(|(_, len, _)| *len).sum();
    for (path, len, _) in entries {
        if total <= LEDGER_PRUNE_TARGET_BYTES {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

/// Remove ANSI escape sequences and `\r`-carriage progress lines.
///
/// Progress lines overwrite themselves via carriage returns, so only the
/// segment after the final `\r` of each line is meaningful.
fn strip_ansi_and_progress(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split('\n') {
        let line = match line.rfind('\r') {
            Some(pos) => &line[pos + 1..],
            None => line,
        };
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == 0x1b {
                i += 1;
                if i < bytes.len() && bytes[i] == b'[' {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    i += 1;
                }
                continue;
            }
            let start = i;
            while i < bytes.len() && bytes[i] != 0x1b {
                i += 1;
            }
            out.push_str(&line[start..i]);
        }
        out.push('\n');
    }
    out
}

/// Apply JSON array sampling when applicable, then identical-run folding.
fn reduce_text(text: &str) -> String {
    if let Some(sampled) = sample_json_array(text) {
        return fold_identical_runs(&sampled);
    }
    fold_identical_runs(text)
}

/// Keep head, evenly spaced picks, and outlier rows of a large JSON array.
///
/// Outliers are rows whose numeric fields stray far from the median, plus rows
/// with error-shaped keys; without them a sample can hide the only bad row.
fn sample_json_array(text: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let arr = value.as_array()?;
    if arr.len() < JSON_ARRAY_MIN_ITEMS {
        return None;
    }
    let n = arr.len();
    let mut keep: Vec<usize> = (0..JSON_ARRAY_HEAD)
        .chain((0..(JSON_ARRAY_KEEP - JSON_ARRAY_HEAD)).map(|i| {
            JSON_ARRAY_HEAD
                + i * (n - JSON_ARRAY_HEAD - 1) / (JSON_ARRAY_KEEP - JSON_ARRAY_HEAD - 1)
        }))
        .collect();
    keep.extend(outlier_indices(arr));
    keep.sort_unstable();
    keep.dedup();
    let mut out = Vec::with_capacity(keep.len() + 1);
    for idx in &keep {
        out.push(arr[*idx].clone());
    }
    let marker = serde_json::json!({
        "_folded": true,
        "original_count": n,
        "showing": format!("showing {} of {} items", keep.len(), n),
        "note": format!("{} items folded", n - keep.len()),
    });
    out.push(marker);
    serde_json::to_string(&out).ok()
}

/// Indices of rows that are numeric outliers or carry an error-shaped key.
fn outlier_indices(arr: &[serde_json::Value]) -> Vec<usize> {
    let mut out = Vec::new();
    for (idx, row) in arr.iter().enumerate() {
        if row_has_error_shape(row) || row_is_numeric_outlier(row, arr) {
            out.push(idx);
        }
    }
    out
}

/// Rows citing error/failed/status keys can be the whole point of the output.
fn row_has_error_shape(row: &serde_json::Value) -> bool {
    let Some(obj) = row.as_object() else {
        return false;
    };
    obj.iter().any(|(key, val)| {
        let key = key.to_ascii_lowercase();
        if !["error", "err", "failed", "status"].contains(&key.as_str()) {
            return false;
        }
        if key == "status" {
            let text = match val {
                serde_json::Value::String(s) => s.to_ascii_lowercase(),
                other => other.to_string().to_ascii_lowercase(),
            };
            // Only non-success statuses qualify; a fold must not hide errors.
            return !text.contains("ok") && !text.contains("success") && !text.contains("200");
        }
        match val {
            serde_json::Value::Null => false,
            serde_json::Value::String(s) => !s.is_empty(),
            serde_json::Value::Bool(b) => *b,
            _ => true,
        }
    })
}

/// MAD-based outlier test per numeric field, compared across all rows.
fn row_is_numeric_outlier(row: &serde_json::Value, arr: &[serde_json::Value]) -> bool {
    let Some(obj) = row.as_object() else {
        return false;
    };
    for (key, val) in obj {
        let Some(value) = val.as_f64() else {
            continue;
        };
        let mut samples: Vec<f64> = arr
            .iter()
            .filter_map(|other| other.get(key)?.as_f64())
            .collect();
        if samples.len() < JSON_ARRAY_MIN_ITEMS {
            continue;
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        let median = samples[samples.len() / 2];
        let mut deviations: Vec<f64> = samples.iter().map(|s| (s - median).abs()).collect();
        deviations.sort_by(|a, b| a.total_cmp(b));
        let mad = deviations[deviations.len() / 2];
        if mad > 0.0 && (value - median).abs() > OUTLIER_MAD_FACTOR * mad {
            return true;
        }
    }
    false
}

/// Fold runs of 3 or more identical consecutive lines to one plus "(x N)".
fn fold_identical_runs(text: &str) -> String {
    // split('\n') yields a trailing empty element when the text ends with a
    // newline; joining elements with separators rebuilds the exact shape.
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < lines.len() {
        let mut run = 1;
        while i + run < lines.len() && lines[i + run] == lines[i] {
            run += 1;
        }
        if run >= IDENTICAL_LINE_RUN_MIN && !lines[i].is_empty() {
            out.push_str(lines[i]);
            out.push_str(&format!(" (x {run})"));
            if i + run < lines.len() {
                out.push('\n');
            }
        } else {
            for (j, line) in lines[i..i + run].iter().enumerate() {
                out.push_str(line);
                if i + j + 1 < lines.len() {
                    out.push('\n');
                }
            }
        }
        i += run;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_ledger(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("jcode-folding-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn rep_line(count: usize) -> String {
        format!("WARN connection refused on port 5432, retrying\n").repeat(count)
    }

    #[test]
    fn consecutive_runs_fold_with_count() {
        let text = rep_line(100);
        assert!(text.chars().count() >= MIN_OUTPUT_CHARS);
        let folded = fold_identical_runs(&text);
        assert_eq!(
            folded,
            "WARN connection refused on port 5432, retrying (x 100)\n"
        );
    }

    #[test]
    fn json_array_30_items_samples() {
        let arr: Vec<i32> = (0..30).collect();
        let text = serde_json::to_string(&arr).unwrap();
        let sampled = sample_json_array(&text).expect("30-item array should sample");
        let value: serde_json::Value = serde_json::from_str(&sampled).unwrap();
        let items = value.as_array().unwrap();
        assert_eq!(value[0], serde_json::json!(0));
        let marker = items.last().unwrap();
        assert_eq!(marker["original_count"], serde_json::json!(30));
        assert_eq!(
            marker["showing"],
            serde_json::json!(format!("showing {} of 30 items", items.len() - 1))
        );
        assert!(marker["note"].as_str().unwrap().ends_with("items folded"));
    }

    #[test]
    fn json_array_29_items_does_not_sample() {
        let arr: Vec<i32> = (0..29).collect();
        let text = serde_json::to_string(&arr).unwrap();
        assert!(sample_json_array(&text).is_none());
    }

    #[test]
    fn outlier_row_is_kept() {
        let mut rows: Vec<serde_json::Value> = (0..50)
            .map(|i| serde_json::json!({ "latency_ms": 100 + i % 3, "id": i }))
            .collect();
        rows[42]["latency_ms"] = serde_json::json!(90000);
        let text = serde_json::to_string(&rows).unwrap();
        let sampled = sample_json_array(&text).expect("array should sample");
        assert!(sampled.contains("90000"), "outlier row must be kept");
        let value: serde_json::Value = serde_json::from_str(&sampled).unwrap();
        assert!(value.as_array().unwrap().len() > JSON_ARRAY_KEEP);
    }

    #[test]
    fn error_row_is_kept() {
        let rows: Vec<serde_json::Value> = (0..40)
            .map(|i| {
                if i == 33 {
                    serde_json::json!({ "status": "failed", "id": i })
                } else {
                    serde_json::json!({ "status": "ok", "id": i })
                }
            })
            .collect();
        let text = serde_json::to_string(&rows).unwrap();
        let sampled = sample_json_array(&text).expect("array should sample");
        assert!(sampled.contains("failed"), "error row must be kept");
    }

    #[test]
    fn ansi_and_progress_lines_stripped() {
        let text = "\u{1b}[32mok\u{1b}[0m\nstep1\rstep2\rdone";
        assert_eq!(strip_ansi_and_progress(text), "ok\ndone\n");
    }

    #[test]
    fn error_output_never_folded() {
        let dir = tmp_ledger("error-bypass");
        let text = rep_line(100);
        let folded = fold_with_ledger(&dir, "bash", &text, true);
        assert!(!folded.folded);
        assert_eq!(folded.text, text);
    }

    #[test]
    fn small_output_bypassed() {
        let dir = tmp_ledger("small-bypass");
        let folded = fold_with_ledger(&dir, "bash", "short", false);
        assert!(!folded.folded);
        assert_eq!(folded.text, "short");
    }

    #[test]
    fn high_entropy_output_not_folded() {
        let dir = tmp_ledger("threshold");
        let mut text = String::new();
        for i in 0..100 {
            text.push_str(&format!("unique diagnostic payload line number {i} here\n"));
        }
        let folded = fold_with_ledger(&dir, "bash", &text, false);
        assert!(!folded.folded);
        assert_eq!(folded.text, text);
    }

    #[test]
    fn token_guard_rejects_bytes_only_win() {
        // A cleaned text of 4-byte chars folds to fewer bytes but more
        // chars, so the chars/4 estimate can grow while bytes shrink.
        let cleaned = "\u{1F600}".repeat(20);
        let reduced = "b".repeat(45);
        assert!((reduced.len() as f64) < (cleaned.len() as f64) * MAX_FOLD_RATIO);
        assert!(est_tokens(&reduced) >= est_tokens(&cleaned));
        assert!(!should_ship(&cleaned, &reduced));
        let cleaned = "a".repeat(100);
        assert!(should_ship(&cleaned, &"b".repeat(50)));
    }

    #[test]
    fn secret_shaped_output_not_folded_and_not_ledgered() {
        let dir = tmp_ledger("secrets");
        let mut text = rep_line(50);
        text.push_str("DB_PASSWORD=supersecretpw123\n");
        text.push_str("\"api_key\": \"abcdefgh12345678\"\n");
        text.push_str("auth_token=zzzzzzzzzzzzzzz\n");
        let folded = fold_with_ledger(&dir, "bash", &text, false);
        assert!(!folded.folded);
        assert_eq!(folded.text, text);
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
    }

    #[test]
    fn ledger_round_trip() {
        let dir = tmp_ledger("round-trip");
        let text = rep_line(100);
        let folded = fold_with_ledger(&dir, "bash", &text, false);
        assert!(folded.folded, "should fold: {}", folded.text);
        let ref_id = folded.ref_id.expect("folded output carries a ref");
        assert!(folded.text.contains(&format!(
            "[folded {ref_id} (original {} bytes). Use the fold_expand tool with ref {ref_id} \
             to recover the full output.]",
            text.len()
        )));
        assert_eq!(expand_ref_in(&dir, &ref_id).as_deref(), Some(text.as_str()));
    }

    #[test]
    fn expand_ref_rejects_malformed_refs() {
        let dir = tmp_ledger("malformed");
        assert!(expand_ref_in(&dir, "nope").is_none());
        assert!(expand_ref_in(&dir, "zzzzzzzzzzzzzzzz-12.txt").is_none());
        assert!(expand_ref_in(&dir, "../config.toml").is_none());
        assert!(expand_ref_in(&dir, "0123456789abcdef-12.sh").is_none());
    }

    #[test]
    fn same_input_yields_same_ref_id() {
        let dir = tmp_ledger("determinism");
        let text = rep_line(120);
        let first = store_original(&dir, &text).unwrap();
        let second = store_original(&dir, &text).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn expand_caps_oversized_content() {
        let dir = tmp_ledger("cap");
        let big = "a".repeat(EXPAND_CAP_BYTES + 100);
        let ref_id = store_original(&dir, &big).unwrap();
        let expanded = expand_ref_in(&dir, &ref_id).unwrap();
        assert!(expanded.len() > EXPAND_CAP_BYTES);
        assert!(expanded.contains("truncated at"));
    }
}
