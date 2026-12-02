use crate::*;
use koe_engine::hash::sha256_hex;
use koe_engine::session::{CustodyReceipt, TransferPhaseTag};
use koe_engine::wav::{OpusWave, WAV_SAMPLE_RATE};
use std::collections::HashMap;

pub(super) struct CatalogRecord<'a> {
    pub(super) synced: bool,
    pub(super) latest_record: Option<&'a ProductRecord>,
}

impl KoeRuntime {
    fn has_saved_audio(&self, record: &ProductRecord) -> bool {
        let id = &record.aggregate.recording_id;
        // Live subtitles can set the duration before the original Opus is saved.
        record.aggregate.duration_ms > 0
            && (recording_assets::opus_path(&self.root, id).is_ok_and(|p| p.is_file())
                || ((!id.starts_with("live-") || record.aggregate.spine.is_empty())
                    && recording_assets::audio_path(&self.root, id).is_ok_and(|p| p.is_file())))
    }

    pub(crate) fn unsaved_bean_capture_record_id(&self, file_id: u32) -> Option<String> {
        if file_id == 0 {
            return None;
        }
        if let Some(id) = self.captures.active.get(&file_id) {
            return Some(id.clone());
        }
        if let Some((_, id)) = self
            .captures
            .targets
            .iter()
            .find(|(fid, _)| *fid == file_id)
        {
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
                    && !self.has_saved_audio(record)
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
                && self.has_saved_audio(record)
        })
    }

    pub(super) fn catalog_record_index(&self) -> HashMap<u32, CatalogRecord<'_>> {
        let session = &self.device.session;
        let mut index: HashMap<_, _> = session
            .catalog
            .iter()
            .filter(|file| file.file_id != 0)
            .map(|file| {
                (
                    file.file_id,
                    CatalogRecord {
                        synced: session.has_disk_custody(file.file_id),
                        latest_record: None,
                    },
                )
            })
            .collect();
        if index.is_empty() {
            return index;
        }
        for record in self.workspace().records().values() {
            if record.origin != RecordOrigin::Bean || record.all_day.is_some() {
                continue;
            }
            let Some(entry) = index.get_mut(&record.aggregate.file_id) else {
                continue;
            };
            entry.synced = entry.synced || self.has_saved_audio(record);
            // Equal timestamps favor the last record in workspace order, as max_by_key did.
            if record.is_live()
                && entry.latest_record.is_none_or(|latest: &ProductRecord| {
                    latest.aggregate.created_at_epoch_sec <= record.aggregate.created_at_epoch_sec
                })
            {
                entry.latest_record = Some(record);
            }
        }
        index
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
                (!self.is_quitting()
                    || self.unsaved_bean_capture_record_id(entry.file_id).is_some())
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
            let saved_record = self.workspace().record(&id);
            let is_new = saved_record.is_none();
            let byte_count = recording.ogg_opus_bytes.len() as u32;
            let factory = self.device.session.decoder_factory();
            let reused_audio = if recording.base_slice_offset > 0
                && saved_record.is_some_and(|r| r.aggregate.duration_ms > 0)
            {
                let check_preview = OpusWave::has_decodable_raw_frame(
                    &recording.raw_opus_frames,
                    WAV_SAMPLE_RATE,
                    factory,
                );
                recording_assets::sync_saved_device_audio(
                    &self.root,
                    &id,
                    &recording.ogg_opus_bytes,
                    check_preview,
                )?
            } else {
                None
            };
            let has_audio = if let Some(has_audio) = reused_audio {
                has_audio
            } else {
                let decoded = recording_assets::save_opus_decoded_wav(
                    &self.root,
                    &id,
                    &recording.raw_opus_frames,
                    &entry.marks_ms,
                    factory,
                )?;
                let opus_result =
                    recording_assets::save_opus(&self.root, &id, &recording.ogg_opus_bytes)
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
            if reused_audio.is_none()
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

#[cfg(test)]
mod tests {
    use super::*;
    use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
    use koe_engine::{
        ogg_opus::OggOpus,
        session::{
            FinalizedRecording, RecordingEntry, TransportSession, REAL_OPUS_20MS_440HZ_PACKET,
        },
        transport::OPUS_FRAME_BYTES,
        wav::OpusStreamDecoder,
    };
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "koe-custody-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn recording(
        file_id: u32,
        raw_opus_frames: Vec<u8>,
        base_slice_offset: u32,
    ) -> FinalizedRecording {
        let ogg_opus_bytes = OggOpus::mux_raw_frames(&raw_opus_frames);
        FinalizedRecording {
            entry: RecordingEntry {
                id: file_id,
                bean_file_id: file_id,
                created_at_epoch_sec: 100,
                duration_ms: 400,
                byte_count: ogg_opus_bytes.len() as u32,
                marks_ms: Vec::new(),
            },
            ogg_opus_bytes,
            raw_opus_frames,
            is_realtime: base_slice_offset != 0,
            base_slice_offset,
        }
    }

    #[test]
    fn resumed_capture_revalidates_assets_until_metadata_commits() {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let id = "resumed-bean";
        runtime
            .commit(|w| w.insert_record(id.into(), "Bean".into(), RecordOrigin::Bean, 90, 100, 0))
            .unwrap();
        runtime.captures.targets.push_back((90, id.into()));
        let mut raw = vec![0; OPUS_FRAME_BYTES];
        raw[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        let queued = recording(90, raw, 7);
        let opus = queued.ogg_opus_bytes.clone();
        runtime.device.finalized.push(queued);
        let path = recording_assets::opus_path(&dir.0, id).unwrap();
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, b"invalid Opus left by an interrupted save").unwrap();

        let fault = arm_fs_fault(FsFaultPoint::AtomicSync, 1, "Opus not synced yet");
        let error = runtime.save_device_recordings(100).unwrap_err();
        assert!(error.contains("Opus not synced yet"));
        assert_eq!(
            runtime
                .workspace()
                .record(id)
                .unwrap()
                .aggregate
                .duration_ms,
            0
        );
        drop(fault);

        runtime.save_device_recordings(101).unwrap();
        assert_eq!(
            runtime
                .workspace()
                .record(id)
                .unwrap()
                .aggregate
                .duration_ms,
            400
        );
        assert_eq!(fs::read(path).unwrap(), opus);
        assert!(recording_assets::audio_path(&dir.0, id).unwrap().exists());
    }

    #[test]
    fn resumed_capture_replaces_an_opus_file_with_only_the_ogg_magic() {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let id = "live-resumed";
        runtime
            .commit(|w| w.insert_record(id.into(), "Bean".into(), RecordOrigin::Bean, 91, 100, 400))
            .unwrap();
        runtime.captures.targets.push_back((91, id.into()));
        let queued = recording(91, vec![0; OPUS_FRAME_BYTES], 7);
        let opus = queued.ogg_opus_bytes.clone();
        runtime.device.finalized.push(queued);
        let path = recording_assets::opus_path(&dir.0, id).unwrap();
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, b"OggS").unwrap();

        runtime.save_device_recordings(101).unwrap();
        assert_eq!(fs::read(path).unwrap(), opus);
    }

    struct LargePcmDecoder;

    impl OpusStreamDecoder for LargePcmDecoder {
        fn sample_rate(&self) -> u32 {
            WAV_SAMPLE_RATE
        }

        fn decode_trimmed_packet(&mut self, packet: &[u8], pcm: &mut Vec<u8>) -> bool {
            let bytes = if packet[0] == 1 { 256 * 1024 } else { 1920 };
            pcm.resize(pcm.len() + bytes, 0);
            true
        }

        fn reset(&mut self) {}
    }

    #[test]
    #[ignore = "writes about 4 GiB of temporary PCM to exercise the actual RIFF limit"]
    fn riff_capacity_overflow_saves_opus_and_drains_the_next_recording() {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime.device.session =
            TransportSession::with_decoder_factory(Some(|_| Some(Box::new(LargePcmDecoder))));
        runtime
            .device
            .finalized
            .push(recording(92, vec![1; 16_384 * OPUS_FRAME_BYTES], 0));
        runtime
            .device
            .finalized
            .push(recording(93, vec![2; OPUS_FRAME_BYTES], 0));

        runtime.save_device_recordings(100).unwrap();
        assert!(runtime.device.finalized.is_empty());
        assert_eq!(runtime.workspace().records().len(), 2);
        for record in runtime.workspace().records().values() {
            let id = &record.aggregate.recording_id;
            assert!(recording_assets::opus_path(&dir.0, id).unwrap().is_file());
            assert_eq!(
                recording_assets::audio_path(&dir.0, id).unwrap().exists(),
                record.aggregate.file_id == 93,
            );
        }
        assert_eq!(fs::read_dir(dir.0.join("audio")).unwrap().count(), 3);
    }
}
