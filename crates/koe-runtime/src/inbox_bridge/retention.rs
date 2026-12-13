use std::collections::{BTreeMap, BTreeSet};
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

pub(crate) enum RetentionGuardUpdate<'a> {
    ManualBeanRestore { file_id: u32, now_sec: u64 },
    IncompleteTranscription { record_id: &'a str, incomplete: bool },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct RetentionDiskState {
    configured_retention_days: Option<u32>,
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

fn header_has_local_audio_file(audio_dir: &Path, header: &RecordHeader) -> bool {
    if !audio_dir.is_dir() {
        return false;
    }
    header.owned_audio_filenames().into_iter().any(|name| {
        let candidate = audio_dir.join(&name);
        if candidate.is_file() {
            return true;
        }
        if let Some(stem) = name.strip_suffix(".wav") {
            return audio_dir.join(format!("{stem}.opus")).is_file();
        }
        false
    })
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
        })
    }

    pub(crate) fn effective_days(&self, platform_kind: HostPlatformKind) -> u32 {
        self.disk
            .configured_retention_days
            .unwrap_or_else(|| platform_default_days(platform_kind))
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
        let policy = platform_policy_for_days(self.effective_days(platform_kind), platform_kind);
        let Some(window_sec) = policy.retention_seconds() else {
            return (
                recording_assets::AudioRetentionEvictSummary::default(),
                BTreeSet::new(),
                false,
            );
        };
        let revision = store.state().revision;
        if self.last_sweep_key == Some((policy.days(), revision, now / 3_600)) {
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
                false,
            );
        }

        let audio_dir = root.join("audio");
        let mut candidate_ids = Vec::new();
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
            let manual_anchor = self
                .disk
                .manually_restored_bean_at
                .get(&header.file_id())
                .copied()
                .unwrap_or(0);
            let created = header.created_at_epoch_sec().max(manual_anchor);
            if created == 0 || now < created.saturating_add(window_sec) {
                continue;
            }
            if header_has_local_audio_file(&audio_dir, header) {
                candidate_ids.push(header.id().to_owned());
            }
        }

        if candidate_ids.is_empty() {
            let _ = self.finalize_sweep(root, policy.days(), revision, now, false, 0, 0, &BTreeSet::new());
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
            protected_ids.insert(id);
        }

        let mut eligible_ids = Vec::new();
        let mut deferred_or_failed = false;
        for id in candidate_ids {
            if protected_ids.contains(&id) || !can_evict_record(&id) {
                deferred_or_failed = true;
                continue;
            }
            eligible_ids.push(id);
        }

        if eligible_ids.is_empty() {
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
                false,
            );
        }

        let evicting_set: BTreeSet<&str> = eligible_ids.iter().map(String::as_str).collect();
        let mut retained_stems = protected_ids;
        for header in store.query_headers(RecordQuery::All) {
            if evicting_set.contains(header.id()) {
                continue;
            }
            for filename in header.owned_audio_filenames() {
                let stem = strip_audio_stem(&filename);
                if !stem.is_empty() {
                    retained_stems.insert(stem.to_owned());
                }
            }
        }

        let mut summary = recording_assets::AudioRetentionEvictSummary::default();
        let mut newly_evicted_bean_ids = BTreeSet::new();

        for id in eligible_ids {
            if retained_stems.contains(&id) {
                deferred_or_failed = true;
                continue;
            }
            let Some(record) = store.record(&id) else {
                continue;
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
                    continue;
                }
            }
            if !record.is_local_audio_expired_at(policy, now) {
                continue;
            }
            let lane_ids: Vec<String> = record
                .capture_lanes
                .iter()
                .filter_map(|lane| lane.asset_id.clone())
                .filter(|asset_id| !retained_stems.contains(asset_id))
                .collect();
            match recording_assets::evict_local_record_audio(root, &id, &lane_ids) {
                Ok((removed, bytes)) => {
                    if removed > 0 {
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
                }
                Err(_) => {
                    deferred_or_failed = true;
                }
            }
        }

        let mutated = self.finalize_sweep(
            root,
            policy.days(),
            revision,
            now,
            deferred_or_failed,
            summary.removed_files,
            summary.reclaimed_bytes,
            &newly_evicted_bean_ids,
        );
        (summary, newly_evicted_bean_ids, mutated)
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
}
