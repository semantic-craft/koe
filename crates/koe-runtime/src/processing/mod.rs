pub(crate) mod app_update;
pub(crate) mod dji_bleed;
pub mod credentials;
pub(crate) mod provider_settings;

use crate::*;
use koe_client_providers::{
    AsrTransportMode, ProviderConfig, ProviderLane, ProviderOutput, ProviderRequest, ProviderTask,
    ThinkingMode,
};
use koe_client_services::product_store::StoreError;
use koe_engine::minutes::{
    build_meeting_minutes_system_prompt, parse_meeting_minutes_json, MinutesValidationError,
};
use std::time::Duration;

enum CompletionError {
    Save(StoreError),
    Invalid(String),
    InvalidMinutesJson(String),
}
impl From<StoreError> for CompletionError {
    fn from(error: StoreError) -> Self {
        Self::Save(error)
    }
}

const MINUTES_INSTRUCTIONS: &str =
    "只写有来源的结论、行动和记忆。没有信息的栏目留空。若用户消息开头标明录音仍在继续，保留未决事项，不推测后续内容。";

fn invalid_minutes(error: MinutesValidationError) -> CompletionError {
    let retryable_json = matches!(error, MinutesValidationError::InvalidJson(_));
    let category = match error {
        MinutesValidationError::InvalidJson(_) => "JSON 格式或字段无效",
        MinutesValidationError::UnsupportedSchemaVersion(_) => "纪要格式版本不受支持",
        MinutesValidationError::InvalidCitation { .. } => "原句编号无效",
        MinutesValidationError::UngroundedHeardVariant { .. } => "术语听写缺少来源",
        MinutesValidationError::UngroundedWageCalculation { .. } => "工资计算缺少同一句来源",
        MinutesValidationError::BaselessRatioCalculation { .. } => "比例计算缺少同一句来源",
        MinutesValidationError::UncitedPercentageNumber { .. } => "百分比缺少来源",
    };
    let message = format!("模型返回的纪要校验失败（{category}）");
    if retryable_json {
        CompletionError::InvalidMinutesJson(message)
    } else {
        CompletionError::Invalid(message)
    }
}

pub(crate) enum StartError {
    Storage(StoreError),
    Other(String),
}
impl From<StoreError> for StartError {
    fn from(error: StoreError) -> Self {
        Self::Storage(error)
    }
}
impl From<String> for StartError {
    fn from(error: String) -> Self {
        Self::Other(error)
    }
}
impl From<&str> for StartError {
    fn from(error: &str) -> Self {
        Self::Other(error.into())
    }
}
impl StartError {
    pub fn retryable(&self) -> bool {
        matches!(self, Self::Storage(error) if !matches!(error, StoreError::Domain(_)))
    }
    pub fn message(&self) -> String {
        match self {
            Self::Storage(error) => error.to_string(),
            Self::Other(error) => error.clone(),
        }
    }
}

impl KoeRuntime {
    pub(crate) fn text_provider_configured(&self) -> bool {
        if !self.active_llm_key().is_empty() {
            return true;
        }
        is_loopback_http_endpoint(&self.workspace().provider_configuration().chat_endpoint)
    }
    fn ensure_configured(&self) -> Result<(), String> {
        if !self.text_provider_configured() {
            Err("请先在模型设置中配置服务与 API Key；录音和文字已保存在本机".into())
        } else {
            Ok(())
        }
    }

    pub(crate) fn has_pending_in_lane(&self, lane: ProviderLane) -> bool {
        self.pending.values().any(|work| work.lane() == lane)
    }

    fn is_stale_summary(&self, work: &PendingWork) -> bool {
        match work {
            PendingWork::Summary(key) => self.workspace().record(&key.record_id).is_none_or(|r| {
                !r.is_live()
                    || r.content_revision != key.input_revision
                    || !matches!(
                        &r.analysis,
                        AnalysisState::Pending {
                            key: cur,
                            stage: AnalysisStage::Summarizing,
                        } if cur == key
                    )
            }),
            PendingWork::LiveSummary { key, .. } => self
                .workspace()
                .record(&key.record_id)
                .is_none_or(|r| !r.is_live()),
            PendingWork::Transcription(_) | PendingWork::Ask(_) => false,
        }
    }

    pub(crate) fn reclaim_stale_summaries(&mut self) -> Result<(), String> {
        let stale_ids: Vec<u64> = self
            .pending
            .iter()
            .filter_map(|(&id, work)| self.is_stale_summary(work).then_some(id))
            .collect();
        if stale_ids.is_empty() {
            return Ok(());
        }
        for &id in &stale_ids {
            self.provider.cancel(ProviderLane::Summary, id);
            self.pending.remove(&id);
        }
        self.completed
            .retain(|event| !stale_ids.contains(&event.operation_id));
        Ok(())
    }

    fn dji_transcription_tracks(&self, record: &ProductRecord) -> Option<Vec<TrackTranscriptionSpec>> {
        self.dji_case.transcription_tracks(record)
    }

    pub(crate) fn start_transcription(&mut self, id: &str) -> Result<(), String> {
        self.try_start_transcription(id).map_err(|e| e.message())
    }
    pub(crate) fn try_start_transcription(&mut self, id: &str) -> Result<(), StartError> {
        if self.record_speech_engine(id) != SpeechEngine::Cloud {
            let record = self.workspace().record(id).ok_or("记录不存在")?;
            record.ensure_live().map_err(|e| e.to_string())?;
            if matches!(record.analysis, AnalysisState::Pending { .. }) {
                return Err("这条记录仍在处理中".into());
            }
            if !record.aggregate.spine.is_empty()
                && !matches!(
                    record.analysis,
                    AnalysisState::Interrupted {
                        stage: None | Some(AnalysisStage::Transcribing),
                        ..
                    } | AnalysisState::Failed {
                        stage: None | Some(AnalysisStage::Transcribing),
                        ..
                    }
                )
            {
                return Err("本机转写保留已有原文，请导入新副本后重新转写".into());
            }
            if let Some(specs) = self.dji_transcription_tracks(record) {
                let factory = self.device.decoder_factory();
                let mut tracks = Vec::with_capacity(specs.len());
                for spec in specs {
                    let pcm = recording_assets::transcription_pcm_with_decoder(
                        &self.root,
                        &spec.asset_id,
                        factory,
                    )?;
                    tracks.push(crate::speech::FileSpeechTrack {
                        pcm,
                        offset_ms: spec.offset_ms,
                        speaker: Some(spec.speaker),
                    });
                }
                self.start_file_speech_tracks(id, tracks)?;
                self.auto_transcribe.remove(id);
                return Ok(());
            }
            let pcm = recording_assets::transcription_pcm_with_decoder(
                &self.root,
                id,
                self.device.decoder_factory(),
            )?;
            self.start_file_speech(id, pcm)?;
            self.auto_transcribe.remove(id);
            return Ok(());
        }
        if self.env.is_replay_mode() {
            return Ok(());
        }
        self.ensure_meeting_audio_upload()?;
        if !self.cloud_asr_configured() {
            return Err("请先配置云端语音凭据；原始录音已保留".into());
        }
        if self.has_pending_in_lane(ProviderLane::Audio) {
            return Err(StartError::Other("已有云端任务正在处理，请稍后重试".into()));
        }
        let record = self.workspace().record(id).ok_or("记录不存在")?;
        record.ensure_live().map_err(|e| e.to_string())?;
        if matches!(record.analysis, AnalysisState::Pending { .. }) {
            return Err("这条记录仍在处理中".into());
        }
        let source_dji_tracks = self.dji_transcription_tracks(record);
        let source_tx_lanes: Vec<CaptureLaneRecord> = record
            .capture_lanes
            .iter()
            .filter(|lane| matches!(lane.lane.as_str(), "dji_tx1" | "dji_tx2"))
            .cloned()
            .collect();
        let retry = if record.aggregate.spine.is_empty() {
            None
        } else {
            Some((
                format!("{id}-retry-{}", self.workspace().revision() + 1),
                format!("{}（重新转写）", record.title),
                record.aggregate.created_at_epoch_sec,
                record.aggregate.duration_ms,
                record.mode,
                record.project.clone(),
                record.all_day.clone(),
            ))
        };
        let retry_id;
        let id = if let Some((new_id, title, created, duration, mode, project, all_day)) = retry {
            let mut cloned_tx_lanes = Vec::with_capacity(source_tx_lanes.len());
            if !source_tx_lanes.is_empty() {
                let mut cloned_primary = false;
                for mut lane in source_tx_lanes {
                    if let Some(src_asset) = lane.asset_id.as_deref() {
                        let dst_asset = if lane.lane == "dji_tx1" {
                            cloned_primary = true;
                            new_id.clone()
                        } else {
                            format!("{new_id}-dji-tx2")
                        };
                        let _ = self.ensure_opus_preview(src_asset)?;
                        recording_assets::clone_audio(&self.root, src_asset, &dst_asset)?;
                        lane.asset_id = Some(dst_asset);
                    }
                    cloned_tx_lanes.push(lane);
                }
                if !cloned_primary {
                    let _ = self.ensure_opus_preview(id)?;
                    recording_assets::clone_audio(&self.root, id, &new_id)?;
                }
            } else {
                let _ = self.ensure_opus_preview(id)?;
                recording_assets::clone_audio(&self.root, id, &new_id)?;
            }
            self.refresh_audio_storage_summary();
            self.store.transact(|w| {
                w.insert_record(
                    new_id.clone(),
                    title,
                    RecordOrigin::ImportedAudio,
                    0,
                    created,
                    duration,
                )?;
                w.set_record_mode(&new_id, mode)?;
                if let Some(proj) = project.as_deref() {
                    w.set_record_project(&new_id, Some(proj))?;
                }
                if let Some(seg) = all_day {
                    w.group_all_day(&new_id, seg)?;
                }
                if !cloned_tx_lanes.is_empty() {
                    w.set_capture_lanes(&new_id, cloned_tx_lanes)?;
                }
                Ok(())
            })?;
            self.open_record(&new_id, None)?;
            self.notice = Some("正在完整转写新副本，原记录和来源引用仍保留".into());
            retry_id = new_id;
            &retry_id
        } else {
            id
        };
        let dji_tracks = self
            .workspace()
            .record(id)
            .and_then(|record| self.dji_transcription_tracks(record))
            .or_else(|| {
                source_dji_tracks.map(|mut tracks| {
                    if tracks.len() == 1 {
                        tracks[0].asset_id = id.to_owned();
                    }
                    tracks
                })
            });
        let factory = self.device.decoder_factory();
        let pcm16 = if let Some(tracks) = &dji_tracks {
            recording_assets::transcription_pcm_with_decoder(
                &self.root,
                &tracks[0].asset_id,
                factory,
            )?
        } else {
            recording_assets::transcription_pcm_with_decoder(&self.root, id, factory)?
        };
        let timeout = Duration::from_secs((pcm16.len() as u64 / 32_000 + 120).min(1800));
        let key = self.store.transact(|w| {
            w.bind_speech_engine(id, SpeechEngine::Cloud)?;
            w.begin_analysis(id, AnalysisStage::Transcribing)
        })?;
        if let Some(tracks) = dji_tracks {
            self.dual_transcriptions.insert(
                (key.record_id.clone(), key.attempt),
                DualTranscriptionPlan {
                    energy: if tracks.len() == 2 {
                        vec![dji_bleed::SpeakerEnergy::new(&tracks[0].speaker, tracks[0].offset_ms, &pcm16)]
                    } else {
                        Vec::new()
                    },
                    tracks,
                    current_index: 0,
                    collected: Vec::new(),
                },
            );
        }
        let config = self.asr_config();
        let result = self.submit(
            id,
            config,
            ProviderTask::TranscribePcm16 { pcm16 },
            timeout,
            PendingWork::Transcription(key.clone()),
        );
        if let Err(error) = &result {
            self.dual_transcriptions
                .remove(&(key.record_id.clone(), key.attempt));
            self.defer_failure(id, PendingWork::Transcription(key), error);
        } else {
            self.auto_transcribe.remove(id);
        }
        result.map_err(StartError::Other)
    }

    fn minutes_system_prompt(&self) -> String {
        build_meeting_minutes_system_prompt(
            "zh",
            &[],
            Some(MINUTES_INSTRUCTIONS),
            &self.workspace().provider_configuration().minutes_vocabulary,
        )
    }

    pub(crate) fn start_summary(&mut self, id: &str) -> Result<(), String> {
        self.try_start_summary(id).map_err(|e| e.message())
    }
    pub(crate) fn try_start_summary(&mut self, id: &str) -> Result<(), StartError> {
        if self
            .captures
            .sessions
            .get(id)
            .is_some_and(|s| !s.is_terminal() && s.capture_source().is_some())
        {
            return self.try_start_live_summary(id);
        }
        if self.env.is_replay_mode() {
            return Ok(());
        }
        self.ensure_configured()?;
        let record = self.workspace().record(id).ok_or("记录不存在")?;
        record.ensure_live().map_err(|e| e.to_string())?;
        if record.aggregate.spine.is_empty() {
            return Err("这条录音还没有文字，请先转写".into());
        }
        let sources = record.aggregate.spine.format_cited_sources().join("\n");
        self.reclaim_stale_summaries()?;
        if self.has_pending_in_lane(ProviderLane::Summary) {
            return Err(StartError::Other("已有云端任务正在处理，请稍后重试".into()));
        }
        let key = self
            .store
            .transact(|w| w.begin_analysis(id, AnalysisStage::Summarizing))?;
        let config = self.chat_config();
        let result = self.submit(
            id,
            config,
            ProviderTask::Chat {
                system: self.minutes_system_prompt(),
                user: format!("带编号原话：\n{sources}"),
            },
            Duration::from_secs(180),
            PendingWork::Summary(key.clone()),
        );
        if let Err(error) = &result {
            self.defer_failure(id, PendingWork::Summary(key), error);
        }
        result.map_err(StartError::Other)
    }

    pub(crate) fn try_start_live_summary(&mut self, id: &str) -> Result<(), StartError> {
        if self.env.is_replay_mode() {
            return Ok(());
        }
        self.ensure_configured()?;
        self.reclaim_stale_summaries()?;
        if self.has_pending_in_lane(ProviderLane::Summary) {
            return Err("已有云端任务正在处理，请稍后重试".into());
        }
        let record = self.workspace().record(id).ok_or("记录不存在")?;
        record.ensure_live().map_err(|e| e.to_string())?;
        if record.aggregate.spine.is_empty() {
            return Err("这条录音还没有文字，请先转写".into());
        }
        let sources = record.aggregate.spine.clone();
        let source_text = sources.format_cited_sources().join("\n");
        let key = self.store.transact(|w| w.begin_live_summary(id))?;
        if let Some(session) = self.captures.sessions.get_mut(id) {
            session.minutes_schedule.requested(key.input_revision);
        }
        let pending = PendingWork::LiveSummary { key, sources };
        let config = self.chat_config();
        let result = self.submit(
            id,
            config,
            ProviderTask::Chat {
                system: self.minutes_system_prompt(),
                user: format!("录音仍在继续。\n\n带编号原话：\n{source_text}"),
            },
            Duration::from_secs(180),
            pending.clone(),
        );
        if let Err(error) = &result {
            self.defer_failure(id, pending, error);
        }
        result.map_err(StartError::Other)
    }

    pub(crate) fn start_ask(
        &mut self,
        scope: SearchScope,
        question: &str,
        now: u64,
    ) -> Result<(), String> {
        let local = !self.text_provider_configured() || self.env.is_replay_mode();
        if !local && self.has_pending_in_lane(ProviderLane::Ask) {
            return Err("已有云端问答正在处理，请稍后重试".into());
        }
        let request = self
            .store
            .begin_ask(scope, question, now, local)
            .map_err(|error| {
                if self.store.requires_reopen() {
                    self.settings.mark_all_reopen_required();
                }
                error.to_string()
            })?;
        let Some(request) = request else {
            return Ok(());
        };
        let config = self.chat_config();
        let result = self.submit(
            "ask",
            config,
            ProviderTask::Chat {
                system: request.system_prompt,
                user: format!("{}\n\n{}", request.source_text, request.instruction),
            },
            Duration::from_secs(180),
            PendingWork::Ask(request.operation),
        );
        if let Err(error) = &result {
            self.defer_failure("ask", PendingWork::Ask(request.operation), error);
        }
        result
    }

    fn asr_config(&self) -> ProviderConfig {
        let cfg = self.workspace().provider_configuration();
        let asr_mode = match cfg.asr_provider {
            CloudAsrProvider::DeepSeek => AsrTransportMode::DeepSeekHttp,
            CloudAsrProvider::Qwen => match cfg.asr_model.trim() {
                QWEN_FLASH_ASR_MODEL => AsrTransportMode::DashScopeFlashHttp,
                QWEN_FILETRANS_ASR_MODEL => AsrTransportMode::DashScopeFiletransHttp,
                _ => AsrTransportMode::DashScopeWebSocket,
            },
        };
        let model = if cfg.asr_provider == CloudAsrProvider::DeepSeek {
            String::new()
        } else if cfg.asr_model.trim().is_empty() {
            DEFAULT_ASR_MODEL.into()
        } else {
            cfg.asr_model.clone()
        };
        ProviderConfig::new(
            cfg.asr_endpoint.clone(),
            model,
            self.active_asr_key().to_owned(),
        )
        .with_asr_mode(asr_mode)
    }

    fn chat_config(&self) -> ProviderConfig {
        let cfg = self.workspace().provider_configuration();
        let thinking = match cfg.llm_provider {
            LlmProvider::DeepSeek => Some(ThinkingMode::DeepSeek(cfg.enable_thinking)),
            LlmProvider::Custom => None,
        };
        ProviderConfig::new(
            cfg.chat_endpoint.clone(),
            cfg.model.clone(),
            self.active_llm_key().to_owned(),
        )
        .with_thinking(thinking)
    }

    fn defer_failure(&mut self, id: &str, pending: PendingWork, error: &str) {
        let operation_id = self.next_job;
        self.next_job += 1;
        self.pending.insert(operation_id, pending);
        self.completed
            .push_back(koe_client_providers::ProviderEvent {
                operation_id,
                record_id: id.into(),
                result: Err(error.into()),
            });
    }

    fn submit(
        &mut self,
        id: &str,
        config: ProviderConfig,
        task: ProviderTask,
        timeout: Duration,
        pending: PendingWork,
    ) -> Result<(), String> {
        if self.env.is_replay_mode() {
            return Ok(());
        }
        let operation_id = self.next_job;
        self.next_job += 1;
        let lane = pending.lane();
        self.provider.submit(
            lane,
            ProviderRequest {
                operation_id,
                record_id: id.into(),
                config,
                task,
                timeout,
            },
        )?;
        self.pending.insert(operation_id, pending);
        Ok(())
    }

    pub(crate) fn poll_provider(&mut self) -> bool {
        let events = self.provider.poll();
        let mut changed = false;
        let now = self.last_now_sec;
        for event in events {
            if self.handle_app_update_event(&event, now) {
                changed = true;
            } else {
                changed = true;
                self.completed.push_back(event);
            }
        }
        while let Some(event) = self.completed.front().cloned() {
            let Some(work) = self.pending.get(&event.operation_id).cloned() else {
                self.completed.pop_front();
                continue;
            };
            let result = match &event.result {
                Ok(output) => self.apply_output(&work, &event.record_id, output.clone()),
                Err(error) => Err(CompletionError::Invalid(error.clone())),
            };
            let succeeded = result.is_ok();
            match result {
                Err(CompletionError::Save(error)) if !matches!(error, StoreError::Domain(_)) => {
                    let message = format!("结果等待保存，正在保留本次云端返回：{error}");
                    self.drain_error = Some(message.clone());
                    self.set_error(message);
                    break;
                }
                Err(CompletionError::Save(StoreError::Domain(
                    ProductError::StaleRequest
                    | ProductError::UnknownRecord
                    | ProductError::RecordTrashed,
                ))) => {
                    if let PendingWork::Ask(operation) = work {
                        if self
                            .workspace()
                            .pending_ask()
                            .is_some_and(|request| request.operation == operation)
                        {
                            if let Err(error) = self
                                .commit(|w| w.fail_ask(operation, "来源在回答期间更新，请重新提问"))
                            {
                                self.set_error(error);
                                break;
                            }
                        }
                    }
                    if let PendingWork::LiveSummary { ref key, .. } = work {
                        match self
                            .store
                            .transact(|w| w.fail_live_summary(key, "原文已更新，等待下一轮整理"))
                        {
                            Ok(())
                            | Err(StoreError::Domain(
                                ProductError::StaleRequest
                                | ProductError::UnknownRecord
                                | ProductError::RecordTrashed,
                            )) => {}
                            Err(error) => {
                                let message = error.to_string();
                                self.drain_error = Some(message.clone());
                                self.set_error(message);
                                break;
                            }
                        }
                    }
                    if let PendingWork::Transcription(ref key) = work {
                        self.dual_transcriptions
                            .remove(&(key.record_id.clone(), key.attempt));
                    }
                    self.clear_error();
                    self.notice = Some("记录已更新，过期的处理结果已忽略".into());
                }
                Err(error) => {
                    if let PendingWork::Transcription(ref key) = work {
                        self.dual_transcriptions
                            .remove(&(key.record_id.clone(), key.attempt));
                    }
                    let is_invalid_minutes_json =
                        matches!(error, CompletionError::InvalidMinutesJson(_));
                    let error = match error {
                        CompletionError::Save(e) => e.to_string(),
                        CompletionError::Invalid(e) | CompletionError::InvalidMinutesJson(e) => e,
                    };
                    let recorded = match &work {
                        PendingWork::Transcription(key) | PendingWork::Summary(key) => {
                            self.store.transact(|w| w.fail_analysis(key, &error))
                        }
                        PendingWork::LiveSummary { key, .. } => {
                            self.store.transact(|w| w.fail_live_summary(key, &error))
                        }
                        PendingWork::Ask(operation) => {
                            self.store.transact(|w| w.fail_ask(*operation, &error))
                        }
                    };
                    match recorded {
                        Err(StoreError::Domain(
                            ProductError::StaleRequest
                            | ProductError::UnknownRecord
                            | ProductError::RecordTrashed,
                        )) => {
                            self.notice = Some("已忽略过期请求的失败结果".into());
                        }
                        Err(save_error) => {
                            let message = save_error.to_string();
                            self.drain_error = Some(message.clone());
                            self.set_error(message);
                            break;
                        }
                        Ok(()) => {
                            if is_invalid_minutes_json {
                                if let PendingWork::Summary(ref key) = work {
                                    if !self.is_quitting()
                                        && self.text_provider_configured()
                                        && self.summary_validation_retried.insert((
                                            key.record_id.clone(),
                                            key.input_revision,
                                        ))
                                    {
                                        self.clear_error();
                                        self.notice = Some(
                                            "模型返回的纪要格式异常，正在自动重试一次…".into(),
                                        );
                                        self.auto_summarize.insert(key.record_id.clone());
                                    } else {
                                        self.set_error(error);
                                    }
                                } else {
                                    self.set_error(error);
                                }
                            } else {
                                self.set_error(error);
                            }
                        }
                    }
                }
                Ok(()) => {
                    if let PendingWork::Summary(ref key) = work {
                        self.summary_validation_retried
                            .remove(&(key.record_id.clone(), key.input_revision));
                    }
                    self.clear_error();
                }
            }
            self.completed.pop_front();
            self.pending.remove(&event.operation_id);
            changed = true;
            if succeeded {
                if let PendingWork::Transcription(key) = work {
                    if !self
                        .dual_transcriptions
                        .contains_key(&(key.record_id.clone(), key.attempt))
                    {
                        self.auto_summarize.insert(key.record_id);
                    }
                }
            }
        }
        changed
    }

    fn apply_output(
        &mut self,
        work: &PendingWork,
        id: &str,
        output: ProviderOutput,
    ) -> Result<(), CompletionError> {
        match (work, output) {
            (PendingWork::Transcription(key), ProviderOutput::Transcript { segments })
                if id == key.record_id =>
            {
                let provider_tag = match self.workspace().provider_configuration().asr_provider {
                    CloudAsrProvider::DeepSeek => "deepseek",
                    CloudAsrProvider::Qwen => "dashscope",
                };
                let dual_key = (key.record_id.clone(), key.attempt);
                if let Some(mut plan) = self.dual_transcriptions.remove(&dual_key) {
                    if let Some(track) = plan.tracks.get(plan.current_index) {
                        for mut seg in segments {
                            seg.start_ms = seg.start_ms.saturating_add(track.offset_ms);
                            seg.end_ms = seg.end_ms.saturating_add(track.offset_ms);
                            seg.speaker = Some(track.speaker.clone());
                            plan.collected.push(seg);
                        }
                    }
                    plan.current_index += 1;
                    if let Some(next_track) = plan.tracks.get(plan.current_index) {
                        let pcm16 = recording_assets::transcription_pcm_with_decoder(
                            &self.root,
                            &next_track.asset_id,
                            self.device.decoder_factory(),
                        )
                        .map_err(CompletionError::Invalid)?;
                        let timeout =
                            Duration::from_secs((pcm16.len() as u64 / 32_000 + 120).min(1800));
                        plan.energy.push(dji_bleed::SpeakerEnergy::new(&next_track.speaker, next_track.offset_ms, &pcm16));
                        let config = self.asr_config();
                        self.dual_transcriptions.insert(dual_key.clone(), plan);
                        if let Err(error) = self.submit(
                            id,
                            config,
                            ProviderTask::TranscribePcm16 { pcm16 },
                            timeout,
                            PendingWork::Transcription(key.clone()),
                        ) {
                            self.dual_transcriptions.remove(&dual_key);
                            return Err(CompletionError::Invalid(error));
                        }
                        return Ok(());
                    }
                    if plan.collected.is_empty() {
                        return Err(CompletionError::Invalid(
                            "未识别到语音，录音仍已保留".into(),
                        ));
                    }
                    dji_bleed::merge_segments(&plan.energy, &mut plan.collected);
                    for (index, segment) in plan.collected.iter().enumerate() {
                        self.accept_speech_final(key, &index.to_string(), segment, provider_tag)?;
                    }
                    self.store.transact(|w| w.finish_transcription(key))?;
                    self.notice = Some("转写完成".into());
                    return Ok(());
                }
                if segments.is_empty() {
                    return Err(CompletionError::Invalid(
                        "未识别到语音，录音仍已保留".into(),
                    ));
                }
                for (index, segment) in segments.iter().enumerate() {
                    self.accept_speech_final(key, &index.to_string(), segment, provider_tag)?;
                }
                self.store.transact(|w| w.finish_transcription(key))?;
                self.notice = Some("转写完成".into());
            }
            (PendingWork::Summary(key), ProviderOutput::Chat { text }) if id == key.record_id => {
                let record = self
                    .workspace()
                    .record(id)
                    .ok_or(StoreError::Domain(ProductError::UnknownRecord))?;
                record.ensure_live().map_err(StoreError::Domain)?;
                if record.content_revision != key.input_revision
                    || !matches!(
                        &record.analysis,
                        AnalysisState::Pending {
                            key: cur,
                            stage: AnalysisStage::Summarizing,
                        } if cur == key
                    )
                {
                    return Err(CompletionError::Save(StoreError::Domain(
                        ProductError::StaleRequest,
                    )));
                }
                let minutes = parse_meeting_minutes_json(&text, &record.aggregate.spine)
                    .map_err(invalid_minutes)?;
                self.store.transact(|w| w.complete_summary(key, minutes))?;
                self.notice = Some("整理完成，待办与记忆等待你的确认".into());
            }
            (PendingWork::LiveSummary { key, sources }, ProviderOutput::Chat { text })
                if id == key.record_id =>
            {
                let minutes =
                    parse_meeting_minutes_json(&text, sources).map_err(invalid_minutes)?;
                self.store
                    .transact(|w| w.complete_live_summary(key, sources, minutes))?;
                self.notice = Some("实时纪要已更新".into());
            }
            (PendingWork::Ask(operation), ProviderOutput::Chat { text }) if id == "ask" => {
                self.store.transact(|w| w.complete_ask(*operation, &text))?
            }
            _ => return Err(CompletionError::Invalid("处理结果与原始请求不匹配".into())),
        }
        Ok(())
    }
}
