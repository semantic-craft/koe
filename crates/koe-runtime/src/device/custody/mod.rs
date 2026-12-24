mod staging;
#[cfg(test)]
mod tests;

use self::staging::{
    compute_staged_ogg_digest, save_raw_reader_opus_slice_range_auto_id,
    save_staged_opus_slice_range, save_staged_raw_decoded_wav, split_offline_all_day_stream,
    DiskBeanPullStaging,
};
use super::{transact_store_record, BeanCaptureStepInfo, DeviceHub};
use koe_client_base::atomic_fs::reject_symlink_path;
use koe_client_services::{
    product_store::{ProductStore, RecordHeader, RecordQuery, VoiceNoteMember, VoiceNoteMembers},
    recording_assets,
};
use koe_engine::commands::is_synced_epoch_file_id;
use koe_engine::hash::{sha256_hex, Sha256};
use koe_engine::models::OfflineFileEntry;
use koe_engine::product::{AllDaySegment, RecordMode, RecordOrigin};
use koe_engine::session::{
    CaptureEvent, CustodyReceipt, OfflinePullStaging, TransferPhaseTag, TRANSFER_ERR_BUFFER_LIMIT,
};
use koe_engine::transport::OPUS_FRAME_BYTES;
use koe_engine::wav::{
    OpusWave, ASR_SAMPLE_RATE, SAFE_WAV_DURATION_MS, WAV_SAMPLE_RATE,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    fs::{self, File},
    io::{self, BufReader, Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
};

const HAS_OPUS: u8 = 1;
const HAS_WAV: u8 = 2;
const FAST_LANE_MAX_DURATION_MS: u32 = 15 * 60 * 1_000;
const MAX_FAST_LANE_STREAK: u8 = 3;
pub(crate) const OFFLINE_ALL_DAY_MIN_DURATION_MS: u64 = 180_000;
const OFFLINE_EAGER_WAV_MAX_DURATION_MS: u64 = 15 * 60 * 1_000;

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
    staging: RefCell<Option<(PathBuf, Arc<DiskBeanPullStaging>)>>,
    fast_lane_streak: Cell<u8>,
    pending_split_saved: RefCell<VecDeque<SavedBeanRecording>>,
    #[cfg(test)]
    disable_disk_staging: Cell<bool>,
    #[cfg(test)]
    scans: Cell<usize>,
    #[cfg(test)]
    stat_checks: Cell<usize>,
}

impl AudioInventoryCache {
    fn ensure_staging(&self, root: &Path) -> Option<Arc<DiskBeanPullStaging>> {
        #[cfg(test)]
        if self.disable_disk_staging.get() {
            self.staging.borrow_mut().take();
            return None;
        }
        if let Some((cached_root, staging)) = self.staging.borrow().as_ref() {
            if cached_root == root {
                return Some(Arc::clone(staging));
            }
        }
        let created = Arc::new(DiskBeanPullStaging::new(root.to_path_buf()));
        *self.staging.borrow_mut() = Some((root.to_path_buf(), Arc::clone(&created)));
        Some(created)
    }

    fn queue_revisions(&self) -> (u64, u64, u8) {
        let staging_rev = self
            .staging
            .borrow()
            .as_ref()
            .map_or(0, |(_, s)| s.revision());
        (
            self.revision.get(),
            staging_rev,
            self.fast_lane_streak.get(),
        )
    }

    #[cfg(test)]
    fn disable_disk_staging_for_test(&self) {
        self.disable_disk_staging.set(true);
    }

    fn select_next_pull_candidate(&self, candidates: &[PullCandidate]) -> Option<(u32, u32)> {
        use std::cmp::Reverse;

        // P1 never spends or waits for a fast-lane turn. Apply fairness only
        // within the winning class, so P3 never jumps ahead of a checkpoint.
        let streak = self.fast_lane_streak.get();
        let prefer_short = streak < MAX_FAST_LANE_STREAK;
        let chosen = candidates.iter().min_by_key(|c| {
            let priority = if c.short_preview {
                1
            } else if c.staged_slices > 0 {
                2
            } else {
                3
            };
            let preferred = c.short_preview || c.is_short() == prefer_short;
            let progress = if priority == 2 && !c.is_short() {
                c.staged_slices
            } else {
                0
            };
            let epoch = is_synced_epoch_file_id(c.file_id).then_some(c.file_id);
            (priority, !preferred, Reverse(progress), Reverse(epoch))
        })?;
        if !chosen.short_preview {
            let long_waiting = chosen.is_short()
                && candidates
                    .iter()
                    .any(|c| !c.is_short() && (c.staged_slices > 0) == (chosen.staged_slices > 0));
            self.fast_lane_streak.set(if long_waiting {
                streak.saturating_add(1)
            } else {
                0
            });
        }
        Some((chosen.file_id, chosen.duration_ms))
    }

    fn pop_pending_split_saved(&self) -> Option<SavedBeanRecording> {
        self.pending_split_saved.borrow_mut().pop_front()
    }

    fn extend_pending_split_saved(&self, items: impl IntoIterator<Item = SavedBeanRecording>) {
        self.pending_split_saved.borrow_mut().extend(items);
    }

    fn pending_split_filenames(&self) -> Vec<String> {
        let queue = self.pending_split_saved.borrow();
        let mut out = Vec::with_capacity(queue.len() * 2);
        for saved in queue.iter() {
            out.push(format!("{}.opus", saved.id));
            out.push(format!("{}.wav", saved.id));
        }
        out
    }

    fn has_pending_split_id(&self, id: &str) -> bool {
        self.pending_split_saved.borrow().iter().any(|s| s.id == id)
    }
    pub(super) fn invalidate(&self) {
        self.cached.borrow_mut().take();
        self.revision.set(self.revision.get().wrapping_add(1));
    }

    fn clear_cached_if_present(&self) {
        if self.cached.borrow_mut().take().is_some() {
            self.revision.set(self.revision.get().wrapping_add(1));
        }
    }

    fn is_cacheable(&self) -> bool {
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
    fn note_stat_check(&self) {
        self.stat_checks.set(self.stat_checks.get() + 1);
    }
}

fn within_cutoff(file_id: u32, cutoff: Option<u64>) -> bool {
    !is_synced_epoch_file_id(file_id) || cutoff.is_none_or(|limit| u64::from(file_id) >= limit)
}

struct PullCandidate {
    file_id: u32,
    duration_ms: u32,
    staged_slices: u32,
    short_preview: bool,
}

impl PullCandidate {
    fn is_short(&self) -> bool {
        self.duration_ms < FAST_LANE_MAX_DURATION_MS
            && u64::from(self.staged_slices) * 20 < u64::from(FAST_LANE_MAX_DURATION_MS)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct AutoPullIdleKey {
    allow_historical_auto_pull: bool,
    catalog_len: usize,
    catalog_hash: u64,
    store_revision: u64,
    evicted_len: usize,
    evicted_hash: u64,
    inventory_revision: u64,
    staging_revision: u64,
    fast_lane_streak: u8,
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
    // None means there is no matching Bean record in the store.
    only_trashed: Option<bool>,
    pub(super) latest_record: Option<&'a RecordHeader>,
}

pub(crate) struct SavedBeanRecording {
    pub(crate) id: String,
    pub(crate) was_trashed: bool,
    pub(crate) should_auto_transcribe: bool,
    pub(crate) reset_live_speech: bool,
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
    pub(super) fn offline_staging_handle(
        &self,
        root: &Path,
    ) -> Option<Arc<dyn OfflinePullStaging>> {
        self.ensure_offline_staging(root)
            .map(|st| st as Arc<dyn OfflinePullStaging>)
    }

    fn ensure_offline_staging(&self, root: &Path) -> Option<Arc<DiskBeanPullStaging>> {
        let Some(staging) = self.audio_inventory_cache.ensure_staging(root) else {
            if self.session.offline_staging().is_some() {
                self.session.set_offline_staging(None);
            }
            return None;
        };
        let as_trait: Arc<dyn OfflinePullStaging> =
            Arc::clone(&staging) as Arc<dyn OfflinePullStaging>;
        let needs_attach = match self.session.offline_staging() {
            Some(cur) => !Arc::ptr_eq(&cur, &as_trait),
            None => true,
        };
        if needs_attach {
            self.session.set_offline_staging(Some(as_trait));
        }
        Some(staging)
    }

    fn is_offline_bean_all_day_segment(record: &RecordHeader) -> bool {
        record.origin() == RecordOrigin::Bean
            && record.is_all_day_grouped()
            && record.id().starts_with("bean-")
            && record
                .all_day_run_id()
                .is_some_and(|run| run.starts_with("bean-day-"))
    }

    fn offline_bean_all_day_batch_key(record: &RecordHeader) -> (String, u64) {
        let prefix = format!("bean-{}-", record.file_id());
        if let Some(rest) = record.id().strip_prefix(&prefix) {
            if let Some((idx_str, hash)) = rest.split_once('-') {
                if hash.len() == 12 {
                    if let Ok(seg_no) = idx_str.parse::<u64>() {
                        if seg_no >= 1 {
                            let run_id = record.all_day_run_id().unwrap_or_default().to_owned();
                            let base_ord = record
                                .all_day_ordinal()
                                .unwrap_or(seg_no)
                                .saturating_sub(seg_no);
                            return (run_id, base_ord);
                        }
                    }
                }
            }
        }
        (format!("single:{}", record.id()), 0)
    }

    fn non_grouped_bean_matches_synced(
        &self,
        root: &Path,
        inventory: Option<&HashMap<String, u8>>,
        record: &RecordHeader,
        file_id: u32,
        file: Option<&OfflineFileEntry>,
    ) -> bool {
        if record.origin() != RecordOrigin::Bean
            || record.is_all_day_grouped()
            || record.file_id() != file_id
            || !self.has_saved_audio_with_inventory(root, inventory, record, file)
        {
            return false;
        }
        if record.is_live() && !is_synced_epoch_file_id(file_id) && record.id().starts_with("bean-") {
            if let Some(f) = file.filter(|f| f.has_duration()) {
                let expected_ms = u64::from(f.duration_ms).max(400);
                if record.duration_ms().abs_diff(expected_ms) >= 1_000 {
                    return false;
                }
            }
        }
        true
    }

    fn grouped_saved_duration_matches(
        file_id: u32,
        grouped_duration_ms: u64,
        file: Option<&OfflineFileEntry>,
    ) -> bool {
        if grouped_duration_ms == 0 {
            return false;
        }
        match file {
            Some(f) => {
                if f.end_time == Some(0) {
                    return false;
                }
                if !f.has_duration() {
                    return true;
                }
                if is_synced_epoch_file_id(file_id) {
                    grouped_duration_ms.saturating_add(980) >= u64::from(f.duration_ms)
                } else {
                    grouped_duration_ms.abs_diff(u64::from(f.duration_ms).max(400)) < 1_000
                }
            }
            None => is_synced_epoch_file_id(file_id),
        }
    }

    fn has_saved_audio(
        root: &Path,
        record: &RecordHeader,
        file: Option<&OfflineFileEntry>,
    ) -> bool {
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
        record.duration_ms() > 0
            && (!id.starts_with("live-")
                || file.is_none_or(|file| {
                    (file.end_time == Some(0) && !is_synced_epoch_file_id(file.file_id))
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
        evicted_bean_file_ids: &BTreeSet<u32>,
        auto_sync_cutoff_epoch_sec: Option<u64>,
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
                    | (u64::from(self.session.has_disk_custody(entry.file_id)) << 33)
                    | (u64::from(within_cutoff(entry.file_id, auto_sync_cutoff_epoch_sec)) << 34),
            );
        }
        let mut evicted_hash = FNV_OFFSET;
        for &fid in evicted_bean_file_ids {
            evicted_hash = fnv_u64(evicted_hash, u64::from(fid));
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
        let (inventory_revision, staging_revision, fast_lane_streak) =
            self.audio_inventory_cache.queue_revisions();
        AutoPullIdleKey {
            allow_historical_auto_pull: self.allow_historical_auto_pull,
            catalog_len,
            catalog_hash,
            store_revision: store.state().revision,
            evicted_len: evicted_bean_file_ids.len(),
            evicted_hash,
            inventory_revision,
            staging_revision,
            fast_lane_streak,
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
        let _ = self.ensure_offline_staging(root);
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

    fn transact_store_batch<T, S: AsRef<str>>(
        store: &mut ProductStore,
        record_ids: &[S],
        note: Option<VoiceNoteMembers>,
        reopen_required: &mut bool,
        change: impl FnOnce(
            &mut koe_engine::product::ProductWorkspace,
        ) -> Result<T, koe_engine::product::ProductError>,
    ) -> Result<T, String> {
        match note {
            Some(note) => store.transact_voice_note(record_ids, note, change),
            None => store.transact_records(record_ids, change),
        }.map_err(|e| {
            if matches!(
                e,
                koe_client_services::product_store::StoreError::CommitUncertain(_)
                    | koe_client_services::product_store::StoreError::Unavailable
            ) {
                *reopen_required = true;
            }
            e.to_string()
        })
    }

    fn has_decodable_part_file(
        part_path: &Path,
        factory: Option<koe_engine::wav::OpusDecoderFactory>,
    ) -> bool {
        if reject_symlink_path(part_path).is_err() {
            return false;
        }
        let Ok(mut file) = File::open(part_path) else {
            return false;
        };
        let mut sample = [0u8; 64 * OPUS_FRAME_BYTES];
        let mut filled = 0usize;
        while filled < sample.len() {
            match file.read(&mut sample[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return false,
            }
        }
        filled >= OPUS_FRAME_BYTES
            && OpusWave::has_decodable_raw_frame(&sample[..filled], WAV_SAMPLE_RATE, factory)
    }

    fn ogg_opus_exceeds_riff_wav_ceiling(root: &Path, id: &str) -> bool {
        let Ok(opus_path) = recording_assets::opus_path(root, id) else {
            return false;
        };
        if reject_symlink_path(&opus_path).is_err() {
            return false;
        }
        let Ok(mut file) = File::open(&opus_path) else {
            return false;
        };
        let Ok(meta) = file.metadata() else {
            return false;
        };
        if !meta.is_file() || meta.len() < 27 {
            return false;
        }
        let tail_len = meta.len().min(65_536) as usize;
        if file.seek(SeekFrom::End(-(tail_len as i64))).is_err() {
            return false;
        }
        let mut tail = vec![0u8; tail_len];
        if file.read_exact(&mut tail).is_err() {
            return false;
        }
        let max_riff_pcm_bytes = u64::from(u32::MAX - 36);
        for pos in (0..=tail.len() - 27).rev() {
            if &tail[pos..pos + 5] == b"OggS\x00" {
                let nsegs = tail[pos + 26] as usize;
                if pos + 27 + nsegs <= tail.len() {
                    let mut granule_bytes = [0u8; 8];
                    granule_bytes.copy_from_slice(&tail[pos + 6..pos + 14]);
                    let granule_48k = u64::from_le_bytes(granule_bytes);
                    if granule_48k != u64::MAX {
                        return granule_48k.saturating_mul(2) > max_riff_pcm_bytes;
                    }
                }
            }
        }
        false
    }

    pub(crate) fn ensure_opus_preview(
        &self,
        root: &Path,
        id: &str,
        marks_ms: &[u64],
    ) -> Result<bool, String> {
        if recording_assets::audio_path(root, id).is_ok_and(|p| !p.exists())
            && Self::ogg_opus_exceeds_riff_wav_ceiling(root, id)
        {
            return Ok(false);
        }
        recording_assets::ensure_opus_wav_preview(root, id, marks_ms, self.decoder_factory())
    }

    pub(crate) fn decode_transcription_pcm(
        &self,
        root: &Path,
        asset_id: &str,
    ) -> Result<Vec<u8>, String> {
        recording_assets::transcription_pcm_with_decoder(root, asset_id, self.decoder_factory())
    }

    pub(crate) fn needs_windowed_transcription(
        &self,
        root: &Path,
        asset_id: &str,
        duration_ms: u64,
    ) -> bool {
        let window_ms = self.effective_transcription_window_ms();
        if let Ok(path) = recording_assets::audio_path(root, asset_id) {
            if path.is_file() {
                return File::open(path)
                    .and_then(|mut file| {
                        let len = file.metadata()?.len();
                        koe_engine::wav::pcm_wave_duration(&mut file, len)
                    })
                    .map_or(true, |ms| ms > window_ms);
            }
        }
        duration_ms > window_ms
            && recording_assets::opus_path(root, asset_id).is_ok_and(|p| p.is_file())
    }

    pub(crate) fn decode_transcription_window(
        &self,
        root: &Path,
        asset_id: &str,
        start_ms: u64,
        max_duration_ms: u64,
    ) -> Result<(Vec<u8>, bool), String> {
        let read_err = |e: io::Error| format!("无法读取录音：{e}");
        let path = recording_assets::audio_path(root, asset_id)?;
        if path.is_file() {
            reject_symlink_path(&path).map_err(read_err)?;
            let mut file = File::open(path).map_err(read_err)?;
            let len = file.metadata().map_err(read_err)?.len();
            return koe_engine::wav::pcm16_wave_asr_window(
                &mut file,
                len,
                start_ms,
                max_duration_ms,
            )
            .map_err(read_err);
        }
        let opus = recording_assets::opus_path(root, asset_id)?;
        reject_symlink_path(&opus).map_err(read_err)?;
        let opus_file = File::open(&opus).map_err(read_err)?;
        if !opus_file.metadata().map_err(read_err)?.is_file() {
            return Err("原始录音不是常规文件".into());
        }
        let mut reader = BufReader::with_capacity(64 * 1024, opus_file);
        OpusWave::decode_ogg_opus_window_to_pcm16(
            &mut reader,
            ASR_SAMPLE_RATE,
            start_ms,
            max_duration_ms,
            self.decoder_factory(),
        )
        .map_err(|e| format!("无法解码原始录音：{e}"))
    }

    pub(super) fn bean_trashed_count(store: &ProductStore, fid: u32) -> usize {
        if !store.state().has_trashed_records {
            return 0;
        }
        store
            .query_headers(RecordQuery::All)
            .into_iter()
            .filter(|r| r.origin() == RecordOrigin::Bean && r.file_id() == fid && r.is_trashed())
            .count()
    }

    pub(crate) fn cancel_manual_pulls(&mut self, file_ids: &BTreeSet<u32>) {
        if file_ids.is_empty() {
            return;
        }
        self.manual_pull_durations
            .retain(|fid, _| !file_ids.contains(fid));
        self.manual_pull_known_trashed
            .retain(|fid, _| !file_ids.contains(fid));
        self.manual_pull_queue
            .retain(|fid| self.manual_pull_durations.contains_key(fid));
        self.auto_pull_idle_key = None;
    }

    pub(crate) fn discard_purged_pulls(&mut self, store: &ProductStore) {
        self.manual_pull_durations
            .retain(|&fid, _| !store.state().is_bean_file_purged(fid));
        self.manual_pull_known_trashed
            .retain(|fid, _| self.manual_pull_durations.contains_key(fid));
        self.manual_pull_queue
            .retain(|fid| self.manual_pull_durations.contains_key(fid));
    }

    pub(crate) fn retain_custody_receipts(&mut self, purged_bean_ids: &BTreeSet<u32>) {
        if !purged_bean_ids.is_empty() {
            self.auto_pull_idle_key = None;
            self.session
                .retain_custody_receipts(|fid| !purged_bean_ids.contains(&fid));
        }
    }

    pub(crate) fn active_finalized_audio_filenames(&self) -> Vec<String> {
        let mut files = self.audio_inventory_cache.pending_split_filenames();
        files.reserve(self.finalized.len() * 2);
        for finalized in &self.finalized {
            if !finalized.ogg_opus_bytes.is_empty() {
                let digest = sha256_hex(&finalized.ogg_opus_bytes);
                let id = format!("bean-{}-{}", finalized.entry.id, &digest[..16]);
                files.push(format!("{id}.wav"));
                files.push(format!("{id}.opus"));
            }
        }
        files
    }

    pub(crate) fn is_record_in_flight(&self, id: &str, bean_file_id: Option<u32>) -> bool {
        if self.audio_inventory_cache.has_pending_split_id(id) {
            return true;
        }
        if let Some((fid_str, suffix)) = id.strip_prefix("bean-").and_then(|s| s.split_once('-')) {
            if suffix.len() == 16 {
                if let Ok(fid) = fid_str.parse::<u32>() {
                    if self.finalized.iter().any(|r| {
                        r.entry.id == fid
                            && !r.ogg_opus_bytes.is_empty()
                            && &sha256_hex(&r.ogg_opus_bytes)[..16] == suffix
                    }) {
                        return true;
                    }
                }
            }
        }
        bean_file_id.is_some_and(|fid| {
            self.session.is_file_in_flight(fid) || self.finalized.iter().any(|r| r.entry.id == fid)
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
                    self.captures.push_back(CaptureEvent::Finished {
                        file_id,
                        saved: true,
                    });
                    if !tail.is_empty() {
                        self.captures.push_back(CaptureEvent::Audio {
                            file_id,
                            pcm16: tail,
                        });
                    }
                }
            }
        }
        self.captures.len()
    }

    // A generated task can cite a preview and pin its incomplete text.
    // Wait for this recording's catalog check and transfer before batch work.
    pub(crate) fn awaiting_bean_original(&self, store: &ProductStore, id: &str) -> bool {
        let Some(record) = store.record_header(id).filter(|_| id.starts_with("live-")) else {
            return false;
        };
        let fid = record.file_id();
        if record.origin() != RecordOrigin::Bean
            || !is_synced_epoch_file_id(fid)
            || record.is_all_day_grouped()
            || record.is_trashed()
            || store.state().is_bean_file_purged(fid)
        {
            return false;
        }
        let recovering = self.resume_after_disconnect
            && store.state().ble_auto_connect
            && !self.explicitly_disconnected;
        if !self.is_connected() && !recovering {
            return false;
        }
        if self.session.is_file_in_flight(fid) {
            return true;
        }
        if self.session.has_disk_custody(fid) {
            return false;
        }
        // A manual pull may temporarily own the link while this preview still needs its original,
        // unless the active offline pull stalled locally on disk staging without a link reset.
        let stalled_locally = self.session.is_offline_pull_suspended()
            && !self.resume_after_disconnect
            && !self.session.offline_reconnect_pending();
        if stalled_locally {
            return false;
        }
        self.session.is_catalog_loading()
            || (!record.is_archived()
                && self.session.transfer.phase != TransferPhaseTag::Failed
                && (!self.auto_pull_attempted.contains(&fid) || self.manual_pull_queue.contains(&fid))
                && self.session.iter_catalog().any(|file| {
                    file.file_id == fid && u64::from(file.duration_ms) > record.duration_ms()
                }))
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
                && (self.session.is_catalog_loading() || self.catalog_can_salvage(file_id)))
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
                    .unsaved_bean_capture_record_id(
                        root,
                        store,
                        active,
                        targets,
                        recording.entry.id,
                    )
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
        let _ = self.ensure_offline_staging(root);
        if file_id == 0 {
            return None;
        }
        if let Some(id) = active.get(&file_id) {
            return Some(id.clone());
        }
        if let Some((_, id)) = targets.iter().find(|(fid, _)| *fid == file_id) {
            return Some(id.clone());
        }
        let file = if is_synced_epoch_file_id(file_id) {
            self.session
                .iter_catalog()
                .find(|file| file.file_id == file_id)
        } else {
            None
        };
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

    pub(super) fn is_device_file_synced(
        &self,
        root: &Path,
        store: &ProductStore,
        file_id: u32,
    ) -> bool {
        let _ = self.ensure_offline_staging(root);
        if file_id == 0 {
            return false;
        }
        if self.session.has_disk_custody(file_id) {
            return true;
        }
        let queued = self
            .manual_pull_durations
            .get(&file_id)
            .map(|&duration_ms| OfflineFileEntry {
                file_id,
                duration_ms,
                end_time: None,
            });
        let file = self
            .session
            .iter_catalog()
            .find(|file| file.file_id == file_id)
            .or(queued.as_ref());
        let inventory = self.audio_inventory(root);
        let mut grouped_batches: HashMap<(String, u64), u64> = HashMap::new();
        for record in store.query_headers(RecordQuery::All) {
            if self.non_grouped_bean_matches_synced(
                root,
                inventory.as_deref(),
                record,
                file_id,
                file,
            ) {
                return true;
            }
            if Self::is_offline_bean_all_day_segment(record)
                && record.file_id() == file_id
                && self.has_saved_audio_with_inventory(root, inventory.as_deref(), record, None)
            {
                let batch_key = Self::offline_bean_all_day_batch_key(record);
                let total = grouped_batches.entry(batch_key).or_insert(0);
                *total = total.saturating_add(record.duration_ms());
            }
        }
        grouped_batches
            .values()
            .any(|&ms| Self::grouped_saved_duration_matches(file_id, ms, file))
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
        let _ = self.ensure_offline_staging(root);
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
                        only_trashed: None,
                        latest_record: None,
                    },
                )
            })
            .collect();
        if index.is_empty() {
            return (index, None);
        }
        let audio_inventory = self.audio_inventory(root);
        let mut grouped_durations: HashMap<u32, HashMap<(String, u64), u64>> = HashMap::new();
        for record in store.query_headers(RecordQuery::All) {
            if record.origin() != RecordOrigin::Bean {
                continue;
            }
            let Some(entry) = index.get_mut(&record.file_id()) else {
                continue;
            };
            entry.only_trashed = Some(entry.only_trashed.unwrap_or(true) && record.is_trashed());
            if record.is_all_day_grouped() {
                if Self::is_offline_bean_all_day_segment(record)
                    && self.has_saved_audio_with_inventory(
                        root,
                        audio_inventory.as_deref(),
                        record,
                        None,
                    )
                {
                    let batch_key = Self::offline_bean_all_day_batch_key(record);
                    let total = grouped_durations
                        .entry(record.file_id())
                        .or_default()
                        .entry(batch_key)
                        .or_insert(0);
                    *total = total.saturating_add(record.duration_ms());
                    if record.is_live()
                        && entry.latest_record.is_none_or(|latest: &RecordHeader| {
                            (
                                latest.created_at_epoch_sec(),
                                latest.all_day_ordinal().unwrap_or(0),
                            ) <= (
                                record.created_at_epoch_sec(),
                                record.all_day_ordinal().unwrap_or(0),
                            )
                        })
                    {
                        entry.latest_record = Some(record);
                    }
                }
                continue;
            }
            let record_synced = self.non_grouped_bean_matches_synced(
                root,
                audio_inventory.as_deref(),
                record,
                entry.file.file_id,
                Some(entry.file),
            );
            entry.synced = entry.synced || record_synced;
            if record.is_live()
                && entry.latest_record.is_none_or(|latest: &RecordHeader| {
                    latest.created_at_epoch_sec() <= record.created_at_epoch_sec()
                })
            {
                entry.latest_record = Some(record);
            }
        }
        for (fid, batches) in grouped_durations {
            if let Some(entry) = index.get_mut(&fid) {
                entry.synced = entry.synced
                    || batches
                        .values()
                        .any(|&ms| Self::grouped_saved_duration_matches(fid, ms, Some(entry.file)));
            }
        }
        (index, audio_inventory)
    }

    fn clear_suspended_pull(&mut self) {
        if let Some(previous) = self.session.clear_suspended_offline_pull() {
            self.auto_pull_attempted.remove(&previous);
            self.auto_pull_idle_key = None;
            self.active_pull_is_manual = false;
            self.resume_after_disconnect = false;
            self.preempting = false;
        }
    }

    fn resume_suspended_pull(&mut self) -> bool {
        let Some(frame) = self.session.resume_offline_pull() else {
            return false;
        };
        self.resume_after_disconnect = false;
        self.preempting = false;
        self.outbound.push(frame);
        self.auto_pull_idle_key = None;
        true
    }

    fn start_queued_pull(&mut self, root: &Path, store: &ProductStore, now: u64) -> bool {
        while let Some(fid) = self.manual_pull_queue.pop_front() {
            let known_trashed = self.manual_pull_known_trashed.remove(&fid).unwrap_or(0);
            let newly_trashed = Self::bean_trashed_count(store, fid) > known_trashed;
            let skip = store.state().is_bean_file_purged(fid)
                || newly_trashed
                || self.is_device_file_synced(root, store, fid);
            let Some(duration_ms) = self.manual_pull_durations.remove(&fid) else {
                continue;
            };
            if !skip {
                self.clear_suspended_pull();
                self.begin_manual_pull(fid, duration_ms, now);
                return true;
            }
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn maybe_start_auto_offline_pull(
        &mut self,
        root: &Path,
        store: &ProductStore,
        evicted_bean_file_ids: &BTreeSet<u32>,
        auto_sync_cutoff_epoch_sec: Option<u64>,
        quitting: bool,
        queues: (&BTreeMap<u32, String>, &VecDeque<(u32, String)>),
        now: u64,
    ) -> (bool, Option<String>) {
        let (active, targets) = queues;
        let staging = self.ensure_offline_staging(root);
        let status = self.session.status();
        if !status.authenticated
            || self.realtime_busy()
            || self.session.offline_reconnect_pending()
            || !self.finalized.is_empty()
        {
            return (false, None);
        }

        let pulling = self.session.is_pulling_offline();
        let suspended = self.session.is_offline_pull_suspended();
        // A failed staging write can also suspend a pull. Never send a new
        // request on that same link, even when there is a manual item waiting.
        if suspended && !self.resume_after_disconnect {
            return (false, None);
        }
        // The interrupted manual head still owns its duration and checkpoint, even at offset zero.
        if suspended && self.active_pull_is_manual {
            return (self.resume_suspended_pull(), None);
        }
        // P0 uses the duration captured at click time, even before catalog page one.
        if !pulling && !quitting && self.start_queued_pull(root, store, now) {
            return (true, None);
        }

        let transfer = self.session.transfer;
        let skip_oversized = !quitting
            && transfer.phase == TransferPhaseTag::Failed
            && transfer.error_code == TRANSFER_ERR_BUFFER_LIMIT
            && self.auto_pull_attempted.contains(&transfer.file_id);
        if pulling {
            // Catalog updates invalidate the key in accept(). Appending slices
            // must not scan the whole library on every BLE notification.
            if self.active_pull_is_manual
                || !self.session.reconnect_on_busy
                || !store.state().ble_auto_connect
                || self.auto_pull_idle_key.is_some_and(|key| {
                    key.transfer_file_id == transfer.file_id
                        && key.store_revision == store.state().revision
                        && key.quitting == quitting
                })
            {
                return (false, None);
            }
        } else if !suspended
            && (status.has_pending_transfer_or_subscribe
                || self.session.is_catalog_loading()
                || (transfer.phase != TransferPhaseTag::Idle && !skip_oversized))
        {
            return (false, None);
        }
        if !suspended && self.session.iter_catalog().next().is_none() {
            self.allow_historical_auto_pull = false;
            return (false, None);
        }
        let idle_key = |hub: &Self| {
            hub.auto_pull_idle_key(
                store,
                evicted_bean_file_ids,
                auto_sync_cutoff_epoch_sec,
                quitting,
                active,
                targets,
            )
        };
        let key = idle_key(self);
        if !suspended && self.auto_pull_idle_key == Some(key) {
            return (false, None);
        }
        #[cfg(test)]
        self.auto_pull_evals.set(self.auto_pull_evals.get() + 1);
        let (index, inventory) = self.catalog_record_index_with_inventory(root, store);

        // D3200 acknowledges Stop as pause (18/82 02) and may retain end_time=0.
        // Only a known saved preview can override that open-file guard.
        let short_preview = |entry: &OfflineFileEntry| {
            is_synced_epoch_file_id(entry.file_id)
                && !active.contains_key(&entry.file_id)
                && index
                    .get(&entry.file_id)
                    .and_then(|c| c.latest_record)
                    .is_some_and(|r| {
                        r.id().starts_with("live-")
                            && !r.is_archived()
                            && !r.is_all_day_grouped()
                            && r.duration_ms() < u64::from(entry.duration_ms)
                            && self.has_saved_audio_with_inventory(
                                root,
                                inventory.as_deref(),
                                r,
                                None,
                            )
                    })
        };
        let in_flight = self.session.active_offline_file_id();
        let protected = self.active_pull_is_manual
            || in_flight
                .and_then(|fid| index.get(&fid))
                .is_some_and(|c| short_preview(c.file));
        let mut candidates = Vec::new();
        let mut staged_ids = None;
        for entry in self.session.iter_catalog() {
            let file_id = entry.file_id;
            if Some(file_id) == in_flight
                || self.auto_pull_attempted.contains(&file_id)
                || store.state().is_bean_file_purged(file_id)
                || evicted_bean_file_ids.contains(&file_id)
                || index
                    .get(&file_id)
                    .is_some_and(|c| c.synced || c.only_trashed == Some(true))
            {
                continue;
            }
            let short_preview = short_preview(entry);
            if (in_flight.is_some() && (protected || !short_preview))
                || (!short_preview
                    && (entry.end_time == Some(0)
                        || self.session.is_file_paused_on_device(file_id)))
                || (quitting
                    && self
                        .unsaved_bean_capture_record_id_with_inventory(
                            root,
                            inventory.as_deref(),
                            store,
                            active,
                            targets,
                            file_id,
                        )
                        .is_none())
            {
                continue;
            }
            let expired = !self.allow_historical_auto_pull
                && !quitting
                && !short_preview
                && !within_cutoff(file_id, auto_sync_cutoff_epoch_sec);
            if expired {
                // One directory listing avoids probing every old recording for a checkpoint.
                let ids = staged_ids.get_or_insert_with(|| {
                    staging.as_ref().map_or_else(BTreeSet::new, |s| s.part_ids())
                });
                if !ids.contains(&file_id) {
                    continue;
                }
            }
            let staged_slices = staging
                .as_ref()
                .and_then(|s| s.load(file_id).ok().flatten())
                .map_or(0, |m| m.received_slices);
            if expired && staged_slices == 0 {
                continue;
            }
            candidates.push(PullCandidate {
                file_id,
                duration_ms: entry.duration_ms,
                staged_slices,
                short_preview,
            });
        }

        if pulling {
            if !candidates.is_empty() {
                return (self.preempt_background_pull(), None);
            }
            self.auto_pull_idle_key = Some(key);
            return (false, None);
        }
        if let Some((file_id, duration_ms)) = self
            .audio_inventory_cache
            .select_next_pull_candidate(&candidates)
        {
            self.clear_suspended_pull();
            self.auto_pull_idle_key = None;
            let skip_error = skip_oversized
                .then(|| format!("录音豆文件 {} 超过单档缓冲上限，已跳过", transfer.file_id));
            self.auto_pull_attempted.insert(file_id);
            let frame = self
                .session
                .begin_offline_pull_at(file_id, duration_ms, now);
            self.outbound.push(frame);
            return (true, skip_error);
        }
        if suspended {
            return (self.resume_suspended_pull(), None);
        }
        self.allow_historical_auto_pull = false;
        if inventory.is_some() && self.audio_inventory_cache.is_cacheable() {
            self.auto_pull_idle_key = Some(idle_key(self));
        } else {
            self.auto_pull_idle_key = None;
        }
        (false, None)
    }

    pub(crate) fn save_next_device_recording(
        &mut self,
        ctx: SaveRecordingContext<'_>,
    ) -> SaveRecordingResult {
        let staging = self.ensure_offline_staging(ctx.root);
        if let Some(queued_split) = self.audio_inventory_cache.pop_pending_split_saved() {
            return SaveRecordingResult {
                saved: Ok(Some(queued_split)),
                storage_dirty: false,
                reopen_required: false,
            };
        }
        let mut storage_dirty = false;
        let mut reopen_required = false;
        let saved = (|| -> Result<Option<SavedBeanRecording>, String> {
            if self.finalized.is_empty() {
                return Ok(None);
            }
            let is_realtime = self.finalized[0].is_realtime;
            let is_disk_staged = self.finalized[0].is_disk_staged();
            let entry = self.finalized[0].entry.clone();
            let is_complete = self.finalized[0].is_complete;
            let base_slice_offset = self.finalized[0].base_slice_offset;
            // A live stream may join after the first syllable. A finite original
            // belongs to that same capture even if the catalog has not arrived.
            let original_target = (!is_realtime
                && base_slice_offset == 0
                && is_synced_epoch_file_id(entry.id))
                .then(|| {
                    ctx.store
                        .query_headers(RecordQuery::Live)
                        .into_iter()
                        .find(|r| {
                            r.origin() == RecordOrigin::Bean
                                && r.file_id() == entry.id
                                && r.id().starts_with("live-")
                                && !r.id().contains("-retry-")
                                && !r.is_all_day_grouped()
                                && !r.is_archived()
                                && Self::has_saved_audio(ctx.root, r, None)
                        })
                })
                .flatten();
            let capture_id = if let Some(target) = original_target {
                Some(target.id().to_owned())
            } else if is_realtime {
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
            let factory = self.session.decoder_factory();

            let offline_min_ms = self.effective_offline_all_day_min_duration_ms();
            let offline_vad_cfg = self.effective_offline_all_day_vad_config();
            // A transfer owns its source timeline. The all-day run below is a
            // legacy storage index, never evidence that two pulls belong together.
            let batch_id = format!("bean-offline-{}", entry.id);
            let previous = ctx.store.voice_note_for_batch(&batch_id);
            if !is_realtime
                && capture_id.is_none()
                && (entry.duration_ms >= offline_min_ms || previous.is_some())
            {
                let (mut segments, any_decoded) = if is_disk_staged {
                    let Some(st) = staging.as_ref() else {
                        return Err("缺少离线录音暂存目录".into());
                    };
                    let total_slices = entry.byte_count / (OPUS_FRAME_BYTES as u32);
                    let mut reader = st.open_part_reader(entry.id)?;
                    split_offline_all_day_stream(&mut reader, total_slices, factory, offline_vad_cfg)?
                } else {
                    let raw = &self.finalized[0].raw_opus_frames;
                    let total_slices =
                        u32::try_from(raw.len() / OPUS_FRAME_BYTES).unwrap_or(u32::MAX);
                    let mut cursor = Cursor::new(raw.as_slice());
                    split_offline_all_day_stream(&mut cursor, total_slices, factory, offline_vad_cfg)?
                };

                let source_ms = |slice: u32| (u64::from(base_slice_offset) + u64::from(slice)) * 20;
                let source_end = source_ms(segments.last().map_or(0, |&(_, end)| end));
                let source_duration_ms = if is_complete { source_end } else { source_end.max(entry.duration_ms) };
                const CONFLICT: &str = "同编号录音与已保存的原音不符，请核对来源，暂不删除设备原音";
                if let Some(note) = previous {
                    if note.source_duration_ms != source_duration_ms {
                        return Err(CONFLICT.into());
                    }
                    // Reusing the original cuts keeps content IDs, edits and pending
                    // work stable across decoder/VAD upgrades. Recover omitted ranges
                    // only when the retained members still match the new audio below.
                    let mut cuts = vec![0];
                    for m in &note.members {
                        for ms in [m.start_ms, m.end_ms] {
                            if ms < source_ms(0) || ms > source_end || ms % 20 != 0 {
                                return Err(CONFLICT.into());
                            }
                            let frame = u32::try_from((ms - source_ms(0)) / 20).map_err(|_| CONFLICT)?;
                            if cuts.last() != Some(&frame) {
                                cuts.push(frame);
                            }
                        }
                    }
                    let end = segments.last().map_or(0, |&(_, end)| end);
                    if cuts.last() != Some(&end) {
                        cuts.push(end);
                    }
                    segments = cuts.windows(2).map(|pair| (pair[0], pair[1])).collect();
                }
                let total_segments = segments.len();
                let eager_wav = entry.duration_ms < OFFLINE_EAGER_WAV_MAX_DURATION_MS;
                let date_tag = crate::observability::env::local_date_with_offset(
                    entry.created_at_epoch_sec,
                    None,
                )
                .map(|d| d.format("%Y%m%d").to_string())
                .unwrap_or_else(|| "unknown".into());
                let run_id = format!("bean-day-{date_tag}");
                let base_ordinal = ctx
                    .store
                    .query_headers(RecordQuery::All)
                    .into_iter()
                    .filter_map(|r| r.all_day_ordinal_in_run(&run_id))
                    .max()
                    .unwrap_or(0);

                struct PreparedAllDaySegment {
                    id: String,
                    title: String,
                    ordinal: u64,
                    created_at_epoch_sec: u64,
                    duration_ms: u64,
                    marks_ms: Vec<u64>,
                    has_audio: bool,
                    was_trashed: bool,
                    was_grouped: bool,
                    is_new: bool,
                }

                let mut prepared = Vec::with_capacity(total_segments);
                let mut created_files: Vec<PathBuf> = Vec::with_capacity(total_segments * 2);
                let mut total_byte_count = 0u32;
                let mut combined_sha = Sha256::new();

                let mut next_new_ordinal = base_ordinal;
                let stage_result = (|| -> Result<(), String> {
                    for (idx, &(s_start, s_end)) in segments.iter().enumerate() {
                        let seg_duration_ms = (u64::from(s_end - s_start) * 20).max(400);
                        let start_ms = source_ms(s_start);
                        let end_ms = source_ms(s_end);
                        let is_last = idx + 1 == total_segments;
                        let seg_marks_ms: Vec<u64> = entry
                            .marks_ms
                            .iter()
                            .copied()
                            .filter(|&m| m >= start_ms && (m < end_ms || (is_last && m == end_ms)))
                            .map(|m| m - start_ms)
                            .collect();

                        let (seg_id, seg_bytes, seg_digest, created) = if is_disk_staged {
                            let Some(st) = staging.as_ref() else {
                                return Err("缺少离线录音暂存目录".into());
                            };
                            let mut reader = st.open_part_reader(entry.id)?;
                            save_raw_reader_opus_slice_range_auto_id(
                                ctx.root,
                                entry.id,
                                idx,
                                total_segments,
                                &mut reader,
                                s_start,
                                s_end,
                            )?
                        } else {
                            let mut cursor =
                                Cursor::new(self.finalized[0].raw_opus_frames.as_slice());
                            save_raw_reader_opus_slice_range_auto_id(
                                ctx.root,
                                entry.id,
                                idx,
                                total_segments,
                                &mut cursor,
                                s_start,
                                s_end,
                            )?
                        };
                        storage_dirty = true;
                        if created {
                            created_files.push(recording_assets::opus_path(ctx.root, &seg_id)?);
                        }
                        if previous.and_then(|n| n.member_at_ms(start_ms)).is_some_and(|m| {
                            m.record_id != seg_id || m.start_ms != start_ms || m.end_ms != end_ms
                        }) {
                            return Err(CONFLICT.into());
                        }
                        let seg_has_audio = if eager_wav {
                            let created_wav = recording_assets::ensure_opus_wav_preview(
                                ctx.root,
                                &seg_id,
                                &seg_marks_ms,
                                factory,
                            )?;
                            if created_wav {
                                if let Ok(wav_p) = recording_assets::audio_path(ctx.root, &seg_id) {
                                    created_files.push(wav_p);
                                }
                            }
                            created_wav
                                || recording_assets::audio_path(ctx.root, &seg_id)
                                    .is_ok_and(|p| p.is_file())
                                || any_decoded
                        } else {
                            any_decoded
                        };

                        total_byte_count = total_byte_count.saturating_add(seg_bytes);
                        combined_sha.update(seg_digest.as_bytes());
                        let existing = ctx.store.record_header(&seg_id);
                        let is_new = existing.is_none();
                        let was_trashed = existing.is_some_and(RecordHeader::is_trashed);
                        let was_grouped = existing.is_some_and(RecordHeader::is_all_day_grouped);
                        let ordinal = existing
                            .and_then(|r| r.all_day_ordinal_in_run(&run_id))
                            .unwrap_or_else(|| {
                                next_new_ordinal += 1;
                                next_new_ordinal
                            });
                        let title = if total_segments == 1 {
                            format!("录音 {}", entry.id)
                        } else {
                            format!("录音 {} · 第 {} 段", entry.id, idx + 1)
                        };
                        prepared.push(PreparedAllDaySegment {
                            id: seg_id,
                            title,
                            ordinal,
                            created_at_epoch_sec: entry
                                .created_at_epoch_sec
                                .saturating_add(start_ms / 1_000),
                            duration_ms: seg_duration_ms,
                            marks_ms: seg_marks_ms,
                            has_audio: seg_has_audio,
                            was_trashed,
                            was_grouped,
                            is_new,
                        });
                    }
                    Ok(())
                })();

                if let Err(err) = stage_result {
                    for p in created_files {
                        let _ = fs::remove_file(p);
                    }
                    return Err(err);
                }

                let record_ids: Vec<&str> = prepared.iter().map(|seg| seg.id.as_str()).collect();
                let replay = previous.is_some();
                // Even a single complete cut needs a note to distinguish it
                // from an explicit all-day capture in the legacy storage index.
                let complete_file = is_complete && base_slice_offset == 0;
                let note = (complete_file || total_segments > 1 || replay).then(|| {
                    let members = prepared.iter().zip(&segments).map(|(segment, &(start, end))| VoiceNoteMember {
                        record_id: segment.id.clone(),
                        start_ms: source_ms(start),
                        end_ms: source_ms(end),
                        file_offset_ms: 0,
                    }).collect();
                    let marks = previous.map_or_else(|| entry.marks_ms.clone(), |n| n.marks_ms.clone());
                    VoiceNoteMembers::new(batch_id, source_duration_ms, members, marks)
                });
                if let Err(err) = Self::transact_store_batch(
                    ctx.store,
                    &record_ids,
                    note,
                    &mut reopen_required,
                    |w| {
                    for seg in &prepared {
                        let group = AllDaySegment {
                            run_id: run_id.clone(),
                            ordinal: seg.ordinal,
                        };
                        w.insert_record(
                            seg.id.clone(),
                            seg.title.clone(),
                            RecordOrigin::Bean,
                            entry.id,
                            seg.created_at_epoch_sec,
                            seg.duration_ms,
                        )?;
                        if w.record(&seg.id).is_some_and(|r| r.is_trashed()) {
                            w.restore_record(&seg.id)?;
                        }
                        if replay && !seg.is_new {
                            continue;
                        }
                        if !seg.was_grouped {
                            w.group_all_day(&seg.id, group)?;
                        }
                        w.set_record_mode(&seg.id, RecordMode::AllDay)?;
                        w.finish_capture(&seg.id, seg.duration_ms, &seg.marks_ms)?;
                    }
                    Ok(())
                }) {
                    if !reopen_required {
                        for p in created_files {
                            let _ = fs::remove_file(p);
                        }
                    }
                    return Err(err);
                }
                let mut saved_items = VecDeque::with_capacity(prepared.len());
                for seg in prepared {
                    saved_items.push_back(SavedBeanRecording {
                        id: seg.id,
                        was_trashed: seg.was_trashed,
                        reset_live_speech: false,
                        should_auto_transcribe: seg.has_audio && seg.is_new,
                        notice: if seg.has_audio {
                            "录音已取回并保存"
                        } else {
                            "原始录音已保留，音频解码失败，暂时无法播放或转写"
                        },
                    });
                }

                let receipt_digest = combined_sha.finalize_hex();
                if is_complete
                    && base_slice_offset == 0
                    && !self.session.is_file_paused_on_device(entry.id)
                    && !self.session.is_device_recording_paused()
                {
                    self.session.confirm_disk_custody(CustodyReceipt {
                        file_id: entry.id,
                        byte_count: total_byte_count,
                        sha256_hex: receipt_digest,
                        fsynced_at_epoch_sec: ctx.now,
                    });
                }
                if is_disk_staged {
                    if let Some(st) = staging.as_ref() {
                        let _ = st.discard(entry.id);
                    }
                }
                self.auto_pull_idle_key = None;
                self.finalized.remove(0);
                let first = saved_items.pop_front();
                self.audio_inventory_cache
                    .extend_pending_split_saved(saved_items);
                return Ok(first);
            }

            let (byte_count, digest) = if is_disk_staged {
                let Some(st) = staging.as_ref() else {
                    return Err("缺少离线录音暂存目录".into());
                };
                let total_slices = entry.byte_count / (OPUS_FRAME_BYTES as u32);
                compute_staged_ogg_digest(&st.part_path(entry.id), 0, total_slices)?
            } else {
                let ogg = &self.finalized[0].ogg_opus_bytes;
                (ogg.len() as u32, sha256_hex(ogg))
            };
            let id = capture_id
                .clone()
                .unwrap_or_else(|| format!("bean-{}-{}", entry.id, &digest[..16]));
            let saved_record = ctx.store.record_header(&id);
            let is_new = saved_record.is_none();
            let repairing = original_target.is_some_and(|r| r.duration_ms() < entry.duration_ms);
            let reused_audio = if original_target.is_some() && !repairing {
                // Never shorten an existing recording or schedule another transcription.
                Some(true)
            } else if !is_disk_staged
                && base_slice_offset > 0
                && saved_record.is_some_and(|r| r.duration_ms() > 0)
            {
                let recording = &self.finalized[0];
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
                let preview_id = if repairing {
                    format!("{id}-{}", &digest[..16])
                } else {
                    id.clone()
                };
                let exceeds_wav_limit = entry.duration_ms >= SAFE_WAV_DURATION_MS;
                let (decoded, has_cold_opus, opus_result) = if is_disk_staged {
                    let Some(st) = staging.as_ref() else {
                        return Err("缺少离线录音暂存目录".into());
                    };
                    let part_path = st.part_path(entry.id);
                    let total_slices = entry.byte_count / (OPUS_FRAME_BYTES as u32);
                    let decoded = if exceeds_wav_limit {
                        false
                    } else {
                        save_staged_raw_decoded_wav(
                            ctx.root,
                            &preview_id,
                            &part_path,
                            &entry.marks_ms,
                            factory,
                        )?
                    };
                    let cold_ok = !decoded && exceeds_wav_limit && Self::has_decodable_part_file(&part_path, factory);
                    if repairing && !decoded && !cold_ok {
                        return Err("取回的原音无法解码，已保留实时录音".into());
                    }
                    let opus_res =
                        save_staged_opus_slice_range(ctx.root, &id, &part_path, 0, total_slices)
                            .map(|_| ());
                    (decoded, cold_ok, opus_res)
                } else {
                    let recording = &self.finalized[0];
                    let decoded = if exceeds_wav_limit {
                        false
                    } else {
                        recording_assets::save_opus_decoded_wav(
                            ctx.root,
                            &preview_id,
                            &recording.raw_opus_frames,
                            &entry.marks_ms,
                            factory,
                        )?
                    };
                    let cold_ok = !decoded
                        && exceeds_wav_limit
                        && OpusWave::has_decodable_raw_frame(
                            &recording.raw_opus_frames,
                            WAV_SAMPLE_RATE,
                            factory,
                        );
                    if repairing && !decoded && !cold_ok {
                        return Err("取回的原音无法解码，已保留实时录音".into());
                    }
                    let opus_res =
                        recording_assets::save_opus(ctx.root, &id, &recording.ogg_opus_bytes)
                            .map(|_| ())
                            .map_err(|e| format!("原始录音保存失败：{e}"));
                    (decoded, cold_ok, opus_res)
                };
                if repairing && opus_result.is_ok() {
                    let path = recording_assets::audio_path(ctx.root, &id)?;
                    reject_symlink_path(&path).map_err(|e| e.to_string())?;
                    let result = if decoded {
                        fs::rename(recording_assets::audio_path(ctx.root, &preview_id)?, &path)
                    } else if path.exists() {
                        fs::remove_file(&path)
                    } else {
                        Ok(())
                    };
                    result
                        .and_then(|()| File::open(ctx.root.join("audio"))?.sync_all())
                        .map_err(|e| format!("补齐录音保存失败：{e}"))?;
                }
                if repairing && decoded && opus_result.is_err() {
                    let _ = fs::remove_file(recording_assets::audio_path(ctx.root, &preview_id)?);
                }
                storage_dirty = true;
                opus_result?;
                decoded || has_cold_opus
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
            let realtime_group = (is_new && is_realtime)
                .then_some(ctx.realtime_group)
                .flatten();
            let realtime_mode = if is_new && is_realtime {
                ctx.realtime_mode
            } else if is_new && !is_realtime && capture_id.is_none() {
                Some(RecordMode::QuickNote)
            } else {
                None
            };
            let reset_live_speech = transact_store_record(ctx.store, &mut reopen_required, &id, |w| {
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
                w.finish_capture(&id, entry.duration_ms, &entry.marks_ms)?;
                Ok(repairing && w.reset_bean_preview_transcript(&id)?)
            })?;
            // Streaming completion alone cannot prove that the beginning arrived.
            if is_complete
                && !(is_realtime && is_synced_epoch_file_id(entry.id))
                && base_slice_offset == 0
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
            if is_disk_staged {
                if let Some(st) = staging.as_ref() {
                    let _ = st.discard(entry.id);
                }
            }
            self.auto_pull_idle_key = None;
            self.finalized.remove(0);
            if is_realtime && is_synced_epoch_file_id(entry.id) && base_slice_offset == 0 {
                self.adopt_pending_catalog_for_salvage(entry.id);
            }
            if is_realtime && ctx.targets.front().is_some_and(|(fid, _)| *fid == entry.id) {
                ctx.targets.pop_front();
            }
            Ok(Some(SavedBeanRecording {
                id,
                was_trashed,
                reset_live_speech,
                should_auto_transcribe: has_audio && reused_audio.is_none() && (is_new || capture_id.is_some()),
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

    pub(crate) fn set_bean_sync_time_policy(
        &mut self,
        policy: koe_engine::session::SyncTimePolicy,
    ) {
        self.device.test_session_mut().set_sync_time_policy(policy);
    }

    pub(super) fn catalog_record_index(&self) -> HashMap<u32, CatalogRecord<'_>> {
        self.device.catalog_record_index(&self.root, &self.store)
    }
}
