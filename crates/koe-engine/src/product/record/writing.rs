//! User prose and model suggestions have separate owners. Neither edits the spine.
use super::*;
use crate::minutes::encode_meeting_minutes_json;

/// A manuscript typed by the user. Its text must not inherit AI citations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditedNote {
    /// Version of the original at the last save.
    pub input_version: u64,
    /// Whether versions come from the note ledger rather than a physical record.
    pub whole: bool,
    /// User-authored text, preserving paragraph breaks.
    pub text: String,
}

/// An unpublished and fully validated replacement for an existing edition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryDraft {
    /// Immutable attempt identity, independent of the host's current page.
    pub id: u64,
    /// Original version, checked again before publishing.
    pub input_version: u64,
    /// Whole-note drafts use global sentence numbers.
    pub whole: bool,
    /// Canonical minutes. Decode against the original spine, never a different slice.
    pub minutes_json: String,
}

/// Durable per-record writing data. The visible note entry owns a multi-part manuscript.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct RecordWriting {
    /// Optimistic concurrency guard for an open text editor.
    pub revision: u64,
    /// User's last saved manuscript, independent of model output.
    pub edited: Option<EditedNote>,
    /// Unpublished model response awaiting a decision.
    pub draft: Option<SummaryDraft>,
}

impl RecordWriting {
    pub(super) fn invalidate_draft(&mut self) {
        if self.draft.take().is_some() {
            self.revision = self.revision.saturating_add(1);
        }
    }
}

impl ProductWorkspace {
    /// Save only the manuscript. The caller checks the ledger version inside the
    /// same serialized store operation as the record-local editor guard.
    pub fn edit_organized_text(
        &mut self,
        id: &str,
        revision: u64,
        edit: EditedNote,
    ) -> Result<(), ProductError> {
        let record = self
            .records
            .get_mut(id)
            .ok_or(ProductError::UnknownRecord)?;
        record.ensure_live()?;
        if record.is_archived()
            || record.writing.revision != revision
            || (!edit.whole && edit.input_version != record.content_revision)
        {
            return Err(ProductError::StaleRequest);
        }
        if edit.text.trim().is_empty() || edit.text.len() > 512 * 1024 || edit.text.contains('\0') {
            return Err(ProductError::InvalidInput(
                "整理稿不能为空或超过 512 KiB".into(),
            ));
        }
        record.writing.edited = Some(edit);
        record.writing.revision = revision.saturating_add(1);
        self.changed();
        Ok(())
    }

    /// Finish the model job without publishing any text or changing a single item.
    /// A supplied whole transcript must be the one owned by the ledger transaction.
    pub fn stage_summary_review(
        &mut self,
        key: &RequestKey,
        whole: Option<(&RecordingAggregate, u64)>,
        mut minutes: MeetingMinutes,
    ) -> Result<(), ProductError> {
        let record = self
            .records
            .get_mut(&key.record_id)
            .ok_or(ProductError::UnknownRecord)?;
        record.ensure_live()?;
        record.require_pending(key, AnalysisStage::Summarizing)?;
        let (aggregate, version) = whole.unwrap_or((&record.aggregate, record.content_revision));
        if record.content_revision != key.input_revision
            || aggregate.recording_id != key.record_id
            || minutes.spine_revision != aggregate.spine.revision()
        {
            return Err(ProductError::StaleRequest);
        }
        if record.mode == RecordMode::Meeting {
            crate::minutes::review_actions(&mut minutes, &aggregate.spine);
        }
        validate_minutes_grounding(&minutes, &aggregate.spine)
            .map_err(|_| ProductError::InvalidEvidence)?;
        record.writing.draft = Some(SummaryDraft {
            id: key.attempt,
            input_version: version,
            whole: whole.is_some(),
            minutes_json: encode_meeting_minutes_json(&minutes),
        });
        record.writing.revision = record.writing.revision.saturating_add(1);
        record.analysis = if record.minutes_revision == Some(record.content_revision) {
            AnalysisState::Ready {
                input_revision: record.content_revision,
            }
        } else {
            AnalysisState::Idle
        };
        self.changed();
        Ok(())
    }

    /// Consume one specific review. Adopted results are then published by the
    /// original record or note publication path in this same transaction.
    pub fn resolve_summary_draft(
        &mut self,
        id: &str,
        draft_id: u64,
        input_version: u64,
        selected: Option<&MeetingMinutes>,
    ) -> Result<(), ProductError> {
        let record = self
            .records
            .get_mut(id)
            .ok_or(ProductError::UnknownRecord)?;
        record.ensure_live()?;
        let draft = record
            .writing
            .draft
            .as_ref()
            .ok_or(ProductError::StaleRequest)?;
        if record.has_pending_analysis()
            || draft.id != draft_id
            || input_version != draft.input_version
            || (!draft.whole && input_version != record.content_revision)
        {
            return Err(ProductError::StaleRequest);
        }
        // Whole-note proposals are retired using the store's publication snapshots.
        if let Some(next) =
            selected.filter(|_| !draft.whole && record.published_minutes().is_some())
        {
            self.items
                .retain(|_, item| match record.published_claim(item) {
                    ClaimMatch::Published => {
                        record.is_minutes_stale() || ProductRecord::retain_claim(item, next)
                    }
                    ClaimMatch::Changed => {
                        // Legacy stores have no edit flag. Record the difference before
                        // replacing the only edition that still shows it.
                        item.user_edited = true;
                        true
                    }
                    ClaimMatch::Unrelated => true,
                });
        }
        record.writing.invalidate_draft();
        self.changed();
        Ok(())
    }
}
