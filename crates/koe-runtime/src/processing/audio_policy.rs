use super::is_free_local_speech_engine;
use crate::KoeRuntime;
use koe_engine::product::{AnalysisStage, AnalysisState, MeetingAudioPolicy};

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
                store.record(id).is_some_and(|record| {
                    is_free_local_speech_engine(crate::speech::record_effective_speech_engine(
                        record, configured,
                    ))
                })
            })?;
        }
        let local_records = self.local_capture_record_ids();
        self.commit(|workspace| {
            let mut config = workspace.provider_configuration().clone();
            config.meeting_audio_policy = policy;
            workspace.configure_provider(config)?;
            if revoke {
                let keys: Vec<_> = workspace
                    .records()
                    .values()
                    .filter_map(|record| match &record.analysis {
                        AnalysisState::Pending {
                            key,
                            stage: AnalysisStage::Transcribing,
                        } if !local_records.contains(&key.record_id) => Some(key.clone()),
                        _ => None,
                    })
                    .collect();
                for key in keys {
                    workspace
                        .fail_analysis(&key, "实时纪要音频上传已取消；此前已发送的音频无法撤回。")?;
                }
            }
            Ok(())
        })?;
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
}
