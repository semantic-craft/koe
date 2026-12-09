mod app_update;
mod audio_policy;
pub mod credentials;
mod provider_settings;

pub(crate) use app_update::AppUpdateDto;
pub(crate) use provider_settings::ConfigureProviderParams;

use crate::command::{JobSequence, TrackTranscriptionSpec};
use crate::device::{DeviceHub, DjiRecordingSource};
use crate::speech::{merge_segments, SpeakerEnergy};
use crate::{KoeRuntime, RuntimeError};
use koe_client_providers::{
    AsrTransportMode, ProviderConfig, ProviderEvent, ProviderLane, ProviderOutput, ProviderPool,
    ProviderRequest, ProviderTask, ThinkingMode,
};
use koe_client_services::capture_asset::CaptureAsset;
use koe_client_services::product_store::{ProductStore, RecordHeader, RecordQuery, StoreError};
use koe_client_services::recording_assets;
use koe_engine::domain::SegmentId;
use koe_engine::minutes::{
    build_meeting_minutes_system_prompt, parse_meeting_minutes_json, MinutesValidationError,
};
use koe_engine::product::{
    AllDaySegment, AnalysisStage, AnalysisState, CaptureLaneRecord, CloudAsrProvider, LlmProvider,
    ProductError, RecordOrigin, RequestKey, SearchScope, SpeechEngine, TranscriptFinal,
    DEFAULT_ASR_MODEL, QWEN_FILETRANS_ASR_MODEL, QWEN_FLASH_ASR_MODEL,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::time::Duration;

#[derive(Clone)]
struct DualTranscriptionPlan {
    energy: Vec<SpeakerEnergy>,
    tracks: Vec<TrackTranscriptionSpec>,
    current_index: usize,
    collected: Vec<koe_client_providers::TranscriptSegment>,
}

#[derive(Clone)]
enum PendingWork {
    Transcription(RequestKey),
    Summary(RequestKey),
    LiveSummary {
        key: RequestKey,
        sources: koe_engine::domain::UtteranceSpine,
    },
    Ask(u64),
}

impl PendingWork {
    const fn lane(&self) -> ProviderLane {
        match self {
            Self::Transcription(_) => ProviderLane::Audio,
            Self::Summary(_) | Self::LiveSummary { .. } => ProviderLane::Summary,
            Self::Ask(_) => ProviderLane::Ask,
        }
    }
}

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

enum StartError {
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
    fn retryable(&self) -> bool {
        matches!(self, Self::Storage(error) if !matches!(error, StoreError::Domain(_)))
    }

    fn message(&self) -> String {
        match self {
            Self::Storage(error) => error.to_string(),
            Self::Other(error) => error.clone(),
        }
    }
}

pub(crate) struct ProcessingView<'a> {
    pub pending_count: usize,
    pub completed_count: usize,
    pub has_pending_or_completed: bool,
    pub summary_busy: bool,
    pub audio_policy_error: Option<&'a str>,
    pub qwen_ready: bool,
    pub deepseek_ready: bool,
    pub credentials_isolated: bool,
    pub credential_state: &'static str,
    pub deepseek_credential_state: &'static str,
    pub text_provider_configured: bool,
    pub cloud_asr_configured: bool,
    pub app_version: String,
    pub app_build: &'a str,
}

pub(crate) struct ProcessingHub {
    provider: ProviderPool,
    app_update: app_update::AppUpdateState,
    settings: provider_settings::ProviderSettings,
    credentials: Box<dyn credentials::CredentialStore>,
    pending: BTreeMap<u64, PendingWork>,
    dual_transcriptions: BTreeMap<(String, u64), DualTranscriptionPlan>,
    completed: VecDeque<ProviderEvent>,
    auto_transcribe: BTreeSet<String>,
    auto_summarize: BTreeSet<String>,
    summary_validation_retried: BTreeSet<(String, u64)>,
    audio_policy_error: Option<String>,
}

pub(crate) type ProcessingBusyKey<'a> = (
    Vec<(&'a u64, u8, Option<&'a str>)>,
    Vec<(u64, &'a str)>,
    Vec<&'a str>,
);

struct PollContext<'a> {
    store: &'a mut ProductStore,
    device: &'a DeviceHub,
    job_seq: &'a mut JobSequence,
    root: &'a Path,
    quitting: bool,
    eff_now: u64,
    replay_mode: bool,
    error: &'a mut Option<RuntimeError>,
    notice: &'a mut Option<String>,
    drain_error: &'a mut Option<String>,
}

struct ProviderJobSpec<'a> {
    id: &'a str,
    config: ProviderConfig,
    task: ProviderTask,
    timeout: Duration,
    pending: PendingWork,
}

impl ProcessingHub {
    pub(crate) fn open(credentials: Box<dyn credentials::CredentialStore>) -> Result<Self, String> {
        Ok(Self {
            provider: ProviderPool::new()?,
            app_update: Default::default(),
            settings: Default::default(),
            credentials,
            pending: BTreeMap::new(),
            dual_transcriptions: BTreeMap::new(),
            completed: VecDeque::new(),
            auto_transcribe: BTreeSet::new(),
            auto_summarize: BTreeSet::new(),
            summary_validation_retried: BTreeSet::new(),
            audio_policy_error: None,
        })
    }

    pub(crate) fn view<'a>(&'a self, store: &'a ProductStore) -> ProcessingView<'a> {
        ProcessingView {
            pending_count: self.pending.len(),
            completed_count: self.completed.len(),
            has_pending_or_completed: !self.pending.is_empty() || !self.completed.is_empty(),
            summary_busy: self.has_pending_in_lane(ProviderLane::Summary),
            audio_policy_error: self.audio_policy_error.as_deref(),
            qwen_ready: self.qwen_ready(),
            deepseek_ready: self.deepseek_ready(),
            credentials_isolated: self.credentials_isolated(),
            credential_state: self.credential_state(store),
            deepseek_credential_state: self.deepseek_credential_state(store),
            text_provider_configured: self.text_provider_configured_for(store),
            cloud_asr_configured: self.cloud_asr_configured_for(store),
            app_version: self.current_app_version(),
            app_build: self.current_app_build(),
        }
    }

    pub(crate) fn mark_reopen_required(&mut self) {
        self.settings.mark_all_reopen_required();
    }

    pub(crate) fn enqueue_auto_transcribe(&mut self, ids: impl IntoIterator<Item = String>) {
        self.auto_transcribe.extend(ids);
    }

    pub(crate) fn queue_auto_summarize(&mut self, id: String) {
        self.auto_summarize.insert(id);
    }

    pub(crate) fn is_auto_transcribe_queued(&self, id: &str) -> bool {
        self.auto_transcribe.contains(id)
    }

    pub(crate) fn is_auto_summarize_queued(&self, id: &str) -> bool {
        self.auto_summarize.contains(id)
    }

    pub(crate) fn has_pending_transcription(&self, id: &str) -> bool {
        self.pending
            .values()
            .any(|work| matches!(work, PendingWork::Transcription(key) if key.record_id == id))
    }

    pub(crate) fn has_pending_summary(&self, id: &str) -> bool {
        self.pending.values().any(|work| {
            matches!(
                work,
                PendingWork::Summary(key) | PendingWork::LiveSummary { key, .. }
                    if key.record_id == id
            )
        })
    }

    pub(crate) fn is_transcription_pending(&self, id: &str) -> bool {
        self.has_pending_transcription(id)
            || self.completed.iter().any(|event| {
                event.record_id == id
                    && matches!(
                        self.pending.get(&event.operation_id),
                        Some(PendingWork::Transcription(_))
                    )
            })
            || self.auto_transcribe.contains(id)
    }

    pub(crate) fn projection_busy_key(&self) -> ProcessingBusyKey<'_> {
        let pending = self
            .pending
            .iter()
            .map(|(op, work)| match work {
                PendingWork::Transcription(k) => (op, 0, Some(k.record_id.as_str())),
                PendingWork::Summary(k) => (op, 1, Some(k.record_id.as_str())),
                PendingWork::LiveSummary { key, .. } => (op, 2, Some(key.record_id.as_str())),
                PendingWork::Ask(_) => (op, 3, None),
            })
            .collect();
        let completed = self
            .completed
            .iter()
            .map(|ev| (ev.operation_id, ev.record_id.as_str()))
            .collect();
        let auto_transcribe = self.auto_transcribe.iter().map(String::as_str).collect();
        (pending, completed, auto_transcribe)
    }

    pub(crate) fn has_pending_or_completed_work_for(&self, id: &str, store: &ProductStore) -> bool {
        let ask_cites_id = |op: Option<u64>| store.state().pending_ask_references(id, op);
        let pending_work_busy = self.pending.values().any(|work| match work {
            PendingWork::Transcription(key)
            | PendingWork::Summary(key)
            | PendingWork::LiveSummary { key, .. } => key.record_id == id,
            PendingWork::Ask(op) => ask_cites_id(Some(*op)),
        });
        let completed_busy = self.completed.iter().any(|event| {
            event.record_id == id
                || (event.record_id == "ask"
                    && match self.pending.get(&event.operation_id) {
                        Some(PendingWork::Ask(op)) => ask_cites_id(Some(*op)),
                        _ => ask_cites_id(None),
                    })
        });
        pending_work_busy || completed_busy
    }

    pub(crate) fn has_queued_auto_work(
        &self,
        store: &ProductStore,
        record_engine: impl Fn(&str) -> SpeechEngine,
        cloud_upload_ok: bool,
    ) -> bool {
        (!self.auto_summarize.is_empty() && self.text_provider_configured_for(store))
            || (!self.auto_transcribe.is_empty()
                && self.auto_transcribe.iter().any(|id| {
                    let engine = record_engine(id);
                    engine != SpeechEngine::Cloud
                        || (self.cloud_asr_configured_for(store) && cloud_upload_ok)
                }))
    }

    pub(crate) fn detach_records(&mut self, removed_ids: &BTreeSet<String>) {
        for id in removed_ids {
            self.auto_transcribe.remove(id);
            self.auto_summarize.remove(id);
        }
        self.summary_validation_retried
            .retain(|(rid, _)| !removed_ids.contains(rid));
    }

    pub(crate) fn pending_mcp_jobs(&self) -> Vec<Value> {
        self.pending
            .iter()
            .map(|(op_id, work)| match work {
                PendingWork::Transcription(key) => {
                    json!({"operationId": op_id, "kind": "transcription", "recordId": key.record_id})
                }
                PendingWork::Summary(key) | PendingWork::LiveSummary { key, .. } => {
                    json!({"operationId": op_id, "kind": "summary", "recordId": key.record_id})
                }
                PendingWork::Ask(op) => {
                    json!({"operationId": op_id, "kind": "ask", "askOperation": op})
                }
            })
            .collect()
    }

    pub(crate) fn revoke_cloud_for_audio_policy(
        &mut self,
        keep_auto_transcribe: impl Fn(&str) -> bool,
    ) -> Result<(), String> {
        self.audio_policy_error = Some("音频上传已暂停；策略尚未保存，请重新设置。".into());
        self.auto_transcribe.retain(|id| keep_auto_transcribe(id));
        let jobs: Vec<_> = self
            .pending
            .iter()
            .filter_map(|(id, work)| matches!(work, PendingWork::Transcription(_)).then_some(*id))
            .collect();
        if !jobs.is_empty() {
            let cancelled = self.provider.cancel_audio();
            self.pending.retain(|id, _| !jobs.contains(id));
            self.completed
                .retain(|event| !jobs.contains(&event.operation_id));
            cancelled?;
        }
        Ok(())
    }

    pub(crate) fn clear_audio_policy_error(&mut self) {
        self.audio_policy_error = None;
    }

    pub(crate) fn dequeue_auto_transcribe(&mut self, id: &str) {
        self.auto_transcribe.remove(id);
    }

    fn next_auto_summarize_id(&self, store: &ProductStore) -> Option<String> {
        if self.text_provider_configured_for(store)
            && !self.has_pending_in_lane(ProviderLane::Summary)
        {
            self.auto_summarize.first().cloned()
        } else {
            None
        }
    }

    fn retain_and_list_auto_transcribe(
        &mut self,
        is_blocked_cloud_import: impl Fn(&str) -> bool,
    ) -> (bool, Vec<String>) {
        if self.auto_transcribe.is_empty() {
            return (false, Vec::new());
        }
        let blocked_imports: Vec<_> = self
            .auto_transcribe
            .iter()
            .filter(|id| is_blocked_cloud_import(id))
            .cloned()
            .collect();
        for id in blocked_imports {
            self.auto_transcribe.remove(&id);
        }
        (
            self.has_pending_in_lane(ProviderLane::Audio),
            self.auto_transcribe.iter().cloned().collect(),
        )
    }

    fn commit_auto_item_result(&mut self, id: &str, summary: bool, result: &Result<(), StartError>) {
        let started = self.pending.values().any(|work| match work {
            PendingWork::Transcription(key)
            | PendingWork::Summary(key)
            | PendingWork::LiveSummary { key, .. } => key.record_id == id,
            PendingWork::Ask(_) => false,
        });
        if result.is_ok() || result.as_ref().is_err_and(|e| !e.retryable()) || started {
            if summary {
                self.auto_summarize.remove(id);
            } else {
                self.auto_transcribe.remove(id);
            }
        }
    }

    fn audio_lane_busy(&self) -> bool {
        self.has_pending_in_lane(ProviderLane::Audio)
    }

    fn ensure_configured(&self, store: &ProductStore) -> Result<(), String> {
        if !self.text_provider_configured_for(store) {
            Err("请先在模型设置中配置服务与 API Key；录音和文字已保存在本机".into())
        } else {
            Ok(())
        }
    }

    fn has_pending_in_lane(&self, lane: ProviderLane) -> bool {
        self.pending.values().any(|work| work.lane() == lane)
    }

    fn is_stale_summary(&self, store: &ProductStore, work: &PendingWork) -> bool {
        match work {
            PendingWork::Summary(key) => store
                .record_header(&key.record_id)
                .is_none_or(|r| !r.is_pending_summary_for(key)),
            PendingWork::LiveSummary { key, .. } => {
                store.record_header(&key.record_id).is_none_or(|r| !r.is_live())
            }
            PendingWork::Transcription(_) | PendingWork::Ask(_) => false,
        }
    }

    pub(crate) fn reclaim_stale_summaries(&mut self, store: &ProductStore) {
        let stale_ids: Vec<u64> = self
            .pending
            .iter()
            .filter_map(|(&id, work)| self.is_stale_summary(store, work).then_some(id))
            .collect();
        if stale_ids.is_empty() {
            return;
        }
        for &id in &stale_ids {
            self.provider.cancel(ProviderLane::Summary, id);
            self.pending.remove(&id);
        }
        self.completed
            .retain(|event| !stale_ids.contains(&event.operation_id));
    }

    fn minutes_system_prompt(store: &ProductStore) -> String {
        build_meeting_minutes_system_prompt(
            "zh",
            &[],
            Some(MINUTES_INSTRUCTIONS),
            &store.state().provider.minutes_vocabulary,
        )
    }

    fn asr_config(&self, store: &ProductStore) -> ProviderConfig {
        let cfg = store.state().provider;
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
            self.active_asr_key_for(store).to_owned(),
        )
        .with_asr_mode(asr_mode)
    }

    fn chat_config(&self, store: &ProductStore) -> ProviderConfig {
        let cfg = store.state().provider;
        let thinking = match cfg.llm_provider {
            LlmProvider::DeepSeek => Some(ThinkingMode::DeepSeek(cfg.enable_thinking)),
            LlmProvider::Custom => None,
        };
        ProviderConfig::new(
            cfg.chat_endpoint.clone(),
            cfg.model.clone(),
            self.active_llm_key_for(store).to_owned(),
        )
        .with_thinking(thinking)
    }

    fn defer_failure(&mut self, job_seq: &mut JobSequence, id: &str, pending: PendingWork, error: &str) {
        let operation_id = job_seq.alloc();
        self.pending.insert(operation_id, pending);
        self.completed.push_back(ProviderEvent {
            operation_id,
            record_id: id.into(),
            result: Err(error.into()),
        });
    }

    fn submit(
        &mut self,
        job_seq: &mut JobSequence,
        replay_mode: bool,
        spec: ProviderJobSpec<'_>,
    ) -> Result<(), String> {
        if replay_mode {
            return Ok(());
        }
        let operation_id = job_seq.alloc();
        let lane = spec.pending.lane();
        self.provider.submit(
            lane,
            ProviderRequest {
                operation_id,
                record_id: spec.id.into(),
                config: spec.config,
                task: spec.task,
                timeout: spec.timeout,
            },
        )?;
        self.pending.insert(operation_id, spec.pending);
        Ok(())
    }

    fn submit_cloud_transcription(
        &mut self,
        store: &mut ProductStore,
        job_seq: &mut JobSequence,
        replay_mode: bool,
        id: &str,
        pcm16: Vec<u8>,
        dji_tracks: Option<Vec<TrackTranscriptionSpec>>,
    ) -> Result<(), StartError> {
        let timeout = Duration::from_secs((pcm16.len() as u64 / 32_000 + 120).min(1800));
        let key = self.commit_provider_record(store, id, |w| {
            w.bind_speech_engine(id, SpeechEngine::Cloud)?;
            w.begin_analysis(id, AnalysisStage::Transcribing)
        })?;
        if let Some(tracks) = dji_tracks {
            self.dual_transcriptions.insert(
                (key.record_id.clone(), key.attempt),
                DualTranscriptionPlan {
                    energy: if tracks.len() == 2 {
                        vec![SpeakerEnergy::new(
                            &tracks[0].speaker,
                            tracks[0].offset_ms,
                            &pcm16,
                        )]
                    } else {
                        Vec::new()
                    },
                    tracks,
                    current_index: 0,
                    collected: Vec::new(),
                },
            );
        }
        let config = self.asr_config(store);
        let result = self.submit(
            job_seq,
            replay_mode,
            ProviderJobSpec {
                id,
                config,
                task: ProviderTask::TranscribePcm16 { pcm16 },
                timeout,
                pending: PendingWork::Transcription(key.clone()),
            },
        );
        if let Err(error) = &result {
            self.dual_transcriptions
                .remove(&(key.record_id.clone(), key.attempt));
            self.defer_failure(job_seq, id, PendingWork::Transcription(key), error);
        } else {
            self.auto_transcribe.remove(id);
        }
        result.map_err(StartError::Other)
    }

    fn start_summary_job(
        &mut self,
        store: &mut ProductStore,
        job_seq: &mut JobSequence,
        replay_mode: bool,
        id: &str,
    ) -> Result<(), StartError> {
        if replay_mode {
            return Ok(());
        }
        self.ensure_configured(store)?;
        let record = store
            .try_record(id)
            .map_err(StartError::Storage)?
            .ok_or("记录不存在")?;
        record.ensure_live().map_err(|e| e.to_string())?;
        if record.aggregate.spine.is_empty() {
            return Err("这条录音还没有文字，请先转写".into());
        }
        let sources = record.aggregate.spine.format_cited_sources().join("\n");
        self.reclaim_stale_summaries(store);
        if self.has_pending_in_lane(ProviderLane::Summary) {
            return Err(StartError::Other("已有云端任务正在处理，请稍后重试".into()));
        }
        let system = Self::minutes_system_prompt(store);
        let key = self.commit_provider_record(store, id, |w| {
            w.begin_analysis(id, AnalysisStage::Summarizing)
        })?;
        let config = self.chat_config(store);
        let result = self.submit(
            job_seq,
            replay_mode,
            ProviderJobSpec {
                id,
                config,
                task: ProviderTask::Chat {
                    system,
                    user: format!("带编号原话：\n{sources}"),
                },
                timeout: Duration::from_secs(180),
                pending: PendingWork::Summary(key.clone()),
            },
        );
        if let Err(error) = &result {
            self.defer_failure(job_seq, id, PendingWork::Summary(key), error);
        }
        result.map_err(StartError::Other)
    }

    fn start_live_summary_job(
        &mut self,
        store: &mut ProductStore,
        job_seq: &mut JobSequence,
        replay_mode: bool,
        id: &str,
        on_dispatched: impl FnOnce(&RequestKey),
    ) -> Result<(), StartError> {
        if replay_mode {
            return Ok(());
        }
        self.ensure_configured(store)?;
        self.reclaim_stale_summaries(store);
        if self.has_pending_in_lane(ProviderLane::Summary) {
            return Err("已有云端任务正在处理，请稍后重试".into());
        }
        let record = store
            .try_record(id)
            .map_err(StartError::Storage)?
            .ok_or("记录不存在")?;
        record.ensure_live().map_err(|e| e.to_string())?;
        if record.aggregate.spine.is_empty() {
            return Err("这条录音还没有文字，请先转写".into());
        }
        let sources = record.aggregate.spine.clone();
        let source_text = sources.format_cited_sources().join("\n");
        let system = Self::minutes_system_prompt(store);
        let key = self.commit_provider_record(store, id, |w| w.begin_live_summary(id))?;
        on_dispatched(&key);
        let pending = PendingWork::LiveSummary { key, sources };
        let config = self.chat_config(store);
        let result = self.submit(
            job_seq,
            replay_mode,
            ProviderJobSpec {
                id,
                config,
                task: ProviderTask::Chat {
                    system,
                    user: format!("录音仍在继续。\n\n带编号原话：\n{source_text}"),
                },
                timeout: Duration::from_secs(180),
                pending: pending.clone(),
            },
        );
        if let Err(error) = &result {
            self.defer_failure(job_seq, id, pending, error);
        }
        result.map_err(StartError::Other)
    }

    fn start_ask_job(
        &mut self,
        store: &mut ProductStore,
        job_seq: &mut JobSequence,
        replay_mode: bool,
        scope: SearchScope,
        question: &str,
        now: u64,
    ) -> Result<(), String> {
        let local = !self.text_provider_configured_for(store) || replay_mode;
        if !local && self.has_pending_in_lane(ProviderLane::Ask) {
            return Err("已有云端问答正在处理，请稍后重试".into());
        }
        let request = store
            .begin_ask(scope, question, now, local)
            .map_err(|error| {
                if store.requires_reopen() {
                    self.settings.mark_all_reopen_required();
                }
                error.to_string()
            })?;
        let Some(request) = request else {
            return Ok(());
        };
        let config = self.chat_config(store);
        let result = self.submit(
            job_seq,
            replay_mode,
            ProviderJobSpec {
                id: "ask",
                config,
                task: ProviderTask::Chat {
                    system: request.system_prompt,
                    user: format!("{}\n\n{}", request.source_text, request.instruction),
                },
                timeout: Duration::from_secs(180),
                pending: PendingWork::Ask(request.operation),
            },
        );
        if let Err(error) = &result {
            self.defer_failure(job_seq, "ask", PendingWork::Ask(request.operation), error);
        }
        result
    }

    fn poll(&mut self, mut ctx: PollContext<'_>) -> bool {
        let events = self.provider.poll();
        let mut changed = false;
        for event in events {
            if self.handle_app_update_event(&event, ctx.eff_now, ctx.notice) {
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
                Ok(output) => self.apply_output(&mut ctx, &work, &event.record_id, output.clone()),
                Err(error) => Err(CompletionError::Invalid(error.clone())),
            };
            let succeeded = result.is_ok();
            match result {
                Err(CompletionError::Save(error)) if !matches!(error, StoreError::Domain(_)) => {
                    let message = format!("结果等待保存，正在保留本次云端返回：{error}");
                    *ctx.drain_error = Some(message.clone());
                    *ctx.error = Some(RuntimeError::External(message));
                    break;
                }
                Err(CompletionError::Save(StoreError::Domain(
                    ProductError::StaleRequest
                    | ProductError::UnknownRecord
                    | ProductError::RecordTrashed,
                ))) => {
                    if let PendingWork::Ask(operation) = work {
                        if ctx
                            .store
                            .state()
                            .pending_ask
                            .is_some_and(|request| request.operation == operation)
                        {
                            if let Err(error) = self.commit_provider(ctx.store, |w| {
                                w.fail_ask(operation, "来源在回答期间更新，请重新提问")
                            }) {
                                *ctx.error = Some(RuntimeError::External(error));
                                break;
                            }
                        }
                    }
                    if let PendingWork::LiveSummary { ref key, .. } = work {
                        match ctx.store.transact_record(&key.record_id, |w| {
                            w.fail_live_summary(key, "原文已更新，等待下一轮整理")
                        }) {
                            Ok(())
                            | Err(StoreError::Domain(
                                ProductError::StaleRequest
                                | ProductError::UnknownRecord
                                | ProductError::RecordTrashed,
                            )) => {}
                            Err(error) => {
                                let message = error.to_string();
                                *ctx.drain_error = Some(message.clone());
                                *ctx.error = Some(RuntimeError::External(message));
                                break;
                            }
                        }
                    }
                    if let PendingWork::Transcription(ref key) = work {
                        self.dual_transcriptions
                            .remove(&(key.record_id.clone(), key.attempt));
                    }
                    *ctx.error = None;
                    *ctx.notice = Some("记录已更新，过期的处理结果已忽略".into());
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
                        PendingWork::Transcription(key) | PendingWork::Summary(key) => ctx
                            .store
                            .transact_record(&key.record_id, |w| w.fail_analysis(key, &error)),
                        PendingWork::LiveSummary { key, .. } => ctx
                            .store
                            .transact_record(&key.record_id, |w| w.fail_live_summary(key, &error)),
                        PendingWork::Ask(operation) => {
                            ctx.store.transact(|w| w.fail_ask(*operation, &error))
                        }
                    };
                    match recorded {
                        Err(StoreError::Domain(
                            ProductError::StaleRequest
                            | ProductError::UnknownRecord
                            | ProductError::RecordTrashed,
                        )) => {
                            *ctx.notice = Some("已忽略过期请求的失败结果".into());
                        }
                        Err(save_error) => {
                            let message = save_error.to_string();
                            *ctx.drain_error = Some(message.clone());
                            *ctx.error = Some(RuntimeError::External(message));
                            break;
                        }
                        Ok(()) => {
                            if is_invalid_minutes_json {
                                if let PendingWork::Summary(ref key) = work {
                                    if !ctx.quitting
                                        && self.text_provider_configured_for(ctx.store)
                                        && self.summary_validation_retried.insert((
                                            key.record_id.clone(),
                                            key.input_revision,
                                        ))
                                    {
                                        *ctx.error = None;
                                        *ctx.notice = Some(
                                            "模型返回的纪要格式异常，正在自动重试一次…".into(),
                                        );
                                        self.auto_summarize.insert(key.record_id.clone());
                                    } else {
                                        *ctx.error = Some(RuntimeError::External(error));
                                    }
                                } else {
                                    *ctx.error = Some(RuntimeError::External(error));
                                }
                            } else {
                                *ctx.error = Some(RuntimeError::External(error));
                            }
                        }
                    }
                }
                Ok(()) => {
                    if let PendingWork::Summary(ref key) = work {
                        self.summary_validation_retried
                            .remove(&(key.record_id.clone(), key.input_revision));
                    }
                    *ctx.error = None;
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
        if ctx.store.requires_reopen() {
            self.settings.mark_all_reopen_required();
        }
        changed
    }

    fn apply_output(
        &mut self,
        ctx: &mut PollContext<'_>,
        work: &PendingWork,
        id: &str,
        output: ProviderOutput,
    ) -> Result<(), CompletionError> {
        match (work, output) {
            (PendingWork::Transcription(key), ProviderOutput::Transcript { segments })
                if id == key.record_id =>
            {
                let provider_tag = match ctx.store.state().provider.asr_provider {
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
                        let pcm16 = ctx
                            .device
                            .decode_transcription_pcm(ctx.root, &next_track.asset_id)
                            .map_err(CompletionError::Invalid)?;
                        let timeout =
                            Duration::from_secs((pcm16.len() as u64 / 32_000 + 120).min(1800));
                        plan.energy.push(SpeakerEnergy::new(
                            &next_track.speaker,
                            next_track.offset_ms,
                            &pcm16,
                        ));
                        let config = self.asr_config(ctx.store);
                        self.dual_transcriptions.insert(dual_key.clone(), plan);
                        if let Err(error) = self.submit(
                            ctx.job_seq,
                            ctx.replay_mode,
                            ProviderJobSpec {
                                id,
                                config,
                                task: ProviderTask::TranscribePcm16 { pcm16 },
                                timeout,
                                pending: PendingWork::Transcription(key.clone()),
                            },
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
                    merge_segments(&plan.energy, &mut plan.collected);
                    for (index, segment) in plan.collected.iter().enumerate() {
                        accept_transcript_segment(
                            ctx.store,
                            key,
                            &index.to_string(),
                            segment,
                            provider_tag,
                        )?;
                    }
                    ctx.store
                        .transact_record(&key.record_id, |w| w.finish_transcription(key))?;
                    *ctx.notice = Some("转写完成".into());
                    return Ok(());
                }
                if segments.is_empty() {
                    return Err(CompletionError::Invalid(
                        "未识别到语音，录音仍已保留".into(),
                    ));
                }
                for (index, segment) in segments.iter().enumerate() {
                    accept_transcript_segment(
                        ctx.store,
                        key,
                        &index.to_string(),
                        segment,
                        provider_tag,
                    )?;
                }
                ctx.store
                    .transact_record(&key.record_id, |w| w.finish_transcription(key))?;
                *ctx.notice = Some("转写完成".into());
            }
            (PendingWork::Summary(key), ProviderOutput::Chat { text }) if id == key.record_id => {
                let record = ctx
                    .store
                    .try_record(id)?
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
                ctx.store
                    .transact_record(&key.record_id, |w| w.complete_summary(key, minutes))?;
                *ctx.notice = Some("整理完成，待办与记忆等待你的确认".into());
            }
            (PendingWork::LiveSummary { key, sources }, ProviderOutput::Chat { text })
                if id == key.record_id =>
            {
                let minutes =
                    parse_meeting_minutes_json(&text, sources).map_err(invalid_minutes)?;
                ctx.store.transact_record(&key.record_id, |w| {
                    w.complete_live_summary(key, sources, minutes)
                })?;
                *ctx.notice = Some("实时纪要已更新".into());
            }
            (PendingWork::Ask(operation), ProviderOutput::Chat { text }) if id == "ask" => {
                ctx.store.transact(|w| w.complete_ask(*operation, &text))?
            }
            _ => return Err(CompletionError::Invalid("处理结果与原始请求不匹配".into())),
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn test_pending_is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn test_completed_is_empty(&self) -> bool {
        self.completed.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn test_queue_pending_ask(&mut self, job_seq: &mut JobSequence, operation: u64) -> u64 {
        let job = job_seq.alloc();
        self.pending.insert(job, PendingWork::Ask(operation));
        job
    }

    #[cfg(test)]
    pub(crate) fn test_queue_pending_transcription(&mut self, operation: u64, key: RequestKey) {
        self.pending
            .insert(operation, PendingWork::Transcription(key));
    }

    #[cfg(test)]
    pub(crate) fn test_push_completed(&mut self, event: ProviderEvent) {
        self.completed.push_back(event);
    }

    #[cfg(test)]
    pub(crate) fn test_fail_front_completed(&mut self, msg: &str) {
        if let Some(front) = self.completed.front_mut() {
            front.result = Err(msg.to_owned());
        }
    }

    #[cfg(test)]
    pub(crate) fn test_pending_transcription_key(&self, operation: u64) -> Option<RequestKey> {
        match self.pending.get(&operation) {
            Some(PendingWork::Transcription(key)) => Some(key.clone()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_auto_transcribe_insert(&mut self, id: String) {
        self.auto_transcribe.insert(id);
    }

    #[cfg(test)]
    pub(crate) fn test_auto_transcribe_remove(&mut self, id: &str) {
        self.auto_transcribe.remove(id);
    }

    #[cfg(test)]
    pub(crate) fn test_auto_transcribe_len(&self) -> usize {
        self.auto_transcribe.len()
    }

    #[cfg(test)]
    pub(crate) fn test_auto_transcribe_snapshot(&self) -> BTreeSet<String> {
        self.auto_transcribe.clone()
    }

    #[cfg(test)]
    pub(crate) fn test_auto_summarize_insert(&mut self, id: String) {
        self.auto_summarize.insert(id);
    }

    #[cfg(test)]
    pub(crate) fn test_auto_summarize_snapshot(&self) -> BTreeSet<String> {
        self.auto_summarize.clone()
    }
}

fn accept_transcript_segment(
    store: &mut ProductStore,
    key: &RequestKey,
    delivery: &str,
    segment: &koe_client_providers::TranscriptSegment,
    provider: &str,
) -> Result<SegmentId, StoreError> {
    store.transact_record(&key.record_id, |w| {
        w.accept_transcript_with_speaker(
            key,
            TranscriptFinal {
                final_id: delivery,
                text: &segment.text,
                start_ms: segment.start_ms,
                end_ms: segment.end_ms,
                provider,
                speaker: segment.speaker.as_deref(),
            },
        )
    })
}

impl KoeRuntime {
    pub(crate) fn reclaim_stale_summaries(&mut self) -> Result<(), String> {
        self.processing.reclaim_stale_summaries(&self.store);
        Ok(())
    }

    fn dji_transcription_tracks(&self, record: &RecordHeader) -> Option<Vec<TrackTranscriptionSpec>> {
        self.device.dji_transcription_tracks(record)
    }

    pub(crate) fn start_transcription(&mut self, id: &str) -> Result<(), String> {
        self.try_start_transcription(id).map_err(|e| e.message())
    }

    fn try_start_transcription(&mut self, id: &str) -> Result<(), StartError> {
        if self.record_speech_engine(id) != SpeechEngine::Cloud {
            let record = self.store.record_header(id).ok_or("记录不存在")?;
            record.ensure_live().map_err(|e| e.to_string())?;
            if record.is_analysis_pending() {
                return Err("这条记录仍在处理中".into());
            }
            if record.segment_count() > 0 && !record.is_transcription_interrupted_or_failed() {
                return Err("本机转写保留已有原文，请导入新副本后重新转写".into());
            }
            if let Some(specs) = self.dji_transcription_tracks(record) {
                let mut tracks = Vec::with_capacity(specs.len());
                for spec in specs {
                    let pcm = self
                        .device
                        .decode_transcription_pcm(&self.root, &spec.asset_id)?;
                    tracks.push(crate::speech::FileSpeechTrack {
                        pcm,
                        offset_ms: spec.offset_ms,
                        speaker: Some(spec.speaker),
                    });
                }
                self.start_file_speech_tracks(id, tracks)?;
                self.processing.dequeue_auto_transcribe(id);
                return Ok(());
            }
            let pcm = self.device.decode_transcription_pcm(&self.root, id)?;
            self.start_file_speech(id, pcm)?;
            self.processing.dequeue_auto_transcribe(id);
            return Ok(());
        }
        if self.env.is_replay_mode() {
            return Ok(());
        }
        self.ensure_meeting_audio_upload()?;
        if !self.cloud_asr_configured() {
            return Err("请先配置云端语音凭据；原始录音已保留".into());
        }
        if self.processing.audio_lane_busy() {
            return Err(StartError::Other("已有云端任务正在处理，请稍后重试".into()));
        }
        let record = self.store.record_header(id).ok_or("记录不存在")?;
        record.ensure_live().map_err(|e| e.to_string())?;
        if record.is_analysis_pending() {
            return Err("这条记录仍在处理中".into());
        }
        let source_dji_tracks = self.dji_transcription_tracks(record);
        let source_tx_lanes: Vec<CaptureLaneRecord> = record.dji_tx_lanes();
        let retry = if record.segment_count() == 0 {
            None
        } else {
            let all_day = record
                .all_day_run_id()
                .zip(record.all_day_ordinal())
                .map(|(run_id, ordinal)| AllDaySegment {
                    run_id: run_id.to_owned(),
                    ordinal,
                });
            Some((
                format!("{id}-retry-{}", self.store.state().revision + 1),
                format!("{}（重新转写）", record.title()),
                record.created_at_epoch_sec(),
                record.duration_ms(),
                record.mode(),
                record.project().map(str::to_owned),
                all_day,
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
            self.processing
                .commit_provider_record(&mut self.store, &new_id, |w| {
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
            .store
            .record_header(id)
            .and_then(|record| self.dji_transcription_tracks(record))
            .or_else(|| {
                source_dji_tracks.map(|mut tracks| {
                    if tracks.len() == 1 {
                        tracks[0].asset_id = id.to_owned();
                    }
                    tracks
                })
            });
        let pcm16 = if let Some(tracks) = &dji_tracks {
            self.device
                .decode_transcription_pcm(&self.root, &tracks[0].asset_id)?
        } else {
            self.device.decode_transcription_pcm(&self.root, id)?
        };
        self.processing.submit_cloud_transcription(
            &mut self.store,
            &mut self.job_seq,
            self.env.is_replay_mode(),
            id,
            pcm16,
            dji_tracks,
        )
    }

    pub(crate) fn start_summary(&mut self, id: &str) -> Result<(), String> {
        self.try_start_summary(id).map_err(|e| e.message())
    }

    fn try_start_summary(&mut self, id: &str) -> Result<(), StartError> {
        if self.speech.record_status(id).is_active_capture {
            return self.try_start_live_summary_inner(id);
        }
        self.processing.start_summary_job(
            &mut self.store,
            &mut self.job_seq,
            self.env.is_replay_mode(),
            id,
        )
    }

    pub(crate) fn try_start_live_summary(&mut self, id: &str) -> Result<(), String> {
        self.try_start_live_summary_inner(id).map_err(|e| e.message())
    }

    fn try_start_live_summary_inner(&mut self, id: &str) -> Result<(), StartError> {
        let capture = &mut self.capture;
        let speech = &self.speech;
        self.processing.start_live_summary_job(
            &mut self.store,
            &mut self.job_seq,
            self.env.is_replay_mode(),
            id,
            |key| capture.record_live_summary_dispatched(id, key, speech),
        )
    }

    pub(crate) fn start_ask(
        &mut self,
        scope: SearchScope,
        question: &str,
        now: u64,
    ) -> Result<(), String> {
        self.processing.start_ask_job(
            &mut self.store,
            &mut self.job_seq,
            self.env.is_replay_mode(),
            scope,
            question,
            now,
        )
    }

    pub(crate) fn poll_provider(&mut self) -> bool {
        let eff_now = self.last_now_sec;
        let quitting = self.is_quitting();
        let replay_mode = self.env.is_replay_mode();
        self.processing.poll(PollContext {
            store: &mut self.store,
            device: &self.device,
            job_seq: &mut self.job_seq,
            root: &self.root,
            quitting,
            eff_now,
            replay_mode,
            error: &mut self.error,
            notice: &mut self.notice,
            drain_error: &mut self.drain_error,
        })
    }

    pub(crate) fn drive_analysis_queue(&mut self) {
        if self.is_quitting() || self.env.is_replay_mode() {
            return;
        }
        let _ = self.reclaim_stale_summaries();
        if let Some(id) = self.processing.next_auto_summarize_id(&self.store) {
            self.drive_next_auto_item(&id, true);
        }
        let active_asr_key_empty = self.active_asr_key().is_empty();
        let cloud_upload_err = self.ensure_meeting_audio_upload().is_err();
        let (audio_lane_busy, candidates) = {
            let store = &self.store;
            let device = &self.device;
            self.processing.retain_and_list_auto_transcribe(|id| {
                let configured = &store.state().provider.speech_engine;
                let engine = store.record_header(id).map_or(configured, |record| {
                    crate::speech::record_effective_speech_engine(record, configured)
                });
                // A later engine switch must not turn a local import into paid work.
                *engine == SpeechEngine::Cloud
                    && device.dji_recording_source(id).is_some_and(|source| {
                        source == crate::device::DjiRecordingSource::LocalImport
                            || (source == crate::device::DjiRecordingSource::CaseImport
                                && (active_asr_key_empty || cloud_upload_err))
                    })
            })
        };
        if !candidates.is_empty() {
            let dji_importing = self.device.view().dji_case_importing;
            let next_id = candidates.into_iter().find(|id| {
                if dji_importing && self.device.dji_recording_source(id).is_some() {
                    // The other TX may still be joining this record.
                    return false;
                }
                let engine = self.record_speech_engine(id);
                if engine == SpeechEngine::Cloud {
                    !audio_lane_busy
                } else {
                    self.can_admit_local_file_speech(&engine)
                }
            });
            if let Some(id) = next_id {
                self.drive_next_auto_item(&id, false);
            }
        }
    }

    fn drive_next_auto_item(&mut self, id: &str, summary: bool) {
        let needed = self.store.record_header(id).is_some_and(|record| {
            record.is_live()
                && if summary {
                    record.segment_count() > 0
                        && (!record.is_analysis_ready_for_current() || record.is_minutes_stale())
                } else {
                    record.segment_count() == 0 || record.is_transcription_interrupted()
                }
        });
        let result = if !needed {
            Ok(())
        } else if summary {
            self.try_start_summary(id)
        } else {
            self.try_start_transcription(id)
        };
        self.processing.commit_auto_item_result(id, summary, &result);
        if let Err(error) = result {
            self.set_error(error.message());
        }
    }

    pub(crate) fn drive_live_minutes(&mut self, elapsed_ms: u64) {
        let processing = self.processing.view(&self.store);
        let can_dispatch = !self.is_quitting()
            && processing.text_provider_configured
            && !processing.summary_busy;
        let Some(id) = self
            .capture
            .advance_live_minutes(&self.store, &self.speech, elapsed_ms, can_dispatch)
        else {
            return;
        };
        if let Err(error) = self.try_start_live_summary(&id) {
            self.set_error(error);
        }
    }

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
                            && is_free_local_speech_engine(&configured_engine))
                })
                .map(|record| record.id().to_owned())
                .collect();
            self.processing.enqueue_auto_transcribe(recoverable);
        }
        Ok(())
    }
}

pub(super) fn is_free_local_speech_engine(engine: &SpeechEngine) -> bool {
    matches!(
        engine,
        SpeechEngine::AppleSpeech | SpeechEngine::Downloaded(_)
    )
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
        return is_free_local_speech_engine(crate::speech::record_effective_speech_engine(
            record,
            configured_engine,
        ));
    }
    record.is_analysis_idle()
        && is_free_local_speech_engine(configured_engine)
        && record.origin() == RecordOrigin::Bean
        && record.segment_count() == 0
        && is_free_local_speech_engine(record.effective_speech_engine(configured_engine))
}

#[cfg(test)]
mod tests {
    use super::*;
    use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let path = std::env::temp_dir().join(format!(
                "koe-processing-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn seed_cloud_audio_record(runtime: &mut KoeRuntime, root: &Path, id: &str, with_spine: bool) {
        let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(640, 16_000).to_vec();
        wav.extend(vec![0u8; 640]);
        recording_assets::save_audio(root, id, &wav).unwrap();
        runtime
            .commit(|w| {
                w.insert_record(
                    id.into(),
                    id.into(),
                    RecordOrigin::ImportedAudio,
                    0,
                    1_800_000_000,
                    20,
                )?;
                w.bind_speech_engine(id, SpeechEngine::Cloud)?;
                if with_spine {
                    let key = w.begin_analysis(id, AnalysisStage::Transcribing)?;
                    w.accept_transcript(&key, "partial-1", "existing text", 0, 20, "dashscope")?;
                    w.interrupt_pending();
                }
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn cloud_transcription_transient_store_error_is_retryable_and_stays_queued() {
        for (label, with_spine, skip_atomic_renames) in [
            ("submit-cloud", false, 0usize),
            ("retry-copy", true, 1usize),
        ] {
            let dir = TempDir::new(label);
            let mut runtime = KoeRuntime::open(&dir.0).unwrap();
            let configured: Value = serde_json::from_str(&runtime.dispatch_json(
                &json!({
                    "type": "configure_provider",
                    "apiKey": "transient-store-test-key",
                    "model": "deepseek-chat",
                    "asrEndpoint": "https://dashscope.aliyuncs.com/api-ws/v1/inference"
                })
                .to_string(),
                1_800_000_000,
            ))
            .unwrap();
            assert!(configured["error"].is_null(), "{configured}");
            runtime.configure_speech("cloud", None).unwrap();
            runtime.set_meeting_audio_policy("cloud_allowed").unwrap();

            let id = format!("rec-{label}");
            seed_cloud_audio_record(&mut runtime, &dir.0, &id, with_spine);
            runtime.processing.enqueue_auto_transcribe([id.clone()]);

            {
                let _fault = arm_fs_fault(
                    FsFaultPoint::AtomicRename,
                    skip_atomic_renames,
                    "transient store rename fault",
                );
                let err = runtime.try_start_transcription(&id).unwrap_err();
                assert!(
                    matches!(err, StartError::Storage(StoreError::Io(_))),
                    "{label}: expected StartError::Storage(StoreError::Io), got {}",
                    err.message()
                );
                assert!(err.retryable(), "{label}: expected retryable StartError");
            }

            {
                let _fault = arm_fs_fault(
                    FsFaultPoint::AtomicRename,
                    skip_atomic_renames,
                    "transient store rename fault",
                );
                runtime.drive_analysis_queue();
            }
            assert!(
                runtime.processing.is_auto_transcribe_queued(&id),
                "{label}: transient StoreError must keep record in auto_transcribe"
            );
        }
    }

    #[test]
    fn summary_completion_retains_cloud_result_on_transient_record_read_error() {
        let dir = TempDir::new("summary-read-err");
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let target_id = "sum-target";
        let summary_key = runtime
            .commit(|w| {
                w.insert_record(
                    target_id.into(),
                    "Target Summary".into(),
                    RecordOrigin::Note,
                    0,
                    1_800_000_000,
                    1_000,
                )?;
                w.append_transcript(target_id, "Confirm launch timeline", 0, 1_000, "manual")?;
                let key = w.begin_analysis(target_id, AnalysisStage::Summarizing)?;
                for i in 0..64usize {
                    let pad = format!("pad-{i:02}");
                    w.insert_record(
                        pad.clone(),
                        pad.clone(),
                        RecordOrigin::Note,
                        0,
                        1_800_000_001 + i as u64,
                        1_000,
                    )?;
                    w.append_transcript(&pad, "padding", 0, 1_000, "manual")?;
                }
                Ok(key)
            })
            .unwrap();
        for i in 0..64usize {
            let _ = runtime.store.record(&format!("pad-{i:02}"));
        }

        let summary_json = json!({
            "schemaVersion": 2,
            "title": "Target Summary",
            "overview": "Confirm launch timeline",
            "topics": [{"text": "Launch", "summary": "Confirm launch timeline", "sources": ["S1"]}],
            "decisions": [{"text": "Confirm launch timeline", "sources": ["S1"]}],
            "actions": [],
            "questions": [],
            "terms": [],
            "reviewItems": []
        })
        .to_string();
        let op_id = 42u64;
        runtime
            .processing
            .pending
            .insert(op_id, PendingWork::Summary(summary_key));
        runtime.processing.completed.push_back(ProviderEvent {
            operation_id: op_id,
            record_id: target_id.to_owned(),
            result: Ok(ProviderOutput::Chat { text: summary_json }),
        });

        {
            let _fault = arm_fs_fault(
                FsFaultPoint::StoreRecordRead,
                0,
                "transient sqlite read error",
            );
            runtime.poll_timers(5, 1_800_000_100);
        }
        assert!(
            runtime
                .drain_error
                .as_deref()
                .is_some_and(|msg| msg.contains("结果等待保存")),
            "transient read failure must retain cloud summary with drain_error, got drain_error={:?} notice={:?}",
            runtime.drain_error,
            runtime.notice
        );
        assert!(
            !runtime.processing.test_pending_is_empty(),
            "pending summary must not be dropped as UnknownRecord"
        );
        assert!(
            !runtime.processing.test_completed_is_empty(),
            "completed cloud summary output must be preserved for retry"
        );

        runtime.poll_timers(5, 1_800_000_101);
        assert!(runtime.drain_error.is_none());
        assert!(runtime.processing.test_pending_is_empty());
        assert!(runtime.processing.test_completed_is_empty());
        assert!(runtime.store.record_header(target_id).unwrap().has_minutes());
    }

    #[test]
    fn file_speech_resume_and_markdown_export_surface_record_read_error() {
        let dir = TempDir::new("read-err-surfaces");
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime.configure_speech("apple_speech", None).unwrap();
        runtime
            .local_asr_readiness(crate::command::Readiness::Ready, "ready".into())
            .unwrap();
        runtime
            .commit(|w| {
                w.insert_record(
                    "allday-1".into(),
                    "All Day One".into(),
                    RecordOrigin::Note,
                    0,
                    1_800_000_000,
                    2_000,
                )?;
                w.set_record_mode("allday-1", koe_engine::product::RecordMode::AllDay)?;
                w.append_transcript("allday-1", "already transcribed", 0, 1_500, "manual")?;
                for i in 0..64usize {
                    let pad = format!("pad-{i:02}");
                    w.insert_record(
                        pad.clone(),
                        pad.clone(),
                        RecordOrigin::Note,
                        0,
                        1_800_000_001 + i as u64,
                        1_000,
                    )?;
                }
                Ok(())
            })
            .unwrap();
        let evict_target = |rt: &KoeRuntime| {
            for i in 0..64usize {
                let _ = rt.store.record(&format!("pad-{i:02}"));
            }
        };

        evict_target(&runtime);
        {
            let _fault = arm_fs_fault(FsFaultPoint::StoreRecordRead, 0, "speech read error");
            let err = runtime
                .start_file_speech("allday-1", vec![0u8; 64_000])
                .unwrap_err();
            assert!(
                err.contains("speech read error"),
                "start_file_speech must surface storage error instead of resetting offset to 0, got: {err}"
            );
        }

        evict_target(&runtime);
        let single_out = dir.0.join("single.md");
        {
            let _fault = arm_fs_fault(FsFaultPoint::StoreRecordRead, 0, "single export read error");
            let err = runtime
                .export_workspace_markdown(Some("allday-1"), None, &single_out, true, true)
                .unwrap_err();
            assert!(
                err.contains("single export read error"),
                "single-record export must surface storage error instead of 记录不存在, got: {err}"
            );
        }

        evict_target(&runtime);
        let day_out = dir.0.join("day.md");
        let day_str = runtime.local_date(1_800_000_000).unwrap().to_string();
        {
            let _fault = arm_fs_fault(FsFaultPoint::StoreRecordRead, 0, "day export read error");
            let err = runtime
                .export_workspace_markdown(None, Some(&day_str), &day_out, true, true)
                .unwrap_err();
            assert!(
                err.contains("day export read error"),
                "day export must surface storage error instead of dropping record, got: {err}"
            );
        }

        evict_target(&runtime);
        let batch_dir = dir.0.join("batch");
        std::fs::create_dir_all(&batch_dir).unwrap();
        {
            let _fault = arm_fs_fault(FsFaultPoint::StoreRecordRead, 0, "batch export read error");
            let err = runtime
                .export_records_markdown(&["allday-1".to_owned()], &batch_dir, true, true)
                .unwrap_err();
            assert!(
                err.contains("batch export read error"),
                "batch export must surface storage error instead of 记录不存在, got: {err}"
            );
        }
    }
}
