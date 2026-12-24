//! Read-only view of one explicit capture. Its numbering is local to this view.

use koe_engine::domain::{RecordingAggregate, SegmentId, UtteranceSegment, UtteranceSpine};
use koe_engine::product::{RecordMode, SourceRef};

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

impl ProductStore {
    fn visible_voice_header(&self, id: &str) -> Option<&RecordHeader> {
        self.record_header(id).filter(|h| !h.is_trashed())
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
