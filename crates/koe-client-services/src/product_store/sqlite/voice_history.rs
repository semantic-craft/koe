//! Manual history stays off the workspace open and projection paths.
use super::super::ProductStore;
use super::{
    invalid, map_write_error, Connection, RecordChange, StoreError, UtteranceSegment,
    VoiceNoteMembers,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One changed utterance, addressed by the containing revision's recording ID.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct VoiceNoteQuote {
    /// Local S1..Sn ordinal at this revision.
    pub segment_id: u32,
    /// Recording-local start, possibly zero for untimed text.
    pub start_ms: u64,
    /// Exclusive end, equal to the start for untimed text.
    pub end_ms: u64,
    /// Text as it appeared at this revision.
    pub text: String,
    /// Original ASR if the engine retained a different baseline.
    pub original_text: Option<String>,
    /// Speaker label as recorded, without inferring a person's identity.
    pub speaker: Option<String>,
    /// Source of the transcription, not an assertion of speaker identity.
    pub provider: String,
}

impl From<&UtteranceSegment> for VoiceNoteQuote {
    fn from(s: &UtteranceSegment) -> Self {
        Self {
            segment_id: s.id.ordinal(),
            start_ms: s.start_ms,
            end_ms: s.end_ms,
            text: s.text.clone(),
            original_text: s.original_text.clone(),
            speaker: s.speaker.clone(),
            provider: s.provider.clone(),
        }
    }
}

/// A committed correction, never a live ASR append or a generated summary.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct VoiceNoteRevision {
    /// Source recording for both sets of local utterances.
    pub record_id: String,
    /// Recording content revision before the edit.
    pub before_revision: u64,
    /// Recording content revision after the edit.
    pub after_revision: u64,
    /// Changed or replaced utterances, in recording order.
    pub before: Vec<VoiceNoteQuote>,
    /// Their replacements, in recording order.
    pub after: Vec<VoiceNoteQuote>,
    /// Old ordinal to replacement ordinals. An empty list means no surviving anchor.
    pub replacements: BTreeMap<u32, Vec<u32>>,
}

fn changed(a: &UtteranceSegment, b: &UtteranceSegment) -> bool {
    a.start_ms != b.start_ms || a.end_ms != b.end_ms || a.text != b.text || a.speaker != b.speaker
}

pub(in crate::product_store) fn has_correction(change: &RecordChange<'_>) -> bool {
    let Some((old, (new, _))) = change.old.zip(change.new) else {
        return false;
    };
    old.content_revision != new.content_revision
        && old
            .aggregate
            .spine
            .iter()
            .any(|a| new.aggregate.spine.get(a.id).is_none_or(|b| changed(a, b)))
}

fn revision(change: &RecordChange<'_>) -> Option<VoiceNoteRevision> {
    let (old, (new, _)) = change.old.zip(change.new)?;
    if !has_correction(change) {
        return None;
    }
    let (a, b) = (&old.aggregate.spine, &new.aggregate.spine);
    let before: Vec<VoiceNoteQuote> = a
        .iter()
        .filter(|s| b.get(s.id).is_none_or(|t| changed(s, t)))
        .map(Into::into)
        .collect();
    let after: Vec<VoiceNoteQuote> = b
        .iter()
        .filter(|s| a.get(s.id).is_none_or(|t| changed(s, t)))
        .map(Into::into)
        .collect();
    let replacements = map_sources(&before, &after);
    Some(VoiceNoteRevision {
        record_id: change.id.into(),
        before_revision: old.content_revision,
        after_revision: new.content_revision,
        before,
        after,
        replacements,
    })
}

#[derive(Deserialize, Serialize)]
struct Manual {
    version: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    history: Vec<VoiceNoteRevision>,
    #[serde(flatten)]
    other: BTreeMap<String, serde_json::Value>,
}

fn read(db: &Connection, id: &str) -> Result<Manual, StoreError> {
    let raw: Option<String> = db
        .query_row(
            "SELECT manual_json FROM voice_notes WHERE note_id=?1",
            [id],
            |r| r.get(0),
        )
        .map_err(map_write_error)?;
    let manual: Manual = serde_json::from_str(raw.as_deref().unwrap_or(r#"{"version":1}"#))
        .map_err(|_| invalid("invalid voice note manual data"))?;
    if manual.version != 1 {
        return Err(invalid("unknown voice note manual data format"));
    }
    Ok(manual)
}

pub(super) fn sync(
    db: &Connection,
    note: &VoiceNoteMembers,
    changes: &[RecordChange<'_>],
) -> Result<(), StoreError> {
    let edits: Vec<_> = changes
        .iter()
        .filter(|c| note.members.iter().any(|m| m.record_id == c.id))
        .filter_map(revision)
        .collect();
    if edits.is_empty() && changes.iter().all(|c| c.new.is_some()) {
        return Ok(());
    }
    let mut manual = read(db, &note.note_id)?;
    let len = manual.history.len();
    manual
        .history
        .retain(|r| note.members.iter().any(|m| m.record_id == r.record_id));
    if len == manual.history.len() && edits.is_empty() {
        return Ok(());
    }
    manual.history.extend(edits);
    let raw =
        serde_json::to_string(&manual).map_err(|_| invalid("invalid voice note manual data"))?;
    db.execute(
        "UPDATE voice_notes SET manual_json=?1 WHERE note_id=?2",
        [&raw, &note.note_id],
    )
    .map_err(map_write_error)?;
    Ok(())
}

impl ProductStore {
    /// Reads the containing note's revision history on demand, without hydrating records.
    pub fn voice_note_history(
        &self,
        record_id: &str,
    ) -> Result<Vec<VoiceNoteRevision>, StoreError> {
        let Some(note) = self.voice_note_for_record(record_id) else {
            return Ok(Vec::new());
        };
        Ok(read(&self.backend.conn, &note.note_id)?.history)
    }
}

fn map_sources(before: &[VoiceNoteQuote], after: &[VoiceNoteQuote]) -> BTreeMap<u32, Vec<u32>> {
    before
        .iter()
        .map(|s| {
            if let Ok(i) = after.binary_search_by_key(&s.segment_id, |t| t.segment_id) {
                let t = &after[i];
                if (s.start_ms, s.end_ms) == (t.start_ms, t.end_ms) {
                    return (s.segment_id, vec![t.segment_id]);
                }
            }
            let ids = after
                .iter()
                .filter(|t| {
                    if s.start_ms == s.end_ms || t.start_ms == t.end_ms {
                        s.segment_id == t.segment_id
                    } else {
                        s.start_ms < t.end_ms && t.start_ms < s.end_ms
                    }
                })
                .map(|t| t.segment_id)
                .collect();
            (s.segment_id, ids)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_merge_and_removal_keep_exact_source_anchors() {
        let quote = |segment_id, start_ms, end_ms| VoiceNoteQuote {
            segment_id,
            start_ms,
            end_ms,
            text: "原话".into(),
            speaker: None,
            provider: "asr".into(),
            original_text: None,
        };
        let one = [quote(1, 0, 1000)];
        let two = [quote(1, 0, 400), quote(2, 400, 1000)];
        assert_eq!(map_sources(&one, &two)[&1], [1, 2]);
        assert_eq!(
            map_sources(&two, &one),
            BTreeMap::from([(1, vec![1]), (2, vec![1])])
        );
        assert!(map_sources(&one, &[])[&1].is_empty());
    }
}
