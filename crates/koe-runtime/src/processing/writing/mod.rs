//! Keep the reviewed edition visible while the user compares a replacement.
//! Reuse the original publication transaction for both single and split notes.
mod changes;

use crate::{KoeRuntime, RecordHeader};
use koe_client_services::product_store::{ProductStore, VoiceNoteRead, VoiceNoteSummary};
use koe_engine::domain::{MeetingMinutes, SegmentId, UtteranceSpine};
use koe_engine::minutes::parse_persisted_meeting_minutes_json;
use koe_engine::product::{AnalysisStage, EditedNote, ProductRecord, RecordWriting, SourceRef};
use serde::Serialize;

const STALE: &str = "原文或整理稿已变化，请刷新后重试";

#[derive(Serialize)]
struct Paragraph {
    text: String,
    citations: Vec<String>,
}

impl Paragraph {
    fn new(text: &str, ids: &[SegmentId]) -> Self {
        Self {
            text: text.to_owned(),
            citations: ids.iter().map(ToString::to_string).collect(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WritingDto {
    record_id: String,
    input_version: u64,
    revision: u64,
    edited: bool,
    stale: bool,
    text: String,
    paragraphs: Vec<Paragraph>,
    review: Option<Review>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Review {
    draft_id: u64,
    old_title: String,
    new_title: String,
    old_text: String,
    new_text: String,
    paragraphs: Vec<Paragraph>,
    changes: Vec<changes::Change>,
}

fn prose(minutes: &MeetingMinutes) -> (String, Vec<Paragraph>) {
    let mut paragraphs: Vec<_> = minutes
        .organized
        .iter()
        .map(|p| Paragraph::new(&p.claim, &p.citations))
        .collect();
    // Earlier editions can still be edited. Preserve their real sources and do
    // not invent an S1 citation for an uncited overview.
    if paragraphs.is_empty() {
        for topic in &minutes.topics {
            if !topic.summary.is_empty() {
                paragraphs.push(Paragraph::new(&topic.summary, &topic.citations));
            } else if topic.points.is_empty() {
                paragraphs.push(Paragraph::new(&topic.title, &topic.citations));
            } else {
                paragraphs.extend(
                    topic
                        .points
                        .iter()
                        .map(|p| Paragraph::new(&p.claim, &p.citations)),
                );
            }
        }
    }
    let text = if paragraphs.is_empty() {
        minutes.overview.clone()
    } else {
        paragraphs
            .iter()
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    (text, paragraphs)
}

fn draft_minutes(
    writing: &RecordWriting,
    whole: bool,
    version: u64,
    spine: &UtteranceSpine,
) -> Option<MeetingMinutes> {
    let draft = writing
        .draft
        .as_ref()
        .filter(|d| d.whole == whole && d.input_version == version)?;
    parse_persisted_meeting_minutes_json(&draft.minutes_json, spine, true).ok()
}

pub(super) fn has_review(store: &ProductStore, header: &RecordHeader) -> bool {
    match header.draft_version() {
        Some((true, version)) => {
            store.voice_note_input_version(header.id()).ok().flatten() == Some(version)
        }
        Some((false, version)) => header.content_revision() == version,
        None => false,
    }
}

pub(super) fn global_sources(
    read: &VoiceNoteRead,
) -> Result<Vec<SourceRef>, koe_client_services::product_store::StoreError> {
    read.aggregate
        .spine
        .iter()
        .map(|line| {
            read.source(line.id).map(|s| s.source.clone()).ok_or({
                koe_client_services::product_store::StoreError::Domain(
                    koe_engine::product::ProductError::InvalidSource,
                )
            })
        })
        .collect()
}

impl KoeRuntime {
    pub(crate) fn is_partial_record(&self, record: &RecordHeader) -> bool {
        self.store.voice_note_for_record(record.id()).is_some_and(|note| {
            !matches!(note.members.as_slice(), [m] if m.start_ms == 0 && m.end_ms == note.source_duration_ms)
        })
    }

    // Keep this threshold aligned with the single-record path in processing.
    // A correction can also create a one-member ledger for a short note. Its local
    // minutes remain authoritative until a whole edition is published.
    pub(crate) fn requires_whole_note(&self, record: &RecordHeader) -> bool {
        self.is_partial_record(record)
            || self
                .store
                .voice_note_for_record(record.id())
                .is_some_and(|note| note.source_duration_ms > 600_000)
    }

    pub(crate) fn edition_preview(&self, record: &RecordHeader) -> Option<VoiceNoteSummary> {
        let entry = self.store.voice_note_entry_id(record.id())?;
        self.store.voice_note_summary(entry).ok().flatten()
    }

    pub(crate) fn uses_voice_note_edition(&self, record: &RecordHeader) -> bool {
        self.requires_whole_note(record) || self.edition_preview(record).is_some()
    }

    pub(crate) fn has_summary_review(&self, header: &RecordHeader) -> bool {
        has_review(&self.store, header)
    }

    pub(crate) fn writing_dto(
        &self,
        record: &ProductRecord,
        whole: bool,
        stale: bool,
    ) -> Option<WritingDto> {
        let aggregate = &record.aggregate;
        let id = &aggregate.recording_id;
        let entry = self.store.record(id)?;
        let writing = &entry.writing;
        let whole = whole
            || writing
                .draft
                .as_ref()
                .is_some_and(|d| d.whole && self.has_summary_review_for(id));
        let input_version = self.writing_version(&entry, whole).ok()?;
        let old = aggregate.minutes.as_ref();
        let (generated, paragraphs) = old.map(prose).unwrap_or_default();
        let review = writing.draft.as_ref().and_then(|draft| {
            let new = draft_minutes(writing, whole, input_version, &aggregate.spine)?;
            let (new_text, paragraphs) = prose(&new);
            Some(Review {
                draft_id: draft.id,
                old_title: old.map_or_else(|| entry.title.clone(), |m| m.title.clone()),
                new_title: new.title.clone(),
                old_text: generated.clone(),
                new_text,
                paragraphs,
                changes: changes::changes(old.filter(|_| !stale), &new),
            })
        });
        if writing.edited.is_none() && (old.is_none() || stale) && review.is_none() {
            return None;
        }
        let (text, paragraphs, stale) = match &writing.edited {
            Some(edit) => (
                edit.text.clone(),
                Vec::new(),
                edit.whole != whole || edit.input_version != input_version,
            ),
            None if stale => (generated, Vec::new(), true),
            None => (generated, paragraphs, false),
        };
        Some(WritingDto {
            record_id: id.to_owned(),
            input_version,
            revision: writing.revision,
            text,
            paragraphs,
            stale,
            edited: writing.edited.is_some(),
            review,
        })
    }

    fn has_summary_review_for(&self, id: &str) -> bool {
        self.store
            .record_header(id)
            .is_some_and(|header| self.has_summary_review(header))
    }

    fn writing_version(&self, entry: &ProductRecord, whole: bool) -> Result<u64, String> {
        if whole {
            self.store
                .voice_note_input_version(&entry.aggregate.recording_id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| STALE.to_owned())
        } else {
            Ok(entry.content_revision)
        }
    }

    pub(crate) fn edit_organized_text(
        &mut self,
        id: &str,
        input_version: u64,
        revision: u64,
        text: String,
    ) -> Result<(), String> {
        let record = self.store.record(id).filter(|r| r.is_live()).ok_or(STALE)?;
        let header = self.store.record_header(id).ok_or(STALE)?;
        let whole = self.uses_voice_note_edition(header)
            || (header.draft_version().is_some_and(|(whole, _)| whole)
                && self.has_summary_review(header));
        if self.writing_version(&record, whole)? != input_version
            || self
                .store
                .voice_note_entry_id(id)
                .is_some_and(|key| key != id)
            || (record.writing.edited.is_none()
                && record.aggregate.minutes.is_none()
                && self
                    .store
                    .voice_note_summary(id)
                    .map_err(|e| e.to_string())?
                    .is_none())
        {
            return Err(STALE.into());
        }
        self.commit_record(id, |w| {
            w.edit_organized_text(
                id,
                revision,
                EditedNote {
                    input_version,
                    whole,
                    text,
                },
            )
        })?;
        self.notice = Some("整理稿已保存".into());
        Ok(())
    }

    pub(crate) fn review_summary(
        &mut self,
        id: &str,
        input_version: u64,
        draft_id: u64,
        accept: bool,
        accepted: &[String],
    ) -> Result<(), String> {
        let record = self
            .store
            .record(id)
            .filter(|r| r.is_live() && !r.is_archived())
            .ok_or(STALE)?;
        let draft = record
            .writing
            .draft
            .as_ref()
            .filter(|d| d.id == draft_id && d.input_version == input_version)
            .ok_or(STALE)?;
        if self.writing_version(&record, draft.whole)? != input_version
            || (!accept && !accepted.is_empty())
        {
            return Err(STALE.into());
        }
        if !accept {
            self.commit_record(id, |w| {
                w.resolve_summary_draft(id, draft_id, input_version, None)
            })?;
            self.notice = Some("已保留原稿".into());
            return Ok(());
        }
        let previous = record
            .aggregate
            .minutes
            .as_ref()
            .filter(|_| !record.is_minutes_stale());
        if draft.whole {
            let (read, edition) = self
                .store
                .voice_note_read_with_edition(id)
                .map_err(|e| e.to_string())?
                .ok_or(STALE)?;
            let new = draft_minutes(&record.writing, true, input_version, &read.aggregate.spine)
                .ok_or(STALE)?;
            let previous = edition.as_ref().or(previous);
            let merged = changes::merge(previous, &new, accepted)?;
            let sources = global_sources(&read).map_err(|e| e.to_string())?;
            let updated = self
                .store
                .publish_voice_note(id, input_version, &merged, |w| {
                    w.resolve_summary_draft(id, draft_id, input_version, Some(&merged))?;
                    let key = w.begin_analysis(id, AnalysisStage::Summarizing)?;
                    w.complete_voice_note_after(&key, &read.aggregate, &sources, &merged, previous)
                });
            self.finish_store_commit(updated)?;
        } else {
            let new = draft_minutes(
                &record.writing,
                false,
                input_version,
                &record.aggregate.spine,
            )
            .ok_or(STALE)?;
            let merged = changes::merge(previous, &new, accepted)?;
            self.commit_record(id, |w| {
                w.resolve_summary_draft(id, draft_id, input_version, Some(&merged))?;
                let key = w.begin_analysis(id, AnalysisStage::Summarizing)?;
                w.complete_summary(&key, merged)
            })?;
        }
        self.notice = Some("已应用新稿和选中的事项变动".into());
        Ok(())
    }
}
