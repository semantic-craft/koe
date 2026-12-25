//! The small, eager part of a voice note. Generated text and manual data
//! stay in SQLite and are never decoded or replaced by membership writes.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

use koe_engine::domain::UtteranceSegment;
use koe_engine::product::{ProductRecord, RecordMode, RecordOrigin};
use serde::{Deserialize, Serialize};

use super::{RecordHeader, StoreError};

pub(super) struct RecordChange<'a> {
    pub(super) id: &'a str,
    pub(super) old: Option<&'a ProductRecord>,
    pub(super) new: Option<(&'a ProductRecord, u64)>,
}

fn segment_changed(a: &UtteranceSegment, b: &UtteranceSegment) -> bool {
    a.start_ms != b.start_ms || a.end_ms != b.end_ms || a.text != b.text || a.speaker != b.speaker
}

pub(super) fn has_correction(change: &RecordChange<'_>) -> bool {
    let Some((old, (new, _))) = change.old.zip(change.new) else {
        return false;
    };
    old.content_revision != new.content_revision
        && old
            .aggregate
            .spine
            .iter()
            .any(|a| new.aggregate.spine.get(a.id).is_none_or(|b| segment_changed(a, b)))
}

/// One slice, with both the source and the playable file time base.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceNoteMember {
    /// Existing product record and citation target.
    pub record_id: String,
    /// Inclusive start in the original recording.
    pub start_ms: u64,
    /// Exclusive end in the original recording.
    pub end_ms: u64,
    /// Position of the slice start in its audio file, zero for a trimmed file.
    pub file_offset_ms: u64,
}

/// Durable membership of a single capture, import or transfer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceNoteMembers {
    /// Format of this payload, independent of the workspace schema.
    pub version: u32,
    /// The first stable record ID, retained across recuts and backfills.
    pub note_id: String,
    /// Identity assigned before cutting, never inferred from title or date.
    pub batch_id: String,
    /// Full original duration, including any missing slices.
    pub source_duration_ms: u64,
    /// Disjoint intervals in source order.
    pub members: Vec<VoiceNoteMember>,
    /// Individual marks on the source clock, including repeats and gaps.
    pub marks_ms: Vec<u64>,
}

impl VoiceNoteMembers {
    /// One existing recording, including a legacy recording with no known duration.
    #[must_use]
    pub fn single(record: &ProductRecord) -> Self {
        let audio = &record.aggregate;
        Self::new(
            format!("single:{}", audio.recording_id),
            audio.duration_ms,
            vec![VoiceNoteMember {
                record_id: audio.recording_id.clone(),
                start_ms: 0,
                end_ms: audio.duration_ms,
                file_offset_ms: 0,
            }],
            Vec::new(),
        )
    }

    /// Builds a candidate. The store validates it against the resulting records.
    #[must_use]
    pub fn new(
        batch_id: String,
        source_duration_ms: u64,
        members: Vec<VoiceNoteMember>,
        marks_ms: Vec<u64>,
    ) -> Self {
        Self {
            version: 1,
            note_id: members
                .first()
                .map(|m| m.record_id.clone())
                .unwrap_or_default(),
            batch_id,
            source_duration_ms,
            members,
            marks_ms,
        }
    }

    /// Finds a mark's slice. Cuts belong to the later slice, the end to the last.
    #[must_use]
    pub fn member_at_ms(&self, ms: u64) -> Option<&VoiceNoteMember> {
        self.members.iter().find(|m| {
            m.start_ms < m.end_ms
                && m.start_ms <= ms
                && (ms < m.end_ms || (ms == self.source_duration_ms && ms == m.end_ms))
        })
    }

    /// Missing source intervals, including a missing head or tail.
    pub fn gaps(&self) -> impl Iterator<Item = Range<u64>> + '_ {
        std::iter::once(0)
            .chain(self.members.iter().map(|m| m.end_ms))
            .zip(
                self.members
                    .iter()
                    .map(|m| m.start_ms)
                    .chain(std::iter::once(self.source_duration_ms)),
            )
            .filter_map(|(start, end)| (start < end).then_some(start..end))
    }
}

#[derive(Debug, Default)]
pub(super) struct VoiceNotes {
    notes: HashMap<String, VoiceNoteMembers>,
    by_record: HashMap<String, String>,
    by_batch: HashMap<String, String>,
}

fn invalid() -> StoreError {
    StoreError::InvalidData("invalid or conflicting voice note membership".into())
}

fn source(
    header: &RecordHeader,
    start_ms: u64,
) -> Result<(RecordOrigin, u32, Option<u64>), StoreError> {
    // Offline Bean uses the all-day slicer, but only an explicit transfer
    // supplies the source offsets. Never infer membership from a daily run.
    let created = match (header.mode(), header.origin()) {
        (
            RecordMode::QuickNote,
            RecordOrigin::Microphone | RecordOrigin::Bean | RecordOrigin::ImportedAudio,
        ) => None,
        (RecordMode::AllDay, RecordOrigin::Bean)
            if header.is_all_day_grouped() && header.file_id() != 0 =>
        {
            Some(
                header
                    .created_at_epoch_sec()
                    .checked_sub(start_ms / 1000)
                    .ok_or_else(invalid)?,
            )
        }
        _ => return Err(invalid()),
    };
    Ok((header.origin(), header.file_id(), created))
}

impl VoiceNotes {
    pub(super) fn is_empty(&self) -> bool {
        self.notes.is_empty()
    }

    // Each physical hit beyond the first can displace one other result.
    pub(super) fn extra_members(&self) -> usize {
        self.by_record.len().saturating_sub(self.notes.len())
    }

    pub(super) fn group_key<'a>(&'a self, id: &'a str) -> (bool, &'a str) {
        self.by_record
            .get(id)
            .map_or((false, id), |note_id| (true, note_id.as_str()))
    }

    pub(super) fn for_record(&self, id: &str) -> Option<&VoiceNoteMembers> {
        self.notes.get(self.by_record.get(id)?)
    }

    pub(super) fn for_batch(&self, id: &str) -> Option<&VoiceNoteMembers> {
        self.notes.get(self.by_batch.get(id)?)
    }

    fn validate(
        &self,
        note: &VoiceNoteMembers,
        headers: &BTreeMap<String, RecordHeader>,
        changes: &HashMap<&str, Option<RecordHeader>>,
    ) -> Result<(), StoreError> {
        if note.version != 1
            || note.note_id.trim().is_empty()
            || note.batch_id.trim().is_empty()
            || note.members.is_empty()
            || note.marks_ms.iter().any(|t| *t > note.source_duration_ms)
            || self
                .notes
                .get(&note.note_id)
                .is_some_and(|n| n.batch_id != note.batch_id)
        {
            return Err(invalid());
        }
        let mut seen = HashSet::new();
        let mut end = 0;
        let mut identity = None;
        for m in &note.members {
            let id = m.record_id.as_str();
            let header = match changes.get(id) {
                Some(record) => record.as_ref(),
                None => headers.get(id),
            }
            .ok_or_else(invalid)?;
            let actual = source(header, m.start_ms)?;
            let untimed = note.source_duration_ms == 0
                && header.duration_ms() == 0
                && note.members.len() == 1
                && note.marks_ms.is_empty()
                && note.batch_id == format!("single:{id}")
                && m.start_ms == 0
                && m.file_offset_ms == 0;
            if *identity.get_or_insert(actual) != actual
                || !seen.insert(id)
                || m.start_ms < end
                || (m.start_ms >= m.end_ms && !untimed)
                || m.end_ms > note.source_duration_ms
                || m.file_offset_ms
                    .checked_add(m.end_ms - m.start_ms)
                    .is_none()
                || self
                    .by_record
                    .get(id)
                    .is_some_and(|other| *other != note.note_id)
            {
                return Err(invalid());
            }
            end = m.end_ms;
        }
        Ok(())
    }

    pub(super) fn restore(
        &mut self,
        id: &str,
        note: VoiceNoteMembers,
        headers: &BTreeMap<String, RecordHeader>,
    ) -> Result<(), StoreError> {
        if id != note.note_id || self.by_batch.contains_key(&note.batch_id) {
            return Err(invalid());
        }
        self.validate(&note, headers, &HashMap::new())?;
        self.apply(vec![note]);
        Ok(())
    }

    // Stage only affected notes. Publish the staged index after the durability barrier.
    pub(super) fn stage(
        &self,
        changes: &[RecordChange<'_>],
        incoming: Option<VoiceNoteMembers>,
        headers: &BTreeMap<String, RecordHeader>,
    ) -> Result<Vec<VoiceNoteMembers>, StoreError> {
        let mut staged = HashMap::new();
        if let Some(mut note) = incoming {
            if let Some(old) = self.for_batch(&note.batch_id) {
                note.note_id.clone_from(&old.note_id);
            } else if note.members.first().map(|m| &m.record_id) != Some(&note.note_id) {
                return Err(invalid());
            }
            let records = changes
                .iter()
                .map(|c| (c.id, c.new.map(|(r, v)| RecordHeader::from_record(r, v))))
                .collect();
            self.validate(&note, headers, &records)?;
            if self.notes.get(&note.note_id) != Some(&note) {
                staged.insert(note.note_id.clone(), note);
            }
        }
        let incoming = staged.keys().next().cloned();
        for change in changes {
            let Some(old) = self.for_record(change.id) else {
                let Some((record, _)) = change.new else {
                    continue;
                };
                if record.mode == RecordMode::QuickNote
                    && matches!(
                        record.origin,
                        RecordOrigin::Microphone | RecordOrigin::Bean | RecordOrigin::ImportedAudio
                    )
                    && !incoming.as_ref().is_some_and(|id| {
                        staged[id].members.iter().any(|m| m.record_id == change.id)
                    })
                    && has_correction(change)
                {
                    let single = VoiceNoteMembers::single(record);
                    if self.by_batch.contains_key(&single.batch_id)
                        || self.notes.contains_key(change.id)
                        || staged.contains_key(change.id)
                        || incoming
                            .as_ref()
                            .is_some_and(|id| staged[id].batch_id == single.batch_id)
                    {
                        return Err(invalid());
                    }
                    staged.insert(single.note_id.clone(), single);
                }
                continue;
            };
            // A mode change must never implicitly purge the last member's manual data.
            if change
                .old
                .zip(change.new)
                .is_some_and(|(r, (n, _))| r.mode != n.mode || r.origin != n.origin)
            {
                return Err(invalid());
            }
            // A manual highlight is a sentence selection on a slice. Only newly
            // selected sentences add marks, never replay the slice's capture bookmarks.
            if let Some((before, (after, _))) = change.old.zip(change.new) {
                for &id in after
                    .highlighted_segments
                    .difference(&before.highlighted_segments)
                {
                    let note = staged
                        .entry(old.note_id.clone())
                        .or_insert_with(|| old.clone());
                    let Some(member) = note.members.iter().find(|m| m.record_id == change.id)
                    else {
                        continue;
                    };
                    let segment = after.aggregate.spine.get(id).ok_or_else(invalid)?;
                    let duration = member.end_ms - member.start_ms;
                    if segment.start_ms < segment.end_ms && segment.start_ms < duration {
                        let ms = member.start_ms + segment.start_ms;
                        let index = note.marks_ms.partition_point(|&t| t <= ms);
                        note.marks_ms.insert(index, ms);
                    }
                }
            }
            let removed = change.new.is_none();
            if removed
                || change
                    .old
                    .zip(change.new)
                    .is_some_and(|(before, (after, _))| {
                        before.retention() != after.retention()
                            || before.content_revision != after.content_revision
                    })
            {
                let note = staged
                    .entry(old.note_id.clone())
                    .or_insert_with(|| old.clone());
                if removed {
                    note.members.retain(|m| m.record_id != change.id);
                }
            }
        }
        Ok(staged.into_values().collect())
    }

    pub(super) fn apply(&mut self, updates: Vec<VoiceNoteMembers>) {
        for note in updates {
            if let Some(old) = self.notes.remove(&note.note_id) {
                for m in old.members {
                    self.by_record.remove(&m.record_id);
                }
                self.by_batch.remove(&old.batch_id);
            }
            if !note.members.is_empty() {
                for m in &note.members {
                    self.by_record
                        .insert(m.record_id.clone(), note.note_id.clone());
                }
                self.by_batch
                    .insert(note.batch_id.clone(), note.note_id.clone());
                self.notes.insert(note.note_id.clone(), note);
            }
        }
    }
}
