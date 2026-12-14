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
    },
    OpusWindows {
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
}

pub(super) enum MultiStepOutcome {
    NextPcm(Vec<u8>),
    Complete(Vec<TranscriptSegment>),
}

impl DualTranscriptionPlan {
    pub(super) fn new(mode: MultiStepTranscriptionMode, first_pcm16: &[u8]) -> Self {
        let energy = match &mode {
            MultiStepTranscriptionMode::FixedTracks {
                tracks,
                diarize_dual_speakers: true,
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
        }
    }

    pub(super) fn advance(
        &mut self,
        device: &DeviceHub,
        root: &Path,
        segments: Vec<TranscriptSegment>,
    ) -> Result<MultiStepOutcome, String> {
        let mut should_merge_speakers = false;
        match &mut self.mode {
            MultiStepTranscriptionMode::FixedTracks {
                tracks,
                diarize_dual_speakers,
            } => {
                should_merge_speakers = true;
                if let Some(track) = tracks.get(self.current_index) {
                    for mut seg in segments {
                        seg.start_ms = seg.start_ms.saturating_add(track.offset_ms);
                        seg.end_ms = seg.end_ms.saturating_add(track.offset_ms);
                        seg.speaker = Some(track.speaker.clone());
                        self.collected.push(seg);
                    }
                }
                self.current_index += 1;
                if let Some(next_track) = tracks.get(self.current_index).cloned() {
                    let pcm16 = device.decode_transcription_pcm(root, &next_track.asset_id)?;
                    if *diarize_dual_speakers {
                        self.energy.push(SpeakerEnergy::new(
                            &next_track.speaker,
                            next_track.offset_ms,
                            &pcm16,
                        ));
                    }
                    return Ok(MultiStepOutcome::NextPcm(pcm16));
                }
            }
            MultiStepTranscriptionMode::OpusWindows {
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
                    let (pcm16, next_has_more) = device
                        .decode_transcription_opus_window(root, asset_id, next_offset, win_ms)?;
                    if !pcm16.is_empty() {
                        *current_offset_ms = next_offset;
                        *has_more = next_has_more;
                        return Ok(MultiStepOutcome::NextPcm(pcm16));
                    }
                    *has_more = false;
                }
            }
        }
        if should_merge_speakers {
            merge_segments(&self.energy, &mut self.collected);
        }
        Ok(MultiStepOutcome::Complete(std::mem::take(&mut self.collected)))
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

pub(super) fn prepare_local_file_tracks(
    device: &DeviceHub,
    root: &Path,
    specs: Vec<TrackTranscriptionSpec>,
) -> Result<Vec<FileSpeechTrack>, String> {
    let mut tracks = Vec::with_capacity(specs.len());
    for spec in specs {
        let pcm = device.decode_transcription_pcm(root, &spec.asset_id)?;
        tracks.push(FileSpeechTrack {
            pcm,
            offset_ms: spec.offset_ms,
            speaker: Some(spec.speaker),
        });
    }
    Ok(tracks)
}

pub(super) fn snapshot_capture_lanes(record: &RecordHeader) -> Vec<CaptureLaneRecord> {
    let dji = record.dji_tx_lanes();
    if !dji.is_empty() {
        return dji;
    }
    record.system_audio_lanes()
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
        let mut cloned_primary = false;
        for mut lane in source_lanes
            .into_iter()
            .filter(|lane| matches!(lane.lane.as_str(), "dji_tx1" | "dji_tx2"))
        {
            if let Some(src_asset) = lane.asset_id.as_deref() {
                let dst_asset = if lane.lane == "dji_tx1" {
                    cloned_primary = true;
                    new_id.to_owned()
                } else {
                    format!("{new_id}-dji-tx2")
                };
                let _ = ensure_preview(src_asset)?;
                recording_assets::clone_audio(root, src_asset, &dst_asset)?;
                lane.asset_id = Some(dst_asset);
            }
            cloned_lanes.push(lane);
        }
        if !cloned_primary {
            let _ = ensure_preview(id)?;
            recording_assets::clone_audio(root, id, new_id)?;
        }
        return Ok(cloned_lanes);
    }

    if is_system_dual {
        let mut cloned_lanes = Vec::with_capacity(source_lanes.len());
        let mut cloned_primary = false;
        for mut lane in source_lanes
            .into_iter()
            .filter(|lane| matches!(lane.lane.as_str(), "microphone" | "system"))
        {
            if let Some(src_asset) = lane.asset_id.as_deref() {
                let dst_asset = if lane.lane == "microphone" {
                    cloned_primary = true;
                    new_id.to_owned()
                } else {
                    format!("{new_id}-system")
                };
                let _ = ensure_preview(src_asset)?;
                recording_assets::clone_audio(root, src_asset, &dst_asset)?;
                lane.asset_id = Some(dst_asset);
            }
            cloned_lanes.push(lane);
        }
        if !cloned_primary {
            let _ = ensure_preview(id)?;
            recording_assets::clone_audio(root, id, new_id)?;
        }
        return Ok(cloned_lanes);
    }

    let _ = ensure_preview(id)?;
    if recording_assets::audio_path(root, id)?.is_file() {
        recording_assets::clone_audio(root, id, new_id)?;
    } else {
        let src_opus = recording_assets::opus_path(root, id)?;
        let dst_opus = recording_assets::opus_path(root, new_id)?;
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
    }
    Ok(Vec::new())
}

impl KoeRuntime {
    pub(crate) fn recover_local_captures(&mut self) -> Result<(), String> {
        let ids: Vec<_> = self
            .store
            .query_headers(RecordQuery::Live)
            .into_iter()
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
                let staging =
                    recording_assets::audio_path(&self.root, asset_id)?.with_extension("capture");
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
        if !self.env.is_replay_mode() {
            let configured_engine = self.store.state().provider.speech_engine.clone();
            let recoverable: Vec<String> = self
                .store
                .query_headers(RecordQuery::Live)
                .into_iter()
                .filter(|record| {
                    let has_audio = recording_assets::audio_path(&self.root, record.id())
                        .is_ok_and(|path| path.is_file())
                        || recording_assets::opus_path(&self.root, record.id())
                            .is_ok_and(|path| path.is_file());
                    should_recover_local_transcription(record, &configured_engine, has_audio)
                        || (self.device.dji_recording_source(record.id())
                            == Some(DjiRecordingSource::LocalImport)
                            && record.is_live()
                            && has_audio
                            && record.is_analysis_idle()
                            && record.segment_count() == 0
                            && super::is_free_local_speech_engine(&configured_engine))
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
    if record.needs_local_transcription_recovery() {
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
}
