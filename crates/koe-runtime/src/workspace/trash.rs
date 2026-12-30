use crate::KoeRuntime;
use koe_client_services::{
    product_store::{RecordHeader, RecordQuery},
    recording_assets,
};
use koe_engine::product::{PurgeReceipt, RecordOrigin};
use std::collections::BTreeSet;

pub(crate) const UNDO_TRASH_WINDOW_MS: u64 = 8_000;

pub(crate) struct UndoTrashBanner {
    pub record_id: String,
    pub title: String,
    pub record_ids: Vec<String>,
    pub remaining_ms: u64,
}

fn dedup_record_ids(record_ids: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(record_ids.len());
    for id in record_ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

impl KoeRuntime {
    pub(crate) fn ensure_record_deletable(&self, id: &str) -> Result<(), String> {
        if let Some(prefix) = self.record_custody_busy_reason(id) {
            return Err(format!("{prefix}删除"));
        }
        let record_pending = self
            .store
            .record_header(id)
            .is_some_and(RecordHeader::has_pending_analysis);
        let processing_busy = self
            .processing
            .has_pending_or_completed_work_for(id, &self.store);
        if record_pending
            || self.store.state().pending_ask_references(id, None)
            || processing_busy
        {
            return Err("这条记录仍在云端处理中，请等待完成后再删除".into());
        }
        Ok(())
    }

    pub(crate) fn active_runtime_audio_filenames(&self) -> BTreeSet<String> {
        let mut files = self.capture.active_audio_filenames(&self.speech);
        for filename in self.device.active_finalized_audio_filenames() {
            files.insert(filename);
        }
        files
    }

    pub(crate) fn clear_undo_trash_for(&mut self, id: &str) {
        self.clear_undo_trash_in(&BTreeSet::from([id.to_string()]));
    }

    pub(crate) fn clear_undo_trash_in(&mut self, ids: &BTreeSet<String>) {
        let next_primary = {
            let Some(banner) = &mut self.undo_trash else {
                return;
            };
            banner.record_ids.retain(|rid| !ids.contains(rid));
            if banner.record_ids.is_empty() {
                self.undo_trash = None;
                return;
            }
            if ids.contains(&banner.record_id) {
                banner.record_id = banner.record_ids[0].clone();
                Some(banner.record_id.clone())
            } else {
                None
            }
        };
        if let Some(primary_id) = next_primary {
            let title = self
                .store
                .record_header(&primary_id)
                .map(|r| r.title().to_owned());
            if let (Some(banner), Some(title)) = (&mut self.undo_trash, title) {
                banner.title = title;
            }
        }
    }

    fn bean_file_ids_for_records<'a>(
        &self,
        record_ids: impl IntoIterator<Item = &'a str>,
    ) -> BTreeSet<u32> {
        record_ids
            .into_iter()
            .filter_map(|id| self.store.record_header(id))
            .filter(|r| r.origin() == RecordOrigin::Bean && r.file_id() != 0)
            .map(RecordHeader::file_id)
            .collect()
    }

    pub(crate) fn detach_records_from_session(&mut self, removed_ids: &BTreeSet<String>) {
        if removed_ids.is_empty() {
            return;
        }
        self.processing.detach_records(removed_ids);
        let revealed = {
            let store = &self.store;
            self.selection.detach_records(removed_ids, |id| {
                store.record_header(id).is_some_and(RecordHeader::is_live)
            });
            if let Err(error) = self
                .device
                .discard_purged_pulls(&self.root, store, removed_ids)
            {
                self.set_error(error);
            }
            self.selection
                .location
                .record
                .clone()
                .or_else(|| self.selection.playback.record.clone())
        };
        if let Some(active_id) = revealed {
            let _ = self.ensure_opus_preview(&active_id);
        }
    }

    pub(crate) fn handle_set_record_archived(
        &mut self,
        record_id: &str,
        archived: bool,
    ) -> Result<(), String> {
        self.commit_record(record_id, |w| w.set_record_archived(record_id, archived))?;
        self.notice = Some(
            if archived {
                "已开启归档保护"
            } else {
                "已取消归档保护"
            }
            .into(),
        );
        Ok(())
    }

    pub(crate) fn handle_batch_set_record_archived(
        &mut self,
        record_ids: &[String],
        archived: bool,
    ) -> Result<(), String> {
        let ids = dedup_record_ids(record_ids);
        if ids.is_empty() {
            return Err("请先选择至少一条记录".into());
        }
        let live_ids: Vec<String> = ids
            .into_iter()
            .filter(|id| self.store.record_header(id).is_some_and(RecordHeader::is_live))
            .collect();
        if live_ids.is_empty() {
            return Err("所选记录不存在或已在回收站中".into());
        }
        let count = live_ids.len();
        self.commit_records(&live_ids, |w| {
            for id in &live_ids {
                w.set_record_archived(id, archived)?;
            }
            Ok(())
        })?;
        self.notice = Some(if archived {
            format!("已批量开启归档保护（{count} 条）")
        } else {
            format!("已批量取消归档保护（{count} 条）")
        });
        Ok(())
    }

    pub(crate) fn handle_trash_record(&mut self, record_id: &str, now: u64) -> Result<(), String> {
        if self.store.voice_note_entry_id(record_id) == Some(record_id) {
            return self.handle_batch_trash_records(&[record_id.to_owned()], now);
        }
        let _ = self.reclaim_stale_summaries();
        self.ensure_record_deletable(record_id)?;
        let affected_bean_ids = self.bean_file_ids_for_records([record_id]);
        let now_ms = now.max(1).saturating_mul(1000);
        let title = self.commit_record(record_id, |w| {
            w.trash_record(record_id, now_ms)?;
            Ok(w.record(record_id)
                .map(|r| r.title.clone())
                .unwrap_or_default())
        })?;
        self.device.cancel_manual_pulls(&affected_bean_ids);
        self.detach_records_from_session(&BTreeSet::from([record_id.to_string()]));
        self.undo_trash = Some(UndoTrashBanner {
            record_id: record_id.to_string(),
            title,
            record_ids: vec![record_id.to_string()],
            remaining_ms: UNDO_TRASH_WINDOW_MS,
        });
        Ok(())
    }

    pub(crate) fn handle_batch_trash_records(
        &mut self,
        record_ids: &[String],
        now: u64,
    ) -> Result<(), String> {
        let ids = dedup_record_ids(record_ids);
        if ids.is_empty() {
            return Err("请先选择至少一条记录".into());
        }
        let _ = self.reclaim_stale_summaries();
        let mut deletable = Vec::new();
        let selected: BTreeSet<_> = ids.iter().map(String::as_str).collect();
        let mut skipped_protected = 0usize;
        let mut trashed_count = 0usize;
        for id in &ids {
            let Some(record) = self.store.record_header(id) else {
                continue;
            };
            if record.is_trashed() {
                continue;
            }
            let mut targets = vec![id.clone()];
            if let Some(entry) = self.store.voice_note_entry_id(id) {
                if entry == id {
                    if let Some(note) = self.store.voice_note_for_record(id) {
                        for member in &note.members {
                            let source = &member.record_id;
                            if source != id
                                && self
                                    .store
                                    .record_header(source)
                                    .is_some_and(|r| !r.is_trashed())
                            {
                                targets.push(source.clone());
                            }
                        }
                    }
                } else if selected.contains(entry) {
                    continue;
                }
            }
            if targets.iter().any(|target| {
                self.store
                    .record_header(target)
                    .is_none_or(RecordHeader::is_archived)
                    || self.ensure_record_deletable(target).is_err()
            }) {
                skipped_protected += 1;
                continue;
            }
            trashed_count += 1;
            deletable.extend(targets);
        }
        if deletable.is_empty() {
            return Err(if skipped_protected > 0 {
                "选中的记录均已开启归档保护或正在处理，无法移入回收站".into()
            } else {
                "没有可移入回收站的记录".into()
            });
        }
        let affected_bean_ids = self.bean_file_ids_for_records(deletable.iter().map(String::as_str));
        let now_ms = now.max(1).saturating_mul(1000);
        let first_title = self.commit_records(&deletable, |w| {
            for id in &deletable {
                w.trash_record(id, now_ms)?;
            }
            Ok(w.record(&deletable[0])
                .map(|r| r.title.clone())
                .unwrap_or_default())
        })?;
        self.device.cancel_manual_pulls(&affected_bean_ids);
        let trashed_set: BTreeSet<String> = deletable.iter().cloned().collect();
        self.detach_records_from_session(&trashed_set);
        self.undo_trash = Some(UndoTrashBanner {
            record_id: deletable[0].clone(),
            title: first_title,
            record_ids: deletable,
            remaining_ms: UNDO_TRASH_WINDOW_MS,
        });
        if skipped_protected > 0 {
            self.notice = Some(format!(
                "已将 {trashed_count} 条记录移入回收站（已跳过 {skipped_protected} 条受保护或处理中记录）"
            ));
        } else if trashed_count > 1 {
            self.notice = Some(format!("已将 {trashed_count} 条记录移入回收站"));
        }
        Ok(())
    }

    pub(crate) fn handle_restore_record(&mut self, record_id: &str) -> Result<(), String> {
        if self.store.voice_note_for_record(record_id).is_some() {
            return self.handle_batch_restore_records(&[record_id.to_owned()]);
        }
        self.commit_record(record_id, |w| w.restore_record(record_id))?;
        self.clear_undo_trash_for(record_id);
        self.clear_error();
        self.notice = Some("已从回收站恢复记录".into());
        Ok(())
    }

    pub(crate) fn handle_batch_restore_records(
        &mut self,
        record_ids: &[String],
    ) -> Result<(), String> {
        let ids = dedup_record_ids(record_ids);
        if ids.is_empty() {
            return Err("请先选择要恢复的记录".into());
        }
        let restorable: Vec<String> = ids
            .into_iter()
            .filter(|id| {
                self.store
                    .record_header(id)
                    .is_some_and(RecordHeader::is_trashed)
            })
            .collect();
        if restorable.is_empty() {
            return Err("所选记录不在回收站中".into());
        }
        let count = restorable.len();
        let mut restored_set: BTreeSet<_> = restorable.iter().cloned().collect();
        for entry in restorable {
            let siblings = self
                .store
                .voice_note_trashed_with(&entry)
                .map_err(|e| e.to_string())?;
            restored_set.extend(siblings.into_iter().filter(|id| {
                self.store
                    .record_header(id)
                    .is_some_and(RecordHeader::is_trashed)
            }));
        }
        let restorable: Vec<_> = restored_set.iter().cloned().collect();
        self.commit_records(&restorable, |w| {
            for id in &restorable {
                w.restore_record(id)?;
            }
            Ok(())
        })?;
        self.clear_undo_trash_in(&restored_set);
        self.clear_error();
        self.notice = Some(if count == 1 {
            "已从回收站恢复记录".into()
        } else {
            format!("已从回收站恢复 {count} 条记录")
        });
        Ok(())
    }

    pub(crate) fn handle_purge_record(&mut self, record_id: &str) -> Result<(), String> {
        let _ = self.reclaim_stale_summaries();
        self.ensure_record_deletable(record_id)?;
        let affected_bean_ids = self.bean_file_ids_for_records([record_id]);
        let receipt = self.commit_purge(&[record_id], |w| w.purge_record(record_id))?;
        self.device.cancel_manual_pulls(&affected_bean_ids);
        self.detach_records_from_session(&receipt.purged_record_ids);
        self.clear_undo_trash_in(&receipt.purged_record_ids);
        if let Err(e) = self.try_reconcile_orphan_audio() {
            return Err(format!("记录已移除，音频文件稍后自动重试清理：{e}"));
        }
        self.notice = Some("记录已永久删除".into());
        Ok(())
    }

    pub(crate) fn handle_empty_trash(&mut self) -> Result<(), String> {
        let _ = self.reclaim_stale_summaries();
        let trashed_ids: Vec<String> = self
            .store
            .query_headers(RecordQuery::Trashed)
            .into_iter()
            .map(|r| r.id().to_owned())
            .collect();
        for id in &trashed_ids {
            self.ensure_record_deletable(id)?;
        }
        let affected_bean_ids = self.bean_file_ids_for_records(trashed_ids.iter().map(String::as_str));
        let receipt = self.commit_purge(&trashed_ids, |w| w.empty_trash())?;
        self.device.cancel_manual_pulls(&affected_bean_ids);
        self.detach_records_from_session(&receipt.purged_record_ids);
        self.clear_undo_trash_in(&receipt.purged_record_ids);
        if let Err(e) = self.try_reconcile_orphan_audio() {
            return Err(format!("记录已移除，音频文件稍后自动重试清理：{e}"));
        }
        if !receipt.purged_record_ids.is_empty() {
            self.notice = Some("回收站已清空".into());
        }
        Ok(())
    }

    pub(crate) fn handle_dismiss_undo_trash(&mut self) {
        let _ = self.undo_trash.take();
    }

    pub(crate) fn tick_undo_trash(&mut self, elapsed_ms: u64) -> bool {
        let Some(banner) = &mut self.undo_trash else {
            return false;
        };
        banner.remaining_ms = banner.remaining_ms.saturating_sub(elapsed_ms);
        if banner.remaining_ms == 0 {
            self.undo_trash = None;
            return true;
        }
        false
    }

    pub(crate) fn next_trash_timer_delay_ms(&self, now_epoch_sec: u64) -> Option<u64> {
        let mut best = self.undo_trash.as_ref().map(|banner| banner.remaining_ms);
        if !self.is_quitting() && now_epoch_sec > 0 && !self.store.requires_reopen() {
            if let Some(exp_ms) = self.store.state().next_trashed_expiry_ms {
                let now_ms = now_epoch_sec.saturating_mul(1000);
                let remaining = exp_ms.saturating_sub(now_ms);
                let delay = if remaining == 0 {
                    let any_deletable = self
                        .store
                        .query_headers(RecordQuery::ExpiredTrash(now_ms))
                        .into_iter()
                        .any(|record| self.ensure_record_deletable(record.id()).is_ok());
                    any_deletable.then_some(0)
                } else {
                    Some(remaining.min(86_400_000))
                };
                if let Some(d) = delay {
                    best = Some(best.map_or(d, |cur| cur.min(d)));
                }
            }
        }
        best
    }

    pub(crate) fn reconcile_expired_trash(&mut self, now_epoch_sec: u64) -> bool {
        if now_epoch_sec == 0 || self.store.requires_reopen() {
            return false;
        }
        let now_ms = now_epoch_sec.saturating_mul(1000);
        if self
            .store
            .state()
            .next_trashed_expiry_ms
            .is_none_or(|exp| now_ms < exp)
        {
            return false;
        }
        let mut deletable_expired = Vec::new();
        let mut any_runtime_blocked = false;
        for record in self.store.query_headers(RecordQuery::ExpiredTrash(now_ms)) {
            let id = record.id();
            if self.ensure_record_deletable(id).is_ok() {
                deletable_expired.push(id.to_owned());
            } else {
                any_runtime_blocked = true;
            }
        }
        if deletable_expired.is_empty() {
            return false;
        }
        let affected_bean_ids =
            self.bean_file_ids_for_records(deletable_expired.iter().map(String::as_str));
        let commit_res = if !any_runtime_blocked {
            self.commit_purge(&deletable_expired, |w| w.purge_expired_trash(now_ms))
        } else {
            self.commit_purge(&deletable_expired, |w| {
                let mut merged = PurgeReceipt::default();
                for id in &deletable_expired {
                    let receipt = w.purge_record(id)?;
                    merged.purged_record_ids.extend(receipt.purged_record_ids);
                }
                Ok(merged)
            })
        };
        let receipt = match commit_res {
            Ok(receipt) => receipt,
            Err(error) => {
                self.set_error(error);
                return true;
            }
        };
        if receipt.purged_record_ids.is_empty() {
            return false;
        }
        self.device.cancel_manual_pulls(&affected_bean_ids);
        self.detach_records_from_session(&receipt.purged_record_ids);
        self.clear_undo_trash_in(&receipt.purged_record_ids);
        if let Err(e) = self.try_reconcile_orphan_audio() {
            self.set_error(format!("记录已移除，音频文件稍后自动重试清理：{e}"));
        }
        true
    }

    pub(crate) fn try_reconcile_orphan_audio_files_only(&mut self) -> Result<usize, String> {
        if self.device.defer_dji_audio_cleanup() {
            return Ok(0);
        }
        let mut retained: BTreeSet<String> = self
            .store
            .query_headers(RecordQuery::All)
            .into_iter()
            .flat_map(RecordHeader::owned_audio_filenames)
            .collect();
        retained.extend(self.active_runtime_audio_filenames());
        recording_assets::reconcile_audio_directory(&self.root, &retained)
    }

    pub(crate) fn try_reconcile_orphan_audio(&mut self) -> Result<usize, String> {
        let count = self.try_reconcile_orphan_audio_files_only()?;
        if !self.device.defer_dji_audio_cleanup() {
            self.reclaim_cold_opus_wavs();
            self.refresh_audio_storage_summary();
        }
        Ok(count)
    }

    pub(crate) fn reconcile_orphan_audio_files_only(&mut self) {
        if let Err(error) = self.try_reconcile_orphan_audio_files_only() {
            self.set_error(error);
        }
    }

    pub(crate) fn reconcile_orphan_audio(&mut self) {
        if let Err(error) = self.try_reconcile_orphan_audio() {
            self.set_error(error);
        }
    }

    pub(crate) fn reclaim_cold_opus_wavs(&mut self) {
        let _ = self.reclaim_cold_opus_wavs_with_budget(
            recording_assets::OPUS_WAV_HOT_BUDGET_BYTES,
            None,
        );
    }

    pub(crate) fn reclaim_cold_opus_wavs_protecting(&mut self, protected_id: &str) {
        let _ = self.reclaim_cold_opus_wavs_with_budget(
            recording_assets::OPUS_WAV_HOT_BUDGET_BYTES,
            Some(protected_id),
        );
    }

    pub(crate) fn reclaim_cold_opus_wavs_with_budget(
        &mut self,
        hot_budget_bytes: u64,
        extra_protected: Option<&str>,
    ) -> recording_assets::AudioReclaimSummary {
        let mut protected_ids = BTreeSet::new();
        for filename in self.active_runtime_audio_filenames() {
            let stem = filename
                .strip_suffix(".wav")
                .or_else(|| filename.strip_suffix(".opus"))
                .or_else(|| filename.strip_suffix(".capture"))
                .unwrap_or(&filename);
            if !stem.is_empty() {
                protected_ids.insert(stem.to_owned());
            }
        }
        for id in self.selection.active_record_ids().into_iter().flatten() {
            protected_ids.insert(id.to_owned());
        }
        if let Some(id) = extra_protected {
            protected_ids.insert(id.to_owned());
        }
        let mut trashed_ids = BTreeSet::new();
        for header in self.store.query_headers(RecordQuery::All) {
            let id = header.id();
            if header.is_analysis_pending() {
                protected_ids.insert(id.to_owned());
            }
            if header.is_trashed() {
                trashed_ids.insert(id.to_owned());
            }
        }
        self.device.reclaim_cold_opus_wavs(
            &self.root,
            &protected_ids,
            &trashed_ids,
            hot_budget_bytes,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use koe_engine::product::RecordOrigin;
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Sandbox(PathBuf);
    impl Sandbox {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let path = std::env::temp_dir().join(format!(
                "koe-trash-unit-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn recording(dir: &Sandbox) -> KoeRuntime {
        use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};

        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let ids = ["head", "middle", "tail", "other"];
        let members = ids[..3]
            .iter()
            .enumerate()
            .map(|(i, id)| VoiceNoteMember {
                record_id: (*id).into(),
                start_ms: i as u64 * 1000,
                end_ms: (i as u64 + 1) * 1000,
                file_offset_ms: 0,
            })
            .collect();
        let note = VoiceNoteMembers::new("take".into(), 3000, members, vec![]);
        runtime
            .store
            .transact_voice_note(&ids, note, |w| {
                for id in ids {
                    w.insert_record(
                        id.into(),
                        id.into(),
                        RecordOrigin::ImportedAudio,
                        0,
                        1_900_000_100,
                        1000,
                    )?;
                    w.append_transcript(id, id, 0, 1000, "asr")?;
                }
                Ok(())
            })
            .unwrap();
        runtime
    }

    #[test]
    fn voice_note_restore_after_restart_excludes_an_earlier_deletion_in_the_same_second() {
        let dir = Sandbox::new();
        let mut runtime = recording(&dir);
        let now = 1_900_000_100;
        runtime.handle_trash_record("middle", now).unwrap();
        runtime.handle_trash_record("head", now).unwrap();
        assert!(runtime.store.voice_note_entry_id("tail").is_none());
        assert_eq!(
            runtime.undo_trash.as_ref().unwrap().record_ids,
            ["head", "tail"]
        );
        assert!(!runtime.store.record_header("other").unwrap().is_trashed());
        drop(runtime);

        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime.handle_restore_record("head").unwrap();
        assert_eq!(runtime.store.voice_note_entry_id("tail"), Some("head"));
        assert!(runtime.store.record_header("middle").unwrap().is_trashed());
        runtime.handle_purge_record("middle").unwrap();
        let note = runtime.store.voice_note_for_record("tail").unwrap();
        assert_eq!(note.gaps().collect::<Vec<_>>(), vec![1000..2000]);

        runtime
            .handle_batch_trash_records(&["head".into()], now)
            .unwrap();
        runtime.handle_purge_record("head").unwrap();
        assert!(runtime.store.record_header("tail").unwrap().is_trashed());
        runtime.handle_purge_record("tail").unwrap();
        drop(runtime);
        let runtime = KoeRuntime::open(&dir.0).unwrap();
        assert!(runtime.store.voice_note_for_batch("take").is_none());
        assert!(runtime.store.record_header("other").is_some());
    }

    #[test]
    fn voice_note_with_protected_source_stays_intact_during_batch_trash() {
        let dir = Sandbox::new();
        let mut runtime = recording(&dir);
        let now = 1_900_000_100;
        runtime.handle_set_record_archived("tail", true).unwrap();
        assert!(runtime.handle_trash_record("head", now).is_err());
        runtime
            .handle_batch_trash_records(&["head".into(), "other".into()], now)
            .unwrap();
        assert_eq!(runtime.store.voice_note_entry_id("tail"), Some("head"));
        assert!(runtime.store.record_header("other").unwrap().is_trashed());
    }

    #[test]
    fn batch_trash_skips_record_with_pending_live_summary_and_trashes_siblings() {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let now = 1_800_000_000u64;

        runtime
            .commit(|w| {
                w.insert_record(
                    "rec-busy".into(),
                    "Busy Live Summary".into(),
                    RecordOrigin::Microphone,
                    0,
                    now,
                    1_000,
                )?;
                w.append_transcript("rec-busy", "live summary text", 0, 1_000, "asr")?;
                let _ = w.begin_live_summary("rec-busy")?;
                w.insert_record(
                    "rec-idle".into(),
                    "Idle Sibling".into(),
                    RecordOrigin::Note,
                    0,
                    now + 1,
                    0,
                )?;
                Ok(())
            })
            .unwrap();

        assert!(runtime.ensure_record_deletable("rec-busy").is_err());

        let snap: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({
                "type": "batch_trash_records",
                "recordIds": ["rec-busy", "rec-idle"]
            })
            .to_string(),
            now + 2,
        ))
        .unwrap();
        assert!(snap["error"].is_null(), "{}", snap["error"]);
        assert!(runtime.record("rec-busy").unwrap().is_live());
        assert!(runtime.record("rec-idle").unwrap().is_trashed());
    }
}
