use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::domain::{SegmentId, UtteranceSegment, UtteranceSpine};
use crate::hash::sha256;

const fn pack_pair(c1: char, c2: char) -> u32 {
    ((c1 as u32) << 16) | (c2 as u32)
}

const fn sort_u32_array<const N: usize>(mut arr: [u32; N]) -> [u32; N] {
    let mut i = 0;
    while i < N {
        let mut j = i + 1;
        while j < N {
            if arr[j] < arr[i] {
                arr.swap(i, j);
            }
            j += 1;
        }
        i += 1;
    }
    arr
}

const STOP_PAIR_KEYS: [u32; 27] = sort_u32_array([
    pack_pair('什', '么'),
    pack_pair('怎', '么'),
    pack_pair('我', '们'),
    pack_pair('你', '们'),
    pack_pair('他', '们'),
    pack_pair('一', '下'),
    pack_pair('这', '个'),
    pack_pair('那', '个'),
    pack_pair('是', '不'),
    pack_pair('不', '是'),
    pack_pair('有', '没'),
    pack_pair('没', '有'),
    pack_pair('可', '以'),
    pack_pair('就', '是'),
    pack_pair('还', '是'),
    pack_pair('然', '后'),
    pack_pair('因', '为'),
    pack_pair('所', '以'),
    pack_pair('如', '果'),
    pack_pair('时', '候'),
    pack_pair('一', '个'),
    pack_pair('的', '话'),
    pack_pair('了', '吗'),
    pack_pair('是', '什'),
    pack_pair('么', '时'),
    pack_pair('吗', '？'),
    pack_pair('问', '一'),
]);

#[inline]
fn is_stop_pair_key(key: u32) -> bool {
    STOP_PAIR_KEYS.binary_search(&key).is_ok()
}

#[inline]
fn is_cjk_ideograph(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c)
}

#[inline]
fn is_valid_token_char(ch: char) -> bool {
    ch.is_ascii_lowercase() || ch.is_ascii_digit() || is_cjk_ideograph(ch)
}

const MAX_QUERY_TERMS: usize = 64;
const RESERVED_CJK_QUERY_TERMS: usize = 48;

fn format_cjk_key(key: u32, buf: &mut String) {
    if let Some(left) = char::from_u32(key >> 16) {
        if is_valid_token_char(left) {
            buf.push(left);
        }
    }
    if let Some(right) = char::from_u32(key & 0xffff) {
        if right != '\0' && is_valid_token_char(right) {
            buf.push(right);
        }
    }
}

/// Tokenizes document text into space-separated lowercase FTS5 tokens matching
/// [`WorkspaceSearchIndex`] rules (CJK unigrams, non-stop CJK bigrams, isolated
/// ASCII-CJK boundary bigrams, Latin tokens, camelCase sub-parts, and Latin stems).
///
/// Every emitted token contains only `[a-z0-9\u{4E00}-\u{9FFF}]`.
#[inline]
#[must_use]
pub fn tokenize_for_index(text: &str) -> String {
    let mut out = String::with_capacity(text.len().saturating_mul(2));
    let _ = for_each_cjk_term(text, true, |key| {
        let left = char::from_u32(key >> 16).filter(|&c| is_valid_token_char(c));
        let right = char::from_u32(key & 0xffff).filter(|&c| c != '\0' && is_valid_token_char(c));
        if left.is_some() || right.is_some() {
            if !out.is_empty() {
                out.push(' ');
            }
            if let Some(c) = left {
                out.push(c);
            }
            if let Some(c) = right {
                out.push(c);
            }
        }
    });
    let mut scratch = String::new();
    for_each_latin_term_with_scratch(text, &mut scratch, |term| {
        if !term.is_empty() && term.chars().all(is_valid_token_char) {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(term);
        }
    });
    out
}

/// Tokenizes a user search query into deduplicated lowercase FTS5 terms capped at 64.
///
/// Single CJK character queries emit that unigram; multi-character CJK queries emit
/// only non-stop bigrams, plus ASCII-CJK boundary bigrams, camelCase sub-parts, and
/// stemmed Latin tokens. Up to 48 CJK terms and 16 Latin terms are reserved so verbose
/// Chinese queries cannot starve English tokens; unused quota on either side rolls over
/// to the other up to 64 total. Every emitted token contains only `[a-z0-9\u{4E00}-\u{9FFF}]`.
#[inline]
#[must_use]
pub fn tokenize_for_query(query: &str) -> Vec<String> {
    let trimmed = query.trim_matches(|ch: char| !ch.is_alphanumeric());
    let single_han =
        trimmed.chars().count() == 1 && trimmed.chars().next().is_some_and(is_cjk_ideograph);
    let mut cjk_keys: Vec<u32> = Vec::with_capacity(MAX_QUERY_TERMS.min(16));
    let _ = for_each_cjk_term(query, single_han, |key| {
        if cjk_keys.len() >= MAX_QUERY_TERMS || cjk_keys.contains(&key) {
            return;
        }
        let left_ok = char::from_u32(key >> 16).is_some_and(is_valid_token_char);
        let right = key & 0xffff;
        let right_ok = right != 0 && char::from_u32(right).is_some_and(is_valid_token_char);
        if left_ok || right_ok {
            cjk_keys.push(key);
        }
    });
    let mut latin_terms: Vec<String> = Vec::with_capacity(16);
    let mut scratch = String::new();
    for_each_latin_term_with_scratch(query, &mut scratch, |term| {
        if latin_terms.len() >= MAX_QUERY_TERMS
            || term.is_empty()
            || !term.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                && !term.chars().all(is_valid_token_char)
        {
            return;
        }
        if !latin_terms.iter().any(|existing| existing == term) {
            latin_terms.push(term.to_owned());
        }
    });
    let cjk_quota =
        RESERVED_CJK_QUERY_TERMS.max(MAX_QUERY_TERMS.saturating_sub(latin_terms.len()));
    let cjk_take = cjk_keys.len().min(cjk_quota);
    let latin_take = latin_terms.len().min(MAX_QUERY_TERMS.saturating_sub(cjk_take));
    let mut out = Vec::with_capacity(cjk_take + latin_take);
    for &key in &cjk_keys[..cjk_take] {
        let mut s = String::with_capacity(6);
        format_cjk_key(key, &mut s);
        if !s.is_empty() {
            out.push(s);
        }
    }
    out.extend(latin_terms.into_iter().take(latin_take));
    out
}

fn stem_latin_token(token: &str) -> Cow<'_, str> {
    if token.len() < 4 || !token.bytes().all(|b| b.is_ascii_lowercase()) {
        return Cow::Borrowed(token);
    }
    if let Some(stem) = token.strip_suffix("ies").filter(|stem| stem.len() >= 2) {
        return Cow::Owned(format!("{stem}y"));
    }
    for suffix in ["ings", "edly", "tion", "ment", "ing", "ed", "es", "ly", "s"] {
        if let Some(stem) = token.strip_suffix(suffix).filter(|stem| stem.len() >= 3) {
            return Cow::Borrowed(stem);
        }
    }
    Cow::Borrowed(token)
}

fn for_each_cjk_term(text: &str, include_unigrams: bool, mut on_term: impl FnMut(u32)) -> u32 {
    let mut length = 0u32;
    let mut previous = '\0';
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        length = length.saturating_add(1);
        if is_cjk_ideograph(ch) {
            if include_unigrams {
                on_term(pack_pair(ch, '\0'));
            }
            if is_cjk_ideograph(previous) {
                let key = pack_pair(previous, ch);
                if !is_stop_pair_key(key) {
                    on_term(key);
                }
            }
        } else if ch.is_ascii_alphanumeric()
            && !previous.is_ascii_alphanumeric()
            && chars
                .peek()
                .is_none_or(|next| !next.is_ascii_alphanumeric())
        {
            let ascii = ch.to_ascii_lowercase();
            if is_cjk_ideograph(previous) {
                on_term(pack_pair(previous, ascii));
            }
            if let Some(&next) = chars.peek().filter(|&&next| is_cjk_ideograph(next)) {
                on_term(pack_pair(ascii, next));
            }
        }
        previous = ch;
    }
    length
}

fn latin_tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| word.len() >= 2)
}

fn for_each_camel_part(word: &str, mut on_part: impl FnMut(&str)) {
    let bytes = word.as_bytes();
    let mut start = 0;
    for i in 1..bytes.len() {
        let current = bytes[i];
        let previous = bytes[i - 1];
        if current.is_ascii_uppercase()
            && (previous.is_ascii_lowercase()
                || previous.is_ascii_digit()
                || bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase))
        {
            if i - start >= 2 {
                on_part(&word[start..i]);
            }
            start = i;
        }
    }
    if start != 0 && word.len() - start >= 2 {
        on_part(&word[start..]);
    }
}

fn for_each_latin_term_with_scratch(
    text: &str,
    scratch: &mut String,
    mut on_term: impl FnMut(&str),
) {
    let mut emit = |raw: &str| {
        let token = if raw.bytes().any(|b| b.is_ascii_uppercase()) {
            scratch.clear();
            scratch.push_str(raw);
            scratch.make_ascii_lowercase();
            scratch.as_str()
        } else {
            raw
        };
        on_term(token);
        let stem = stem_latin_token(token);
        if stem != token {
            on_term(&stem);
        }
    };
    for raw in latin_tokens(text) {
        emit(raw);
        for_each_camel_part(raw, &mut emit);
    }
}

fn for_each_latin_term(text: &str, on_term: impl FnMut(&str)) {
    let mut scratch = String::new();
    for_each_latin_term_with_scratch(text, &mut scratch, on_term);
}

fn extract_query_terms(query: &str) -> (BTreeSet<u32>, BTreeSet<String>) {
    let trimmed = query.trim_matches(|ch: char| !ch.is_alphanumeric());
    let single_han =
        trimmed.chars().count() == 1 && trimmed.chars().next().is_some_and(is_cjk_ideograph);
    let mut cjk_keys = BTreeSet::new();
    for_each_cjk_term(query, single_han, |key| {
        cjk_keys.insert(key);
    });
    let mut latin_keys = BTreeSet::new();
    for_each_latin_term(query, |term| {
        if !latin_keys.contains(term) {
            latin_keys.insert(term.to_owned());
        }
    });
    (cjk_keys, latin_keys)
}

fn document_terms(text: &str) -> (u32, BTreeMap<u32, u16>, BTreeMap<String, u16>) {
    let mut cjk: BTreeMap<u32, u16> = BTreeMap::new();
    let char_len = for_each_cjk_term(text, true, |key| {
        let count = cjk.entry(key).or_default();
        *count = count.saturating_add(1);
    });
    let mut latin: BTreeMap<String, u16> = BTreeMap::new();
    for_each_latin_term(text, |term| {
        if let Some(count) = latin.get_mut(term) {
            *count = count.saturating_add(1);
        } else {
            latin.insert(term.to_owned(), 1);
        }
    });
    (char_len, cjk, latin)
}

fn transcript_text(segment: &UtteranceSegment) -> Cow<'_, str> {
    let speaker = segment.speaker.as_deref().unwrap_or_default();
    if speaker.is_empty() {
        Cow::Borrowed(segment.text.as_str())
    } else {
        Cow::Owned(format!("{speaker} {}", segment.text))
    }
}

fn term_score(mode: ScoringMode, idf: f64, tf: u16, char_len: u32, avgdl: f64) -> f64 {
    match mode {
        ScoringMode::IdfSum => idf,
        ScoringMode::Bm25 { k1, b } => {
            let tf = f64::from(tf);
            let dl = f64::from(char_len.max(1));
            let norm = tf * (k1 + 1.0) / (tf + k1 * (1.0 - b + b * (dl / avgdl)));
            idf * norm
        }
    }
}

fn collect_ranked_hits(scores: &[f64], touched: Vec<usize>, limit: usize) -> Vec<SearchHit> {
    let mut hits: Vec<SearchHit> = touched
        .into_iter()
        .filter_map(|idx| {
            let s = scores[idx];
            if s > 0.0 {
                Some(SearchHit {
                    doc_index: idx,
                    score: s,
                })
            } else {
                None
            }
        })
        .collect();

    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.doc_index.cmp(&b.doc_index))
    });
    if hits.len() > limit {
        hits.truncate(limit);
    }
    hits
}

/// Scoring mode for [`ContextSearchIndex::search`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScoringMode {
    /// Sum of `ln(1 + N / df)` across matching query terms.
    IdfSum,
    /// Okapi BM25 scoring with saturation `k1` and document-length normalization `b`.
    Bm25 {
        /// Term-frequency saturation parameter (typically `1.2`).
        k1: f64,
        /// Document-length normalization parameter (typically `0.75`).
        b: f64,
    },
}

impl Default for ScoringMode {
    fn default() -> Self {
        Self::Bm25 { k1: 1.2, b: 0.75 }
    }
}

/// Ranked document hit returned by [`ContextSearchIndex::search`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SearchHit {
    /// Zero-based document index in the corpus.
    pub doc_index: usize,
    /// Relevance score (`> 0.0`).
    pub score: f64,
}

/// Inverted index over Chinese 2-character bigrams (`u32` packed keys) and Latin tokens/stems
/// for offline Q&A retrieval.
#[derive(Debug, Clone, Default)]
pub struct ContextSearchIndex {
    doc_count: usize,
    total_chars: usize,
    doc_char_lens: Vec<u32>,
    cjk_postings: BTreeMap<u32, Vec<(u32, u16)>>,
    latin_postings: BTreeMap<String, Vec<(u32, u16)>>,
    last_hit_count: usize,
}

impl ContextSearchIndex {
    /// Creates an empty [`ContextSearchIndex`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a [`ContextSearchIndex`] from a slice of document texts.
    #[must_use]
    pub fn build(texts: &[&str]) -> Self {
        let mut index = Self {
            doc_count: 0,
            total_chars: 0,
            doc_char_lens: Vec::with_capacity(texts.len()),
            cjk_postings: BTreeMap::new(),
            latin_postings: BTreeMap::new(),
            last_hit_count: 0,
        };
        for text in texts {
            let _ = index.add_document(text);
        }
        index
    }

    /// Indexes a single document and returns its 0-based `doc_index`.
    pub fn add_document(&mut self, text: &str) -> usize {
        let doc_id = self.doc_count as u32;
        self.doc_count += 1;

        let (char_len, cjk_tf, latin_tf) = document_terms(text);
        self.total_chars = self.total_chars.saturating_add(char_len as usize);
        self.doc_char_lens.push(char_len.max(1));

        for (key, tf) in cjk_tf {
            self.cjk_postings.entry(key).or_default().push((doc_id, tf));
        }
        for (term, tf) in latin_tf {
            self.latin_postings
                .entry(term)
                .or_default()
                .push((doc_id, tf));
        }

        doc_id as usize
    }

    /// Returns the number of indexed documents.
    #[must_use]
    pub const fn doc_count(&self) -> usize {
        self.doc_count
    }

    /// Returns the total number of Unicode characters across all indexed documents.
    #[must_use]
    pub const fn total_chars(&self) -> usize {
        self.total_chars
    }

    /// Returns the total number of unique CJK bigram + Latin terms in the index vocabulary.
    #[must_use]
    pub fn vocab_size(&self) -> usize {
        self.cjk_postings.len() + self.latin_postings.len()
    }

    /// Returns the hit count from the most recent [`Self::query_indices`] call.
    #[must_use]
    pub const fn last_hit_count(&self) -> usize {
        self.last_hit_count
    }

    /// Searches the index for `query` under `mode`, returning at most `limit` [`SearchHit`]s
    /// ordered by score descending, then `doc_index` ascending.
    #[must_use]
    pub fn search(&self, query: &str, limit: usize, mode: ScoringMode) -> Vec<SearchHit> {
        if self.doc_count == 0 || limit == 0 {
            return Vec::new();
        }

        let (cjk_keys, latin_keys) = extract_query_terms(query);
        if cjk_keys.is_empty() && latin_keys.is_empty() {
            return Vec::new();
        }

        let n = self.doc_count as f64;
        let avgdl = (self.total_chars as f64 / n).max(1.0);
        let mut scores = vec![0.0f64; self.doc_count];
        let mut touched = Vec::new();

        let mut accumulate = |postings: &[(u32, u16)]| {
            if postings.is_empty() {
                return;
            }
            let df = postings.len() as f64;
            let idf = (1.0 + n / df).ln();
            for &(doc_id, tf) in postings {
                let idx = doc_id as usize;
                if scores[idx] == 0.0 {
                    touched.push(idx);
                }
                scores[idx] += term_score(mode, idf, tf, self.doc_char_lens[idx], avgdl);
            }
        };

        for key in cjk_keys {
            if let Some(postings) = self.cjk_postings.get(&key) {
                accumulate(postings);
            }
        }
        for term in latin_keys {
            if let Some(postings) = self.latin_postings.get(&term) {
                accumulate(postings);
            }
        }

        collect_ranked_hits(&scores, touched, limit)
    }

    /// Searches using default BM25 scoring, updates `last_hit_count`, and returns matching document indices.
    pub fn query_indices(&mut self, query: &str, limit: usize) -> Vec<usize> {
        let hits = self.search(query, limit, ScoringMode::default());
        self.last_hit_count = hits.len();
        hits.into_iter().map(|h| h.doc_index).collect()
    }
}

/// Ranks `texts` against `query` using IDF-weighted Chinese character bigrams and Latin words
/// (`ln(1 + N / df)`), returning at most `limit` 0-based indices in descending score order.
#[must_use]
pub fn rank_texts(query: &str, texts: &[&str], limit: usize) -> Vec<usize> {
    if texts.is_empty() || limit == 0 {
        return Vec::new();
    }

    let (cjk_keys, latin_keys) = extract_query_terms(query);
    if cjk_keys.is_empty() && latin_keys.is_empty() {
        return Vec::new();
    }

    let mut cjk_term_ids: BTreeMap<u32, usize> = BTreeMap::new();
    for key in cjk_keys {
        let tid = cjk_term_ids.len();
        cjk_term_ids.insert(key, tid);
    }
    let cjk_count = cjk_term_ids.len();

    let mut latin_term_ids: BTreeMap<String, usize> = BTreeMap::new();
    for term in latin_keys {
        let tid = cjk_count + latin_term_ids.len();
        latin_term_ids.insert(term, tid);
    }
    let total_terms = cjk_count + latin_term_ids.len();

    let mut postings: Vec<Vec<usize>> = vec![Vec::new(); total_terms];
    let mut doc_seen = vec![usize::MAX; total_terms];
    let mut scratch = String::new();
    let mut any_match = false;

    for (doc_idx, &text) in texts.iter().enumerate() {
        if !cjk_term_ids.is_empty() {
            let _ = for_each_cjk_term(text, true, |key| {
                if let Some(&tid) = cjk_term_ids.get(&key) {
                    if doc_seen[tid] != doc_idx {
                        doc_seen[tid] = doc_idx;
                        postings[tid].push(doc_idx);
                        any_match = true;
                    }
                }
            });
        }
        if !latin_term_ids.is_empty() {
            for_each_latin_term_with_scratch(text, &mut scratch, |term| {
                if let Some(&tid) = latin_term_ids.get(term) {
                    if doc_seen[tid] != doc_idx {
                        doc_seen[tid] = doc_idx;
                        postings[tid].push(doc_idx);
                        any_match = true;
                    }
                }
            });
        }
    }

    if !any_match {
        return Vec::new();
    }

    let n = texts.len() as f64;
    let mut scores = vec![0.0f64; texts.len()];
    let mut touched = Vec::new();
    for doc_ids in &postings {
        if doc_ids.is_empty() {
            continue;
        }
        let idf = (1.0 + n / doc_ids.len() as f64).ln();
        for &doc_idx in doc_ids {
            if scores[doc_idx] == 0.0 {
                touched.push(doc_idx);
            }
            scores[doc_idx] += idf;
        }
    }

    collect_ranked_hits(&scores, touched, limit)
        .into_iter()
        .map(|hit| hit.doc_index)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Term {
    Cjk(u32),
    Latin(String),
}

type SegmentPostings = Vec<(SegmentId, u16)>;
type TitlePostings = BTreeMap<Arc<str>, u16>;

const MAX_INDEXED_TITLE_CHARS: usize = 4_096;

const CACHE_MAGIC: &[u8; 8] = b"KOEIDX01";
const CACHE_VERSION: u32 = 3;
const CACHE_HEADER_BYTES: usize = CACHE_MAGIC.len() + 4 + 32;
const CACHE_CHECKSUM_BYTES: usize = 32;

#[derive(Clone, Copy)]
struct CacheLimits {
    records: usize,
    segments: usize,
    bytes: usize,
}

const CACHE_LIMITS: CacheLimits = CacheLimits {
    records: 100_000,
    segments: 1_000_000,
    bytes: 256 * 1024 * 1024,
};

#[derive(Debug, Clone, Default)]
struct PostingList {
    doc_freq: usize,
    records: BTreeMap<Arc<str>, SegmentPostings>,
}

#[derive(Debug, Clone)]
struct IndexedRecord {
    lengths: BTreeMap<SegmentId, u32>,
    total_chars: u64,
    terms: Vec<Term>,
    title_length: u32,
    title_terms: Vec<Term>,
    created_at_epoch_sec: Option<u64>,
    mode: Option<Arc<str>>,
    speakers: BTreeMap<SegmentId, Arc<str>>,
}

fn strip_speaker_colons_ref(raw: &str) -> &str {
    let mut normalized = raw.trim();
    while let Some(stripped) = normalized.strip_suffix([':', '：']) {
        normalized = stripped.trim();
    }
    normalized
}

/// Optional structured filters for narrowing workspace search and Ask retrieval.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchFilter {
    /// Inclusive lower bound on recording creation timestamp in Unix epoch seconds.
    pub date_from: Option<u64>,
    /// Inclusive upper bound on recording creation timestamp in Unix epoch seconds.
    pub date_to: Option<u64>,
    /// Optional speaker label filter matched against segment speakers (ASCII case-insensitive).
    pub speaker: Option<String>,
    /// Optional recording workspace mode slug (`"quick_note"`, `"all_day"`, or `"meeting"`).
    pub mode: Option<String>,
}

impl SearchFilter {
    /// Returns the trimmed, colon-stripped speaker filter if present and non-empty.
    #[must_use]
    pub fn normalized_speaker(&self) -> Option<&str> {
        self.speaker
            .as_deref()
            .map(strip_speaker_colons_ref)
            .filter(|s| !s.is_empty())
    }

    /// Returns the trimmed mode slug filter if present and non-empty.
    #[must_use]
    pub fn normalized_mode(&self) -> Option<&str> {
        self.mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Returns `true` when no filter constraints are active.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.date_from.is_none()
            && self.date_to.is_none()
            && self.normalized_speaker().is_none()
            && self.normalized_mode().is_none()
    }

    /// Returns `true` when any record-level filter (`date_from`, `date_to`, `mode`) is active.
    #[must_use]
    pub fn has_record_filters(&self) -> bool {
        self.date_from.is_some() || self.date_to.is_some() || self.normalized_mode().is_some()
    }

    /// Returns `true` when the date bounds are inverted (`date_from > date_to`).
    #[must_use]
    pub const fn is_unsatisfiable(&self) -> bool {
        matches!((self.date_from, self.date_to), (Some(from), Some(to)) if from > to)
    }

    /// Checks whether a recording timestamp matches `date_from`/`date_to` bounds.
    #[must_use]
    pub fn matches_timestamp(&self, timestamp: Option<u64>) -> bool {
        if self.is_unsatisfiable() {
            return false;
        }
        if self.date_from.is_none() && self.date_to.is_none() {
            return true;
        }
        let Some(ts) = timestamp else {
            return false;
        };
        self.date_from.is_none_or(|from| ts >= from) && self.date_to.is_none_or(|to| ts <= to)
    }

    /// Checks whether a recording's timestamp and mode satisfy the record-level filters.
    #[must_use]
    pub fn matches_record(&self, created_at_epoch_sec: u64, mode: Option<&str>) -> bool {
        self.matches_record_optional(Some(created_at_epoch_sec), mode)
    }

    /// Checks whether optional recording metadata satisfies the record-level filters.
    #[must_use]
    pub fn matches_record_optional(
        &self,
        created_at_epoch_sec: Option<u64>,
        mode: Option<&str>,
    ) -> bool {
        if !self.matches_timestamp(created_at_epoch_sec) {
            return false;
        }
        if let Some(wanted_mode) = self.normalized_mode() {
            if !mode.is_some_and(|actual| actual.trim().eq_ignore_ascii_case(wanted_mode)) {
                return false;
            }
        }
        true
    }

    /// Checks whether a segment speaker label satisfies the optional speaker filter.
    #[must_use]
    pub fn matches_speaker(&self, speaker: Option<&str>) -> bool {
        let Some(wanted) = self.normalized_speaker() else {
            return true;
        };
        speaker
            .map(strip_speaker_colons_ref)
            .filter(|s| !s.is_empty())
            .is_some_and(|actual| actual.eq_ignore_ascii_case(wanted))
    }

    /// Checks whether a segment satisfies all active filters.
    #[must_use]
    pub fn matches_segment(
        &self,
        created_at_epoch_sec: u64,
        mode: Option<&str>,
        speaker: Option<&str>,
    ) -> bool {
        self.matches_record(created_at_epoch_sec, mode) && self.matches_speaker(speaker)
    }
}

/// Structured search request combining query text with optional metadata filters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchQuery {
    /// Natural-language or keyword search query text.
    pub text: String,
    /// Optional structured metadata filters.
    pub filter: SearchFilter,
}

impl SearchQuery {
    /// Creates an unfiltered [`SearchQuery`].
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            filter: SearchFilter::default(),
        }
    }

    /// Creates a [`SearchQuery`] with structured filters.
    #[must_use]
    pub fn with_filter(text: impl Into<String>, filter: SearchFilter) -> Self {
        Self {
            text: text.into(),
            filter,
        }
    }
}

/// Ranked hit in an incremental workspace search.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceSearchHit {
    /// Owning record's stable identity.
    pub record_id: String,
    /// Matching segment within the record.
    pub segment_id: SegmentId,
    /// Relevance score, greater than zero.
    pub score: f64,
}

/// Incremental Chinese bigram and Latin stem index over live recording segments.
///
/// Postings are grouped by record and removed immediately with the record.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceSearchIndex {
    records: BTreeMap<Arc<str>, IndexedRecord>,
    postings: BTreeMap<Term, PostingList>,
    title_postings: BTreeMap<Term, TitlePostings>,
    total_title_chars: u64,
    doc_count: usize,
    total_chars: u64,
}

impl WorkspaceSearchIndex {
    /// Maximum size of a supported encoded snapshot, including its header and checksum.
    pub const MAX_CACHE_BYTES: usize = CACHE_LIMITS.bytes;

    /// Replaces all indexed segments for a record. An empty slice removes the record.
    pub fn upsert_record(&mut self, record_id: &str, segments: &[(SegmentId, &str)]) {
        self.upsert_titled_record(record_id, "", segments);
    }

    /// Indexes the record title once and the transcript segments separately. An empty slice removes the record.
    pub fn upsert_titled_record(
        &mut self,
        record_id: &str,
        title: &str,
        segments: &[(SegmentId, &str)],
    ) {
        self.remove_record(record_id);
        if segments.is_empty() {
            return;
        }
        let mut lengths = BTreeMap::new();
        let mut postings: BTreeMap<Term, SegmentPostings> = BTreeMap::new();
        let sorted: BTreeMap<_, _> = segments.iter().copied().collect();
        for (id, text) in sorted {
            let (length, cjk, latin) = document_terms(text);
            lengths.insert(id, length);
            for (term, frequency) in cjk
                .into_iter()
                .map(|(key, tf)| (Term::Cjk(key), tf))
                .chain(latin.into_iter().map(|(word, tf)| (Term::Latin(word), tf)))
            {
                postings.entry(term).or_default().push((id, frequency));
            }
        }
        self.insert_record(record_id.into(), lengths, postings);
        self.update_title(record_id, title);
    }

    /// Indexes transcript text and its speaker labels from an utterance spine.
    pub fn upsert_spine(&mut self, record_id: &str, title: &str, spine: &UtteranceSpine) {
        self.upsert_transcript_iter(record_id, title, spine.iter());
    }

    /// Indexes transcript text, speaker labels, and recording metadata for filtered search.
    pub fn upsert_spine_with_metadata(
        &mut self,
        record_id: &str,
        title: &str,
        spine: &UtteranceSpine,
        created_at_epoch_sec: u64,
        mode: &str,
    ) {
        self.upsert_transcript_iter(record_id, title, spine.iter());
        self.set_record_metadata(record_id, created_at_epoch_sec, mode);
    }

    /// Attaches recording creation timestamp and mode slug metadata to an indexed record.
    pub fn set_record_metadata(&mut self, record_id: &str, created_at_epoch_sec: u64, mode: &str) {
        if let Some(record) = self.records.get_mut(record_id) {
            record.created_at_epoch_sec = Some(created_at_epoch_sec);
            let trimmed = mode.trim();
            record.mode = (!trimmed.is_empty()).then(|| Arc::from(trimmed));
        }
    }

    /// Indexes transcript text and its speaker labels, with a separate record title.
    pub fn upsert_transcript(
        &mut self,
        record_id: &str,
        title: &str,
        segments: &[UtteranceSegment],
    ) {
        self.upsert_transcript_iter(record_id, title, segments);
    }

    fn upsert_transcript_iter<'a>(
        &mut self,
        record_id: &str,
        title: &str,
        segments: impl IntoIterator<Item = &'a UtteranceSegment>,
    ) {
        let mut documents = Vec::new();
        let mut speakers = BTreeMap::new();
        for segment in segments {
            if let Some(spk) = segment
                .speaker
                .as_deref()
                .map(strip_speaker_colons_ref)
                .filter(|s| !s.is_empty())
            {
                speakers.insert(segment.id, Arc::from(spk));
            }
            documents.push((segment.id, transcript_text(segment)));
        }
        let borrowed: Vec<_> = documents
            .iter()
            .map(|(id, text)| (*id, text.as_ref()))
            .collect();
        self.upsert_titled_record(record_id, title, &borrowed);
        if let Some(record) = self.records.get_mut(record_id) {
            record.speakers = speakers;
        }
    }

    /// Synchronizes an indexed record between two snapshots, appending suffixes when possible.
    pub fn sync_transcript(
        &mut self,
        record_id: &str,
        previous: Option<(&str, &UtteranceSpine)>,
        current: Option<(&str, &UtteranceSpine)>,
    ) -> bool {
        let (prev_title, prev_spine) = match previous.filter(|(_, spine)| !spine.is_empty()) {
            Some((title, spine)) => (title, Some(spine)),
            None => ("", None),
        };
        let (curr_title, curr_spine) = match current.filter(|(_, spine)| !spine.is_empty()) {
            Some((title, spine)) => (title, Some(spine)),
            None => ("", None),
        };
        if prev_spine.is_none() && curr_spine.is_none() {
            return false;
        }
        let prev_len = prev_spine.map_or(0, UtteranceSpine::len);
        let curr_len = curr_spine.map_or(0, UtteranceSpine::len);
        let same_prefix = curr_len >= prev_len
            && match (prev_spine, curr_spine) {
                (None, _) => true,
                (Some(_), None) => false,
                (Some(prev), Some(curr)) => prev.iter().zip(curr.iter()).all(|(a, b)| {
                    a.id == b.id
                        && a.text == b.text
                        && a.speaker.as_deref().unwrap_or_default()
                            == b.speaker.as_deref().unwrap_or_default()
                }),
            };
        if prev_len == curr_len && same_prefix {
            if prev_title == curr_title {
                return false;
            }
            self.update_title(record_id, curr_title);
            return true;
        }
        if prev_len > 0 && curr_len > prev_len && same_prefix {
            if let Some(curr) = curr_spine {
                if self.append_transcript_suffix_iter(record_id, curr.iter().skip(prev_len)) {
                    if prev_title != curr_title {
                        self.update_title(record_id, curr_title);
                    }
                    return true;
                }
            }
        }
        match curr_spine {
            Some(curr) => self.upsert_spine(record_id, curr_title, curr),
            None => self.remove_record(record_id),
        }
        true
    }

    /// Appends strictly increasing transcript IDs after an existing record's last ID.
    /// Returns false without changing the index if the suffix cannot be appended.
    pub fn append_transcript_suffix(
        &mut self,
        record_id: &str,
        suffix: &[UtteranceSegment],
    ) -> bool {
        self.append_transcript_suffix_iter(record_id, suffix)
    }

    fn append_transcript_suffix_iter<'a>(
        &mut self,
        record_id: &str,
        suffix: impl IntoIterator<Item = &'a UtteranceSegment>,
    ) -> bool {
        let suffix: Vec<&UtteranceSegment> = suffix.into_iter().collect();
        let Some((key, _)) = self.records.get_key_value(record_id) else {
            return false;
        };
        let key = Arc::clone(key);
        let Some(record) = self.records.get_mut(record_id) else {
            return false;
        };
        let Some((&last, _)) = record.lengths.last_key_value() else {
            return false;
        };
        if suffix.first().is_none_or(|segment| segment.id <= last)
            || suffix
                .iter()
                .zip(suffix.iter().skip(1))
                .any(|(a, b)| a.id >= b.id)
        {
            return false;
        }
        for &segment in &suffix {
            if let Some(spk) = segment
                .speaker
                .as_deref()
                .map(strip_speaker_colons_ref)
                .filter(|s| !s.is_empty())
            {
                record.speakers.insert(segment.id, Arc::from(spk));
            }
            let (length, cjk, latin) = document_terms(&transcript_text(segment));
            record.lengths.insert(segment.id, length);
            record.total_chars += u64::from(length);
            self.total_chars += u64::from(length);
            for (term, frequency) in cjk
                .into_iter()
                .map(|(key, tf)| (Term::Cjk(key), tf))
                .chain(latin.into_iter().map(|(word, tf)| (Term::Latin(word), tf)))
            {
                if let Err(position) = record.terms.binary_search(&term) {
                    record.terms.insert(position, term.clone());
                }
                let list = self.postings.entry(term).or_default();
                list.doc_freq += 1;
                list.records
                    .entry(Arc::clone(&key))
                    .or_default()
                    .push((segment.id, frequency));
            }
        }
        self.doc_count += suffix.len();
        true
    }

    /// Updates a record's title index after a rename or after restoring cached segments.
    pub fn update_title(&mut self, record_id: &str, title: &str) {
        let Some((key, _)) = self.records.get_key_value(record_id) else {
            return;
        };
        let key = Arc::clone(key);
        self.remove_title(record_id);
        let end = title
            .char_indices()
            .nth(MAX_INDEXED_TITLE_CHARS)
            .map_or(title.len(), |(offset, _)| offset);
        let (length, cjk, latin) = document_terms(&title[..end]);
        if let Some(record) = self.records.get_mut(record_id) {
            record.title_length = length;
            self.total_title_chars += u64::from(length);
            for (term, tf) in cjk
                .into_iter()
                .map(|(term, tf)| (Term::Cjk(term), tf))
                .chain(latin.into_iter().map(|(term, tf)| (Term::Latin(term), tf)))
            {
                self.title_postings
                    .entry(term.clone())
                    .or_default()
                    .insert(Arc::clone(&key), tf);
                record.title_terms.push(term);
            }
        }
    }

    fn remove_title(&mut self, record_id: &str) {
        if let Some(record) = self.records.get_mut(record_id) {
            self.total_title_chars -= u64::from(std::mem::take(&mut record.title_length));
            for term in record.title_terms.drain(..) {
                if let std::collections::btree_map::Entry::Occupied(mut entry) =
                    self.title_postings.entry(term)
                {
                    entry.get_mut().remove(record_id);
                    if entry.get().is_empty() {
                        entry.remove();
                    }
                }
            }
        }
    }

    fn insert_record(
        &mut self,
        id: Arc<str>,
        lengths: BTreeMap<SegmentId, u32>,
        postings: BTreeMap<Term, SegmentPostings>,
    ) {
        let total_chars = lengths.values().map(|&length| u64::from(length)).sum();
        self.doc_count += lengths.len();
        self.total_chars += total_chars;
        let mut terms = Vec::with_capacity(postings.len());
        for (term, record_postings) in postings {
            let list = self.postings.entry(term.clone()).or_default();
            list.doc_freq += record_postings.len();
            list.records.insert(Arc::clone(&id), record_postings);
            terms.push(term);
        }
        self.records.insert(
            id,
            IndexedRecord {
                lengths,
                total_chars,
                terms,
                title_length: 0,
                title_terms: Vec::new(),
                created_at_epoch_sec: None,
                mode: None,
                speakers: BTreeMap::new(),
            },
        );
    }

    /// Removes all postings and corpus statistics for the given record, if present.
    pub fn remove_record(&mut self, record_id: &str) {
        self.remove_title(record_id);
        let Some(record) = self.records.remove(record_id) else {
            return;
        };
        self.doc_count -= record.lengths.len();
        self.total_chars -= record.total_chars;
        for term in record.terms {
            if let std::collections::btree_map::Entry::Occupied(mut entry) =
                self.postings.entry(term)
            {
                let list = entry.get_mut();
                if let Some(removed) = list.records.remove(record_id) {
                    list.doc_freq -= removed.len();
                }
                if list.doc_freq == 0 {
                    entry.remove();
                }
            }
        }
    }

    /// Searches the whole workspace or one record with corpus-local BM25 statistics.
    ///
    /// Results are ordered by descending score and ascending record and segment ID.
    #[must_use]
    pub fn search_scoped(
        &self,
        scope_record_id: Option<&str>,
        query: &str,
        limit: usize,
        mode: ScoringMode,
    ) -> Vec<WorkspaceSearchHit> {
        let (doc_count, total_chars) = if let Some(id) = scope_record_id {
            let Some(record) = self.records.get(id) else {
                return Vec::new();
            };
            (record.lengths.len(), record.total_chars)
        } else {
            (self.doc_count, self.total_chars)
        };
        if doc_count == 0 || limit == 0 {
            return Vec::new();
        }

        let (cjk, latin) = extract_query_terms(query);
        let terms: Vec<_> = cjk
            .into_iter()
            .map(Term::Cjk)
            .chain(latin.into_iter().map(Term::Latin))
            .map(|term| (self.postings.get(&term), self.title_postings.get(&term)))
            .collect();
        let dense = scope_record_id.is_none()
            && terms
                .iter()
                .filter_map(|(list, _)| *list)
                .map(|list| list.doc_freq)
                .sum::<usize>()
                >= 512;
        let n = doc_count as f64;
        let avgdl = (total_chars as f64 / n).max(1.0);
        let mut scores = BTreeMap::<(&str, SegmentId), f64>::new();
        let mut record_postings = BTreeMap::<&str, Vec<(f64, &SegmentPostings)>>::new();
        let mut title_scores = BTreeMap::<&str, f64>::new();
        let title_count = self.records.len() as f64;
        let avg_title_len = (self.total_title_chars as f64 / title_count).max(1.0);
        for (list, title_postings) in terms {
            if let Some(postings) = title_postings {
                if let Some(id) = scope_record_id {
                    if let Some((&tf, record)) = postings.get(id).zip(self.records.get(id)) {
                        let length = record.title_length;
                        *title_scores.entry(id).or_default() +=
                            term_score(mode, 2.0_f64.ln(), tf, length, f64::from(length).max(1.0));
                    }
                } else {
                    let idf = (1.0 + title_count / postings.len() as f64).ln();
                    for (id, &tf) in postings {
                        if let Some(record) = self.records.get(id) {
                            *title_scores.entry(id).or_default() +=
                                term_score(mode, idf, tf, record.title_length, avg_title_len);
                        }
                    }
                }
            }
            let Some(list) = list else {
                continue;
            };
            let mut accumulate = |id, record: &IndexedRecord, postings: &SegmentPostings, idf| {
                for &(segment, tf) in postings {
                    if let Some(&length) = record.lengths.get(&segment) {
                        *scores.entry((id, segment)).or_default() +=
                            term_score(mode, idf, tf, length, avgdl);
                    }
                }
            };
            if let Some(id) = scope_record_id {
                if let Some((postings, record)) = list.records.get(id).zip(self.records.get(id)) {
                    accumulate(id, record, postings, (1.0 + n / postings.len() as f64).ln());
                }
            } else {
                let idf = (1.0 + n / list.doc_freq as f64).ln();
                for (id, postings) in &list.records {
                    if dense {
                        record_postings.entry(id).or_default().push((idf, postings));
                    } else if let Some(record) = self.records.get(id) {
                        accumulate(id.as_ref(), record, postings, idf);
                    }
                }
            }
        }

        let mut hits = Vec::new();
        // Grouped postings retain query term order, including the floating-point
        // addition order of the sparse path. Only body-matched records need rows.
        for (id, postings) in record_postings {
            let Some(record) = self.records.get(id) else {
                continue;
            };
            let Some(((&first, _), (&last, _))) = record
                .lengths
                .first_key_value()
                .zip(record.lengths.last_key_value())
            else {
                continue;
            };
            let contiguous = last
                .ordinal()
                .checked_sub(first.ordinal())
                .is_some_and(|span| span as usize + 1 == record.lengths.len());
            let mut rows: Vec<_> = record
                .lengths
                .iter()
                .map(|(&id, &len)| (id, len, 0.0))
                .collect();
            for (idf, postings) in postings {
                for &(segment, tf) in postings {
                    let position = if contiguous {
                        segment
                            .ordinal()
                            .checked_sub(first.ordinal())
                            .map(|offset| offset as usize)
                    } else {
                        rows.binary_search_by_key(&segment, |row| row.0).ok()
                    };
                    if let Some((_, length, score)) = position.and_then(|pos| rows.get_mut(pos)) {
                        *score += term_score(mode, idf, tf, *length, avgdl);
                    }
                }
            }
            if let Some(title_score) = title_scores.remove(id) {
                let mut best = (0, 0.0);
                for (position, &(_, _, score)) in rows.iter().enumerate() {
                    if score > best.1 {
                        best = (position, score);
                    }
                }
                if let Some((_, _, score)) = rows.get_mut(best.0) {
                    *score += title_score;
                }
            }
            hits.extend(
                rows.into_iter().filter_map(|(segment, _, score)| {
                    (score > 0.0).then_some(((id, segment), score))
                }),
            );
        }

        // A matched title boosts the best transcript hit, or supplies one opening
        // segment when no segment matched the query.
        for (id, title_score) in title_scores {
            if let Some((&first, _)) = self
                .records
                .get(id)
                .and_then(|record| record.lengths.first_key_value())
            {
                if dense {
                    if title_score > 0.0 {
                        hits.push(((id, first), title_score));
                    }
                    continue;
                }
                let mut best = (first, 0.0);
                for (&(hit_record, segment), &score) in scores.range((id, first)..) {
                    if hit_record != id {
                        break;
                    }
                    if score > best.1 {
                        best = (segment, score);
                    }
                }
                *scores.entry((id, best.0)).or_default() += title_score;
            }
        }

        hits.extend(scores.into_iter().filter(|(_, score)| *score > 0.0));
        let order = |(a_key, a_score): &((&str, SegmentId), f64),
                     (b_key, b_score): &((&str, SegmentId), f64)| {
            b_score
                .partial_cmp(a_score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| a_key.cmp(b_key))
        };
        if hits.len() > limit {
            hits.select_nth_unstable_by(limit, order);
            hits.truncate(limit);
        }
        hits.sort_unstable_by(order);
        hits.into_iter()
            .map(|((id, segment_id), score)| WorkspaceSearchHit {
                record_id: id.to_owned(),
                segment_id,
                score,
            })
            .collect()
    }

    /// Searches the whole workspace or one record with structured metadata filters applied.
    #[must_use]
    pub fn search_scoped_filtered(
        &self,
        scope_record_id: Option<&str>,
        query: &str,
        filter: &SearchFilter,
        limit: usize,
        mode: ScoringMode,
    ) -> Vec<WorkspaceSearchHit> {
        if filter.is_empty() {
            return self.search_scoped(scope_record_id, query, limit, mode);
        }
        if limit == 0 || filter.is_unsatisfiable() {
            return Vec::new();
        }
        let (cjk, latin) = extract_query_terms(query);
        if cjk.is_empty() && latin.is_empty() {
            return Vec::new();
        }

        let mut eligible_records: BTreeMap<&str, &IndexedRecord> = BTreeMap::new();
        let mut doc_count = 0usize;
        let mut total_chars = 0u64;
        let mut title_count = 0usize;
        let mut total_title_chars = 0u64;
        let mut first_eligible_seg: BTreeMap<&str, SegmentId> = BTreeMap::new();

        let inspect_record = |record: &IndexedRecord| -> Option<(usize, u64, SegmentId)> {
            if !filter.matches_record_optional(record.created_at_epoch_sec, record.mode.as_deref())
            {
                return None;
            }
            let mut seg_count = 0usize;
            let mut chars = 0u64;
            let mut first = None;
            for (&seg_id, &len) in &record.lengths {
                let speaker = record.speakers.get(&seg_id).map(Arc::as_ref);
                if filter.matches_speaker(speaker) {
                    seg_count += 1;
                    chars += u64::from(len);
                    if first.is_none() {
                        first = Some(seg_id);
                    }
                }
            }
            first.map(|seg_id| (seg_count, chars, seg_id))
        };

        if let Some(id) = scope_record_id {
            if let Some((key, record)) = self.records.get_key_value(id) {
                if let Some((segs, chars, first)) = inspect_record(record) {
                    eligible_records.insert(key.as_ref(), record);
                    first_eligible_seg.insert(key.as_ref(), first);
                    doc_count = segs;
                    total_chars = chars;
                    title_count = 1;
                    total_title_chars = u64::from(record.title_length);
                }
            }
        } else {
            for (key, record) in &self.records {
                if let Some((segs, chars, first)) = inspect_record(record) {
                    eligible_records.insert(key.as_ref(), record);
                    first_eligible_seg.insert(key.as_ref(), first);
                    doc_count += segs;
                    total_chars += chars;
                    title_count += 1;
                    total_title_chars += u64::from(record.title_length);
                }
            }
        }

        if doc_count == 0 {
            return Vec::new();
        }

        let n = doc_count as f64;
        let avgdl = (total_chars as f64 / n).max(1.0);
        let title_n = title_count as f64;
        let avg_title_len = (total_title_chars as f64 / title_n).max(1.0);
        let mut scores = BTreeMap::<(&str, SegmentId), f64>::new();
        let mut title_scores = BTreeMap::<&str, f64>::new();

        for term in cjk
            .into_iter()
            .map(Term::Cjk)
            .chain(latin.into_iter().map(Term::Latin))
        {
            if let Some(postings) = self.title_postings.get(&term) {
                if let Some(id) = scope_record_id {
                    if let Some((&tf, &record)) = postings.get(id).zip(eligible_records.get(id)) {
                        let length = record.title_length;
                        *title_scores.entry(id).or_default() +=
                            term_score(mode, 2.0_f64.ln(), tf, length, f64::from(length).max(1.0));
                    }
                } else {
                    let df = postings
                        .keys()
                        .filter(|id| eligible_records.contains_key(id.as_ref()))
                        .count();
                    if df > 0 {
                        let idf = (1.0 + title_n / df as f64).ln();
                        for (id, &tf) in postings {
                            if let Some(&record) = eligible_records.get(id.as_ref()) {
                                *title_scores.entry(id.as_ref()).or_default() +=
                                    term_score(mode, idf, tf, record.title_length, avg_title_len);
                            }
                        }
                    }
                }
            }

            let Some(list) = self.postings.get(&term) else {
                continue;
            };
            let mut matched_entries: Vec<(&str, SegmentId, u16, u32)> = Vec::new();
            if let Some(id) = scope_record_id {
                if let Some((postings, &record)) =
                    list.records.get(id).zip(eligible_records.get(id))
                {
                    for &(seg_id, tf) in postings {
                        let speaker = record.speakers.get(&seg_id).map(Arc::as_ref);
                        if filter.matches_speaker(speaker) {
                            if let Some(&len) = record.lengths.get(&seg_id) {
                                matched_entries.push((id, seg_id, tf, len));
                            }
                        }
                    }
                }
            } else {
                for (id, postings) in &list.records {
                    let Some(&record) = eligible_records.get(id.as_ref()) else {
                        continue;
                    };
                    for &(seg_id, tf) in postings {
                        let speaker = record.speakers.get(&seg_id).map(Arc::as_ref);
                        if filter.matches_speaker(speaker) {
                            if let Some(&len) = record.lengths.get(&seg_id) {
                                matched_entries.push((id.as_ref(), seg_id, tf, len));
                            }
                        }
                    }
                }
            }
            if matched_entries.is_empty() {
                continue;
            }
            let idf = (1.0 + n / matched_entries.len() as f64).ln();
            for (id, seg_id, tf, len) in matched_entries {
                *scores.entry((id, seg_id)).or_default() += term_score(mode, idf, tf, len, avgdl);
            }
        }

        for (id, title_score) in title_scores {
            if title_score <= 0.0 {
                continue;
            }
            let Some(&first) = first_eligible_seg.get(id) else {
                continue;
            };
            let mut best = (first, 0.0);
            for (&(hit_record, segment), &score) in scores.range((id, first)..) {
                if hit_record != id {
                    break;
                }
                if score > best.1 {
                    best = (segment, score);
                }
            }
            *scores.entry((id, best.0)).or_default() += title_score;
        }

        let mut hits: Vec<_> = scores.into_iter().filter(|(_, score)| *score > 0.0).collect();
        let order = |(a_key, a_score): &((&str, SegmentId), f64),
                     (b_key, b_score): &((&str, SegmentId), f64)| {
            b_score
                .partial_cmp(a_score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| a_key.cmp(b_key))
        };
        if hits.len() > limit {
            hits.select_nth_unstable_by(limit, order);
            hits.truncate(limit);
        }
        hits.sort_unstable_by(order);
        hits.into_iter()
            .map(|((id, segment_id), score)| WorkspaceSearchHit {
                record_id: id.to_owned(),
                segment_id,
                score,
            })
            .collect()
    }

    /// Verifies the ordered nonempty records, segment lengths and presence of indexable
    /// terms against the source corpus. Segment inputs are ID, speaker label and text.
    #[must_use]
    pub fn matches_corpus<'a, S>(&self, records: impl Iterator<Item = (&'a str, S)>) -> bool
    where
        S: Iterator<Item = (SegmentId, &'a str, &'a str)>,
    {
        let mut indexed = self.records.iter();
        for (record_id, segments) in records {
            let Some((id, record)) = indexed.next() else {
                return false;
            };
            if id.as_ref() != record_id {
                return false;
            }

            let covered: BTreeSet<_> = record
                .terms
                .iter()
                .flat_map(|term| self.postings[term].records[id].iter().map(|(id, _)| *id))
                .collect();
            let actual = record
                .lengths
                .iter()
                .map(|(&id, &len)| (id, len, covered.contains(&id)));
            let expected = segments.map(|(id, speaker, text)| {
                let (text_len, text_terms) = segment_shape(text);
                let (speaker_len, speaker_terms) = segment_shape(speaker);
                let len = with_prefix_length(text_len, speaker_len);
                (id, len, text_terms || speaker_terms)
            });
            if !actual.eq(expected) {
                return false;
            }
        }
        indexed.next().is_none()
    }

    /// Encodes a deterministic snapshot of segment postings. Titles are restored separately. Returns `None` if it exceeds
    /// the decoder's size limits or storage for the encoded snapshot cannot be reserved.
    #[must_use]
    pub fn try_to_bytes(&self, content_digest: &[u8; 32]) -> Option<Vec<u8>> {
        self.encode_cache(content_digest, CACHE_LIMITS)
    }

    fn cache_size(&self, limits: CacheLimits) -> Option<usize> {
        if self.records.len() > limits.records || self.doc_count > limits.segments {
            return None;
        }
        let mut size = CACHE_HEADER_BYTES + 4 + CACHE_CHECKSUM_BYTES;
        for (id, record) in &self.records {
            size = size.checked_add(12 + id.len() + 8 * record.lengths.len())?;
            if size > limits.bytes {
                return None;
            }
            for term in &record.terms {
                let term_bytes = match term {
                    Term::Cjk(_) => 5,
                    Term::Latin(word) => 5 + word.len(),
                };
                let posting_count = self.postings[term].records[id].len();
                size = size.checked_add(term_bytes + 4 + 6 * posting_count)?;
                if size > limits.bytes {
                    return None;
                }
            }
        }
        (size <= limits.bytes).then_some(size)
    }

    fn encode_cache(&self, content_digest: &[u8; 32], limits: CacheLimits) -> Option<Vec<u8>> {
        let size = self.cache_size(limits)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).ok()?;
        bytes.extend_from_slice(CACHE_MAGIC);
        put_u32(&mut bytes, CACHE_VERSION);
        bytes.extend_from_slice(content_digest);
        put_u32(&mut bytes, self.records.len() as u32);
        for (id, record) in &self.records {
            put_string(&mut bytes, id);
            put_u32(&mut bytes, record.lengths.len() as u32);
            for (segment, length) in &record.lengths {
                put_u32(&mut bytes, segment.ordinal());
                put_u32(&mut bytes, *length);
            }
            put_u32(&mut bytes, record.terms.len() as u32);
            for term in &record.terms {
                match term {
                    Term::Cjk(key) => {
                        bytes.push(0);
                        put_u32(&mut bytes, *key);
                    }
                    Term::Latin(word) => {
                        bytes.push(1);
                        put_string(&mut bytes, word);
                    }
                }
                let postings = &self.postings[term].records[id];
                put_u32(&mut bytes, postings.len() as u32);
                for (segment, tf) in postings {
                    put_u32(&mut bytes, segment.ordinal());
                    bytes.extend_from_slice(&tf.to_le_bytes());
                }
            }
        }
        let checksum = sha256(&bytes);
        bytes.extend_from_slice(&checksum);
        debug_assert_eq!(size, bytes.len());
        Some(bytes)
    }

    /// Decodes a cache with the expected format and corpus digest.
    ///
    /// Returns an error for malformed, oversized, truncated or mismatched caches.
    pub fn from_bytes(bytes: &[u8], expected_digest: &[u8; 32]) -> Result<Self, String> {
        Self::decode_cache(bytes, expected_digest, CACHE_LIMITS)
    }

    fn decode_cache(
        bytes: &[u8],
        expected_digest: &[u8; 32],
        limits: CacheLimits,
    ) -> Result<Self, String> {
        if bytes.len() > limits.bytes
            || !bytes.starts_with(CACHE_MAGIC)
            || bytes.get(CACHE_MAGIC.len()..CACHE_MAGIC.len() + 4)
                != Some(&CACHE_VERSION.to_le_bytes())
            || bytes.get(CACHE_HEADER_BYTES - 32..CACHE_HEADER_BYTES) != Some(expected_digest)
        {
            return Err("search index cache header mismatch".into());
        }
        let Some((data, checksum)) = bytes.split_last_chunk::<CACHE_CHECKSUM_BYTES>() else {
            return Err("truncated search index cache".into());
        };
        if sha256(data) != *checksum {
            return Err("search index cache checksum mismatch".into());
        }
        data.get(CACHE_HEADER_BYTES..)
            .and_then(|data| decode_records(data, limits))
            .ok_or_else(|| "invalid search index cache payload".into())
    }
}

fn with_prefix_length(text: u32, prefix: u32) -> u32 {
    text.saturating_add(prefix)
        .saturating_add(u32::from(prefix != 0))
}

fn segment_shape(text: &str) -> (u32, bool) {
    let mut cjk = false;
    let length = for_each_cjk_term(text, true, |_| cjk = true);
    (length, cjk || latin_tokens(text).next().is_some())
}

fn put_u32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn put_string(bytes: &mut Vec<u8>, value: &str) {
    put_u32(bytes, value.len() as u32);
    bytes.extend_from_slice(value.as_bytes());
}

struct CacheReader<'a>(&'a [u8]);

impl<'a> CacheReader<'a> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (value, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*value)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take()?))
    }

    fn count(&mut self, min_entry_size: usize) -> Option<usize> {
        let value = self.u32()? as usize;
        (value <= self.0.len() / min_entry_size).then_some(value)
    }

    fn string(&mut self) -> Option<&'a str> {
        let size = self.u32()? as usize;
        let (value, rest) = self.0.split_at_checked(size)?;
        self.0 = rest;
        std::str::from_utf8(value).ok()
    }

    fn term(&mut self) -> Option<Term> {
        match self.take::<1>()?[0] {
            0 => {
                let key = self.u32()?;
                let left = char::from_u32(key >> 16)?;
                let right = char::from_u32(key & 0xffff)?;
                let ascii = |ch: char| ch.is_ascii_lowercase() || ch.is_ascii_digit();
                let valid = if is_cjk_ideograph(left) {
                    right == '\0' || ascii(right) || is_cjk_ideograph(right)
                } else {
                    ascii(left) && is_cjk_ideograph(right)
                };
                (valid && !is_stop_pair_key(key)).then_some(Term::Cjk(key))
            }
            1 => {
                let word = self.string()?;
                (word.len() >= 2
                    && word
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
                .then(|| Term::Latin(word.into()))
            }
            _ => None,
        }
    }

    fn segments(&mut self, remaining: usize) -> Option<BTreeMap<SegmentId, u32>> {
        let count = self.count(8)?;
        if count == 0 || count > remaining {
            return None;
        }
        let mut lengths = BTreeMap::new();
        for _ in 0..count {
            let id = SegmentId::new(self.u32()?)?;
            if lengths
                .last_key_value()
                .is_some_and(|(last, _)| *last >= id)
            {
                return None;
            }
            lengths.insert(id, self.u32()?);
        }
        Some(lengths)
    }

    fn postings(&mut self, lengths: &BTreeMap<SegmentId, u32>) -> Option<SegmentPostings> {
        let count = self.count(6)?;
        if count == 0 || count > lengths.len() {
            return None;
        }
        let mut postings = Vec::new();
        for _ in 0..count {
            let id = SegmentId::new(self.u32()?)?;
            let tf = u16::from_le_bytes(self.take()?);
            if postings.last().is_some_and(|(last, _)| *last >= id)
                || tf == 0
                || u32::from(tf) > *lengths.get(&id)?
            {
                return None;
            }
            postings.push((id, tf));
        }
        Some(postings)
    }
}

fn decode_records(bytes: &[u8], limits: CacheLimits) -> Option<WorkspaceSearchIndex> {
    let mut reader = CacheReader(bytes);
    let mut index = WorkspaceSearchIndex::default();
    let count = reader.count(20)?;
    if count > limits.records {
        return None;
    }
    let mut last_id = None;
    for _ in 0..count {
        let id = reader.string()?;
        if last_id.is_some_and(|last| last >= id) {
            return None;
        }
        last_id = Some(id);
        let lengths = reader.segments(limits.segments - index.doc_count)?;
        let mut postings = BTreeMap::new();
        for _ in 0..reader.count(15)? {
            let term = reader.term()?;
            if postings
                .last_key_value()
                .is_some_and(|(last, _)| *last >= term)
            {
                return None;
            }
            postings.insert(term, reader.postings(&lengths)?);
        }
        index.insert_record(id.into(), lengths, postings);
    }
    reader.0.is_empty().then_some(index)
}

#[cfg(test)]
mod cache_limit_tests {
    use super::*;

    #[test]
    fn identical_encode_and_decode_budgets_accept_boundaries_and_reject_one_over() {
        let mut index = WorkspaceSearchIndex::default();
        let first = SegmentId::new(1).unwrap();
        let second = SegmentId::new(2).unwrap();
        index.upsert_record("a", &[(first, "会议 alpha"), (second, "ALPHA")]);
        index.upsert_record("b", &[(first, "beta")]);
        let digest = [3; 32];
        let serialized = index.try_to_bytes(&digest).unwrap();
        let limits = CacheLimits {
            records: 2,
            segments: 3,
            bytes: serialized.len(),
        };
        assert_eq!(index.encode_cache(&digest, limits).unwrap(), serialized);
        assert!(WorkspaceSearchIndex::decode_cache(&serialized, &digest, limits).is_ok());

        for smaller in [
            CacheLimits {
                records: limits.records - 1,
                ..limits
            },
            CacheLimits {
                segments: limits.segments - 1,
                ..limits
            },
            CacheLimits {
                bytes: limits.bytes - 1,
                ..limits
            },
        ] {
            assert!(index.encode_cache(&digest, smaller).is_none());
            assert!(WorkspaceSearchIndex::decode_cache(&serialized, &digest, smaller).is_err());
        }
    }

    #[test]
    fn tokenize_for_index_and_query_match_cjk_latin_and_fts5_safety_invariants() {
        let indexed = tokenize_for_index("A股 OrionQueries 我们的北京计划 running");
        let tokens: Vec<&str> = indexed.split(' ').collect();
        assert!(tokens.contains(&"a股"));
        assert!(tokens.contains(&"股"));
        assert!(tokens.contains(&"北"));
        assert!(tokens.contains(&"京"));
        assert!(tokens.contains(&"北京"));
        assert!(tokens.contains(&"计划"));
        assert!(!tokens.contains(&"我们"));
        assert!(tokens.contains(&"orionqueries"));
        assert!(tokens.contains(&"orion"));
        assert!(tokens.contains(&"queries"));
        assert!(tokens.contains(&"query"));
        assert!(tokens.contains(&"running"));
        assert!(tokens.contains(&"runn"));

        assert_eq!(tokenize_for_query("税"), vec!["税"]);
        assert!(tokenize_for_query("我们").is_empty());
        assert_eq!(tokenize_for_query("北京计划"), vec!["北京", "京计", "计划"]);
        assert_eq!(
            tokenize_for_query("A股 OrionQueries"),
            vec!["a股", "orionqueries", "orionquery", "orion", "queries", "query"]
        );

        let hostile = tokenize_for_query("AND OR NOT \"quoted\" (foo*) ^bar:baz -1 +2 ！？@#");
        assert!(hostile
            .iter()
            .all(|t| !t.is_empty() && t.chars().all(is_valid_token_char)));
        assert!(tokenize_for_index("AND OR \"***\" () ！？\u{0000}\n\t")
            .split_whitespace()
            .all(|t| t.chars().all(is_valid_token_char)));

        let many = (0..100)
            .map(|i| format!("token{i:03}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(tokenize_for_query(&many).len(), MAX_QUERY_TERMS);
    }

    #[test]
    fn tokenize_for_query_reserves_latin_budget_when_cjk_exceeds_limit() {
        let han: String = ('\u{4E00}'..='\u{9FFF}').take(80).collect();
        let query = format!("{han} Orion");
        let terms = tokenize_for_query(&query);
        assert_eq!(terms.len(), MAX_QUERY_TERMS);
        assert!(
            terms.iter().any(|term| term == "orion"),
            "verbose CJK query must not starve Latin token: {terms:?}"
        );

        let latin_20 = (0..20)
            .map(|i| format!("alpha{i:02}"))
            .collect::<Vec<_>>()
            .join(" ");
        let mixed = tokenize_for_query(&format!("{han} {latin_20}"));
        assert_eq!(mixed.len(), MAX_QUERY_TERMS);
        let latin_count = mixed
            .iter()
            .filter(|term| term.chars().all(|c| c.is_ascii_alphanumeric()))
            .count();
        assert_eq!(latin_count, 16);
        assert_eq!(mixed.len() - latin_count, 48);

        let latin_80 = (0..80)
            .map(|i| format!("beta{i:02}"))
            .collect::<Vec<_>>()
            .join(" ");
        let short_cjk_long_latin = tokenize_for_query(&format!("北京计划上海 {latin_80}"));
        assert_eq!(short_cjk_long_latin.len(), MAX_QUERY_TERMS);
        assert!(short_cjk_long_latin.iter().any(|term| term == "北京"));
        assert!(short_cjk_long_latin.iter().any(|term| term == "beta50"));
    }
}
