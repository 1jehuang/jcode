//! Native tool-output folding for session history.
//!
//! Large tool results are folded once, at capture time (see
//! `agent::tools::cap_tool_output_for_history`), and the folded form is what
//! gets stored and resent on later turns, so provider prompt caches stay
//! valid. The original output is kept in a content-addressed ledger under
//! jcode's data dir and the model recovers it with the `fold_expand` tool.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex as StdMutex};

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
/// A fold must save real context, not just shave a few lines: a marginal
/// reduction is not worth trading away the verbatim original on the wire,
/// so only folds that keep at least 40% of the bytes out ship.
const MAX_FOLD_RATIO: f64 = 0.6;
/// Numeric rows this many MADs from the median are outliers and always kept.
const OUTLIER_MAD_FACTOR: f64 = 3.5;
/// Ledger cap before oldest entries get pruned.
const LEDGER_PRUNE_TRIGGER_BYTES: u64 = 256 * 1024 * 1024;
const LEDGER_PRUNE_INTERVAL: u64 = 16;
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

/// Session identity for ledger ownership. Folds made before an Agent exists
/// (startup prewarms, tool probes) fall back to the process identity.
pub fn default_session_id() -> String {
    std::env::var("JCODE_SESSION_ID")
        .ok()
        .unwrap_or_else(|| format!("process:{}", std::process::id()))
}

/// Fold a tool output for history. Fail-closed: any error keeps the original.
pub fn fold_tool_output(tool_name: &str, output: &str, is_error: bool) -> FoldedOutput {
    fold_tool_output_for_session(&default_session_id(), tool_name, output, is_error)
}

/// Fold a tool output and attribute the ledger entry to `session`.
pub fn fold_tool_output_for_session(
    session: &str,
    tool_name: &str,
    output: &str,
    is_error: bool,
) -> FoldedOutput {
    let dir = match ledger_dir() {
        Some(dir) => dir,
        None => return untouched(output),
    };
    fold_with_ledger(&dir, session, tool_name, output, is_error)
}

/// Recover the original behind a ref id. `None` on unknown or malformed refs.
pub fn expand_ref(ref_id: &str) -> Option<String> {
    expand_ref_for_session(&default_session_id(), ref_id)
}

/// Recover the original behind a ref id on behalf of `session`. Only a
/// session recorded in the ownership index may expand: the ledger is shared
/// per runtime data dir, so any weaker check would let one tenant read
/// another's tool output.
pub fn expand_ref_for_session(session: &str, ref_id: &str) -> Option<String> {
    let base = ledger_dir()?;
    if !owned_by(&base, ref_id, session) {
        return None;
    }
    expand_ref_in(&base, ref_id)
}

/// Core fold pipeline with an explicit ledger dir, so tests need no env.
fn fold_with_ledger(
    dir: &Path,
    session: &str,
    tool_name: &str,
    output: &str,
    is_error: bool,
) -> FoldedOutput {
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
    // A ref the session cannot expand is worse than no fold: the model would
    // receive a citation that fails on fold_expand. Fail the whole fold when
    // the ownership grant cannot be recorded.
    if !record_owner(dir, &ref_id, session) {
        return give_up();
    }
    let text = format!(
        "{reduced}\n[folded {ref_id} (original {original_len} bytes). Use the fold_expand tool \
         with ref {ref_id} to recover the full output.]"
    );
    // The savings check must judge the shipped text, notice included: a fold
    // that only wins before its own reference line is appended saves nothing.
    if !ship_saves(&cleaned, &text) {
        return give_up();
    }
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
    ship_saves(cleaned, reduced)
}

/// A fold must save at least 40% of the cleaned bytes and win the rough
/// token estimate; applied to the final shipped text, notice included.
fn ship_saves(cleaned: &str, shipped: &str) -> bool {
    (shipped.len() as f64) < (cleaned.len() as f64) * MAX_FOLD_RATIO
        && est_tokens(shipped) < est_tokens(cleaned)
}

/// Count lines shaped like credentials (KEY=VALUE or JSON "key": "value").
fn count_secret_shaped_lines(text: &str) -> usize {
    let mut count = 0;
    for line in text.lines() {
        if let Some((key, value)) = parse_shaped_pair(line)
            && is_secret_key(key)
            && value.chars().count() >= 12
        {
            count += 1;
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
    let (key, value) = line.split_once(':')?;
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

/// Ownership index: ref id -> session ids allowed to expand that ref. The
/// ledger is shared per runtime data dir, so expansion is restricted to the
/// sessions recorded here: every session that independently produced the
/// content is granted, nobody else. An entry leaves the index only with
/// its pruned original, and since ref ids are content addresses, a
/// re-stored file can only resurrect a grant for byte-identical content.
fn owners_path(base: &Path) -> PathBuf {
    base.join(owners_file_name())
}

fn owners_file_name() -> &'static str {
    "owners.json"
}

type Owners = HashMap<String, HashSet<String>>;

fn load_owners(base: &Path) -> Owners {
    std::fs::read(base.join(owners_file_name()))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Distinct temp name per write. Two writers sharing one `.tmp-owners-<pid>`
/// name could clobber each other's partial file before the rename.
fn unique_tmp_suffix() -> String {
    static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

/// Serialize the index. Ref ids are content addresses and owners are only
/// ever inserted, so a writer never removes a grant another session added.
fn save_owners(base: &Path, owners: &Owners, tmp_suffix: &str) -> std::io::Result<()> {
    let tmp = base.join(format!(".tmp-owners-{tmp_suffix}"));
    let bytes = serde_json::to_vec(owners).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, owners_path(base))
}

/// Serialize ownership writers within this process. flock is held per open
/// file description, so two threads locking through separate descriptors of
/// the same file would deadlock on each other without this mutex.
fn owners_write_mutex() -> &'static StdMutex<()> {
    static MUTEX: LazyLock<StdMutex<()>> = LazyLock::new(Default::default);
    &MUTEX
}

/// Never-renamed lock file for ownership writers. Locking `owners.json`
/// itself would not survive its own rename: writers opening before and
/// after a rename would hold locks on two different inodes and not exclude
/// each other.
fn owners_lock_path(base: &Path) -> PathBuf {
    base.join(".owners.lock")
}

#[cfg(unix)]
fn lock_owners_file(base: &Path) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(owners_lock_path(base))
        .ok()?;
    if jcode_sys::flock(&file, libc::LOCK_EX).is_err() {
        return None;
    }
    Some(file)
}

#[cfg(not(unix))]
fn lock_owners_file(base: &Path) -> Option<std::fs::File> {
    // No portable advisory file lock in-tree. The per-process writers' mutex
    // serializes the daemon process that folds output on this platform, and
    // unique temp names keep concurrent writers from corrupting the index.
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(owners_lock_path(base))
        .ok()
}

/// Record `session` as an owner of `ref_id`. The load-modify-save cycle runs
/// under the writers' mutex plus an exclusive lock on the index, so
/// concurrent sessions cannot lose each other's grants, and it only reports
/// success when the write and rename both landed. Sessions that
/// independently produce identical output each get the same content-addressed
/// ref and each must be recorded, or the later one could not expand its own
/// fold.
fn record_owner(base: &Path, ref_id: &str, session: &str) -> bool {
    let _in_process = owners_write_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(_file_lock) = lock_owners_file(base) else {
        return false;
    };
    let mut owners = load_owners(base);
    owners
        .entry(ref_id.to_string())
        .or_default()
        .insert(session.to_string());
    save_owners(base, &owners, &unique_tmp_suffix()).is_ok()
}

/// True when `session` was recorded as an owner of `ref_id`.
fn owned_by(base: &Path, ref_id: &str, session: &str) -> bool {
    load_owners(base)
        .get(ref_id)
        .is_some_and(|owners| owners.contains(session))
}

/// Drop ownership entries whose originals were just pruned, so the index
/// cannot outgrow the ledger it guards. Best-effort and under the same
/// writers' lock: a pruned original cannot expand anyway.
fn prune_owners(base: &Path, pruned: &[String]) {
    if pruned.is_empty() {
        return;
    }
    let _in_process = owners_write_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(_file_lock) = lock_owners_file(base) else {
        return;
    };
    let pruned: HashSet<&str> = pruned.iter().map(String::as_str).collect();
    let mut owners = load_owners(base);
    owners.retain(|ref_id, _| !pruned.contains(ref_id.as_str()));
    let _ = save_owners(base, &owners, &unique_tmp_suffix());
}

fn ledger_dir() -> Option<PathBuf> {
    let dir = crate::storage::jcode_dir().ok()?.join("folding");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Store the original under its content address, then prune best-effort.
/// The prune walk only runs every Nth store and on the first store of the
/// process; walking the ledger directory on every store is wasted work when
/// the cap-based trigger almost never fires.
fn store_original(base: &Path, output: &str) -> Option<String> {
    static STORES_SINCE_PRUNE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let digest = sha256_hex(output.as_bytes());
    let ref_id = format!("{}-{}.txt", &digest[..16], output.len());
    let path = base.join(&ref_id);
    if !path.exists() {
        // Write to a per-writer temp file and rename into place so a
        // concurrent expand_ref never observes a partially written ledger
        // entry, and two concurrent stores of the same output cannot share
        // (and truncate) one temp name.
        let tmp = base.join(format!(".tmp-{ref_id}-{}", std::process::id()));
        if std::fs::write(&tmp, output).is_err() {
            return None;
        }
        std::fs::rename(&tmp, &path).ok()?;
    }
    let count = STORES_SINCE_PRUNE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if count.is_multiple_of(LEDGER_PRUNE_INTERVAL) {
        prune_ledger(base, Some(&ref_id));
    }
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
/// `keep` exempts the entry this store just created: pruning away the ref
/// that the fold message is about to hand out would strand the model with a
/// dead reference in the same turn.
fn prune_ledger(base: &Path, keep: Option<&str>) -> Vec<String> {
    prune_ledger_with_budget(
        base,
        LEDGER_PRUNE_TRIGGER_BYTES,
        LEDGER_PRUNE_TARGET_BYTES,
        keep,
    )
}

/// Prune variant with explicit budgets so tests can exercise the eviction
/// path without writing hundreds of MiB. Returns the ref ids pruned.
fn prune_ledger_with_budget(
    base: &Path,
    trigger_bytes: u64,
    target_bytes: u64,
    keep: Option<&str>,
) -> Vec<String> {
    let entries = {
        let Ok(rd) = std::fs::read_dir(base) else {
            return Vec::new();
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
            // The ownership index and its lock file are not ledger entries:
            // pruning either would strip every session of its refs or break
            // the writers' lock. Neither counts toward the byte budget.
            if entry.file_name() == std::ffi::OsStr::new(owners_file_name())
                || entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name == ".owners.lock")
            {
                continue;
            }
            total = total.saturating_add(meta.len());
            let Ok(mtime) = meta.modified() else {
                continue;
            };
            entries.push((entry.path(), meta.len(), mtime));
        }
        if total <= trigger_bytes {
            return Vec::new();
        }
        entries.sort_by_key(|(_, _, mtime)| *mtime);
        entries
    };
    let mut pruned = Vec::new();
    let mut total: u64 = entries.iter().map(|(_, len, _)| *len).sum();
    for (path, len, _) in entries {
        if total <= target_bytes {
            break;
        }
        if keep.is_some_and(|id| path.file_name().is_some_and(|name| name == id)) {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
            if let Some(name) = path.file_name() {
                if let Some(name) = name.to_str() {
                    pruned.push(name.to_string());
                }
            }
        }
    }
    // Ownership entries whose originals are gone are dead weight: drop them
    // so the index cannot grow unbounded while the ledger stays capped.
    prune_owners(base, &pruned);
    pruned
}

/// Remove ANSI escape sequences and `\r`-carriage progress lines.
///
/// Progress lines overwrite themselves via carriage returns, so only the
/// segment after the final `\r` of each line is meaningful. A CRLF line
/// ending (`\r\n`) is not a progress overwrite: the `\r` there is just the
/// line terminator half. It is stripped before the shared cleanup runs, so
/// CRLF input gets the same ANSI stripping, progress handling and
/// identical-run folding as LF input; keeping the `\r` inline would break
/// run detection ("line\r" != "line") and emit a stray carriage return
/// before each folded "(x N)" count.
fn strip_ansi_and_progress(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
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
    let stats = numeric_field_stats(arr);
    let mut out = Vec::new();
    for (idx, row) in arr.iter().enumerate() {
        if row_has_error_shape(row) || row_is_numeric_outlier(row, &stats) {
            out.push(idx);
        }
    }
    out
}

/// Status strings that explicitly report success. A fold must only treat a
/// status as successful on an explicit match; unknown values stay error-shaped
/// (kept) because a dropped failure is worse than one kept extra row.
fn status_is_success(text: &str) -> bool {
    matches!(
        text.trim(),
        "ok" | "success" | "successful" | "succeeded" | "200"
    )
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
            // Only an explicit success value exempts the row; fragments like
            // "not_ok" or "token_expired" must not read as success.
            return !status_is_success(&text);
        }
        match val {
            serde_json::Value::Null => false,
            serde_json::Value::String(s) => !s.is_empty(),
            serde_json::Value::Bool(b) => *b,
            _ => true,
        }
    })
}

/// Per-field (median, MAD) computed once per array; row checks then become
/// O(fields) instead of re-collecting and re-sorting all samples per row.
struct FieldStats {
    median: f64,
    mad: f64,
}

fn numeric_field_stats(arr: &[serde_json::Value]) -> std::collections::HashMap<String, FieldStats> {
    let mut samples_by_key: std::collections::HashMap<String, Vec<f64>> =
        std::collections::HashMap::new();
    for row in arr {
        let Some(obj) = row.as_object() else {
            continue;
        };
        for (key, val) in obj {
            if let Some(value) = val.as_f64() {
                samples_by_key.entry(key.clone()).or_default().push(value);
            }
        }
    }
    let mut stats = std::collections::HashMap::new();
    for (key, mut samples) in samples_by_key {
        if samples.len() < JSON_ARRAY_MIN_ITEMS {
            continue;
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        let median = samples[samples.len() / 2];
        let mut deviations: Vec<f64> = samples.iter().map(|s| (s - median).abs()).collect();
        deviations.sort_by(|a, b| a.total_cmp(b));
        let mad = deviations[deviations.len() / 2];
        stats.insert(key, FieldStats { median, mad });
    }
    stats
}

/// MAD-based outlier test per numeric field, compared across all rows.
fn row_is_numeric_outlier(
    row: &serde_json::Value,
    stats: &std::collections::HashMap<String, FieldStats>,
) -> bool {
    let Some(obj) = row.as_object() else {
        return false;
    };
    for (key, val) in obj {
        let Some(value) = val.as_f64() else {
            continue;
        };
        let Some(FieldStats { median, mad }) = stats.get(key) else {
            continue;
        };
        if *mad > 0.0 {
            if (value - median).abs() > OUTLIER_MAD_FACTOR * *mad {
                return true;
            }
        } else if value != *median {
            // A constant field has zero spread, so MAD cannot separate a
            // stray value. Treating any deviation as an outlier keeps the
            // one row that differs instead of folding it away with the rest.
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
        "WARN connection refused on port 5432, retrying\n".repeat(count)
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
    fn crlf_lines_share_the_cleanup_and_repetition_pipeline() {
        // CRLF lines must run the same ANSI stripping as LF lines, not return
        // early with their escapes intact.
        let ansi_crlf = "\u{1b}[32mok\u{1b}[0m\r\n";
        assert_eq!(strip_ansi_and_progress(ansi_crlf), "ok\n\n");
        // The \r terminator must not survive inside folded lines: a run of
        // identical CRLF lines folds with a space before the count, not a
        // carriage return.
        let run: String = "WARN lost connection\r\n".repeat(100);
        assert!(run.chars().count() >= MIN_OUTPUT_CHARS);
        let cleaned = strip_ansi_and_progress(&run);
        let folded = fold_identical_runs(&cleaned);
        assert_eq!(folded, "WARN lost connection (x 100)\n\n");
        assert!(!folded.contains('\r'));
    }

    #[test]
    fn identical_output_folds_for_each_session_that_produced_it() {
        // Content addressing gives both sessions the same ref; each must be
        // recorded as an owner, or the second session's fold_expand fails.
        let dir = tmp_ledger("multi-owner");
        let text = rep_line(120);
        let first = fold_with_ledger(&dir, "session-a", "bash", &text, false);
        assert!(first.folded);
        let second = fold_with_ledger(&dir, "session-b", "bash", &text, false);
        assert!(second.folded);
        assert_eq!(first.ref_id, second.ref_id);
        let ref_id = second.ref_id.unwrap();
        assert!(owned_by(&dir, &ref_id, "session-a"));
        assert!(owned_by(&dir, &ref_id, "session-b"));
        assert_eq!(expand_ref_in(&dir, &ref_id).as_deref(), Some(text.as_str()));
        // A session that never produced the content stays locked out.
        assert!(!owned_by(&dir, &ref_id, "session-c"));
    }

    #[test]
    fn ownership_write_failure_fails_the_fold() {
        // A ref the session cannot expand is worse than no fold: record_owner
        // failing must abort the fold instead of shipping a dead citation.
        // Root ignores directory write bits, so the setup below cannot block.
        // SAFETY: geteuid only reads the calling process's uid; no state is
        // mutated, so there is nothing to uphold beyond the call itself.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tmp_ledger("owner-write-fail");
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::create_dir(&dir).unwrap();
        // Pre-create the index and lock file while the dir is writable, then
        // make the directory read-only: any new temp file write fails.
        let text = rep_line(120);
        assert!(fold_with_ledger(&dir, "session-a", "bash", &text, false).folded);
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        let folded = fold_with_ledger(&dir, "session-b", "bash", &text, false);
        assert!(!folded.folded, "failed ownership write must fail the fold");
        assert_eq!(folded.text, text);
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn concurrent_owner_records_do_not_lose_each_other() {
        // Interleaved load-modify-save cycles must not drop grants: the
        // writers' lock turns each record into a read of the latest state.
        let dir = tmp_ledger("owner-races");
        let handles: Vec<_> = ["a", "b", "c", "d"]
            .iter()
            .map(|session| {
                let dir = dir.clone();
                let session = session.to_string();
                std::thread::spawn(move || {
                    for _ in 0..20 {
                        let _ = record_owner(&dir, "ref-a", &session);
                        let _ = record_owner(&dir, "ref-b", &session);
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let owners = load_owners(&dir);
        for key in ["ref-a", "ref-b"] {
            let recorded = owners.get(key).unwrap();
            for session in ["a", "b", "c", "d"] {
                assert!(recorded.contains(session), "{key} lost session {session}");
            }
        }
    }

    #[test]
    fn prune_drops_ownership_entries_with_their_originals() {
        let dir = tmp_ledger("owner-prune");
        let big = "x\n".repeat(2000);
        let small = "y\n".repeat(500);
        let old = store_original(&dir, &big).unwrap();
        let kept = store_original(&dir, &small).unwrap();
        assert!(record_owner(&dir, &old, "session-a"));
        assert!(record_owner(&dir, &kept, "session-b"));
        let total = (big.len() + small.len()) as u64;
        let pruned = prune_ledger_with_budget(&dir, total - 1, small.len() as u64, None);
        assert_eq!(pruned, vec![old.clone()]);
        assert!(
            !owned_by(&dir, &old, "session-a"),
            "pruned ref loses its grant"
        );
        assert!(
            owned_by(&dir, &kept, "session-b"),
            "kept ref keeps its grant"
        );
        assert!(
            dir.join(owners_file_name()).exists(),
            "index itself survives"
        );
    }

    #[test]
    fn owners_write_leaves_no_temp_files() {
        let dir = tmp_ledger("owners-temp");
        let text = rep_line(120);
        assert!(fold_with_ledger(&dir, "session-a", "bash", &text, false).folded);
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-owners-"))
            .collect();
        assert!(leftovers.is_empty(), "no owners temp files may linger");
    }

    #[test]
    fn error_output_never_folded() {
        let dir = tmp_ledger("error-bypass");
        let text = rep_line(100);
        let folded = fold_with_ledger(&dir, "test-owner", "bash", &text, true);
        assert!(!folded.folded);
        assert_eq!(folded.text, text);
    }

    #[test]
    fn small_output_bypassed() {
        let dir = tmp_ledger("small-bypass");
        let folded = fold_with_ledger(&dir, "test-owner", "bash", "short", false);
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
        let folded = fold_with_ledger(&dir, "test-owner", "bash", &text, false);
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
        let folded = fold_with_ledger(&dir, "test-owner", "bash", &text, false);
        assert!(!folded.folded);
        assert_eq!(folded.text, text);
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
    }

    #[test]
    fn ledger_round_trip() {
        let dir = tmp_ledger("round-trip");
        let text = rep_line(100);
        let folded = fold_with_ledger(&dir, "test-owner", "bash", &text, false);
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

    #[test]
    fn prune_removes_oldest_entries_past_trigger() {
        let dir = tmp_ledger("prune");
        let big = "x\n".repeat(2000);
        let small = "y\n".repeat(500);
        let first = store_original(&dir, &big).unwrap();
        let second = store_original(&dir, &small).unwrap();
        // Backdate the big entry so prune drops it first.
        let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let file = std::fs::File::options()
            .write(true)
            .open(dir.join(&first))
            .unwrap();
        file.set_modified(old_time).unwrap();
        drop(file);
        // Trigger just under the current total, target that keeps the small
        // entry once the big one is gone.
        let total = (big.len() + small.len()) as u64;
        prune_ledger_with_budget(&dir, total - 1, small.len() as u64, None);
        assert!(!dir.join(&first).exists(), "oldest entry must be pruned");
        assert!(dir.join(&second).exists(), "newest entry must survive");
        // Under the trigger nothing is touched.
        prune_ledger_with_budget(&dir, total * 10, 0, None);
        assert!(dir.join(&second).exists());
    }

    #[test]
    fn prune_never_removes_the_just_stored_ref() {
        let dir = tmp_ledger("prune-keep");
        let big = "x\n".repeat(2000);
        let small = "y\n".repeat(500);
        let old = store_original(&dir, &big).unwrap();
        let kept = store_original(&dir, &small).unwrap();
        // Backdate the just-stored ref: without the keep exemption prune
        // would drop the very ref this store is about to hand out.
        let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let file = std::fs::File::options()
            .write(true)
            .open(dir.join(&kept))
            .unwrap();
        file.set_modified(old_time).unwrap();
        drop(file);
        let total = (big.len() + small.len()) as u64;
        prune_ledger_with_budget(&dir, total - 1, 0, Some(&kept));
        assert!(
            dir.join(&kept).exists(),
            "just-stored ref must survive prune"
        );
        assert!(!dir.join(&old).exists(), "older entry pruned instead");
    }

    #[test]
    fn store_leaves_no_partial_entries_visible() {
        // store_original renames into place, so the ledger only ever holds
        // complete entries and no .tmp- leftovers on success.
        let dir = tmp_ledger("atomic-store");
        let text = rep_line(120);
        let ref_id = store_original(&dir, &text).unwrap();
        assert_eq!(expand_ref_in(&dir, &ref_id).as_deref(), Some(text.as_str()));
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "no temp files may linger");
    }

    #[test]
    fn store_is_idempotent_for_existing_entry() {
        let dir = tmp_ledger("idempotent");
        let text = rep_line(120);
        let first = store_original(&dir, &text).unwrap();
        std::fs::write(dir.join(&first), "tampered").unwrap();
        let second = store_original(&dir, &text).unwrap();
        assert_eq!(first, second);
        assert_eq!(
            std::fs::read_to_string(dir.join(&first)).unwrap(),
            "tampered",
            "existing ledger entries are never rewritten"
        );
    }

    #[test]
    fn valid_ref_id_shapes() {
        assert!(valid_ref_id("0123456789abcdef-12.txt"));
        assert!(!valid_ref_id("0123456789abcdef-12"), "missing ext");
        assert!(!valid_ref_id("0123456789abcdefg-12.txt"), "hash too long");
        assert!(!valid_ref_id("0123456789abcde-12.txt"), "hash too short");
        assert!(!valid_ref_id("0123456789abcdez-12.txt"), "non-hex hash");
        assert!(!valid_ref_id("0123456789abcdef-.txt"), "empty length");
        assert!(!valid_ref_id("-12.txt"), "empty hash");
        assert!(!valid_ref_id("0123456789abcdef-1x.txt"), "non-digit len");
        assert!(!valid_ref_id("0123456789abcdef-12.tx"), "wrong ext");
    }

    #[test]
    fn error_shape_status_and_value_kinds() {
        let status_row = serde_json::json!({ "status": "failed" });
        assert!(row_has_error_shape(&status_row));
        let ok_row = serde_json::json!({ "status": "ok" });
        assert!(!row_has_error_shape(&ok_row));
        let success_num = serde_json::json!({ "status": 200 });
        assert!(!row_has_error_shape(&success_num));
        let null_err = serde_json::json!({ "error": null });
        assert!(!row_has_error_shape(&null_err));
        let empty_err = serde_json::json!({ "error": "" });
        assert!(!row_has_error_shape(&empty_err));
        let bool_failed = serde_json::json!({ "failed": true });
        assert!(row_has_error_shape(&bool_failed));
        let bool_not_failed = serde_json::json!({ "failed": false });
        assert!(!row_has_error_shape(&bool_not_failed));
        let obj_failed = serde_json::json!({ "failed": { "code": 1 } });
        assert!(row_has_error_shape(&obj_failed));
        let not_obj = serde_json::json!(5);
        assert!(!row_has_error_shape(&not_obj));
        let no_keys = serde_json::json!({});
        assert!(!row_has_error_shape(&no_keys));
        // Status-like strings that clearly indicate failure must qualify even
        // when they do not contain the literal words the guard checks.
        let err_status = serde_json::json!({ "status": "error" });
        assert!(row_has_error_shape(&err_status));
        let busy_status = serde_json::json!({ "status": "busy" });
        assert!(row_has_error_shape(&busy_status));
        let code_status = serde_json::json!({ "status": "429" });
        assert!(row_has_error_shape(&code_status));
        // The success guard is a substring check: "healthy" contains none of
        // ok/success/200, so it counts as error-shaped and the sampler keeps
        // the row. Conservative by design: a kept extra row costs nothing, a
        // dropped error row could hide the only failure.
        let healthy_status = serde_json::json!({ "status": "healthy" });
        assert!(row_has_error_shape(&healthy_status));
    }

    #[test]
    fn numeric_outlier_skips_non_numeric_and_sparse_fields() {
        let rows: Vec<serde_json::Value> = (0..30)
            .map(|i| serde_json::json!({ "name": format!("row-{i}") }))
            .collect();
        // No numeric fields at all: no outlier detection applies.
        assert!(!row_is_numeric_outlier(
            &rows[0],
            &numeric_field_stats(&rows)
        ));
        let mixed: Vec<serde_json::Value> = (0..30)
            .map(|i| serde_json::json!({ "v": i, "rare": if i < 5 { 1 } else { 0 } }))
            .collect();
        // `rare` is zero for most rows, so its MAD is 0. A constant field
        // cannot be judged by spread, so any row that differs from the median
        // is kept rather than folded away: the exception is the signal.
        assert!(row_is_numeric_outlier(
            &mixed[0],
            &numeric_field_stats(&mixed)
        ));
        assert!(!row_is_numeric_outlier(
            &mixed[29],
            &numeric_field_stats(&mixed)
        ));
        let non_obj_rows: Vec<serde_json::Value> = (0..30).map(|i| serde_json::json!(i)).collect();
        assert!(!row_is_numeric_outlier(
            &non_obj_rows[0],
            &numeric_field_stats(&non_obj_rows)
        ));
    }

    #[test]
    fn fold_identical_runs_handles_short_runs_and_tail_newlines() {
        assert_eq!(fold_identical_runs("a\nb\nc"), "a\nb\nc");
        assert_eq!(fold_identical_runs("a\na"), "a\na", "2-run stays");
        assert_eq!(fold_identical_runs("x\nx\nx"), "x (x 3)");
        assert_eq!(
            fold_identical_runs("\n\n\n"),
            "\n\n\n",
            "empty lines never fold"
        );
    }

    #[cfg(unix)]
    #[test]
    fn fold_with_ledger_returns_original_on_write_failure() {
        // Root ignores directory write bits, so the setup below cannot block.
        // SAFETY: geteuid only reads the calling process's uid; no state is
        // mutated, so there is nothing to uphold beyond the call itself.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        // A read-only ledger dir makes store_original fail; fold must pass the
        // original through untouched.
        let dir = tmp_ledger("write-fail");
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::create_dir(&dir).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        let text = rep_line(100);
        let folded = fold_with_ledger(&dir, "test-owner", "bash", &text, false);
        assert!(!folded.folded);
        assert_eq!(folded.text, text);
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn json_pipeline_folds_array_and_marks_count() {
        let dir = tmp_ledger("json-pipeline");
        let rows: Vec<serde_json::Value> = (0..100)
            .map(|i| {
                serde_json::json!({ "id": i, "name": format!("service-endpoint-row-{i}"), "latency_ms": 100 })
            })
            .collect();
        let text = serde_json::to_string(&rows).unwrap();
        assert!(text.chars().count() >= MIN_OUTPUT_CHARS);
        let folded = fold_with_ledger(&dir, "test-owner", "bash", &text, false);
        assert!(folded.folded, "100 identical-shape rows must fold");
        assert!(folded.text.contains("showing "));
        assert!(folded.text.contains("\"original_count\":100"));
    }

    #[test]
    fn prune_skips_subdirectories_and_survives_unreadable_ledger() {
        let dir = tmp_ledger("prune-mixed");
        // A subdirectory must be skipped by the prune walk (is_file gate).
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        let text = rep_line(120);
        let _ref = store_original(&dir, &text).unwrap();
        // Subdirectory adds nothing to the byte total (is_file gate), so a
        // trigger just under the file total must prune the file.
        prune_ledger_with_budget(&dir, text.len() as u64 - 1, 0, None);
        assert!(dir.join("nested").exists(), "dirs never pruned");
        assert!(!dir.join(&_ref).exists(), "file pruned past trigger");

        // A path where read_dir fails (parent is a file) returns silently.
        let not_a_dir =
            std::env::temp_dir().join(format!("jcode-folding-notdir-{}", std::process::id()));
        std::fs::write(&not_a_dir, "x").unwrap();
        prune_ledger_with_budget(&not_a_dir, 0, 0, None);
        std::fs::remove_file(&not_a_dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn prune_skips_entries_it_cannot_remove() {
        // remove_file can fail (e.g. read-only ledger dir); prune must skip
        // the failed entry without panicking or miscounting. Root ignores
        // write bits, so the locking setup below cannot block there.
        // SAFETY: geteuid only reads the calling process's uid; no state is
        // mutated, so there is nothing to uphold beyond the call itself.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tmp_ledger("prune-locked");
        let text = rep_line(120);
        let _ref = store_original(&dir, &text).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        prune_ledger_with_budget(&dir, text.len() as u64 - 1, 0, None);
        assert!(dir.join(&_ref).exists(), "unremovable entry must survive");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn prune_skips_broken_symlinks_and_entries_without_mtime() {
        let dir = tmp_ledger("prune-symlink");
        // A dangling symlink fails entry.metadata(); prune must skip it. Also
        // a self-referential symlink (ELOOP) takes the same skip path.
        std::os::unix::fs::symlink("nowhere", dir.join("dangling.txt")).unwrap();
        let looped = dir.join("loop.txt");
        std::os::unix::fs::symlink("loop.txt", &looped).unwrap();
        let text = rep_line(120);
        let _ref = store_original(&dir, &text).unwrap();
        prune_ledger_with_budget(&dir, text.len() as u64 - 1, 0, None);
        assert!(
            dir.join("dangling.txt").symlink_metadata().is_ok(),
            "dangling symlink left alone"
        );
        assert!(looped.symlink_metadata().is_ok(), "loop symlink left alone");
        assert!(!dir.join(&_ref).exists(), "real file pruned");
    }

    #[test]
    fn fold_tool_output_without_usable_home_returns_original() {
        let _env = crate::storage::lock_test_env();
        let previous = crate::env::var_os("JCODE_HOME");
        // Point JCODE_HOME at a path whose parent is a regular file, so
        // create_dir_all fails and ledger_dir() is None: fail-closed pass-through.
        let parent =
            std::env::temp_dir().join(format!("jcode-folding-block-{}", std::process::id()));
        std::fs::write(&parent, "x").unwrap();
        crate::env::set_var("JCODE_HOME", parent.join("home"));
        let text = rep_line(100);
        let folded = fold_tool_output("bash", &text, false);
        assert!(!folded.folded);
        assert_eq!(folded.text, text);
        std::fs::remove_file(&parent).unwrap();
        // Restore the inherited value instead of unconditionally removing it.
        match previous {
            Some(v) => crate::env::set_var("JCODE_HOME", v),
            None => crate::env::remove_var("JCODE_HOME"),
        }
    }

    #[test]
    fn strip_ansi_handles_truncated_escape_at_end_of_input() {
        // A CSI sequence cut off by end-of-input must not loop or panic.
        assert_eq!(strip_ansi_and_progress("ok\u{1b}["), "ok\n");
        assert_eq!(strip_ansi_and_progress("x\u{1b}"), "x\n");
    }

    #[test]
    fn strip_ansi_leaves_bare_escape_bytes_for_non_csi_sequences() {
        // Only ESC [ starts a CSI scan; a bare ESC consumes just the ESC
        // byte, so the following character (single-char escape like ESC M)
        // survives. OSC (ESC ] ... BEL) is likewise not CSI: the ESC is
        // dropped and the payload remains. Both cases must not panic, must
        // never leave an ESC byte behind, and keep everything else intact.
        assert_eq!(strip_ansi_and_progress("a\u{1b}M"), "aM\n");
        let osc = strip_ansi_and_progress("\u{1b}]0;title\u{7}ok");
        assert!(!osc.contains('\u{1b}'), "ESC must never survive: {osc:?}");
        assert!(osc.contains("ok"), "tail after OSC survives: {osc:?}");
    }

    #[test]
    fn json_outlier_detection_ignores_non_numeric_fields() {
        let rows: Vec<serde_json::Value> = (0..30)
            .map(|i| {
                serde_json::json!({
                    "id": i,
                    "name": format!("endpoint-{i}"),
                    "nested": { "deep": true }
                })
            })
            .collect();
        // `name` and `nested` are non-numeric and must be skipped; `id` is a
        // tight sequence, so no row is an outlier.
        assert!(!row_is_numeric_outlier(
            &rows[0],
            &numeric_field_stats(&rows)
        ));

        // A numeric field present in too few rows is too sparse to judge.
        let sparse: Vec<serde_json::Value> = (0..30)
            .map(|i| {
                let mut row = serde_json::json!({ "id": i });
                if i < 5 {
                    row["extra"] = serde_json::json!(9_000_000);
                }
                row
            })
            .collect();
        assert!(!row_is_numeric_outlier(
            &sparse[0],
            &numeric_field_stats(&sparse)
        ));
    }

    #[test]
    fn constant_numeric_field_keeps_its_single_stray_row() {
        // 30 rows share latency_ms = 100 except one at 90000. A constant field
        // has zero MAD, so the stray row must still be treated as an outlier
        // rather than folded away with the identical majority.
        let rows: Vec<serde_json::Value> = (0..30)
            .map(|i| {
                serde_json::json!({
                    "latency_ms": if i == 12 { 90_000 } else { 100 }
                })
            })
            .collect();
        let stats = numeric_field_stats(&rows);
        assert!(
            row_is_numeric_outlier(&rows[12], &stats),
            "the one row that differs must not be folded"
        );
        assert!(
            !row_is_numeric_outlier(&rows[0], &stats),
            "the identical majority is not an outlier"
        );
    }

    #[test]
    fn top_level_entry_points_use_jcode_home_ledger() {
        let _env = crate::storage::lock_test_env();
        struct HomeGuard {
            previous: Option<std::ffi::OsString>,
        }
        impl HomeGuard {
            fn new(path: &std::path::Path) -> Self {
                // Capture the inherited value BEFORE the first assignment so
                // the test restores the caller's environment instead of
                // masking it.
                let previous = crate::env::var_os("JCODE_HOME");
                crate::env::set_var("JCODE_HOME", path);
                Self { previous }
            }
        }
        impl Drop for HomeGuard {
            fn drop(&mut self) {
                if let Some(previous) = self.previous.take() {
                    crate::env::set_var("JCODE_HOME", previous);
                } else {
                    crate::env::remove_var("JCODE_HOME");
                }
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        // Exercise both guard branches: first with a previous value set
        // (restores it), then without (removes the var).
        {
            crate::env::set_var("JCODE_HOME", tmp.path());
            let _seeded = HomeGuard::new(tmp.path());
            let text = rep_line(100);
            assert!(fold_tool_output("bash", &text, false).folded);
        }
        crate::env::remove_var("JCODE_HOME");
        let _guard = HomeGuard::new(tmp.path());
        let text = rep_line(100);
        let folded = fold_tool_output("bash", &text, false);
        assert!(
            folded.folded,
            "redundant text must fold via jcode home ledger"
        );
        let ref_id = folded.ref_id.expect("folded output carries a ref");
        let ledger_dir = tmp.path().join("folding");
        assert!(ledger_dir.join(&ref_id).exists(), "ledger entry on disk");
        assert_eq!(expand_ref(&ref_id).as_deref(), Some(text.as_str()));
        assert!(expand_ref("bogus").is_none());
        // Deterministic ref across the whole pipeline.
        let again = fold_tool_output("bash", &text, false);
        assert_eq!(again.ref_id.as_deref(), Some(ref_id.as_str()));
    }
}
