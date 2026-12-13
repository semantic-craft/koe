use super::{transact_store_record, BeanCaptureStepInfo, DeviceHub};
use koe_client_services::{
    product_store::{ProductStore, RecordHeader, RecordQuery},
    recording_assets,
};
use koe_engine::hash::sha256_hex;
use koe_engine::models::OfflineFileEntry;
use koe_engine::product::{AllDaySegment, RecordMode, RecordOrigin};
use koe_engine::session::{CaptureEvent, CustodyReceipt, TransferPhaseTag, TRANSFER_ERR_BUFFER_LIMIT};
use koe_engine::wav::{OpusWave, WAV_SAMPLE_RATE};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    fs, io,
    path::Path,
    sync::Arc,
};

const HAS_OPUS: u8 = 1;
const HAS_WAV: u8 = 2;

type AudioInventory = Arc<HashMap<String, u8>>;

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
    revision: Cell<u64>,
    #[cfg(test)]
    scans: Cell<usize>,
    #[cfg(test)]
    stat_checks: Cell<usize>,
}

impl AudioInventoryCache {
    pub(super) fn invalidate(&self) {
        self.cached.borrow_mut().take();
        self.revision.set(self.revision.get().wrapping_add(1));
    }

    fn clear_cached_if_present(&self) {
        if self.cached.borrow_mut().take().is_some() {
            self.revision.set(self.revision.get().wrapping_add(1));
        }
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision.get()
    }

    pub(super) fn is_cacheable(&self) -> bool {
        self.cached
            .borrow()
            .as_ref()
            .is_none_or(|cached| !cached.has_symlinks)
    }

    pub(super) fn get_or_scan(&self, root: &std::path::Path) -> Option<Arc<HashMap<String, u8>>> {
        let audio_dir = root.join("audio");
        #[cfg(test)]
        self.stat_checks.set(self.stat_checks.get() + 1);
        let meta = match fs::symlink_metadata(&audio_dir) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.clear_cached_if_present();
                return Some(Arc::new(HashMap::new()));
            }
            Err(_) => {
                self.clear_cached_if_present();
                return None;
            }
        };
        if !meta.file_type().is_dir() {
            self.clear_cached_if_present();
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
                self.clear_cached_if_present();
                return Some(Arc::new(inventory));
            }
            Err(_) => {
                self.clear_cached_if_present();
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
        self.revision.set(self.revision.get().wrapping_add(1));
        Some(entries)
    }

    #[cfg(test)]
    pub(super) fn scan_count(&self) -> usize {
        self.scans.get()
    }

    #[cfg(test)]
    pub(super) fn stat_check_count(&self) -> usize {
        self.stat_checks.get()
    }

    #[cfg(test)]
    pub(super) fn note_stat_check(&self) {
        self.stat_checks.set(self.stat_checks.get() + 1);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct AutoPullIdleKey {
    catalog_len: usize,
    catalog_hash: u64,
    store_revision: u64,
    inventory_revision: u64,
    attempted_len: usize,
    attempted_hash: u64,
    transfer_phase: TransferPhaseTag,
    transfer_error_code: u8,
    transfer_file_id: u32,
    quitting: bool,
    active_len: usize,
    active_hash: u64,
    targets_len: usize,
    targets_hash: u64,
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

fn fnv_u64(mut hash: u64, value: u64) -> u64 {
    for byte in value.to_le_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

fn fnv_str(mut hash: u64, text: &str) -> u64 {
    hash = fnv_u64(hash, text.len() as u64);
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

pub(super) struct CatalogRecord<'a> {
    file: &'a OfflineFileEntry,
    pub(super) synced: bool,
    pub(super) latest_record: Option<&'a RecordHeader>,
}

pub(crate) struct SavedBeanRecording {
    pub(crate) id: String,
    pub(crate) was_trashed: bool,
    pub(crate) should_auto_transcribe: bool,
    pub(crate) notice: &'static str,
}

pub(crate) struct SaveRecordingContext<'a> {
    pub(crate) root: &'a Path,
    pub(crate) store: &'a mut ProductStore,
    pub(crate) active: &'a BTreeMap<u32, String>,
    pub(crate) targets: &'a mut VecDeque<(u32, String)>,
    pub(crate) realtime_group: Option<AllDaySegment>,
    pub(crate) realtime_mode: Option<RecordMode>,
    pub(crate) now: u64,
}

pub(crate) struct SaveRecordingResult {
    pub(crate) saved: Result<Option<SavedBeanRecording>, String>,
    pub(crate) storage_dirty: bool,
    pub(crate) reopen_required: bool,
}

impl DeviceHub {
    fn has_saved_audio(root: &Path, record: &RecordHeader, file: Option<&OfflineFileEntry>) -> bool {
        Self::has_saved_audio_matching(record, file, |id, allow_wav| {
            recording_assets::opus_path(root, id).is_ok_and(|p| p.is_file())
                || (allow_wav && recording_assets::audio_path(root, id).is_ok_and(|p| p.is_file()))
        })
    }

    fn has_saved_audio_matching(
        record: &RecordHeader,
        file: Option<&OfflineFileEntry>,
        exists: impl FnOnce(&str, bool) -> bool,
    ) -> bool {
        let id = record.id();
        // Live subtitles can set the duration before the original Opus is saved.
        record.duration_ms() > 0
            && (!id.starts_with("live-")
                || file.is_none_or(|file| {
                    file.end_time == Some(0)
                        || !file.has_duration()
                        || record.duration_ms() >= u64::from(file.duration_ms)
                }))
            && exists(id, !id.starts_with("live-") || record.segment_count() == 0)
    }

    fn has_saved_audio_with_inventory(
        &self,
        root: &Path,
        inventory: Option<&HashMap<String, u8>>,
        record: &RecordHeader,
        file: Option<&OfflineFileEntry>,
    ) -> bool {
        match inventory {
            Some(inventory) => Self::has_saved_audio_matching(record, file, |id, allow_wav| {
                inventory.get(id).is_some_and(|flags| {
                    flags & HAS_OPUS != 0 || (allow_wav && flags & HAS_WAV != 0)
                })
            }),
            None => {
                #[cfg(test)]
                self.audio_inventory_cache.note_stat_check();
                Self::has_saved_audio(root, record, file)
            }
        }
    }

    fn auto_pull_idle_key(
        &self,
        store: &ProductStore,
        quitting: bool,
        active: &BTreeMap<u32, String>,
        targets: &VecDeque<(u32, String)>,
    ) -> AutoPullIdleKey {
        let mut catalog_len = 0usize;
        let mut catalog_hash = FNV_OFFSET;
        for entry in self.session.iter_catalog() {
            catalog_len += 1;
            catalog_hash = fnv_u64(catalog_hash, u64::from(entry.file_id));
            catalog_hash = fnv_u64(catalog_hash, u64::from(entry.duration_ms));
            catalog_hash = fnv_u64(
                catalog_hash,
                u64::from(entry.end_time.unwrap_or(0))
                    | (u64::from(entry.end_time.is_some()) << 32)
                    | (u64::from(self.session.has_disk_custody(entry.file_id)) << 33),
            );
        }
        let mut attempted_hash = FNV_OFFSET;
        for &fid in &self.auto_pull_attempted {
            attempted_hash = fnv_u64(attempted_hash, u64::from(fid));
        }
        let mut active_hash = FNV_OFFSET;
        for (&fid, id) in active {
            active_hash = fnv_u64(active_hash, u64::from(fid));
            active_hash = fnv_str(active_hash, id);
        }
        let mut targets_hash = FNV_OFFSET;
        for (fid, id) in targets {
            targets_hash = fnv_u64(targets_hash, u64::from(*fid));
            targets_hash = fnv_str(targets_hash, id);
        }
        let transfer = self.session.transfer;
        AutoPullIdleKey {
            catalog_len,
            catalog_hash,
            store_revision: store.state().revision,
            inventory_revision: self.audio_inventory_cache.revision(),
            attempted_len: self.auto_pull_attempted.len(),
            attempted_hash,
            transfer_phase: transfer.phase,
            transfer_error_code: transfer.error_code,
            transfer_file_id: transfer.file_id,
            quitting,
            active_len: active.len(),
            active_hash,
            targets_len: targets.len(),
            targets_hash,
        }
    }

    pub(crate) fn invalidate_audio_inventory(&self) {
        self.invalidate_audio_inventory_cache();
    }

    pub(crate) fn reclaim_cold_opus_wavs(
        &self,
        root: &Path,
        protected_ids: &BTreeSet<String>,
        trashed_ids: &BTreeSet<String>,
        hot_budget_bytes: u64,
    ) -> recording_assets::AudioReclaimSummary {
        match recording_assets::reclaim_redundant_opus_wavs(
            root,
            protected_ids,
            trashed_ids,
            hot_budget_bytes,
            self.decoder_factory(),
        ) {
            Ok(summary) => {
                if summary.removed_files > 0 {
                    self.invalidate_audio_inventory_cache();
                }
                summary
            }
            Err(_) => recording_assets::AudioReclaimSummary::default(),
        }
    }

    pub(crate) fn ensure_opus_preview(
        &self,
        root: &Path,
        id: &str,
        marks_ms: &[u64],
    ) -> Result<bool, String> {
        recording_assets::ensure_opus_wav_preview(root, id, marks_ms, self.decoder_factory())
    }

    pub(crate) fn decode_transcription_pcm(
        &self,
        root: &Path,
        asset_id: &str,
    ) -> Result<Vec<u8>, String> {
        recording_assets::transcription_pcm_with_decoder(root, asset_id, self.decoder_factory())
    }

    pub(crate) fn retain_custody_receipts(&mut self, purged_bean_ids: &BTreeSet<u32>) {
        if !purged_bean_ids.is_empty() {
            self.auto_pull_idle_key = None;
            self.session
                .retain_custody_receipts(|fid| !purged_bean_ids.contains(&fid));
        }
    }

    pub(crate) fn active_finalized_audio_filenames(&self) -> Vec<String> {
        let mut files = Vec::with_capacity(self.finalized.len() * 2);
        for finalized in &self.finalized {
            let digest = sha256_hex(&finalized.ogg_opus_bytes);
            let id = format!("bean-{}-{}", finalized.entry.id, &digest[..16]);
            files.push(format!("{id}.wav"));
            files.push(format!("{id}.opus"));
        }
        files
    }

    pub(crate) fn is_record_in_flight(&self, id: &str, bean_file_id: Option<u32>) -> bool {
        if let Some((fid_str, suffix)) = id.strip_prefix("bean-").and_then(|s| s.split_once('-')) {
            if suffix.len() == 16 {
                if let Ok(fid) = fid_str.parse::<u32>() {
                    if self.finalized.iter().any(|r| {
                        r.entry.id == fid && &sha256_hex(&r.ogg_opus_bytes)[..16] == suffix
                    }) {
                        return true;
                    }
                }
            }
        }
        bean_file_id.is_some_and(|fid| {
            self.session.is_file_in_flight(fid)
                || self.finalized.iter().any(|r| r.entry.id == fid)
        })
    }

    pub(crate) fn peek_bean_capture(&self) -> Option<(CaptureEvent, BeanCaptureStepInfo)> {
        let event = self.captures.front()?.clone();
        let file_id = match &event {
            CaptureEvent::Started { file_id }
            | CaptureEvent::Audio { file_id, .. }
            | CaptureEvent::Finished { file_id, .. } => *file_id,
        };
        let is_last_audio_for_file = !matches!(
            self.captures.get(1),
            Some(CaptureEvent::Audio { file_id: queued, .. }) if *queued == file_id
        );
        let queued_samples: u64 = self
            .captures
            .iter()
            .skip(1)
            .map_while(|ev| match ev {
                CaptureEvent::Audio {
                    file_id: queued,
                    pcm16,
                } if *queued == file_id => Some(pcm16.len() as u64 / 2),
                _ => None,
            })
            .sum();
        let info = BeanCaptureStepInfo {
            realtime_file_matches: self.session.status().realtime_file_id == Some(file_id),
            total_slice_offset: self.session.total_slice_offset(),
            received_slices: self.session.received_slice_count(),
            is_last_audio_for_file,
            queued_samples,
            has_realtime_finalized_for_file: self
                .finalized
                .iter()
                .any(|recording| recording.is_realtime && recording.entry.id == file_id),
        };
        Some((event, info))
    }

    pub(crate) fn pop_bean_capture(&mut self) {
        self.captures.pop_front();
    }

    pub(crate) fn bean_realtime_suffix_pcm_bytes(&self, slices: u32) -> usize {
        self.session.realtime_suffix_pcm_bytes(slices)
    }

    pub(crate) fn checkpoint_bean_rollover(
        &mut self,
        file_id: u32,
        slices: u32,
        tail: Vec<u8>,
        now: u64,
    ) -> Option<u32> {
        let recording = self.session.checkpoint_realtime_prefix(slices, now)?;
        let wire_end = self.session.total_slice_offset();
        self.finalized.push(recording);
        self.captures.pop_front();
        if !tail.is_empty() {
            self.captures.push_front(CaptureEvent::Audio {
                file_id,
                pcm16: tail,
            });
        }
        Some(wire_end)
    }

    pub(crate) fn checkpoint_hard_cap_bean(
        &mut self,
        hard_cap_slices: u32,
        now: u64,
    ) -> Result<(), String> {
        let recording = self
            .session
            .checkpoint_realtime_prefix(hard_cap_slices, now)
            .ok_or("录音豆封段失败")?;
        self.finalized.push(recording);
        Ok(())
    }

    pub(crate) fn checkpoint_deferred_bean(
        &mut self,
        hard_cap_slices: u32,
        now: u64,
        bean_sealed_events: usize,
    ) -> usize {
        let session = &mut self.session;
        let slices = session.received_slice_count();
        if let Some(file_id) = session.status().realtime_file_id {
            if slices >= hard_cap_slices {
                let suffix_bytes = session.realtime_suffix_pcm_bytes(slices - hard_cap_slices);
                if let Some(recording) = session.checkpoint_realtime_prefix(hard_cap_slices, now) {
                    // One protocol frame emits at most one PCM event.
                    let tail = if self.captures.len() > bean_sealed_events {
                        match self.captures.back_mut() {
                            Some(CaptureEvent::Audio {
                                file_id: queued,
                                pcm16,
                            }) if *queued == file_id => {
                                pcm16.split_off(pcm16.len().saturating_sub(suffix_bytes))
                            }
                            _ => Vec::new(),
                        }
                    } else {
                        Vec::new()
                    };
                    self.finalized.push(recording);
                    self.captures
                        .push_back(CaptureEvent::Finished { file_id, saved: true });
                    if !tail.is_empty() {
                        self.captures
                            .push_back(CaptureEvent::Audio { file_id, pcm16: tail });
                    }
                }
            }
        }
        self.captures.len()
    }

    pub(crate) fn adopt_pending_catalog_for_salvage(&mut self, file_id: u32) {
        if !self.session.is_catalog_loading()
            && !self.catalog_can_salvage(file_id)
            && self
                .outbound
                .contains(&koe_engine::commands::DeviceCommands::list_files_with_end_time(0))
        {
            self.session.request_full_catalog();
        }
    }

    pub(crate) fn is_bean_record_pending_or_salvageable(
        &self,
        file_id: u32,
        can_salvage: bool,
    ) -> bool {
        self.session.is_file_in_flight(file_id)
            || self
                .finalized
                .iter()
                .any(|recording| recording.entry.id == file_id)
            || (can_salvage
                && (self.session.is_catalog_loading()
                    || self.catalog_can_salvage(file_id)))
    }

    pub(crate) fn has_pending_bean_finalized(
        &self,
        root: &Path,
        store: &ProductStore,
        active: &BTreeMap<u32, String>,
        targets: &VecDeque<(u32, String)>,
    ) -> bool {
        self.finalized.iter().any(|recording| {
            recording.is_realtime
                || targets.iter().any(|(fid, _)| *fid == recording.entry.id)
                || self
                    .unsaved_bean_capture_record_id(root, store, active, targets, recording.entry.id)
                    .is_some()
        })
    }

    fn unsaved_bean_capture_record_id(
        &self,
        root: &Path,
        store: &ProductStore,
        active: &BTreeMap<u32, String>,
        targets: &VecDeque<(u32, String)>,
        file_id: u32,
    ) -> Option<String> {
        let inventory = self.audio_inventory(root);
        self.unsaved_bean_capture_record_id_with_inventory(
            root,
            inventory.as_deref(),
            store,
            active,
            targets,
            file_id,
        )
    }

    fn unsaved_bean_capture_record_id_with_inventory(
        &self,
        root: &Path,
        inventory: Option<&HashMap<String, u8>>,
        store: &ProductStore,
        active: &BTreeMap<u32, String>,
        targets: &VecDeque<(u32, String)>,
        file_id: u32,
    ) -> Option<String> {
        if file_id == 0 {
            return None;
        }
        if let Some(id) = active.get(&file_id) {
            return Some(id.clone());
        }
        if let Some((_, id)) = targets.iter().find(|(fid, _)| *fid == file_id) {
            return Some(id.clone());
        }
        let file = self
            .session
            .iter_catalog()
            .find(|file| file.file_id == file_id);
        store
            .query_headers(RecordQuery::Live)
            .into_iter()
            .filter(|record| {
                record.origin() == RecordOrigin::Bean
                    && !record.is_all_day_grouped()
                    && record.file_id() == file_id
                    && !self.has_saved_audio_with_inventory(root, inventory, record, file)
            })
            .max_by_key(|record| record.created_at_epoch_sec())
            .map(|record| record.id().to_owned())
    }

    #[cfg(test)]
    pub(super) fn is_device_file_synced(
        &self,
        root: &Path,
        store: &ProductStore,
        file_id: u32,
    ) -> bool {
        if file_id == 0 {
            return false;
        }
        if self.session.has_disk_custody(file_id) {
            return true;
        }
        let file = self
            .session
            .iter_catalog()
            .find(|file| file.file_id == file_id);
        let inventory = self.audio_inventory(root);
        store.query_headers(RecordQuery::All).into_iter().any(|record| {
            record.origin() == RecordOrigin::Bean
                && !record.is_all_day_grouped()
                && record.file_id() == file_id
                && self.has_saved_audio_with_inventory(root, inventory.as_deref(), record, file)
        })
    }

    pub(super) fn catalog_record_index<'a>(
        &'a self,
        root: &Path,
        store: &'a ProductStore,
    ) -> HashMap<u32, CatalogRecord<'a>> {
        self.catalog_record_index_with_inventory(root, store).0
    }

    fn catalog_record_index_with_inventory<'a>(
        &'a self,
        root: &Path,
        store: &'a ProductStore,
    ) -> (HashMap<u32, CatalogRecord<'a>>, Option<AudioInventory>) {
        let session = &self.session;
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
            return (index, None);
        }
        let audio_inventory = self.audio_inventory(root);
        for record in store.query_headers(RecordQuery::All) {
            if record.origin() != RecordOrigin::Bean || record.is_all_day_grouped() {
                continue;
            }
            let Some(entry) = index.get_mut(&record.file_id()) else {
                continue;
            };
            entry.synced = entry.synced
                || self.has_saved_audio_with_inventory(
                    root,
                    audio_inventory.as_deref(),
                    record,
                    Some(entry.file),
                );
            if record.is_live()
                && entry.latest_record.is_none_or(|latest: &RecordHeader| {
                    latest.created_at_epoch_sec() <= record.created_at_epoch_sec()
                })
            {
                entry.latest_record = Some(record);
            }
        }
        (index, audio_inventory)
    }

    pub(crate) fn maybe_start_auto_offline_pull(
        &mut self,
        root: &Path,
        store: &ProductStore,
        quitting: bool,
        active: &BTreeMap<u32, String>,
        targets: &VecDeque<(u32, String)>,
    ) -> (bool, Option<String>) {
        let transfer = self.session.transfer;
        let skip_oversized = !quitting
            && transfer.phase == TransferPhaseTag::Failed
            && transfer.error_code == TRANSFER_ERR_BUFFER_LIMIT
            && self.auto_pull_attempted.contains(&transfer.file_id);
        let status = self.session.status();
        if !status.authenticated
            || self.is_busy()
            || status.has_pending_transfer_or_subscribe
            || self.session.is_catalog_loading()
            || (transfer.phase != TransferPhaseTag::Idle && !skip_oversized)
            || !self.finalized.is_empty()
            || self.session.iter_catalog().next().is_none()
        {
            return (false, None);
        }
        let key = self.auto_pull_idle_key(store, quitting, active, targets);
        if self.auto_pull_idle_key == Some(key) {
            return (false, None);
        }
        #[cfg(test)]
        self.auto_pull_evals.set(self.auto_pull_evals.get() + 1);
        let (index, inventory) = self.catalog_record_index_with_inventory(root, store);
        let next = self
            .session
            .iter_catalog()
            .find(|entry| {
                (!quitting
                    || self
                        .unsaved_bean_capture_record_id_with_inventory(
                            root,
                            inventory.as_deref(),
                            store,
                            active,
                            targets,
                            entry.file_id,
                        )
                        .is_some())
                    && entry.has_duration()
                    && entry.end_time != Some(0)
                    && !self.session.is_file_paused_on_device(entry.file_id)
                    && !self.auto_pull_attempted.contains(&entry.file_id)
                    && !store.state().is_bean_file_purged(entry.file_id)
                    && !index.get(&entry.file_id).is_some_and(|c| c.synced)
            })
            .map(|entry| (entry.file_id, entry.duration_ms));
        if let Some((file_id, duration_ms)) = next {
            self.auto_pull_idle_key = None;
            let skip_error = skip_oversized
                .then(|| format!("录音豆文件 {} 超过单档缓冲上限，已跳过", transfer.file_id));
            self.auto_pull_attempted.insert(file_id);
            let frame = self.session.begin_offline_pull(file_id, duration_ms);
            self.outbound.push(frame);
            return (true, skip_error);
        }
        if inventory.is_some() && self.audio_inventory_cache.is_cacheable() {
            self.auto_pull_idle_key =
                Some(self.auto_pull_idle_key(store, quitting, active, targets));
        } else {
            self.auto_pull_idle_key = None;
        }
        (false, None)
    }

    pub(crate) fn save_next_device_recording(
        &mut self,
        ctx: SaveRecordingContext<'_>,
    ) -> SaveRecordingResult {
        let mut storage_dirty = false;
        let mut reopen_required = false;
        let saved = (|| -> Result<Option<SavedBeanRecording>, String> {
            if self.finalized.is_empty() {
                return Ok(None);
            }
            let is_realtime = self.finalized[0].is_realtime;
            let recording = &self.finalized[0];
            let entry = recording.entry.clone();
            let digest = sha256_hex(&recording.ogg_opus_bytes);
            let capture_id = if is_realtime {
                ctx.targets
                    .front()
                    .filter(|(fid, _)| *fid == entry.id)
                    .map(|(_, rid)| rid.clone())
                    .or_else(|| {
                        self.unsaved_bean_capture_record_id(
                            ctx.root,
                            ctx.store,
                            ctx.active,
                            ctx.targets,
                            entry.id,
                        )
                    })
            } else {
                self.unsaved_bean_capture_record_id(
                    ctx.root,
                    ctx.store,
                    ctx.active,
                    ctx.targets,
                    entry.id,
                )
            };
            let id = capture_id
                .clone()
                .unwrap_or_else(|| format!("bean-{}-{}", entry.id, &digest[..16]));
            let saved_record = ctx.store.record_header(&id);
            let is_new = saved_record.is_none();
            let byte_count = recording.ogg_opus_bytes.len() as u32;
            let factory = self.session.decoder_factory();
            let reused_audio = if recording.base_slice_offset > 0
                && saved_record.is_some_and(|r| r.duration_ms() > 0)
            {
                let check_preview = OpusWave::has_decodable_raw_frame(
                    &recording.raw_opus_frames,
                    WAV_SAMPLE_RATE,
                    factory,
                );
                recording_assets::sync_saved_device_audio(
                    ctx.root,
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
                let repairing = !is_realtime
                    && saved_record.is_some_and(|r| {
                        r.duration_ms() < entry.duration_ms
                            && Self::has_saved_audio(ctx.root, r, None)
                    });
                let preview_id = if repairing {
                    format!("{id}-{}", &digest[..16])
                } else {
                    id.clone()
                };
                let decoded = recording_assets::save_opus_decoded_wav(
                    ctx.root,
                    &preview_id,
                    &recording.raw_opus_frames,
                    &entry.marks_ms,
                    factory,
                )?;
                let opus_result =
                    recording_assets::save_opus(ctx.root, &id, &recording.ogg_opus_bytes)
                        .map_err(|e| format!("原始录音保存失败：{e}"));
                if repairing && opus_result.is_ok() {
                    let path = recording_assets::audio_path(ctx.root, &id)?;
                    koe_client_base::atomic_fs::reject_symlink_path(&path)
                        .map_err(|e| e.to_string())?;
                    let result = if decoded {
                        std::fs::rename(
                            recording_assets::audio_path(ctx.root, &preview_id)?,
                            &path,
                        )
                    } else if path.exists() {
                        std::fs::remove_file(&path)
                    } else {
                        Ok(())
                    };
                    result
                        .and_then(|()| std::fs::File::open(ctx.root.join("audio"))?.sync_all())
                        .map_err(|e| format!("补齐录音保存失败：{e}"))?;
                }
                if repairing && decoded && opus_result.is_err() {
                    let _ = std::fs::remove_file(recording_assets::audio_path(
                        ctx.root,
                        &preview_id,
                    )?);
                }
                storage_dirty = true;
                opus_result?;
                decoded
            };
            let receipt = CustodyReceipt {
                file_id: entry.id,
                byte_count,
                sha256_hex: digest,
                fsynced_at_epoch_sec: ctx.now,
            };
            let was_trashed = ctx
                .store
                .record_header(&id)
                .is_some_and(RecordHeader::is_trashed);
            let realtime_group = (is_new && is_realtime).then_some(ctx.realtime_group).flatten();
            let realtime_mode = (is_new && is_realtime).then_some(ctx.realtime_mode).flatten();
            transact_store_record(ctx.store, &mut reopen_required, &id, |w| {
                w.insert_record(
                    id.clone(),
                    format!("录音 {}", entry.id),
                    RecordOrigin::Bean,
                    entry.id,
                    entry.created_at_epoch_sec,
                    entry.duration_ms,
                )?;
                if w.record(&id).is_some_and(|r| r.is_trashed()) {
                    w.restore_record(&id)?;
                }
                if let Some(group) = realtime_group {
                    w.group_all_day(&id, group)?;
                } else if let Some(cm) = realtime_mode {
                    w.set_record_mode(&id, cm)?;
                }
                w.finish_capture(&id, entry.duration_ms, &entry.marks_ms)
            })?;
            if self.finalized[0].is_complete
                && self.finalized[0].base_slice_offset == 0
                && !self.session.is_file_paused_on_device(entry.id)
                && !self.session.is_device_recording_paused()
                && reused_audio.is_none()
                && ctx
                    .store
                    .record_header(&id)
                    .is_none_or(|r| !r.is_all_day_grouped())
            {
                self.session.confirm_disk_custody(receipt);
            }
            self.auto_pull_idle_key = None;
            self.finalized.remove(0);
            if is_realtime
                && ctx
                    .targets
                    .front()
                    .is_some_and(|(fid, _)| *fid == entry.id)
            {
                ctx.targets.pop_front();
            }
            Ok(Some(SavedBeanRecording {
                id,
                was_trashed,
                should_auto_transcribe: has_audio && (is_new || capture_id.is_some()),
                notice: if has_audio {
                    "录音已取回并保存"
                } else {
                    "原始录音已保留，音频解码失败，暂时无法播放或转写"
                },
            }))
        })();
        SaveRecordingResult {
            saved,
            storage_dirty,
            reopen_required,
        }
    }
}

#[cfg(test)]
impl crate::KoeRuntime {
    pub(crate) fn is_device_file_synced(&self, file_id: u32) -> bool {
        self.device
            .is_device_file_synced(&self.root, &self.store, file_id)
    }

    pub(super) fn catalog_record_index(&self) -> HashMap<u32, CatalogRecord<'_>> {
        self.device.catalog_record_index(&self.root, &self.store)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KoeRuntime;
    use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
    use koe_engine::product::{AnalysisStage, SpeechEngine};
    use serde_json::{json, Value};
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
        runtime.device.test_session_mut().set_session_key([1; 32]);
        file_head(runtime, 90, u32::MAX);
        plain_slices(runtime, 0, 25);
        let id = runtime.query_records(RecordQuery::All)[0]
            .aggregate
            .recording_id
            .clone();
        assert!(id.starts_with("live-"));
        runtime.device.test_session_mut().on_transport_interrupted();
        runtime.device.test_collect_finalized();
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
        assert!(runtime.device.test_session().request_reclaim_bean_file(90).is_err());
    }

    #[test]
    fn a2_closed_catalog_repairs_saved_live_prefix_after_reopen() {
        use koe_engine::{commands::DeviceCommands, transport::SLICE_RECORD_BYTES};

        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let id = interrupted_prefix(&mut runtime);
        drop(runtime);
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime.device.test_session_mut().set_session_key([1; 32]);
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
        assert!(runtime.device.test_session().request_reclaim_bean_file(90).is_err());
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
        assert!(runtime.device.test_session().request_reclaim_bean_file(90).is_ok());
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
        runtime.device.test_session_mut().set_session_key([1; 32]);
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
        runtime.device.test_session_mut().set_session_key([1; 32]);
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
        assert!(runtime.device.test_session().request_reclaim_bean_file(90).is_err());
        assert!(runtime.error_str().is_some_and(|message| message.contains("90")));
        file_head(&mut runtime, 91, 20 * SLICE_RECORD_BYTES as u32);
        plain_slices(&mut runtime, 0, 20);
        runtime.ingest_ble_chunk(&rx(0x0a, &91u32.to_le_bytes()), 100);
        assert!(runtime.device.test_session().request_reclaim_bean_file(91).is_ok());
        assert!(!runtime.is_device_file_synced(90));
    }

    #[test]
    fn a2_disk_write_failure_backpressures_next_offline_pull() {
        use koe_engine::{commands::DeviceCommands, transport::SLICE_RECORD_BYTES};

        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime.device.test_session_mut().set_session_key([1; 32]);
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
        assert_eq!(runtime.device.test_finalized().len(), 1);
        let next = DeviceCommands::start_transport_audio_file(91, 0, 0);
        assert!(!runtime.drain_outbound_ble_frames().contains(&next));
        assert!(!runtime.device.test_session().status().has_active_file);
        drop(fault);

        runtime.poll_timers(0, 101);
        assert!(runtime.device.test_finalized().is_empty());
        assert!(runtime.device.test_session().request_reclaim_bean_file(90).is_ok());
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
        runtime.capture.test_push_target(90, id.into());
        let mut raw = vec![0; OPUS_FRAME_BYTES];
        raw[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        let queued = recording(90, raw, 7);
        let opus = queued.ogg_opus_bytes.clone();
        runtime.device.test_finalized_mut().push(queued);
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
        runtime.capture.test_push_target(91, id.into());
        let queued = recording(91, vec![0; OPUS_FRAME_BYTES], 7);
        let opus = queued.ogg_opus_bytes.clone();
        runtime.device.test_finalized_mut().push(queued);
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
        *runtime.device.test_session_mut() =
            TransportSession::with_decoder_factory(Some(|_| Some(Box::new(LargePcmDecoder))));
        runtime
            .device
            .test_finalized_mut()
            .push(recording(92, vec![1; 16_384 * OPUS_FRAME_BYTES], 0));
        runtime
            .device
            .test_finalized_mut()
            .push(recording(93, vec![2; OPUS_FRAME_BYTES], 0));

        runtime.save_device_recordings(100).unwrap();
        assert!(runtime.device.test_finalized().is_empty());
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

        let first = runtime.device.test_audio_inventory(&runtime.root).unwrap();
        assert_eq!(first.get("bean-1"), Some(&HAS_OPUS));
        assert_eq!(runtime.device.test_audio_inventory_scan_count(), 1);

        let second = runtime.device.test_audio_inventory(&runtime.root).unwrap();
        assert_eq!(second.get("bean-1"), Some(&HAS_OPUS));
        assert_eq!(runtime.device.test_audio_inventory_scan_count(), 1);

        fs::write(audio.join("bean-2.wav"), b"fixture").unwrap();
        let third = runtime.device.test_audio_inventory(&runtime.root).unwrap();
        assert_eq!(third.get("bean-2"), Some(&HAS_WAV));
        assert_eq!(runtime.device.test_audio_inventory_scan_count(), 2);

        runtime.device.test_invalidate_audio_inventory();
        let _ = runtime.device.test_audio_inventory(&runtime.root).unwrap();
        assert_eq!(runtime.device.test_audio_inventory_scan_count(), 3);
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
            runtime.device.test_decoder_factory(),
        )
        .unwrap();
        assert_eq!(
            direct_pcm,
            OpusWave::decode_raw_frames_to_pcm16(&raw, ASR_SAMPLE_RATE, runtime.device.test_decoder_factory())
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
            runtime.device.test_decoder_factory(),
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
            runtime.device.test_decoder_factory(),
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

    #[test]
    fn steady_state_auto_pull_cache_skips_redundant_stat_and_header_rescans() {
        use koe_engine::{commands::DeviceCommands, transport::SLICE_RECORD_BYTES};

        let dir = Sandbox::new();
        let saved_id = {
            let mut runtime = KoeRuntime::open(&dir.0).unwrap();
            file_head(&mut runtime, 90, 97 * SLICE_RECORD_BYTES as u32);
            plain_slices(&mut runtime, 0, 97);
            runtime.ingest_ble_chunk(&rx(0x0a, &90u32.to_le_bytes()), 100);
            runtime.query_records(RecordQuery::All)[0]
                .aggregate
                .recording_id
                .clone()
        };

        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime.device.test_session_mut().set_session_key([1; 32]);
        runtime.ingest_ble_chunk(&catalog_rx(&[(90, 2_000, Some(200))]), 200);
        assert!(runtime.drain_outbound_ble_frames().is_empty());

        let evals_after_warm = runtime.device.test_auto_pull_eval_count();
        let stats_after_warm = runtime.device.test_audio_inventory_stat_count();
        let scans_after_warm = runtime.device.test_audio_inventory_scan_count();
        assert_eq!(evals_after_warm, 1);
        assert_eq!(stats_after_warm, 1);
        assert_eq!(scans_after_warm, 1);

        for tick in 0..20u64 {
            runtime.poll_timers(250, 201 + tick);
        }
        assert_eq!(
            runtime.device.test_auto_pull_eval_count(),
            evals_after_warm,
            "steady-state synced catalog must not rescan store headers on idle ticks"
        );
        assert_eq!(
            runtime.device.test_audio_inventory_stat_count(),
            stats_after_warm,
            "steady-state synced catalog must perform zero stat() syscalls on idle ticks"
        );
        assert_eq!(
            runtime.device.test_audio_inventory_scan_count(),
            scans_after_warm
        );
        assert!(runtime.drain_outbound_ble_frames().is_empty());

        // New unsynced catalog file invalidates steady-state cache and immediately pulls.
        runtime.ingest_ble_chunk(
            &catalog_rx(&[(90, 2_000, Some(200)), (91, 400, Some(201))]),
            250,
        );
        assert!(
            runtime
                .drain_outbound_ble_frames()
                .contains(&DeviceCommands::start_transport_audio_file(91, 0, 0)),
            "new unsynced catalog file must start offline pull immediately"
        );

        // Removing existing audio + inventory invalidation immediately re-evaluates and pulls.
        drop(runtime);
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime.device.test_session_mut().set_session_key([1; 32]);
        runtime.ingest_ble_chunk(&catalog_rx(&[(90, 2_000, Some(200))]), 260);
        for tick in 0..5u64 {
            runtime.poll_timers(250, 261 + tick);
        }
        assert_eq!(runtime.device.test_auto_pull_eval_count(), 1);
        let opus_path = recording_assets::opus_path(&dir.0, &saved_id).unwrap();
        let wav_path = recording_assets::audio_path(&dir.0, &saved_id).unwrap();
        let opus_backup = fs::read(&opus_path).unwrap();
        let wav_backup = fs::read(&wav_path).ok();
        fs::remove_file(&opus_path).unwrap();
        let _ = fs::remove_file(&wav_path);
        runtime.refresh_audio_storage_summary();
        runtime.poll_timers(0, 270);
        assert!(
            runtime
                .drain_outbound_ble_frames()
                .contains(&DeviceCommands::start_transport_audio_file(90, 0, 0)),
            "removing saved audio and refreshing inventory must immediately start offline pull"
        );

        // Removing existing audio + store revision change (without explicit inventory refresh) also pulls.
        fs::write(&opus_path, &opus_backup).unwrap();
        if let Some(wav) = wav_backup {
            fs::write(&wav_path, wav).unwrap();
        }
        drop(runtime);
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime.device.test_session_mut().set_session_key([1; 32]);
        runtime.ingest_ble_chunk(&catalog_rx(&[(90, 2_000, Some(200))]), 280);
        for tick in 0..5u64 {
            runtime.poll_timers(250, 281 + tick);
        }
        assert_eq!(runtime.device.test_auto_pull_eval_count(), 1);
        fs::remove_file(&opus_path).unwrap();
        let _ = fs::remove_file(&wav_path);
        let _ = runtime.create_quick_note("bump rev".into(), "text", false, 290).unwrap();
        runtime.poll_timers(0, 291);
        assert!(
            runtime
                .drain_outbound_ble_frames()
                .contains(&DeviceCommands::start_transport_audio_file(90, 0, 0)),
            "removing saved audio when store revision advances must immediately start offline pull"
        );
    }

    #[test]
    fn next_timer_delay_ms_tracks_ble_status_poll_and_idle() {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        assert_eq!(runtime.next_timer_delay_ms(1_800_000_000), None);

        runtime.device.test_set_connection(Some("ble-1".into()));
        runtime.device.test_session_mut().set_session_key([1; 32]);
        assert_eq!(runtime.next_timer_delay_ms(1_800_000_000), Some(5_000));

        runtime.poll_timers(1_500, 1_800_000_001);
        assert_eq!(runtime.next_timer_delay_ms(1_800_000_001), Some(3_500));

        runtime.device.test_set_connection(None);
        assert_eq!(runtime.next_timer_delay_ms(1_800_000_002), None);
    }

    #[test]
    fn next_timer_delay_ms_keeps_ble_status_poll_when_outbound_frames_queued() {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime.device.test_set_connection(Some("ble-1".into()));
        runtime.device.test_session_mut().set_session_key([1; 32]);
        assert_eq!(runtime.next_timer_delay_ms(1_800_000_000), Some(5_000));

        let _ = runtime.dispatch_json(r#"{"type":"device_open_guide"}"#, 1_800_000_000);
        assert!(
            matches!(runtime.next_timer_delay_ms(1_800_000_000), Some(d) if (1..=5_000).contains(&d)),
            "queued outbound BLE frame must not suppress 5s status poll deadline, got {:?}",
            runtime.next_timer_delay_ms(1_800_000_000)
        );
        assert!(!runtime.drain_outbound_ble_frames().is_empty());
    }

    #[test]
    fn paused_recording_status_2_never_earns_disk_custody() {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let sk = [0x33; 32];
        runtime.device.test_session_mut().set_session_key(sk);
        runtime.ingest_ble_chunk(&rx(0x06, &888u32.to_le_bytes()), 1_800_000_000);
        file_head(&mut runtime, 888, u32::MAX);
        plain_slices(&mut runtime, 0, 2);
        let _ = serde_json::from_str::<Value>(
            &runtime.dispatch_json(r#"{"type":"device_stop"}"#, 1_800_000_001),
        )
        .unwrap();
        runtime.ingest_ble_chunk(
            &{
                use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
                let mut f = RX_MAGIC.to_vec();
                f.extend_from_slice(&[1, 0x18, 0x82, 11, 0, 0x02]);
                f.push(ProtocolFrame::checksum(&f));
                f
            },
            1_800_000_001,
        );
        runtime.poll_timers(2_000, 1_800_000_003);
        assert_eq!(runtime.query_headers(RecordQuery::All).len(), 1);
        assert!(
            !runtime.device.test_session().has_disk_custody(888),
            "paused 18/82 [02] realtime segment must never earn CustodyReceipt"
        );
        assert!(runtime.device.test_session().request_reclaim_bean_file(888).is_err());

        runtime.device.test_session_mut().begin_offline_pull(888, 40);
        file_head(&mut runtime, 888, 2 * 166);
        plain_slices(&mut runtime, 0, 2);
        runtime.ingest_ble_chunk(&rx(0x0a, &888u32.to_le_bytes()), 1_800_000_004);
        assert!(
            !runtime.device.test_session().has_disk_custody(888),
            "offline pull of paused file 888 must not clear paused state or issue CustodyReceipt"
        );
        assert!(runtime.device.test_session().is_file_paused_on_device(888));

        let dir2 = Sandbox::new();
        let mut rt2 = KoeRuntime::open(&dir2.0).unwrap();
        rt2.device.test_session_mut().set_session_key([0x44; 32]);
        rt2.ingest_ble_chunk(&rx(0x06, &889u32.to_le_bytes()), 1_800_000_010);
        file_head(&mut rt2, 889, u32::MAX);
        plain_slices(&mut rt2, 0, 1);
        let _ = serde_json::from_str::<Value>(
            &rt2.dispatch_json(r#"{"type":"capture_action","action":"pause"}"#, 1_800_000_011),
        )
        .unwrap();
        rt2.ingest_ble_chunk(
            &{
                use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
                let mut f = RX_MAGIC.to_vec();
                f.extend_from_slice(&[1, 0x18, 0x82, 11, 0, 0x02]);
                f.push(ProtocolFrame::checksum(&f));
                f
            },
            1_800_000_011,
        );
        rt2.ingest_ble_chunk(
            &{
                use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
                let mut pkt = RX_MAGIC.to_vec();
                pkt.extend_from_slice(&[0x01, 0x01, 0x01, 0x00, 0x00, 1, 8, 2]);
                pkt.extend_from_slice(b"04.92D3200CAT00000001");
                pkt.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
                pkt.extend_from_slice(&(60u32 * 1024 * 1024).to_le_bytes());
                pkt.push(0);
                pkt.extend_from_slice(b"2.1.0");
                pkt.push(9);
                pkt.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x63, 0x9D, 0, 0, 0, 0, 0, 0]);
                pkt.extend_from_slice(b"1.0.0");
                let total = u16::try_from(pkt.len() + 1).unwrap().to_le_bytes();
                pkt[7] = total[0];
                pkt[8] = total[1];
                pkt.push(ProtocolFrame::checksum(&pkt));
                pkt
            },
            1_800_000_011,
        );
        let _ = serde_json::from_str::<Value>(
            &rt2.dispatch_json(r#"{"type":"capture_action","action":"resume"}"#, 1_800_000_012),
        )
        .unwrap();
        rt2.ingest_ble_chunk(
            &{
                use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
                let mut f = RX_MAGIC.to_vec();
                f.extend_from_slice(&[1, 0x18, 0x82, 11, 0, 0x01]);
                f.push(ProtocolFrame::checksum(&f));
                f
            },
            1_800_000_012,
        );
        plain_slices(&mut rt2, 1, 1);
        rt2.ingest_ble_chunk(
            &{
                use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
                let mut f = RX_MAGIC.to_vec();
                f.extend_from_slice(&[1, 0x18, 0x82, 11, 0, 0x00]);
                f.push(ProtocolFrame::checksum(&f));
                f
            },
            1_800_000_013,
        );
        rt2.ingest_ble_chunk(&rx(0x0a, &889u32.to_le_bytes()), 1_800_000_013);
        assert!(
            rt2.device.test_session().has_disk_custody(889),
            "paused -> resumed -> sealed 18/82 [00] + 1A/0A full buffer must clear stale status=2 and earn custody"
        );
    }

    #[test]
    fn sealed_resumed_suffix_via_direct_1a07_switch_refuses_custody() {
        use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
        let dir = Sandbox::new();
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        rt.device.test_session_mut().set_session_key([0x45; 32]);
        file_head(&mut rt, 890, u32::MAX);
        plain_slices(&mut rt, 0, 2);
        let mut pause = RX_MAGIC.to_vec();
        pause.extend_from_slice(&[1, 0x18, 0x82, 11, 0, 0x02]);
        pause.push(ProtocolFrame::checksum(&pause));
        rt.ingest_ble_chunk(&pause, 1_800_000_020);
        rt.poll_timers(2_000, 1_800_000_022);
        assert!(!rt.device.test_session().has_disk_custody(890));

        let _ = rt.device.test_session_mut().enter_or_resume_realtime_stream_at(890, 2, 1_800_000_023);
        file_head(&mut rt, 890, u32::MAX);
        plain_slices(&mut rt, 2, 2);
        let mut seal = RX_MAGIC.to_vec();
        seal.extend_from_slice(&[1, 0x18, 0x82, 11, 0, 0x00]);
        seal.push(ProtocolFrame::checksum(&seal));
        rt.ingest_ble_chunk(&seal, 1_800_000_024);
        file_head(&mut rt, 891, u32::MAX);
        assert!(
            !rt.device.test_session().has_disk_custody(890),
            "partial resumed suffix [2..4) finalized by direct 1A/07 switch must never earn CustodyReceipt"
        );
        assert!(rt.device.test_session().request_reclaim_bean_file(890).is_err());
    }
}
