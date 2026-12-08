use std::collections::BTreeSet;
use std::num::NonZeroU64;

use super::*;
use crate::context::SourceLine;

/// Pure outcome of permanently purging zero or more recordings from `ProductWorkspace`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PurgeReceipt {
    /// Recording identifiers permanently removed in this transaction.
    pub purged_record_ids: BTreeSet<RecordId>,
}

impl ProductWorkspace {
    fn is_record_busy(&self, id: &str, record: &ProductRecord) -> bool {
        record.has_pending_analysis() || pending_ask_references(&self.pending_ask, id)
    }

    /// Enables or clears accidental-deletion archive protection on a live recording.
    pub fn set_record_archived(&mut self, id: &str, archived: bool) -> Result<(), ProductError> {
        let record = self
            .records
            .get_mut(id)
            .ok_or(ProductError::UnknownRecord)?;
        record.ensure_live()?;
        let target = if archived {
            RecordRetention::Archived
        } else {
            RecordRetention::Active
        };
        if record.retention != target {
            record.retention = target;
            self.changed();
        }
        Ok(())
    }

    /// Soft-deletes a non-archived recording into the 30-day trash at `now_ms`.
    pub fn trash_record(&mut self, id: &str, now_ms: u64) -> Result<(), ProductError> {
        let trashed_at_ms = NonZeroU64::new(now_ms)
            .ok_or_else(|| ProductError::InvalidInput("删除时间无效".to_string()))?;
        let record = self.records.get(id).ok_or(ProductError::UnknownRecord)?;
        if record.is_trashed() {
            return Ok(());
        }
        if record.is_archived() {
            return Err(ProductError::RecordArchived);
        }
        if self.is_record_busy(id, record) {
            return Err(ProductError::Busy);
        }
        if let Some(record) = self.records.get_mut(id) {
            record.retention = RecordRetention::Trashed { trashed_at_ms };
        }
        if matches!(&self.ask_scope, SearchScope::Record(rid) if rid == id) {
            self.ask_scope = SearchScope::All;
        }
        self.changed();
        Ok(())
    }

    /// Restores a soft-deleted recording to `RecordRetention::Active`.
    pub fn restore_record(&mut self, id: &str) -> Result<(), ProductError> {
        let record = self
            .records
            .get_mut(id)
            .ok_or(ProductError::UnknownRecord)?;
        if record.is_trashed() {
            record.retention = RecordRetention::Active;
            self.changed();
        }
        Ok(())
    }

    /// Permanently purges one trashed recording and reconciles all workspace references.
    pub fn purge_record(&mut self, id: &str) -> Result<PurgeReceipt, ProductError> {
        let record = self.records.get(id).ok_or(ProductError::UnknownRecord)?;
        match record.retention {
            RecordRetention::Archived => return Err(ProductError::RecordArchived),
            RecordRetention::Active => return Err(ProductError::InvalidTransition),
            RecordRetention::Trashed { .. } => {}
        }
        if self.is_record_busy(id, record) {
            return Err(ProductError::Busy);
        }
        Ok(self.reconcile_purged_records(BTreeSet::from([id.to_string()])))
    }

    /// Permanently purges all trashed recordings when none have pending work.
    pub fn empty_trash(&mut self) -> Result<PurgeReceipt, ProductError> {
        let mut trashed_ids = BTreeSet::new();
        for (id, record) in &self.records {
            if record.is_trashed() {
                if self.is_record_busy(id, record) {
                    return Err(ProductError::Busy);
                }
                trashed_ids.insert(id.clone());
            }
        }
        if trashed_ids.is_empty() {
            return Ok(PurgeReceipt::default());
        }
        Ok(self.reconcile_purged_records(trashed_ids))
    }

    /// Permanently purges all expired trashed recordings that have no pending work.
    pub fn purge_expired_trash(&mut self, now_ms: u64) -> Result<PurgeReceipt, ProductError> {
        let expired_ids: BTreeSet<RecordId> = self
            .records
            .iter()
            .filter(|(id, record)| {
                record.retention.is_expired_at(now_ms) && !self.is_record_busy(id, record)
            })
            .map(|(id, _)| id.clone())
            .collect();
        if expired_ids.is_empty() {
            return Ok(PurgeReceipt::default());
        }
        Ok(self.reconcile_purged_records(expired_ids))
    }

    /// Returns `true` when at least one non-busy trashed recording is expired at `now_ms`.
    #[must_use]
    pub fn has_expired_trash(&self, now_ms: u64) -> bool {
        self.records.iter().any(|(id, record)| {
            record.retention.is_expired_at(now_ms) && !self.is_record_busy(id, record)
        })
    }

    /// Returns all audio basenames referenced by surviving live or trashed recordings.
    #[must_use]
    pub fn referenced_audio_filenames(&self) -> BTreeSet<String> {
        self.records
            .values()
            .flat_map(ProductRecord::owned_audio_filenames)
            .collect()
    }

    /// Returns durable hardware Bean `file_id` tombstones.
    #[must_use]
    pub fn purged_bean_file_ids(&self) -> &BTreeSet<u32> {
        &self.purged_bean_file_ids
    }

    /// Returns `true` when `file_id` has been permanently purged and should not auto-pull.
    #[must_use]
    pub fn is_bean_file_purged(&self, file_id: u32) -> bool {
        file_id != 0 && self.purged_bean_file_ids.contains(&file_id)
    }

    /// Clears a Bean `file_id` tombstone before an explicit download.
    pub fn clear_purged_bean_file_id(&mut self, file_id: u32) {
        if self.purged_bean_file_ids.remove(&file_id) {
            self.changed();
        }
    }

    /// Marks a Bean `file_id` as purged so it is not auto-pulled.
    pub fn record_purged_bean_file_id(&mut self, file_id: u32) {
        if file_id == 0 {
            return;
        }
        if self.purged_bean_file_ids.insert(file_id) {
            self.changed();
        }
    }

    fn reconcile_purged_records(&mut self, purged_ids: BTreeSet<RecordId>) -> PurgeReceipt {
        let mut removed_ids = BTreeSet::new();
        let mut candidate_bean_file_ids = BTreeSet::new();

        for id in &purged_ids {
            if let Some(record) = self.records.remove(id) {
                if record.origin == RecordOrigin::Bean && record.aggregate.file_id > 0 {
                    candidate_bean_file_ids.insert(record.aggregate.file_id);
                }
                removed_ids.insert(id.clone());
            }
        }
        if removed_ids.is_empty() {
            return PurgeReceipt::default();
        }

        for file_id in candidate_bean_file_ids {
            let shared_by_survivor = self.records.values().any(|record| {
                record.origin == RecordOrigin::Bean && record.aggregate.file_id == file_id
            });
            if !shared_by_survivor {
                self.purged_bean_file_ids.insert(file_id);
            }
        }

        for item in self.items.values_mut() {
            item.sources
                .retain(|source| !removed_ids.contains(&source.record_id));
        }
        self.items.retain(|_, item| !item.sources.is_empty());

        for receipt in &mut self.migrations {
            receipt.record_ids.retain(|id| !removed_ids.contains(id));
            receipt
                .summaries
                .retain(|summary| !removed_ids.contains(&summary.record_id));
        }

        if matches!(&self.ask_scope, SearchScope::Record(id) if removed_ids.contains(id)) {
            self.ask_scope = SearchScope::All;
        }

        for message in &mut self.ask_session.messages {
            let touches_purged = message
                .sources
                .iter()
                .any(|line| removed_ids.contains(&line.source.recording_key));
            if !touches_purged {
                continue;
            }
            let old_sources = message.sources.clone();
            let new_sources: Vec<SourceLine> = old_sources
                .iter()
                .filter(|line| !removed_ids.contains(&line.source.recording_key))
                .enumerate()
                .map(|(index, line)| SourceLine {
                    label: format!("S{}", index + 1),
                    title: line.title.clone(),
                    text: line.text.clone(),
                    source: line.source.clone(),
                    at_epoch_sec: line.at_epoch_sec,
                })
                .collect();
            message.text = "（引用的记录已被清除）".to_string();
            message.grounded = false;
            message.sources = new_sources;
        }

        self.changed();
        PurgeReceipt {
            purged_record_ids: removed_ids,
        }
    }
}

fn pending_ask_references(pending_ask: &Option<AskRequest>, id: &str) -> bool {
    pending_ask.as_ref().is_some_and(|request| {
        matches!(&request.scope, SearchScope::Record(rid) if rid == id)
            || request.evidence.iter().any(|e| e.source.record_id == id)
    })
}
