use super::{is_free_local_speech_engine, ProcessingHub, StartError};
use crate::host::platform::{HostPlatformKind, HostPlatformProfile};
use crate::{KoeRuntime, SpeechEngine};
use koe_client_services::product_store::{ProductStore, RecordHeader};
use koe_engine::audio::silence_squeeze::SilenceSqueezePlan;
use koe_engine::product::{AnalysisStage, MeetingAudioPolicy};

const IOS_LOCAL_ONLY: &str = "音频只留本机；请切换到 Apple 本机语音，或先保留原音稍后处理。文字纪要与问答仍可使用已配置的文字服务。";
const ANDROID_LOCAL_ONLY: &str = "音频只留本机，云端转写已关闭。如需云端转写，请在设置的「语音识别」中配置服务，并开启「允许将录音音频上传到云端」。";
const LOCAL_ASR_UNAVAILABLE: &str = "音频只留本机；请在语音设置选择 Apple 或已下载的本机模型。文字纪要与问答仍可使用已配置的文字服务。";

fn supports_file_engine(platform: &HostPlatformProfile, engine: &SpeechEngine) -> bool {
    match engine {
        SpeechEngine::AppleSpeech => platform.supports_native_speech,
        SpeechEngine::Downloaded(_) => {
            cfg!(feature = "offline-speech") && platform.kind == HostPlatformKind::Macos
        }
        SpeechEngine::Cloud => true,
    }
}

impl ProcessingHub {
    // Recovery runs before the host identifies itself. An unavailable bound engine
    // must not reserve a queue slot or silently fall back to a paid service.
    pub(super) fn release_unsupported_retries(
        &mut self,
        store: &ProductStore,
        platform: &HostPlatformProfile,
    ) {
        if platform.kind == HostPlatformKind::Ios {
            return;
        }
        let configured = &store.state().provider.speech_engine;
        self.auto_transcribe.retain(|id| {
            store.record_header(id).is_some_and(|record| {
                let bound = crate::speech::record_effective_speech_engine(record, configured);
                supports_file_engine(platform, bound)
            })
        });
    }
}

impl KoeRuntime {
    // A transferred interruption retains its engine. Only a user's explicit
    // retry may switch engines, and only if this host cannot run the old one.
    // Temporary unavailability (busy, loading, permissions) is not a switch.
    pub(crate) fn retry_engine_override(&self, record: &RecordHeader) -> Option<&SpeechEngine> {
        let configured = &self.store.state().provider.speech_engine;
        let bound = crate::speech::record_effective_speech_engine(record, configured);
        (!supports_file_engine(&self.platform, bound)
            && supports_file_engine(&self.platform, configured))
        .then_some(configured)
    }

    pub(crate) fn ensure_meeting_audio_upload(&self) -> Result<(), String> {
        if self.store.requires_reopen() {
            return Err("工作区保存结果尚未确认，请退出并重新打开 Koe。".into());
        }
        if let Some(error) = self.processing.view(&self.store).audio_policy_error {
            return Err(error.to_owned());
        }
        match self.store.state().provider.meeting_audio_policy {
            MeetingAudioPolicy::CloudAllowed => Ok(()),
            MeetingAudioPolicy::LocalOnly if self.is_ios() => Err(IOS_LOCAL_ONLY.into()),
            MeetingAudioPolicy::LocalOnly if self.platform.kind == HostPlatformKind::Android => {
                Err(ANDROID_LOCAL_ONLY.into())
            }
            MeetingAudioPolicy::LocalOnly => Err(LOCAL_ASR_UNAVAILABLE.into()),
        }
    }

    pub(crate) fn set_meeting_audio_policy(&mut self, policy: &str) -> Result<(), String> {
        let policy = match policy {
            "cloud_allowed" => MeetingAudioPolicy::CloudAllowed,
            "local_only" => MeetingAudioPolicy::LocalOnly,
            _ => return Err("无法识别实时纪要音频上传策略".into()),
        };
        let revoke = policy == MeetingAudioPolicy::LocalOnly
            || self
                .processing
                .view(&self.store)
                .audio_policy_error
                .is_some();
        if revoke {
            self.cancel_cloud_captures();
            let store = &self.store;
            let configured = &store.state().provider.speech_engine;
            let already_blocked = self.is_ios()
                && store.state().provider.meeting_audio_policy == MeetingAudioPolicy::LocalOnly;
            self.processing.revoke_cloud_for_audio_policy(|id| {
                already_blocked || store.record_header(id).is_some_and(|record| {
                    is_free_local_speech_engine(crate::speech::record_effective_speech_engine(
                        record, configured,
                    ))
                })
            })?;
        }
        let local_records = self.local_capture_record_ids();
        let pending_ids: Vec<String> = if revoke {
            self.store
                .query_headers(koe_client_services::product_store::RecordQuery::All)
                .into_iter()
                .filter(|record| {
                    record.has_pending_analysis() && !local_records.contains(record.id())
                })
                .map(|record| record.id().to_owned())
                .collect()
        } else {
            Vec::new()
        };
        let apply = |workspace: &mut koe_engine::product::ProductWorkspace| {
            let mut config = workspace.provider_configuration().clone();
            config.meeting_audio_policy = policy;
            workspace.configure_provider(config)?;
            if revoke {
                let keys: Vec<_> = workspace
                    .records()
                    .values()
                    .filter_map(|record| {
                        record
                            .pending_transcription_key()
                            .filter(|key| !local_records.contains(&key.record_id))
                            .cloned()
                    })
                    .collect();
                for key in keys {
                    workspace
                        .fail_analysis(&key, "实时纪要音频上传已取消；此前已发送的音频无法撤回。")?;
                }
            }
            Ok(())
        };
        if pending_ids.is_empty() {
            self.commit_meta_and_items(apply)?;
        } else {
            self.commit_records(&pending_ids, apply)?;
        }
        self.processing.clear_audio_policy_error();
        self.notice = Some(match policy {
            MeetingAudioPolicy::LocalOnly => {
                "实时纪要音频只保存在本机；语音引擎和文字服务可在设置中单独选择。".into()
            }
            MeetingAudioPolicy::CloudAllowed => {
                "允许实时纪要音频云端转写；已取消的任务不会自动恢复，请手动重试。".into()
            }
        });
        Ok(())
    }

    pub(super) fn start_squeezed_single_file_speech(
        &mut self,
        id: &str,
        mut pcm: Vec<u8>,
    ) -> Result<(), StartError> {
        let had_prior_segments = self
            .store
            .record_header(id)
            .is_some_and(|h| h.segment_count() > 0);
        let mut base_offset_ms = 0u64;
        if had_prior_segments {
            let resume_ms = self
                .store
                .try_record(id)?
                .ok_or("记录不存在")?
                .aggregate
                .spine
                .max_end_ms();
            if resume_ms > 0 {
                let skip_bytes = ((resume_ms as usize).saturating_mul(32)).min(pcm.len());
                pcm.drain(..skip_bytes);
                base_offset_ms = resume_ms;
            }
        }
        if pcm.is_empty() {
            if had_prior_segments {
                self.start_file_speech(id, Vec::new())?;
                return Ok(());
            }
            return Err("没有可转写的音频轨".into());
        }
        let plan = SilenceSqueezePlan::analyze_pcm16_le(&pcm);
        if !plan.was_squeezed() && base_offset_ms == 0 {
            self.start_file_speech(id, pcm)?;
            return Ok(());
        }
        let end_offset_ms = base_offset_ms.saturating_add((pcm.len() as u64) / 32);
        let tracks =
            build_squeezed_local_tracks_with_plan(pcm, &plan, base_offset_ms, end_offset_ms);
        self.start_file_speech_tracks(id, tracks)?;
        Ok(())
    }

    pub(super) fn start_next_local_opus_window(
        &mut self,
        id: &str,
        mut win_start: u64,
        skip_to_ms: u64,
    ) -> Result<bool, StartError> {
        let window_ms = self.processing.effective_transcription_window_ms();
        loop {
            let (mut pcm, has_more) = self.device.decode_transcription_window(
                &self.root,
                id,
                win_start,
                window_ms,
            )?;
            if pcm.is_empty() {
                self.processing.clear_local_opus_window(id);
                return Ok(false);
            }
            let mut track_offset_ms = win_start;
            if skip_to_ms > win_start {
                let skip_ms = skip_to_ms - win_start;
                let skip_bytes = ((skip_ms as usize).saturating_mul(32)).min(pcm.len());
                pcm.drain(..skip_bytes);
                track_offset_ms = skip_to_ms;
            }
            let next_start = win_start.saturating_add(window_ms);
            if pcm.is_empty() {
                if !has_more {
                    self.processing.clear_local_opus_window(id);
                    return Ok(false);
                }
                win_start = next_start;
                continue;
            }
            if has_more {
                self.processing.set_local_opus_window(id.to_owned(), next_start);
            } else {
                self.processing.clear_local_opus_window(id);
            }
            let tracks = build_squeezed_local_tracks(pcm, track_offset_ms, next_start);
            if let Err(err) = self.start_file_speech_tracks(id, tracks) {
                self.processing.clear_local_opus_window(id);
                return Err(err.into());
            }
            return Ok(true);
        }
    }

    pub(super) fn drive_local_opus_windows(&mut self) -> bool {
        let ids = self.processing.local_opus_window_ids();
        if ids.is_empty() {
            return false;
        }
        let mut progressed = false;
        for id in ids {
            let Some(next_start) = self.processing.local_opus_window_offset(&id) else {
                continue;
            };
            let Some(record) = self.store.record_header(&id) else {
                self.processing.clear_local_opus_window(&id);
                continue;
            };
            if !record.is_live() {
                self.processing.clear_local_opus_window(&id);
                continue;
            }
            if record.is_analysis_pending() {
                continue;
            }
            if record.is_transcription_interrupted_or_failed() {
                self.processing.clear_local_opus_window(&id);
                continue;
            }
            let engine = self.record_speech_engine(&id);
            if engine == SpeechEngine::Cloud {
                self.processing.clear_local_opus_window(&id);
                if !record.is_transcription_interrupted_or_failed() {
                    let _ = self.store.transact_record(&id, |w| {
                        let _ = w.begin_analysis(&id, AnalysisStage::Transcribing)?;
                        w.interrupt_pending();
                        Ok(())
                    });
                }
                progressed = true;
                continue;
            }
            if !self.can_admit_local_file_speech(&engine) {
                self.processing.clear_local_opus_window(&id);
                if !record.is_transcription_interrupted_or_failed() {
                    let _ = self.store.transact_record(&id, |w| {
                        let _ = w.begin_analysis(&id, AnalysisStage::Transcribing)?;
                        w.interrupt_pending();
                        Ok(())
                    });
                }
                progressed = true;
                continue;
            }
            let next = if let Some(specs) = self.transcription_tracks(record) {
                self.start_local_track_window(&id, specs, next_start)
            } else {
                self.start_next_local_opus_window(&id, next_start, next_start)
            };
            match next {
                Ok(started) => {
                    progressed = true;
                    if started {
                        break;
                    }
                    if self.store.record_header(&id).is_some_and(|h| {
                        h.segment_count() == 0
                            && !h.is_analysis_no_speech()
                            && !h.is_transcription_interrupted_or_failed()
                    }) {
                        let _ = self.store.transact_record(&id, |w| {
                            let key = w.begin_analysis(&id, AnalysisStage::Transcribing)?;
                            w.finish_transcription_no_speech(&key)
                        });
                    }
                }
                Err(error) => {
                    self.processing.clear_local_opus_window(&id);
                    let msg = error.message();
                    if !self
                        .store
                        .record_header(&id)
                        .is_some_and(RecordHeader::is_transcription_interrupted_or_failed)
                    {
                        let _ = self.store.transact_record(&id, |w| {
                            let key = w.begin_analysis(&id, AnalysisStage::Transcribing)?;
                            w.fail_analysis(&key, &msg)?;
                            Ok(())
                        });
                    }
                    self.set_error(msg);
                    progressed = true;
                }
            }
        }
        progressed
    }
}

fn build_squeezed_local_tracks(
    pcm: Vec<u8>,
    base_offset_ms: u64,
    next_window_start_ms: u64,
) -> Vec<crate::speech::FileSpeechTrack> {
    let plan = SilenceSqueezePlan::analyze_pcm16_le(&pcm);
    build_squeezed_local_tracks_with_plan(pcm, &plan, base_offset_ms, next_window_start_ms)
}

fn build_squeezed_local_tracks_with_plan(
    pcm: Vec<u8>,
    plan: &SilenceSqueezePlan,
    base_offset_ms: u64,
    next_window_start_ms: u64,
) -> Vec<crate::speech::FileSpeechTrack> {
    if !plan.was_squeezed() {
        return vec![
            crate::speech::FileSpeechTrack {
                pcm,
                offset_ms: base_offset_ms,
                speaker: None,
            },
            crate::speech::FileSpeechTrack {
                pcm: Vec::new(),
                offset_ms: next_window_start_ms,
                speaker: None,
            },
        ];
    }

    let mut tracks: Vec<crate::speech::FileSpeechTrack> = plan
        .split_squeezed_segments_le(&pcm)
        .into_iter()
        .map(|(orig_start_ms, span_pcm)| crate::speech::FileSpeechTrack {
            pcm: span_pcm,
            offset_ms: base_offset_ms.saturating_add(orig_start_ms),
            speaker: None,
        })
        .collect();
    if tracks.is_empty() {
        tracks.push(crate::speech::FileSpeechTrack {
            pcm,
            offset_ms: base_offset_ms,
            speaker: None,
        });
    }
    if tracks.len() == 1 {
        tracks.push(crate::speech::FileSpeechTrack {
            pcm: Vec::new(),
            offset_ms: next_window_start_ms,
            speaker: None,
        });
    }
    tracks
}

#[cfg(test)]
mod tests {
    use super::*;
    use koe_engine::wav::TRANSCRIPTION_WINDOW_MS;
    use std::f64::consts::PI;

    fn tone_le(duration_ms: u64, amp: f64) -> Vec<u8> {
        let count = (duration_ms as usize) * 16;
        let mut out = Vec::with_capacity(count * 2);
        for i in 0..count {
            let t = i as f64 / 16_000.0;
            let sample = (amp * (2.0 * PI * 440.0 * t).sin()).round() as i16;
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    #[test]
    fn squeezed_local_window_tracks_shrink_five_minute_35_percent_speech_and_preserve_offsets() {
        let speech_ms = 10_500u64;
        let pause_ms = 19_500u64;
        let speech = tone_le(speech_ms, 9_000.0);
        let silence = vec![0u8; (pause_ms as usize) * 32];
        let mut window_pcm = Vec::with_capacity(300_000 * 32);
        for _ in 0..10 {
            window_pcm.extend_from_slice(&speech);
            window_pcm.extend_from_slice(&silence);
        }
        let orig_bytes = window_pcm.len();
        let base_offset_ms = 900_000u64;
        let tracks = build_squeezed_local_tracks(
            window_pcm,
            base_offset_ms,
            base_offset_ms + TRANSCRIPTION_WINDOW_MS,
        );

        let sent_bytes: usize = tracks.iter().map(|t| t.pcm.len()).sum();
        let reduction = 1.0 - (sent_bytes as f64 / orig_bytes as f64);
        assert!(
            reduction >= 0.55,
            "expected >= 55% ASR payload reduction, got {:.1}%",
            reduction * 100.0
        );

        let non_empty: Vec<_> = tracks.iter().filter(|t| !t.pcm.is_empty()).collect();
        assert_eq!(non_empty.len(), 11);
        assert_eq!(non_empty[0].offset_ms, base_offset_ms);
        for (idx, track) in non_empty.iter().enumerate().take(10).skip(1) {
            let expected_speech_start = base_offset_ms + (idx as u64) * (speech_ms + pause_ms);
            let actual_speech_start = track.offset_ms + 250;
            assert_eq!(
                actual_speech_start, expected_speech_start,
                "track {idx} remapped speech start drifted"
            );
        }
    }

    #[test]
    fn unsqueezed_speech_passes_through_without_altering_bytes_or_offset() {
        let pcm = tone_le(4_000, 10_000.0);
        let expected = pcm.clone();
        let tracks = build_squeezed_local_tracks(pcm, 120_000, 1_020_000);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].offset_ms, 120_000);
        assert_eq!(tracks[0].pcm, expected);
        assert!(tracks[1].pcm.is_empty());
    }
}
