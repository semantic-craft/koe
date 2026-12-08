use crate::*;
use koe_engine::hash::sha256_hex;
use koe_engine::models::OfflineFileEntry;
use koe_engine::session::{CustodyReceipt, TransferPhaseTag, TRANSFER_ERR_BUFFER_LIMIT};
use koe_engine::wav::{OpusWave, WAV_SAMPLE_RATE};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    fs, io,
    sync::Arc,
};
#[cfg(test)]
use std::cell::Cell;

const HAS_OPUS: u8 = 1;
const HAS_WAV: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
struct DirStamp {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    size: u64,
    #[cfg(unix)]
    nlink: u64,
    #[cfg(unix)]
    mtime: i64,
    #[cfg(unix)]
    mtime_nsec: i64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    #[cfg(unix)]
    mode: u32,
    #[cfg(not(unix))]
    len: u64,
    #[cfg(not(unix))]
    modified: Option<std::time::SystemTime>,
}

impl DirStamp {
    fn from_metadata(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                dev: meta.dev(),
                ino: meta.ino(),
                size: meta.size(),
                nlink: meta.nlink(),
                mtime: meta.mtime(),
                mtime_nsec: meta.mtime_nsec(),
                ctime: meta.ctime(),
                ctime_nsec: meta.ctime_nsec(),
                mode: meta.mode(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                len: meta.len(),
                modified: meta.modified().ok(),
            }
        }
    }
}

struct CachedAudioInventory {
    stamp: DirStamp,
    has_symlinks: bool,
    entries: Arc<HashMap<String, u8>>,
}

#[derive(Default)]
pub(super) struct AudioInventoryCache {
    cached: RefCell<Option<CachedAudioInventory>>,
    #[cfg(test)]
    scans: Cell<usize>,
}

impl AudioInventoryCache {
    pub(super) fn invalidate(&self) {
        self.cached.borrow_mut().take();
    }

    pub(super) fn get_or_scan(&self, root: &std::path::Path) -> Option<Arc<HashMap<String, u8>>> {
        let audio_dir = root.join("audio");
        let meta = match fs::symlink_metadata(&audio_dir) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.invalidate();
                return Some(Arc::new(HashMap::new()));
            }
            Err(_) => {
                self.invalidate();
                return None;
            }
        };
        if !meta.file_type().is_dir() {
            self.invalidate();
            return None;
        }
        let stamp = DirStamp::from_metadata(&meta);
        if let Some(cached) = self.cached.borrow().as_ref() {
            if !cached.has_symlinks && cached.stamp == stamp {
                return Some(Arc::clone(&cached.entries));
            }
        }
        #[cfg(test)]
        self.scans.set(self.scans.get() + 1);
        let mut inventory = HashMap::new();
        let mut has_symlinks = false;
        let entries = match fs::read_dir(&audio_dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.invalidate();
                return Some(Arc::new(inventory));
            }
            Err(_) => {
                self.invalidate();
                return None;
            }
        };
        for entry in entries {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let (stem, flag) = if let Some(stem) = name.strip_suffix(".opus") {
                (stem, HAS_OPUS)
            } else if let Some(stem) = name.strip_suffix(".wav") {
                (stem, HAS_WAV)
            } else {
                continue;
            };
            if recording_assets::opus_path(root, stem).is_err() {
                continue;
            }
            let ft = entry.file_type().ok()?;
            if ft.is_symlink() {
                has_symlinks = true;
                if entry.path().is_file() {
                    *inventory.entry(stem.to_owned()).or_default() |= flag;
                }
            } else if ft.is_file() {
                *inventory.entry(stem.to_owned()).or_default() |= flag;
            }
        }
        let entries = Arc::new(inventory);
        *self.cached.borrow_mut() = Some(CachedAudioInventory {
            stamp,
            has_symlinks,
            entries: Arc::clone(&entries),
        });
        Some(entries)
    }

    #[cfg(test)]
    pub(super) fn scan_count(&self) -> usize {
        self.scans.get()
    }
}

pub(super) struct CatalogRecord<'a> {
    file: &'a OfflineFileEntry,
    pub(super) synced: bool,
    pub(super) latest_record: Option<&'a ProductRecord>,
}

impl KoeRuntime {
    fn has_saved_audio(&self, record: &ProductRecord, file: Option<&OfflineFileEntry>) -> bool {
        Self::has_saved_audio_matching(record, file, |id, allow_wav| {
            recording_assets::opus_path(&self.root, id).is_ok_and(|p| p.is_file())
                || (allow_wav
                    && recording_assets::audio_path(&self.root, id).is_ok_and(|p| p.is_file()))
        })
    }

    fn has_saved_audio_matching(
        record: &ProductRecord,
        file: Option<&OfflineFileEntry>,
        exists: impl FnOnce(&str, bool) -> bool,
    ) -> bool {
        let id = &record.aggregate.recording_id;
        // Live subtitles can set the duration before the original Opus is saved.
        record.aggregate.duration_ms > 0
            && (!id.starts_with("live-") || file.is_none_or(|file| {
                file.end_time == Some(0) || !file.has_duration()
                    || record.aggregate.duration_ms >= u64::from(file.duration_ms)
            }))
            && exists(id, !id.starts_with("live-") || record.aggregate.spine.is_empty())
    }

    fn audio_inventory(&self) -> Option<Arc<HashMap<String, u8>>> {
        self.device.audio_inventory(&self.root)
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
        for record in self.store.query_records(RecordQuery::All) {
            let id = &record.aggregate.recording_id;
            if matches!(record.analysis, AnalysisState::Pending { .. }) {
                protected_ids.insert(id.clone());
            }
            if record.is_trashed() {
                trashed_ids.insert(id.clone());
            }
        }
        match recording_assets::reclaim_redundant_opus_wavs(
            &self.root,
            &protected_ids,
            &trashed_ids,
            hot_budget_bytes,
            self.device.decoder_factory(),
        ) {
            Ok(summary) => {
                if summary.removed_files > 0 {
                    self.device.invalidate_audio_inventory_cache();
                }
                summary
            }
            Err(_) => recording_assets::AudioReclaimSummary::default(),
        }
    }

    pub(crate) fn ensure_opus_preview(&mut self, id: &str) -> Result<bool, String> {
        let marks_ms: Vec<u64> = self
            .store
            .record(id)
            .map(|r| r.aggregate.bookmarks.clone())
            .unwrap_or_default();
        let materialized = recording_assets::ensure_opus_wav_preview(
            &self.root,
            id,
            &marks_ms,
            self.device.decoder_factory(),
        )?;
        if materialized {
            self.reclaim_cold_opus_wavs_protecting(id);
            self.refresh_audio_storage_summary();
        }
        Ok(materialized)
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
        let file = self
            .device
            .session
            .iter_catalog()
            .find(|file| file.file_id == file_id);
        self.store
            .query_records(RecordQuery::Live)
            .into_iter()
            .filter(|record| {
                record.origin == RecordOrigin::Bean
                    && record.all_day.is_none()
                    && record.aggregate.file_id == file_id
                    && !self.has_saved_audio(record, file)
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
        let file = self
            .device
            .session
            .iter_catalog()
            .find(|file| file.file_id == file_id);
        self.store.query_records(RecordQuery::All).into_iter().any(|record| {
            record.origin == RecordOrigin::Bean
                && record.all_day.is_none()
                && record.aggregate.file_id == file_id
                && self.has_saved_audio(record, file)
        })
    }

    pub(super) fn catalog_record_index(&self) -> HashMap<u32, CatalogRecord<'_>> {
        let session = &self.device.session;
        let mut index: HashMap<_, _> = session
            .iter_catalog()
            .filter(|file| file.file_id != 0)
            .map(|file| {
                (
                    file.file_id,
                    CatalogRecord {
                        file,
                        synced: session.has_disk_custody(file.file_id),
                        latest_record: None,
                    },
                )
            })
            .collect();
        if index.is_empty() {
            return index;
        }
        let audio_inventory = self.audio_inventory();
        for record in self.store.query_records(RecordQuery::All) {
            if record.origin != RecordOrigin::Bean || record.all_day.is_some() {
                continue;
            }
            let Some(entry) = index.get_mut(&record.aggregate.file_id) else {
                continue;
            };
            entry.synced = entry.synced || match &audio_inventory {
                Some(inventory) => {
                    Self::has_saved_audio_matching(record, Some(entry.file), |id, allow_wav| {
                        inventory.get(id).is_some_and(|flags| {
                            flags & HAS_OPUS != 0 || (allow_wav && flags & HAS_WAV != 0)
                        })
                    })
                }
                None => self.has_saved_audio(record, Some(entry.file)),
            };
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
        let transfer = self.device.session.transfer;
        let skip_oversized = !self.is_quitting() && transfer.phase == TransferPhaseTag::Failed
            && transfer.error_code == TRANSFER_ERR_BUFFER_LIMIT
            && self.device.auto_pull_attempted.contains(&transfer.file_id);
        let status = self.device.session.status();
        if !status.authenticated
            || self.is_device_busy()
            || status.has_pending_transfer_or_subscribe
            || self.device.session.is_catalog_loading()
            || (transfer.phase != TransferPhaseTag::Idle && !skip_oversized)
            || !self.device.finalized.is_empty()
        {
            return false;
        }
        let next = self
            .device
            .session
            .iter_catalog()
            .find(|entry| {
                (!self.is_quitting()
                    || self.unsaved_bean_capture_record_id(entry.file_id).is_some())
                    && entry.has_duration()
                    && entry.end_time != Some(0)
                    && !self.device.auto_pull_attempted.contains(&entry.file_id)
                    && !self.store.state().is_bean_file_purged(entry.file_id)
                    && !self.is_device_file_synced(entry.file_id)
            })
            .map(|entry| (entry.file_id, entry.duration_ms));
        if let Some((file_id, duration_ms)) = next {
            if skip_oversized {
                self.set_error(format!("录音豆文件 {} 超过单档缓冲上限，已跳过", transfer.file_id));
            }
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
            let saved_record = self.store.record(&id);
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
                let repairing = !is_realtime && saved_record.is_some_and(|r| {
                    r.aggregate.duration_ms < entry.duration_ms && self.has_saved_audio(r, None)
                });
                let preview_id = if repairing { format!("{id}-{}", &digest[..16]) } else { id.clone() };
                let decoded = recording_assets::save_opus_decoded_wav(
                    &self.root,
                    &preview_id,
                    &recording.raw_opus_frames,
                    &entry.marks_ms,
                    factory,
                )?;
                let opus_result =
                    recording_assets::save_opus(&self.root, &id, &recording.ogg_opus_bytes)
                        .map_err(|e| format!("原始录音保存失败：{e}"));
                if repairing && opus_result.is_ok() {
                    let path = recording_assets::audio_path(&self.root, &id)?;
                    koe_client_base::atomic_fs::reject_symlink_path(&path).map_err(|e| e.to_string())?;
                    let result = if decoded {
                        std::fs::rename(recording_assets::audio_path(&self.root, &preview_id)?, &path)
                    } else if path.exists() {
                        std::fs::remove_file(&path)
                    } else { Ok(()) };
                    result.and_then(|()| std::fs::File::open(self.root.join("audio"))?.sync_all())
                        .map_err(|e| format!("补齐录音保存失败：{e}"))?;
                }
                if repairing && decoded && opus_result.is_err() {
                    let _ = std::fs::remove_file(recording_assets::audio_path(&self.root, &preview_id)?);
                }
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
                .store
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
            if self.device.finalized[0].is_complete
                && reused_audio.is_none()
                && self
                    .store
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
            self.reclaim_cold_opus_wavs_protecting(&id);
            self.refresh_audio_storage_summary();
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
            is_complete: true,
            base_slice_offset,
        }
    }

    fn rx(command: u8, payload: &[u8]) -> Vec<u8> {
        use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
        let mut bytes = RX_MAGIC.to_vec();
        bytes.extend_from_slice(&[1, 0x1a, command]);
        bytes.extend_from_slice(&u16::try_from(payload.len() + 10).unwrap().to_le_bytes());
        bytes.extend_from_slice(payload);
        bytes.push(ProtocolFrame::checksum(&bytes));
        bytes
    }

    fn catalog_rx(entries: &[(u32, u32, Option<u32>)]) -> Vec<u8> {
        use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
        let mut payload = Vec::with_capacity(2 + entries.len() * 12);
        payload.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for &(file_id, duration_ms, end_time) in entries {
            payload.extend_from_slice(&file_id.to_le_bytes());
            payload.extend_from_slice(&end_time.unwrap_or(0).to_le_bytes());
            payload.extend_from_slice(&duration_ms.to_le_bytes());
        }
        let mut bytes = RX_MAGIC.to_vec();
        bytes.extend_from_slice(&[1, 0x1b, 0x0e]);
        bytes.extend_from_slice(&u16::try_from(payload.len() + 10).unwrap().to_le_bytes());
        bytes.extend_from_slice(&payload);
        bytes.push(ProtocolFrame::checksum(&bytes));
        bytes
    }

    fn plain_slices_bulk(runtime: &mut KoeRuntime, start: u32, count: u32) {
        use koe_engine::transport::SLICE_RECORD_BYTES;
        let mut cursor = start;
        let end = start + count;
        let mut batch = Vec::with_capacity(100 * (10 + 390 * SLICE_RECORD_BYTES));
        let mut frames_in_batch = 0usize;
        while cursor < end {
            let chunk_count = (end - cursor).min(390);
            let mut payload = Vec::with_capacity(chunk_count as usize * SLICE_RECORD_BYTES);
            for seq in cursor..cursor + chunk_count {
                payload.extend_from_slice(&seq.to_le_bytes());
                payload.push(0);
                payload.resize(payload.len() + OPUS_FRAME_BYTES, 0);
                payload.push(0);
            }
            batch.extend_from_slice(&rx(8, &payload));
            cursor += chunk_count;
            frames_in_batch += 1;
            if frames_in_batch == 100 || cursor == end {
                runtime.ingest_ble_chunk(&batch, 100);
                batch.clear();
                frames_in_batch = 0;
            }
        }
    }

    fn file_head(runtime: &mut KoeRuntime, file_id: u32, size: u32) {
        let mut head = file_id.to_le_bytes().to_vec();
        head.extend_from_slice(&size.to_le_bytes());
        runtime.ingest_ble_chunk(&rx(7, &head), 100);
    }

    fn plain_slices(runtime: &mut KoeRuntime, start: u32, count: u32) {
        let mut raw = [0; OPUS_FRAME_BYTES];
        raw[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        let mut payload = Vec::new();
        for seq in start..start + count {
            payload.extend_from_slice(&seq.to_le_bytes());
            payload.push(0);
            payload.extend_from_slice(&raw);
            payload.push(0);
        }
        runtime.ingest_ble_chunk(&rx(8, &payload), 100);
    }

    fn interrupted_prefix(runtime: &mut KoeRuntime) -> String {
        runtime.device.session.set_session_key([1; 32]);
        file_head(runtime, 90, u32::MAX);
        plain_slices(runtime, 0, 25);
        let id = runtime.query_records(RecordQuery::All)[0]
            .aggregate
            .recording_id
            .clone();
        assert!(id.starts_with("live-"));
        runtime.device.session.on_transport_interrupted();
        runtime.device.collect_finalized();
        runtime.save_captures(101).unwrap();
        assert_eq!(runtime.record(&id).unwrap().aggregate.duration_ms, 500);
        assert!(recording_assets::opus_path(&runtime.root, &id).unwrap().is_file());
        id
    }

    #[test]
    fn a2_interrupted_prefix_cannot_authorize_hardware_reclaim() {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        interrupted_prefix(&mut runtime);
        assert!(runtime.device.session.request_reclaim_bean_file(90).is_err());
    }

    #[test]
    fn a2_closed_catalog_repairs_saved_live_prefix_after_reopen() {
        use koe_engine::{commands::DeviceCommands, transport::SLICE_RECORD_BYTES};

        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let id = interrupted_prefix(&mut runtime);
        drop(runtime);
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime.device.session.set_session_key([1; 32]);
        runtime.ingest_ble_chunk(&catalog_rx(&[(90, 2_000, Some(200))]), 100);
        assert!(!runtime.is_device_file_synced(90));
        assert!(!runtime.catalog_record_index()[&90].synced);

        runtime.poll_timers(0, 200);
        assert!(runtime.drain_outbound_ble_frames().contains(
            &DeviceCommands::start_transport_audio_file(90, 0, 0)
        ));
        file_head(&mut runtime, 90, 100 * SLICE_RECORD_BYTES as u32);
        plain_slices(&mut runtime, 0, 100);
        let opus_path = recording_assets::opus_path(&dir.0, &id).unwrap();
        let wav_path = recording_assets::audio_path(&dir.0, &id).unwrap();
        let old_opus = fs::read(&opus_path).unwrap();
        let old_wav = fs::read(&wav_path).unwrap();
        let fault = arm_fs_fault(FsFaultPoint::AtomicRename, 1, "fixture repair full");
        runtime.ingest_ble_chunk(&rx(0x0a, &90u32.to_le_bytes()), 200);
        assert!(runtime.error_str().is_some_and(|message| message.contains("fixture repair full")));
        assert_eq!(fs::read(&opus_path).unwrap(), old_opus);
        assert_eq!(fs::read(&wav_path).unwrap(), old_wav);
        assert_eq!(fs::read_dir(dir.0.join("audio")).unwrap().count(), 2);
        assert!(runtime.device.session.request_reclaim_bean_file(90).is_err());
        drop(fault);
        runtime.poll_timers(0, 201);
        assert_eq!(runtime.query_records(RecordQuery::All).len(), 1);
        assert_eq!(
            runtime.record(&id).unwrap().aggregate.duration_ms,
            2_000,
            "save error: {:?}",
            runtime.error_str(),
        );
        let mut raw = [0; OPUS_FRAME_BYTES];
        raw[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        assert_eq!(fs::read(opus_path).unwrap(), OggOpus::mux_raw_frames(&raw.repeat(100)));
        assert_eq!(fs::metadata(wav_path).unwrap().len(), 44 + 100 * 1920);
        assert!(runtime.device.session.request_reclaim_bean_file(90).is_ok());
        assert!(runtime.catalog_record_index()[&90].synced);
        drop(runtime);
        let mut reopened = KoeRuntime::open(&dir.0).unwrap();
        reopened.ingest_ble_chunk(&catalog_rx(&[(90, 2_000, Some(200))]), 100);
        assert!(reopened.is_device_file_synced(90));
        assert!(reopened.catalog_record_index()[&90].synced);
    }

    #[test]
    fn a2_catalog_duration_rounding_does_not_repull_saved_offline_audio() {
        use koe_engine::{commands::DeviceCommands, transport::SLICE_RECORD_BYTES};

        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        file_head(&mut runtime, 90, 97 * SLICE_RECORD_BYTES as u32);
        plain_slices(&mut runtime, 0, 97);
        runtime.ingest_ble_chunk(&rx(0x0a, &90u32.to_le_bytes()), 100);
        let id = runtime.query_records(RecordQuery::All)[0]
            .aggregate
            .recording_id
            .clone();
        assert!(id.starts_with("bean-"));
        assert_eq!(runtime.record(&id).unwrap().aggregate.duration_ms, 1_940);
        let path = recording_assets::opus_path(&dir.0, &id).unwrap();
        let old = fs::read(&path).unwrap();
        drop(runtime);

        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime.device.session.set_session_key([1; 32]);
        runtime.ingest_ble_chunk(&catalog_rx(&[(90, 2_000, Some(200))]), 100);
        assert!(runtime.is_device_file_synced(90));
        assert!(runtime.catalog_record_index()[&90].synced);
        runtime.poll_timers(0, 200);
        assert!(!runtime.drain_outbound_ble_frames().contains(
            &DeviceCommands::start_transport_audio_file(90, 0, 0)
        ));
        assert_eq!(runtime.query_records(RecordQuery::All).len(), 1);
        assert_eq!(fs::read(path).unwrap(), old);
    }

    #[test]
    fn a2_oversized_auto_pull_does_not_block_next_file() {
        use koe_engine::{commands::DeviceCommands, transport::SLICE_RECORD_BYTES};

        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime.device.session.set_session_key([1; 32]);
        runtime.ingest_ble_chunk(&catalog_rx(&[(90, 40_000_000, Some(200)), (91, 400, Some(200))]), 100);
        runtime.poll_timers(0, 100);
        assert!(runtime.drain_outbound_ble_frames().contains(
            &DeviceCommands::start_transport_audio_file(90, 0, 0)
        ));
        let slices = (256 * 1024 * 1024) / OPUS_FRAME_BYTES;
        file_head(&mut runtime, 90, (slices as u32 + 1) * SLICE_RECORD_BYTES as u32);
        plain_slices_bulk(&mut runtime, 0, slices as u32);
        plain_slices(&mut runtime, slices as u32, 1);
        assert!(runtime.drain_outbound_ble_frames().contains(
            &DeviceCommands::start_transport_audio_file(91, 0, 0)
        ));
        assert!(runtime.device.session.request_reclaim_bean_file(90).is_err());
        assert!(runtime.error_str().is_some_and(|message| message.contains("90")));
        file_head(&mut runtime, 91, 20 * SLICE_RECORD_BYTES as u32);
        plain_slices(&mut runtime, 0, 20);
        runtime.ingest_ble_chunk(&rx(0x0a, &91u32.to_le_bytes()), 100);
        assert!(runtime.device.session.request_reclaim_bean_file(91).is_ok());
        assert!(!runtime.is_device_file_synced(90));
    }

    #[test]
    fn a2_disk_write_failure_backpressures_next_offline_pull() {
        use koe_engine::{commands::DeviceCommands, transport::SLICE_RECORD_BYTES};

        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime.device.session.set_session_key([1; 32]);
        runtime.ingest_ble_chunk(&catalog_rx(&[(90, 400, Some(200)), (91, 400, Some(200))]), 100);
        runtime.poll_timers(0, 100);
        assert!(runtime.drain_outbound_ble_frames().contains(
            &DeviceCommands::start_transport_audio_file(90, 0, 0)
        ));
        file_head(&mut runtime, 90, 20 * SLICE_RECORD_BYTES as u32);
        plain_slices(&mut runtime, 0, 20);
        let fault = arm_fs_fault(FsFaultPoint::AtomicWrite, 2, "fixture disk full");
        runtime.ingest_ble_chunk(&rx(0x0a, &90u32.to_le_bytes()), 100);
        assert!(runtime.error_str().is_some_and(|message| message.contains("fixture disk full")));
        assert_eq!(runtime.device.finalized.len(), 1);
        let next = DeviceCommands::start_transport_audio_file(91, 0, 0);
        assert!(!runtime.drain_outbound_ble_frames().contains(&next));
        assert!(!runtime.device.session.status().has_active_file);
        drop(fault);

        runtime.poll_timers(0, 101);
        assert!(runtime.device.finalized.is_empty());
        assert!(runtime.device.session.request_reclaim_bean_file(90).is_ok());
        assert!(runtime.drain_outbound_ble_frames().contains(&next));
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
        let records = runtime.query_records(RecordQuery::All);
        assert_eq!(records.len(), 2);
        for record in records {
            let id = &record.aggregate.recording_id;
            assert!(recording_assets::opus_path(&dir.0, id).unwrap().is_file());
            assert_eq!(
                recording_assets::audio_path(&dir.0, id).unwrap().exists(),
                record.aggregate.file_id == 93,
            );
        }
        assert_eq!(fs::read_dir(dir.0.join("audio")).unwrap().count(), 3);
    }

    #[test]
    fn audio_inventory_cache_reuses_snapshot_until_directory_changes() {
        let dir = Sandbox::new();
        let audio = dir.0.join("audio");
        let runtime = KoeRuntime::open(&dir.0).unwrap();
        fs::create_dir_all(&audio).unwrap();
        fs::write(audio.join("bean-1.opus"), b"fixture").unwrap();

        let first = runtime.audio_inventory().unwrap();
        assert_eq!(first.get("bean-1"), Some(&HAS_OPUS));
        assert_eq!(runtime.device.audio_inventory_scan_count(), 1);

        let second = runtime.audio_inventory().unwrap();
        assert_eq!(second.get("bean-1"), Some(&HAS_OPUS));
        assert_eq!(runtime.device.audio_inventory_scan_count(), 1);

        fs::write(audio.join("bean-2.wav"), b"fixture").unwrap();
        let third = runtime.audio_inventory().unwrap();
        assert_eq!(third.get("bean-2"), Some(&HAS_WAV));
        assert_eq!(runtime.device.audio_inventory_scan_count(), 2);

        runtime.device.invalidate_audio_inventory_cache();
        let _ = runtime.audio_inventory().unwrap();
        assert_eq!(runtime.device.audio_inventory_scan_count(), 3);
    }

    #[test]
    fn cold_opus_only_record_materializes_on_demand_for_playback_and_transcribes_without_wav() {
        use koe_engine::wav::{parse_pcm_wave, ASR_SAMPLE_RATE};

        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let id = "bean-cold-e2e";
        let mut raw = vec![0u8; 5 * OPUS_FRAME_BYTES];
        for i in 0..5 {
            let start = i * OPUS_FRAME_BYTES;
            raw[start..start + REAL_OPUS_20MS_440HZ_PACKET.len()]
                .copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        }
        let ogg = OggOpus::mux_raw_frames(&raw);
        recording_assets::save_opus(&dir.0, id, &ogg).unwrap();
        runtime
            .commit(|w| {
                w.insert_record(id.into(), "Cold Opus".into(), RecordOrigin::Bean, 70, 1_800_000_000, 100)?;
                w.finish_capture(id, 100, &[40])?;
                let mut cfg = w.provider_configuration().clone();
                cfg.speech_engine = SpeechEngine::AppleSpeech;
                w.configure_provider(cfg)
            })
            .unwrap();
        let wav_path = recording_assets::audio_path(&dir.0, id).unwrap();
        let opus_path = recording_assets::opus_path(&dir.0, id).unwrap();
        assert!(!wav_path.exists());
        assert!(opus_path.is_file());

        runtime.dispatch_json(
            &json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"})
                .to_string(),
            1_800_000_001,
        );
        runtime.start_transcription(id).unwrap();
        assert!(!wav_path.exists(), "transcription must not materialize .wav on disk");
        assert!(
            !runtime.drain_local_asr_effects().is_empty(),
            "AppleSpeech file transcription must enqueue decoded PCM from .opus"
        );
        let direct_pcm = recording_assets::transcription_pcm_with_decoder(
            &dir.0,
            id,
            runtime.device.decoder_factory(),
        )
        .unwrap();
        assert_eq!(
            direct_pcm,
            OpusWave::decode_raw_frames_to_pcm16(&raw, ASR_SAMPLE_RATE, runtime.device.decoder_factory())
                .unwrap()
        );

        let snap: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({"type": "select_record", "recordId": id}).to_string(),
            1_800_000_010,
        ))
        .unwrap();
        assert!(snap["error"].is_null(), "{}", snap["error"]);
        assert!(wav_path.is_file());
        let expected_wav = OpusWave::decode_raw_frames_to_wav(
            &raw,
            WAV_SAMPLE_RATE,
            &[40],
            runtime.device.decoder_factory(),
        )
        .unwrap();
        let materialized = fs::read(&wav_path).unwrap();
        assert_eq!(materialized, expected_wav);
        assert_eq!(parse_pcm_wave(&materialized).unwrap().duration_ms(), 100);
        assert_eq!(snap["detail"]["audioPath"], wav_path.to_string_lossy().as_ref());
        assert_eq!(snap["playback"]["lanes"][0]["available"], true);
        assert_eq!(
            snap["playback"]["asset"]["audioPath"],
            wav_path.to_string_lossy().as_ref()
        );

        fs::remove_file(&wav_path).unwrap();
        let play_snap: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({"type": "playback", "isPlaying": true}).to_string(),
            1_800_000_011,
        ))
        .unwrap();
        assert!(play_snap["error"].is_null(), "{}", play_snap["error"]);
        assert_eq!(play_snap["playback"]["isPlaying"], true);
        assert!(wav_path.is_file());

        fs::remove_file(&wav_path).unwrap();
        let seek_snap: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({"type": "seek", "positionMs": 40}).to_string(),
            1_800_000_012,
        ))
        .unwrap();
        assert!(seek_snap["error"].is_null(), "{}", seek_snap["error"]);
        assert_eq!(seek_snap["playback"]["positionMs"], 40);
        assert!(wav_path.is_file());
    }

    #[test]
    fn runtime_reclaim_protects_selected_pending_and_wav_only_while_evicting_cold_and_trashed() {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let mut raw = vec![0u8; 3 * OPUS_FRAME_BYTES];
        for i in 0..3 {
            let start = i * OPUS_FRAME_BYTES;
            raw[start..start + REAL_OPUS_20MS_440HZ_PACKET.len()]
                .copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        }
        let ogg = OggOpus::mux_raw_frames(&raw);
        let wav = OpusWave::decode_raw_frames_to_wav(
            &raw,
            WAV_SAMPLE_RATE,
            &[],
            runtime.device.decoder_factory(),
        )
        .unwrap();

        for (id, file_id) in [
            ("bean-selected", 101u32),
            ("bean-pending", 102),
            ("bean-trashed", 103),
            ("bean-cold", 104),
        ] {
            recording_assets::save_opus(&dir.0, id, &ogg).unwrap();
            recording_assets::save_audio(&dir.0, id, &wav).unwrap();
            runtime
                .commit(|w| {
                    w.insert_record(id.into(), id.into(), RecordOrigin::Bean, file_id, 1_800_000_000, 60)
                })
                .unwrap();
        }
        recording_assets::save_audio(&dir.0, "mic-only", &wav).unwrap();
        runtime
            .commit(|w| {
                w.insert_record("mic-only".into(), "Mic".into(), RecordOrigin::Microphone, 0, 1_800_000_000, 60)?;
                w.begin_analysis("bean-pending", AnalysisStage::Transcribing)?;
                w.trash_record("bean-trashed", 1_800_000_000_000)?;
                Ok(())
            })
            .unwrap();
        runtime.open_record("bean-selected", None).unwrap();

        let summary = runtime.reclaim_cold_opus_wavs_with_budget(1, None);
        assert_eq!(summary.removed_files, 2);
        assert_eq!(summary.reclaimed_bytes, (wav.len() as u64) * 2);

        for evicted in ["bean-trashed", "bean-cold"] {
            assert!(!recording_assets::audio_path(&dir.0, evicted).unwrap().exists());
            assert!(recording_assets::opus_path(&dir.0, evicted).unwrap().is_file());
        }
        for kept in ["bean-selected", "bean-pending", "mic-only"] {
            assert!(recording_assets::audio_path(&dir.0, kept).unwrap().is_file());
        }

        let bad_ogg = OggOpus::mux_raw_frames(&vec![0u8; 2 * OPUS_FRAME_BYTES]);
        recording_assets::save_opus(&dir.0, "bean-undecodable", &bad_ogg).unwrap();
        runtime
            .commit(|w| {
                w.insert_record(
                    "bean-undecodable".into(),
                    "Bad".into(),
                    RecordOrigin::Bean,
                    105,
                    1_800_000_000,
                    40,
                )
            })
            .unwrap();
        let bad_snap: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({"type": "select_record", "recordId": "bean-undecodable"}).to_string(),
            1_800_000_020,
        ))
        .unwrap();
        assert!(bad_snap["error"].is_null(), "{}", bad_snap["error"]);
        assert_eq!(
            bad_snap["detail"]["audioPath"],
            recording_assets::opus_path(&dir.0, "bean-undecodable")
                .unwrap()
                .to_string_lossy()
                .as_ref()
        );
        assert!(bad_snap["playback"]["asset"].is_null());
        let bad_play: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({"type": "playback", "isPlaying": true}).to_string(),
            1_800_000_021,
        ))
        .unwrap();
        assert_eq!(bad_play["error"], "这条记录没有可播放的音频");

        runtime.open_record("bean-cold", None).unwrap();
        runtime.open_record("mic-only", None).unwrap();
        let cold_wav = recording_assets::audio_path(&dir.0, "bean-cold").unwrap();
        fs::remove_file(&cold_wav).unwrap();
        let after_trash: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({"type": "trash_record", "recordId": "mic-only"}).to_string(),
            1_800_000_030,
        ))
        .unwrap();
        assert_eq!(after_trash["detail"]["id"], "bean-cold");
        assert!(cold_wav.is_file());
        assert_eq!(
            after_trash["playback"]["asset"]["audioPath"],
            cold_wav.to_string_lossy().as_ref()
        );
    }
}
