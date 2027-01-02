use crate::command::TrackTranscriptionSpec;
use crate::device::{DeviceHub, DjiRecordingSource};
use crate::speech::{
    merge_segments, FileSpeechTrack, SpeakerEnergy, MIC_SPEAKER_LABEL, SYSTEM_SPEAKER_LABEL,
};
use crate::KoeRuntime;
use koe_client_providers::TranscriptSegment;
use koe_client_services::capture_asset::CaptureAsset;
use koe_client_services::{
    product_store::{RecordHeader, RecordQuery},
    recording_assets,
};
use koe_engine::product::{CaptureLaneRecord, RecordOrigin, SpeechEngine};
use std::path::Path;

#[derive(Clone)]
pub(super) enum MultiStepTranscriptionMode {
    FixedTracks {
        tracks: Vec<TrackTranscriptionSpec>,
        diarize_dual_speakers: bool,
        window_duration_ms: u64,
        current_offset_ms: u64,
        has_more: bool,
    },
    Windows {
        asset_id: String,
        window_duration_ms: u64,
        current_offset_ms: u64,
        has_more: bool,
    },
}

#[derive(Clone)]
pub(super) struct DualTranscriptionPlan {
    energy: Vec<SpeakerEnergy>,
    mode: MultiStepTranscriptionMode,
    current_index: usize,
    collected: Vec<TranscriptSegment>,
    transcript_bytes: usize,
}

pub(super) enum MultiStepOutcome {
    NextPcm(Vec<u8>),
    Complete {
        segments: Vec<TranscriptSegment>,
        notice: Option<String>,
    },
}

impl DualTranscriptionPlan {
    pub(super) fn new(mode: MultiStepTranscriptionMode, first_pcm16: &[u8]) -> Self {
        let energy = match &mode {
            MultiStepTranscriptionMode::FixedTracks {
                tracks,
                diarize_dual_speakers: true,
                ..
            } if !tracks.is_empty() => vec![SpeakerEnergy::new(
                &tracks[0].speaker,
                tracks[0].offset_ms,
                first_pcm16,
            )],
            _ => Vec::new(),
        };
        Self {
            energy,
            mode,
            current_index: 0,
            collected: Vec::new(),
            transcript_bytes: 0,
        }
    }

    pub(super) fn asr_window(&self) -> (usize, Option<&TrackTranscriptionSpec>, u64) {
        match &self.mode {
            MultiStepTranscriptionMode::FixedTracks {
                tracks,
                current_offset_ms,
                ..
            } => (
                self.current_index,
                tracks.get(self.current_index),
                *current_offset_ms,
            ),
            MultiStepTranscriptionMode::Windows {
                current_offset_ms, ..
            } => (0, None, *current_offset_ms),
        }
    }

    pub(super) fn completed_fallback(&self) -> Option<Vec<TranscriptSegment>> {
        if self.collected.is_empty() {
            return None;
        }
        let mut segments = self.collected.clone();
        if matches!(self.mode, MultiStepTranscriptionMode::FixedTracks { .. }) {
            merge_segments(&self.energy, &mut segments);
        }
        Some(segments)
    }

    pub(super) fn advance(
        &mut self,
        device: &DeviceHub,
        root: &Path,
        segments: Vec<TranscriptSegment>,
        allow_partial: bool,
    ) -> Result<MultiStepOutcome, String> {
        for segment in &segments {
            self.transcript_bytes = self.transcript_bytes.saturating_add(segment.text.len());
            if self.transcript_bytes > 4 * 1024 * 1024 {
                return Err("累计转写文本超过 4 MiB 限制".into());
            }
        }
        let mut should_merge_speakers = false;
        let mut notice = None;
        match &mut self.mode {
            MultiStepTranscriptionMode::FixedTracks {
                tracks,
                diarize_dual_speakers,
                window_duration_ms,
                current_offset_ms,
                has_more,
            } => {
                should_merge_speakers = true;
                if let Some(track) = tracks.get(self.current_index) {
                    for mut seg in segments {
                        seg.start_ms = seg
                            .start_ms
                            .saturating_add(track.offset_ms)
                            .saturating_add(*current_offset_ms);
                        seg.end_ms = seg
                            .end_ms
                            .saturating_add(track.offset_ms)
                            .saturating_add(*current_offset_ms);
                        seg.speaker = Some(track.speaker.clone());
                        self.collected.push(seg);
                    }
                }
                if *has_more {
                    *current_offset_ms += *window_duration_ms;
                } else {
                    self.current_index += 1;
                    *current_offset_ms = 0;
                }
                if let Some(next_track) = tracks.get(self.current_index) {
                    match device.decode_transcription_window(
                        root,
                        &next_track.asset_id,
                        *current_offset_ms,
                        *window_duration_ms,
                    ) {
                        Ok((pcm16, more)) => {
                            *has_more = more;
                            if *diarize_dual_speakers {
                                if let Some(energy) = self.energy.get_mut(self.current_index) {
                                    energy.append_file_window(&pcm16);
                                } else {
                                    self.energy.push(SpeakerEnergy::new(
                                        &next_track.speaker,
                                        next_track.offset_ms,
                                        &pcm16,
                                    ));
                                }
                            }
                            return Ok(MultiStepOutcome::NextPcm(pcm16));
                        }
                        Err(error) if allow_partial && !self.collected.is_empty() => {
                            notice = Some(format!(
                                "另一路音轨读取失败（{error}），已保留已完成音轨的转写结果"
                            ));
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            MultiStepTranscriptionMode::Windows {
                asset_id,
                window_duration_ms,
                current_offset_ms,
                has_more,
            } => {
                let step_offset = *current_offset_ms;
                for mut seg in segments {
                    seg.start_ms = seg.start_ms.saturating_add(step_offset);
                    seg.end_ms = seg.end_ms.saturating_add(step_offset);
                    seg.speaker = None;
                    self.collected.push(seg);
                }
                self.current_index += 1;
                if *has_more {
                    let next_offset = step_offset.saturating_add(*window_duration_ms);
                    let win_ms = *window_duration_ms;
                    match device.decode_transcription_window(root, asset_id, next_offset, win_ms) {
                        Ok((pcm16, next_has_more)) => {
                            if !pcm16.is_empty() {
                                *current_offset_ms = next_offset;
                                *has_more = next_has_more;
                                return Ok(MultiStepOutcome::NextPcm(pcm16));
                            }
                            *has_more = false;
                        }
                        Err(error) if allow_partial && !self.collected.is_empty() => {
                            *has_more = false;
                            notice = Some(format!(
                                "后续分段读取失败（{error}），已保留已完成分段的转写结果"
                            ));
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
        }
        if should_merge_speakers {
            merge_segments(&self.energy, &mut self.collected);
        }
        Ok(MultiStepOutcome::Complete {
            segments: std::mem::take(&mut self.collected),
            notice,
        })
    }
}

fn first_span_offset_ms(lane: &CaptureLaneRecord) -> u64 {
    lane.timeline
        .first()
        .map_or(0, |span| span.start_ns / 1_000_000)
}

pub(super) fn system_dual_transcription_tracks(
    record: &RecordHeader,
) -> Option<Vec<TrackTranscriptionSpec>> {
    let lanes = record.system_audio_lanes();
    let system_lane = lanes
        .iter()
        .find(|lane| lane.lane == "system" && lane.asset_id.is_some())?;
    let system_asset = system_lane.asset_id.clone()?;
    let mut specs = Vec::with_capacity(2);
    if let Some(mic_lane) = lanes
        .iter()
        .find(|lane| lane.lane == "microphone" && lane.asset_id.is_some())
    {
        if let Some(mic_asset) = mic_lane.asset_id.clone() {
            specs.push(TrackTranscriptionSpec {
                asset_id: mic_asset,
                offset_ms: first_span_offset_ms(mic_lane),
                speaker: MIC_SPEAKER_LABEL.to_owned(),
            });
        }
    }
    specs.push(TrackTranscriptionSpec {
        asset_id: system_asset,
        offset_ms: first_span_offset_ms(system_lane),
        speaker: SYSTEM_SPEAKER_LABEL.to_owned(),
    });
    Some(specs)
}

pub(super) fn record_transcription_tracks(
    device: &DeviceHub,
    record: &RecordHeader,
) -> Option<Vec<TrackTranscriptionSpec>> {
    device
        .dji_transcription_tracks(record)
        .or_else(|| system_dual_transcription_tracks(record))
}

impl KoeRuntime {
    pub(super) fn local_track_resume_ms(
        &self,
        header: &RecordHeader,
        specs: &[TrackTranscriptionSpec],
    ) -> Result<u64, super::StartError> {
        if let Some(next) = header.next_track_window_ms() {
            return Ok(next);
        }
        if header.segment_count() == 0 {
            return Ok(0);
        }
        // Before window checkpoints, completed local batches only persisted their finals.
        // Subtract the lane origin before locating the window, even for a late-starting mic.
        let record = self.store.try_record(header.id())?.ok_or("记录不存在")?;
        let window = self.processing.effective_transcription_window_ms();
        Ok(record
            .transcript_through_last_completion()
            .filter(|s| matches!(s.provider.as_str(), "apple-speech" | "downloaded-speech"))
            .filter_map(|s| {
                let speaker = s.speaker.as_deref()?;
                let track = specs.iter().find(|track| track.speaker == speaker)?;
                let start = s.start_ms.checked_sub(track.offset_ms)?;
                Some((start / window * window).saturating_add(window))
            })
            .max()
            .unwrap_or(0))
    }

    pub(super) fn start_local_track_window(
        &mut self,
        id: &str,
        specs: Vec<TrackTranscriptionSpec>,
        start_ms: u64,
    ) -> Result<bool, super::StartError> {
        let mut tracks = Vec::with_capacity(specs.len());
        let mut has_more = false;
        let window_ms = self.processing.effective_transcription_window_ms();
        for spec in specs {
            let (pcm, more) = self.device.decode_transcription_window(
                &self.root,
                &spec.asset_id,
                start_ms,
                window_ms,
            )?;
            has_more |= more;
            if !pcm.is_empty() {
                tracks.push(FileSpeechTrack {
                    pcm,
                    offset_ms: spec.offset_ms.saturating_add(start_ms),
                    speaker: Some(spec.speaker),
                });
            }
        }
        self.processing.clear_local_opus_window(id);
        if tracks.is_empty() {
            return Ok(false);
        }
        self.start_file_speech_tracks(id, tracks)?;
        if has_more {
            self.processing.set_local_opus_window(
                id.to_owned(),
                start_ms.saturating_add(window_ms),
            );
        }
        Ok(true)
    }
}

pub(super) fn snapshot_capture_lanes(record: &RecordHeader) -> Vec<CaptureLaneRecord> {
    let dji = record.dji_tx_lanes();
    if !dji.is_empty() {
        return dji;
    }
    record.system_audio_lanes()
}

fn clone_single_audio_asset(
    root: &Path,
    src_asset: &str,
    dst_asset: &str,
    ensure_preview: &mut impl FnMut(&str) -> Result<bool, String>,
) -> Result<(), String> {
    let _ = ensure_preview(src_asset)?;
    if recording_assets::audio_path(root, src_asset)?.is_file() {
        recording_assets::clone_audio(root, src_asset, dst_asset)?;
        return Ok(());
    }
    let src_opus = recording_assets::opus_path(root, src_asset)?;
    if !src_opus.is_file() {
        recording_assets::clone_audio(root, src_asset, dst_asset)?;
        return Ok(());
    }
    let dst_opus = recording_assets::opus_path(root, dst_asset)?;
    koe_client_base::atomic_fs::reject_symlink_path(&src_opus)
        .map_err(|e| format!("无法读取原始音频：{e}"))?;
    koe_client_base::atomic_fs::reject_symlink_path(&dst_opus)
        .map_err(|e| format!("录音保存失败：{e}"))?;
    if let Some(parent) = dst_opus.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("录音保存失败：{e}"))?;
    }
    std::fs::copy(&src_opus, &dst_opus).map_err(|e| format!("录音保存失败：{e}"))?;
    std::fs::File::open(&dst_opus)
        .and_then(|f| f.sync_all())
        .map_err(|e| format!("录音落盘未完成：{e}"))?;
    Ok(())
}

pub(super) fn clone_lanes_for_retry(
    root: &Path,
    id: &str,
    new_id: &str,
    source_lanes: Vec<CaptureLaneRecord>,
    mut ensure_preview: impl FnMut(&str) -> Result<bool, String>,
) -> Result<Vec<CaptureLaneRecord>, String> {
    let is_dji = source_lanes
        .iter()
        .any(|lane| matches!(lane.lane.as_str(), "dji_tx1" | "dji_tx2"));
    let is_system_dual = !is_dji
        && source_lanes
            .iter()
            .any(|lane| lane.lane == "system" && lane.asset_id.is_some());

    if is_dji {
        let mut cloned_lanes = Vec::with_capacity(source_lanes.len());
        let mut cloned_any = false;
        for mut lane in source_lanes
            .into_iter()
            .filter(|lane| matches!(lane.lane.as_str(), "dji_tx1" | "dji_tx2"))
        {
            if let Some(src_asset) = lane.asset_id.as_deref() {
                let dst_asset = if lane.lane == "dji_tx1" {
                    new_id.to_owned()
                } else {
                    format!("{new_id}-dji-tx2")
                };
                clone_single_audio_asset(root, src_asset, &dst_asset, &mut ensure_preview)?;
                lane.asset_id = Some(dst_asset);
                cloned_any = true;
            }
            cloned_lanes.push(lane);
        }
        if !cloned_any {
            clone_single_audio_asset(root, id, new_id, &mut ensure_preview)?;
        }
        return Ok(cloned_lanes);
    }

    if is_system_dual {
        let mut cloned_lanes = Vec::with_capacity(source_lanes.len());
        let mut cloned_any = false;
        for mut lane in source_lanes
            .into_iter()
            .filter(|lane| matches!(lane.lane.as_str(), "microphone" | "system"))
        {
            if let Some(src_asset) = lane.asset_id.as_deref() {
                let dst_asset = if lane.lane == "microphone" {
                    new_id.to_owned()
                } else {
                    format!("{new_id}-system")
                };
                clone_single_audio_asset(root, src_asset, &dst_asset, &mut ensure_preview)?;
                lane.asset_id = Some(dst_asset);
                cloned_any = true;
            }
            cloned_lanes.push(lane);
        }
        if !cloned_any {
            clone_single_audio_asset(root, id, new_id, &mut ensure_preview)?;
        }
        return Ok(cloned_lanes);
    }

    clone_single_audio_asset(root, id, new_id, &mut ensure_preview)?;
    Ok(Vec::new())
}

impl KoeRuntime {
    pub(crate) fn recover_local_captures(&mut self) -> Result<(), String> {
        let audio_dir = self.root.join("audio");
        let (capture_stems, scan_failed) = match std::fs::symlink_metadata(&audio_dir) {
            Ok(meta) if meta.file_type().is_dir() => match std::fs::read_dir(&audio_dir) {
                Ok(entries) => {
                    let mut stems = std::collections::HashSet::new();
                    for entry in entries.flatten() {
                        if let Some(stem) = entry
                            .file_name()
                            .to_str()
                            .and_then(|name| name.strip_suffix(".capture"))
                        {
                            stems.insert(stem.to_owned());
                        }
                    }
                    (stems, false)
                }
                Err(_) => (std::collections::HashSet::new(), true),
            },
            Ok(_) => (std::collections::HashSet::new(), true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (std::collections::HashSet::new(), false)
            }
            Err(_) => (std::collections::HashSet::new(), true),
        };
        if scan_failed || !capture_stems.is_empty() {
            let ids: Vec<_> = self
                .store
                .query_headers(RecordQuery::Live)
                .into_iter()
                .filter(|r| {
                    scan_failed
                        || capture_stems.contains(r.id())
                        || (r.origin() == RecordOrigin::Microphone
                            && capture_stems.contains(&format!("{}-system", r.id())))
                })
                .map(|r| {
                    (
                        r.id().to_owned(),
                        r.origin() == RecordOrigin::Microphone,
                        r.has_capture_lanes(),
                    )
                })
                .collect();
            for (id, microphone, committed) in ids {
                let system_id = format!("{id}-system");
                let assets = [("microphone", &id), ("system", &system_id)]
                    .into_iter()
                    .take(if microphone { 2 } else { 1 });
                let mut outcomes = Vec::new();
                for (lane, asset_id) in assets.clone().filter(|_| !committed) {
                    let staging = recording_assets::audio_path(&self.root, asset_id)?
                        .with_extension("capture");
                    if microphone && staging.metadata().is_ok_and(|m| m.len() == 0) {
                        continue;
                    }
                    let Some(duration_ms) = CaptureAsset::recover(&self.root, asset_id)? else {
                        continue;
                    };
                    // CaptureAsset writes a canonical PCM WAV header; no runtime clock survives.
                    let mut header = [0; 28];
                    std::fs::File::open(recording_assets::audio_path(&self.root, asset_id)?)
                        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut header))
                        .map_err(|e| e.to_string())?;
                    outcomes.push(CaptureLaneRecord {
                        lane: lane.into(),
                        asset_id: Some(asset_id.clone()),
                        sample_rate: Some(u32::from_le_bytes([
                            header[24], header[25], header[26], header[27],
                        ])),
                        duration_ms,
                        interruption: Some("录音意外中断，已恢复本机音频".into()),
                        timeline: Vec::new(),
                    });
                }
                let duration = outcomes.iter().map(|l| l.duration_ms).max();
                if let Some(duration) = duration {
                    self.commit_record(&id, |w| {
                        w.finish_capture(&id, duration, &[])?;
                        if microphone {
                            w.set_capture_lanes(&id, outcomes)?;
                        }
                        Ok(())
                    })?;
                }
                if committed || duration.is_some() {
                    for (_, asset_id) in assets {
                        CaptureAsset::release_recovered(&self.root, asset_id)?;
                    }
                }
            }
        }
        if !self.env.is_replay_mode() {
            let configured_engine = self.store.state().provider.speech_engine.clone();
            let recoverable: Vec<String> = self
                .store
                .query_headers(RecordQuery::Live)
                .into_iter()
                .filter(|record| {
                    let needs_check = should_recover_local_transcription(
                        record,
                        &configured_engine,
                        true,
                    ) || (record.is_live()
                        && record.is_analysis_idle()
                        && record.segment_count() == 0
                        && super::is_free_local_speech_engine(&configured_engine)
                        && self.device.dji_recording_source(record.id())
                            == Some(DjiRecordingSource::LocalImport));
                    if !needs_check {
                        return false;
                    }
                    let has_asset = |asset_id: &str| {
                        recording_assets::audio_path(&self.root, asset_id)
                            .is_ok_and(|path| path.is_file())
                            || recording_assets::opus_path(&self.root, asset_id)
                                .is_ok_and(|path| path.is_file())
                    };
                    has_asset(record.id())
                        || snapshot_capture_lanes(record)
                            .iter()
                            .filter_map(|lane| lane.asset_id.as_deref())
                            .any(has_asset)
                })
                .map(|record| record.id().to_owned())
                .collect();
            self.processing.enqueue_auto_transcribe(recoverable);
        }
        Ok(())
    }
}

fn should_recover_local_transcription(
    record: &RecordHeader,
    configured_engine: &SpeechEngine,
    has_wav_audio: bool,
) -> bool {
    if !record.is_live() || !has_wav_audio {
        return false;
    }
    if record.needs_local_transcription_recovery()
        || (record.is_analysis_idle() && record.next_track_window_ms().is_some())
    {
        return super::is_free_local_speech_engine(crate::speech::record_effective_speech_engine(
            record,
            configured_engine,
        ));
    }
    record.is_analysis_idle()
        && super::is_free_local_speech_engine(configured_engine)
        && record.origin() == RecordOrigin::Bean
        && record.segment_count() == 0
        && super::is_free_local_speech_engine(record.effective_speech_engine(configured_engine))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::{KoeRuntime, LocalAsrEffect, MicrophonePcmChunk, PcmIngestStatus};
    use koe_client_providers::{ProviderEvent, ProviderOutput, TranscriptSegment};
    use koe_engine::product::{AnalysisStage, CaptureSpan, RecordOrigin, SpeechEngine};
    use koe_engine::wav::OpusWave;
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let dir = std::env::temp_dir().join(format!(
                "koe-dual-lane-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn wav_pcm16_segments(samples: &[i16]) -> Vec<u8> {
        let mut out = OpusWave::wav_header_with_rate((samples.len() * 2) as u32, 16_000).to_vec();
        for &s in samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    fn envelope_samples(levels_per_sec: &[i16]) -> Vec<i16> {
        let mut out = Vec::with_capacity(levels_per_sec.len() * 16_000);
        for &lvl in levels_per_sec {
            out.extend(std::iter::repeat_n(lvl, 16_000));
        }
        out
    }

    fn seed_dual_lane_record(
        runtime: &mut KoeRuntime,
        id: &str,
        mic_levels: &[i16],
        sys_levels: &[i16],
    ) {
        let mic_wav = wav_pcm16_segments(&envelope_samples(mic_levels));
        let sys_wav = wav_pcm16_segments(&envelope_samples(sys_levels));
        let sys_id = format!("{id}-system");
        recording_assets::save_audio(&runtime.root, id, &mic_wav).unwrap();
        recording_assets::save_audio(&runtime.root, &sys_id, &sys_wav).unwrap();
        let dur_ms = (mic_levels.len().max(sys_levels.len()) as u64) * 1_000;
        runtime
            .commit_record(id, |w| {
                w.insert_record(
                    id.to_owned(),
                    "Mac 双路录音".into(),
                    RecordOrigin::Microphone,
                    0,
                    1_800_000_000,
                    dur_ms,
                )?;
                w.set_capture_lanes(
                    id,
                    vec![
                        CaptureLaneRecord {
                            lane: "microphone".into(),
                            asset_id: Some(id.to_owned()),
                            sample_rate: Some(16_000),
                            duration_ms: (mic_levels.len() as u64) * 1_000,
                            interruption: None,
                            timeline: vec![CaptureSpan {
                                epoch: 0,
                                start_ns: 0,
                                sample_offset: 0,
                                sample_count: (mic_levels.len() as u64) * 16_000,
                            }],
                        },
                        CaptureLaneRecord {
                            lane: "system".into(),
                            asset_id: Some(sys_id.clone()),
                            sample_rate: Some(16_000),
                            duration_ms: (sys_levels.len() as u64) * 1_000,
                            interruption: None,
                            timeline: vec![CaptureSpan {
                                epoch: 0,
                                start_ns: 0,
                                sample_offset: 0,
                                sample_count: (sys_levels.len() as u64) * 16_000,
                            }],
                        },
                    ],
                )
            })
            .unwrap();
    }

    #[test]
    fn local_dual_window_retry_after_reopen_never_replays_committed_audio() {
        check_dual_window_retry(false, false);
    }

    #[test]
    fn local_dual_window_recovers_after_idle_quit_between_windows() {
        check_dual_window_retry(false, true);
    }

    #[test]
    fn local_dual_window_retry_recovers_legacy_completed_attempt() {
        check_dual_window_retry(true, false);
    }

    fn check_dual_window_retry(legacy: bool, quit_between_windows: bool) {
        use koe_engine::wav::TRANSCRIPTION_WINDOW_MS;
        use std::io::{Seek, SeekFrom, Write};

        let sb = Sandbox::new();
        let id = "dual-restart";
        let ready = || {
            let mut runtime = KoeRuntime::open(&sb.0).unwrap();
            runtime
                .local_asr_readiness(crate::command::Readiness::Ready, "ready".into())
                .unwrap();
            runtime
        };
        let mut runtime = ready();
        runtime.configure_speech("apple_speech", None).unwrap();
        seed_dual_lane_record(&mut runtime, id, &[4000], &[4100]);
        for (asset, level) in [(id, 5000i16), ("dual-restart-system", 5100)] {
            let path = recording_assets::audio_path(&sb.0, asset).unwrap();
            let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            let bytes = (TRANSCRIPTION_WINDOW_MS + 1000) * 32;
            file.write_all(&OpusWave::wav_header_with_rate(bytes as u32, 16_000))
                .unwrap();
            file.seek(SeekFrom::Start(44 + TRANSCRIPTION_WINDOW_MS * 32))
                .unwrap();
            file.write_all(&level.to_le_bytes().repeat(16_000)).unwrap();
        }
        let finish_window = |rt: &mut KoeRuntime| {
            let mut sample = None;
            for _ in 0..512 {
                for effect in rt.drain_local_asr_effects() {
                    match effect {
                        LocalAsrEffect::Audio { pcm16_le, .. } if sample.is_none() => {
                            sample = Some(i16::from_le_bytes([pcm16_le[0], pcm16_le[1]]));
                        }
                        LocalAsrEffect::Finish { operation_id } => {
                            let level = sample.take().unwrap();
                            if level != 0 {
                                rt.local_asr_result(
                                    operation_id,
                                    format!("audio-{level}"),
                                    50,
                                    800,
                                    true,
                                )
                                .unwrap();
                            }
                            rt.local_asr_finished(operation_id);
                        }
                        _ => {}
                    }
                }
                if !rt.store.record_header(id).unwrap().is_analysis_pending() {
                    return;
                }
                rt.poll_timers(10, 1_800_000_001);
            }
            panic!("window did not finish");
        };

        if legacy {
            runtime
                .commit_record(id, |w| {
                    let key = w.begin_analysis(id, AnalysisStage::Transcribing)?;
                    for (delivery, speaker) in [("0", "我"), ("1", "对方")] {
                        w.accept_transcript_with_speaker(
                            &key,
                            koe_engine::product::TranscriptFinal {
                                final_id: delivery,
                                text: "已提交的原文",
                                start_ms: 50,
                                end_ms: 800,
                                provider: "apple-speech",
                                speaker: Some(speaker),
                            },
                        )?;
                    }
                    w.finish_transcription(&key)?;
                    w.begin_analysis(id, AnalysisStage::Transcribing)?;
                    Ok(())
                })
                .unwrap();
        } else {
            runtime.start_transcription(id).unwrap();
            finish_window(&mut runtime);
            assert_eq!(runtime.record(id).unwrap().aggregate.spine.len(), 2);
            assert_eq!(
                runtime
                    .store
                    .record_header(id)
                    .unwrap()
                    .next_track_window_ms(),
                Some(TRANSCRIPTION_WINDOW_MS)
            );
            if quit_between_windows {
                assert!(runtime.store.record_header(id).unwrap().is_analysis_idle());
            } else {
                runtime.poll_timers(10, 1_800_000_002);
            }
        }
        if !quit_between_windows {
            assert!(runtime
                .store
                .record_header(id)
                .unwrap()
                .is_analysis_pending());
        }
        drop(runtime);

        let mut reopened = ready();
        if quit_between_windows {
            let detail = reopened.record_detail_json(id).unwrap();
            assert_eq!(detail["canRetranscribe"], json!(true));
            reopened.poll_timers(10, 1_800_000_003);
        } else {
            reopened.start_transcription(id).unwrap();
        }
        finish_window(&mut reopened);
        let record = reopened.record(id).unwrap();
        let actual: Vec<_> = record
            .aggregate
            .spine
            .iter()
            .map(|s| (s.text.as_str(), s.start_ms, s.speaker.as_deref()))
            .collect();
        assert_eq!(actual.len(), 4, "{actual:?}");
        assert_eq!(
            actual
                .iter()
                .filter(|s| s.1 < TRANSCRIPTION_WINDOW_MS)
                .count(),
            2,
            "{actual:?}"
        );
        for (text, speaker) in [("audio-5000", "我"), ("audio-5100", "对方")] {
            assert!(actual.contains(&(text, TRANSCRIPTION_WINDOW_MS + 50, Some(speaker))));
        }
        assert_eq!(record.next_track_window_ms, None);
    }

    #[test]
    fn dual_lane_local_batch_transcribes_mic_and_system_merges_timeline_and_suppresses_bleed() {
        let sb = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sb.0).unwrap();
        runtime
            .dispatch_json(
                &json!({"type": "configure_speech", "engine": "apple_speech"}).to_string(),
                1_800_000_000,
            );
        runtime
            .dispatch_json(
                &json!({"type": "local_asr_readiness", "state": "ready", "message": "ok"})
                    .to_string(),
                1_800_000_000,
            );

        // Sec 0: remote loud (8000), mic quiet bleed (2000, -12 dB) -> "对方" must win, mic bleed suppressed.
        // Sec 1: simultaneous genuine speech (5000 vs 4500, < 6 dB) -> both must survive.
        // Sec 2: local user speaks solo (7000 vs 0) -> "我" survives.
        seed_dual_lane_record(&mut runtime, "mac-dual-1", &[2000, 5000, 7000], &[8000, 4500, 0]);

        runtime.start_transcription("mac-dual-1").unwrap();

        let effects_1 = runtime.drain_local_asr_effects();
        let op_mic = effects_1
            .iter()
            .find_map(|e| match e {
                LocalAsrEffect::Start { operation_id, .. } => Some(*operation_id),
                _ => None,
            })
            .expect("mic local ASR op");
        runtime
            .local_asr_result(op_mic, "远端外放回声漏入麦克风".into(), 100, 900, true)
            .unwrap();
        runtime
            .local_asr_result(op_mic, "我这边同步确认一下接口".into(), 1100, 1900, true)
            .unwrap();
        runtime
            .local_asr_result(op_mic, "最后我总结下行动项".into(), 2100, 2900, true)
            .unwrap();
        runtime.local_asr_finished(op_mic);

        let effects_2 = runtime.drain_local_asr_effects();
        let op_sys = effects_2
            .iter()
            .find_map(|e| match e {
                LocalAsrEffect::Start { operation_id, .. } => Some(*operation_id),
                _ => None,
            })
            .expect("system local ASR op");
        runtime
            .local_asr_result(op_sys, "对方提出架构改动方案".into(), 100, 900, true)
            .unwrap();
        runtime
            .local_asr_result(op_sys, "对方同时补充兼容细节".into(), 1120, 1920, true)
            .unwrap();
        runtime.local_asr_finished(op_sys);
        runtime.poll_captures();

        let rec = runtime.record("mac-dual-1").unwrap();
        let got: Vec<_> = rec
            .aggregate
            .spine
            .iter()
            .map(|s| (s.speaker.as_deref().unwrap_or(""), s.text.as_str(), s.start_ms))
            .collect();
        assert_eq!(
            got,
            vec![
                ("对方", "对方提出架构改动方案", 100),
                ("我", "我这边同步确认一下接口", 1100),
                ("对方", "对方同时补充兼容细节", 1120),
                ("我", "最后我总结下行动项", 2100),
            ]
        );
        assert!(
            runtime.processing.is_auto_summarize_queued("mac-dual-1"),
            "completed dual-lane transcript must queue meeting minutes summary"
        );
    }

    #[test]
    fn dual_lane_cloud_batch_merges_tracks_with_bleed_suppression_and_queues_minutes() {
        let sb = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sb.0).unwrap();
        seed_dual_lane_record(&mut runtime, "mac-cloud-1", &[1500, 6000], &[8000, 0]);
        let header = runtime.record_header("mac-cloud-1").unwrap();
        let tracks = record_transcription_tracks(&runtime.device, header).expect("dual tracks");
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].speaker, "我");
        assert_eq!(tracks[1].speaker, "对方");

        let key = runtime
            .commit_record("mac-cloud-1", |w| {
                w.bind_speech_engine("mac-cloud-1", SpeechEngine::Cloud)?;
                w.begin_analysis("mac-cloud-1", AnalysisStage::Transcribing)
            })
            .unwrap();
        let mic_pcm = runtime
            .device
            .decode_transcription_pcm(&runtime.root, &tracks[0].asset_id)
            .unwrap();
        let op1 = runtime.job_seq.alloc();
        runtime
            .processing
            .test_setup_fixed_track_plan(
            &runtime.store,
                key.clone(),
                op1,
                tracks,
                true,
                &mic_pcm,
            );
        runtime.processing.test_push_completed(ProviderEvent {
            operation_id: op1,
            record_id: "mac-cloud-1".into(),
            result: Ok(ProviderOutput::Transcript {
                segments: vec![
                    TranscriptSegment {
                        start_ms: 100,
                        end_ms: 900,
                        text: "回声漏入".into(),
                        speaker: None,
                    },
                    TranscriptSegment {
                        start_ms: 1100,
                        end_ms: 1900,
                        text: "我方结论".into(),
                        speaker: None,
                    },
                ],
            }),
        });
        // Replay mode prevents real HTTP submit for track 2 while advancing plan to track 2.
        let mut replay_err = None;
        let mut notice = None;
        let mut drain_err = None;
        runtime.processing.poll(crate::processing::PollContext {
            allow_auto_summary: runtime.allows_auto_text_summary(),
            store: &mut runtime.store,
            device: &runtime.device,
            job_seq: &mut runtime.job_seq,
            root: &runtime.root,
            quitting: false,
            eff_now: 1_800_000_000,
            replay_mode: true,
            error: &mut replay_err,
            notice: &mut notice,
            drain_error: &mut drain_err,
        });
        assert!(replay_err.is_none());

        let op2 = runtime.job_seq.alloc();
        runtime
            .processing
            .test_queue_pending_transcription(op2, key.clone());
        runtime.processing.test_push_completed(ProviderEvent {
            operation_id: op2,
            record_id: "mac-cloud-1".into(),
            result: Ok(ProviderOutput::Transcript {
                segments: vec![TranscriptSegment {
                    start_ms: 100,
                    end_ms: 900,
                    text: "对方发言".into(),
                    speaker: None,
                }],
            }),
        });
        runtime.processing.poll(crate::processing::PollContext {
            allow_auto_summary: runtime.allows_auto_text_summary(),
            store: &mut runtime.store,
            device: &runtime.device,
            job_seq: &mut runtime.job_seq,
            root: &runtime.root,
            quitting: false,
            eff_now: 1_800_000_000,
            replay_mode: true,
            error: &mut replay_err,
            notice: &mut notice,
            drain_error: &mut drain_err,
        });
        assert!(replay_err.is_none());
        let rec = runtime.record("mac-cloud-1").unwrap();
        let got: Vec<_> = rec
            .aggregate
            .spine
            .iter()
            .map(|s| (s.speaker.as_deref().unwrap_or(""), s.text.as_str()))
            .collect();
        assert_eq!(got, vec![("对方", "对方发言"), ("我", "我方结论")]);
        assert!(runtime.processing.is_auto_summarize_queued("mac-cloud-1"));
    }

    #[test]
    fn live_dual_lane_capture_emits_system_and_mic_speakers_with_bleed_suppression() {
        let sb = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sb.0).unwrap();
        let now = 1_800_000_000u64;
        runtime.dispatch_json(
            &json!({"type": "configure_speech", "engine": "apple_speech"}).to_string(),
            now,
        );
        runtime.dispatch_json(
            &json!({"type": "local_asr_readiness", "state": "ready", "message": "ok"}).to_string(),
            now,
        );
        let start_snap: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({
                "type": "start_microphone",
                "inputId": "built-in-mic",
                "includeSystem": true,
                "clockNs": 1_000_000_000u64
            })
            .to_string(),
            now,
        ))
        .unwrap();
        let mic = &start_snap["microphone"];
        let record_id = mic["recordId"].as_str().unwrap().to_owned();
        let session_id = mic["sessionId"].as_str().unwrap().to_owned();

        runtime.dispatch_json(
            &json!({"type": "microphone_started", "recordId": record_id, "sessionId": session_id, "lane": "microphone", "sampleRate": 16000}).to_string(),
            now,
        );
        runtime.dispatch_json(
            &json!({"type": "microphone_started", "recordId": record_id, "sessionId": session_id, "lane": "system", "sampleRate": 16000}).to_string(),
            now,
        );

        // Feed 1s of audio (2 chunks of 8000 samples each) for both lanes:
        // First 500ms: system loud (9000), mic quiet bleed (1800, -14 dB)
        // Next 500ms: mic loud (7500), system quiet (0)
        let mic_chunk_0 = vec![1800i16; 8000];
        let sys_chunk_0 = vec![9000i16; 8000];
        let mic_chunk_1 = vec![7500i16; 8000];
        let sys_chunk_1 = vec![0i16; 8000];

        let r0 = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: &record_id,
            session_id: &session_id,
            lane: "microphone",
            sequence: 0,
            samples: &mic_chunk_0,
            timing: Some((0, 1_000_000_000)),
            last_projected_now_sec: now,
            now,
        });
        assert_eq!(r0.status, PcmIngestStatus::Accepted);
        let r1 = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: &record_id,
            session_id: &session_id,
            lane: "system",
            sequence: 0,
            samples: &sys_chunk_0,
            timing: Some((0, 1_000_000_000)),
            last_projected_now_sec: now,
            now,
        });
        assert_eq!(r1.status, PcmIngestStatus::Accepted);
        let r2 = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: &record_id,
            session_id: &session_id,
            lane: "microphone",
            sequence: 1,
            samples: &mic_chunk_1,
            timing: Some((0, 1_500_000_000)),
            last_projected_now_sec: now,
            now,
        });
        assert_eq!(r2.status, PcmIngestStatus::Accepted);
        let r3 = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: &record_id,
            session_id: &session_id,
            lane: "system",
            sequence: 1,
            samples: &sys_chunk_1,
            timing: Some((0, 1_500_000_000)),
            last_projected_now_sec: now,
            now,
        });
        assert_eq!(r3.status, PcmIngestStatus::Accepted);

        // Stop capture so both AppleLocal lanes flush and emit their operations.
        runtime.dispatch_json(&json!({"type": "stop_microphone"}).to_string(), now + 1);
        runtime.dispatch_json(
            &json!({"type": "microphone_stopped", "recordId": record_id, "sessionId": session_id, "lane": "microphone", "sequence": 2, "epoch": 0}).to_string(),
            now + 1,
        );
        runtime.dispatch_json(
            &json!({"type": "microphone_stopped", "recordId": record_id, "sessionId": session_id, "lane": "system", "sequence": 2, "epoch": 0}).to_string(),
            now + 1,
        );

        let effects_mic = runtime.drain_local_asr_effects();
        let op_mic = effects_mic
            .iter()
            .find_map(|e| match e {
                LocalAsrEffect::Start { operation_id, .. } => Some(*operation_id),
                _ => None,
            })
            .expect("live mic op");
        runtime
            .local_asr_result(op_mic, "回声漏入麦克风".into(), 50, 450, true)
            .unwrap();
        runtime
            .local_asr_result(op_mic, "我刚才说了真实发言".into(), 550, 950, true)
            .unwrap();
        runtime.local_asr_finished(op_mic);

        let effects_sys = runtime.drain_local_asr_effects();
        let op_sys = effects_sys
            .iter()
            .find_map(|e| match e {
                LocalAsrEffect::Start { operation_id, .. } => Some(*operation_id),
                _ => None,
            })
            .expect("live system op");
        runtime
            .local_asr_result(op_sys, "对方在会议里发言".into(), 50, 450, true)
            .unwrap();
        runtime.local_asr_finished(op_sys);
        runtime.poll_captures();

        let rec = runtime.record(&record_id).unwrap();
        let got: Vec<_> = rec
            .aggregate
            .spine
            .iter()
            .map(|s| (s.speaker.as_deref().unwrap_or(""), s.text.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![("我", "我刚才说了真实发言"), ("对方", "对方在会议里发言")]
        );
    }

    #[test]
    fn live_dual_lane_late_system_start_aligns_timestamps_and_bleed_suppression() {
        let sb = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sb.0).unwrap();
        let now = 1_800_000_000u64;
        runtime.dispatch_json(
            &json!({"type": "configure_speech", "engine": "apple_speech"}).to_string(),
            now,
        );
        runtime.dispatch_json(
            &json!({"type": "local_asr_readiness", "state": "ready", "message": "ok"}).to_string(),
            now,
        );
        let start_snap: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({
                "type": "start_microphone",
                "inputId": "built-in-mic",
                "includeSystem": true,
                "clockNs": 0u64
            })
            .to_string(),
            now,
        ))
        .unwrap();
        let mic = &start_snap["microphone"];
        let record_id = mic["recordId"].as_str().unwrap().to_owned();
        let session_id = mic["sessionId"].as_str().unwrap().to_owned();

        runtime.dispatch_json(
            &json!({"type": "microphone_started", "recordId": record_id, "sessionId": session_id, "lane": "microphone", "sampleRate": 16000}).to_string(),
            now,
        );
        runtime.dispatch_json(
            &json!({"type": "microphone_started", "recordId": record_id, "sessionId": session_id, "lane": "system", "sampleRate": 16000}).to_string(),
            now,
        );

        let solo_mic = vec![2500i16; 8000];
        let bleed_mic = vec![1800i16; 8000];
        let loud_sys = vec![9000i16; 8000];

        for (seq, ns) in [(0, 0u64), (1, 500_000_000u64)] {
            assert_eq!(
                runtime
                    .ingest_microphone_pcm(MicrophonePcmChunk {
                        record_id: &record_id,
                        session_id: &session_id,
                        lane: "microphone",
                        sequence: seq,
                        samples: &solo_mic,
                        timing: Some((0, ns)),
                        last_projected_now_sec: now,
                        now,
                    })
                    .status,
                PcmIngestStatus::Accepted
            );
        }
        for (idx, ns) in [(0u64, 1_000_000_000u64), (1, 1_500_000_000u64)] {
            assert_eq!(
                runtime
                    .ingest_microphone_pcm(MicrophonePcmChunk {
                        record_id: &record_id,
                        session_id: &session_id,
                        lane: "microphone",
                        sequence: 2 + idx,
                        samples: &bleed_mic,
                        timing: Some((0, ns)),
                        last_projected_now_sec: now,
                        now,
                    })
                    .status,
                PcmIngestStatus::Accepted
            );
            assert_eq!(
                runtime
                    .ingest_microphone_pcm(MicrophonePcmChunk {
                        record_id: &record_id,
                        session_id: &session_id,
                        lane: "system",
                        sequence: idx,
                        samples: &loud_sys,
                        timing: Some((0, ns)),
                        last_projected_now_sec: now,
                        now,
                    })
                    .status,
                PcmIngestStatus::Accepted
            );
        }

        runtime.dispatch_json(&json!({"type": "stop_microphone"}).to_string(), now + 2);
        runtime.dispatch_json(
            &json!({"type": "microphone_stopped", "recordId": record_id, "sessionId": session_id, "lane": "microphone", "sequence": 4, "epoch": 0}).to_string(),
            now + 2,
        );
        runtime.dispatch_json(
            &json!({"type": "microphone_stopped", "recordId": record_id, "sessionId": session_id, "lane": "system", "sequence": 2, "epoch": 0}).to_string(),
            now + 2,
        );

        let effects_mic = runtime.drain_local_asr_effects();
        let op_mic = effects_mic
            .iter()
            .find_map(|e| match e {
                LocalAsrEffect::Start { operation_id, .. } => Some(*operation_id),
                _ => None,
            })
            .expect("live mic op");
        runtime
            .local_asr_result(op_mic, "我独自先说第一句".into(), 50, 950, true)
            .unwrap();
        runtime
            .local_asr_result(op_mic, "麦克风漏进来的回声".into(), 1050, 1950, true)
            .unwrap();
        runtime.local_asr_finished(op_mic);

        let effects_sys = runtime.drain_local_asr_effects();
        let op_sys = effects_sys
            .iter()
            .find_map(|e| match e {
                LocalAsrEffect::Start { operation_id, .. } => Some(*operation_id),
                _ => None,
            })
            .expect("live system op");
        runtime
            .local_asr_result(op_sys, "对方一秒后加入发言".into(), 50, 950, true)
            .unwrap();
        runtime.local_asr_finished(op_sys);
        runtime.poll_captures();

        let rec = runtime.record(&record_id).unwrap();
        let got: Vec<_> = rec
            .aggregate
            .spine
            .iter()
            .map(|s| {
                (
                    s.speaker.as_deref().unwrap_or(""),
                    s.start_ms,
                    s.end_ms,
                    s.text.as_str(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("我", 50, 950, "我独自先说第一句"),
                ("对方", 1050, 1950, "对方一秒后加入发言"),
            ]
        );
    }

    #[test]
    fn system_only_record_retry_succeeds_without_primary_mic_wav() {
        let sb = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sb.0).unwrap();
        let now = 1_800_000_000u64;
        let configured: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({
                "type": "configure_provider",
                "apiKey": "sk-qwen-test",
                "asrProvider": "qwen",
                "asrModel": "qwen-audio-3.1-asr-flash",
                "asrEndpoint": "http://127.0.0.1:1/asr",
                "model": "deepseek-flash"
            })
            .to_string(),
            now,
        ))
        .unwrap();
        assert!(configured["error"].is_null(), "{configured}");
        runtime.dispatch_json(
            &json!({"type": "configure_speech", "engine": "cloud"}).to_string(),
            now,
        );
        runtime.dispatch_json(
            &json!({"type": "set_meeting_audio_policy", "policy": "cloud_allowed"}).to_string(),
            now,
        );

        let id = "rec-sysonly";
        let sys_asset = format!("{id}-system");
        let sys_wav = wav_pcm16_segments(&vec![6000i16; 16_000]);
        recording_assets::save_audio(&sb.0, &sys_asset, &sys_wav).unwrap();

        runtime
            .commit(|w| {
                w.insert_record(
                    id.into(),
                    "仅系统音录音".into(),
                    RecordOrigin::Microphone,
                    0,
                    now,
                    1_000,
                )?;
                w.set_capture_lanes(
                    id,
                    vec![
                        CaptureLaneRecord {
                            lane: "microphone".into(),
                            asset_id: None,
                            sample_rate: None,
                            duration_ms: 0,
                            interruption: Some("麦克风未启动".into()),
                            timeline: Vec::new(),
                        },
                        CaptureLaneRecord {
                            lane: "system".into(),
                            asset_id: Some(sys_asset.clone()),
                            sample_rate: Some(16_000),
                            duration_ms: 1_000,
                            interruption: None,
                            timeline: vec![CaptureSpan {
                                epoch: 0,
                                start_ns: 0,
                                sample_offset: 0,
                                sample_count: 16_000,
                            }],
                        },
                    ],
                )?;
                let key = w.begin_analysis(id, AnalysisStage::Transcribing)?;
                w.accept_transcript_with_speaker(
                    &key,
                    koe_engine::product::TranscriptFinal {
                        final_id: "1",
                        text: "旧的系统音草稿",
                        start_ms: 0,
                        end_ms: 900,
                        provider: "manual",
                        speaker: Some("对方"),
                    },
                )?;
                w.finish_transcription(&key)?;
                Ok(())
            })
            .unwrap();

        runtime
            .start_transcription(id)
            .expect("system-only retry must succeed without <id>.wav");
        let retry_id = runtime.snapshot(now)["selectedRecordId"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_ne!(retry_id, id);
        assert!(recording_assets::audio_path(&sb.0, &format!("{retry_id}-system"))
            .unwrap()
            .is_file());

        let rec_recover = "rec-sysonly-recover";
        let recover_sys = format!("{rec_recover}-system");
        recording_assets::save_audio(&sb.0, &recover_sys, &sys_wav).unwrap();
        runtime
            .commit(|w| {
                w.insert_record(
                    rec_recover.into(),
                    "恢复仅系统音".into(),
                    RecordOrigin::Microphone,
                    0,
                    now + 1,
                    1_000,
                )?;
                w.bind_speech_engine(rec_recover, SpeechEngine::AppleSpeech)?;
                w.set_capture_lanes(
                    rec_recover,
                    vec![
                        CaptureLaneRecord {
                            lane: "microphone".into(),
                            asset_id: None,
                            sample_rate: None,
                            duration_ms: 0,
                            interruption: Some("麦克风未启动".into()),
                            timeline: Vec::new(),
                        },
                        CaptureLaneRecord {
                            lane: "system".into(),
                            asset_id: Some(recover_sys.clone()),
                            sample_rate: Some(16_000),
                            duration_ms: 1_000,
                            interruption: None,
                            timeline: Vec::new(),
                        },
                    ],
                )?;
                let _ = w.begin_analysis(rec_recover, AnalysisStage::Transcribing)?;
                Ok(())
            })
            .unwrap();
        runtime.dispatch_json(
            &json!({"type": "configure_speech", "engine": "apple_speech"}).to_string(),
            now + 2,
        );
        drop(runtime);
        let reopened = KoeRuntime::open(&sb.0).unwrap();
        assert!(reopened
            .processing
            .test_auto_transcribe_snapshot()
            .contains(rec_recover));

        let opus_id = "rec-dual-opus";
        let opus_sys = format!("{opus_id}-system");
        let opus_bytes = b"OggS-fake-opus-payload";
        std::fs::write(recording_assets::opus_path(&sb.0, opus_id).unwrap(), opus_bytes).unwrap();
        std::fs::write(recording_assets::opus_path(&sb.0, &opus_sys).unwrap(), opus_bytes).unwrap();
        let cloned = clone_lanes_for_retry(
            &sb.0,
            opus_id,
            "rec-dual-opus-retry",
            vec![
                CaptureLaneRecord {
                    lane: "microphone".into(),
                    asset_id: Some(opus_id.into()),
                    sample_rate: Some(16_000),
                    duration_ms: 1_000,
                    interruption: None,
                    timeline: Vec::new(),
                },
                CaptureLaneRecord {
                    lane: "system".into(),
                    asset_id: Some(opus_sys),
                    sample_rate: Some(16_000),
                    duration_ms: 1_000,
                    interruption: None,
                    timeline: Vec::new(),
                },
            ],
            |_| Ok(false),
        )
        .expect("opus-only dual-lane retry clone must succeed");
        assert_eq!(cloned.len(), 2);
        assert!(recording_assets::opus_path(&sb.0, "rec-dual-opus-retry")
            .unwrap()
            .is_file());
        assert!(recording_assets::opus_path(&sb.0, "rec-dual-opus-retry-system")
            .unwrap()
            .is_file());
    }

    #[test]
    fn dual_lane_cloud_track2_failures_preserve_completed_track1_segments() {
        let sb = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sb.0).unwrap();
        let now = 1_800_000_000u64;
        let hold_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let hold_addr = hold_listener.local_addr().unwrap();
        let configured: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({
                "type": "configure_provider",
                "apiKey": "sk-qwen-test",
                "asrProvider": "qwen",
                "asrModel": "qwen-audio-3.1-asr-flash",
                "asrEndpoint": format!("http://{hold_addr}/asr"),
                "model": "deepseek-flash"
            })
            .to_string(),
            now,
        ))
        .unwrap();
        assert!(configured["error"].is_null(), "{configured}");

        let mic_pcm: Vec<u8> = vec![6000i16; 16_000]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();

        let id_missing = "rec-dual-t2-missing";
        let key_missing = runtime
            .commit(|w| {
                w.insert_record(
                    id_missing.into(),
                    "双路缺第二轨".into(),
                    RecordOrigin::Microphone,
                    0,
                    now,
                    1_000,
                )?;
                w.begin_analysis(id_missing, AnalysisStage::Transcribing)
            })
            .unwrap();
        let op_missing = runtime.job_seq.alloc();
        runtime.processing.test_setup_fixed_track_plan(
            &runtime.store,
            key_missing,
            op_missing,
            vec![
                TrackTranscriptionSpec {
                    asset_id: id_missing.into(),
                    offset_ms: 0,
                    speaker: MIC_SPEAKER_LABEL.into(),
                },
                TrackTranscriptionSpec {
                    asset_id: format!("{id_missing}-system"),
                    offset_ms: 0,
                    speaker: SYSTEM_SPEAKER_LABEL.into(),
                },
            ],
            true,
            &mic_pcm,
        );
        runtime.processing.test_push_completed(ProviderEvent {
            operation_id: op_missing,
            record_id: id_missing.into(),
            result: Ok(ProviderOutput::Transcript {
                segments: vec![TranscriptSegment {
                    start_ms: 100,
                    end_ms: 900,
                    text: "已支付转写出的麦克风段落".into(),
                    speaker: None,
                }],
            }),
        });
        assert!(runtime.poll_provider());
        let rec_missing = runtime.record(id_missing).unwrap();
        let seg_missing = rec_missing.aggregate.spine.first().expect("track 1 segment preserved");
        assert_eq!(rec_missing.aggregate.spine.len(), 1);
        assert_eq!(seg_missing.text, "已支付转写出的麦克风段落");
        assert_eq!(seg_missing.speaker.as_deref(), Some("我"));
        assert!(matches!(
            rec_missing.analysis,
            koe_engine::product::AnalysisState::Idle
        ));

        let id_err = "rec-dual-t2-err";
        let sys_wav = wav_pcm16_segments(&vec![4000i16; 16_000]);
        recording_assets::save_audio(&sb.0, &format!("{id_err}-system"), &sys_wav).unwrap();
        let key_err = runtime
            .commit(|w| {
                w.insert_record(
                    id_err.into(),
                    "双路第二轨云端失败".into(),
                    RecordOrigin::Microphone,
                    0,
                    now + 10,
                    1_000,
                )?;
                w.begin_analysis(id_err, AnalysisStage::Transcribing)
            })
            .unwrap();
        let op1 = runtime.job_seq.alloc();
        runtime.processing.test_setup_fixed_track_plan(
            &runtime.store,
            key_err.clone(),
            op1,
            vec![
                TrackTranscriptionSpec {
                    asset_id: id_err.into(),
                    offset_ms: 0,
                    speaker: MIC_SPEAKER_LABEL.into(),
                },
                TrackTranscriptionSpec {
                    asset_id: format!("{id_err}-system"),
                    offset_ms: 0,
                    speaker: SYSTEM_SPEAKER_LABEL.into(),
                },
            ],
            true,
            &mic_pcm,
        );
        runtime.processing.test_push_completed(ProviderEvent {
            operation_id: op1,
            record_id: id_err.into(),
            result: Ok(ProviderOutput::Transcript {
                segments: vec![TranscriptSegment {
                    start_ms: 120,
                    end_ms: 880,
                    text: "第一轨已完成文案".into(),
                    speaker: None,
                }],
            }),
        });
        assert!(runtime.poll_provider());
        let op2 = runtime
            .processing
            .pending_mcp_jobs()
            .into_iter()
            .find(|j| j["recordId"] == id_err)
            .and_then(|j| j["operationId"].as_u64())
            .expect("track 2 pending op");
        runtime.processing.test_push_completed(ProviderEvent {
            operation_id: op2,
            record_id: id_err.into(),
            result: Err("dashscope 503".into()),
        });
        assert!(runtime.poll_provider());
        drop(hold_listener);
        let rec_err = runtime.record(id_err).unwrap();
        let seg_err = rec_err.aggregate.spine.first().expect("track 1 segment preserved");
        assert_eq!(rec_err.aggregate.spine.len(), 1);
        assert_eq!(seg_err.text, "第一轨已完成文案");
        assert_eq!(seg_err.speaker.as_deref(), Some("我"));
        assert!(matches!(
            rec_err.analysis,
            koe_engine::product::AnalysisState::Idle
        ));
    }

    #[test]
    fn dual_lane_complete_retains_plan_across_transient_save_error_and_retry() {
        use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};

        let sb = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sb.0).unwrap();
        let now = 1_800_000_000u64;
        let hold_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let hold_addr = hold_listener.local_addr().unwrap();
        let configured: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({
                "type": "configure_provider",
                "apiKey": "sk-qwen-test",
                "asrProvider": "qwen",
                "asrModel": "qwen-audio-3.1-asr-flash",
                "asrEndpoint": format!("http://{hold_addr}/asr"),
                "model": "deepseek-flash"
            })
            .to_string(),
            now,
        ))
        .unwrap();
        assert!(configured["error"].is_null(), "{configured}");

        let id = "rec-dual-transient-save";
        let mic_pcm: Vec<u8> = vec![6000i16; 16_000]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        let sys_wav = wav_pcm16_segments(&vec![5000i16; 16_000]);
        recording_assets::save_audio(&sb.0, &format!("{id}-system"), &sys_wav).unwrap();

        let key = runtime
            .commit(|w| {
                w.insert_record(
                    id.into(),
                    "双路瞬时保存失败重试".into(),
                    RecordOrigin::Microphone,
                    0,
                    now,
                    2_000,
                )?;
                w.begin_analysis(id, AnalysisStage::Transcribing)
            })
            .unwrap();
        let op1 = runtime.job_seq.alloc();
        runtime.processing.test_setup_fixed_track_plan(
            &runtime.store,
            key,
            op1,
            vec![
                TrackTranscriptionSpec {
                    asset_id: id.into(),
                    offset_ms: 0,
                    speaker: MIC_SPEAKER_LABEL.into(),
                },
                TrackTranscriptionSpec {
                    asset_id: format!("{id}-system"),
                    offset_ms: 1_000,
                    speaker: SYSTEM_SPEAKER_LABEL.into(),
                },
            ],
            true,
            &mic_pcm,
        );
        runtime.processing.test_push_completed(ProviderEvent {
            operation_id: op1,
            record_id: id.into(),
            result: Ok(ProviderOutput::Transcript {
                segments: vec![TranscriptSegment {
                    start_ms: 100,
                    end_ms: 900,
                    text: "第一轨麦克风原话".into(),
                    speaker: None,
                }],
            }),
        });
        assert!(runtime.poll_provider());
        let op2 = runtime
            .processing
            .pending_mcp_jobs()
            .into_iter()
            .find(|j| j["recordId"] == id)
            .and_then(|j| j["operationId"].as_u64())
            .expect("track 2 pending op");
        runtime.processing.test_push_completed(ProviderEvent {
            operation_id: op2,
            record_id: id.into(),
            result: Ok(ProviderOutput::Transcript {
                segments: vec![TranscriptSegment {
                    start_ms: 100,
                    end_ms: 900,
                    text: "第二轨系统音原话".into(),
                    speaker: None,
                }],
            }),
        });

        {
            let _fault = arm_fs_fault(
                FsFaultPoint::AtomicWrite,
                0,
                "transient sqlite write fault",
            );
            runtime.poll_provider();
        }
        assert!(
            runtime
                .drain_error
                .as_deref()
                .is_some_and(|msg| msg.contains("结果等待保存")),
            "expected transient drain_error, got {:?}",
            runtime.drain_error
        );
        assert!(!runtime.processing.test_pending_is_empty());

        runtime.drain_error = None;
        assert!(runtime.poll_provider());
        drop(hold_listener);
        assert!(runtime.drain_error.is_none());
        assert!(runtime.processing.test_pending_is_empty());

        let rec = runtime.record(id).unwrap();
        let got: Vec<_> = rec
            .aggregate
            .spine
            .iter()
            .map(|s| {
                (
                    s.speaker.as_deref().unwrap_or(""),
                    s.start_ms,
                    s.end_ms,
                    s.text.as_str(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("我", 100, 900, "第一轨麦克风原话"),
                ("对方", 1_100, 1_900, "第二轨系统音原话"),
            ]
        );
        assert!(matches!(
            rec.analysis,
            koe_engine::product::AnalysisState::Idle
        ));
    }
}
