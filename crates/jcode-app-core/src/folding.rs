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
    jcode_env::var("JCODE_SESSION_ID")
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

/// Grant `child_session` the expansions its source sessions already own. A
/// fork or split copies the parent's history, including folded tool results
/// that still cite their ref ids, so without the grant the child reads a
/// citation it cannot resolve while the original sits in the ledger. Only
/// refs a source owns are copied: unrelated sessions stay blocked.
pub fn inherit_ref_grants(child_session: &str, source_session: &str, cited: &[String]) {
    let Some(base) = ledger_dir() else {
        return;
    };
    inherit_ref_grants_in(&base, child_session, source_session, cited);
}

/// `inherit_ref_grants` against an explicit ledger dir, so tests need no env.
fn inherit_ref_grants_in(base: &Path, child_session: &str, source_session: &str, cited: &[String]) {
    if child_session.is_empty() || cited.is_empty() {
        return;
    }
    let _in_process = owners_write_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(_file_lock) = lock_owners_file(base) else {
        return;
    };
    let mut owners = load_owners(base);
    let mut changed = false;
    for ref_id in cited {
        let Some(grants) = owners.get_mut(ref_id) else {
            continue;
        };
        // Only a citation the source itself may expand is inherited: a stray
        // pointer to another tenant's ref grants nothing.
        if !grants.contains(source_session) {
            continue;
        }
        if grants.insert(child_session.to_string()) {
            changed = true;
        }
    }
    if changed && save_owners(base, &owners, &unique_tmp_suffix()).is_err() {
        crate::logging::warn("failed to persist inherited folding grants");
    }
}

/// Ref ids a session's stored history cites, so a fork or split can be
/// granted the originals behind the folds it inherited.
pub fn refs_cited_in_messages(messages: &[crate::session::StoredMessage]) -> Vec<String> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for message in messages {
        for block in message.content.iter() {
            let text = match block {
                crate::message::ContentBlock::Text { text, .. } => text,
                crate::message::ContentBlock::ToolResult { content, .. } => content,
                _ => continue,
            };
            for ref_id in cited_ref_ids(text) {
                if seen.insert(ref_id.clone()) {
                    found.push(ref_id);
                }
            }
        }
    }
    found
}

/// Grant a child the expansions its parent's inherited history cites.
pub fn inherit_ref_grants_for_history(
    child_session: &str,
    source_session: &str,
    messages: &[crate::session::StoredMessage],
) {
    let cited = refs_cited_in_messages(messages);
    inherit_ref_grants(child_session, source_session, &cited);
}

/// Every well-formed ref id in a folded-output citation.
fn cited_ref_ids(text: &str) -> Vec<String> {
    const MARKER: &str = "[folded ";
    let mut refs = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(MARKER) {
        rest = &rest[start + MARKER.len()..];
        let candidate = rest.split_whitespace().next().unwrap_or("");
        if valid_ref_id(candidate) {
            refs.push(candidate.to_string());
        }
    }
    refs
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

/// Take the folding ledger's shared ownership lock on this machine's data
/// dir. Callers that read-modify-write `owners.json` outside the folding
/// module (cloud-move import) must hold this across their whole cycle so a
/// concurrent local fold cannot lose its grant. Returns `None` when the
/// ledger directory cannot be created or the lock cannot be taken; callers
/// decide how to fail.
pub fn acquire_owners_lock() -> Option<std::fs::File> {
    lock_owners_file(&ledger_dir()?)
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
    // A ref removed by this prune can be re-stored by a concurrent fold of
    // byte-identical output before the index update lands: content addressing
    // resurrects the same path. Dropping that grant would strand the fresh
    // session with a dead citation, so keep grants whose original exists.
    owners.retain(|ref_id, _| !pruned.contains(ref_id.as_str()) || base.join(ref_id).is_file());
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
            if let Some(name) = path.file_name()
                && let Some(name) = name.to_str()
            {
                pruned.push(name.to_string());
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
#[path = "folding_tests.rs"]
mod tests;
