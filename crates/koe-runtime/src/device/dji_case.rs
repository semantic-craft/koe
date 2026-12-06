//! Read-only charging-case discovery and workspace import custody.
mod case_import;

use self::case_import::{recording_timestamp, ImportCache, ImportWorker, MountedCase};
use crate::{KoeRuntime, SpeechEngine};
use koe_client_base::atomic_fs::{reject_symlink_path, write_atomic_private};
use koe_client_services::recording_assets::ImportedRecording;
use koe_engine::dji::import;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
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
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DjiCaseSnapshot {
    auto_import_enabled: bool,
    volumes: Vec<VolumeSnapshot>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Preferences {
    auto_import_enabled: bool,
    remembered: BTreeSet<String>,
    local_imports: BTreeSet<String>,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            auto_import_enabled: true,
            remembered: BTreeSet::new(),
            local_imports: BTreeSet::new(),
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
    mount: MountedCase,
    now: u64,
    speech_engine: SpeechEngine,
}

struct Volume {
    descriptor: Arc<DjiVolumeDescriptor>,
    counts: ImportCounts,
    queued: Option<ImportRequest>,
    running: bool,
}

struct ActiveImport {
    descriptor: Arc<DjiVolumeDescriptor>,
    speech_engine: SpeechEngine,
    offset: Option<i32>,
    counts: ImportCounts,
    worker: ImportWorker,
}

#[derive(Default)]
enum AudioInventoryUpdate {
    #[default]
    None,
    Refresh,
    Reconcile,
}

#[derive(Default)]
struct ImportPoll {
    changed: bool,
    error: Option<String>,
    notice: Option<String>,
    inventory: AudioInventoryUpdate,
}

#[derive(Default)]
pub(crate) struct DjiCase {
    preferences: Preferences,
    volumes: BTreeMap<String, Volume>,
    volume_scan: Option<VolumeScan>,
    active_import: Option<ActiveImport>,
    import_cache: ImportCache,
    cleanup_deferred: bool,
}
impl DjiCase {
    pub(crate) fn open(root: &Path) -> Result<Self, String> {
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
    pub(crate) fn snapshot(&self) -> DjiCaseSnapshot {
        DjiCaseSnapshot {
            auto_import_enabled: self.preferences.auto_import_enabled,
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
                        remembered: self.preferences.remembered.contains(&d.volume_id),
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
                        && self.preferences.remembered.contains(&id)
                    {
                        auto.push(id.clone());
                    }
                    Volume {
                        descriptor: Arc::new(d),
                        counts: ImportCounts::default(),
                        queued: None,
                        running: false,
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

    pub(crate) fn importing(&self) -> bool {
        self.active_import.is_some() || self.volumes.values().any(|volume| volume.queued.is_some())
    }

    pub(crate) fn has_volumes(&self) -> bool {
        !self.volumes.is_empty()
    }

    pub(crate) fn picker_summary(&self) -> (Option<String>, Option<String>) {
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

    pub(crate) fn defer_audio_cleanup(&mut self) -> bool {
        self.cleanup_deferred |= self.active_import.is_some();
        self.cleanup_deferred
    }

    pub(crate) fn cancel_queued_imports(&mut self) {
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
            request.mount,
            request.now,
            offset,
            std::mem::take(&mut self.import_cache),
        )
        .map_err(|e| format!("无法启动 DJI 导入：{e}"))?;
        volume.running = true;
        Ok(Some(ActiveImport {
            descriptor,
            speech_engine: request.speech_engine,
            offset,
            counts: ImportCounts::default(),
            worker,
        }))
    }

    pub(crate) fn is_local_import(&self, id: &str) -> bool {
        self.preferences.local_imports.contains(id)
    }
    fn remember_local_import(&mut self, root: &Path, id: &str) -> Result<(), String> {
        let mut next = self.preferences.clone();
        if next.local_imports.insert(id.to_owned()) {
            self.save_preferences(root, next)?;
        }
        Ok(())
    }
    pub(crate) fn remember(&mut self, root: &Path, id: &str) -> Result<(), String> {
        if !self.volumes.contains_key(id) {
            return Err("DJI 充电仓未挂载".into());
        }
        if self.preferences.remembered.contains(id) {
            return Ok(());
        }
        let mut next = self.preferences.clone();
        next.remembered.insert(id.to_owned());
        self.save_preferences(root, next)
    }
    pub(crate) fn set_auto_import(&mut self, root: &Path, enabled: bool) -> Result<(), String> {
        let mut next = self.preferences.clone();
        next.auto_import_enabled = enabled;
        self.save_preferences(root, next)
    }

    fn queue_import(
        &mut self,
        id: &str,
        now: u64,
        speech_engine: SpeechEngine,
    ) -> Result<(), String> {
        let volume = self.volumes.get_mut(id).ok_or("DJI 充电仓未挂载")?;
        if !volume.running && volume.queued.is_none() {
            let mount = MountedCase::open(&volume.descriptor.mount_path)
                .map_err(|error| format!("无法读取 DJI 充电仓：{error}"))?;
            volume.queued = Some(ImportRequest {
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
        offset: Option<i32>,
        mut commit: impl FnMut(
            &mut Self,
            &ImportedRecording,
            u64,
            &SpeechEngine,
        ) -> Result<bool, String>,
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
                    match commit(self, &record, created, &job.speech_engine) {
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
                && job.counts.imported + job.counts.skipped > 0
            {
                if let Err(error) = self.remember(root, id) {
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
}

impl KoeRuntime {
    pub(crate) fn dji_volumes_changed(
        &mut self,
        volumes: Vec<DjiVolumeDescriptor>,
        batch: Option<DjiVolumeBatch>,
        now: u64,
    ) -> Result<(), String> {
        let auto = self.dji_case.receive_volumes(volumes, batch)?;
        if !self.is_quitting() {
            for id in auto {
                self.import_dji_volume(&id, now)?;
            }
        }
        Ok(())
    }
    pub(crate) fn import_dji_volume(&mut self, id: &str, now: u64) -> Result<(), String> {
        if self.env.is_replay_mode() {
            return Ok(());
        }
        let speech_engine = self
            .workspace()
            .provider_configuration()
            .speech_engine
            .clone();
        self.dji_case.queue_import(id, now, speech_engine)
    }

    pub(crate) fn poll_dji_import(&mut self) -> bool {
        if !self.dji_case.importing() {
            return false;
        }
        let mut case = std::mem::take(&mut self.dji_case);
        let root = self.root.clone();
        let update = case.poll(
            &root,
            self.env.tz_offset_secs(),
            |case, record, created, engine| self.commit_dji_record(case, record, created, engine),
        );
        self.dji_case = case;
        if let Some(error) = update.error {
            self.set_error(error);
        }
        if let Some(notice) = update.notice {
            self.notice = Some(notice);
        }
        match update.inventory {
            AudioInventoryUpdate::Reconcile => self.reconcile_orphan_audio(),
            AudioInventoryUpdate::Refresh => self.refresh_audio_storage_summary(),
            AudioInventoryUpdate::None => {}
        }
        update.changed
    }
    fn commit_dji_record(
        &mut self,
        case: &mut DjiCase,
        record: &ImportedRecording,
        created: u64,
        engine: &SpeechEngine,
    ) -> Result<bool, String> {
        let id = &record.id;
        if self.workspace().record(id).is_some() {
            return Ok(false);
        }
        let local = matches!(
            engine,
            SpeechEngine::AppleSpeech | SpeechEngine::Downloaded(_)
        );
        if local {
            case.remember_local_import(&self.root, id)?;
        }
        self.commit(|w| {
            w.insert_record(
                id.clone(),
                record.title.clone(),
                koe_engine::product::RecordOrigin::ImportedAudio,
                0,
                created,
                record.duration_ms,
            )?;
            if local {
                w.bind_speech_engine(id, engine.clone())?;
            }
            Ok(())
        })?;
        if local {
            self.auto_transcribe.insert(id.clone());
        }
        Ok(true)
    }
}
