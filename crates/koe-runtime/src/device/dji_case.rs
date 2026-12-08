//! Read-only charging-case discovery and workspace import custody.
mod case_import;

use self::case_import::{
    clean_verified_volume_files, recording_timestamp, ImportCache, ImportWorker, MountedCase,
};
use super::{transact_store, DeviceHub};
use crate::{KoeRuntime, SpeechEngine};
use koe_client_base::atomic_fs::{reject_symlink_path, write_atomic_private};
use koe_client_services::{
    product_store::ProductStore,
    recording_assets::{self, ImportedRecording},
};
use koe_engine::dji::{align, import};
use koe_engine::product::{
    AllDaySegment, CaptureLaneRecord, CaptureSpan, ProductRecord, RecordMode, RecordOrigin,
};
use koe_engine::wav::{pcm16_wave_mono_window, pcm_wave_format_and_frames};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{mpsc::TryRecvError, Arc},
};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DjiVolumeDescriptor {
    volume_id: String,
    label: String,
    mount_path: PathBuf,
    is_removable: bool,
    relative_wav_paths: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DjiVolumeBatch {
    index: usize,
    last: bool,
}

#[derive(Default)]
struct VolumeScan {
    next_index: usize,
    volumes: BTreeMap<String, DjiVolumeDescriptor>,
}

impl VolumeScan {
    fn append(&mut self, page: Vec<DjiVolumeDescriptor>) -> Result<(), String> {
        for d in page {
            match self.volumes.entry(d.volume_id.clone()) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(d);
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    let previous = entry.get_mut();
                    if d.mount_path != previous.mount_path
                        || d.label != previous.label
                        || d.is_removable != previous.is_removable
                    {
                        return Err("DJI 充电仓在扫描中发生变化".into());
                    }
                    previous.relative_wav_paths.extend(d.relative_wav_paths);
                }
            }
        }
        self.next_index += 1;
        Ok(())
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VolumeSnapshot {
    volume_id: String,
    label: String,
    mount_path: PathBuf,
    remembered: bool,
    wav_count: usize,
    last_imported_count: usize,
    last_skipped_count: usize,
    imported_count: usize,
    pending_count: usize,
    last_failed_count: usize,
    importing: bool,
    last_cleaned_count: usize,
    clean_confirm_token: Option<String>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DjiCaseSnapshot {
    auto_import_enabled: bool,
    auto_stereo_on_dual_tx: bool,
    tx_quick_note_sync_enabled: bool,
    primary_tx_slot: u8,
    volumes: Vec<VolumeSnapshot>,
}

const fn default_true() -> bool {
    true
}

const fn default_primary_tx_slot() -> u8 {
    1
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ImportedTxMeta {
    slot: u8,
    variant: String,
}

impl ImportedTxMeta {
    fn from_info(info: import::DjiTxFileInfo) -> Self {
        let variant = match info.variant {
            import::DjiTxVariant::Orig => "orig",
            import::DjiTxVariant::Edit => "edit",
            import::DjiTxVariant::Plain => "plain",
        };
        Self {
            slot: info.slot,
            variant: variant.to_owned(),
        }
    }

    fn parsed_variant(&self) -> import::DjiTxVariant {
        match self.variant.as_str() {
            "orig" => import::DjiTxVariant::Orig,
            "edit" => import::DjiTxVariant::Edit,
            _ => import::DjiTxVariant::Plain,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Preferences {
    auto_import_enabled: bool,
    auto_stereo_on_dual_tx: bool,
    #[serde(default = "default_true")]
    tx_quick_note_sync_enabled: bool,
    #[serde(default = "default_primary_tx_slot")]
    primary_tx_slot: u8,
    remembered: BTreeSet<String>,
    discovered: BTreeSet<String>,
    local_imports: BTreeSet<String>,
    #[serde(default)]
    dji_live_records: BTreeSet<String>,
    #[serde(default)]
    verified_local_sha256: BTreeMap<String, String>,
    #[serde(default)]
    imported_tx_meta: BTreeMap<String, ImportedTxMeta>,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            auto_import_enabled: true,
            auto_stereo_on_dual_tx: true,
            tx_quick_note_sync_enabled: true,
            primary_tx_slot: 1,
            remembered: BTreeSet::new(),
            discovered: BTreeSet::new(),
            local_imports: BTreeSet::new(),
            dji_live_records: BTreeSet::new(),
            verified_local_sha256: BTreeMap::new(),
            imported_tx_meta: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ImportCounts {
    imported: usize,
    skipped: usize,
    failed: usize,
}

struct ImportRequest {
    named_only: bool,
    mount: MountedCase,
    now: u64,
    speech_engine: SpeechEngine,
}

struct Volume {
    descriptor: Arc<DjiVolumeDescriptor>,
    counts: ImportCounts,
    queued: Option<ImportRequest>,
    running: bool,
    last_cleaned_count: usize,
    clean_token_nonce: u64,
}

struct ActiveImport {
    named_only: bool,
    descriptor: Arc<DjiVolumeDescriptor>,
    speech_engine: SpeechEngine,
    offset: Option<i32>,
    counts: ImportCounts,
    worker: ImportWorker,
}

#[derive(Default)]
pub(super) enum AudioInventoryUpdate {
    #[default]
    None,
    Refresh,
    Reconcile,
}

#[derive(Default)]
pub(super) struct ImportPoll {
    changed: bool,
    error: Option<String>,
    notice: Option<String>,
    inventory: AudioInventoryUpdate,
    auto_transcribe_ids: Vec<String>,
    store_reopen_required: bool,
}

pub(super) enum DjiCasePreference {
    AutoImport(bool),
    AutoStereoOnDualTx(bool),
    TxQuickNoteSync(bool),
    PrimaryTxSlot(u8),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DjiRecordingSource {
    Desktop,
    LocalImport,
    CaseImport,
}

#[derive(Default)]
pub(super) struct DjiCase {
    preferences: Preferences,
    volumes: BTreeMap<String, Volume>,
    volume_scan: Option<VolumeScan>,
    active_import: Option<ActiveImport>,
    import_cache: ImportCache,
    cleanup_deferred: bool,
    next_clean_token_nonce: u64,
}
fn volume_clean_confirm_token(volume: &Volume) -> Option<String> {
    if volume.running
        || volume.queued.is_some()
        || volume.descriptor.relative_wav_paths.is_empty()
        || volume.clean_token_nonce == 0
    {
        return None;
    }
    Some(format!(
        "clean:{}:{}",
        volume.descriptor.volume_id, volume.clean_token_nonce
    ))
}

impl DjiCase {
    pub(super) fn open(root: &Path) -> Result<Self, String> {
        let path = root.join("dji-preferences.json");
        reject_symlink_path(&path).map_err(|e| e.to_string())?;
        let preferences = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Preferences::default(),
            Err(e) => return Err(e.to_string()),
        };
        Ok(Self {
            preferences,
            ..Self::default()
        })
    }
    fn save_preferences(&mut self, root: &Path, next: Preferences) -> Result<(), String> {
        let bytes = serde_json::to_vec(&next).map_err(|e| e.to_string())?;
        write_atomic_private(&root.join("dji-preferences.json"), &bytes)
            .map_err(|e| e.to_string())?;
        self.preferences = next;
        Ok(())
    }
    pub(super) fn snapshot(&self) -> DjiCaseSnapshot {
        DjiCaseSnapshot {
            auto_import_enabled: self.preferences.auto_import_enabled,
            auto_stereo_on_dual_tx: self.auto_stereo_on_dual_tx(),
            tx_quick_note_sync_enabled: self.preferences.tx_quick_note_sync_enabled,
            primary_tx_slot: self.primary_tx_slot(),
            volumes: self
                .volumes
                .values()
                .map(|v| {
                    let d = &v.descriptor;
                    VolumeSnapshot {
                        volume_id: d.volume_id.clone(),
                        label: import::infer_dji_tx_display_label(&d.label, &d.relative_wav_paths)
                            .unwrap_or_else(|| d.label.clone()),
                        mount_path: d.mount_path.clone(),
                        remembered: self.preferences.remembered.contains(&d.volume_id) || self.preferences.discovered.contains(&d.volume_id),
                        wav_count: d.relative_wav_paths.len(),
                        last_imported_count: v.counts.imported,
                        last_skipped_count: v.counts.skipped,
                        imported_count: v.counts.imported + v.counts.skipped,
                        pending_count: d
                            .relative_wav_paths
                            .len()
                            .saturating_sub(v.counts.imported + v.counts.skipped),
                        last_failed_count: v.counts.failed,
                        importing: v.running || v.queued.is_some(),
                        last_cleaned_count: v.last_cleaned_count,
                        clean_confirm_token: volume_clean_confirm_token(v),
                    }
                })
                .collect(),
        }
    }
    fn receive_volumes(
        &mut self,
        volumes: Vec<DjiVolumeDescriptor>,
        batch: Option<DjiVolumeBatch>,
    ) -> Result<Vec<String>, String> {
        let previous = self.volume_scan.take();
        let Some(batch) = batch else {
            return Ok(self.set_volumes(volumes));
        };
        let mut scan = if batch.index == 0 {
            VolumeScan::default()
        } else {
            previous
                .filter(|scan| scan.next_index == batch.index)
                .ok_or("DJI 充电仓扫描批次不完整")?
        };
        scan.append(volumes)?;
        if batch.last {
            Ok(self.set_volumes(scan.volumes.into_values().collect()))
        } else {
            self.volume_scan = Some(scan);
            Ok(Vec::new())
        }
    }

    fn set_volumes(&mut self, volumes: Vec<DjiVolumeDescriptor>) -> Vec<String> {
        let remembered: Vec<_> = self.preferences.remembered.iter().cloned().collect();
        let mut previous = std::mem::take(&mut self.volumes);
        let mut auto = Vec::new();
        for d in volumes {
            let candidate = import::VolumeCandidate::new(
                &d.volume_id,
                &d.label,
                d.is_removable,
                d.relative_wav_paths.clone(),
            );
            if d.volume_id.is_empty()
                || import::classify_volume(&candidate, &remembered) == import::VolumeMatch::Ignored
            {
                continue;
            }
            let id = d.volume_id.clone();
            let volume = match previous.remove(&id) {
                Some(volume) if *volume.descriptor == d => volume,
                _ => {
                    if self.preferences.auto_import_enabled
                        && (candidate.has_recording_name()
                            || (!id.starts_with("transient:") && self.preferences.remembered.contains(&id)))
                    {
                        auto.push(id.clone());
                    }
                    self.next_clean_token_nonce = self.next_clean_token_nonce.saturating_add(1);
                    let clean_token_nonce = self.next_clean_token_nonce;
                    Volume {
                        descriptor: Arc::new(d),
                        counts: ImportCounts::default(),
                        queued: None,
                        running: false,
                        last_cleaned_count: 0,
                        clean_token_nonce,
                    }
                }
            };
            self.volumes.insert(id, volume);
        }
        if let Some(job) = &self.active_import {
            if !self.holds_descriptor(&job.descriptor) {
                job.worker.cancel();
            }
        }
        auto
    }

    fn holds_descriptor(&self, descriptor: &Arc<DjiVolumeDescriptor>) -> bool {
        self.volumes
            .get(&descriptor.volume_id)
            .is_some_and(|volume| Arc::ptr_eq(&volume.descriptor, descriptor))
    }

    pub(super) fn importing(&self) -> bool {
        self.active_import.is_some() || self.volumes.values().any(|volume| volume.queued.is_some())
    }

    pub(super) fn has_volumes(&self) -> bool {
        !self.volumes.is_empty()
    }

    pub(super) fn picker_summary(&self) -> (Option<String>, Option<String>) {
        if self.volumes.is_empty() {
            return (None, None);
        }
        let mut labels = Vec::new();
        let mut total_wavs = 0usize;
        let mut total_pending = 0usize;
        let mut primary_import_id = None;
        for v in self.volumes.values() {
            let d = &v.descriptor;
            let label = import::infer_dji_tx_display_label(&d.label, &d.relative_wav_paths)
                .unwrap_or_else(|| d.label.clone());
            labels.push(label);
            let wav_count = d.relative_wav_paths.len();
            let done = v.counts.imported + v.counts.skipped;
            let pending = wav_count.saturating_sub(done);
            total_wavs += wav_count;
            total_pending += pending;
            if primary_import_id.is_none() && pending > 0 {
                primary_import_id = Some(d.volume_id.clone());
            }
        }
        if primary_import_id.is_none() {
            primary_import_id = self
                .volumes
                .values()
                .find(|v| !v.descriptor.relative_wav_paths.is_empty())
                .map(|v| v.descriptor.volume_id.clone());
        }
        let names = labels.join("、");
        let detail = if self.importing() {
            "正在导入离线录音".to_string()
        } else if total_wavs == 0 {
            "暂无离线 WAV 录音".to_string()
        } else if total_pending == total_wavs {
            format!("共 {total_wavs} 段离线录音可导入")
        } else if total_pending > 0 {
            format!("{total_pending} 段待导入 / 共 {total_wavs} 段")
        } else {
            format!("共 {total_wavs} 段录音已入库")
        };
        (Some(format!("{names}  |  {detail}")), primary_import_id)
    }

    fn defer_audio_cleanup(&mut self) -> bool {
        self.cleanup_deferred |= self.active_import.is_some();
        self.cleanup_deferred
    }

    fn cancel_queued_imports(&mut self) {
        for volume in self.volumes.values_mut() {
            volume.queued = None;
        }
    }

    fn next_import(
        &mut self,
        root: &Path,
        offset: Option<i32>,
    ) -> Result<Option<ActiveImport>, String> {
        let Some(volume) = self.volumes.values_mut().find(|v| v.queued.is_some()) else {
            return Ok(None);
        };
        let Some(request) = volume.queued.take() else {
            return Ok(None);
        };
        let descriptor = Arc::clone(&volume.descriptor);
        let worker = ImportWorker::start(
            root.to_path_buf(),
            Arc::clone(&descriptor),
            request.named_only,
            request.mount,
            request.now,
            offset,
            std::mem::take(&mut self.import_cache),
        )
        .map_err(|e| format!("无法启动 DJI 导入：{e}"))?;
        volume.running = true;
        Ok(Some(ActiveImport {
            named_only: request.named_only,
            descriptor,
            speech_engine: request.speech_engine,
            offset,
            counts: ImportCounts::default(),
            worker,
        }))
    }

    fn available_backup_lane(&self, lanes: &[CaptureLaneRecord], slot: Option<u8>) -> Option<&'static str> {
        let mut backups = lanes.iter().filter(|lane| lane.is_dji_backup());
        let Some(first) = backups.next() else {
            return Some(if slot == Some(2) { "dji_backup_tx2" } else { "dji_backup" });
        };
        if backups.next().is_some() {
            return None;
        }
        match (first.lane.as_str(), slot) {
            ("dji_backup", Some(incoming @ (1 | 2))) => {
                // Older stores attached either transmitter under the unqualified name.
                let previous = first.asset_id.as_ref().and_then(|id| self.preferences.imported_tx_meta.get(id));
                if previous.is_some_and(|m| m.slot == incoming) {
                    None
                } else {
                    Some(if incoming == 1 { "dji_backup_tx1" } else { "dji_backup_tx2" })
                }
            }
            ("dji_backup_tx2", Some(1)) => Some("dji_backup"),
            ("dji_backup_tx1", Some(2)) => Some("dji_backup_tx2"),
            _ => None,
        }
    }

    fn recording_source(&self, id: &str) -> Option<DjiRecordingSource> {
        if self.preferences.dji_live_records.contains(id) {
            Some(DjiRecordingSource::Desktop)
        } else if self.preferences.local_imports.contains(id) {
            Some(DjiRecordingSource::LocalImport)
        } else if self.preferences.verified_local_sha256.contains_key(id) {
            Some(DjiRecordingSource::CaseImport)
        } else {
            None
        }
    }

    fn remember_dji_live_record(&mut self, root: &Path, id: &str) -> Result<(), String> {
        let mut next = self.preferences.clone();
        if next.dji_live_records.insert(id.to_owned()) {
            self.save_preferences(root, next)?;
        }
        Ok(())
    }
    pub(super) fn auto_stereo_on_dual_tx(&self) -> bool {
        self.preferences.auto_stereo_on_dual_tx
    }

    pub(super) fn tx_quick_note_sync_enabled(&self) -> bool {
        self.preferences.tx_quick_note_sync_enabled
    }
    fn primary_tx_slot(&self) -> u8 {
        if self.preferences.primary_tx_slot == 2 {
            2
        } else {
            1
        }
    }
    pub(super) fn set_preference(
        &mut self,
        root: &Path,
        preference: DjiCasePreference,
    ) -> Result<(), String> {
        let mut next = self.preferences.clone();
        match preference {
            DjiCasePreference::AutoStereoOnDualTx(enabled) => next.auto_stereo_on_dual_tx = enabled,
            DjiCasePreference::AutoImport(enabled) => next.auto_import_enabled = enabled,
            DjiCasePreference::TxQuickNoteSync(enabled) => next.tx_quick_note_sync_enabled = enabled,
            DjiCasePreference::PrimaryTxSlot(slot) => {
                if !(1..=2).contains(&slot) {
                    return Err("主发射器仅支持 TX1 或 TX2".into());
                }
                next.primary_tx_slot = slot;
            }
        }
        self.save_preferences(root, next)
    }
    fn transcription_tracks(
        &self,
        record: &ProductRecord,
    ) -> Option<Vec<crate::TrackTranscriptionSpec>> {
        let primary_slot = self.primary_tx_slot();
        let tx_lanes: Vec<&CaptureLaneRecord> = record
            .capture_lanes
            .iter()
            .filter(|lane| {
                matches!(lane.lane.as_str(), "dji_tx1" | "dji_tx2") && lane.asset_id.is_some()
            })
            .collect();
        if !tx_lanes.is_empty() {
            let specs: Vec<crate::TrackTranscriptionSpec> = tx_lanes
                .into_iter()
                .filter_map(|lane| {
                    let asset_id = lane.asset_id.clone()?;
                    let slot = if lane.lane == "dji_tx2" { 2u8 } else { 1u8 };
                    let offset_ms = lane
                        .timeline
                        .first()
                        .map_or(0, |span| span.start_ns / 1_000_000);
                    let speaker = import::dji_tx_speaker_label(slot, primary_slot).to_owned();
                    Some(crate::TrackTranscriptionSpec {
                        asset_id,
                        offset_ms,
                        speaker,
                    })
                })
                .collect();
            if !specs.is_empty() {
                return Some(specs);
            }
        }
        if self
            .preferences
            .imported_tx_meta
            .contains_key(&record.aggregate.recording_id)
        {
            return Some(vec![crate::TrackTranscriptionSpec {
                asset_id: record.aggregate.recording_id.clone(),
                offset_ms: 0,
                speaker: import::DJI_PRIMARY_SPEAKER_LABEL.to_owned(),
            }]);
        }
        None
    }
    fn remember_case_file(
        &mut self,
        root: &Path,
        record: &ImportedRecording,
        info: Option<import::DjiTxFileInfo>,
    ) -> Result<(), String> {
        let id = &record.id;
        let hash = record.persisted_sha256.as_ref()
            .filter(|hash| self.preferences.verified_local_sha256.get(id) != Some(*hash));
        let meta = info.filter(|_| !self.preferences.imported_tx_meta.contains_key(id))
            .map(ImportedTxMeta::from_info);
        if hash.is_none() && meta.is_none() {
            return Ok(());
        }
        let mut next = self.preferences.clone();
        if let Some(hash) = hash {
            next.verified_local_sha256.insert(id.clone(), hash.clone());
        }
        if let Some(meta) = meta {
            next.imported_tx_meta.insert(id.clone(), meta);
        }
        self.save_preferences(root, next)
    }
    fn clean_verified_volume(
        &mut self,
        root: &Path,
        volume_id: &str,
        expected_count: Option<usize>,
        confirm_token: &str,
        has_live_record: impl Fn(&str) -> bool,
    ) -> Result<(usize, usize), String> {
        if self.importing() {
            return Err("正在导入 DJI 充电仓录音，请等待导入完成后再清理".into());
        }
        if expected_count == Some(0) {
            return Err("没有可清理的已验证入库录音".into());
        }
        let descriptor = {
            let volume = self.volumes.get(volume_id).ok_or("DJI 充电仓未挂载")?;
            let expected_token = volume_clean_confirm_token(volume)
                .ok_or("当前卷暂不可执行安全清理，请重新扫描后再试")?;
            if confirm_token.trim().is_empty() || confirm_token != expected_token {
                return Err("清理确认令牌无效或已过期，请重新确认".into());
            }
            Arc::clone(&volume.descriptor)
        };
        let (deleted_relatives, preserved_count) = clean_verified_volume_files(
            root,
            &descriptor,
            expected_count,
            &mut self.import_cache,
            |expected_id, source_digest| {
                if !has_live_record(expected_id) {
                    return None;
                }
                Some(
                    self.preferences
                        .verified_local_sha256
                        .get(expected_id)
                        .cloned()
                        .unwrap_or_else(|| source_digest.to_owned()),
                )
            },
        )?;
        let deleted_count = deleted_relatives.len();
        self.next_clean_token_nonce = self.next_clean_token_nonce.saturating_add(1);
        let next_nonce = self.next_clean_token_nonce;
        if let Some(volume) = self.volumes.get_mut(volume_id) {
            let mut next_desc = (*volume.descriptor).clone();
            next_desc
                .relative_wav_paths
                .retain(|rel| !deleted_relatives.contains(rel));
            volume.descriptor = Arc::new(next_desc);
            let from_imported = volume.counts.imported.min(deleted_count);
            let from_skipped = deleted_count.saturating_sub(from_imported);
            volume.counts.imported -= from_imported;
            volume.counts.skipped = volume
                .counts
                .skipped
                .saturating_sub(from_skipped)
                .min(volume.descriptor.relative_wav_paths.len().saturating_sub(volume.counts.imported));
            volume.last_cleaned_count = deleted_count;
            volume.clean_token_nonce = next_nonce;
        }
        Ok((deleted_count, preserved_count))
    }
    fn remember_local_import(&mut self, root: &Path, id: &str) -> Result<(), String> {
        let mut next = self.preferences.clone();
        if next.local_imports.insert(id.to_owned()) {
            self.save_preferences(root, next)?;
        }
        Ok(())
    }
    pub(super) fn remember(&mut self, root: &Path, id: &str) -> Result<(), String> {
        self.remember_import_scope(root, id, false)
    }

    fn remember_import_scope(&mut self, root: &Path, id: &str, named_only: bool) -> Result<(), String> {
        if id.starts_with("transient:") {
            return Err("此充电仓没有稳定的卷标识".into());
        }
        if !self.volumes.contains_key(id) {
            return Err("DJI 充电仓未挂载".into());
        }
        if self.preferences.remembered.contains(id)
            || (named_only && self.preferences.discovered.contains(id))
        {
            return Ok(());
        }
        let mut next = self.preferences.clone();
        if named_only {
            next.discovered.insert(id.to_owned());
        } else {
            next.discovered.remove(id);
            next.remembered.insert(id.to_owned());
        }
        self.save_preferences(root, next)
    }

    fn queue_import(
        &mut self,
        id: &str,
        now: u64,
        speech_engine: SpeechEngine,
        automatic: bool,
    ) -> Result<(), String> {
        let volume = self.volumes.get_mut(id).ok_or("DJI 充电仓未挂载")?;
        if let Some(request) = &mut volume.queued {
            if !automatic {
                request.named_only = false;
            }
            return Ok(());
        }
        if !volume.running {
            let mount = MountedCase::open(&volume.descriptor.mount_path)
                .map_err(|error| format!("无法读取 DJI 充电仓：{error}"))?;
            volume.queued = Some(ImportRequest {
                named_only: automatic && (id.starts_with("transient:") || !self.preferences.remembered.contains(id)),
                mount,
                now,
                speech_engine,
            });
            volume.counts = ImportCounts::default();
        }
        Ok(())
    }

    fn poll(
        &mut self,
        root: &Path,
        store: &mut ProductStore,
        offset: Option<i32>,
        active_mic_ids: &BTreeSet<String>,
        cloud_asr_authorized: bool,
    ) -> ImportPoll {
        let mut update = ImportPoll::default();
        let Some(mut job) = self.active_import.take() else {
            match self.next_import(root, offset) {
                Ok(job) => self.active_import = job,
                Err(error) => {
                    update.error = Some(error);
                    update.changed = true;
                }
            }
            return update;
        };
        let current = self.holds_descriptor(&job.descriptor) && job.worker.source_is_current();
        if !current {
            job.worker.cancel();
            self.cleanup_deferred = true;
        }
        let mut done = false;
        for _ in 0..8 {
            match job.worker.try_recv() {
                Ok(Some((record, path))) if current && job.worker.source_is_current() => {
                    let created =
                        recording_timestamp(&path, job.offset).unwrap_or(record.created_at);
                    match self.commit_dji_record(
                        root,
                        store,
                        &record,
                        &path,
                        created,
                        &job.speech_engine,
                        offset,
                        active_mic_ids,
                        cloud_asr_authorized,
                        &mut update,
                    ) {
                        Ok(true) => job.counts.imported += 1,
                        Ok(false) => job.counts.skipped += 1,
                        Err(error) => {
                            update.error = Some(error);
                            job.counts.failed += 1;
                        }
                    }
                    update.changed = true;
                }
                Ok(Some(_)) => {
                    job.worker.cancel();
                    self.cleanup_deferred = true;
                }
                Ok(None) => {
                    job.counts.failed += 1;
                    update.changed = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
            }
        }

        let id = &job.descriptor.volume_id;
        if let Some(volume) = self
            .volumes
            .get_mut(id)
            .filter(|v| Arc::ptr_eq(&v.descriptor, &job.descriptor))
        {
            volume.counts = job.counts;
            volume.running = !done;
            if done
                && current
                && job.worker.source_is_current()
                && !id.starts_with("transient:")
                && job.counts.imported + job.counts.skipped > 0
            {
                if let Err(error) = self.remember_import_scope(root, id, job.named_only) {
                    update.error = Some(error);
                }
            }
        }
        if !done {
            self.active_import = Some(job);
            return update;
        }
        match job.worker.finish() {
            Ok(cache) => self.import_cache = cache,
            Err(error) => update.error = Some(error),
        }
        if std::mem::take(&mut self.cleanup_deferred) {
            update.inventory = AudioInventoryUpdate::Reconcile;
        } else if job.counts.imported > 0 {
            update.inventory = AudioInventoryUpdate::Refresh;
        }
        if job.counts.failed > 0 {
            update.notice = Some(format!(
                "DJI 导入 {} 个，跳过 {} 个，拒绝或失败 {} 个",
                job.counts.imported, job.counts.skipped, job.counts.failed
            ));
        }
        update.changed = true;
        update
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_dji_record(
        &mut self,
        root: &Path,
        store: &mut ProductStore,
        record: &ImportedRecording,
        source_path: &Path,
        created: u64,
        engine: &SpeechEngine,
        tz_offset: Option<i32>,
        active_mic_ids: &BTreeSet<String>,
        cloud_asr_authorized: bool,
        update: &mut ImportPoll,
    ) -> Result<bool, String> {
        use koe_client_services::product_store::RecordQuery;

        let id = &record.id;
        let tx_info = source_path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(import::parse_dji_tx_info);
        self.remember_case_file(root, record, tx_info)?;
        if store.record(id).is_some()
            || store.query_records(RecordQuery::Live).into_iter().any(|existing| {
                existing.capture_lanes.iter().any(|l| l.references_dji_asset(id))
            })
        {
            return Ok(false);
        }

        let slot = tx_info.map(|info| info.slot);
        // Check if this charging-case WAV overlaps an existing completed live desktop recording
        // (e.g., started via TX physical button at desk while TX recorded onboard).
        // Never attach to an in-flight active capture whose final `save_microphone` will overwrite lanes.
        let live_candidates: Vec<import::LiveRecordingWindow> = store
            .query_records(RecordQuery::Live)
            .into_iter()
            .filter(|existing| {
                existing.origin == RecordOrigin::Microphone
                    && !active_mic_ids.contains(&existing.aggregate.recording_id)
                    && !existing.capture_lanes.iter().any(|lane| {
                        lane.asset_id
                            .as_ref()
                            .is_some_and(|asset| active_mic_ids.contains(asset))
                    })
                    && self.available_backup_lane(&existing.capture_lanes, slot).is_some()
            })
            .map(|existing| {
                import::LiveRecordingWindow::from_capture(
                    existing,
                    self.preferences.dji_live_records.contains(&existing.aggregate.recording_id),
                )
            })
            .collect();

        if let Some(overlap) =
            import::match_overlapping_live_recording(created, record.duration_ms, &live_candidates)
        {
            let target_id = overlap.record_id;
            let existing = store
                .record(&target_id)
                .ok_or("目标录音不存在")?
                .clone();
            let mut lanes = existing.capture_lanes.clone();
            if lanes.is_empty() {
                if let Ok(primary_path) = recording_assets::audio_path(root, &target_id) {
                    if primary_path.is_file() {
                        let primary_rate = read_wav_sample_rate(&primary_path).unwrap_or(16_000);
                        lanes.push(CaptureLaneRecord {
                            lane: "microphone".into(),
                            asset_id: Some(target_id.clone()),
                            sample_rate: Some(primary_rate),
                            duration_ms: existing.aggregate.duration_ms,
                            interruption: None,
                            timeline: Vec::new(),
                        });
                    }
                }
            }
            let tail_recovered =
                overlap.tail_extension_ms >= import::DJI_TAIL_EXTENSION_THRESHOLD_MS;
            let interruption = tail_recovered.then(|| {
                format!(
                    "已补全离桌断连尾段（+{} 秒）",
                    overlap.tail_extension_ms.div_ceil(1_000)
                )
            });
            lanes.push(CaptureLaneRecord {
                lane: self
                    .available_backup_lane(&existing.capture_lanes, slot)
                    .ok_or("备份音轨已占用")?
                    .into(),
                asset_id: Some(id.clone()),
                sample_rate: Some(record.sample_rate.unwrap_or(48_000)),
                duration_ms: record.duration_ms,
                interruption,
                timeline: Vec::new(),
            });
            let backup_end_ms = created.saturating_mul(1_000).saturating_add(record.duration_ms);
            let live_start_ms = existing.aggregate.created_at_epoch_sec.saturating_mul(1_000);
            let full_duration = existing
                .aggregate
                .duration_ms
                .max(record.duration_ms)
                .max(backup_end_ms.saturating_sub(live_start_ms));
            transact_store(store, &mut update.store_reopen_required, |w| {
                if full_duration > existing.aggregate.duration_ms {
                    w.finish_capture(&target_id, full_duration, &[])?;
                }
                w.set_capture_lanes(&target_id, lanes)?;
                Ok(())
            })?;
            update.notice = Some(if tail_recovered {
                format!(
                    "已将重叠的 DJI 内录挂载为备份音轨，并补全 {} 秒离桌尾段",
                    overlap.tail_extension_ms.div_ceil(1_000)
                )
            } else {
                "已将重叠的 DJI 内录挂载为现有记录的高解析备份音轨".into()
            });
            return Ok(true);
        }

        let local = matches!(
            engine,
            SpeechEngine::AppleSpeech | SpeechEngine::Downloaded(_)
        );

        let authorized_cloud = *engine == SpeechEngine::Cloud && cloud_asr_authorized;

        // Wave 4: Cross-volume 2TX overlap merge (TX1 + TX2 simultaneous recordings -> ONE dual-track record).
        // Non-overlapping TX1/TX2 recordings fall through to stay independent solo-relay records.
        if let Some(incoming_info) = tx_info.filter(|info| (1..=2).contains(&info.slot)) {
            let tx_candidates: Vec<import::TxRecordingWindow> = store
                .query_records(RecordQuery::Live)
                .into_iter()
                .filter(|existing| {
                    existing.origin == RecordOrigin::ImportedAudio
                        && (!authorized_cloud || existing.speech_engine == Some(SpeechEngine::Cloud))
                        && existing.aggregate.spine.is_empty()
                        && !existing.has_pending_analysis()
                        && !existing
                            .capture_lanes
                            .iter()
                            .any(|l| matches!(l.lane.as_str(), "dji_tx1" | "dji_tx2"))
                })
                .filter_map(|existing| {
                    let (slot, variant) = self
                        .preferences
                        .imported_tx_meta
                        .get(&existing.aggregate.recording_id)
                        .map(|m| (m.slot, m.parsed_variant()))
                        .or_else(|| {
                            import::parse_dji_tx_info(&existing.title)
                                .map(|info| (info.slot, info.variant))
                        })?;
                    Some(import::TxRecordingWindow {
                        record_id: existing.aggregate.recording_id.clone(),
                        slot,
                        variant,
                        start_epoch_sec: existing.aggregate.created_at_epoch_sec,
                        duration_ms: existing.aggregate.duration_ms,
                    })
                })
                .collect();

            if let Some(tx_overlap) = import::match_overlapping_tx_recording(
                incoming_info.slot,
                incoming_info.variant,
                created,
                record.duration_ms,
                &tx_candidates,
            ) {
                let target_id = tx_overlap.record_id;
                let existing = store
                    .record(&target_id)
                    .ok_or("目标录音不存在")?
                    .clone();
                let existing_path = recording_assets::audio_path(root, &target_id)?;
                let incoming_path = recording_assets::audio_path(root, id)?;
                let alignment = align_dual_tx_wavs(
                    &existing_path,
                    existing.aggregate.created_at_epoch_sec.saturating_mul(1_000),
                    existing.aggregate.duration_ms,
                    &incoming_path,
                    created.saturating_mul(1_000),
                    record.duration_ms,
                    tx_overlap.coarse_offset_ms,
                );
                let (existing_offset_ns, incoming_offset_ns) = if alignment.lag_ms >= 0 {
                    (0u64, (alignment.lag_ms as u64).saturating_mul(1_000_000))
                } else {
                    (
                        alignment.lag_ms.unsigned_abs().saturating_mul(1_000_000),
                        0u64,
                    )
                };
                let fallback_note = (alignment.method == align::AlignmentMethod::TimestampFallback)
                    .then(|| {
                        format!(
                            "低相关性（{:.0}%）：已按文件名时间戳粗对齐",
                            alignment.confidence * 100.0
                        )
                    });
                let existing_lane = build_tx_lane_record(
                    tx_overlap.existing_slot,
                    &target_id,
                    &existing_path,
                    existing.aggregate.duration_ms,
                    existing_offset_ns,
                    None,
                );
                let incoming_lane = build_tx_lane_record(
                    incoming_info.slot,
                    id,
                    &incoming_path,
                    record.duration_ms,
                    incoming_offset_ns,
                    fallback_note,
                );
                let mut lanes = if tx_overlap.existing_slot == 1 {
                    vec![existing_lane, incoming_lane]
                } else {
                    vec![incoming_lane, existing_lane]
                };
                // Preserve any unrelated existing lanes (none expected for imported audio).
                lanes.extend(
                    existing
                        .capture_lanes
                        .into_iter()
                        .filter(|l| !matches!(l.lane.as_str(), "dji_tx1" | "dji_tx2")),
                );
                let full_duration = lanes
                    .iter()
                    .map(|l| {
                        l.timeline
                            .last()
                            .and_then(|s| s.end_ns(l.sample_rate?))
                            .map_or(l.duration_ms, |ns| ns / 1_000_000)
                    })
                    .max()
                    .unwrap_or(existing.aggregate.duration_ms.max(record.duration_ms));
                transact_store(store, &mut update.store_reopen_required, |w| {
                    if full_duration > existing.aggregate.duration_ms {
                        w.finish_capture(&target_id, full_duration, &[])?;
                    }
                    w.set_capture_lanes(&target_id, lanes)?;
                    Ok(())
                })?;
                if local {
                    self.remember_local_import(root, &target_id)?;
                }
                if local || authorized_cloud {
                    update.auto_transcribe_ids.push(target_id);
                }
                update.notice = Some(match alignment.method {
                    align::AlignmentMethod::AcousticNcc => format!(
                        "已将重叠的 TX1 / TX2 录音自动合并为双人分轨对话（声学对齐置信度 {:.0}%）",
                        alignment.confidence * 100.0
                    ),
                    align::AlignmentMethod::TimestampFallback => {
                        "已将重叠的 TX1 / TX2 录音合并为双人分轨对话（声学相关性偏低，已按时间戳对齐）".into()
                    }
                });
                return Ok(true);
            }
        }

        if local {
            self.remember_local_import(root, id)?;
        }
        let target_mode = import::route_dji_import_mode(record.duration_ms);
        let all_day_run_id = (target_mode == RecordMode::AllDay).then(|| {
            let date_tag = crate::observability::env::local_date_with_offset(created, tz_offset)
                .map(|d| d.format("%Y%m%d").to_string())
                .unwrap_or_else(|| "unknown".into());
            format!("dji-day-{date_tag}")
        });
        transact_store(store, &mut update.store_reopen_required, |w| {
            w.insert_record(
                id.clone(),
                record.title.clone(),
                RecordOrigin::ImportedAudio,
                0,
                created,
                record.duration_ms,
            )?;
            if let Some(run_id) = &all_day_run_id {
                let next_ordinal = w
                    .records()
                    .values()
                    .filter_map(|r| r.all_day.as_ref())
                    .filter(|seg| seg.run_id == *run_id)
                    .map(|seg| seg.ordinal)
                    .max()
                    .unwrap_or(0)
                    + 1;
                w.group_all_day(
                    id,
                    AllDaySegment {
                        run_id: run_id.clone(),
                        ordinal: next_ordinal,
                    },
                )?;
            }
            if local || authorized_cloud {
                w.bind_speech_engine(id, engine.clone())?;
            }
            Ok(())
        })?;
        if local || authorized_cloud {
            update.auto_transcribe_ids.push(id.clone());
        }
        Ok(true)
    }
}

impl DeviceHub {
    pub(crate) fn dji_recording_source(&self, id: &str) -> Option<DjiRecordingSource> {
        self.dji_case.recording_source(id)
    }

    pub(crate) fn remember_dji_live_record(&mut self, root: &Path, id: &str) -> Result<(), String> {
        self.dji_case.remember_dji_live_record(root, id)
    }

    pub(crate) fn dji_transcription_tracks(
        &self,
        record: &ProductRecord,
    ) -> Option<Vec<crate::TrackTranscriptionSpec>> {
        self.dji_case.transcription_tracks(record)
    }

    pub(crate) fn defer_dji_audio_cleanup(&mut self) -> bool {
        self.dji_case.defer_audio_cleanup()
    }

    pub(crate) fn cancel_queued_dji_imports(&mut self) {
        self.dji_case.cancel_queued_imports();
    }

    pub(crate) fn handle_dji_volumes(
        &mut self,
        volumes: Vec<DjiVolumeDescriptor>,
        batch: Option<DjiVolumeBatch>,
        now: u64,
        auto_queue_engine: Option<SpeechEngine>,
    ) -> Result<(), String> {
        let auto = self.dji_case.receive_volumes(volumes, batch)?;
        if let Some(engine) = auto_queue_engine {
            for id in auto {
                self.dji_case.queue_import(&id, now, engine.clone(), true)?;
            }
        }
        Ok(())
    }

    pub(crate) fn queue_dji_case_import(
        &mut self,
        id: &str,
        now: u64,
        speech_engine: SpeechEngine,
        replay_mode: bool,
    ) -> Result<(), String> {
        if replay_mode {
            return Ok(());
        }
        self.dji_case.queue_import(id, now, speech_engine, false)
    }

    pub(super) fn poll_dji_case_import(
        &mut self,
        root: &Path,
        store: &mut ProductStore,
        tz_offset: Option<i32>,
        active_mic_ids: &BTreeSet<String>,
        cloud_asr_authorized: bool,
    ) -> ImportPoll {
        if !self.dji_case.importing() {
            return ImportPoll::default();
        }
        self.dji_case
            .poll(root, store, tz_offset, active_mic_ids, cloud_asr_authorized)
    }

    pub(crate) fn clean_verified_dji_volume(
        &mut self,
        root: &Path,
        store: &ProductStore,
        replay_mode: bool,
        volume_id: &str,
        expected_count: Option<usize>,
        confirm_token: &str,
    ) -> Result<Option<String>, String> {
        use koe_client_services::product_store::RecordQuery;

        if replay_mode {
            return Ok(None);
        }
        let (deleted_count, preserved_count) = self.dji_case.clean_verified_volume(
            root,
            volume_id,
            expected_count,
            confirm_token,
            |expected_id| {
                store.record(expected_id).is_some_and(|r| r.is_live())
                    || store.query_records(RecordQuery::Live).into_iter().any(|r| {
                        r.capture_lanes
                            .iter()
                            .any(|l| l.references_dji_asset(expected_id))
                    })
            },
        )?;
        Ok(Some(if deleted_count > 0 && preserved_count == 0 {
            format!("已安全清理 {deleted_count} 个已核验入库的 DJI 录音文件")
        } else if deleted_count > 0 {
            format!(
                "已安全清理 {deleted_count} 个已入库文件，保留 {preserved_count} 个未导入或未通过核验的文件"
            )
        } else {
            "没有符合三重核验条件的已入库文件，卡内原文件已全部保留".into()
        }))
    }
}

impl KoeRuntime {
    pub(crate) fn dji_volumes_changed(
        &mut self,
        volumes: Vec<DjiVolumeDescriptor>,
        batch: Option<DjiVolumeBatch>,
        now: u64,
    ) -> Result<(), String> {
        let engine = (!self.is_quitting() && !self.env.is_replay_mode())
            .then(|| self.store.state().provider.speech_engine.clone());
        self.device.handle_dji_volumes(volumes, batch, now, engine)
    }
    pub(crate) fn queue_case_import(
        &mut self,
        id: &str,
        now: u64,
        automatic: bool,
    ) -> Result<(), String> {
        let _ = automatic;
        let speech_engine = self.store.state().provider.speech_engine.clone();
        self.device
            .queue_dji_case_import(id, now, speech_engine, self.env.is_replay_mode())
    }

    pub(crate) fn poll_dji_import(&mut self) -> bool {
        let mut active_mic_ids = BTreeSet::new();
        if let Some(m) = self.active_capture.microphone() {
            active_mic_ids.insert(m.current_record_id().to_owned());
            for filename in m.audio_filenames() {
                if let Some(stem) = filename.strip_suffix(".wav") {
                    active_mic_ids.insert(stem.to_owned());
                }
            }
        }
        let cloud_asr_authorized =
            self.ensure_meeting_audio_upload().is_ok() && !self.active_asr_key().is_empty();
        let update = self.device.poll_dji_case_import(
            &self.root,
            &mut self.store,
            self.env.tz_offset_secs(),
            &active_mic_ids,
            cloud_asr_authorized,
        );
        if update.store_reopen_required {
            self.settings.mark_all_reopen_required();
        }
        if let Some(error) = update.error {
            self.set_error(error);
        }
        if let Some(notice) = update.notice {
            self.notice = Some(notice);
        }
        self.auto_transcribe.extend(update.auto_transcribe_ids);
        match update.inventory {
            AudioInventoryUpdate::Reconcile => self.reconcile_orphan_audio(),
            AudioInventoryUpdate::Refresh => self.refresh_audio_storage_summary(),
            AudioInventoryUpdate::None => {}
        }
        update.changed
    }

    /// Manually deletes ONLY verified-imported WAV files on a mounted DJI volume after
    /// explicit two-step user confirmation. Every file must pass all 3 safety checks
    /// immediately prior to unlinking:
    /// (a) mounted volume continuity + anti-symlink `safe_wav` validation,
    /// (b) fresh streaming SHA-256 of the source file on the TX volume,
    /// (c) live Koe record (standalone or `dji_backup` lane) exists for `import-<sha256>`
    ///     AND local `audio/import-<sha256>.wav` exists and passes `pcm_wave_duration`.
    pub(crate) fn clean_verified_dji_volume(
        &mut self,
        volume_id: &str,
        expected_count: Option<usize>,
        confirm_token: &str,
    ) -> Result<(), String> {
        if let Some(notice) = self.device.clean_verified_dji_volume(
            &self.root,
            &self.store,
            self.env.is_replay_mode(),
            volume_id,
            expected_count,
            confirm_token,
        )? {
            self.notice = Some(notice);
        }
        Ok(())
    }
}

fn read_wav_sample_rate(path: &Path) -> Option<u32> {
    use std::io::Read;
    let mut header = [0u8; 28];
    fs::File::open(path).ok()?.read_exact(&mut header).ok()?;
    let rate = u32::from_le_bytes([header[24], header[25], header[26], header[27]]);
    (8_000..=96_000).contains(&rate).then_some(rate)
}

fn align_dual_tx_wavs(
    ref_path: &Path,
    ref_start_ms: u64,
    ref_duration_ms: u64,
    sec_path: &Path,
    sec_start_ms: u64,
    sec_duration_ms: u64,
    coarse_offset_ms: i64,
) -> align::AlignmentResult {
    let fallback = align::AlignmentResult {
        lag_samples: (coarse_offset_ms * i64::from(align::ALIGN_SAMPLE_RATE)) / 1_000,
        lag_ms: coarse_offset_ms,
        sample_rate: align::ALIGN_SAMPLE_RATE,
        confidence: 0.0,
        method: align::AlignmentMethod::TimestampFallback,
    };
    let Some((ref_read_start, sec_read_start, read_duration, slice_coarse)) =
        align::plan_overlap_alignment_window(
            ref_start_ms,
            ref_duration_ms,
            sec_start_ms,
            sec_duration_ms,
            align::DEFAULT_SEARCH_WINDOW_MS,
        )
    else {
        return fallback;
    };
    let Ok(mut ref_file) = fs::File::open(ref_path) else {
        return fallback;
    };
    let Ok(mut sec_file) = fs::File::open(sec_path) else {
        return fallback;
    };
    let Ok(ref_len) = ref_file.metadata().map(|m| m.len()) else {
        return fallback;
    };
    let Ok(sec_len) = sec_file.metadata().map(|m| m.len()) else {
        return fallback;
    };
    let Ok(ref_samples) = pcm16_wave_mono_window(
        &mut ref_file,
        ref_len,
        ref_read_start,
        read_duration,
        align::ALIGN_SAMPLE_RATE,
    ) else {
        return fallback;
    };
    let Ok(sec_samples) = pcm16_wave_mono_window(
        &mut sec_file,
        sec_len,
        sec_read_start,
        read_duration,
        align::ALIGN_SAMPLE_RATE,
    ) else {
        return fallback;
    };
    let mut aligned = align::align_mono_signals(
        &ref_samples,
        &sec_samples,
        align::ALIGN_SAMPLE_RATE,
        slice_coarse,
        align::DEFAULT_SEARCH_WINDOW_MS,
    );
    let read_delta_ms = ref_read_start as i64 - sec_read_start as i64;
    aligned.lag_ms = aligned.lag_ms.saturating_add(read_delta_ms);
    aligned.lag_samples = (aligned.lag_ms * i64::from(aligned.sample_rate)) / 1_000;
    aligned
}

fn build_tx_lane_record(
    slot: u8,
    asset_id: &str,
    path: &Path,
    fallback_duration_ms: u64,
    start_ns: u64,
    interruption: Option<String>,
) -> CaptureLaneRecord {
    let lane = import::dji_tx_lane_name(slot)
        .unwrap_or("dji_tx1")
        .to_owned();
    let format_info = fs::File::open(path).ok().and_then(|mut file| {
        let len = file.metadata().ok()?.len();
        pcm_wave_format_and_frames(&mut file, len).ok()
    });
    match format_info {
        Some((sample_rate, frame_count)) if frame_count > 0 => {
            let duration_ms = frame_count.saturating_mul(1_000) / u64::from(sample_rate);
            CaptureLaneRecord {
                lane,
                asset_id: Some(asset_id.to_owned()),
                sample_rate: Some(sample_rate),
                duration_ms,
                interruption,
                timeline: vec![CaptureSpan {
                    epoch: 0,
                    start_ns,
                    sample_offset: 0,
                    sample_count: frame_count,
                }],
            }
        }
        _ => CaptureLaneRecord {
            lane,
            asset_id: Some(asset_id.to_owned()),
            sample_rate: read_wav_sample_rate(path).or(Some(48_000)),
            duration_ms: fallback_duration_ms,
            interruption,
            timeline: Vec::new(),
        },
    }
}
