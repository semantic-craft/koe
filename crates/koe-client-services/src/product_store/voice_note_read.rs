//! Read-only view of one explicit capture. Its numbering is local to this view.

use koe_engine::domain::{
    MeetingMinutes, RecordingAggregate, SegmentId, UtteranceSegment, UtteranceSpine,
};
use koe_engine::minutes::{
    encode_meeting_minutes_json, parse_persisted_meeting_minutes_json, validate_minutes_citations,
};
use koe_engine::product::{ItemKind, ProductError, ProductWorkspace, RecordMode, SourceRef};
use serde_json::{json, Value};

use super::sqlite::voice_edition::{EditionClaim, Publication, VoiceNoteSummary};
use super::sqlite::voice_history::{parse_history, parse_trashed_with, VoiceNoteRevision};
use super::{ProductStore, RecordHeader, StoreError, VoiceNoteMember, VoiceNoteMembers};

/// Original identity and revisions for a sentence in a whole-note reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceNoteSource {
    /// Actual product record and its own segment number.
    pub source: SourceRef,
    /// Content revision of the original record.
    pub content_revision: u64,
    /// Segment revision before renumbering and moving to the note clock.
    pub revision: u32,
}

/// Transient reading with consecutive S1..Sn IDs. Never persist the projection as a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceNoteRead {
    /// Readable entry ID and note-relative transcript. Use `source` for persisted revisions.
    pub aggregate: RecordingAggregate,
    /// Original note ID, visible slices, gaps and individual marks (including repeats).
    pub members: VoiceNoteMembers,
    sources: Vec<VoiceNoteSource>,
}

impl VoiceNoteRead {
    /// Resolves a view ID to the underlying sentence, even when several files have an S1.
    #[must_use]
    pub fn source(&self, id: SegmentId) -> Option<&VoiceNoteSource> {
        self.sources.get(id.zero_based_index())
    }

    /// Finds a sentence in this reading using both components of its original identity.
    #[must_use]
    pub fn segment_id(&self, source: &SourceRef) -> Option<SegmentId> {
        SegmentId::from_zero_based(self.sources.iter().position(|s| &s.source == source)?)
    }

    /// Resolves an explicit note time to a file and seek offset. Gaps have no file.
    #[must_use]
    pub fn file_position(&self, ms: u64) -> Option<(&str, u64)> {
        let member = self.members.member_at_ms(ms)?;
        Some((
            &member.record_id,
            member.file_offset_ms.checked_add(ms - member.start_ms)?,
        ))
    }

    /// Maps an actual file offset back to the note, respecting half-open cut boundaries.
    #[must_use]
    pub fn note_position(&self, record_id: &str, file_ms: u64) -> Option<u64> {
        let member = self
            .members
            .members
            .iter()
            .find(|m| m.record_id == record_id)?;
        let ms = member
            .start_ms
            .checked_add(file_ms.checked_sub(member.file_offset_ms)?)?;
        (self.members.member_at_ms(ms)? == member).then_some(ms)
    }
}

fn stale() -> StoreError {
    StoreError::Domain(ProductError::StaleRequest)
}

fn malformed() -> StoreError {
    StoreError::InvalidData("invalid voice note publication".into())
}

fn decode_edition(raw: &str) -> Result<Value, StoreError> {
    let value: Value = serde_json::from_str(raw).map_err(|_| malformed())?;
    if value["version"] != 1 {
        return Err(malformed());
    }
    Ok(value)
}

// Position i is S(i+1) in the existing minutes codec. Keep one reversible
// anchor per sentence, including those shared by several claims.
fn sources(read: &VoiceNoteRead) -> Result<Vec<Value>, StoreError> {
    read.aggregate
        .spine
        .iter()
        .enumerate()
        .map(|(index, segment)| {
            let origin = read.source(segment.id).ok_or_else(malformed)?;
            if segment.id.zero_based_index() != index {
                return Err(malformed());
            }
            Ok(json!({
                "record_id": origin.source.record_id,
                "segment_id": origin.source.segment_id.ordinal(),
                "content_revision": origin.content_revision,
                "revision": origin.revision,
                "start_char": 0,
                "end_char": segment.text.chars().count(),
            }))
        })
        .collect()
}

impl ProductStore {
    fn visible_voice_header(&self, id: &str) -> Option<&RecordHeader> {
        self.record_header(id).filter(|h| !h.is_trashed())
    }

    fn note_id_for_visible(&self, id: &str) -> Result<Option<String>, StoreError> {
        if self.uncertain {
            return Err(StoreError::Unavailable);
        }
        Ok(self
            .voice_note_for_record(id)
            .filter(|_| self.voice_note_entry_id(id).is_some())
            .map(|note| note.note_id.clone()))
    }

    /// Header-only lookup for paging. Prefer the original entry even after earlier slices arrive.
    /// Standalone, unknown and trashed records have no readable note entry.
    #[must_use]
    pub fn voice_note_entry_id(&self, id: &str) -> Option<&str> {
        let note = self.voice_note_for_record(id)?;
        self.visible_voice_header(id)?;
        let visible = |m: &VoiceNoteMember| self.visible_voice_header(&m.record_id);
        note.members
            .iter()
            .find(|m| m.record_id == note.note_id)
            .and_then(visible)
            .or_else(|| note.members.iter().find_map(visible))
            .map(RecordHeader::id)
    }

    /// Reads only the current note's visible records. A missing association leaves the
    /// caller's existing single-record path intact.
    pub fn voice_note_read(&self, id: &str) -> Result<Option<VoiceNoteRead>, StoreError> {
        let Some(entry) = self.voice_note_entry_id(id) else {
            return Ok(None);
        };
        let mut members = self.voice_note_for_record(id).ok_or_else(invalid)?.clone();
        let whole_record = matches!(members.members.as_slice(), [m] if m.start_ms == 0 && m.end_ms == members.source_duration_ms);
        members
            .members
            .retain(|m| self.visible_voice_header(&m.record_id).is_some());
        let first = members.members.first().ok_or_else(invalid)?;
        let header = self.record_header(&first.record_id).ok_or_else(invalid)?;
        let mut created = header.created_at_epoch_sec();
        if header.mode() == RecordMode::AllDay {
            // Offline Bean stores each slice's own creation time.
            created = created
                .checked_sub(first.start_ms / 1000)
                .ok_or_else(invalid)?;
        }
        let mut aggregate =
            RecordingAggregate::new(entry, header.file_id(), created, members.source_duration_ms);
        let mut sources = Vec::new();
        for member in &members.members {
            let record = self.try_record(&member.record_id)?.ok_or_else(invalid)?;
            if whole_record {
                // A single original can keep its own spine, translations and minutes unchanged.
                aggregate.clone_from(&record.aggregate);
            }
            for segment in &record.aggregate.spine {
                if !whole_record {
                    append_sentence(&mut aggregate.spine, member, segment)?;
                }
                sources.push(VoiceNoteSource {
                    source: SourceRef {
                        record_id: member.record_id.clone(),
                        segment_id: segment.id,
                    },
                    content_revision: record.content_revision,
                    revision: segment.revision,
                });
            }
        }
        aggregate.bookmarks.extend_from_slice(&members.marks_ms);
        aggregate.bookmarks.sort_unstable();
        aggregate.bookmarks.dedup();
        Ok(Some(VoiceNoteRead {
            aggregate,
            members,
            sources,
        }))
    }

    /// Version covering membership, marks, retention and every member's content.
    pub fn voice_note_input_version(&self, id: &str) -> Result<Option<u64>, StoreError> {
        let Some(note_id) = self.note_id_for_visible(id)? else {
            return Ok(None);
        };
        self.backend.read_voice_note_input_version(&note_id).map(Some)
    }

    /// Reads the runtime's checkpoint only for a visible explicit member.
    pub fn voice_note_progress(&self, id: &str) -> Result<Option<Value>, StoreError> {
        let Some(note_id) = self.note_id_for_visible(id)? else {
            return Ok(None);
        };
        let Some(raw) = self.backend.read_voice_note_progress_json(&note_id)? else {
            return Ok(None);
        };
        decode_edition(&raw)?
            .get_mut("progress")
            .map(Value::take)
            .ok_or_else(malformed)
            .map(Some)
    }

    /// Returns a preview without hydrating any member records.
    pub fn voice_note_summary(&self, id: &str) -> Result<Option<VoiceNoteSummary>, StoreError> {
        let Some(note_id) = self.note_id_for_visible(id)? else {
            return Ok(None);
        };
        self.backend.read_voice_note_summary(&note_id)
    }

    /// Revalidates all stored source identities and ranges against the current reading.
    pub fn voice_note_edition(&self, id: &str) -> Result<Option<MeetingMinutes>, StoreError> {
        let Some(raw) = self.voice_edition_json(id)? else {
            return Ok(None);
        };
        let read = self.voice_note_read(id)?.ok_or_else(malformed)?;
        Self::validate_voice_edition(&raw, &read).map(Some)
    }

    /// Reads the transcript and its current publication against the same source mapping.
    pub fn voice_note_read_with_edition(
        &self,
        id: &str,
    ) -> Result<Option<(VoiceNoteRead, Option<MeetingMinutes>)>, StoreError> {
        let Some(read) = self.voice_note_read(id)? else {
            return Ok(None);
        };
        let minutes = self
            .voice_edition_json(id)?
            .map(|raw| Self::validate_voice_edition(&raw, &read))
            .transpose()?;
        Ok(Some((read, minutes)))
    }

    fn voice_edition_json(&self, id: &str) -> Result<Option<String>, StoreError> {
        let Some(note_id) = self.note_id_for_visible(id)? else {
            return Ok(None);
        };
        self.backend.read_voice_note_edition_json(&note_id)
    }

    fn validate_voice_edition(
        raw: &str,
        read: &VoiceNoteRead,
    ) -> Result<MeetingMinutes, StoreError> {
        let edition = decode_edition(raw)?;
        if edition["sources"].as_array() != Some(&sources(read)?) {
            return Err(malformed());
        }
        parse_persisted_meeting_minutes_json(
            &edition["minutes"].to_string(),
            &read.aggregate.spine,
            false,
        )
        .map_err(|_| malformed())
    }

    /// Atomically stores or clears a checkpoint with the members' request state.
    pub fn transact_voice_note_progress<T>(
        &mut self,
        id: &str,
        expected_version: u64,
        progress: Option<&Value>,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        self.commit_publication(
            id,
            expected_version,
            |_, note_id| {
                Ok(Publication::progress(
                    note_id,
                    expected_version,
                    progress.map(|p| json!({"version": 1, "progress": p}).to_string()),
                ))
            },
            change,
        )
    }

    /// Publishes the complete edition, clears the checkpoint and commits sourced items together.
    pub fn publish_voice_note<T>(
        &mut self,
        id: &str,
        expected_version: u64,
        minutes: &MeetingMinutes,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        self.commit_publication(
            id,
            expected_version,
            |store, note_id| {
                let read = store.voice_note_read(id)?.ok_or_else(stale)?;
                let spine = &read.aggregate.spine;
                if minutes.spine_revision != spine.revision() {
                    return Err(stale());
                }
                validate_minutes_citations(minutes, spine).map_err(|_| malformed())?;
                let raw = encode_meeting_minutes_json(minutes);
                let body: Value = serde_json::from_str(&raw).map_err(|_| malformed())?;
                let actions = minutes.actions.iter().map(|p| (ItemKind::Task, p));
                let decisions = minutes.decisions.iter().map(|p| (ItemKind::Memory, p));
                let mut claims = Vec::new();
                for (kind, point) in actions.chain(decisions) {
                    let mut origins = Vec::new();
                    for id in &point.citations {
                        let source = &read.source(*id).ok_or_else(malformed)?.source;
                        if !origins.contains(source) {
                            origins.push(source.clone());
                        }
                    }
                    origins.sort();
                    claims.push(EditionClaim {
                        kind,
                        text: point.claim.trim().to_owned(),
                        sources: origins,
                        due: point.due.clone(),
                    });
                }
                Ok(Publication::edition(
                    note_id,
                    expected_version,
                    json!({"version":1, "minutes":body, "sources":sources(&read)?}),
                    claims,
                ))
            },
            change,
        )
    }

    fn commit_publication<T>(
        &mut self,
        id: &str,
        expected_version: u64,
        prepare: impl FnOnce(&Self, String) -> Result<Publication, StoreError>,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        if self.readonly {
            return Err(StoreError::Unavailable);
        }
        if self.voice_note_input_version(id)? != Some(expected_version) {
            return Err(stale());
        }
        let note = self.voice_note_for_record(id).ok_or_else(stale)?;
        let members: Vec<_> = note.members.iter().map(|m| m.record_id.clone()).collect();
        let note_id = note.note_id.clone();
        let publication = prepare(self, note_id)?;
        self.transact_records_inner(&members, None, Some(publication), change)
    }

    /// Other sources trashed with this entry in one committed transaction.
    pub fn voice_note_trashed_with(&self, entry: &str) -> Result<Vec<String>, StoreError> {
        let Some(note) = self.voice_note_for_record(entry) else {
            return Ok(Vec::new());
        };
        if note.members.len() < 2 {
            return Ok(Vec::new());
        }
        let raw = self.backend.read_voice_note_manual_json(&note.note_id)?;
        parse_trashed_with(raw.as_deref(), entry, note)
    }

    /// Reads the containing note's revision history on demand, without hydrating records.
    pub fn voice_note_history(
        &self,
        record_id: &str,
    ) -> Result<Vec<VoiceNoteRevision>, StoreError> {
        let Some(note) = self.voice_note_for_record(record_id) else {
            return Ok(Vec::new());
        };
        let raw = self.backend.read_voice_note_manual_json(&note.note_id)?;
        parse_history(raw.as_deref())
    }
}

fn invalid() -> StoreError {
    StoreError::InvalidData("无法还原录音笔记原文".into())
}

fn append_sentence(
    spine: &mut UtteranceSpine,
    member: &VoiceNoteMember,
    segment: &UtteranceSegment,
) -> Result<(), StoreError> {
    // Transcript times are slice-relative. The file offset is used only for audio seeks.
    let duration = member.end_ms - member.start_ms;
    let (start, end) = if segment.start_ms < segment.end_ms && segment.start_ms < duration {
        (
            member.start_ms + segment.start_ms,
            member.start_ms + segment.end_ms.min(duration),
        )
    } else {
        // Unknown timing must never become a seekable timestamp at the cut.
        (0, 0)
    };
    let id = spine
        .append_segment(
            &segment.text,
            start,
            end,
            &segment.source_language,
            &segment.provider,
        )
        .ok_or_else(invalid)?;
    if let Some(speaker) = &segment.speaker {
        spine.set_speaker(id, Some(speaker.clone()));
    }
    if let Some(original) = &segment.original_text {
        spine.restore_original_text(id, original.clone());
    }
    if let (Some(text), Some(lang)) = (&segment.translation, &segment.target_language) {
        spine.set_translation(id, text, lang);
    }
    Ok(())
}
