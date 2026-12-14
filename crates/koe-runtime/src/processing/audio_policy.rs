use super::{is_free_local_speech_engine, StartError, TRANSCRIPTION_WINDOW_MS};
use crate::{KoeRuntime, SpeechEngine};
use koe_client_services::product_store::RecordHeader;
use koe_engine::product::{AnalysisStage, MeetingAudioPolicy};

const LOCAL_ASR_UNAVAILABLE: &str = "音频只留本机；请在语音设置选择 Apple 或已下载的本机模型。文字纪要与问答仍可使用已配置的文字服务。";

impl KoeRuntime {
    pub(crate) fn ensure_meeting_audio_upload(&self) -> Result<(), String> {
        if self.store.requires_reopen() {
            return Err("工作区保存结果尚未确认，请退出并重新打开 Koe。".into());
        }
        if let Some(error) = self.processing.view(&self.store).audio_policy_error {
            return Err(error.to_owned());
        }
        match self.store.state().provider.meeting_audio_policy {
            MeetingAudioPolicy::CloudAllowed => Ok(()),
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
            self.processing.revoke_cloud_for_audio_policy(|id| {
                store.record_header(id).is_some_and(|record| {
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

    pub(super) fn start_next_local_opus_window(
        &mut self,
        id: &str,
        mut win_start: u64,
        skip_to_ms: u64,
    ) -> Result<bool, StartError> {
        loop {
            let (mut pcm, has_more) = self.device.decode_transcription_opus_window(
                &self.root,
                id,
                win_start,
                TRANSCRIPTION_WINDOW_MS,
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
            let next_start = win_start.saturating_add(TRANSCRIPTION_WINDOW_MS);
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
            let tracks = vec![
                crate::speech::FileSpeechTrack {
                    pcm,
                    offset_ms: track_offset_ms,
                    speaker: None,
                },
                crate::speech::FileSpeechTrack {
                    pcm: Vec::new(),
                    offset_ms: next_start,
                    speaker: None,
                },
            ];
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
            if record.is_transcription_interrupted_or_failed()
                && record.latest_failure_message() != Some("未识别到语音，原始录音已保留")
            {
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
                continue;
            }
            if !self.can_admit_local_file_speech(&engine) {
                if !record.is_transcription_interrupted_or_failed() {
                    let _ = self.store.transact_record(&id, |w| {
                        let _ = w.begin_analysis(&id, AnalysisStage::Transcribing)?;
                        w.interrupt_pending();
                        Ok(())
                    });
                }
                continue;
            }
            match self.start_next_local_opus_window(&id, next_start, next_start) {
                Ok(started) => {
                    progressed = true;
                    if started {
                        break;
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
