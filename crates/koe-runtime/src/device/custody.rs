use crate::*;
use koe_engine::hash::sha256_hex;
use koe_engine::session::{CustodyReceipt, TransferPhaseTag};
use koe_engine::wav::{OpusWave, WAV_SAMPLE_RATE};

impl KoeRuntime {
    fn has_saved_audio(&self, id: &str) -> bool {
        recording_assets::audio_path(&self.root, id).is_ok_and(|p| p.exists())
            || recording_assets::opus_path(&self.root, id).is_ok_and(|p| p.exists())
    }

    pub(crate) fn unsaved_bean_capture_record_id(&self, file_id: u32) -> Option<String> {
        if file_id == 0 {
            return None;
        }
        if let Some(id) = self.captures.active.get(&file_id) {
            return Some(id.clone());
        }
        if let Some((_, id)) = self.captures.targets.iter().find(|(fid, _)| *fid == file_id) {
            return Some(id.clone());
        }
        self.workspace()
            .records()
            .values()
            .filter(|record| {
                record.is_live()
                    && record.origin == RecordOrigin::Bean
                    && record.all_day.is_none()
                    && record.aggregate.file_id == file_id
                    && !self.has_saved_audio(&record.aggregate.recording_id)
            })
            .max_by_key(|record| record.aggregate.created_at_epoch_sec)
            .map(|record| record.aggregate.recording_id.clone())
    }

    pub(crate) fn is_device_file_synced(&self, file_id: u32) -> bool {
        if file_id == 0 {
            return false;
        }
        if self.device.session.has_disk_custody(file_id) {
            return true;
        }
        self.workspace().records().values().any(|record| {
            record.origin == RecordOrigin::Bean
                && record.all_day.is_none()
                && record.aggregate.file_id == file_id
                && self.has_saved_audio(&record.aggregate.recording_id)
        })
    }

    pub(crate) fn maybe_start_auto_offline_pull(&mut self) -> bool {
        if !self.device.is_connected()
            || self.is_device_busy()
            || self.device.session.pending_realtime_subscribe
            || self.device.session.active_file_id.is_some()
            || !matches!(self.device.session.transfer.phase, TransferPhaseTag::Idle)
            || self.device.session.is_catalog_loading()
        {
            return false;
        }
        let next = self
            .device
            .session
            .catalog
            .iter()
            .find(|entry| {
                (!self.is_quitting() || self.unsaved_bean_capture_record_id(entry.file_id).is_some())
                    && entry.has_duration()
                    && entry.end_time != Some(0)
                    && !self.device.auto_pull_attempted.contains(&entry.file_id)
                    && !self.workspace().is_bean_file_purged(entry.file_id)
                    && !self.is_device_file_synced(entry.file_id)
            })
            .map(|entry| (entry.file_id, entry.duration_ms));
        if let Some((file_id, duration_ms)) = next {
            self.device.auto_pull_attempted.insert(file_id);
            let frame = self.device.session.begin_offline_pull(file_id, duration_ms);
            self.device.outbound.push(frame);
            return true;
        }
        false
    }

    pub(crate) fn save_device_recordings(&mut self, now: u64) -> Result<(), String> {
        while !self.device.finalized.is_empty() {
            let is_realtime = self.device.finalized[0].is_realtime;
            let recording = &self.device.finalized[0];
            let entry = recording.entry.clone();
            let digest = sha256_hex(&recording.ogg_opus_bytes);
            let capture_id = if is_realtime {
                self.captures
                    .targets
                    .front()
                    .filter(|(fid, _)| *fid == entry.id)
                    .map(|(_, rid)| rid.clone())
                    .or_else(|| self.unsaved_bean_capture_record_id(entry.id))
            } else {
                self.unsaved_bean_capture_record_id(entry.id)
            };
            let id = capture_id
                .clone()
                .unwrap_or_else(|| format!("bean-{}-{}", entry.id, &digest[..16]));
            let is_new = self.workspace().record(&id).is_none();
            let byte_count = recording.ogg_opus_bytes.len() as u32;
            let opus_path = recording_assets::opus_path(&self.root, &id)?;
            let should_skip_custody = recording.base_slice_offset > 0 && opus_path.exists();

            let factory = self.device.session.decoder_factory();
            let has_audio = if should_skip_custody {
                OpusWave::has_decodable_raw_frame(
                    &recording.raw_opus_frames,
                    WAV_SAMPLE_RATE,
                    factory,
                )
            } else {
                let decoded = recording_assets::save_opus_decoded_wav(
                    &self.root,
                    &id,
                    &recording.raw_opus_frames,
                    &entry.marks_ms,
                    factory,
                )?;
                let opus_result = recording_assets::save_opus(&self.root, &id, &recording.ogg_opus_bytes)
                    .map_err(|e| format!("原始录音保存失败：{e}"));
                self.refresh_audio_storage_summary();
                opus_result?;
                decoded
            };
            let receipt = CustodyReceipt {
                file_id: entry.id,
                byte_count,
                sha256_hex: digest,
                fsynced_at_epoch_sec: now,
            };
            let was_trashed = self
                .workspace()
                .record(&id)
                .is_some_and(ProductRecord::is_trashed);
            let realtime_group = (is_new && is_realtime)
                .then(|| self.all_day_group(crate::speech::CaptureOrigin::Bean))
                .flatten();
            let realtime_mode = (is_new && is_realtime)
                .then(|| self.active_capture.bean_single_shot_mode())
                .flatten();
            self.commit(|w| {
                w.insert_record(
                    id.clone(),
                    format!("录音 {}", entry.id),
                    RecordOrigin::Bean,
                    entry.id,
                    entry.created_at_epoch_sec,
                    entry.duration_ms,
                )?;
                if w.record(&id).is_some_and(ProductRecord::is_trashed) {
                    w.restore_record(&id)?;
                }
                if let Some(group) = realtime_group {
                    w.group_all_day(&id, group)?;
                } else if let Some(cm) = realtime_mode {
                    w.set_record_mode(&id, cm.to_record_mode())?;
                }
                w.finish_capture(&id, entry.duration_ms, &entry.marks_ms)
            })?;
            if was_trashed {
                self.clear_undo_trash_for(&id);
            }
            if !should_skip_custody
                && self
                    .workspace()
                    .record(&id)
                    .is_none_or(|r| r.all_day.is_none())
            {
                self.device.session.confirm_disk_custody(receipt);
            }
            self.device.finalized.remove(0);
            if is_realtime
                && self
                    .captures
                    .targets
                    .front()
                    .is_some_and(|(fid, _)| *fid == entry.id)
            {
                self.captures.targets.pop_front();
            }
            self.clear_error();
            self.notice = Some(
                if has_audio {
                    "录音已取回并保存"
                } else {
                    "原始录音已保留，音频解码失败，暂时无法播放或转写"
                }
                .into(),
            );
            let had_live = self.capture_saved(&id);
            if has_audio && !had_live && (is_new || capture_id.is_some()) {
                self.auto_transcribe.insert(id);
            }
        }
        Ok(())
    }
}
