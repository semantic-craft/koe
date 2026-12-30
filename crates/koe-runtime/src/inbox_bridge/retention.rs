use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use koe_client_base::atomic_fs::{read_checked_string, reject_symlink_path, write_atomic_private};
use koe_client_services::{
    product_store::{ProductStore, RecordHeader, RecordQuery},
    recording_assets,
};
use koe_engine::product::{
    AudioRetentionPolicy, DEFAULT_MACOS_AUDIO_RETENTION_DAYS, DEFAULT_MOBILE_AUDIO_RETENTION_DAYS,
};
use serde::{Deserialize, Serialize};

use crate::host::platform::HostPlatformKind;

const RETENTION_SETTINGS_FILE: &str = "retention-settings.json";

/// Soft local audio capacity ceiling on macOS (`4 GiB`).
pub(crate) const DEFAULT_LOCAL_AUDIO_CAP_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Soft local audio capacity ceiling on mobile (`1 GiB`).
pub(crate) const DEFAULT_MOBILE_LOCAL_AUDIO_CAP_BYTES: u64 = 1024 * 1024 * 1024;

const IDLE_COMPACTION_MIN_AGE_SEC: u64 = 10 * 60;
const MAX_COMPACTIONS_PER_SWEEP: usize = 32;

pub(crate) enum RetentionGuardUpdate<'a> {
    ManualBeanRestore { file_id: u32, now_sec: u64 },
    IncompleteTranscription { record_id: &'a str, incomplete: bool },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct RetentionDiskState {
    configured_retention_days: Option<u32>,
    library_restored_at: u64,
    evicted_bean_file_ids: BTreeSet<u32>,
    manually_restored_bean_at: BTreeMap<u32, u64>,
    incomplete_transcription_ids: BTreeSet<String>,
    last_evicted_files: u64,
    last_reclaimed_bytes: u64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RetentionState {
    disk: RetentionDiskState,
    last_sweep_key: Option<(u32, u64, u64)>,
    last_compaction_key: Option<(u64, u64)>,
    last_fts_optimize_key: Option<(u64, u64)>,
    local_audio_cap_override: Option<u64>,
    hot_wav_budget_override: Option<u64>,
}

fn platform_default_days(platform_kind: HostPlatformKind) -> u32 {
    match platform_kind {
        HostPlatformKind::Macos => DEFAULT_MACOS_AUDIO_RETENTION_DAYS,
        HostPlatformKind::Ios | HostPlatformKind::Android => DEFAULT_MOBILE_AUDIO_RETENTION_DAYS,
    }
}

fn platform_policy_for_days(days: u32, platform_kind: HostPlatformKind) -> AudioRetentionPolicy {
    AudioRetentionPolicy::new(days).unwrap_or(match platform_kind {
        HostPlatformKind::Macos => AudioRetentionPolicy::MACOS_DEFAULT,
        HostPlatformKind::Ios | HostPlatformKind::Android => AudioRetentionPolicy::MOBILE_DEFAULT,
    })
}

fn persist_retention_disk(root: &Path, disk: &RetentionDiskState) -> Result<(), String> {
    let bytes =
        serde_json::to_vec_pretty(disk).map_err(|e| format!("序列化本机音频保留配置失败：{e}"))?;
    let path = root.join(RETENTION_SETTINGS_FILE);
    write_atomic_private(&path, &bytes).map_err(|e| format!("保存本机音频保留配置失败：{e}"))
}

fn strip_audio_stem(filename: &str) -> &str {
    filename
        .strip_suffix(".wav")
        .or_else(|| filename.strip_suffix(".opus"))
        .or_else(|| filename.strip_suffix(".capture"))
        .unwrap_or(filename)
}

fn platform_default_cap_bytes(platform_kind: HostPlatformKind) -> u64 {
    match platform_kind {
        HostPlatformKind::Macos => DEFAULT_LOCAL_AUDIO_CAP_BYTES,
        HostPlatformKind::Ios | HostPlatformKind::Android => DEFAULT_MOBILE_LOCAL_AUDIO_CAP_BYTES,
    }
}

fn audio_directory_total_bytes(audio_dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(audio_dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.ends_with(".wav") || name.ends_with(".opus") {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

fn collect_header_stems(header: &RecordHeader) -> BTreeSet<String> {
    let mut stems = BTreeSet::new();
    for filename in header.owned_audio_filenames() {
        let stem = strip_audio_stem(&filename);
        if !stem.is_empty() {
            stems.insert(stem.to_owned());
        }
    }
    stems
}

fn header_has_local_audio_file(audio_dir: &Path, header: &RecordHeader) -> bool {
    if !audio_dir.is_dir() {
        return false;
    }
    header
        .owned_audio_filenames()
        .into_iter()
        .any(|name| audio_dir.join(name).is_file())
}

impl RetentionState {
    pub(crate) fn open(root: &Path) -> Result<Self, String> {
        let path = root.join(RETENTION_SETTINGS_FILE);
        reject_symlink_path(&path).map_err(|e| format!("本机音频保留配置路径无效：{e}"))?;
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw =
            read_checked_string(&path).map_err(|e| format!("无法读取本机音频保留配置：{e}"))?;
        let disk: RetentionDiskState =
            serde_json::from_str(&raw).map_err(|e| format!("本机音频保留配置格式无效：{e}"))?;
        if let Some(days) = disk.configured_retention_days {
            AudioRetentionPolicy::new(days).map_err(|e| e.to_string())?;
        }
        Ok(Self {
            disk,
            last_sweep_key: None,
            last_compaction_key: None,
            last_fts_optimize_key: None,
            local_audio_cap_override: None,
            hot_wav_budget_override: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn set_local_audio_cap_for_test(&mut self, cap_bytes: u64) {
        self.local_audio_cap_override = Some(cap_bytes);
        self.last_sweep_key = None;
    }

    #[cfg(test)]
    pub(crate) fn set_hot_wav_budget_for_test(&mut self, budget_bytes: u64) {
        self.hot_wav_budget_override = Some(budget_bytes);
        self.last_compaction_key = None;
    }

    pub(crate) fn effective_days(&self, platform_kind: HostPlatformKind) -> u32 {
        self.disk
            .configured_retention_days
            .unwrap_or_else(|| platform_default_days(platform_kind))
    }

    pub(crate) fn incomplete_transcription_ids(&self) -> &BTreeSet<String> {
        &self.disk.incomplete_transcription_ids
    }

    pub(crate) fn settings_after_restore(
        &self,
        now: u64,
        incomplete_transcription_ids: &BTreeSet<String>,
    ) -> Result<Vec<u8>, String> {
        let fresh = RetentionDiskState {
            configured_retention_days: self.disk.configured_retention_days,
            library_restored_at: now,
            incomplete_transcription_ids: incomplete_transcription_ids.clone(),
            ..Default::default()
        };
        serde_json::to_vec(&fresh).map_err(|_| "无法保留本机音频设置".into())
    }

    pub(crate) fn evicted_bean_file_ids(&self) -> &BTreeSet<u32> {
        &self.disk.evicted_bean_file_ids
    }

    pub(crate) fn set_retention_days(&mut self, root: &Path, days: u32) -> Result<bool, String> {
        AudioRetentionPolicy::new(days).map_err(|e| e.to_string())?;
        self.last_sweep_key = None;
        if self.disk.configured_retention_days == Some(days) {
            return Ok(false);
        }
        let mut next = self.disk.clone();
        next.configured_retention_days = Some(days);
        persist_retention_disk(root, &next)?;
        self.disk = next;
        Ok(true)
    }

    pub(crate) fn update_guard(
        &mut self,
        root: &Path,
        update: RetentionGuardUpdate<'_>,
    ) -> Result<bool, String> {
        match update {
            RetentionGuardUpdate::ManualBeanRestore { file_id, now_sec } => {
                if file_id == 0 {
                    return Ok(false);
                }
                let mut next = self.disk.clone();
                let removed = next.evicted_bean_file_ids.remove(&file_id);
                let prev = next.manually_restored_bean_at.insert(file_id, now_sec);
                if !removed && prev == Some(now_sec) {
                    return Ok(false);
                }
                persist_retention_disk(root, &next)?;
                self.disk = next;
                self.last_sweep_key = None;
                Ok(true)
            }
            RetentionGuardUpdate::IncompleteTranscription {
                record_id,
                incomplete,
            } => {
                if record_id.is_empty() {
                    return Ok(false);
                }
                let present = self.disk.incomplete_transcription_ids.contains(record_id);
                if incomplete == present {
                    return Ok(false);
                }
                let mut next = self.disk.clone();
                if incomplete {
                    next.incomplete_transcription_ids
                        .insert(record_id.to_owned());
                } else {
                    next.incomplete_transcription_ids.remove(record_id);
                }
                persist_retention_disk(root, &next)?;
                self.disk = next;
                Ok(true)
            }
        }
    }

    fn effective_cap_bytes(&self, platform_kind: HostPlatformKind) -> u64 {
        self.local_audio_cap_override
            .unwrap_or_else(|| platform_default_cap_bytes(platform_kind))
    }

    fn effective_hot_wav_budget(&self) -> u64 {
        self.hot_wav_budget_override
            .unwrap_or(recording_assets::OPUS_WAV_HOT_BUDGET_BYTES)
    }

    fn compact_idle_wavs(
        &mut self,
        root: &Path,
        store: &ProductStore,
        now: u64,
        revision: u64,
        protected_ids: &BTreeSet<String>,
        trashed_ids: &BTreeSet<String>,
    ) -> bool {
        let compact_key = (revision, now / 600);
        if self.last_compaction_key == Some(compact_key) {
            return false;
        }
        let audio_dir = root.join("audio");
        if !audio_dir.is_dir() {
            self.last_compaction_key = Some(compact_key);
            return false;
        }

        let mut seen_stems = BTreeSet::new();
        let mut compacted_count = 0usize;
        let mut mutated = false;
        let mut has_more = false;
        let mut had_error = false;

        'records: for header in store.query_headers(RecordQuery::Live) {
            if header.has_pending_analysis() {
                continue;
            }
            let transcribed = header.segment_count() > 0
                && !header.is_transcription_interrupted_or_failed()
                && !header.has_recoverable_partial_transcription()
                && !self.disk.incomplete_transcription_ids.contains(header.id());
            let idle_aged = header.created_at_epoch_sec() > 0
                && now >= header.created_at_epoch_sec().saturating_add(IDLE_COMPACTION_MIN_AGE_SEC);
            if !transcribed && !idle_aged {
                continue;
            }
            for stem in collect_header_stems(header) {
                if !seen_stems.insert(stem.clone()) || protected_ids.contains(&stem) {
                    continue;
                }
                let wav_path = audio_dir.join(format!("{stem}.wav"));
                let opus_path = audio_dir.join(format!("{stem}.opus"));
                let capture_path = audio_dir.join(format!("{stem}.capture"));
                if !wav_path.is_file() || opus_path.exists() || capture_path.exists() {
                    continue;
                }
                if compacted_count >= MAX_COMPACTIONS_PER_SWEEP {
                    has_more = true;
                    break 'records;
                }
                match recording_assets::compact_wav_lane_to_opus(
                    root,
                    &stem,
                    Some(koe_opus::create_libopus_encoder),
                    Some(koe_opus::create_libopus_decoder),
                ) {
                    Ok(recording_assets::OpusCompactionOutcome::Compacted { .. }) => {
                        compacted_count += 1;
                        mutated = true;
                    }
                    Ok(recording_assets::OpusCompactionOutcome::Skipped) => {}
                    Err(_) => {
                        had_error = true;
                    }
                }
            }
        }

        if mutated {
            match recording_assets::reclaim_redundant_opus_wavs(
                root,
                protected_ids,
                trashed_ids,
                self.effective_hot_wav_budget(),
                Some(koe_opus::create_libopus_decoder),
            ) {
                Ok(reclaim) if reclaim.removed_files > 0 => {
                    mutated = true;
                }
                Ok(_) => {}
                Err(_) => {
                    had_error = true;
                }
            }
        }
        if !has_more && !had_error {
            self.last_compaction_key = Some(compact_key);
        }
        mutated
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sweep_expired(
        &mut self,
        root: &Path,
        store: &ProductStore,
        platform_kind: HostPlatformKind,
        now: u64,
        active_audio_filenames: BTreeSet<String>,
        active_selected_ids: Vec<String>,
        mut can_evict_record: impl FnMut(&str) -> bool,
    ) -> (recording_assets::AudioRetentionEvictSummary, BTreeSet<u32>, bool) {
        if now == 0 || store.requires_reopen() {
            return (
                recording_assets::AudioRetentionEvictSummary::default(),
                BTreeSet::new(),
                false,
            );
        }

        let mut protected_ids = BTreeSet::new();
        for filename in active_audio_filenames {
            let stem = strip_audio_stem(&filename);
            if !stem.is_empty() {
                protected_ids.insert(stem.to_owned());
            }
        }
        for id in active_selected_ids {
            if let Some(header) = store.record_header(&id) {
                protected_ids.extend(collect_header_stems(header));
            }
            protected_ids.insert(id);
        }
        let mut trashed_ids = BTreeSet::new();
        for header in store.query_headers(RecordQuery::All) {
            if header.has_pending_analysis() {
                protected_ids.extend(collect_header_stems(header));
            }
            if header.is_trashed() {
                trashed_ids.extend(collect_header_stems(header));
            }
        }

        let revision = store.state().revision;
        let compacted_mutated = self.compact_idle_wavs(
            root,
            store,
            now,
            revision,
            &protected_ids,
            &trashed_ids,
        );
        let fts_key = (revision, now / 600);
        if self.last_fts_optimize_key != Some(fts_key)
            && store.maybe_optimize_fts_idle(now).is_ok()
        {
            self.last_fts_optimize_key = Some(fts_key);
        }

        let policy = platform_policy_for_days(self.effective_days(platform_kind), platform_kind);
        let Some(window_sec) = policy.retention_seconds() else {
            return (
                recording_assets::AudioRetentionEvictSummary::default(),
                BTreeSet::new(),
                compacted_mutated,
            );
        };
        if !compacted_mutated && self.last_sweep_key == Some((policy.days(), revision, now / 3_600))
        {
            return (
                recording_assets::AudioRetentionEvictSummary::default(),
                BTreeSet::new(),
                false,
            );
        }

        let live_headers = store.query_headers(RecordQuery::Live);
        if live_headers.is_empty() {
            return (
                recording_assets::AudioRetentionEvictSummary::default(),
                BTreeSet::new(),
                compacted_mutated,
            );
        }

        let audio_dir = root.join("audio");
        let cap_bytes = self.effective_cap_bytes(platform_kind);
        let mut expired_candidates = Vec::new();
        let mut cap_candidates: Vec<(u64, String)> = Vec::new();
        for header in live_headers {
            if header.is_archived()
                || header.has_highlights()
                || header.segment_count() == 0
                || header.has_pending_analysis()
                || header.is_transcription_interrupted_or_failed()
                || header.has_recoverable_partial_transcription()
                || self.disk.incomplete_transcription_ids.contains(header.id())
            {
                continue;
            }
            if !header_has_local_audio_file(&audio_dir, header) {
                continue;
            }
            let manual_anchor = self
                .disk
                .manually_restored_bean_at
                .get(&header.file_id())
                .copied()
                .unwrap_or(0);
            let created = header
                .created_at_epoch_sec()
                .max(manual_anchor)
                .max(self.disk.library_restored_at);
            if created > 0 && now >= created.saturating_add(window_sec) {
                expired_candidates.push(header.id().to_owned());
            } else {
                cap_candidates.push((created, header.id().to_owned()));
            }
        }

        let mut total_audio_bytes = audio_directory_total_bytes(&audio_dir);
        let needs_cap_eviction = total_audio_bytes > cap_bytes;

        if expired_candidates.is_empty() && !needs_cap_eviction {
            let _ = self.finalize_sweep(
                root,
                policy.days(),
                revision,
                now,
                false,
                0,
                0,
                &BTreeSet::new(),
            );
            return (
                recording_assets::AudioRetentionEvictSummary::default(),
                BTreeSet::new(),
                compacted_mutated,
            );
        }

        let mut eligible_expired = Vec::new();
        let mut deferred_or_failed = false;
        for id in expired_candidates {
            if protected_ids.contains(&id) || !can_evict_record(&id) {
                deferred_or_failed = true;
                continue;
            }
            eligible_expired.push(id);
        }

        cap_candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let mut eligible_cap = Vec::new();
        if needs_cap_eviction {
            for (_, id) in cap_candidates {
                if protected_ids.contains(&id) || !can_evict_record(&id) {
                    deferred_or_failed = true;
                    continue;
                }
                eligible_cap.push(id);
            }
        }

        if eligible_expired.is_empty() && eligible_cap.is_empty() {
            let _ = self.finalize_sweep(
                root,
                policy.days(),
                revision,
                now,
                deferred_or_failed,
                0,
                0,
                &BTreeSet::new(),
            );
            return (
                recording_assets::AudioRetentionEvictSummary::default(),
                BTreeSet::new(),
                compacted_mutated,
            );
        }

        let mut stem_refs: BTreeMap<String, usize> = BTreeMap::new();
        for header in store.query_headers(RecordQuery::All) {
            for stem in collect_header_stems(header) {
                *stem_refs.entry(stem).or_insert(0) += 1;
            }
        }
        for stem in &protected_ids {
            stem_refs.insert(stem.clone(), usize::MAX);
        }

        let mut summary = recording_assets::AudioRetentionEvictSummary::default();
        let mut newly_evicted_bean_ids = BTreeSet::new();

        let mut evict_one = |id: &str, require_expired: bool| -> u64 {
            if stem_refs.get(id).copied().unwrap_or(0) > 1 {
                deferred_or_failed = true;
                return 0;
            }
            let Some(record) = store.record(id) else {
                return 0;
            };
            if record.aggregate.file_id > 0 {
                let manual_anchor = self
                    .disk
                    .manually_restored_bean_at
                    .get(&record.aggregate.file_id)
                    .copied()
                    .unwrap_or(0);
                if manual_anchor > record.aggregate.created_at_epoch_sec
                    && now < manual_anchor.saturating_add(window_sec)
                {
                    return 0;
                }
            }
            if require_expired {
                if !record.is_local_audio_expired_at(policy, now) {
                    return 0;
                }
            } else if record.is_exempt_from_audio_retention() {
                return 0;
            }
            let lane_ids: Vec<String> = record
                .capture_lanes
                .iter()
                .filter_map(|lane| lane.asset_id.clone())
                .filter(|asset_id| stem_refs.get(asset_id).copied().unwrap_or(0) <= 1)
                .collect();
            match recording_assets::evict_local_record_audio(root, id, &lane_ids) {
                Ok((removed, bytes)) => {
                    if let Some(count) = stem_refs.get_mut(id) {
                        if *count != usize::MAX {
                            *count = count.saturating_sub(1);
                        }
                    }
                    for lane in &record.capture_lanes {
                        if let Some(asset_id) = lane.asset_id.as_deref() {
                            if let Some(count) = stem_refs.get_mut(asset_id) {
                                if *count != usize::MAX {
                                    *count = count.saturating_sub(1);
                                }
                            }
                        }
                    }
                    if removed > 0 {
                        crate::processing::cloud_asr::clear(root, id);
                        summary.evicted_records += 1;
                        summary.removed_files += removed;
                        summary.reclaimed_bytes = summary.reclaimed_bytes.saturating_add(bytes);
                        if record.aggregate.file_id > 0
                            && !self
                                .disk
                                .evicted_bean_file_ids
                                .contains(&record.aggregate.file_id)
                        {
                            newly_evicted_bean_ids.insert(record.aggregate.file_id);
                        }
                    }
                    bytes
                }
                Err(_) => {
                    deferred_or_failed = true;
                    0
                }
            }
        };

        for id in &eligible_expired {
            let reclaimed = evict_one(id, true);
            total_audio_bytes = total_audio_bytes.saturating_sub(reclaimed);
        }
        if total_audio_bytes > cap_bytes {
            for id in &eligible_cap {
                if total_audio_bytes <= cap_bytes {
                    break;
                }
                let reclaimed = evict_one(id, false);
                total_audio_bytes = total_audio_bytes.saturating_sub(reclaimed);
            }
        }

        let eviction_mutated = self.finalize_sweep(
            root,
            policy.days(),
            revision,
            now,
            deferred_or_failed,
            summary.removed_files,
            summary.reclaimed_bytes,
            &newly_evicted_bean_ids,
        );
        (
            summary,
            newly_evicted_bean_ids,
            eviction_mutated || compacted_mutated,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_sweep(
        &mut self,
        root: &Path,
        days: u32,
        revision: u64,
        now_sec: u64,
        mut deferred_or_failed: bool,
        removed_files: usize,
        reclaimed_bytes: u64,
        newly_evicted_bean_ids: &BTreeSet<u32>,
    ) -> bool {
        let mutated = removed_files > 0 || !newly_evicted_bean_ids.is_empty();
        if mutated {
            let mut next = self.disk.clone();
            next.evicted_bean_file_ids
                .extend(newly_evicted_bean_ids.iter().copied().filter(|&id| id > 0));
            next.last_evicted_files = next
                .last_evicted_files
                .saturating_add(removed_files as u64);
            next.last_reclaimed_bytes = next.last_reclaimed_bytes.saturating_add(reclaimed_bytes);
            if persist_retention_disk(root, &next).is_ok() {
                self.disk = next;
            } else {
                deferred_or_failed = true;
            }
        }
        if !deferred_or_failed {
            self.last_sweep_key = Some((days, revision, now_sec / 3_600));
        }
        mutated
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KoeRuntime;
    use koe_engine::crypto::DeviceCrypto;
    use koe_engine::frame::{ProtocolFrame, RX_MAGIC};
    use koe_engine::minutes::parse_meeting_minutes_json;
    use koe_engine::product::{AnalysisStage, RecordOrigin, SourceRef};
    use koe_engine::wav::OpusWave;
    use serde_json::{json, Value};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let path = std::env::temp_dir().join(format!(
                "koe-retention-test-{}-{}",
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

    fn connect_simulated_bean(runtime: &mut KoeRuntime, connection_id: &str, now: u64) {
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
        runtime.ingest_ble_chunk(&build_rx_frame(0x2E, 0x01, &ecdh_payload), now);
        runtime.ingest_ble_chunk(&build_telemetry_rx(), now);
        runtime.ingest_ble_chunk(&build_rx_frame(0x1B, 0x0E, &[0, 0]), now);
    }

    fn write_dummy_audio_pair(root: &Path, record_id: &str) {
        let mut wav = OpusWave::wav_header_with_rate(320, 16_000).to_vec();
        wav.extend(std::iter::repeat_n(0u8, 320));
        recording_assets::save_audio(root, record_id, &wav).expect("save wav");
        recording_assets::save_opus(root, record_id, b"OggS-dummy-opus-payload")
            .expect("save opus");
    }

    fn has_any_audio_on_disk(root: &Path, record_id: &str) -> bool {
        recording_assets::audio_path(root, record_id).is_ok_and(|p| p.exists())
            || recording_assets::opus_path(root, record_id).is_ok_and(|p| p.exists())
    }

    #[test]
    fn retention_evicts_only_expired_normal_audio_preserves_text_and_blocks_auto_repull() {
        let sandbox = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sandbox.0).expect("open runtime");
        let now = 1_800_000_000u64;
        let one_day_ago = now - 86_400;
        let forty_days_ago = now - 40 * 86_400;

        runtime
            .dispatch_json(
                &json!({"type": "set_local_audio_retention_days", "days": 0}).to_string(),
                now,
            )
            .chars()
            .next();

        let ids = [
            "rec-1d-normal",
            "bean-42-1111222233334444",
            "rec-40d-highlighted",
            "rec-40d-archived",
            "rec-40d-trashed",
            "rec-40d-untranscribed",
            "rec-40d-failed-asr",
        ];
        for id in ids {
            write_dummy_audio_pair(&sandbox.0, id);
        }

        runtime
            .commit(|w| {
                w.insert_record(
                    "rec-1d-normal".into(),
                    "1天普通记录".into(),
                    RecordOrigin::Microphone,
                    0,
                    one_day_ago,
                    5_000,
                )?;
                w.append_transcript("rec-1d-normal", "昨天的普通录音转写", 0, 5_000, "qwen")?;

                w.insert_record(
                    "bean-42-1111222233334444".into(),
                    "40天普通录音豆记录".into(),
                    RecordOrigin::Bean,
                    42,
                    forty_days_ago,
                    8_000,
                )?;
                w.append_transcript(
                    "bean-42-1111222233334444",
                    "四十天前录音豆完整转写与纪要保留测试",
                    0,
                    8_000,
                    "qwen",
                )?;
                let sum_key =
                    w.begin_analysis("bean-42-1111222233334444", AnalysisStage::Summarizing)?;
                let minutes = parse_meeting_minutes_json(
                    r#"{"schemaVersion":2,"title":"录音豆纪要","overview":"四十天前录音豆完整转写与纪要保留测试","topics":[{"text":"保留策略","summary":"仅清理过期本地音频","sources":["S1"]}],"decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
                    &w.record("bean-42-1111222233334444").unwrap().aggregate.spine,
                )
                .unwrap();
                w.complete_summary(&sum_key, minutes)?;

                w.insert_record(
                    "rec-40d-highlighted".into(),
                    "40天重点标记记录".into(),
                    RecordOrigin::Microphone,
                    0,
                    forty_days_ago,
                    5_000,
                )?;
                let hl_seg = w.append_transcript(
                    "rec-40d-highlighted",
                    "带有重点标记的段落永不自动删音频",
                    0,
                    5_000,
                    "qwen",
                )?;
                w.add_highlight(SourceRef {
                    record_id: "rec-40d-highlighted".into(),
                    segment_id: hl_seg,
                })?;

                w.insert_record(
                    "rec-40d-archived".into(),
                    "40天归档记录".into(),
                    RecordOrigin::Microphone,
                    0,
                    forty_days_ago,
                    5_000,
                )?;
                w.append_transcript("rec-40d-archived", "已归档保护的录音", 0, 5_000, "qwen")?;
                w.set_record_archived("rec-40d-archived", true)?;

                w.insert_record(
                    "rec-40d-trashed".into(),
                    "40天回收站记录".into(),
                    RecordOrigin::Microphone,
                    0,
                    forty_days_ago,
                    5_000,
                )?;
                w.append_transcript("rec-40d-trashed", "回收站内有独立保留期", 0, 5_000, "qwen")?;
                w.trash_record("rec-40d-trashed", now * 1_000)?;

                w.insert_record(
                    "rec-40d-untranscribed".into(),
                    "40天未转写记录".into(),
                    RecordOrigin::Microphone,
                    0,
                    forty_days_ago,
                    5_000,
                )?;

                w.insert_record(
                    "rec-40d-failed-asr".into(),
                    "40天转写中断失败记录".into(),
                    RecordOrigin::Microphone,
                    0,
                    forty_days_ago,
                    5_000,
                )?;
                w.append_transcript("rec-40d-failed-asr", "半截残缺转写", 0, 2_000, "qwen")?;
                let asr_key =
                    w.begin_analysis("rec-40d-failed-asr", AnalysisStage::Transcribing)?;
                w.fail_analysis(&asr_key, "网络中断")?;
                Ok(())
            })
            .expect("seed retention records");

        runtime.poll_timers(1_000, now);
        for id in ids {
            assert!(
                has_any_audio_on_disk(&sandbox.0, id),
                "days == 0 must disable eviction for {id}"
            );
        }

        let snap_raw = runtime.dispatch_json(
            &json!({"type": "set_local_audio_retention_days", "days": 30}).to_string(),
            now,
        );
        let snap: serde_json::Value = serde_json::from_str(&snap_raw).unwrap();
        assert_eq!(snap["inboxSync"]["localAudioRetentionDays"], 30);

        assert!(
            !has_any_audio_on_disk(&sandbox.0, "bean-42-1111222233334444"),
            "40-day normal audio must be evicted"
        );
        for exempt_id in [
            "rec-1d-normal",
            "rec-40d-highlighted",
            "rec-40d-archived",
            "rec-40d-trashed",
            "rec-40d-untranscribed",
            "rec-40d-failed-asr",
        ] {
            assert!(
                has_any_audio_on_disk(&sandbox.0, exempt_id),
                "exempt record {exempt_id} must retain local audio"
            );
        }

        let evicted_rec = runtime
            .record("bean-42-1111222233334444")
            .expect("evicted record metadata & text must survive");
        assert_eq!(evicted_rec.aggregate.spine.len(), 1);
        assert_eq!(
            evicted_rec.aggregate.spine.first().unwrap().text,
            "四十天前录音豆完整转写与纪要保留测试"
        );
        assert!(evicted_rec.aggregate.minutes.is_some());
        assert!(
            runtime.drain_outbound_ble_frames().is_empty(),
            "local retention must never emit BLE delete frames"
        );

        connect_simulated_bean(&mut runtime, "conn-ret", now);
        let _ = runtime.drain_outbound_ble_frames();
        let mut cat_bytes = Vec::new();
        cat_bytes.extend_from_slice(&1u16.to_le_bytes());
        cat_bytes.extend_from_slice(&42u32.to_le_bytes());
        cat_bytes.extend_from_slice(&(forty_days_ago as u32).to_le_bytes());
        cat_bytes.extend_from_slice(&1_000u32.to_le_bytes());
        runtime.ingest_ble_chunk(&build_rx_frame(0x1B, 0x0E, &cat_bytes), now);
        assert!(
            runtime.drain_outbound_ble_frames().is_empty(),
            "evicted Bean file_id must not be auto-pulled on BLE catalog sync"
        );

        let dl_snap_raw = runtime.dispatch_json(
            &json!({"type": "device_download", "fileId": 42}).to_string(),
            now + 1,
        );
        let dl_snap: serde_json::Value = serde_json::from_str(&dl_snap_raw).unwrap();
        assert!(
            dl_snap["error"].is_null(),
            "manual DeviceDownload must still succeed: {}",
            dl_snap["error"]
        );
        assert!(
            !runtime.retention.evicted_bean_file_ids().contains(&42),
            "manual DeviceDownload must clear file_id from evicted_bean_file_ids"
        );
        assert!(
            !runtime.drain_outbound_ble_frames().is_empty(),
            "manual DeviceDownload must queue BLE pull frame"
        );
        let disc_raw = runtime.dispatch_json(
            &json!({"type": "device_disconnect"}).to_string(),
            now + 2,
        );
        let disc_snap: serde_json::Value = serde_json::from_str(&disc_raw).unwrap();
        assert!(disc_snap["error"].is_null());
        write_dummy_audio_pair(&sandbox.0, "bean-42-1111222233334444");
        runtime.poll_timers(1_000, now + 3_700);
        assert!(
            has_any_audio_on_disk(&sandbox.0, "bean-42-1111222233334444"),
            "manually re-downloaded Bean audio must get a fresh retention window instead of immediate re-eviction"
        );
        runtime.poll_timers(1_000, now + 31 * 86_400);
        assert!(
            !has_any_audio_on_disk(&sandbox.0, "bean-42-1111222233334444"),
            "manually re-downloaded Bean audio expires cleanly after a full fresh 30-day window"
        );
        assert!(fs::metadata(sandbox.0.join(RETENTION_SETTINGS_FILE)).is_ok());
    }

    #[test]
    fn retention_preserves_shared_dji_lane_assets_and_does_not_tombstone_text_only_bean_packs() {
        use koe_engine::product::CaptureLaneRecord;

        let sandbox = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sandbox.0).expect("open runtime");
        let now = 1_800_100_000u64;
        let forty_days_ago = now - 40 * 86_400;

        let shared_dji_id = format!("import-{}", "a".repeat(64));
        write_dummy_audio_pair(&sandbox.0, "mic-40d-with-dji-backup");
        write_dummy_audio_pair(&sandbox.0, &shared_dji_id);

        runtime
            .commit(|w| {
                w.insert_record(
                    "mic-40d-with-dji-backup".into(),
                    "40天带DJI备份轨会议".into(),
                    RecordOrigin::Microphone,
                    0,
                    forty_days_ago,
                    6_000,
                )?;
                w.append_transcript(
                    "mic-40d-with-dji-backup",
                    "主轨已转写完成且未标重点",
                    0,
                    6_000,
                    "qwen",
                )?;
                w.set_capture_lanes(
                    "mic-40d-with-dji-backup",
                    vec![CaptureLaneRecord {
                        lane: "dji_backup".into(),
                        asset_id: Some(shared_dji_id.clone()),
                        sample_rate: Some(16_000),
                        duration_ms: 6_000,
                        interruption: None,
                        timeline: Vec::new(),
                    }],
                )?;

                w.insert_record(
                    shared_dji_id.clone(),
                    "40天已归档独立DJI记录".into(),
                    RecordOrigin::ImportedAudio,
                    0,
                    forty_days_ago,
                    6_000,
                )?;
                w.append_transcript(
                    &shared_dji_id,
                    "独立归档保护的同哈希音频",
                    0,
                    6_000,
                    "qwen",
                )?;
                w.set_record_archived(&shared_dji_id, true)?;

                w.insert_record(
                    "bean-88-textonly".into(),
                    "40天纯文本投递待拉取原声".into(),
                    RecordOrigin::Bean,
                    88,
                    forty_days_ago,
                    4_000,
                )?;
                w.append_transcript("bean-88-textonly", "尚无本地音频的纯文本记录", 0, 4_000, "koepack")?;
                Ok(())
            })
            .unwrap();

        runtime.poll_timers(1_000, now);

        assert!(
            !has_any_audio_on_disk(&sandbox.0, "mic-40d-with-dji-backup"),
            "primary expired audio of mic-40d-with-dji-backup must be evicted"
        );
        assert!(
            has_any_audio_on_disk(&sandbox.0, &shared_dji_id),
            "shared lane asset still referenced by archived record must never be unlinked"
        );
        assert!(
            !runtime.retention.evicted_bean_file_ids().contains(&88),
            "text-only Bean record with no local audio must never be tombstoned before its first BLE pull"
        );
    }

    fn write_real_wav(root: &Path, asset_id: &str, seconds: usize) -> u64 {
        let rate = 16_000u32;
        let total = (rate as usize) * seconds;
        let mut wav = OpusWave::wav_header_with_rate((total * 2) as u32, rate).to_vec();
        wav.reserve(total * 2);
        for i in 0..total {
            let t = (i as f64) / f64::from(rate);
            let sample = if (t % 2.0) < 0.7 {
                ((2.0 * std::f64::consts::PI * 220.0 * t).sin() * 10_000.0) as i16
            } else {
                0i16
            };
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        recording_assets::save_audio(root, asset_id, &wav).expect("save real wav");
        wav.len() as u64
    }

    #[test]
    fn idle_compaction_compacts_sealed_dual_track_and_dji_lanes_skips_active_and_trashed() {
        use koe_engine::product::CaptureLaneRecord;

        let sandbox = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sandbox.0).expect("open runtime");
        let now = 1_800_200_000u64;
        let one_hour_ago = now - 3_600;
        let recent = now - 60;

        runtime.retention.set_hot_wav_budget_for_test(64 * 1024);

        for idx in 0..18usize {
            let id = format!("mic-hist-{idx:02}");
            write_real_wav(&sandbox.0, &id, 2);
        }
        write_real_wav(&sandbox.0, "mic-dual", 2);
        write_real_wav(&sandbox.0, "mic-dual-system", 2);
        write_real_wav(&sandbox.0, "dji-session", 2);
        write_real_wav(&sandbox.0, "dji-session-dji-tx1", 2);
        write_real_wav(&sandbox.0, "dji-session-dji-tx2", 2);
        write_real_wav(&sandbox.0, "mic-old-untranscribed", 2);
        write_real_wav(&sandbox.0, "mic-fresh-untranscribed", 2);
        write_real_wav(&sandbox.0, "mic-trashed", 2);
        write_real_wav(&sandbox.0, "mic-staging-active", 2);
        fs::write(
            recording_assets::audio_path(&sandbox.0, "mic-staging-active")
                .unwrap()
                .with_extension("capture"),
            b"active-capture",
        )
        .unwrap();

        runtime
            .commit(|w| {
                for idx in 0..18usize {
                    let id = format!("mic-hist-{idx:02}");
                    w.insert_record(
                        id.clone(),
                        format!("历史记录 {idx}"),
                        RecordOrigin::Microphone,
                        0,
                        one_hour_ago + idx as u64,
                        2_000,
                    )?;
                    w.append_transcript(&id, "已转写内容", 0, 2_000, "qwen")?;
                }
                w.insert_record(
                    "mic-dual".into(),
                    "双轨会议".into(),
                    RecordOrigin::Microphone,
                    0,
                    one_hour_ago,
                    2_000,
                )?;
                w.append_transcript("mic-dual", "双轨转写", 0, 2_000, "qwen")?;
                w.set_capture_lanes(
                    "mic-dual",
                    vec![
                        CaptureLaneRecord {
                            lane: "microphone".into(),
                            asset_id: Some("mic-dual".into()),
                            sample_rate: Some(16_000),
                            duration_ms: 2_000,
                            interruption: None,
                            timeline: Vec::new(),
                        },
                        CaptureLaneRecord {
                            lane: "system".into(),
                            asset_id: Some("mic-dual-system".into()),
                            sample_rate: Some(16_000),
                            duration_ms: 2_000,
                            interruption: None,
                            timeline: Vec::new(),
                        },
                    ],
                )?;

                w.insert_record(
                    "dji-session".into(),
                    "DJI 双发射器".into(),
                    RecordOrigin::ImportedAudio,
                    0,
                    one_hour_ago,
                    2_000,
                )?;
                w.append_transcript("dji-session", "DJI 转写", 0, 2_000, "qwen")?;
                w.set_capture_lanes(
                    "dji-session",
                    vec![
                        CaptureLaneRecord {
                            lane: "dji_tx1".into(),
                            asset_id: Some("dji-session-dji-tx1".into()),
                            sample_rate: Some(16_000),
                            duration_ms: 2_000,
                            interruption: None,
                            timeline: Vec::new(),
                        },
                        CaptureLaneRecord {
                            lane: "dji_tx2".into(),
                            asset_id: Some("dji-session-dji-tx2".into()),
                            sample_rate: Some(16_000),
                            duration_ms: 2_000,
                            interruption: None,
                            timeline: Vec::new(),
                        },
                    ],
                )?;

                w.insert_record(
                    "mic-old-untranscribed".into(),
                    "超10分钟未转写".into(),
                    RecordOrigin::Microphone,
                    0,
                    now - 900,
                    2_000,
                )?;
                w.insert_record(
                    "mic-fresh-untranscribed".into(),
                    "1分钟前未转写".into(),
                    RecordOrigin::Microphone,
                    0,
                    recent,
                    2_000,
                )?;
                w.insert_record(
                    "mic-trashed".into(),
                    "回收站记录".into(),
                    RecordOrigin::Microphone,
                    0,
                    one_hour_ago,
                    2_000,
                )?;
                w.append_transcript("mic-trashed", "回收站转写", 0, 2_000, "qwen")?;
                w.trash_record("mic-trashed", now * 1_000)?;
                w.insert_record(
                    "mic-staging-active".into(),
                    "活跃录制轨".into(),
                    RecordOrigin::Microphone,
                    0,
                    one_hour_ago,
                    2_000,
                )?;
                w.append_transcript("mic-staging-active", "活跃轨转写", 0, 2_000, "qwen")?;
                Ok(())
            })
            .unwrap();

        runtime.poll_timers(1_000, now);

        for idx in 0..18usize {
            let id = format!("mic-hist-{idx:02}");
            assert!(
                recording_assets::opus_path(&sandbox.0, &id).unwrap().is_file(),
                "{id} must compact to .opus"
            );
        }
        for lane in [
            "mic-dual",
            "mic-dual-system",
            "dji-session",
            "dji-session-dji-tx1",
            "dji-session-dji-tx2",
            "mic-old-untranscribed",
        ] {
            assert!(
                recording_assets::opus_path(&sandbox.0, lane).unwrap().is_file(),
                "{lane} must compact to .opus"
            );
        }
        for skipped in ["mic-fresh-untranscribed", "mic-trashed", "mic-staging-active"] {
            assert!(
                !recording_assets::opus_path(&sandbox.0, skipped).unwrap().exists(),
                "{skipped} must not compact"
            );
        }

        let mut paired_wav_bytes = 0u64;
        for entry in fs::read_dir(sandbox.0.join("audio")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) == Some("wav")
                && path.with_extension("opus").is_file()
            {
                paired_wav_bytes += path.metadata().unwrap().len();
            }
        }
        assert!(
            paired_wav_bytes <= 64 * 1024,
            "hot paired WAV bytes {paired_wav_bytes} must stay at or below 64 KiB budget"
        );
    }

    #[test]
    fn local_audio_capacity_cap_evicts_oldest_eligible_and_preserves_exempt_records() {
        let sandbox = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sandbox.0).expect("open runtime");
        let now = 1_800_300_000u64;

        let ids_and_age_days = [
            ("cap-oldest", 5u64),
            ("cap-mid", 3u64),
            ("cap-newest", 1u64),
            ("cap-highlighted", 6u64),
            ("cap-archived", 6u64),
            ("cap-trashed", 6u64),
            ("cap-untranscribed", 6u64),
        ];
        for (id, _) in ids_and_age_days {
            write_dummy_audio_pair(&sandbox.0, id);
        }
        let pair_size = recording_assets::audio_path(&sandbox.0, "cap-oldest")
            .unwrap()
            .metadata()
            .unwrap()
            .len()
            + recording_assets::opus_path(&sandbox.0, "cap-oldest")
                .unwrap()
                .metadata()
                .unwrap()
                .len();
        runtime.retention.set_local_audio_cap_for_test(pair_size * 5);

        runtime
            .commit(|w| {
                for (id, age_days) in ids_and_age_days {
                    w.insert_record(
                        id.into(),
                        format!("容量测试 {id}"),
                        RecordOrigin::Microphone,
                        0,
                        now - age_days * 86_400,
                        5_000,
                    )?;
                    if id != "cap-untranscribed" {
                        let seg = w.append_transcript(id, "已转写文本", 0, 5_000, "qwen")?;
                        if id == "cap-highlighted" {
                            w.add_highlight(SourceRef {
                                record_id: id.into(),
                                segment_id: seg,
                            })?;
                        }
                    }
                    if id == "cap-archived" {
                        w.set_record_archived(id, true)?;
                    }
                    if id == "cap-trashed" {
                        w.trash_record(id, now * 1_000)?;
                    }
                }
                Ok(())
            })
            .unwrap();

        runtime.poll_timers(1_000, now);

        assert!(!has_any_audio_on_disk(&sandbox.0, "cap-oldest"));
        assert!(!has_any_audio_on_disk(&sandbox.0, "cap-mid"));
        for kept in [
            "cap-newest",
            "cap-highlighted",
            "cap-archived",
            "cap-trashed",
            "cap-untranscribed",
        ] {
            assert!(
                has_any_audio_on_disk(&sandbox.0, kept),
                "{kept} must retain local audio under cap"
            );
        }
    }

    #[test]
    fn idle_retention_sweep_triggers_fts_optimize_when_idle_and_respects_cooldown() {
        use koe_client_services::product_store::{
            FTS_OPTIMIZE_COOLDOWN_SEC, FTS_OPTIMIZE_WRITE_THRESHOLD,
        };
        let sandbox = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sandbox.0).expect("open runtime");
        let now = 1_800_400_000u64;

        runtime
            .dispatch_json(
                &serde_json::json!({"type": "set_local_audio_retention_days", "days": 0})
                    .to_string(),
                now,
            );

        runtime
            .commit(|w| {
                w.insert_record(
                    "fts-batch-1".into(),
                    "高频写入测试".into(),
                    RecordOrigin::Note,
                    0,
                    now,
                    0,
                )?;
                for i in 0..FTS_OPTIMIZE_WRITE_THRESHOLD {
                    w.append_transcript(
                        "fts-batch-1",
                        &format!("增量段落第 {i} 条关于检索优化"),
                        i * 1_000,
                        (i + 1) * 1_000,
                        "fixture",
                    )?;
                }
                Ok(())
            })
            .unwrap();

        assert_eq!(runtime.store.fts_optimize_count(), 0);

        runtime.poll_timers(1_000, now);
        assert_eq!(
            runtime.store.fts_optimize_count(),
            1,
            "idle sweep must trigger FTS5 optimize even when retention days == 0"
        );

        runtime
            .commit(|w| {
                for i in 0..FTS_OPTIMIZE_WRITE_THRESHOLD {
                    w.append_transcript(
                        "fts-batch-1",
                        &format!("冷却期内新增第 {i} 条"),
                        (i + 200) * 1_000,
                        (i + 201) * 1_000,
                        "fixture",
                    )?;
                }
                Ok(())
            })
            .unwrap();

        runtime.poll_timers(1_000, now + 3_600);
        assert_eq!(
            runtime.store.fts_optimize_count(),
            1,
            "cooldown must prevent repeated optimize before 6h elapsed"
        );

        runtime.poll_timers(1_000, now + FTS_OPTIMIZE_COOLDOWN_SEC);
        assert_eq!(
            runtime.store.fts_optimize_count(),
            2,
            "optimize must run again once 6h cooldown and write threshold are both met"
        );
    }
}
