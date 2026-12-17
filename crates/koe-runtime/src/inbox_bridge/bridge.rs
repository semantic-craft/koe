use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Utc};
use koe_client_base::atomic_fs::{
    read_checked_string, read_regular_file_nofollow, reject_symlink_path, write_atomic_private,
};
use koe_client_services::{
    product_store::{ProductStore, RecordQuery, StoreError},
    recording_assets,
};
use koe_engine::commands::is_synced_epoch_file_id;
use koe_engine::hash::{sha256_hex, Sha256};
use koe_engine::koepack::{
    decode_koepack, encode_text_koepack_v2, MaterialPack, PackMaterialMeta, PackMinutes,
    PortableMinutesEntry, PortableSegment,
};
use koe_engine::minutes::encode_meeting_minutes_json;
use koe_engine::product::{sanitize_speaker_lossy, ProductRecord, RecordOrigin};
use serde::{Deserialize, Serialize};

use crate::host::platform::HostPlatformKind;

const INBOX_BRIDGE_STATE_FILE: &str = "inbox-bridge.json";
const INBOX_OUTBOX_DIR: &str = "inbox-outbox";
const MAX_TRANSIT_KOEPACK_BYTES: usize = 16 * 1024 * 1024;
const IDLE_POLL_INTERVAL_MS: u64 = 1_000;
#[cfg(any(target_os = "macos", test))]
const SF_DATALESS_FLAG: u32 = 0x4000_0000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct InboxDirScan {
    ready_packs: Vec<PathBuf>,
    pending_cloud_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InboxSyncDto {
    pub local_audio_retention_days: u32,
    pub enabled: bool,
    pub inbox_dir: Option<String>,
    pub pending_transit_count: u64,
    pub ingested_count: u64,
    pub exported_count: u64,
    pub outbox_pending_files: Vec<String>,
    pub last_synced_at_epoch_sec: Option<u64>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct InboxBridgeDiskState {
    enabled: bool,
    inbox_dir: Option<String>,
    ingested_keys: BTreeMap<String, String>,
    exported_digests: BTreeMap<String, String>,
    ingested_count: u64,
    exported_count: u64,
    last_synced_at_epoch_sec: Option<u64>,
    last_error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InboxPollMode {
    Manual,
    ReconcileOutbox,
    Timer { elapsed_ms: u64 },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct InboxStepOutcome {
    pub newly_ingested: usize,
    pub removed_duplicates: usize,
    pub state_changed: bool,
    pub reopen_required: bool,
    pub ingested_record_ids: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct InboxBridgeState {
    disk: InboxBridgeDiskState,
    last_idle_poll_sec: Option<u64>,
    idle_poll_elapsed_ms: u64,
    last_outbox_check: Option<(u64, HostPlatformKind)>,
}

impl InboxBridgeState {
    pub(crate) fn open(root: &Path) -> Result<Self, String> {
        let path = root.join(INBOX_BRIDGE_STATE_FILE);
        reject_symlink_path(&path).map_err(|e| format!("收件箱桥接状态路径无效：{e}"))?;
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = read_checked_string(&path).map_err(|e| format!("无法读取收件箱桥接状态：{e}"))?;
        let disk: InboxBridgeDiskState =
            serde_json::from_str(&raw).map_err(|e| format!("收件箱桥接状态格式无效：{e}"))?;
        Ok(Self {
            disk,
            last_idle_poll_sec: None,
            idle_poll_elapsed_ms: 0,
            last_outbox_check: None,
        })
    }

    pub(crate) fn dto(
        &self,
        root: &Path,
        platform_kind: HostPlatformKind,
        local_audio_retention_days: u32,
    ) -> InboxSyncDto {
        let pending_transit_count = if platform_kind == HostPlatformKind::Macos && self.disk.enabled
        {
            self.disk
                .inbox_dir
                .as_deref()
                .and_then(|dir| scan_koepacks_in_dir(Path::new(dir)).ok())
                .map_or(0, |scan| {
                    (scan.ready_packs.len() as u64).saturating_add(scan.pending_cloud_count)
                })
        } else {
            0
        };
        let outbox_dir = root.join(INBOX_OUTBOX_DIR);
        let outbox_pending_files = list_sorted_koepacks_in_dir(&outbox_dir)
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        InboxSyncDto {
            local_audio_retention_days,
            enabled: self.disk.enabled,
            inbox_dir: self.disk.inbox_dir.clone(),
            pending_transit_count,
            ingested_count: self.disk.ingested_count,
            exported_count: self.disk.exported_count,
            outbox_pending_files,
            last_synced_at_epoch_sec: self.disk.last_synced_at_epoch_sec,
            last_error: self.disk.last_error.clone(),
        }
    }

    pub(crate) fn configure(
        &mut self,
        root: &Path,
        store: &mut ProductStore,
        host_flags: (HostPlatformKind, bool, bool),
        enabled: bool,
        inbox_dir: Option<String>,
        eff_now: u64,
    ) -> Result<InboxStepOutcome, String> {
        let (platform_kind, replay_mode, quitting) = host_flags;
        let next_dir = match inbox_dir {
            None => self.disk.inbox_dir.clone(),
            Some(raw) => {
                if raw.chars().any(char::is_control) {
                    return Err("收件箱同步路径不能包含控制字符".into());
                }
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    if !replay_mode && !trimmed.starts_with("content://") {
                        let path = Path::new(trimmed);
                        reject_symlink_path(path)
                            .map_err(|e| format!("收件箱同步路径无效：{e}"))?;
                        if let Ok(meta) = fs::symlink_metadata(path) {
                            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                                return Err("收件箱同步路径必须是常规文件夹".into());
                            }
                        }
                    }
                    Some(trimmed.to_owned())
                }
            }
        };

        let mut next = self.disk.clone();
        next.enabled = enabled;
        next.inbox_dir = next_dir;
        next.last_error = None;
        self.persist_and_commit(root, next)?;
        self.last_idle_poll_sec = None;
        self.idle_poll_elapsed_ms = 0;
        self.last_outbox_check = None;

        if enabled && !replay_mode {
            if platform_kind == HostPlatformKind::Macos {
                return self.ingest_desktop_inbox(root, store, platform_kind, eff_now);
            }
            let staged = self.stage_mobile_outbox(root, store, platform_kind, quitting, eff_now)?;
            return Ok(InboxStepOutcome {
                state_changed: staged > 0,
                ..InboxStepOutcome::default()
            });
        }
        Ok(InboxStepOutcome::default())
    }

    pub(crate) fn poll_step(
        &mut self,
        root: &Path,
        store: &mut ProductStore,
        host_flags: (HostPlatformKind, bool, bool),
        mode: InboxPollMode,
        eff_now: u64,
    ) -> Result<InboxStepOutcome, String> {
        let (platform_kind, replay_mode, quitting) = host_flags;
        match mode {
            InboxPollMode::Manual => {
                if replay_mode {
                    return Ok(InboxStepOutcome::default());
                }
                self.last_idle_poll_sec = None;
                self.last_outbox_check = None;
                if platform_kind == HostPlatformKind::Macos {
                    self.ingest_desktop_inbox(root, store, platform_kind, eff_now)
                } else {
                    let staged =
                        self.stage_mobile_outbox(root, store, platform_kind, quitting, eff_now)?;
                    Ok(InboxStepOutcome {
                        state_changed: staged > 0,
                        ..InboxStepOutcome::default()
                    })
                }
            }
            InboxPollMode::ReconcileOutbox => {
                if replay_mode || quitting || store.requires_reopen() {
                    return Ok(InboxStepOutcome::default());
                }
                let changed =
                    self.reconcile_outbox_inner(root, store, platform_kind, quitting, eff_now);
                Ok(InboxStepOutcome {
                    state_changed: changed,
                    ..InboxStepOutcome::default()
                })
            }
            InboxPollMode::Timer { elapsed_ms } => {
                if replay_mode || quitting || store.requires_reopen() || !self.disk.enabled {
                    return Ok(InboxStepOutcome::default());
                }
                let mut outcome = InboxStepOutcome::default();
                if platform_kind == HostPlatformKind::Macos && self.disk.inbox_dir.is_some() {
                    self.idle_poll_elapsed_ms =
                        self.idle_poll_elapsed_ms.saturating_add(elapsed_ms);
                    let should_poll = self.last_idle_poll_sec != Some(eff_now)
                        || self.idle_poll_elapsed_ms >= IDLE_POLL_INTERVAL_MS;
                    if should_poll {
                        self.last_idle_poll_sec = Some(eff_now);
                        self.idle_poll_elapsed_ms = 0;
                        match self.ingest_desktop_inbox(root, store, platform_kind, eff_now) {
                            Ok(res) => {
                                outcome = res;
                            }
                            Err(err) => {
                                outcome.state_changed |= self.note_transient_error(err);
                            }
                        }
                    }
                }
                outcome.state_changed |=
                    self.reconcile_outbox_inner(root, store, platform_kind, quitting, eff_now);
                Ok(outcome)
            }
        }
    }

    pub(crate) fn ack_outbox_export(
        &mut self,
        root: &Path,
        file_name: &str,
        error: Option<String>,
        eff_now: u64,
    ) -> Result<(), String> {
        let valid_name = validate_outbox_basename(file_name)?;
        let outbox_dir = root.join(INBOX_OUTBOX_DIR);
        let target = outbox_dir.join(valid_name);
        reject_symlink_path(&target).map_err(|e| format!("待导出资料包路径无效：{e}"))?;

        let mut next = self.disk.clone();
        if let Some(raw_err) = error {
            let trimmed = raw_err.trim();
            next.last_error = Some(if trimmed.is_empty() {
                "资料包导出失败".to_string()
            } else {
                trimmed.to_string()
            });
            self.persist_and_commit(root, next)?;
            return Ok(());
        }

        let removed = match fs::symlink_metadata(&target) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    return Err("待导出资料包不是常规文件".into());
                }
                match fs::remove_file(&target) {
                    Ok(()) => true,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                    Err(e) => return Err(format!("清理已导出资料包失败：{e}")),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(format!("读取待导出资料包状态失败：{e}")),
        };

        if removed {
            next.exported_count = next.exported_count.saturating_add(1);
        }
        next.last_synced_at_epoch_sec = Some(eff_now);
        next.last_error = None;
        self.persist_and_commit(root, next)
    }

    fn reconcile_outbox_inner(
        &mut self,
        root: &Path,
        store: &ProductStore,
        platform_kind: HostPlatformKind,
        quitting: bool,
        eff_now: u64,
    ) -> bool {
        if !self.disk.enabled
            || !matches!(
                platform_kind,
                HostPlatformKind::Ios | HostPlatformKind::Android
            )
        {
            return false;
        }
        let check_key = (store.state().revision, platform_kind);
        if self.last_outbox_check == Some(check_key) {
            return false;
        }
        match self.stage_mobile_outbox(root, store, platform_kind, quitting, eff_now) {
            Ok(staged) => {
                self.last_outbox_check = Some(check_key);
                staged > 0
            }
            Err(err) => self.note_transient_error(err),
        }
    }

    fn note_transient_error(&mut self, err: String) -> bool {
        if self.disk.last_error.as_deref() != Some(err.as_str()) {
            self.disk.last_error = Some(err);
            true
        } else {
            false
        }
    }

    fn persist_and_commit(
        &mut self,
        root: &Path,
        next: InboxBridgeDiskState,
    ) -> Result<(), String> {
        let bytes =
            serde_json::to_vec_pretty(&next).map_err(|e| format!("序列化收件箱桥接状态失败：{e}"))?;
        let path = root.join(INBOX_BRIDGE_STATE_FILE);
        write_atomic_private(&path, &bytes)
            .map_err(|e| format!("保存收件箱桥接状态失败：{e}"))?;
        self.disk = next;
        Ok(())
    }

    fn ingest_desktop_inbox(
        &mut self,
        root: &Path,
        store: &mut ProductStore,
        platform_kind: HostPlatformKind,
        eff_now: u64,
    ) -> Result<InboxStepOutcome, String> {
        if platform_kind != HostPlatformKind::Macos || !self.disk.enabled {
            return Ok(InboxStepOutcome::default());
        }
        let Some(dir_str) = self.disk.inbox_dir.clone() else {
            return Ok(InboxStepOutcome::default());
        };
        let pack_paths = scan_koepacks_in_dir(Path::new(&dir_str))?.ready_packs;
        if pack_paths.is_empty() {
            return Ok(InboxStepOutcome::default());
        }

        let mut staged_disk = self.disk.clone();
        let mut committed_unlinks: Vec<PathBuf> = Vec::new();
        let mut duplicate_unlinks: Vec<PathBuf> = Vec::new();
        let mut ingested_record_ids: Vec<String> = Vec::new();
        let mut newly_ingested = 0usize;
        let mut decode_error: Option<String> = None;
        let mut commit_abort_error: Option<String> = None;
        let mut reopen_required = false;

        for pack_path in pack_paths {
            let bytes = match read_transit_koepack(&pack_path) {
                Ok(b) => b,
                Err(e) => {
                    decode_error = Some(e);
                    continue;
                }
            };
            let pack = match decode_koepack(&bytes) {
                Ok(pack) => pack,
                Err(err) => {
                    decode_error = Some(err.to_string());
                    continue;
                }
            };

            let hash_lower = pack.material.content_hash.to_ascii_lowercase();
            let payload_digest = pack_payload_digest(&pack);
            let explicit_id = pack
                .material
                .record_id
                .as_deref()
                .filter(|s| is_safe_portable_record_id(s));
            let dedup_key = format!(
                "{}:{}:{}:{}",
                pack.material.device_file_id.unwrap_or(0),
                explicit_id.unwrap_or(""),
                hash_lower,
                payload_digest
            );

            if let Some(existing_id) = staged_disk.ingested_keys.get(&dedup_key) {
                if store.record_header(existing_id).is_some() {
                    duplicate_unlinks.push(pack_path);
                    continue;
                }
            }

            let record_id = if let Some(rid) = explicit_id.filter(|rid| {
                store.record_header(rid).is_some() || pack.material.all_day_run_id.is_some()
            }) {
                rid.to_owned()
            } else if let Some(fid) = pack.material.device_file_id.filter(|&fid| fid > 0) {
                let all_headers = store.query_headers(RecordQuery::All);
                let ungrouped_match = all_headers
                    .iter()
                    .filter(|r| {
                        r.origin() == RecordOrigin::Bean
                            && !r.is_all_day_grouped()
                            && r.file_id() == fid
                    })
                    .max_by_key(|r| (r.is_live(), r.created_at_epoch_sec()))
                    .map(|r| r.id().to_owned());
                if let Some(found) = ungrouped_match {
                    found
                } else {
                    let grouped: Vec<_> = all_headers
                        .iter()
                        .filter(|r| {
                            r.origin() == RecordOrigin::Bean
                                && r.is_all_day_grouped()
                                && r.file_id() == fid
                        })
                        .collect();
                    if grouped.len() == 1 {
                        grouped[0].id().to_owned()
                    } else if let Some(rid) = explicit_id {
                        rid.to_owned()
                    } else {
                        format!("bean-{fid}-{}", &hash_lower[..16])
                    }
                }
            } else if let Some(rid) = explicit_id {
                rid.to_owned()
            } else {
                format!("inbox-{}", &hash_lower[..24])
            };

            let created_at = pack
                .material
                .recorded_at_iso
                .as_deref()
                .and_then(parse_iso8601_epoch_sec)
                .or_else(|| {
                    pack.material
                        .device_file_id
                        .filter(|&fid| is_synced_epoch_file_id(fid))
                        .map(u64::from)
                })
                .unwrap_or(eff_now);

            match store.transact_record(&record_id, |w| {
                w.apply_portable_pack(&record_id, &pack, created_at)
            }) {
                Ok(()) => {
                    ingested_record_ids.push(record_id.clone());
                    staged_disk.ingested_keys.insert(dedup_key, record_id);
                    staged_disk.ingested_count = staged_disk.ingested_count.saturating_add(1);
                    staged_disk.last_synced_at_epoch_sec = Some(eff_now);
                    staged_disk.last_error = None;
                    committed_unlinks.push(pack_path);
                    newly_ingested += 1;
                }
                Err(StoreError::Domain(domain_err)) => {
                    decode_error = Some(domain_err.to_string());
                }
                Err(store_err) => {
                    if matches!(
                        store_err,
                        StoreError::CommitUncertain(_) | StoreError::Unavailable
                    ) {
                        reopen_required = true;
                    }
                    commit_abort_error = Some(store_err.to_string());
                    break;
                }
            }
        }

        let mut state_changed = false;
        if !committed_unlinks.is_empty() {
            if let Some(ref dec_err) = decode_error {
                staged_disk.last_error = Some(dec_err.clone());
            }
            self.persist_and_commit(root, staged_disk)?;
            state_changed = true;
            for path in &committed_unlinks {
                let _ = fs::remove_file(path);
            }
            for path in &duplicate_unlinks {
                let _ = fs::remove_file(path);
            }
        } else {
            if let Some(dec_err) = decode_error {
                if commit_abort_error.is_none()
                    && staged_disk.last_error.as_deref() != Some(dec_err.as_str())
                {
                    staged_disk.last_error = Some(dec_err);
                    let _ = self.persist_and_commit(root, staged_disk);
                    state_changed = true;
                }
            }
            if !duplicate_unlinks.is_empty() {
                for path in &duplicate_unlinks {
                    let _ = fs::remove_file(path);
                }
                state_changed = true;
            }
        }

        if let Some(err) = commit_abort_error {
            return Err(err);
        }

        Ok(InboxStepOutcome {
            newly_ingested,
            removed_duplicates: duplicate_unlinks.len(),
            state_changed,
            reopen_required,
            ingested_record_ids,
        })
    }

    fn stage_mobile_outbox(
        &mut self,
        root: &Path,
        store: &ProductStore,
        platform_kind: HostPlatformKind,
        quitting: bool,
        eff_now: u64,
    ) -> Result<usize, String> {
        if !self.disk.enabled
            || !matches!(
                platform_kind,
                HostPlatformKind::Ios | HostPlatformKind::Android
            )
            || quitting
            || store.requires_reopen()
        {
            return Ok(0);
        }

        let candidate_ids: Vec<String> = store
            .query_headers(RecordQuery::Live)
            .into_iter()
            .filter(|h| {
                h.segment_count() > 0
                    && !h.has_pending_analysis()
                    && !h.is_transcription_interrupted_or_failed()
                    && !h.has_recoverable_partial_transcription()
            })
            .map(|h| h.id().to_owned())
            .collect();

        if candidate_ids.is_empty() {
            return Ok(0);
        }

        let exported_at_iso = epoch_to_iso8601(eff_now);
        let outbox_dir = root.join(INBOX_OUTBOX_DIR);
        let mut staged_disk = self.disk.clone();
        let mut staged_count = 0usize;
        let configured_model = {
            let m = store.state().provider.model.trim();
            if m.is_empty() {
                "koe".to_string()
            } else {
                m.to_string()
            }
        };

        for id in candidate_ids {
            let Some(record) = store.record(&id) else {
                continue;
            };
            if !record.has_completed_transcription() {
                continue;
            }

            let (content_hash, audio_extension) = canonical_record_content_hash(root, &id, &record);
            let source = match record.origin {
                RecordOrigin::Bean => "bean",
                RecordOrigin::Microphone => "phone",
                RecordOrigin::ImportedAudio => "localImport",
                RecordOrigin::ImportedText => "importedText",
                RecordOrigin::Note => "note",
            }
            .to_string();
            let segments: Vec<PortableSegment> = record
                .aggregate
                .spine
                .iter()
                .map(|seg| PortableSegment {
                    text: seg.text.clone(),
                    start_ms: seg.start_ms,
                    end_ms: seg.end_ms,
                    speaker: seg.speaker.as_deref().and_then(sanitize_speaker_lossy),
                })
                .collect();
            let highlighted_ordinals: Vec<u32> = record
                .highlighted_segments
                .iter()
                .map(|sid| sid.ordinal())
                .collect();
            let minutes = if record.is_minutes_stale() {
                None
            } else {
                record.aggregate.minutes.as_ref().and_then(|mins| {
                    let sources: Vec<String> = record
                        .aggregate
                        .spine
                        .iter()
                        .map(|s| s.text.clone())
                        .collect();
                    let source_hash = sha256_hex(sources.join("\n").as_bytes());
                    let entry = PortableMinutesEntry {
                        text: encode_meeting_minutes_json(mins),
                        source_hash,
                        model: configured_model.clone(),
                        instruction: String::new(),
                        sources,
                        created_at_iso: exported_at_iso.clone(),
                        edited_at_iso: None,
                        template_id: Some("minutes".to_string()),
                        template_version: 2,
                        is_draft: false,
                    };
                    entry.validate().ok().map(|()| PackMinutes {
                        current: entry,
                        history: Vec::new(),
                    })
                })
            };

            let pack = MaterialPack {
                version: 2,
                exported_at_iso: exported_at_iso.clone(),
                material: PackMaterialMeta {
                    content_hash,
                    title: record.title.clone(),
                    source,
                    device_file_id: (record.aggregate.file_id > 0)
                        .then_some(record.aggregate.file_id),
                    recorded_at_iso: (record.aggregate.created_at_epoch_sec > 0)
                        .then(|| epoch_to_iso8601(record.aggregate.created_at_epoch_sec)),
                    audio_extension,
                    duration_ms: (record.aggregate.duration_ms > 0)
                        .then_some(record.aggregate.duration_ms),
                    mode: Some(record.mode.as_str().to_string()),
                    record_id: Some(id.clone()),
                    all_day_run_id: record.all_day.as_ref().map(|a| a.run_id.clone()),
                    all_day_ordinal: record.all_day.as_ref().map(|a| a.ordinal),
                },
                segments,
                bookmarks_ms: record.aggregate.bookmarks.clone(),
                highlighted_ordinals,
                minutes,
            };

            let payload_digest = pack_payload_digest(&pack);
            if staged_disk.exported_digests.get(&id) == Some(&payload_digest) {
                continue;
            }

            let encoded = encode_text_koepack_v2(&pack).map_err(|e| e.to_string())?;
            let new_file_name = format!("{id}--{}.koepack", &payload_digest[..12]);
            let out_path = outbox_dir.join(&new_file_name);
            write_atomic_private(&out_path, &encoded)
                .map_err(|e| format!("写入待同步资料包失败：{e}"))?;
            if let Ok(existing_outbox) = list_sorted_koepacks_in_dir(&outbox_dir) {
                let prefix = format!("{id}--");
                let legacy_exact = format!("{id}.koepack");
                for old_path in existing_outbox {
                    if let Some(old_name) = old_path.file_name().and_then(|n| n.to_str()) {
                        if old_name != new_file_name
                            && (old_name == legacy_exact || old_name.starts_with(&prefix))
                        {
                            let _ = fs::remove_file(old_path);
                        }
                    }
                }
            }
            staged_disk.exported_digests.insert(id, payload_digest);
            staged_count += 1;
        }

        if staged_count > 0 {
            self.persist_and_commit(root, staged_disk)?;
        }

        Ok(staged_count)
    }
}

fn is_valid_koepack_entry_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.ends_with(".icloud")
        && name.ends_with(".koepack")
}

fn is_pending_icloud_koepack_placeholder(name: &str) -> bool {
    let Some(inner) = name
        .strip_prefix('.')
        .and_then(|rest| rest.strip_suffix(".icloud"))
    else {
        return false;
    };
    !inner.contains('/')
        && !inner.contains('\\')
        && !inner.chars().any(char::is_control)
        && is_valid_koepack_entry_name(inner)
}

#[cfg(any(target_os = "macos", test))]
const fn is_dataless_st_flags(st_flags: u32) -> bool {
    st_flags & SF_DATALESS_FLAG != 0
}

#[cfg(target_os = "macos")]
fn is_dataless_metadata(meta: &fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    is_dataless_st_flags(meta.st_flags())
}

#[cfg(not(target_os = "macos"))]
fn is_dataless_metadata(_meta: &fs::Metadata) -> bool {
    false
}

fn validate_outbox_basename(raw: &str) -> Result<&str, String> {
    let name = raw.trim();
    if name.is_empty()
        || name.starts_with('.')
        || !name.ends_with(".koepack")
        || name.contains('/')
        || name.contains('\\')
        || name.chars().any(char::is_control)
    {
        return Err("无效的待导出资料包文件名".into());
    }
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(name),
        _ => Err("无效的待导出资料包文件名".into()),
    }
}

fn read_transit_koepack(path: &Path) -> Result<Vec<u8>, String> {
    reject_symlink_path(path).map_err(|e| format!("收件箱资料包路径无效：{e}"))?;
    read_regular_file_nofollow(path, MAX_TRANSIT_KOEPACK_BYTES)
        .map_err(|e| format!("无法读取资料包：{e}"))
}

fn is_safe_portable_record_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn pack_payload_digest(pack: &MaterialPack) -> String {
    let mut sha = Sha256::new();
    sha.update(pack.material.content_hash.to_ascii_lowercase().as_bytes());
    sha.update(b"\0");
    sha.update(pack.material.title.trim().as_bytes());
    sha.update(b"\0");
    if let Some(ref mode) = pack.material.mode {
        sha.update(mode.trim().as_bytes());
    }
    sha.update(b"\0");
    if let Some(ref rid) = pack.material.record_id {
        sha.update(rid.trim().as_bytes());
    }
    sha.update(b"\0");
    if let (Some(ref run_id), Some(ord)) = (
        &pack.material.all_day_run_id,
        pack.material.all_day_ordinal,
    ) {
        sha.update(run_id.trim().as_bytes());
        sha.update(&ord.to_le_bytes());
    }
    sha.update(b"\n");
    for seg in &pack.segments {
        sha.update(&seg.start_ms.to_le_bytes());
        sha.update(&seg.end_ms.to_le_bytes());
        if let Some(ref sp) = seg.speaker {
            sha.update(sp.trim().as_bytes());
        }
        sha.update(b"\0");
        sha.update(seg.text.trim().as_bytes());
        sha.update(b"\n");
    }
    sha.update(b"--bm--\n");
    for &bm in &pack.bookmarks_ms {
        sha.update(&bm.to_le_bytes());
    }
    sha.update(b"--hl--\n");
    for &hl in &pack.highlighted_ordinals {
        sha.update(&hl.to_le_bytes());
    }
    sha.update(b"--mins--\n");
    if let Some(ref mins) = pack.minutes {
        sha.update(mins.current.source_hash.as_bytes());
        sha.update(b"\0");
        sha.update(mins.current.text.as_bytes());
    }
    sha.finalize_hex()
}

fn list_sorted_koepacks_in_dir(dir: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(scan_koepacks_in_dir(dir)?.ready_packs)
}

fn scan_koepacks_in_dir(dir: &Path) -> Result<InboxDirScan, String> {
    reject_symlink_path(dir).map_err(|e| format!("目录路径无效：{e}"))?;
    let meta = match fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(InboxDirScan::default());
        }
        Err(e) => return Err(format!("无法读取收件箱目录：{e}")),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err("收件箱同步路径必须是常规文件夹".into());
    }
    let entries = fs::read_dir(dir).map_err(|e| format!("无法遍历收件箱目录：{e}"))?;
    let mut files = Vec::new();
    let mut pending_cloud_count = 0u64;
    for entry in entries {
        let entry = entry.map_err(|e| format!("无法读取目录项：{e}"))?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let is_ready_name = is_valid_koepack_entry_name(name);
        let is_cloud_placeholder = !is_ready_name && is_pending_icloud_koepack_placeholder(name);
        if !is_ready_name && !is_cloud_placeholder {
            continue;
        }
        let path = entry.path();
        let item_meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("无法读取资料包属性：{e}")),
        };
        if item_meta.file_type().is_symlink() || !item_meta.file_type().is_file() {
            continue;
        }
        if is_cloud_placeholder || is_dataless_metadata(&item_meta) {
            pending_cloud_count = pending_cloud_count.saturating_add(1);
            continue;
        }
        files.push((name.to_owned(), path));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(InboxDirScan {
        ready_packs: files.into_iter().map(|(_, p)| p).collect(),
        pending_cloud_count,
    })
}

fn epoch_to_iso8601(epoch_sec: u64) -> String {
    i64::try_from(epoch_sec)
        .ok()
        .and_then(|sec| DateTime::<Utc>::from_timestamp(sec, 0))
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string())
}

fn parse_iso8601_epoch_sec(raw: &str) -> Option<u64> {
    let parsed = DateTime::parse_from_rfc3339(raw.trim()).ok()?;
    u64::try_from(parsed.timestamp()).ok().filter(|&ts| ts > 0)
}

fn sha256_regular_file(path: &Path) -> Option<String> {
    if reject_symlink_path(path).is_err() {
        return None;
    }
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let mut sha = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => sha.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    Some(sha.finalize_hex())
}

fn canonical_record_content_hash(root: &Path, id: &str, record: &ProductRecord) -> (String, Option<String>) {
    if let Ok(opus_p) = recording_assets::opus_path(root, id) {
        if let Some(digest) = sha256_regular_file(&opus_p) {
            return (digest, Some(".opus".to_string()));
        }
    }
    if let Ok(wav_p) = recording_assets::audio_path(root, id) {
        if let Some(digest) = sha256_regular_file(&wav_p) {
            return (digest, Some(".wav".to_string()));
        }
    }
    let mut sha = Sha256::new();
    for seg in &record.aggregate.spine {
        sha.update(&seg.start_ms.to_le_bytes());
        sha.update(&seg.end_ms.to_le_bytes());
        if let Some(ref sp) = seg.speaker {
            sha.update(sp.as_bytes());
        }
        sha.update(b"\0");
        sha.update(seg.text.as_bytes());
        sha.update(b"\n");
    }
    (sha.finalize_hex(), None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KoeRuntime;
    use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
    use koe_engine::crypto::{AesCtrStreamDecrypt, DeviceCrypto};
    use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
    use koe_engine::session::REAL_OPUS_20MS_440HZ_PACKET;
    use koe_engine::transport::{OPUS_FRAME_BYTES, SLICE_RECORD_BYTES};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let path = std::env::temp_dir().join(format!(
                "koe-inbox-bridge-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn build_rx_frame(cmd_type: u8, cmd_id: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::from(RX_MAGIC);
        frame.extend_from_slice(&[0x01, cmd_type, cmd_id]);
        frame.extend_from_slice(&u16::try_from(payload.len() + 10).unwrap().to_le_bytes());
        frame.extend_from_slice(payload);
        frame.push(ProtocolFrame::checksum(&frame));
        frame
    }

    fn build_telemetry_rx() -> Vec<u8> {
        let mut pkt = Vec::from(RX_MAGIC);
        pkt.extend_from_slice(&[0x01, 0x01, 0x01, 0x00, 0x00, 1, 8, 0]);
        pkt.extend_from_slice(b"04.92");
        pkt.extend_from_slice(b"D3200COLLAR00001");
        pkt.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
        pkt.extend_from_slice(&(60u32 * 1024 * 1024).to_le_bytes());
        pkt.push(0);
        pkt.extend_from_slice(b"2.1.0");
        pkt.push(9);
        pkt.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x63, 0x9D, 0, 0, 0, 0, 0, 0]);
        pkt.extend_from_slice(b"1.0.0");
        let total_len = (pkt.len() + 1) as u16;
        pkt[7] = (total_len & 0xFF) as u8;
        pkt[8] = ((total_len >> 8) & 0xFF) as u8;
        let csum = ProtocolFrame::checksum(&pkt);
        pkt.push(csum);
        pkt
    }

    fn connect_simulated_bean(
        runtime: &mut KoeRuntime,
        connection_id: &str,
        now: u64,
    ) -> [u8; 32] {
        let _ = runtime.dispatch_json(
            &json!({
                "type": "device_event",
                "event": "connecting",
                "connectionId": connection_id,
                "deviceName": "Soundcore Work"
            })
            .to_string(),
            now,
        );
        let ready = runtime.dispatch_json(
            &json!({
                "type": "device_event",
                "event": "ready",
                "connectionId": connection_id,
                "deviceName": "Soundcore Work"
            })
            .to_string(),
            now,
        );
        let snap: Value = serde_json::from_str(&ready).unwrap();
        assert!(snap["error"].is_null());

        let outbound = runtime.drain_outbound_ble_frames();
        let ecdh_tx = outbound
            .iter()
            .find(|f| f.len() >= 75 && f[5] == 0x2E && f[6] == 0x01)
            .unwrap();
        let client_pub = &ecdh_tx[9..74];
        let bean_priv = [0x24u8; 32];
        let bean_pub = DeviceCrypto::p256_public_key(&bean_priv).unwrap();
        let shared = DeviceCrypto::p256_ecdh_shared_secret(&bean_priv, client_pub).unwrap();
        let mut ecdh_payload = Vec::with_capacity(97);
        ecdh_payload.extend_from_slice(&bean_pub);
        ecdh_payload.extend_from_slice(&shared);
        let derived = DeviceCrypto::hkdf_sha256(&shared, &[1, 2, 3], &[1, 2, 3], 32);
        let mut session_key = [0u8; 32];
        session_key.copy_from_slice(&derived);

        runtime.ingest_ble_chunk(&build_rx_frame(0x2E, 0x01, &ecdh_payload), now);
        runtime.ingest_ble_chunk(&build_telemetry_rx(), now);
        runtime.ingest_ble_chunk(&build_rx_frame(0x1B, 0x0E, &[0, 0]), now);
        session_key
    }

    fn build_sample_pack(file_id: Option<u32>, seed_tag: &str, title: &str) -> (MaterialPack, Vec<u8>) {
        let pack = MaterialPack {
            version: 2,
            exported_at_iso: "2026-12-13T10:15:00Z".to_string(),
            material: PackMaterialMeta {
                content_hash: sha256_hex(seed_tag.as_bytes()),
                title: title.to_string(),
                source: if file_id.is_some() {
                    "bean".to_string()
                } else {
                    "phone".to_string()
                },
                device_file_id: file_id,
                recorded_at_iso: Some("2026-12-13T10:00:00Z".to_string()),
                audio_extension: Some(".opus".to_string()),
                duration_ms: Some(1_000),
                mode: Some("quick_note".to_string()),
                record_id: None,
                all_day_run_id: None,
                all_day_ordinal: None,
            },
            segments: vec![
                PortableSegment {
                    text: "手机端先传轻量文本资料包到桌面收件箱。".to_string(),
                    start_ms: 0,
                    end_ms: 500,
                    speaker: Some("Xianwei".to_string()),
                },
                PortableSegment {
                    text: "蓝牙连接录音豆后补齐原始音频且绝不重复转写。".to_string(),
                    start_ms: 500,
                    end_ms: 1_000,
                    speaker: None,
                },
            ],
            bookmarks_ms: vec![200],
            highlighted_ordinals: vec![1],
            minutes: None,
        };
        let encoded = encode_text_koepack_v2(&pack).expect("encode sample pack");
        (pack, encoded)
    }

    fn build_test_head_rx(
        session_key: &[u8; 32],
        file_id: u32,
        file_size: u32,
        file_key: &[u8; 32],
        file_nonce: &[u8; 16],
    ) -> Vec<u8> {
        let mut plain_key_mat = Vec::with_capacity(46);
        plain_key_mat.extend_from_slice(b"soundcored3200");
        plain_key_mat.extend_from_slice(file_key);
        let session_nonce = [0x33u8; 16];
        let enc_file_key =
            DeviceCrypto::aes_ctr_decrypt(&plain_key_mat, session_key, &session_nonce).unwrap();
        let mut payload = Vec::with_capacity(87);
        payload.extend_from_slice(&file_id.to_le_bytes());
        payload.extend_from_slice(&file_size.to_le_bytes());
        payload.extend_from_slice(file_nonce);
        payload.extend_from_slice(&enc_file_key);
        payload.extend_from_slice(&session_nonce);
        payload.push(0);
        build_rx_frame(0x1A, 0x07, &payload)
    }

    fn build_test_encrypted_slices_rx(
        file_key: &[u8; 32],
        file_nonce: &[u8; 16],
        count: u32,
    ) -> Vec<u8> {
        let decryptor = AesCtrStreamDecrypt::new(file_key, file_nonce).unwrap();
        let mut payload = Vec::with_capacity((count as usize) * SLICE_RECORD_BYTES);
        for seq in 0..count {
            payload.extend_from_slice(&seq.to_le_bytes());
            payload.push(0);
            let mut opus = [0u8; OPUS_FRAME_BYTES];
            opus[..REAL_OPUS_20MS_440HZ_PACKET.len()]
                .copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
            decryptor.decrypt_contiguous_in_place(&mut opus, seq);
            payload.extend_from_slice(&opus);
            payload.push(0);
        }
        build_rx_frame(0x1A, 0x08, &payload)
    }

    #[test]
    fn reading_note_koepack_v2_restores_chapters_without_transcription() {
        let sandbox = Sandbox::new();
        let inbox = sandbox.0.join("notes");
        fs::create_dir_all(&inbox).unwrap();
        let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
        let now = 1_800_000_000;
        runtime.dispatch_json(
            &json!({
                "type": "configure_inbox_sync", "enabled": true, "inboxDir": inbox
            })
            .to_string(),
            now,
        );
        let (mut pack, _) = build_sample_pack(None, "reading", "读书笔记");
        pack.segments[0].text = "先读目录。".into();
        pack.segments[1].text = "再梳理各章论据。".into();
        let sources: Vec<_> = pack.segments.iter().map(|s| s.text.clone()).collect();
        pack.minutes = Some(PackMinutes {
            current: PortableMinutesEntry {
                text: json!({
                    "schemaVersion": 2, "title": "读书笔记", "overview": "先读目录，再梳理论据。",
                    "topics": [{"text": "阅读方法", "summary": "先读目录", "sources": ["S1"],
                        "points": [{"text": "梳理各章论据", "sources": ["S2"]}]}],
                    "decisions": [], "actions": [], "questions": [], "terms": [], "reviewItems": []
                })
                .to_string(),
                source_hash: sha256_hex(sources.join("\n").as_bytes()),
                sources,
                model: "test".into(),
                instruction: String::new(),
                created_at_iso: pack.exported_at_iso.clone(),
                edited_at_iso: None,
                template_id: Some("minutes".into()),
                template_version: 2,
                is_draft: false,
            },
            history: Vec::new(),
        });
        let bytes = encode_text_koepack_v2(&pack).unwrap();
        fs::write(inbox.join("reading.koepack"), bytes).unwrap();
        assert_eq!(
            runtime.poll_inbox_manual(now + 1).unwrap().newly_ingested,
            1
        );
        let id = runtime.query_headers(RecordQuery::All)[0].id();
        let detail = runtime.record_detail_json(id).unwrap();
        assert_eq!(detail["segments"][1]["text"], pack.segments[1].text);
        assert_eq!(
            detail["structuredMinutes"]["chapters"][0]["segmentId"],
            "S1"
        );
        assert_eq!(
            detail["structuredMinutes"]["topics"][0]["points"][0]["citations"][0],
            "S2"
        );
        assert!(!runtime.processing.has_pending_transcription(id));
    }

    #[test]
    fn inbox_bridge_fault_injection_keeps_transit_pack_and_recovers_cleanly_on_next_poll() {
        let sandbox = Sandbox::new();
        let inbox_dir = sandbox.0.join("transit-inbox");
        fs::create_dir_all(&inbox_dir).unwrap();
        let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
        let now = 1_800_000_000u64;

        let cfg = runtime.dispatch_json(
            &json!({
                "type": "configure_inbox_sync",
                "enabled": true,
                "inboxDir": inbox_dir.to_string_lossy()
            })
            .to_string(),
            now,
        );
        let cfg_snap: Value = serde_json::from_str(&cfg).unwrap();
        assert!(cfg_snap["error"].is_null());

        let (_, pack_bytes) = build_sample_pack(Some(1_763_100_001), "fault-pack-1", "故障注入恢复");
        let pack_file = inbox_dir.join("001-fault.koepack");
        fs::write(&pack_file, &pack_bytes).unwrap();

        {
            let _fault = arm_fs_fault(FsFaultPoint::AtomicWrite, 0, "simulated power loss on commit");
            let err = runtime.poll_inbox_manual(now + 1);
            assert!(err.is_err(), "commit fault must return Err");
        }
        assert!(
            pack_file.is_file(),
            "transit .koepack must remain untouched in inbox_dir when commit fails"
        );
        assert_eq!(runtime.query_headers(RecordQuery::All).len(), 0);

        {
            let _fault = arm_fs_fault(
                FsFaultPoint::AtomicRename,
                1,
                "simulated crash persisting inbox-bridge.json",
            );
            let err = runtime.poll_inbox_manual(now + 2);
            assert!(
                err.is_err(),
                "inbox-bridge.json persistence fault must return Err before unlink"
            );
        }
        assert!(
            pack_file.is_file(),
            "transit .koepack must remain untouched when inbox-bridge.json write fails"
        );

        let recovered = runtime.poll_inbox_manual(now + 3).expect("clean recovery poll");
        assert_eq!(recovered.newly_ingested, 1);
        assert!(
            !pack_file.exists(),
            "transit .koepack must be unlinked after durable commit"
        );
        let all = runtime.query_records(RecordQuery::All);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].aggregate.spine.len(), 2);
        assert!(all[0].has_highlights());
    }

    #[test]
    fn inbox_bridge_dedups_repeated_drop_and_attaches_subsequent_ble_opus_with_zero_asr_jobs() {
        let sandbox = Sandbox::new();
        let inbox_dir = sandbox.0.join("dedup-inbox");
        fs::create_dir_all(&inbox_dir).unwrap();
        let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
        let now = 1_800_000_100u64;

        let _ = runtime.dispatch_json(
            &json!({
                "type": "configure_inbox_sync",
                "enabled": true,
                "inboxDir": inbox_dir.to_string_lossy()
            })
            .to_string(),
            now,
        );

        let fid = 1_763_200_555u32;
        let (_, pack_bytes) = build_sample_pack(Some(fid), "bean-dedup-555", "先传文本再补蓝牙音频");
        let first_drop = inbox_dir.join("first.koepack");
        fs::write(&first_drop, &pack_bytes).unwrap();

        let first_res = runtime.poll_inbox_manual(now + 1).unwrap();
        assert_eq!(first_res.newly_ingested, 1);
        assert!(!first_drop.exists());
        assert_eq!(runtime.query_headers(RecordQuery::All).len(), 1);
        assert_eq!(runtime.pending_mcp_jobs().len(), 0);
        let record_id = runtime.query_headers(RecordQuery::All)[0].id().to_owned();
        assert!(!runtime.processing.is_auto_transcribe_queued(&record_id));

        let dup_drop = inbox_dir.join("duplicate-copy.koepack");
        fs::write(&dup_drop, &pack_bytes).unwrap();
        let dup_res = runtime.poll_inbox_manual(now + 2).unwrap();
        assert_eq!(dup_res.newly_ingested, 0);
        assert_eq!(dup_res.removed_duplicates, 1);
        assert!(!dup_drop.exists());
        assert_eq!(runtime.query_headers(RecordQuery::All).len(), 1);
        assert!(!runtime.processing.is_auto_transcribe_queued(&record_id));
        assert_eq!(runtime.inbox_sync_dto(now + 2).ingested_count, 1);

        let sk = connect_simulated_bean(&mut runtime, "ble-attach", now + 3);
        let _ = runtime.drain_outbound_ble_frames();

        let slices = 50u32;
        let duration_ms = slices * 20;
        let mut cat_bytes = Vec::new();
        cat_bytes.extend_from_slice(&1u16.to_le_bytes());
        cat_bytes.extend_from_slice(&fid.to_le_bytes());
        cat_bytes.extend_from_slice(&(fid + 5).to_le_bytes());
        cat_bytes.extend_from_slice(&duration_ms.to_le_bytes());
        runtime.ingest_ble_chunk(&build_rx_frame(0x1B, 0x0E, &cat_bytes), now + 4);
        assert!(
            !runtime.drain_outbound_ble_frames().is_empty(),
            "auto offline pull should pull missing .opus for text-only Bean record"
        );

        let file_key = [0x42u8; 32];
        let file_nonce = [0x24u8; 16];
        let wire_bytes = slices * (SLICE_RECORD_BYTES as u32);
        runtime.ingest_ble_chunk(
            &build_test_head_rx(&sk, fid, wire_bytes, &file_key, &file_nonce),
            now + 5,
        );
        runtime.ingest_ble_chunk(
            &build_test_encrypted_slices_rx(&file_key, &file_nonce, slices),
            now + 5,
        );
        runtime.ingest_ble_chunk(&build_rx_frame(0x1A, 0x0A, &fid.to_le_bytes()), now + 6);

        let headers = runtime.query_headers(RecordQuery::All);
        assert_eq!(
            headers.len(),
            1,
            "BLE pull of matching file_id must attach to existing record with 0 duplicates"
        );
        assert_eq!(headers[0].id(), record_id);
        assert!(
            recording_assets::opus_path(&sandbox.0, &record_id)
                .unwrap()
                .is_file(),
            ".opus audio must be attached to existing record"
        );
        assert!(
            !runtime.processing.is_auto_transcribe_queued(&record_id),
            "attaching .opus to already-transcribed .koepack record must queue 0 ASR jobs"
        );
        assert_eq!(runtime.pending_mcp_jobs().len(), 0);
        let hydrated = runtime.record(&record_id).unwrap();
        assert_eq!(hydrated.aggregate.spine.len(), 2);
        assert_eq!(
            hydrated.aggregate.spine.first().unwrap().speaker.as_deref(),
            Some("Xianwei")
        );
    }

    #[test]
    fn mobile_outbox_stages_completed_records_and_acks_export() {
        let sandbox = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
        let now = 1_800_000_200u64;

        let _ = runtime.dispatch_json(
            &json!({
                "type": "sync_app_metadata",
                "version": "1.0.0",
                "build": "100",
                "platform": "ios",
                "hostDisplayName": "iPhone"
            })
            .to_string(),
            now,
        );
        assert_eq!(runtime.effective_audio_retention_days(), 7);

        runtime
            .commit(|w| {
                w.insert_record(
                    "mob-note-1".into(),
                    "手机闪记同步".into(),
                    RecordOrigin::Bean,
                    1_763_300_111,
                    now,
                    3_000,
                )?;
                w.append_transcript("mob-note-1", "手机后台已完成转写。", 0, 3_000, "apple")?;
                Ok(())
            })
            .unwrap();

        let shared_icloud_inbox = sandbox.0.join("icloud-koe-inbox");
        fs::create_dir_all(&shared_icloud_inbox).unwrap();
        let snap_raw = runtime.dispatch_json(
            &json!({
                "type": "configure_inbox_sync",
                "enabled": true,
                "inboxDir": shared_icloud_inbox.to_string_lossy()
            })
            .to_string(),
            now + 1,
        );
        let snap: Value = serde_json::from_str(&snap_raw).unwrap();
        let pending_arr = snap["inboxSync"]["outboxPendingFiles"].as_array().unwrap();
        assert_eq!(pending_arr.len(), 1);
        let expected_outbox_path = pending_arr[0].as_str().unwrap().to_string();
        let outbox_file_name = Path::new(&expected_outbox_path)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(outbox_file_name.starts_with("mob-note-1--"));
        assert!(outbox_file_name.ends_with(".koepack"));

        let err_ack_raw = runtime.dispatch_json(
            &json!({
                "type": "ack_inbox_outbox_export",
                "fileName": outbox_file_name,
                "error": "iCloud Drive 尚未就绪"
            })
            .to_string(),
            now + 2,
        );
        let err_ack: Value = serde_json::from_str(&err_ack_raw).unwrap();
        assert_eq!(err_ack["inboxSync"]["lastError"], "iCloud Drive 尚未就绪");
        assert_eq!(
            err_ack["inboxSync"]["outboxPendingFiles"],
            json!([expected_outbox_path])
        );

        let exported_transit = shared_icloud_inbox.join(&outbox_file_name);
        fs::copy(&expected_outbox_path, &exported_transit).unwrap();

        let ok_ack_raw = runtime.dispatch_json(
            &json!({
                "type": "ack_inbox_outbox_export",
                "fileName": outbox_file_name
            })
            .to_string(),
            now + 3,
        );
        let ok_ack: Value = serde_json::from_str(&ok_ack_raw).unwrap();
        assert!(ok_ack["inboxSync"]["lastError"].is_null());
        assert_eq!(ok_ack["inboxSync"]["outboxPendingFiles"], json!([]));
        assert_eq!(ok_ack["inboxSync"]["exportedCount"], 1);

        let _ = runtime.poll_inbox_on_timer(2_000, now + 5);
        assert!(
            exported_transit.is_file(),
            "mobile producer must never self-consume or unlink transit .koepack exported to shared iCloud inboxDir"
        );
        assert_eq!(runtime.inbox_sync_dto(now + 5).ingested_count, 0);

        let note_snap_raw = runtime.dispatch_json(
            &json!({
                "type": "create_note",
                "title": "后台秒传新笔记",
                "text": "无需等待定时器即可在意图返回快照中直接带出待导出资料包。"
            })
            .to_string(),
            now + 6,
        );
        let note_snap: Value = serde_json::from_str(&note_snap_raw).unwrap();
        assert!(note_snap["error"].is_null(), "{}", note_snap["error"]);
        assert_eq!(
            note_snap["inboxSync"]["outboxPendingFiles"]
                .as_array()
                .unwrap()
                .len(),
            1,
            "dispatch_message must immediately stage newly completed mobile records before projecting snapshot"
        );
    }

    #[test]
    fn inbox_bridge_perf() {
        let phrase_40 = "录音豆在手机后台完成流式转写并通过收件箱将纯文本资料包毫秒级同步到桌面端工作区。";
        assert_eq!(phrase_40.chars().count(), 40);
        let five_min_segments: Vec<PortableSegment> = (0..25u64)
            .map(|i| PortableSegment {
                text: phrase_40.to_string(),
                start_ms: i * 12_000,
                end_ms: (i + 1) * 12_000,
                speaker: (i % 4 == 0).then(|| "发言人 1".to_string()),
            })
            .collect();
        let five_min_pack = MaterialPack {
            version: 2,
            exported_at_iso: "2026-12-13T10:05:00Z".to_string(),
            material: PackMaterialMeta {
                content_hash: sha256_hex(b"perf-5min"),
                title: "五分钟随心闪记".to_string(),
                source: "bean".to_string(),
                device_file_id: Some(1_763_500_001),
                recorded_at_iso: Some("2026-12-13T10:00:00Z".to_string()),
                audio_extension: Some(".opus".to_string()),
                duration_ms: Some(300_000),
                mode: Some("quick_note".to_string()),
                record_id: None,
                all_day_run_id: None,
                all_day_ordinal: None,
            },
            segments: five_min_segments,
            bookmarks_ms: vec![60_000, 180_000],
            highlighted_ordinals: vec![2, 10],
            minutes: None,
        };
        let five_min_encoded = encode_text_koepack_v2(&five_min_pack).unwrap();
        assert!(
            five_min_encoded.len() < 16 * 1024,
            "5-min pack bytes {} >= 16384",
            five_min_encoded.len()
        );

        let phrase_50 = "录音豆在手机后台完成流式转写并通过收件箱将纯文本资料包毫秒级同步到桌面端工作区并且保留原文时间戳。好";
        assert_eq!(phrase_50.chars().count(), 50);
        let one_hour_segments: Vec<PortableSegment> = (0..240u64)
            .map(|i| PortableSegment {
                text: phrase_50.to_string(),
                start_ms: i * 15_000,
                end_ms: (i + 1) * 15_000,
                speaker: (i % 3 == 0).then(|| format!("发言人 {}", (i % 2) + 1)),
            })
            .collect();
        let cjk_total: usize = one_hour_segments.iter().map(|s| s.text.chars().count()).sum();
        assert_eq!(cjk_total, 12_000);

        let one_hour_pack = MaterialPack {
            version: 2,
            exported_at_iso: "2026-12-13T11:00:00Z".to_string(),
            material: PackMaterialMeta {
                content_hash: sha256_hex(b"perf-1hr"),
                title: "一小时产品架构评审".to_string(),
                source: "bean".to_string(),
                device_file_id: Some(1_763_500_002),
                recorded_at_iso: Some("2026-12-13T10:00:00Z".to_string()),
                audio_extension: Some(".opus".to_string()),
                duration_ms: Some(3_600_000),
                mode: Some("meeting".to_string()),
                record_id: None,
                all_day_run_id: None,
                all_day_ordinal: None,
            },
            segments: one_hour_segments,
            bookmarks_ms: vec![300_000, 1_200_000, 2_400_000],
            highlighted_ordinals: vec![1, 60, 120, 180],
            minutes: None,
        };
        let one_hour_encoded = encode_text_koepack_v2(&one_hour_pack).unwrap();
        assert!(
            one_hour_encoded.len() <= 100 * 1024,
            "1-hr pack bytes {} > 102400",
            one_hour_encoded.len()
        );

        let one_hour_sources: Vec<String> = one_hour_pack
            .segments
            .iter()
            .map(|s| s.text.clone())
            .collect();
        let one_hour_source_hash = sha256_hex(one_hour_sources.join("\n").as_bytes());
        let mut one_hour_with_minutes_pack = one_hour_pack.clone();
        one_hour_with_minutes_pack.minutes = Some(PackMinutes {
            current: PortableMinutesEntry {
                text: r#"{"schemaVersion":2,"title":"一小时产品架构评审","overview":"移动端完成转写与纪要后以纯文本资料包同步到桌面收件箱。","topics":[{"text":"纯文字收件箱投递","sources":["S1","S120"],"summary":"零音频附件毫秒级同步","points":[{"text":"入库后原子删除中转包","sources":["S1"]},{"text":"蓝牙连接录音豆后按 file_id 无损补挂原声","sources":["S240"]}]}],"terms":[{"name":"koepack","note":"便携资料包","heard":[],"sources":["S1"]}],"decisions":[{"text":"桌面默认保留 30 天、移动端默认保留 7 天","sources":["S60"]}],"actions":[{"text":"校验 50 包批量入库耗时小于 500 毫秒","owner":"Xianwei","due":null,"sources":["S180"]}],"questions":[]}"#.to_string(),
                source_hash: one_hour_source_hash,
                model: "deepseek-chat".to_string(),
                instruction: String::new(),
                sources: one_hour_sources,
                created_at_iso: "2026-12-13T11:00:05Z".to_string(),
                edited_at_iso: None,
                template_id: Some("minutes".to_string()),
                template_version: 2,
                is_draft: false,
            },
            history: Vec::new(),
        });
        let one_hour_with_minutes_encoded =
            encode_text_koepack_v2(&one_hour_with_minutes_pack).unwrap();
        assert!(
            one_hour_with_minutes_encoded.len() <= 100 * 1024,
            "1-hr pack with minutes bytes {} > 102400",
            one_hour_with_minutes_encoded.len()
        );

        let sandbox = Sandbox::new();
        let inbox_dir = sandbox.0.join("perf-inbox");
        fs::create_dir_all(&inbox_dir).unwrap();
        let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
        let now = 1_800_000_500u64;

        let _ = runtime.dispatch_json(
            &json!({
                "type": "configure_inbox_sync",
                "enabled": true,
                "inboxDir": inbox_dir.to_string_lossy()
            })
            .to_string(),
            now,
        );

        for idx in 0..50u32 {
            let mut pack = five_min_pack.clone();
            pack.material.device_file_id = Some(1_763_600_000 + idx);
            pack.material.content_hash = sha256_hex(format!("perf-batch-{idx}").as_bytes());
            pack.material.title = format!("批量同步测试 #{idx:02}");
            let bytes = encode_text_koepack_v2(&pack).unwrap();
            fs::write(inbox_dir.join(format!("pack-{idx:03}.koepack")), bytes).unwrap();
        }

        let start = Instant::now();
        let outcome = runtime.poll_inbox_manual(now + 1).expect("50-pack batch ingest");
        let elapsed_ms = start.elapsed().as_secs_f64() * 1_000.0;

        println!(
            "KOE_PR4_PERF five_min_pack_bytes={} one_hr_pack_bytes={} one_hr_with_minutes_pack_bytes={} batch_50_ingest_ms={:.2}",
            five_min_encoded.len(),
            one_hour_encoded.len(),
            one_hour_with_minutes_encoded.len(),
            elapsed_ms
        );

        assert_eq!(outcome.newly_ingested, 50);
        assert_eq!(runtime.query_headers(RecordQuery::Live).len(), 50);
        #[cfg(not(debug_assertions))]
        assert!(
            elapsed_ms <= 500.0,
            "50-pack batch ingest took {elapsed_ms:.2} ms (> 500 ms budget)"
        );
    }

    #[test]
    fn inbox_bridge_handles_incremental_minutes_highlights_order_b_and_all_day_splits() {
        use koe_engine::minutes::parse_meeting_minutes_json;
        use koe_engine::product::{AllDaySegment, AnalysisStage, SourceRef};

        let mobile_box = Sandbox::new();
        let mac_box = Sandbox::new();
        let mac_inbox = mac_box.0.join("mac-inbox");
        fs::create_dir_all(&mac_inbox).unwrap();
        let now = 1_800_200_000u64;

        let mut mobile = KoeRuntime::open(&mobile_box.0).unwrap();
        let _ = mobile.dispatch_json(
            &json!({
                "type": "sync_app_metadata",
                "version": "2.8.3",
                "build": "100",
                "platform": "ios",
                "hostDisplayName": "iPhone"
            })
            .to_string(),
            now,
        );
        recording_assets::save_opus(&mobile_box.0, "bean-901-inc", b"OggS-fixed-mobile-audio")
            .unwrap();
        mobile
            .commit(|w| {
                w.insert_record(
                    "bean-901-inc".into(),
                    "录音 1763900901".into(),
                    RecordOrigin::Bean,
                    1_763_900_901,
                    now,
                    4_000,
                )?;
                w.append_transcript("bean-901-inc", "初版转写第一句。", 0, 2_000, "apple")?;
                w.append_transcript("bean-901-inc", "初版转写第二句。", 2_000, 4_000, "apple")?;
                Ok(())
            })
            .unwrap();

        let mob_snap1: Value = serde_json::from_str(&mobile.dispatch_json(
            &json!({"type": "configure_inbox_sync", "enabled": true}).to_string(),
            now + 1,
        ))
        .unwrap();
        let v1_path = mob_snap1["inboxSync"]["outboxPendingFiles"][0]
            .as_str()
            .unwrap()
            .to_string();
        let v1_name = Path::new(&v1_path)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        fs::copy(&v1_path, mac_inbox.join(&v1_name)).unwrap();

        let mut mac = KoeRuntime::open(&mac_box.0).unwrap();
        let _ = mac.dispatch_json(
            &json!({
                "type": "configure_inbox_sync",
                "enabled": true,
                "inboxDir": mac_inbox.to_string_lossy()
            })
            .to_string(),
            now + 2,
        );
        let mac_rec_v1 = mac.record("bean-901-inc").expect("v1 ingested on Mac");
        assert!(!mac_rec_v1.has_highlights());
        assert!(mac_rec_v1.aggregate.minutes.is_none());

        mobile
            .commit(|w| {
                w.rename_record("bean-901-inc", "补充重点与正式纪要")?;
                let seg1 = koe_engine::domain::SegmentId::new(1).unwrap();
                let _ = w.edit_segment_text(
                    &SourceRef {
                        record_id: "bean-901-inc".into(),
                        segment_id: seg1,
                    },
                    "修订后转写第一句。",
                )?;
                w.add_highlight(SourceRef {
                    record_id: "bean-901-inc".into(),
                    segment_id: seg1,
                })?;
                let key = w.begin_analysis("bean-901-inc", AnalysisStage::Summarizing)?;
                let mins = parse_meeting_minutes_json(
                    r#"{"schemaVersion":2,"title":"正式纪要","overview":"手机端生成纪要后增量同步到桌面","topics":[{"text":"增量同步","summary":"即使原声哈希不变也能投递纪要与重点","sources":["S1","S2"]}],"decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
                    &w.record("bean-901-inc").unwrap().aggregate.spine,
                )
                .unwrap();
                w.complete_summary(&key, mins)?;
                Ok(())
            })
            .unwrap();
        let _ = mobile.poll_inbox_on_timer(1_000, now + 3);
        let mob_dto2 = mobile.inbox_sync_dto(now + 3);
        assert_eq!(mob_dto2.outbox_pending_files.len(), 1);
        let v2_path = mob_dto2.outbox_pending_files[0].clone();
        let v2_name = Path::new(&v2_path)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_ne!(v1_name, v2_name);

        let _ = mobile.dispatch_json(
            &json!({"type": "ack_inbox_outbox_export", "fileName": v1_name}).to_string(),
            now + 4,
        );
        assert!(
            Path::new(&v2_path).is_file(),
            "late async ack of v1 must never unlink staged v2 outbox file"
        );
        fs::copy(&v2_path, mac_inbox.join(&v2_name)).unwrap();

        let mac_res_v2 = mac.poll_inbox_manual(now + 5).unwrap();
        assert_eq!(mac_res_v2.newly_ingested, 1);
        let mac_rec_v2 = mac.record("bean-901-inc").unwrap();
        assert_eq!(mac_rec_v2.title, "补充重点与正式纪要");
        assert_eq!(mac_rec_v2.aggregate.spine.first().unwrap().text, "修订后转写第一句。");
        assert!(mac_rec_v2.has_highlights());
        assert!(mac_rec_v2.aggregate.minutes.is_some());

        mac.commit(|w| {
            w.insert_record(
                "bean-902-orderb".into(),
                "录音 1763900902".into(),
                RecordOrigin::Bean,
                1_763_900_902,
                now,
                5_000,
            )?;
            let _ = w.begin_analysis("bean-902-orderb", AnalysisStage::Transcribing)?;

            w.insert_record(
                "bean-903-1-aaaaaaaaaaaa".into(),
                "录音 1763900903".into(),
                RecordOrigin::Bean,
                1_763_900_903,
                now,
                200_000,
            )?;
            w.group_all_day(
                "bean-903-1-aaaaaaaaaaaa",
                AllDaySegment {
                    run_id: "bean-903".into(),
                    ordinal: 1,
                },
            )?;
            w.insert_record(
                "bean-903-2-bbbbbbbbbbbb".into(),
                "录音 1763900903".into(),
                RecordOrigin::Bean,
                1_763_900_903,
                now + 200,
                220_000,
            )?;
            w.group_all_day(
                "bean-903-2-bbbbbbbbbbbb",
                AllDaySegment {
                    run_id: "bean-903".into(),
                    ordinal: 2,
                },
            )?;

            w.insert_record(
                "archived-poison".into(),
                "归档保护".into(),
                RecordOrigin::Bean,
                1_763_900_904,
                now,
                2_000,
            )?;
            w.append_transcript("archived-poison", "已归档不可改", 0, 2_000, "qwen")?;
            w.set_record_archived("archived-poison", true)?;
            Ok(())
        })
        .unwrap();
        mac.processing.enqueue_auto_transcribe([
            "bean-902-orderb".to_string(),
            "bean-903-1-aaaaaaaaaaaa".to_string(),
            "bean-903-2-bbbbbbbbbbbb".to_string(),
        ]);

        let (mut pack_order_b, _) =
            build_sample_pack(Some(1_763_900_902), "order-b-902", "OrderB手机已完成");
        let ob_sources: Vec<String> = pack_order_b.segments.iter().map(|s| s.text.clone()).collect();
        pack_order_b.minutes = Some(PackMinutes {
            current: PortableMinutesEntry {
                text: r#"{"schemaVersion":2,"title":"OrderB纪要","overview":"在途转写被安全撤销且纪要正常入库","topics":[{"text":"OrderB","summary":"不丢纪要不拼接双份转写","sources":["S1"]}],"decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#.into(),
                source_hash: sha256_hex(ob_sources.join("\n").as_bytes()),
                model: "deepseek-chat".into(),
                instruction: String::new(),
                sources: ob_sources,
                created_at_iso: "2026-12-13T10:20:00Z".into(),
                edited_at_iso: None,
                template_id: Some("minutes".into()),
                template_version: 2,
                is_draft: false,
            },
            history: Vec::new(),
        });
        fs::write(
            mac_inbox.join("02-order-b.koepack"),
            encode_text_koepack_v2(&pack_order_b).unwrap(),
        )
        .unwrap();

        let (mut pack_poison, _) =
            build_sample_pack(Some(1_763_900_904), "poison-904", "试图修改归档记录");
        pack_poison.material.record_id = Some("archived-poison".into());
        fs::write(
            mac_inbox.join("01-poison.koepack"),
            encode_text_koepack_v2(&pack_poison).unwrap(),
        )
        .unwrap();

        for (idx, seg_id, text) in [
            (1u64, "bean-903-1-aaaaaaaaaaaa", "全天分段一完整内容。"),
            (2u64, "bean-903-2-bbbbbbbbbbbb", "全天分段二完整内容。"),
        ] {
            let (mut split_pack, _) =
                build_sample_pack(Some(1_763_900_903), seg_id, &format!("全天第{idx}段"));
            split_pack.material.mode = Some("all_day".into());
            split_pack.material.record_id = Some(seg_id.into());
            split_pack.material.all_day_run_id = Some("bean-903".into());
            split_pack.material.all_day_ordinal = Some(idx);
            split_pack.segments = vec![PortableSegment {
                text: text.into(),
                start_ms: 0,
                end_ms: 10_000,
                speaker: None,
            }];
            split_pack.highlighted_ordinals = vec![1];
            fs::write(
                mac_inbox.join(format!("03-split-{idx}.koepack")),
                encode_text_koepack_v2(&split_pack).unwrap(),
            )
            .unwrap();
        }

        let batch_outcome = mac.poll_inbox_manual(now + 6).unwrap();
        assert_eq!(
            batch_outcome.newly_ingested,
            3,
            "poison archived pack must not block Order B or multi-segment AllDay packs"
        );
        let ob_rec = mac.record("bean-902-orderb").unwrap();
        assert_eq!(ob_rec.title, "OrderB手机已完成");
        assert_eq!(ob_rec.aggregate.spine.len(), 2);
        assert!(ob_rec.aggregate.minutes.is_some());
        assert!(!mac.processing.is_auto_transcribe_queued("bean-902-orderb"));

        for (seg_id, expected_text) in [
            ("bean-903-1-aaaaaaaaaaaa", "全天分段一完整内容。"),
            ("bean-903-2-bbbbbbbbbbbb", "全天分段二完整内容。"),
        ] {
            let rec = mac.record(seg_id).unwrap();
            assert_eq!(rec.aggregate.spine.first().unwrap().text, expected_text);
            assert!(rec.all_day.is_some());
            assert!(!mac.processing.is_auto_transcribe_queued(seg_id));
        }
        assert_eq!(
            mac.query_headers(RecordQuery::All)
                .into_iter()
                .filter(|h| h.file_id() == 1_763_900_903)
                .count(),
            2,
            "Order B multi-segment AllDay ingest must create 0 duplicate records"
        );
    }

    #[test]
    fn inbox_bridge_dataless_flag_and_placeholder_name_helpers() {
        assert!(is_dataless_st_flags(0x4000_0000));
        assert!(is_dataless_st_flags(0x4000_0002));
        assert!(!is_dataless_st_flags(0));
        assert!(!is_dataless_st_flags(0x0000_0002));

        assert!(is_pending_icloud_koepack_placeholder(
            ".memo-1.koepack.icloud"
        ));
        assert!(is_pending_icloud_koepack_placeholder(
            ".a.icloud.koepack.icloud"
        ));
        assert!(!is_pending_icloud_koepack_placeholder(".koepack.icloud"));
        assert!(!is_pending_icloud_koepack_placeholder("..koepack.icloud"));
        assert!(!is_pending_icloud_koepack_placeholder(
            "memo.koepack.icloud"
        ));
        assert!(!is_pending_icloud_koepack_placeholder(".note.txt.icloud"));
        assert!(!is_pending_icloud_koepack_placeholder("memo.koepack"));
    }

    #[test]
    fn inbox_bridge_counts_icloud_placeholders_and_excludes_them_from_ready_ingest() {
        let sandbox = Sandbox::new();
        let inbox_dir = sandbox.0.join("icloud-placeholder-inbox");
        fs::create_dir_all(&inbox_dir).unwrap();

        fs::write(inbox_dir.join(".pending-1.koepack.icloud"), b"stub").unwrap();
        fs::write(inbox_dir.join(".koepack.icloud"), b"invalid-empty-stem").unwrap();
        fs::write(inbox_dir.join(".note.txt.icloud"), b"unrelated").unwrap();

        let scan_only_stub = scan_koepacks_in_dir(&inbox_dir).unwrap();
        assert!(scan_only_stub.ready_packs.is_empty());
        assert_eq!(scan_only_stub.pending_cloud_count, 1);

        let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
        let now = 1_800_000_500u64;
        let _ = runtime.dispatch_json(
            &json!({
                "type": "configure_inbox_sync",
                "enabled": true,
                "inboxDir": inbox_dir.to_string_lossy()
            })
            .to_string(),
            now,
        );

        let dto_stub_only = runtime.inbox_sync_dto(now + 1);
        assert_eq!(dto_stub_only.pending_transit_count, 1);
        assert_eq!(dto_stub_only.ingested_count, 0);
        assert!(dto_stub_only.last_error.is_none());

        let (_, ready_bytes) = build_sample_pack(None, "icloud-ready-pack", "已下载就绪包");
        fs::write(inbox_dir.join("ready-2.koepack"), &ready_bytes).unwrap();

        let scan_mixed = scan_koepacks_in_dir(&inbox_dir).unwrap();
        assert_eq!(scan_mixed.ready_packs.len(), 1);
        assert_eq!(scan_mixed.pending_cloud_count, 1);
        assert_eq!(runtime.inbox_sync_dto(now + 2).pending_transit_count, 2);

        let outcome = runtime.poll_inbox_manual(now + 3).unwrap();
        assert_eq!(outcome.newly_ingested, 1);
        let dto_after = runtime.inbox_sync_dto(now + 3);
        assert_eq!(dto_after.ingested_count, 1);
        assert_eq!(dto_after.pending_transit_count, 1);
        assert!(dto_after.last_error.is_none());
        assert!(inbox_dir.join(".pending-1.koepack.icloud").is_file());
    }
}
