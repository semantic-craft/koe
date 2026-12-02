use std::collections::{BTreeMap, BTreeSet};

use crate::domain::SegmentId;

/// Pointer into an original audio recording or text material without copying its payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePointer {
    /// Stable recording or document key (`"file:<id>"`, `"path:<path>"`, or `"doc:<id>"`).
    pub recording_key: String,
    /// Optional local file path hint for audio playback.
    pub path: Option<String>,
    /// Start offset in milliseconds within the recording (`0` for text documents).
    pub start_ms: u64,
    /// Optional end offset in milliseconds within the recording.
    pub end_ms: Option<u64>,
    /// Stable 1-based utterance segment identity within the originating recording or document.
    pub segment_id: SegmentId,
}

impl SourcePointer {
    /// Builds the canonical `"doc:<document_id>"` recording key for a text-only document.
    #[must_use]
    pub fn document_key(document_id: &str) -> String {
        format!("doc:{document_id}")
    }

    /// Returns the document identifier if `recording_key` begins with `"doc:"`.
    #[must_use]
    pub fn document_id(&self) -> Option<&str> {
        self.recording_key.strip_prefix("doc:")
    }
}

/// One numbered sentence (`S1..Sn`) handed to an LLM prompt together with its audio/text pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceLine {
    /// Citation label (`"S1"`, `"S2"`, ...).
    pub label: String,
    /// Title of the originating recording or document.
    pub title: String,
    /// Quoted or truncated sentence text.
    pub text: String,
    /// Pointer back to the originating recording offset or document line.
    pub source: SourcePointer,
    /// Optional UTC timestamp in Unix seconds when the sentence was spoken.
    pub at_epoch_sec: Option<u64>,
}

fn epoch_sec_to_ymd_hm(epoch_sec: u64) -> (u32, u32, u32, u32, u32) {
    let days = epoch_sec / 86_400;
    let rem = epoch_sec % 86_400;
    let hour = (rem / 3600) as u32;
    let minute = ((rem % 3600) / 60) as u32;
    let z = days as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (if m <= 2 { y + 1 } else { y }) as u32;
    (year, m, d, hour, minute)
}

/// Renders [`SourceLine`]s for an LLM prompt (`"[S1] M/D HH:MM Title：Text"`).
#[must_use]
pub fn render_source_lines(lines: &[SourceLine]) -> String {
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let time_prefix = match line.at_epoch_sec {
            Some(sec) => {
                let (_, month, day, hour, minute) = epoch_sec_to_ymd_hm(sec);
                format!("{month}/{day} {hour:02}:{minute:02} ")
            }
            None => String::new(),
        };
        out.push(format!(
            "[{}] {}{}：{}",
            line.label, time_prefix, line.title, line.text
        ));
    }
    out.join("\n")
}

fn split_labels(bracket: &str) -> impl Iterator<Item = &str> {
    bracket.split([',', '、', ';']).map(str::trim)
}

fn citation_groups(text: &str) -> impl Iterator<Item = (usize, usize, &str)> {
    let mut start = None;
    text.match_indices(['[', ']'])
        .filter_map(move |(idx, token)| {
            if token == "[" {
                start = Some(idx);
                return None;
            }
            let open = start.take()?;
            let group = &text[open + 1..idx];
            split_labels(group)
                .all(|label| {
                    label.strip_prefix('S').is_some_and(|digits| {
                        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
                    })
                })
                .then_some((open, idx + 1, group))
        })
}

fn canonical_label(label: &str) -> String {
    // Preserve invalid labels so the caller can reject the whole answer.
    SegmentId::parse_citation(label).map_or_else(|| label.to_owned(), |id| id.to_string())
}

/// Extracts unique canonical citation labels, including groups like `[S1, S2]`, in appearance order.
#[must_use]
pub fn cited_labels(text: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    citation_groups(text)
        .flat_map(|(_, _, group)| split_labels(group))
        .map(canonical_label)
        .filter(|label| seen.insert(label.clone()))
        .collect()
}

/// Rewrites individual and grouped citation labels in `text` from `from` source lines to the matching labels in `to`
/// (matched by `recording_key`, `start_ms`, and `segment_id`), stripping citations that have no match in `to`.
#[must_use]
pub fn relabel_citations(text: &str, from: &[SourceLine], to: &[SourceLine]) -> String {
    let key_of = |line: &SourceLine| -> (String, u64, SegmentId) {
        (
            line.source.recording_key.clone(),
            line.source.start_ms,
            line.source.segment_id,
        )
    };
    let mut target = BTreeMap::new();
    for line in to {
        target.insert(key_of(line), line.label.as_str());
    }
    let mut mapping = BTreeMap::new();
    for line in from {
        mapping.insert(
            canonical_label(&line.label),
            target.get(&key_of(line)).copied(),
        );
    }

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end, group) in citation_groups(text) {
        out.push_str(&text[cursor..start]);
        let mut labels = split_labels(group)
            .filter_map(|label| mapping.get(&canonical_label(label)).copied().flatten());
        if let Some(first) = labels.next() {
            out.push('[');
            out.push_str(first);
            for label in labels {
                out.push_str(", ");
                out.push_str(label);
            }
            out.push(']');
        }
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}
