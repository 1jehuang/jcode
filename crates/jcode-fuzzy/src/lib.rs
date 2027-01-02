//! Small typo-resistant fuzzy matcher shared by jcode's terminal and desktop UIs.
//!
//! The matcher combines subsequence matching with a bounded number of
//! substitutions, adjacent transpositions, and extra typed characters. Exact,
//! consecutive, boundary, and prefix matches receive bonuses, so typo tolerance
//! does not displace stronger literal matches.
#![deny(unsafe_code)]

mod search_scores;
pub use search_scores::CachedWordScores;

fn is_boundary(c: char) -> bool {
    matches!(c, '/' | '-' | '_' | ' ' | '.' | ':')
}

const MATCH: i32 = 16;
const CONSECUTIVE: i32 = 8;
const BOUNDARY: i32 = 9;
const FIRST: i32 = 12;
const GAP: i32 = -3;
const LEADING_GAP: i32 = -3;
const SUBSTITUTION: i32 = -10;
const DELETION: i32 = -12;
const TRANSPOSITION: i32 = 2 * MATCH - 22;
const EXACT: i32 = 32;
const LITERAL: i32 = 24;

/// Result of a successful fuzzy match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuzzyMatch {
    /// Higher scores are better.
    pub score: i32,
    /// Matched haystack character indices, sorted ascending. Substitutions and
    /// deleted pattern characters are intentionally not highlighted.
    pub positions: Vec<usize>,
}

/// Storage strategy for matched haystack positions inside the DP table.
///
/// Score-only callers (`fuzzy_score`, `fuzzy_score_tokens`) run the matcher
/// once per entry per keystroke in picker filters, so they use the allocation
/// free [`PositionSummary`] tracker. Highlighting callers use `Vec<usize>`.
/// Both trackers produce identical scores because tie-breaking only inspects
/// the match count and the anchor check only inspects the first position.
trait PositionTracker: Clone + Default {
    fn push_pos(&mut self, pos: usize);
    fn pos_count(&self) -> usize;
    fn first_pos(&self) -> Option<usize>;
}

impl PositionTracker for Vec<usize> {
    fn push_pos(&mut self, pos: usize) {
        self.push(pos);
    }
    fn pos_count(&self) -> usize {
        self.len()
    }
    fn first_pos(&self) -> Option<usize> {
        self.first().copied()
    }
}

/// Allocation-free tracker keeping only what scoring needs: the number of
/// true matches (tie-breaking) and the first matched index (anchoring).
#[derive(Clone, Copy, Default)]
struct PositionSummary {
    count: u32,
    first: Option<usize>,
}

impl PositionTracker for PositionSummary {
    fn push_pos(&mut self, pos: usize) {
        if self.first.is_none() {
            self.first = Some(pos);
        }
        self.count += 1;
    }
    fn pos_count(&self) -> usize {
        self.count as usize
    }
    fn first_pos(&self) -> Option<usize> {
        self.first
    }
}

#[derive(Clone)]
struct Cell<P: PositionTracker> {
    score: i32,
    errors: u8,
    last: i32,
    tail_true: bool,
    positions: P,
}

fn keep_best<P: PositionTracker>(slot: &mut Option<Cell<P>>, candidate: Cell<P>) {
    let replace = match slot {
        None => true,
        Some(existing) => {
            candidate.score > existing.score
                || (candidate.score == existing.score && candidate.errors < existing.errors)
                || (candidate.score == existing.score
                    && candidate.errors == existing.errors
                    && candidate.positions.pos_count() > existing.positions.pos_count())
        }
    };
    if replace {
        *slot = Some(candidate);
    }
}

fn error_budget(meaningful_len: usize) -> u8 {
    match meaningful_len {
        0..=2 => 0,
        3..=8 => 1,
        _ => 2,
    }
}

/// Minimum acceptable score for a match, scaled by pattern length. Weak,
/// scattered matches (long gaps, mostly substitutions/deletions) fall below
/// this floor and are discarded instead of cluttering picker results.
fn score_floor(meaningful_len: usize) -> i32 {
    // A clean boundary-anchored match earns at least MATCH per char plus
    // bonuses. The floor is compared against a position-independent quality
    // score (see [`floor_score`]), so it can demand most of the plain per-char
    // MATCH total: typo and acronym matches clear it, while noise stitched
    // across a token with long interior gaps does not.
    (meaningful_len as i32) * MATCH * 15 / 20
}

/// Score used for the [`score_floor`] rejection test. Skipping haystack
/// characters before the first match is penalized in the ranking score so
/// earlier matches sort first, but that positional penalty must not decide
/// whether an entry matches at all: otherwise a short query matching late in a
/// long token (`5` in `claude-opus-4.5`) is rejected outright. Adding the
/// leading penalty back makes the floor depend only on match quality.
fn floor_score(score: i32, first_pos: Option<usize>) -> i32 {
    let skipped = first_pos.unwrap_or(0) as i32;
    score.saturating_sub(skipped.saturating_mul(LEADING_GAP))
}

/// Cheap rejection test: every pattern char (up to the error budget) must be
/// present in the haystack at all. This avoids running the DP for the vast
/// majority of non-matching entries.
fn prefilter(pat: &[char], hay: &[char], max_err: u8) -> bool {
    // Stage 1: ASCII presence bitmask. This ignores multiplicity (a pattern
    // with repeated chars can pass with a single haystack occurrence), so it
    // is a strictly weaker test than the counting stage below, but it rejects
    // most non-matching entries without touching a 128-slot count table.
    let mut hay_mask = 0u128;
    let mut hay_has_non_ascii = false;
    for &c in hay {
        let idx = c as usize;
        if idx < 128 {
            hay_mask |= 1u128 << idx;
        } else {
            hay_has_non_ascii = true;
        }
    }
    let mut missing = 0u8;
    for &c in pat {
        if c.is_whitespace() {
            continue;
        }
        let idx = c as usize;
        let maybe_present = if idx < 128 {
            hay_mask & (1u128 << idx) != 0
        } else {
            hay_has_non_ascii
        };
        if !maybe_present {
            missing += 1;
            if missing > max_err {
                return false;
            }
        }
    }

    // Stage 2: multiplicity-aware counting for candidates that passed.
    let mut ascii = [0u16; 128];
    let mut other: Vec<char> = Vec::new();
    for &c in hay {
        let idx = c as usize;
        if idx < 128 {
            ascii[idx] += 1;
        } else {
            other.push(c);
        }
    }
    let mut missing = 0u8;
    for &c in pat {
        if c.is_whitespace() {
            continue;
        }
        let present = {
            let idx = c as usize;
            if idx < 128 {
                if ascii[idx] > 0 {
                    ascii[idx] -= 1;
                    true
                } else {
                    false
                }
            } else if let Some(pos) = other.iter().position(|&h| h == c) {
                other.swap_remove(pos);
                true
            } else {
                false
            }
        };
        if !present {
            missing += 1;
            if missing > max_err {
                return false;
            }
        }
    }
    true
}

/// Core DP over pre-lowered pattern/haystack chars. Rows are caller-provided
/// so hot per-keystroke callers can reuse their allocations; they are resized
/// and cleared here. Returns the best final-row cell honoring
/// `require_true_tail`.
fn run_dp<P: PositionTracker>(
    pat: &[char],
    hay: &[char],
    max_err: u8,
    row_prev2: &mut Vec<Option<Cell<P>>>,
    row_prev: &mut Vec<Option<Cell<P>>>,
    row_cur: &mut Vec<Option<Cell<P>>>,
    require_true_tail: bool,
) -> Option<Cell<P>> {
    let m = pat.len();
    let n = hay.len();
    row_prev2.clear();
    row_prev.clear();
    row_cur.clear();
    row_prev2.resize(n + 1, None);
    row_prev.resize(n + 1, None);
    row_cur.resize(n + 1, None);
    row_prev[0] = Some(Cell {
        score: 0,
        errors: 0,
        last: -1,
        tail_true: true,
        positions: P::default(),
    });
    for j in 1..=n {
        if let Some(prev) = row_prev[j - 1].clone() {
            row_prev[j] = Some(Cell {
                score: prev.score + LEADING_GAP,
                errors: prev.errors,
                last: prev.last,
                tail_true: prev.tail_true,
                positions: prev.positions,
            });
        }
    }

    for i in 1..=m {
        for cell in row_cur.iter_mut() {
            *cell = None;
        }
        for j in 0..=n {
            let mut best = None;

            if j >= 1
                && let Some(prev) = row_cur[j - 1].clone()
            {
                keep_best(
                    &mut best,
                    Cell {
                        score: prev.score + GAP,
                        errors: prev.errors,
                        last: prev.last,
                        tail_true: prev.tail_true,
                        positions: prev.positions,
                    },
                );
            }

            if j >= 1
                && let Some(prev) = row_prev[j - 1].clone()
            {
                let pos = j - 1;
                if pat[i - 1] == hay[pos] {
                    let mut score = prev.score + MATCH;
                    if prev.last == pos as i32 - 1 {
                        score += CONSECUTIVE;
                    }
                    if pos == 0 || is_boundary(hay[pos - 1]) {
                        score += BOUNDARY;
                    }
                    if i == 1 && pos == 0 {
                        score += FIRST;
                    }
                    let mut positions = prev.positions.clone();
                    positions.push_pos(pos);
                    keep_best(
                        &mut best,
                        Cell {
                            score,
                            errors: prev.errors,
                            last: pos as i32,
                            tail_true: true,
                            positions,
                        },
                    );
                } else if prev.errors < max_err
                    && !pat[i - 1].is_whitespace()
                    && !hay[pos].is_whitespace()
                {
                    keep_best(
                        &mut best,
                        Cell {
                            score: prev.score + SUBSTITUTION,
                            errors: prev.errors + 1,
                            last: pos as i32,
                            tail_true: false,
                            positions: prev.positions,
                        },
                    );
                }
            }

            if !pat[i - 1].is_whitespace()
                && let Some(prev) = row_prev[j].clone()
                && prev.errors < max_err
            {
                keep_best(
                    &mut best,
                    Cell {
                        score: prev.score + DELETION,
                        errors: prev.errors + 1,
                        last: prev.last,
                        tail_true: false,
                        positions: prev.positions,
                    },
                );
            }

            if i >= 2
                && j >= 2
                && pat[i - 1] == hay[j - 2]
                && pat[i - 2] == hay[j - 1]
                && pat[i - 1] != pat[i - 2]
                && !pat[i - 1].is_whitespace()
                && !pat[i - 2].is_whitespace()
                && let Some(prev) = row_prev2[j - 2].clone()
                && prev.errors < max_err
            {
                let first = j - 2;
                let mut score = prev.score + TRANSPOSITION;
                if first == 0 || is_boundary(hay[first - 1]) {
                    score += BOUNDARY;
                }
                let mut positions = prev.positions.clone();
                positions.push_pos(first);
                positions.push_pos(j - 1);
                keep_best(
                    &mut best,
                    Cell {
                        score,
                        errors: prev.errors + 1,
                        last: (j - 1) as i32,
                        tail_true: true,
                        positions,
                    },
                );
            }

            row_cur[j] = best;
        }
        std::mem::swap(row_prev2, row_prev);
        std::mem::swap(row_prev, row_cur);
    }

    let mut answer = None;
    for row in row_prev.iter() {
        if let Some(cell) = row.clone()
            && (!require_true_tail || cell.tail_true)
        {
            keep_best(&mut answer, cell);
        }
    }
    answer
}

fn fuzzy_match_impl<P: PositionTracker>(
    needle: &str,
    haystack: &str,
    anchor_first_true_match: bool,
    strip_leading_slash: bool,
    require_true_tail: bool,
) -> Option<(i32, P, usize)> {
    let (hay_offset, hay_src) = if strip_leading_slash {
        match haystack.strip_prefix('/') {
            Some(rest) => (1usize, rest),
            None => (0usize, haystack),
        }
    } else {
        (0usize, haystack)
    };
    let needle_src = if strip_leading_slash {
        needle.strip_prefix('/').unwrap_or(needle)
    } else {
        needle
    };

    let pat: Vec<char> = needle_src.chars().flat_map(char::to_lowercase).collect();

    if pat.iter().all(|c| c.is_whitespace()) {
        return Some((0, P::default(), hay_offset));
    }

    let meaningful = pat.iter().filter(|c| !c.is_whitespace()).count();
    let max_err = error_budget(meaningful);

    // Cheap length gate before lowercasing the haystack: every meaningful
    // pattern char beyond the error budget must consume a haystack char, and
    // a haystack's char count never exceeds its byte length (lowercasing only
    // expands). Skipping short tokens here avoids most DP work per keystroke.
    if hay_src.len() + (max_err as usize) < meaningful {
        return None;
    }

    let hay: Vec<char> = hay_src.chars().flat_map(char::to_lowercase).collect();
    if hay.is_empty() {
        return None;
    }

    let n = hay.len();
    if n + (max_err as usize) < meaningful {
        return None;
    }
    if !prefilter(&pat, &hay, max_err) {
        return None;
    }
    let mut row_prev2: Vec<Option<Cell<P>>> = Vec::new();
    let mut row_prev: Vec<Option<Cell<P>>> = Vec::new();
    let mut row_cur: Vec<Option<Cell<P>>> = Vec::new();
    let answer = run_dp(
        &pat,
        &hay,
        max_err,
        &mut row_prev2,
        &mut row_prev,
        &mut row_cur,
        require_true_tail,
    );

    let cell = answer?;
    if anchor_first_true_match && cell.positions.first_pos() != Some(0) {
        return None;
    }

    let exact = pat == hay;
    let score = cell.score + if exact { EXACT } else { 0 };
    if !exact && floor_score(score, cell.positions.first_pos()) < score_floor(meaningful) {
        return None;
    }
    let literal = !exact && !pat.is_empty() && hay.windows(pat.len()).any(|w| w == pat.as_slice());
    let score = score + if literal { LITERAL } else { 0 };
    Some((score, cell.positions, hay_offset))
}

fn fuzzy_match_full(
    needle: &str,
    haystack: &str,
    anchor_first_true_match: bool,
    strip_leading_slash: bool,
    require_true_tail: bool,
) -> Option<FuzzyMatch> {
    let (score, mut positions, hay_offset) = fuzzy_match_impl::<Vec<usize>>(
        needle,
        haystack,
        anchor_first_true_match,
        strip_leading_slash,
        require_true_tail,
    )?;
    if haystack.is_ascii() {
        for position in &mut positions {
            *position += hay_offset;
        }
    } else {
        // A single source character can expand to several lowercase characters.
        let mut source = haystack.chars().enumerate().skip(hay_offset);
        let mut lowercase_end = 0;
        let mut source_index = hay_offset;
        for position in &mut positions {
            while lowercase_end <= *position {
                let (index, ch) = source.next()?;
                lowercase_end += ch.to_lowercase().count();
                source_index = index;
            }
            *position = source_index;
        }
        positions.dedup();
    }
    Some(FuzzyMatch { score, positions })
}

fn fuzzy_score_only(
    needle: &str,
    haystack: &str,
    anchor_first_true_match: bool,
    strip_leading_slash: bool,
    require_true_tail: bool,
) -> Option<i32> {
    fuzzy_match_impl::<PositionSummary>(
        needle,
        haystack,
        anchor_first_true_match,
        strip_leading_slash,
        require_true_tail,
    )
    .map(|(score, _, _)| score)
}

/// Match free-form picker/search text. The match may begin at any word boundary
/// or interior position, with earlier and boundary-aligned matches scoring higher.
pub fn fuzzy_match(needle: &str, haystack: &str) -> Option<FuzzyMatch> {
    fuzzy_match_full(needle, haystack, false, false, false)
}

/// Return only the free-form fuzzy score.
pub fn fuzzy_score(needle: &str, haystack: &str) -> Option<i32> {
    fuzzy_score_only(needle, haystack, false, false, false)
}

/// Score search text composed of whitespace-separated metadata fields. Each
/// query word must match within one field, which prevents a weak match from
/// stitching characters across unrelated model, provider, and detail columns.
/// Multi-word query scores are the sum of the best per-word field scores, and
/// every word must match somewhere for the entry to match at all.
pub fn fuzzy_score_tokens(needle: &str, haystack: &str) -> Option<i32> {
    PreparedTokenQuery::new(needle).score(haystack)
}

/// Prose search allows nearby spelling errors, not arbitrary subsequences.
/// The latter are useful for command pickers but create accidental matches in
/// almost every sufficiently long transcript. Ignore surrounding punctuation,
/// then bound insertions, deletions, substitutions and adjacent transpositions.
pub fn search_word_is_close(needle: &str, word: &str) -> bool {
    let word = word.trim_matches(|c: char| !c.is_alphanumeric());
    // Common short ASCII queries allow exactly one edit. Resolve that at
    // the first mismatch instead of allocating two vectors and filling a DP table.
    if (4..=8).contains(&needle.len()) && needle.is_ascii() && word.is_ascii() {
        let (a, b) = (needle.as_bytes(), word.as_bytes());
        if a.len().abs_diff(b.len()) > 1 {
            return false;
        }
        let i = a
            .iter()
            .zip(b)
            .take_while(|(x, y)| x.eq_ignore_ascii_case(y))
            .count();
        if i == a.len().min(b.len()) {
            return true;
        }
        return match a.len().cmp(&b.len()) {
            std::cmp::Ordering::Less => a[i..].eq_ignore_ascii_case(&b[i + 1..]),
            std::cmp::Ordering::Greater => a[i + 1..].eq_ignore_ascii_case(&b[i..]),
            std::cmp::Ordering::Equal => {
                a[i + 1..].eq_ignore_ascii_case(&b[i + 1..])
                    || (i + 1 < a.len()
                        && a[i].eq_ignore_ascii_case(&b[i + 1])
                        && a[i + 1].eq_ignore_ascii_case(&b[i])
                        && a[i + 2..].eq_ignore_ascii_case(&b[i + 2..]))
            }
        };
    }
    let pattern: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if pattern.len() < 4 || pattern.len() > 128 {
        return false;
    }
    let budget = usize::from(error_budget(pattern.len()));
    if word.len() > (pattern.len() + budget) * 4 {
        return false;
    }
    let candidate: Vec<char> = word.chars().flat_map(char::to_lowercase).collect();
    if candidate.len() > 128 || pattern.len().abs_diff(candidate.len()) > budget {
        return false;
    }
    let mut previous2 = [0usize; 129];
    let mut previous = std::array::from_fn::<_, 129, _>(|i| i);
    let mut current = [0usize; 129];
    for (i, &letter) in pattern.iter().enumerate() {
        current[0] = i + 1;
        for (j, &other) in candidate.iter().enumerate() {
            current[j + 1] = (previous[j + 1] + 1)
                .min(current[j] + 1)
                .min(previous[j] + usize::from(letter != other));
            if i > 0 && j > 0 && letter == candidate[j - 1] && pattern[i - 1] == other {
                current[j + 1] = current[j + 1].min(previous2[j - 1] + 1);
            }
        }
        std::mem::swap(&mut previous2, &mut previous);
        std::mem::swap(&mut previous, &mut current);
    }
    previous[candidate.len()] <= budget
}

/// A parsed multi-word query prepared once and scored against many entries.
///
/// Picker filters call the matcher once per entry per keystroke, so the
/// pattern lowercase/error-budget work and the DP scratch rows are prepared
/// here once and reused across every entry instead of being reallocated for
/// each token of each entry.
pub struct PreparedTokenQuery {
    words: Vec<PreparedWord>,
    scratch: std::cell::RefCell<ScoreScratch>,
}

#[test]
fn search_text_tolerates_typos_without_dropping_query_words() {
    assert!(PreparedTokenQuery::new("clodu todo").matches_search_text("cloud acceptance todo"));
    assert!(PreparedTokenQuery::new("cloud tood").matches_search_text("todo cloud"));
    assert!(!PreparedTokenQuery::new("clodu todo").matches_search_text("cloud acceptance"));
    assert!(!PreparedTokenQuery::new("api").matches_search_text("apt"));
    assert!(PreparedTokenQuery::new("café").matches_search_text("café deployment"));
}

#[test]
fn prose_search_rejects_scattered_letters_but_keeps_near_typos() {
    for word in ["basten", "bastem", "bastne", "bastens", "(BASTEN),"] {
        assert!(search_word_is_close("basten", word), "{word}");
    }
    for word in [
        "based",
        "standstill",
        "bookkeeping",
        "basement",
        "bastioned",
    ] {
        assert!(!search_word_is_close("basten", word), "{word}");
        assert!(
            !PreparedTokenQuery::new("basten").matches_search_text(word),
            "{word}"
        );
    }
    assert!(PreparedTokenQuery::new("conifg").matches_search_text("config"));
    assert!(PreparedTokenQuery::new("clodu").matches_search_text("cloud"));
    assert!(PreparedTokenQuery::new("café").matches_search_text("cafe"));
}

struct PreparedWord {
    chars: Vec<char>,
    meaningful: usize,
    max_err: u8,
    floor: i32,
}

#[derive(Default)]
struct ScoreScratch {
    hay: Vec<char>,
    row_prev2: Vec<Option<Cell<PositionSummary>>>,
    row_prev: Vec<Option<Cell<PositionSummary>>>,
    row_cur: Vec<Option<Cell<PositionSummary>>>,
}

impl PreparedTokenQuery {
    pub fn new(needle: &str) -> Self {
        let words = needle
            .split_whitespace()
            .map(|word| {
                let chars: Vec<char> = word.chars().flat_map(char::to_lowercase).collect();
                let meaningful = chars.iter().filter(|c| !c.is_whitespace()).count();
                PreparedWord {
                    max_err: error_budget(meaningful),
                    floor: score_floor(meaningful),
                    meaningful,
                    chars,
                }
            })
            .collect();
        Self {
            words,
            scratch: std::cell::RefCell::new(ScoreScratch::default()),
        }
    }

    /// Fast boolean search for lowercased text indexes. Short queries remain
    /// literal, while longer words tolerate typos within individual tokens.
    pub fn matches_search_text(&self, haystack: &str) -> bool {
        let mut scratch = self.scratch.borrow_mut();
        self.words.iter().all(|word| {
            let literal: String = word.chars.iter().collect();
            haystack.contains(&literal)
                || (word.meaningful >= 4
                    && word.chars.iter().all(|c| c.is_alphabetic())
                    && haystack.split_whitespace().any(|token| {
                        // Bound DP work for pasted URLs and minified data.
                        token.chars().count() <= 128
                            && search_word_is_close(&literal, token)
                            && score_prepared_word(word, token, &mut scratch).is_some()
                    }))
        })
    }

    /// Equivalent to [`fuzzy_score_tokens`] for this query.
    pub fn score(&self, haystack: &str) -> Option<i32> {
        if self.words.is_empty() {
            return Some(0);
        }
        let mut scratch = self.scratch.borrow_mut();
        let mut total = 0i32;
        for word in &self.words {
            let best = haystack
                .split_whitespace()
                .filter_map(|token| score_prepared_word(word, token, &mut scratch))
                .max()?;
            total = total.saturating_add(best);
        }
        Some(total)
    }
}

/// Score-only matcher equivalent to `fuzzy_score(word, token)` but with the
/// pattern pre-lowered and DP scratch buffers reused across calls.
fn score_prepared_word(
    word: &PreparedWord,
    token: &str,
    scratch: &mut ScoreScratch,
) -> Option<i32> {
    if word.meaningful == 0 {
        return Some(0);
    }
    // Byte length is an upper bound on char count; lowercasing only expands.
    if token.len() + (word.max_err as usize) < word.meaningful {
        return None;
    }

    scratch.hay.clear();
    scratch
        .hay
        .extend(token.chars().flat_map(char::to_lowercase));
    if scratch.hay.is_empty() {
        return None;
    }
    let n = scratch.hay.len();
    if n + (word.max_err as usize) < word.meaningful {
        return None;
    }
    if !prefilter(&word.chars, &scratch.hay, word.max_err) {
        return None;
    }

    let cell = run_dp(
        &word.chars,
        &scratch.hay,
        word.max_err,
        &mut scratch.row_prev2,
        &mut scratch.row_prev,
        &mut scratch.row_cur,
        false,
    )?;
    let exact = word.chars == scratch.hay;
    let score = cell.score + if exact { EXACT } else { 0 };
    if !exact && floor_score(score, cell.positions.first_pos()) < word.floor {
        return None;
    }
    // A literal occurrence of the word must outrank typo matches, otherwise
    // `neon` ties with `(none)` and real hits drown in near-miss noise.
    let literal = !exact
        && scratch
            .hay
            .windows(word.chars.len())
            .any(|w| w == word.chars.as_slice());
    Some(score + if literal { LITERAL } else { 0 })
}

/// Return matched positions for free-form picker highlighting.
pub fn fuzzy_match_positions(needle: &str, haystack: &str) -> Vec<usize> {
    fuzzy_match(needle, haystack)
        .map(|matched| matched.positions)
        .unwrap_or_default()
}

/// Return the union of positions matched by whitespace-separated query words.
///
/// Words are matched independently, just like [`fuzzy_score_tokens`], so the
/// returned highlights remain useful when query terms are typed out of order.
pub fn fuzzy_match_token_positions(needle: &str, haystack: &str) -> Vec<usize> {
    let mut positions: Vec<usize> = needle
        .split_whitespace()
        .flat_map(|word| fuzzy_match_positions(word, haystack))
        .collect();
    positions.sort_unstable();
    positions.dedup();
    positions
}

/// Match a slash command. A leading slash is ignored for scoring, and the first
/// true character match remains anchored to the command's first letter to keep
/// short slash suggestions precise.
pub fn command_fuzzy_match(needle: &str, haystack: &str) -> Option<FuzzyMatch> {
    fuzzy_match_full(needle, haystack, true, true, true)
}

/// Return only the slash-command fuzzy score.
pub fn command_fuzzy_score(needle: &str, haystack: &str) -> Option<i32> {
    fuzzy_score_only(needle, haystack, true, true, true)
}

/// Return matched positions for slash-command highlighting.
pub fn command_fuzzy_match_positions(needle: &str, haystack: &str) -> Vec<usize> {
    command_fuzzy_match(needle, haystack)
        .map(|matched| matched.positions)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_text_tolerates_typos_without_short_query_noise() {
        for query in ["conifg", "coonfig", "confg", "confug", "CONFIG"] {
            assert!(
                PreparedTokenQuery::new(query).matches_search_text("edit config settings"),
                "{query}"
            );
        }
        assert!(PreparedTokenQuery::new("deply conifg").matches_search_text("config then deploy"));
        assert!(PreparedTokenQuery::new("café").matches_search_text("café settings"));
        assert!(!PreparedTokenQuery::new("cfx").matches_search_text("config"));
        assert!(!PreparedTokenQuery::new("config missing").matches_search_text("config deploy"));
        assert!(!PreparedTokenQuery::new("conifg").matches_search_text("con ifg"));
        assert!(PreparedTokenQuery::new("   ").matches_search_text("anything"));
    }

    #[test]
    fn free_form_matching_tolerates_common_typos() {
        assert!(fuzzy_match("codxe", "gpt-5-codex").is_some());
        assert!(fuzzy_match("opuz", "claude-opus-4.6").is_some());
        assert!(fuzzy_match("tikcet", "ticket-workspace").is_some());
        assert!(fuzzy_match("coonfig", "config").is_some());
    }

    #[test]
    fn exact_and_prefix_matches_outrank_typo_matches() {
        let exact = fuzzy_score("codex", "codex").unwrap();
        let prefix = fuzzy_score("codex", "codex-mini").unwrap();
        let typo = fuzzy_score("codxe", "codex").unwrap();
        assert!(exact > prefix);
        assert!(prefix > typo);
    }

    #[test]
    fn literal_substring_outranks_typo_match_in_another_field() {
        // `neon` is a one-transposition typo of `none`; the literal hit must win.
        let literal =
            fuzzy_score_tokens("gemini neon", "google/gemini-4-neon (high) Google").unwrap();
        let typo =
            fuzzy_score_tokens("gemini neon", "google/gemini-3.8-flash (none) Google").unwrap();
        assert!(literal > typo, "{literal} <= {typo}");
    }

    #[test]
    fn exact_token_match_outranks_a_longer_prefix_token() {
        let exact = fuzzy_score_tokens("gpt-5", "gpt-5 openai responses").unwrap();
        let longer = fuzzy_score_tokens("gpt-5", "gpt-5.5 openai responses").unwrap();
        assert!(exact > longer);
    }

    #[test]
    fn command_matching_preserves_anchor_and_positions() {
        let matched = command_fuzzy_match("/conifg", "/config").unwrap();
        assert_eq!(matched.positions.first(), Some(&1));
        assert!(command_fuzzy_match("/g", "/config").is_none());
    }

    #[test]
    fn lowercase_expansion_keeps_original_highlight_positions() {
        let matched = fuzzy_match("x", "İxy").unwrap();
        assert_eq!(matched.positions, [1]);
        assert_eq!(fuzzy_score("x", "İxy"), Some(matched.score));
        assert_eq!(fuzzy_match_positions("İxy", "İxy"), [0, 1, 2]);
        assert_eq!(command_fuzzy_match_positions("/İx", "/İxy"), [1, 2]);
    }

    #[test]
    fn rejects_short_or_distant_noise() {
        assert!(fuzzy_match("xz", "config").is_none());
        assert!(fuzzy_match("configuration", "model").is_none());
    }

    #[test]
    fn token_scoring_does_not_stitch_across_metadata_fields() {
        assert!(fuzzy_score_tokens("codxe", "gpt-5-codex openai coding model").is_some());
        assert!(fuzzy_score_tokens("codxe", "claude-opus anthropic premium").is_none());
    }

    #[test]
    fn multi_word_queries_require_every_word_to_match() {
        assert!(fuzzy_score_tokens("gpt openai", "gpt-5-codex openai responses").is_some());
        assert!(fuzzy_score_tokens("gpt anthropic", "gpt-5-codex openai responses").is_none());
        // Words may hit different fields in any order.
        assert!(fuzzy_score_tokens("openai gpt", "gpt-5-codex openai responses").is_some());
    }

    #[test]
    fn multi_word_queries_combine_out_of_order_terms_and_typos() {
        assert!(fuzzy_score_tokens("opneai codxe", "gpt-5-codex openai responses").is_some());
        assert!(fuzzy_score_tokens("sonet clade", "claude-sonnet-4.5 anthropic api").is_some());
    }

    #[test]
    fn token_positions_highlight_out_of_order_terms() {
        let positions = fuzzy_match_token_positions("sonet clade", "claude-sonnet-4.5");
        assert!(!positions.is_empty());
        assert!(positions.contains(&0));
        assert!(positions.iter().any(|&position| position >= 7));
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn weak_scattered_matches_are_discarded() {
        // All chars are present but scattered mid-token with long gaps: reject.
        assert!(fuzzy_score("mrca", "premium-orchestra-cathedral").is_none());
        // Boundary-aligned acronym matches remain valid.
        assert!(fuzzy_score("aeiu", "america-external-input-utility").is_some());
        // Clean subsequence and light typos still pass.
        assert!(fuzzy_score("gpt5", "gpt-5-codex").is_some());
        assert!(fuzzy_score("sonet", "claude-sonnet-4.5").is_some());
    }

    #[test]
    fn short_queries_match_late_in_long_tokens() {
        // Version fragments live near the end of long model ids; the leading
        // positional penalty must not reject them.
        assert!(fuzzy_score("5", "claude-opus-4.5").is_some());
        assert!(fuzzy_score("46", "claude-opus-4.6").is_some());
        assert!(
            fuzzy_score_tokens("opus 5 api", "claude-opus-4.5 anthropic api premium").is_some()
        );
        assert!(
            fuzzy_score_tokens("opus 5 api", "claude-opus-4-5-2025 anthropic-api responses")
                .is_some()
        );
        // Unrelated models still do not match.
        assert!(fuzzy_score_tokens("opus 5 api", "gpt-5.5 openai api").is_none());
    }

    #[test]
    fn earlier_matches_still_outrank_later_ones() {
        let early = fuzzy_score("5", "5-claude-opus").unwrap();
        let late = fuzzy_score("5", "claude-opus-4.5").unwrap();
        assert!(early > late);
    }
}
