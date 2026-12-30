use super::*;

impl ProductWorkspace {
    /// Publishes only the final whole-note actions and decisions, returning newly created item IDs.
    ///
    /// Call within the store's version-checked publication transaction on the note's members.
    /// The store owns the edition and member revisions. `sources` maps global S1..Sn to the
    /// original utterances, which can each have their own local S1.
    pub fn complete_voice_note(
        &mut self,
        key: &RequestKey,
        whole: &RecordingAggregate,
        sources: &[SourceRef],
        minutes: &MeetingMinutes,
    ) -> Result<Vec<String>, ProductError> {
        self.complete_voice_note_after(key, whole, sources, minutes, None)
    }

    /// Apply an accepted edition against the same version of the original
    /// transcript, publishing only changes to the previous proposals.
    pub fn complete_voice_note_after(
        &mut self,
        key: &RequestKey,
        whole: &RecordingAggregate,
        sources: &[SourceRef],
        minutes: &MeetingMinutes,
        previous: Option<&MeetingMinutes>,
    ) -> Result<Vec<String>, ProductError> {
        let entry = self
            .records
            .get(&key.record_id)
            .ok_or(ProductError::UnknownRecord)?;
        entry.ensure_live()?;
        if whole.recording_id != key.record_id || entry.content_revision != key.input_revision {
            return Err(ProductError::StaleRequest);
        }
        entry.require_pending(key, AnalysisStage::Summarizing)?;
        self.validate_note_sources(whole, sources)?;
        validate_minutes_citations(minutes, &whole.spine)
            .map_err(|_| ProductError::InvalidEvidence)?;
        validate_minutes_grounding(minutes, &whole.spine)
            .map_err(|_| ProductError::InvalidEvidence)?;

        let mut created = Vec::new();
        for (kind, point) in new_proposals(minutes, previous) {
            if point.citations.is_empty() || point.claim.trim().is_empty() {
                continue;
            }
            let evidence = point
                .citations
                .iter()
                .map(|id| sources[id.zero_based_index()].clone())
                .collect();
            let due = if kind == ItemKind::Task {
                point.due.clone()
            } else {
                None
            };
            let before = self.items.len();
            let id = self.propose_with_due(kind, &point.claim, evidence, due)?;
            if self.items.len() > before {
                created.push(id);
            }
        }

        // Ready requires matching record-local minutes. The whole-note edition lives separately.
        let entry = self
            .records
            .get_mut(&key.record_id)
            .ok_or(ProductError::UnknownRecord)?;
        entry.analysis = AnalysisState::Idle;
        entry.live_summary = AnalysisState::Idle;
        entry.completed_request = Some(key.clone());
        self.changed();
        Ok(created)
    }

    fn validate_note_sources(
        &self,
        whole: &RecordingAggregate,
        sources: &[SourceRef],
    ) -> Result<(), ProductError> {
        let count: usize = self
            .records
            .values()
            .filter(|record| record.ensure_live().is_ok())
            .map(|record| record.aggregate.spine.len())
            .sum();
        if sources.len() != whole.spine.len() || sources.len() != count {
            return Err(ProductError::InvalidSource);
        }
        let mut positions = BTreeMap::new();
        for (source, global) in sources.iter().zip(&whole.spine) {
            let local = self
                .records
                .get(&source.record_id)
                .filter(|record| record.ensure_live().is_ok())
                .and_then(|record| record.aggregate.spine.get(source.segment_id))
                .ok_or(ProductError::InvalidSource)?;
            let position = positions.entry(source.record_id.as_str()).or_insert(0);
            if source.segment_id.zero_based_index() != *position
                || local.text != global.text
                || local.speaker != global.speaker
            {
                return Err(ProductError::InvalidSource);
            }
            *position += 1;
        }
        // Backfilling an earlier slice changes the first sentence, but keeps the note entry.
        if !positions.contains_key(whole.recording_id.as_str()) {
            return Err(ProductError::InvalidSource);
        }
        Ok(())
    }

    /// Keep the proposal ID when only its deadline changed. The stored
    /// publication snapshot must still own the item, including its old due date.
    pub fn refresh_proposal_deadline(&mut self, published: &mut SourcedItem, due: &Option<String>) {
        if published.kind != ItemKind::Task
            || !published.is_unedited_proposal()
            || published.due == *due
        {
            return;
        }
        if let Some(item) = self
            .items
            .get_mut(&published.id)
            .filter(|i| **i == *published)
        {
            item.due.clone_from(due);
            published.due.clone_from(due);
            self.changed();
        }
    }

    /// Withdraws old suggestions using their publication snapshots. Never remove reviewed or
    /// manually edited items, even when their original sources have changed or disappeared.
    pub fn withdraw_voice_note_proposals(&mut self, published: &[SourcedItem]) {
        let before = self.items.len();
        for item in published {
            if item.is_unedited_proposal() && self.items.get(&item.id) == Some(item) {
                self.items.remove(&item.id);
            }
        }
        if self.items.len() != before {
            self.changed();
        }
    }
}

#[cfg(test)]
mod tests;
