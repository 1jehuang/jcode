//! Incremental hashed-token index used by `session_search` to pre-filter
//! candidate files before any expensive parsing.
//!
//! One index is kept per session store (jcode, codex, claude, ...). Each entry
//! records the file's identity (key, mtime, size) plus a Bloom filter over the
//! FNV-1a hashes of its search tokens. On rebuild, entries whose identity is
//! unchanged are reused as-is, so only new or modified files are re-read and
//! re-tokenized.
//!
//! The index is a *candidate pre-filter*: downstream scoring re-verifies every
//! candidate against the real file contents, so false positives only cost a
//! little extra verification work and can never change results. That makes a
//! Bloom filter the structurally right representation. The previous format
//! stored every token hash exactly (`Arc<[u32]>`, 4 bytes/token), which
//! resident-heap profiling measured at ~32 MB on a real store; at
//! [`BLOOM_BITS_PER_TOKEN`] bits/token the same recall costs ~4x less memory
//! with a ~2-3% false-positive rate, and membership probes are O(k) instead
//! of O(log n).

use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Tokens longer than this are dropped from the index (they are almost always
/// hashes or base64 blobs). Query terms longer than this match every entry so
/// recall is preserved.
pub const MAX_INDEX_TOKEN_LEN: usize = 32;
/// Entries with more unique tokens than this are marked overflow and always
/// treated as candidates.
pub const MAX_TOKENS_PER_FILE: usize = 200_000;
const MAGIC: &[u8; 4] = b"JSIX";
/// Version 2 switched per-entry token storage from exact sorted hash sets to
/// Bloom filters. Version-1 files fail to load and are rebuilt from scratch,
/// which is the standard refresh path for this index.
const VERSION: u32 = 2;
const INDEX_THREADS: usize = 8;
const INDEX_CHUNK_BYTES: usize = 64 * 1024;

/// Bloom sizing: bits per distinct token. 8 bits/token with [`BLOOM_HASHES`]
/// probes gives a ~2-3% per-term false-positive rate, which is negligible for
/// a verified pre-filter while shrinking resident size 4x vs exact u32 sets.
const BLOOM_BITS_PER_TOKEN: usize = 8;
/// Number of Bloom probe positions per token (k). k=4 is near-optimal for
/// 8 bits/token (k* = ln2 * bits/token ≈ 5.5; 4 keeps probes cheap and the
/// difference is <1% FPR).
const BLOOM_HASHES: u32 = 4;

static INDEX_CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<TokenHashIndex>>>> = OnceLock::new();

/// Snapshot of the resident index cache for memory attribution:
/// `(index_count, entry_count, approx_resident_bytes)`.
pub fn cache_memory_stats() -> (usize, usize, usize) {
    let Some(cache) = INDEX_CACHE.get() else {
        return (0, 0, 0);
    };
    let Ok(guard) = cache.lock() else {
        return (0, 0, 0);
    };
    let mut entries = 0usize;
    let mut bytes = 0usize;
    for index in guard.values() {
        entries += index.entries.len();
        bytes += index.approx_resident_bytes();
    }
    (guard.len(), entries, bytes)
}

/// Identity of one indexable file (or file group) inside a store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexFileSpec {
    /// Stable key, usually the file path or session id.
    pub key: String,
    pub mtime_ms: u64,
    pub size: u64,
}

#[derive(Debug, Clone)]
struct IndexEntry {
    key: String,
    mtime_ms: u64,
    size: u64,
    overflow: bool,
    /// Bloom filter over the entry's token hashes; see [`TokenBloom`].
    tokens: TokenBloom,
}

/// Compact token-membership filter for one indexed file.
///
/// Sized from the distinct-token count at [`BLOOM_BITS_PER_TOKEN`] bits/token
/// (rounded up to a power-of-two word count so probe positions reduce with a
/// mask instead of a modulo). Shared via `Arc` so incremental rebuilds reuse
/// unchanged entries without copying filter bits.
#[derive(Debug, Clone, Default)]
struct TokenBloom {
    /// Number of distinct tokens inserted, kept for size accounting/tests.
    token_count: u32,
    bits: Arc<[u64]>,
}

impl TokenBloom {
    /// Build a filter from deduplicated token hashes.
    fn from_hashes<'a>(hashes: impl ExactSizeIterator<Item = &'a u32>) -> Self {
        let count = hashes.len();
        if count == 0 {
            return Self::default();
        }
        let min_bits = count.saturating_mul(BLOOM_BITS_PER_TOKEN).max(64);
        let words = (min_bits / 64).next_power_of_two();
        let mut bits = vec![0u64; words];
        let mask = (words as u64 * 64) - 1;
        for &hash in hashes {
            for probe in Self::probe_positions(hash) {
                let bit = probe & mask;
                bits[(bit / 64) as usize] |= 1u64 << (bit % 64);
            }
        }
        Self {
            token_count: count as u32,
            bits: bits.into(),
        }
    }

    /// Might `hash` have been inserted? False positives possible, false
    /// negatives are not.
    fn contains(&self, hash: u32) -> bool {
        if self.bits.is_empty() {
            return false;
        }
        let mask = (self.bits.len() as u64 * 64) - 1;
        Self::probe_positions(hash).into_iter().all(|probe| {
            let bit = probe & mask;
            self.bits[(bit / 64) as usize] & (1u64 << (bit % 64)) != 0
        })
    }

    /// Derive [`BLOOM_HASHES`] probe positions from one 32-bit token hash via
    /// splitmix64-style mixing (double hashing: g_i = h1 + i*h2).
    fn probe_positions(hash: u32) -> [u64; BLOOM_HASHES as usize] {
        let mut x = (hash as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^= x >> 31;
        let h1 = x;
        let h2 = (x >> 32) | 1; // odd so strides cover the space
        let mut probes = [0u64; BLOOM_HASHES as usize];
        for (i, probe) in probes.iter_mut().enumerate() {
            *probe = h1.wrapping_add(h2.wrapping_mul(i as u64));
        }
        probes
    }
}

#[derive(Debug, Default)]
pub struct TokenHashIndex {
    entries: Vec<IndexEntry>,
}

/// FNV-1a 32-bit hash over the token bytes.
pub fn hash_token(token: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &byte in token.as_bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

#[cfg(test)]
#[path = "session_search_index_normalization_tests.rs"]
mod normalization_tests;

/// One reusable read window per worker. Only distinct, indexable u32 hashes
/// survive across windows, never the input strings or a list of occurrences.
pub(super) struct IndexTokens {
    buf: Vec<u8>,
    partial: String,
    hashes: HashSet<u32>,
}

impl IndexTokens {
    fn new() -> Self {
        Self {
            buf: vec![0; INDEX_CHUNK_BYTES],
            partial: String::with_capacity(MAX_INDEX_TOKEN_LEN + 4),
            hashes: HashSet::new(),
        }
    }

    /// Each input was separated by a space or newline in the old combined
    /// text. End each token and its Unicode case context at those same points.
    pub(super) fn index_file(
        &mut self,
        path: &Path,
        journal: Option<&Path>,
        metadata: &[&str],
    ) -> Option<()> {
        for field in metadata {
            self.read(field.as_bytes())?;
        }
        // Unlike the optional journal, the primary file must be readable.
        // Leave it an always-candidate rather than index metadata alone.
        let Ok(file) = File::open(path) else {
            return None;
        };
        self.read(file)?;
        if let Some(path) = journal {
            match File::open(path) {
                Ok(file) => self.read(file)?,
                Err(err) if err.kind() == ErrorKind::NotFound => (),
                Err(_) => return None,
            }
        }
        Some(())
    }

    fn read(&mut self, mut input: impl Read) -> Option<()> {
        let mut filled = 0;
        let mut open_left = false;
        self.partial.clear();
        loop {
            while filled < self.buf.len() {
                match input.read(&mut self.buf[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => return None,
                }
            }
            let eof = filled < self.buf.len();
            let valid = match std::str::from_utf8_mut(&mut self.buf[..filled]) {
                Ok(text) => text,
                // Leave a split UTF-8 scalar in the window for the next read.
                Err(err) if !eof && err.error_len().is_none() => {
                    let Ok(prefix) = std::str::from_utf8_mut(&mut self.buf[..err.valid_up_to()])
                    else {
                        return None;
                    };
                    prefix
                }
                Err(_) => return None,
            };
            let (end, open_right) = if eof {
                (valid.len(), false)
            } else {
                window_end(valid)
            };
            let text = &mut valid[..end];
            if text.is_ascii() {
                text.make_ascii_lowercase();
                Self::hash_chunk(&mut self.hashes, text, &mut self.partial)?;
            } else {
                // Only capital sigma lowercases contextually. On a forced cut
                // through an exceptionally long run without a context break,
                // fail open rather than guessing which sigma a query will use.
                if (open_left
                    && text
                        .split_once('Σ')
                        .is_some_and(|(left, _)| !left.contains(case_anchor)))
                    || (open_right
                        && text
                            .rsplit_once('Σ')
                            .is_some_and(|(_, right)| !right.contains(case_anchor)))
                {
                    return None;
                }
                Self::hash_chunk(&mut self.hashes, &text.to_lowercase(), &mut self.partial)?;
            }
            if eof {
                return add_token(&mut self.hashes, &self.partial);
            }
            self.buf.copy_within(end..filled, 0);
            filled -= end;
            open_left = open_right;
        }
    }

    fn hash_chunk(hashes: &mut HashSet<u32>, text: &str, partial: &mut String) -> Option<()> {
        let mut words = text.split(|c: char| !c.is_alphanumeric());
        let tail = words.next_back().unwrap_or_default();
        if let Some(first) = words.next() {
            append_fragment(partial, first);
            add_token(hashes, partial)?;
            partial.clear();
            for word in words {
                add_token(hashes, word)?;
            }
        }
        append_fragment(partial, tail);
        Some(())
    }
}

fn append_fragment(partial: &mut String, fragment: &str) {
    // One extra scalar is enough to flag an overlong token, even for a
    // multi-megabyte base64 run crossing many windows.
    if partial.len() <= MAX_INDEX_TOKEN_LEN {
        let end = fragment.ceil_char_boundary(MAX_INDEX_TOKEN_LEN + 1 - partial.len());
        partial.push_str(&fragment[..end]);
    }
}

fn add_token(hashes: &mut HashSet<u32>, token: &str) -> Option<()> {
    if token.len() <= MAX_INDEX_TOKEN_LEN
        && (token.chars().nth(1).is_some()
            || token.as_bytes().first().is_some_and(u8::is_ascii_digit))
        && !jcode_session_types::is_session_search_stop_word(token)
    {
        hashes.insert(hash_token(token));
        if hashes.len() > MAX_TOKENS_PER_FILE {
            return None;
        }
    }
    Some(())
}

// Whitespace and JSON delimiters end case context. Two adjacent ASCII
// alphanumerics also make a safe cut: neither can be case-ignorable, so each
// half has the context it needs. The token itself can span such a cut.
fn case_anchor(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || c.is_whitespace()
        || matches!(c, '"' | ',' | '[' | ']' | '{' | '}' | '\\')
}

fn window_end(text: &str) -> (usize, bool) {
    let mut right_anchor = false;
    for (i, c) in text.char_indices().rev() {
        if i < text.len() / 2 {
            break;
        }
        if case_anchor(c) {
            if !c.is_ascii_alphanumeric() || right_anchor {
                return (i + c.len_utf8(), false);
            }
            right_anchor = true;
        } else {
            right_anchor = false;
        }
    }
    (text.len(), true)
}

impl TokenHashIndex {
    /// Return spec indices that plausibly match `terms` under the
    /// `min_term_matches` threshold. Overflowed and unreadable entries are
    /// always candidates so recall never regresses.
    pub fn candidate_slots(&self, terms: &[String], min_term_matches: usize) -> Vec<usize> {
        let term_hashes: Vec<Option<u32>> = terms
            .iter()
            .map(|term| (term.len() <= MAX_INDEX_TOKEN_LEN).then(|| hash_token(term)))
            .collect();

        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                if entry.overflow {
                    return true;
                }
                let matched = term_hashes
                    .iter()
                    .filter(|hash| match hash {
                        // Query term too long to be indexed: assume present.
                        None => true,
                        Some(hash) => entry.tokens.contains(*hash),
                    })
                    .count();
                matched >= min_term_matches.max(1)
            })
            .map(|(slot, _)| slot)
            .collect()
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Approximate resident bytes of this index (entries + filter bits +
    /// keys). Used by memory attribution so `server:memory` can explain the
    /// session-search cache instead of leaving it as unattributed heap.
    pub fn approx_resident_bytes(&self) -> usize {
        self.entries
            .iter()
            .map(|entry| {
                std::mem::size_of::<IndexEntry>() + entry.key.len() + entry.tokens.bits.len() * 8
            })
            .sum()
    }

    fn matches_specs(&self, specs: &[IndexFileSpec]) -> bool {
        self.entries.len() == specs.len()
            && self.entries.iter().zip(specs).all(|(entry, spec)| {
                entry.key == spec.key && entry.mtime_ms == spec.mtime_ms && entry.size == spec.size
            })
    }

    fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut buf = Vec::with_capacity(64 + self.entries.len() * 48);
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&VERSION.to_le_bytes());
        buf.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for entry in &self.entries {
            let key_bytes = entry.key.as_bytes();
            buf.extend_from_slice(&(key_bytes.len() as u16).to_le_bytes());
            buf.extend_from_slice(key_bytes);
            buf.extend_from_slice(&entry.mtime_ms.to_le_bytes());
            buf.extend_from_slice(&entry.size.to_le_bytes());
            buf.push(u8::from(entry.overflow));
            buf.extend_from_slice(&entry.tokens.token_count.to_le_bytes());
            buf.extend_from_slice(&(entry.tokens.bits.len() as u32).to_le_bytes());
        }
        for entry in &self.entries {
            for word in entry.tokens.bits.iter() {
                buf.extend_from_slice(&word.to_le_bytes());
            }
        }
        let tmp = path.with_extension("bin.tmp");
        std::fs::write(&tmp, &buf)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read(path)?;
        let mut cursor = Cursor::new(&raw);
        if cursor.take(4)? != MAGIC {
            bail!("bad magic");
        }
        if cursor.read_u32()? != VERSION {
            bail!("version mismatch");
        }
        let entry_count = cursor.read_u32()? as usize;
        let mut metas = Vec::with_capacity(entry_count);
        for _ in 0..entry_count {
            let key_len = cursor.read_u16()? as usize;
            let key = std::str::from_utf8(cursor.take(key_len)?)
                .context("invalid key")?
                .to_string();
            let mtime_ms = cursor.read_u64()?;
            let size = cursor.read_u64()?;
            let overflow = cursor.take(1)?[0] != 0;
            let token_count = cursor.read_u32()? as usize;
            let word_count = cursor.read_u32()? as usize;
            metas.push((key, mtime_ms, size, overflow, token_count, word_count));
        }
        let mut entries = Vec::with_capacity(entry_count);
        for (key, mtime_ms, size, overflow, token_count, word_count) in metas {
            let bytes = cursor.take(word_count * 8)?;
            let bits: Vec<u64> = bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|chunk| u64::from_le_bytes(*chunk))
                .collect();
            entries.push(IndexEntry {
                key,
                mtime_ms,
                size,
                overflow,
                tokens: TokenBloom {
                    token_count: token_count as u32,
                    bits: bits.into(),
                },
            });
        }
        Ok(Self { entries })
    }
}

struct Cursor<'a> {
    raw: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(raw: &'a [u8]) -> Self {
        Self { raw, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|&end| end <= self.raw.len())
            .context("truncated index file")?;
        let slice = &self.raw[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u16(&mut self) -> Result<u16> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn read_u32(&mut self) -> Result<u32> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_u64(&mut self) -> Result<u64> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }
}

/// Load, incrementally update, and persist the index at `index_path` so it
/// exactly covers `specs` (in order). `index_slot` streams the searchable text
/// for one slot. Returning `None` leaves the entry overflow (always-candidate)
/// so a partially read file can never exclude a search result.
pub(super) fn build_or_update(
    index_path: &Path,
    specs: &[IndexFileSpec],
    index_slot: &(dyn Fn(usize, &mut IndexTokens) -> Option<()> + Sync),
) -> Result<Arc<TokenHashIndex>> {
    let cache = INDEX_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(index) = guard.get(index_path)
        && index.matches_specs(specs)
    {
        return Ok(Arc::clone(index));
    }

    let previous = TokenHashIndex::load(index_path).unwrap_or_default();
    let mut previous_by_key: HashMap<&str, &IndexEntry> = HashMap::new();
    for entry in &previous.entries {
        previous_by_key.insert(entry.key.as_str(), entry);
    }

    // Fill stale entries in place. A failed worker must not shift the mapping
    // from slot numbers to files or leave a partial filter behind.
    let mut entries: Vec<_> = specs
        .iter()
        .map(|spec| IndexEntry {
            key: spec.key.clone(),
            mtime_ms: spec.mtime_ms,
            size: spec.size,
            overflow: true,
            tokens: TokenBloom::default(),
        })
        .collect();
    let mut stale_slots = Vec::new();
    for (slot, entry) in entries.iter_mut().enumerate() {
        match previous_by_key.get(entry.key.as_str()) {
            Some(old) if old.mtime_ms == entry.mtime_ms && old.size == entry.size => {
                entry.overflow = old.overflow;
                entry.tokens = old.tokens.clone();
            }
            _ => stale_slots.push((slot, entry)),
        }
    }

    let changed = !stale_slots.is_empty() || previous.entries.len() != specs.len();
    tokenize_slots_parallel(&mut stale_slots, index_slot);
    let index = TokenHashIndex { entries };
    if changed && let Err(err) = index.save(index_path) {
        crate::logging::warn(&format!(
            "session_search index save failed for {}: {err}",
            index_path.display()
        ));
    }
    let index = Arc::new(index);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(index_path.to_path_buf(), Arc::clone(&index));
    }
    Ok(index)
}

fn tokenize_slots_parallel(
    stale_slots: &mut [(usize, &mut IndexEntry)],
    index_slot: &(dyn Fn(usize, &mut IndexTokens) -> Option<()> + Sync),
) {
    if stale_slots.is_empty() {
        return;
    }
    let thread_count = INDEX_THREADS.min(stale_slots.len());
    let chunk_size = stale_slots.len().div_ceil(thread_count);

    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for chunk in stale_slots.chunks_mut(chunk_size) {
            handles.push(scope.spawn(move || {
                let mut tokens = IndexTokens::new();
                for (slot, entry) in chunk {
                    tokens.hashes.clear();
                    if index_slot(*slot, &mut tokens).is_some() {
                        entry.tokens = TokenBloom::from_hashes(tokens.hashes.iter());
                        entry.overflow = false;
                    }
                }
            }));
        }
        for handle in handles {
            if handle.join().is_err() {
                crate::logging::warn(
                    "session_search index worker panicked; keeping unfinished files as candidates",
                );
            }
        }
    });
}

/// Stat helper returning `(mtime_ms, size)`, or zeros when unavailable.
pub fn stat_ms_size(path: &Path) -> (u64, u64) {
    match std::fs::metadata(path) {
        Ok(meta) => {
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::SystemTime::UNIX_EPOCH).ok())
                .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
                .unwrap_or(0);
            (mtime_ms, meta.len())
        }
        Err(_) => (0, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(key: &str, mtime_ms: u64, size: u64) -> IndexFileSpec {
        IndexFileSpec {
            key: key.to_string(),
            mtime_ms,
            size,
        }
    }

    #[test]
    fn candidates_respect_min_term_matches_and_wildcards() {
        let texts = ["alpha beta gamma", "alpha delta", "unrelated words"];
        let specs: Vec<IndexFileSpec> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| spec(&format!("file-{i}"), 1, text.len() as u64))
            .collect();
        let temp = tempfile::TempDir::new().expect("temp dir");
        let index_path = temp.path().join("index.bin");
        let index = build_or_update(&index_path, &specs, &|slot, tokens| {
            tokens.read(texts[slot].as_bytes())
        })
        .expect("build index");

        let terms = vec!["alpha".to_string(), "beta".to_string()];
        assert_eq!(index.candidate_slots(&terms, 2), vec![0]);
        assert_eq!(index.candidate_slots(&terms, 1), vec![0, 1]);

        // Terms longer than the index cap match everything.
        let long_term = vec!["x".repeat(MAX_INDEX_TOKEN_LEN + 1)];
        assert_eq!(index.candidate_slots(&long_term, 1), vec![0, 1, 2]);
    }

    #[test]
    fn incremental_update_reuses_unchanged_entries_and_persists() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let index_path = temp.path().join("index.bin");

        let specs = vec![spec("a", 1, 10), spec("b", 1, 10)];
        let texts = std::sync::Mutex::new(vec!["needle one", "other two"]);
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let read = |slot: usize, tokens: &mut IndexTokens| {
            reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokens.read(texts.lock().unwrap()[slot].as_bytes())
        };

        let index = build_or_update(&index_path, &specs, &read).expect("build");
        assert_eq!(index.len(), 2);
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(index.candidate_slots(&["needle".to_string()], 1), vec![0]);

        // Change only file b; a must not be re-read.
        texts.lock().unwrap()[1] = "needle three";
        let specs = vec![spec("a", 1, 10), spec("b", 2, 12)];
        let index = build_or_update(&index_path, &specs, &read).expect("update");
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert_eq!(
            index.candidate_slots(&["needle".to_string()], 1),
            vec![0, 1]
        );

        // Round-trip through disk (bypass in-memory cache with a fresh load).
        let loaded = TokenHashIndex::load(&index_path).expect("load");
        assert!(loaded.matches_specs(&specs));
        assert_eq!(
            loaded.candidate_slots(&["needle".to_string()], 1),
            vec![0, 1]
        );
    }

    #[test]
    fn unreadable_files_stay_candidates() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let index_path = temp.path().join("index.bin");
        let specs = vec![spec("gone", 5, 5)];
        let index = build_or_update(&index_path, &specs, &|_, _| None).expect("build");
        assert_eq!(index.candidate_slots(&["anything".to_string()], 1), vec![0]);
    }

    #[test]
    fn snapshot_and_journal_are_separate_streams_and_corruption_discards_partial_filter() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("index.bin");
        let snapshot = temp.path().join("snapshot.json");
        let journal = temp.path().join("journal.jsonl");
        std::fs::write(
            &snapshot,
            format!("{} snapshotword", "A".repeat(INDEX_CHUNK_BYTES * 3)),
        )
        .unwrap();
        let build = |mtime| {
            let specs = [spec("file", mtime, 42)];
            build_or_update(&path, &specs, &|_, tokens| {
                tokens.index_file(&snapshot, Some(&journal), &["metadataword", "ΟΣ"])
            })
            .unwrap()
        };

        let without_journal = build(1);
        assert!(!without_journal.entries[0].overflow);
        assert_eq!(without_journal.entries[0].tokens.token_count, 3);
        std::fs::write(&journal, "journalword").unwrap();
        let index = build(2);
        assert!(!index.entries[0].overflow);
        assert_eq!(index.entries[0].tokens.token_count, 4);
        for word in ["metadataword", "ος", "snapshotword", "journalword"] {
            assert!(index.entries[0].tokens.contains(hash_token(word)));
        }
        let bytes = std::fs::read(&path).unwrap();
        assert!(
            !bytes
                .windows(b"snapshotword".len())
                .any(|w| w == b"snapshotword")
        );

        std::fs::write(&journal, b"journalword \xff").unwrap();
        let corrupt = build(3);
        assert!(corrupt.entries[0].overflow);
        assert!(corrupt.entries[0].tokens.bits.is_empty());
        let loaded = TokenHashIndex::load(&path).unwrap();
        assert_eq!(loaded.candidate_slots(&["unseen".to_owned()], 1), [0]);
    }

    #[test]
    fn failed_slots_do_not_leak_tokens_or_shift_the_next_file() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("index.bin");
        let specs: Vec<_> = (0..INDEX_THREADS * 2)
            .map(|i| spec(&format!("key{i}"), 1, 2))
            .collect();
        let index = build_or_update(&path, &specs, &|slot, tokens| {
            tokens.read(format!("word{slot}").as_bytes())?;
            (slot % 2 == 1).then_some(())
        })
        .unwrap();
        assert!(index.matches_specs(&specs));
        for (slot, entry) in index.entries.iter().enumerate() {
            if slot % 2 == 0 {
                assert!(entry.overflow);
            } else {
                assert!(!entry.overflow);
                assert_eq!(entry.tokens.token_count, 1);
                assert!(entry.tokens.contains(hash_token(&format!("word{slot}"))));
            }
        }
        let cached = build_or_update(&path, &specs, &|_, _| panic!("unexpected reread")).unwrap();
        assert!(Arc::ptr_eq(&index, &cached));
    }

    /// Bloom filters must never produce false negatives: every inserted token
    /// must be reported present, across a range of set sizes.
    #[test]
    fn bloom_has_no_false_negatives() {
        for count in [1usize, 3, 64, 1000, 20_000] {
            let hashes: Vec<u32> = (0..count as u32)
                .map(|i| hash_token(&format!("token-{i}")))
                .collect();
            let bloom = TokenBloom::from_hashes(hashes.iter());
            for hash in &hashes {
                assert!(bloom.contains(*hash), "false negative at set size {count}");
            }
        }
    }

    /// The false-positive rate at the configured sizing must stay near the
    /// design point (~2-3%), well under 10% even with collision noise.
    #[test]
    fn bloom_false_positive_rate_is_bounded() {
        let hashes: Vec<u32> = (0..10_000u32)
            .map(|i| hash_token(&format!("present-{i}")))
            .collect();
        let bloom = TokenBloom::from_hashes(hashes.iter());
        let mut false_positives = 0usize;
        const PROBES: usize = 20_000;
        for i in 0..PROBES {
            if bloom.contains(hash_token(&format!("absent-{i}"))) {
                false_positives += 1;
            }
        }
        let rate = false_positives as f64 / PROBES as f64;
        assert!(
            rate < 0.10,
            "bloom false-positive rate {rate:.3} exceeds bound (sizing regression?)"
        );
    }

    /// The Bloom representation must be materially smaller than the exact
    /// 4-bytes/token encoding it replaced. This is the memory win this change
    /// exists for; fail if sizing regresses past half the old cost.
    #[test]
    fn bloom_is_smaller_than_exact_token_sets() {
        let token_count = 50_000usize;
        let hashes: Vec<u32> = (0..token_count as u32)
            .map(|i| hash_token(&format!("tok-{i}")))
            .collect();
        let bloom = TokenBloom::from_hashes(hashes.iter());
        let bloom_bytes = bloom.bits.len() * 8;
        let exact_bytes = hashes.len() * 4;
        assert!(
            bloom_bytes * 2 <= exact_bytes,
            "bloom {bloom_bytes}B should be at most half of exact {exact_bytes}B"
        );
    }

    /// approx_resident_bytes must reflect the dominant cost (filter bits).
    #[test]
    fn approx_resident_bytes_tracks_filter_size() {
        let texts = ["alpha beta gamma delta", "tiny"];
        let specs: Vec<IndexFileSpec> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| spec(&format!("f{i}"), 1, text.len() as u64))
            .collect();
        let temp = tempfile::TempDir::new().expect("temp dir");
        let index = build_or_update(&temp.path().join("index.bin"), &specs, &|slot, tokens| {
            tokens.read(texts[slot].as_bytes())
        })
        .expect("build");
        let bytes = index.approx_resident_bytes();
        let min_expected: usize = index
            .entries
            .iter()
            .map(|entry| entry.tokens.bits.len() * 8)
            .sum();
        assert!(
            bytes >= min_expected,
            "{bytes} < filter bits {min_expected}"
        );
    }
}
