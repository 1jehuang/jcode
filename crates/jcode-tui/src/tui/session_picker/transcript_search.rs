//! Incremental fuzzy and full-transcript search without typing delays.
//! All matching, including literal metadata and identity fields, runs on
//! cancellable workers. The UI only consumes bounded batches of rank evidence.
use super::loading::search_query_tokens;
#[path = "transcript_search_shard_search.rs"]
mod shard_search;

use super::{ResumeTarget, SessionInfo};
use serde::de::DeserializeSeed;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

mod text_cache;
mod word_scores;
use word_scores::WordScores;
pub(super) mod source;
mod token_cache;
mod warmup;
use source::Source;

#[cfg(test)]
const IMMEDIATE_METADATA_BYTES: usize = 1024 * 1024;

/// Keep a retyped user message separate from generated summaries. A title
/// must never satisfy or suppress the follow-up prompt search.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct SearchRank {
    opening_prompt: usize,
    summary_phrase: usize,
    /// Sum of per-token origin weights scaled by word rarity: user prompts
    /// beat replies, which beat tool calls, tool output, and reasoning, and a
    /// rare word outweighs ones found in most sessions. Ranked above literal
    /// so a single typo cannot sink a session with strong, distinctive hits.
    source_weight: u32,
    literal: bool,
    exact_field: bool,
    intent_terms: usize,
    /// Bounded topical evidence from indexed user text, not titles or
    /// agent/tool chatter. Repeated mentions beat a one-off incidental hit.
    user_mentions: usize,
    metadata_terms: usize,
    whole_terms: usize,
    score: i64,
}

pub(super) fn literal_metadata_rank(index: &str, tokens: &[String]) -> SearchRank {
    let mut metadata_terms = 0;
    let mut whole_terms = 0;
    for token in tokens {
        let mut matches = index.match_indices(token.as_str()).peekable();
        if matches.peek().is_none() {
            continue;
        }
        metadata_terms += 1;
        // Search only occurrences, rather than splitting the entire index
        // again for each query term. Boundaries retain Unicode word semantics.
        if token.chars().all(char::is_alphanumeric)
            && matches.any(|(start, matched)| {
                let end = start + matched.len();
                !index[..start]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric)
                    && !index[end..]
                        .chars()
                        .next()
                        .is_some_and(char::is_alphanumeric)
            })
        {
            whole_terms += 1;
        }
    }
    SearchRank {
        opening_prompt: 0,
        summary_phrase: 0,
        source_weight: 0,
        literal: metadata_terms == tokens.len(),
        user_mentions: source::user_mentions(index, tokens),
        intent_terms: 0,
        exact_field: false,
        metadata_terms,
        whole_terms,
        score: 0,
    }
}

#[cfg(test)]
pub(super) fn exact_metadata_field(session: &SessionInfo, query: &str) -> bool {
    [&session.title, &session.short_name, &session.id]
        .iter()
        .any(|field| normalized_equals(field, query))
        || session
            .save_label
            .as_ref()
            .is_some_and(|label| normalized_equals(label, query))
}

fn normalized_equals(field: &str, query: &str) -> bool {
    let field = field.trim();
    if field.is_ascii() && query.is_ascii() {
        field.eq_ignore_ascii_case(query)
    } else {
        field.to_lowercase() == query
    }
}

pub(super) fn lowercase_field(field: &str) -> std::borrow::Cow<'_, str> {
    if field.is_ascii() && !field.bytes().any(|byte| byte.is_ascii_uppercase()) {
        std::borrow::Cow::Borrowed(field)
    } else {
        std::borrow::Cow::Owned(field.to_lowercase())
    }
}

impl SearchRank {
    #[cfg(test)]
    pub(super) fn with_intent_terms(mut self, terms: usize) -> Self {
        self.intent_terms = terms;
        self
    }

    pub(super) fn with_source_weight(mut self, weight: u32) -> Self {
        self.source_weight = weight;
        self
    }

    pub(super) fn with_exact_field(mut self, exact: bool) -> Self {
        self.exact_field = exact;
        self
    }
}

#[cfg(test)]
fn fuzzy_metadata_rank(index: &str, tokens: &[String]) -> SearchRank {
    fuzzy_metadata_rank_with_scores(index, tokens, &mut WordScores::default())
}

fn fuzzy_metadata_rank_with_scores(
    index: &str,
    tokens: &[String],
    scores: &mut WordScores,
) -> SearchRank {
    let mut rank = literal_metadata_rank(index, tokens);
    // Score every term, including terms already matched literally. Scoring
    // only the missing terms perversely rewarded candidates with fewer hits.
    rank.score = tokens
        .iter()
        .filter_map(|token| scores.best_score(token, index, false).map(i64::from))
        .sum();
    rank
}

/// Query-independent search inputs for one session. Shared with the worker
/// so that a keystroke never copies the metadata index on the UI thread.
pub(super) struct Entry {
    id: String,
    paths: Vec<PathBuf>,
    search_index: String,
    title: String,
    short_name: String,
    save_label: Option<String>,
    has_prompt: bool,
    opening_prompt: String,
    user_intention: String,
    intent_text: String,
    working_dir: Option<String>,
    server_name: Option<String>,
    cloud: bool,
    /// Resume time, so cold disk scans reach recent sessions first.
    recency: i64,
}

/// Bytes compared at each end of an index to detect an in-place refresh.
const INDEX_PROBE_BYTES: usize = 64;

impl Entry {
    fn new(session: &SessionInfo) -> Self {
        Self {
            id: session.id.clone(),
            paths: transcript_paths(session),
            search_index: session.search_index.clone(),
            title: session.title.clone(),
            short_name: session.short_name.clone(),
            save_label: session.save_label.clone(),
            working_dir: session.working_dir.clone(),
            server_name: session.server_name.clone(),
            cloud: session.server_icon.as_deref() == Some("☁"),
            recency: super::session_resume_time(session).timestamp(),
            has_prompt: session.first_user_prompt.is_some(),
            opening_prompt: session
                .first_user_prompt
                .as_deref()
                .unwrap_or("")
                .to_owned(),
            user_intention: session.user_intention.as_deref().unwrap_or("").to_owned(),
            intent_text: format!(
                "{}\n{}\n{}\n{}",
                session.title,
                session.save_label.as_deref().unwrap_or(""),
                session.user_intention.as_deref().unwrap_or(""),
                session.first_user_prompt.as_deref().unwrap_or(""),
            ),
        }
    }

    /// Cheap check that this entry still reflects `session`, so an unchanged
    /// history is reused across keystrokes without comparing whole indexes.
    fn describes(&self, session: &SessionInfo) -> bool {
        let (old, new) = (
            self.search_index.as_bytes(),
            session.search_index.as_bytes(),
        );
        let probe = INDEX_PROBE_BYTES.min(old.len());
        self.id == session.id
            && old.len() == new.len()
            && old[..probe] == new[..probe]
            && old[old.len() - probe..] == new[new.len() - probe..]
            && self.title == session.title
            && self.short_name == session.short_name
            && self.save_label == session.save_label
            && self.working_dir == session.working_dir
            && self.server_name == session.server_name
            && self.cloud == (session.server_icon.as_deref() == Some("☁"))
            && self.has_prompt == session.first_user_prompt.is_some()
            && self.opening_prompt == session.first_user_prompt.as_deref().unwrap_or("")
            && self.user_intention == session.user_intention.as_deref().unwrap_or("")
    }

    fn exact_field(&self, query: &str) -> bool {
        [
            &self.title,
            &self.short_name,
            &self.id,
            &self.user_intention,
        ]
        .iter()
        .any(|field| normalized_equals(field, query))
            || self
                .save_label
                .as_ref()
                .is_some_and(|label| normalized_equals(label, query))
    }

    fn identity_rank(&self, tokens: &[String]) -> (bool, bool, bool) {
        super::identity_search::rank_fields(
            [
                &self.id,
                &self.short_name,
                &self.title,
                self.save_label.as_deref().unwrap_or(""),
                self.working_dir.as_deref().unwrap_or(""),
                self.server_name.as_deref().unwrap_or(""),
            ],
            self.cloud,
            tokens,
        )
    }
}

struct Candidate {
    entry: Arc<Entry>,
    missing_tokens: Vec<String>,
    exact_field: bool,
    /// Per-token origin evidence from metadata, before transcript reads.
    prior: Vec<Option<Source>>,
}

impl std::ops::Deref for Candidate {
    type Target = Entry;
    fn deref(&self) -> &Entry {
        &self.entry
    }
}

/// Decide which sessions need worker evidence for `query`. With a deferred
/// (large) history this runs on the worker, never on the keystroke.
fn build_candidates(
    corpus: &[Arc<Entry>],
    query: &str,
    tokens: &[String],
    defer_metadata: bool,
) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    for entry in corpus {
        let missing_tokens: Vec<_> = tokens
            .iter()
            .filter(|token| defer_metadata || !entry.search_index.contains(token.as_str()))
            .cloned()
            .collect();
        // Literal metadata matches still go to the worker, which upgrades
        // their rank once it knows where in the transcript each word came from,
        // unless every word already comes from a user-intent field.
        if !defer_metadata && missing_tokens.is_empty() && (tokens.len() < 2 || !entry.has_prompt) {
            let intent = lowercase_field(&entry.intent_text);
            if tokens.iter().all(|token| intent.contains(token.as_str())) {
                continue;
            }
        }
        candidates.push(Candidate {
            entry: entry.clone(),
            missing_tokens,
            exact_field: entry.exact_field(query),
            prior: Vec::new(),
        });
    }
    candidates
}

/// Per-token metadata origins for the UI-thread ranking of sessions the worker
/// has not ranked yet. Uses the already lowercased intent fields.
#[cfg(test)]
pub(super) fn metadata_source_weight(
    intent_fields: &[&str],
    index: &str,
    tokens: &[String],
    idf: &[u32],
) -> u32 {
    source::weighted_source_weight(&source::metadata_sources(intent_fields, index, tokens), idf)
}

/// Transcript evidence: the first-match fuzzy score plus per-token origins.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Evidence {
    score: i64,
    sources: Vec<Option<Source>>,
}

/// Rank in memory before publishing results or opening transcripts. Keep this
/// on the background worker, not the render thread. Stable sorting preserves
/// the incoming order for equally promising candidates.
fn prioritize_candidates(
    candidates: Vec<Candidate>,
    phrase: &Option<PhraseQuery>,
    tokens: &[String],
    idf: &[u32],
    cancel: &AtomicBool,
) -> Vec<(Candidate, SearchRank)> {
    let phrase = phrase.as_ref();
    let mut ranked = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let mut rank = literal_metadata_rank(&candidate.search_index, tokens)
            .with_exact_field(candidate.exact_field);
        if let Some(phrase) = phrase {
            rank.opening_prompt = phrase.prompt_rank(&candidate.opening_prompt);
            rank.summary_phrase = phrase
                .rank(&candidate.user_intention)
                .max(phrase.rank(&candidate.title));
        }
        let intent = lowercase_field(&candidate.intent_text);
        rank.intent_terms = tokens
            .iter()
            .filter(|token| intent.contains(token.as_str()))
            .count();
        let opening = lowercase_field(&candidate.opening_prompt);
        let mut prior = source::metadata_sources(&[&opening], &candidate.search_index, tokens);
        for (origin, token) in prior.iter_mut().zip(tokens) {
            if intent.contains(token.as_str()) {
                *origin = source::stronger(*origin, Some(Source::Intent));
            }
        }
        drop(intent);
        let mut candidate = candidate;
        candidate.prior = prior;
        rank.source_weight = source::weighted_source_weight(&candidate.prior, idf);
        ranked.push((candidate, rank));
    }
    ranked.sort_by_key(|(_, rank)| std::cmp::Reverse(*rank));
    ranked
}

// A retyped request is stronger evidence than words scattered throughout a
// huge transcript. Compare contiguous word windows, allowing a few misspelled
// words without requiring every short function word to match literally.
#[cfg(test)]
fn opening_prompt_rank(prompt: &str, query: &str) -> usize {
    PhraseQuery::new(query).map_or(0, |phrase| phrase.prompt_rank(prompt))
}

fn phrase_words(text: &str, limit: usize) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(limit)
        .map(str::to_lowercase)
        .collect()
}

/// A multiword query prepared once and compared against many user prompts.
struct PhraseQuery {
    words: Vec<String>,
    compact: String,
    prepared: Vec<jcode_fuzzy::PreparedTokenQuery>,
}

impl PhraseQuery {
    fn new(query: &str) -> Option<Self> {
        let words = phrase_words(query, 256);
        if !(2..=64).contains(&words.len()) {
            return None;
        }
        Some(Self {
            compact: words.concat(),
            prepared: words
                .iter()
                .map(|word| jcode_fuzzy::PreparedTokenQuery::new(word))
                .collect(),
            words,
        })
    }

    fn rank(&self, prompt: &str) -> usize {
        self.rank_text(prompt, false)
    }

    fn prompt_rank(&self, prompt: &str) -> usize {
        self.rank_text(prompt, true)
    }

    fn rank_text(&self, prompt: &str, user: bool) -> usize {
        let prompt = phrase_words(prompt, 2048);
        let last_idx = self.words.len() - 1;
        let contains_keywords = |prompt: &[String]| {
            // Short keyword queries need all words in one user message, not
            // necessarily adjacent or in the order the user remembers them.
            // Allow prefix matching on the last token so mid-word typing keeps
            // the phrase rank stable.
            self.words.iter().enumerate().all(|(i, word)| {
                let needed = self.words[..=i].iter().filter(|w| *w == word).count();
                let is_last = i == last_idx;
                prompt
                    .iter()
                    .filter(|w| {
                        *w == word || (is_last && word.len() >= 2 && w.starts_with(word.as_str()))
                    })
                    .take(needed)
                    .count()
                    == needed
            })
        };
        if self.words.len() < 4 {
            return if contains_keywords(&prompt) {
                self.words.len()
            } else {
                0
            };
        }
        if prompt.len() + 1 < self.words.len() * 4 / 5 {
            return 0;
        }
        // Missing spaces ("ofhow") should not hide an otherwise exact request.
        if self.compact.chars().count() >= 16 && prompt.concat().contains(&self.compact) {
            return self.words.len();
        }
        let contiguous = prompt
            .windows(self.words.len())
            .filter_map(|window| {
                let matched = self
                    .words
                    .iter()
                    .zip(&self.prepared)
                    .zip(window)
                    .enumerate()
                    .filter(|(i, ((word, prepared), candidate))| {
                        word == candidate
                            || (*i == last_idx
                                && word.len() >= 2
                                && candidate.starts_with(word.as_str()))
                            || (word.len() >= 4
                                && candidate.len() <= 128
                                && prepared.matches_search_text(candidate))
                    })
                    .count();
                (matched * 5 >= self.words.len() * 4).then_some(matched)
            })
            .max()
            .unwrap_or(0);
        // A remembered cluster of keywords in one real message is still
        // stronger than a generated title, but weaker than a retyped phrase.
        if contiguous == 0
            && user
            && self.words.len() <= 8
            && contains_keywords(&prompt)
            && prompt
                .windows(prompt.len().min(self.words.len() + 2))
                .any(contains_keywords)
        {
            return 1;
        }
        contiguous
    }
}

/// Best retyped-request match across every user prompt in a transcript, not
/// only the opening one. Later follow-ups ("okay lets do that") are what
/// people remember and retype just as often.
fn user_prompt_phrase_rank(paths: &[PathBuf], phrase: &PhraseQuery, cancel: &AtomicBool) -> usize {
    let mut sink = PhraseSink {
        phrase,
        best: 0,
        cancel,
    };
    for path in paths {
        if cancel.load(Ordering::Relaxed) || sink.best == phrase.words.len() {
            break;
        }
        if let Some(segments) = text_cache::segments(path, cancel) {
            for (text, source) in segments.iter() {
                if cancel.load(Ordering::Relaxed) {
                    return 0;
                }
                if source == Source::User {
                    sink.best = sink.best.max(phrase.prompt_rank(text));
                    if sink.best == phrase.words.len() {
                        return sink.best;
                    }
                }
            }
            continue;
        }
        stream_file(path, &mut sink, cancel);
    }
    sink.best
}

struct PhraseSink<'a> {
    phrase: &'a PhraseQuery,
    best: usize,
    cancel: &'a AtomicBool,
}

impl source::Sink for PhraseSink<'_> {
    fn text(&mut self, text: &str, source: Source) -> Result<(), &'static str> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err("search cancelled");
        }
        if source == Source::User {
            self.best = self.best.max(self.phrase.prompt_rank(text));
            if self.best == self.phrase.words.len() {
                return Err("search complete");
            }
        }
        Ok(())
    }
}

/// Stream a transcript too large for the text cache through a sink.
fn stream_file<S: source::Sink>(path: &Path, sink: &mut S, cancel: &AtomicBool) {
    let Ok(file) = std::fs::File::open(path) else {
        return;
    };
    let mut reader = BufReader::with_capacity(
        64 * 1024,
        CancellableReader {
            reader: file,
            cancel,
        },
    );
    if path.extension().is_some_and(|ext| ext == "jsonl") {
        let mut line = Vec::new();
        while !cancel.load(Ordering::Relaxed) {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if let Err(error) = source::Walk::new(&mut *sink)
                        .deserialize(&mut serde_json::Deserializer::from_slice(&line))
                    {
                        crate::logging::debug(&format!(
                            "Skipping invalid transcript search record: {error}"
                        ));
                    }
                }
            }
        }
        return;
    }
    let mut deserializer = serde_json::Deserializer::from_reader(reader);
    while source::Walk::new(&mut *sink)
        .deserialize(&mut deserializer)
        .is_ok()
    {}
}

type IdentityRanks = HashMap<String, (bool, bool, bool)>;

#[derive(Default)]
pub(super) struct TranscriptSearch {
    query: String,
    /// One shared entry per session, reused across queries.
    corpus: Vec<Arc<Entry>>,
    candidates: Vec<Candidate>,
    started_at: Option<Instant>,
    receiver: Option<mpsc::Receiver<(String, SearchRank)>>,
    cancel: Arc<AtomicBool>,
    ranks: HashMap<String, SearchRank>,
    defer_metadata: bool,
    /// Per-token rarity weights, computed by the worker before any rank.
    idf: Arc<std::sync::OnceLock<Vec<u32>>>,
    identities: Arc<std::sync::OnceLock<IdentityRanks>>,
    /// Results of the same query against the previous session list. Shown
    /// until the restarted worker reports, so a background list refresh does
    /// not blank the results the user is already looking at.
    inherited: Option<Inherited>,
    inherited_identities: Option<IdentityRanks>,
}

struct Inherited {
    query: String,
    ranks: HashMap<String, SearchRank>,
    identities: Option<IdentityRanks>,
}

impl Drop for TranscriptSearch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl TranscriptSearch {
    /// Start over for a refreshed session list, keeping this query's results
    /// visible until the new search reports.
    pub(super) fn restart_for_refreshed_list(&mut self) {
        let previous = std::mem::take(self);
        if previous.query.is_empty() || previous.ranks.is_empty() {
            return;
        }
        let identities = previous
            .identities
            .get()
            .cloned()
            .or_else(|| previous.inherited_identities.clone());
        self.inherited = Some(Inherited {
            query: previous.query.clone(),
            ranks: previous.ranks.clone(),
            identities,
        });
    }

    pub(super) fn reset<'a>(
        &mut self,
        query: &str,
        sessions: impl Iterator<Item = &'a SessionInfo>,
    ) {
        if self.query == query {
            return;
        }
        let inherited = self
            .inherited
            .take()
            .filter(|inherited| inherited.query == query);
        // Reuse every unchanged entry. Only a new or refreshed session copies
        // its metadata index, so typing costs no per-keystroke megabytes.
        let mut previous = std::mem::take(&mut self.corpus).into_iter();
        let corpus: Vec<Arc<Entry>> = sessions
            .map(|session| match previous.next() {
                Some(entry) if entry.describes(session) => entry,
                _ => Arc::new(Entry::new(session)),
            })
            .collect();
        *self = Self::default();
        self.corpus = corpus;
        self.query = query.to_string();
        if let Some(inherited) = inherited {
            self.ranks = inherited.ranks;
            self.inherited_identities = inherited.identities;
        }
        if query.is_empty() {
            return;
        }
        self.defer_metadata = true;
        // Candidate selection touches every index and always belongs to the
        // worker, including tiny histories.
        if !self.corpus.is_empty() {
            self.started_at = Some(Instant::now());
        }
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.ranks.contains_key(id)
    }

    #[cfg(test)]
    pub(super) fn contains_literal(&self, id: &str) -> bool {
        self.ranks.get(id).is_some_and(|rank| rank.literal)
    }

    pub(super) fn rank(&self, id: &str) -> SearchRank {
        self.ranks
            .get(id)
            .map_or_else(SearchRank::default, |rank| *rank)
    }

    pub(super) fn identity_rank(&self, id: &str) -> (bool, bool, bool) {
        self.identities
            .get()
            .or(self.inherited_identities.as_ref())
            .and_then(|identities| identities.get(id).copied())
            .unwrap_or((false, false, false))
    }

    /// Rarity weights for the current query, once the worker computed them.
    #[cfg(test)]
    pub(super) fn idf(&self) -> &[u32] {
        self.idf.get().map_or(&[], Vec::as_slice)
    }

    /// The worker reported at least one match for the current query.
    pub(super) fn has_results(&self) -> bool {
        !self.ranks.is_empty()
    }

    pub(super) fn defers_metadata(&self) -> bool {
        self.defer_metadata
    }

    pub(super) fn pending(&self) -> bool {
        self.started_at.is_some() || self.receiver.is_some()
    }
}

/// Parallel shards for one query. Bounded so search never starves the UI and
/// small session lists do not pay for idle threads.
fn search_workers(candidates: usize) -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    (cores / 2).clamp(1, 8).min(candidates.div_ceil(16).max(1))
}

/// Sessions decoded ahead of the first query, most recent first. Bounded so
/// prefetch stays well inside the text cache's entry and byte budgets.
const PREFETCH_SESSIONS: usize = 96;

/// Start decoding the most recent transcripts as soon as the picker has its
/// session list, so typing begins against a warm cache.
pub(super) fn prefetch_recent<'a>(sessions: impl Iterator<Item = &'a SessionInfo>) {
    if cfg!(test) {
        return;
    }
    let mut recent: Vec<&SessionInfo> = sessions.collect();
    recent.sort_by(|a, b| b.last_message_time.cmp(&a.last_message_time));
    let paths = recent
        .into_iter()
        .take(PREFETCH_SESSIONS)
        .flat_map(|session| transcript_paths(session).into_iter().take(1))
        .collect();
    warmup::prefetch(paths);
}

fn transcript_paths(session: &SessionInfo) -> Vec<PathBuf> {
    match &session.resume_target {
        ResumeTarget::JcodeSession { session_id } => {
            // IDs must remain filename stems, not arbitrary paths.
            if session_id.contains(['/', '\\', '\0']) {
                return Vec::new();
            }
            let home = match crate::storage::jcode_dir() {
                Ok(home) => home,
                Err(error) => {
                    crate::logging::debug(&format!(
                        "Cannot locate transcripts for session {session_id}: {error}"
                    ));
                    return Vec::new();
                }
            };
            let dir = home.join("sessions");
            vec![
                // JSONL records use serde's fast slice parser, while snapshots
                // require its streaming reader. Search the journal first and
                // retain the snapshot fallback for compacted/legacy sessions.
                dir.join(format!("{session_id}.journal.jsonl")),
                dir.join(format!("{session_id}.json")),
            ]
        }
        ResumeTarget::ClaudeCodeSession { session_path, .. }
        | ResumeTarget::CodexSession { session_path, .. }
        | ResumeTarget::PiSession { session_path }
        | ResumeTarget::OpenCodeSession { session_path, .. }
        | ResumeTarget::CursorSession { session_path, .. } => vec![PathBuf::from(session_path)],
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanMode {
    /// Stop once every token is found.
    Literal,
    /// Typo-tolerant matching. Stop once every token is found.
    Fuzzy,
    /// Literal matching that keeps reading until every token was seen in a
    /// user prompt, so the rank reflects the strongest origin of each word.
    Classify,
}

struct Scan<'a> {
    tokens: &'a [String],
    found: Vec<bool>,
    /// Strongest origin each token was seen in so far.
    sources: Vec<Option<Source>>,
    cancel: &'a AtomicBool,
    fuzzy: bool,
    classify: bool,
    score: i64,
    scores: &'a mut WordScores,
}

impl<'a> Scan<'a> {
    /// `prior` marks tokens already satisfied by metadata and their origin.
    fn new(
        tokens: &'a [String],
        prior: &[Option<Source>],
        cancel: &'a AtomicBool,
        mode: ScanMode,
        scores: &'a mut WordScores,
    ) -> Self {
        let sources: Vec<_> = (0..tokens.len())
            .map(|index| prior.get(index).copied().flatten())
            .collect();
        Self {
            tokens,
            found: sources.iter().map(Option::is_some).collect(),
            sources,
            cancel,
            fuzzy: mode == ScanMode::Fuzzy,
            classify: mode == ScanMode::Classify,
            score: 0,
            scores,
        }
    }

    fn complete(&self) -> bool {
        if self.classify {
            self.sources
                .iter()
                .all(|source| *source == Some(Source::User))
        } else {
            self.found.iter().all(|found| *found)
        }
    }

    fn all_found(&self) -> bool {
        self.found.iter().all(|found| *found)
    }

    fn evidence(&self) -> Option<Evidence> {
        self.all_found().then(|| Evidence {
            score: self.score,
            sources: self.sources.clone(),
        })
    }

    fn normalized_text<E: serde::de::Error>(
        &mut self,
        lower: &str,
        source: Source,
    ) -> Result<(), E> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(E::custom("search cancelled"));
        }
        for ((token, found), best) in self
            .tokens
            .iter()
            .zip(&mut self.found)
            .zip(&mut self.sources)
        {
            if *found {
                // Only a stronger origin can change the rank. Skipping weaker
                // segments keeps tool dumps cheap once a token is found.
                if best.is_none_or(|best| source.weight() > best.weight())
                    && lower.contains(token.as_str())
                {
                    *best = Some(source);
                }
                continue;
            }
            if lower.contains(token.as_str()) {
                *found = true;
                *best = Some(source);
                if self.fuzzy {
                    self.score += i64::from(jcode_fuzzy::fuzzy_score(token, token).unwrap_or(0));
                }
            } else if self.fuzzy
                && token.chars().count() >= 4
                && token.chars().all(char::is_alphabetic)
            {
                // Score the words that actually matched, not unrelated
                // metadata. Bound DP work for URLs and minified output.
                // Transcript evidence prefers the closest word length
                // over an incidental longer prefix or suffix match.
                if let Some(score) = self.scores.best_search_score(token, lower) {
                    *found = true;
                    *best = Some(source);
                    self.score += i64::from(score);
                }
            }
        }
        if self.complete() {
            return Err(E::custom("search complete"));
        }
        Ok(())
    }
}

// Decode one JSON string at a time, including escaped Unicode and newlines.
// Do not materialize a many-MB session or mistake JSON field names for prose.
impl source::Sink for Scan<'_> {
    fn text(&mut self, text: &str, source: Source) -> Result<(), &'static str> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err("search cancelled");
        }
        self.normalized_text::<serde::de::value::Error>(&text.to_lowercase(), source)
            .map_err(|_| {
                if self.cancel.load(Ordering::Relaxed) {
                    "search cancelled"
                } else {
                    "search complete"
                }
            })
    }
}

/// Tokens outside `missing` were already satisfied by metadata.
fn fuzzy_prior(
    tokens: &[String],
    prior: &[Option<Source>],
    missing: &[String],
) -> Vec<Option<Source>> {
    tokens
        .iter()
        .enumerate()
        .map(|(index, token)| {
            if missing.contains(token) {
                None
            } else {
                prior
                    .get(index)
                    .copied()
                    .flatten()
                    .or(Some(Source::ToolOutput))
            }
        })
        .collect()
}

struct CancellableReader<'a> {
    reader: std::fs::File,
    cancel: &'a AtomicBool,
}
impl Read for CancellableReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("search cancelled"));
        }
        self.reader.read(buf)
    }
}

#[cfg(test)]
fn paths_match(paths: &[PathBuf], tokens: &[String], cancel: &AtomicBool) -> bool {
    paths_match_mode(paths, tokens, cancel, true)
}

#[cfg(test)]
fn paths_match_scored(paths: &[PathBuf], tokens: &[String], cancel: &AtomicBool) -> Option<i64> {
    scan_paths(paths, tokens, cancel, true)
}

#[cfg(test)]
fn paths_match_mode(
    paths: &[PathBuf],
    tokens: &[String],
    cancel: &AtomicBool,
    fuzzy: bool,
) -> bool {
    scan_paths(paths, tokens, cancel, fuzzy).is_some()
}

#[cfg(test)]
fn mode(fuzzy: bool) -> ScanMode {
    if fuzzy {
        ScanMode::Fuzzy
    } else {
        ScanMode::Literal
    }
}

#[cfg(test)]
fn scan_paths(
    paths: &[PathBuf],
    tokens: &[String],
    cancel: &AtomicBool,
    fuzzy: bool,
) -> Option<i64> {
    scan_paths_with_scores(
        paths,
        tokens,
        &[],
        cancel,
        mode(fuzzy),
        &mut WordScores::default(),
    )
    .map(|evidence| evidence.score)
}

fn scan_paths_with_scores(
    paths: &[PathBuf],
    tokens: &[String],
    prior: &[Option<Source>],
    cancel: &AtomicBool,
    mode: ScanMode,
    scores: &mut WordScores,
) -> Option<Evidence> {
    let mut scan = Scan::new(tokens, prior, cancel, mode, scores);
    for path in paths {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if scan.complete() {
            break;
        }
        scan_file(path, &mut scan);
    }
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    scan.evidence()
}

fn apply_token_matches(scan: &mut Scan<'_>, matches: Vec<Option<token_cache::Hit>>) {
    for ((found, best), hit) in scan
        .found
        .iter_mut()
        .zip(scan.sources.iter_mut())
        .zip(matches)
    {
        let Some(hit) = hit else { continue };
        if !*found {
            *found = true;
            scan.score += hit.score;
        }
        *best = source::stronger(*best, Some(hit.source));
    }
}

/// Outer None means at least one file needs cold work. Inner None is a
/// definitive resident nonmatch. Literal evidence can succeed on a subset,
/// but fuzzy scores require all earlier paths to preserve first-match scoring.
#[cfg(test)]
fn cached_paths_scan(
    paths: &[PathBuf],
    tokens: &[String],
    cancel: &AtomicBool,
    fuzzy: bool,
) -> Option<Option<i64>> {
    cached_paths_scan_with_scores(
        paths,
        tokens,
        &[],
        cancel,
        fuzzy,
        &mut WordScores::default(),
    )
    .map(|evidence| evidence.map(|evidence| evidence.score))
}

fn cached_paths_scan_with_scores(
    paths: &[PathBuf],
    tokens: &[String],
    prior: &[Option<Source>],
    cancel: &AtomicBool,
    fuzzy: bool,
    scores: &mut WordScores,
) -> Option<Option<Evidence>> {
    let mode = if fuzzy {
        ScanMode::Fuzzy
    } else {
        ScanMode::Literal
    };
    let mut scan = Scan::new(tokens, prior, cancel, mode, scores);
    let mut all_resident = true;
    for path in paths {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if let Some(matches) =
            token_cache::matches_cached_with_scores(path, tokens, cancel, fuzzy, scan.scores)
        {
            apply_token_matches(&mut scan, matches);
            if scan.complete() && (!fuzzy || all_resident) {
                return Some(scan.evidence());
            }
        } else if !std::fs::metadata(path)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        {
            // Missing journal/snapshot alternatives need no cold read. Other
            // errors and existing uncached files still require normal fallback.
            all_resident = false;
        }
    }
    if cancel.load(Ordering::Relaxed) || !all_resident {
        None
    } else {
        Some(scan.evidence())
    }
}

fn scan_file(path: &Path, scan: &mut Scan<'_>) {
    if let Some(matches) =
        token_cache::matches_with_scores(path, scan.tokens, scan.cancel, scan.fuzzy, scan.scores)
    {
        apply_token_matches(scan, matches);
        return;
    }
    scan_file_streaming(path, scan);
}

fn scan_file_streaming(path: &Path, scan: &mut Scan<'_>) {
    if scan.cancel.load(Ordering::Relaxed) {
        return;
    }
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        // Snapshot and journal paths are alternatives and may not both exist.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            crate::logging::debug(&format!(
                "Cannot open transcript {}: {error}",
                path.display()
            ));
            return;
        }
    };
    let mut reader = BufReader::with_capacity(
        64 * 1024,
        CancellableReader {
            reader: file,
            cancel: scan.cancel,
        },
    );
    if path.extension().is_some_and(|ext| ext == "jsonl") {
        // Parse records independently: a partial or corrupt record must not
        // hide later valid messages. from_slice is also much faster here than
        // serde's byte-at-a-time reader adapter.
        let mut line = Vec::new();
        let mut record = 0;
        while !scan.cancel.load(Ordering::Relaxed) {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Err(error) => {
                    if !scan.cancel.load(Ordering::Relaxed) {
                        crate::logging::debug(&format!(
                            "Cannot read transcript {}: {error}",
                            path.display()
                        ));
                    }
                    break;
                }
                Ok(_) => {
                    record += 1;
                    if let Err(error) = source::Walk::new(&mut *scan)
                        .deserialize(&mut serde_json::Deserializer::from_slice(&line))
                    {
                        log_scan_error(path, Some(record), scan, &error);
                    }
                    if scan.complete() {
                        break;
                    }
                }
            }
        }
        return;
    }
    let mut deserializer = serde_json::Deserializer::from_reader(reader);
    // The stream can be one snapshot or multiple JSONL records.
    loop {
        match source::Walk::new(&mut *scan).deserialize(&mut deserializer) {
            Ok(()) => {}
            Err(error) => {
                // EOF is normal between values or in a live, partially written record.
                if !error.is_eof() {
                    log_scan_error(path, None, scan, &error);
                }
                break;
            }
        }
    }
}

fn log_scan_error(path: &Path, record: Option<usize>, scan: &Scan<'_>, error: &serde_json::Error) {
    // The visitor uses errors for successful early exit and cancellation.
    if scan.complete() || scan.cancel.load(Ordering::Relaxed) {
        return;
    }
    crate::logging::debug(&format!(
        "Cannot decode transcript {} (record {record:?}): {error}",
        path.display()
    ));
}

#[cfg(test)]
#[path = "transcript_search_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "relevance_tests.rs"]
mod relevance_tests;

#[cfg(test)]
#[path = "queued_submission_tests.rs"]
mod queued_submission_tests;

#[cfg(test)]
#[path = "search_speed_tests.rs"]
mod search_speed_tests;
