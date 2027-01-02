mod app_update;
mod audio_policy;
mod consent;
pub mod credentials;
pub(crate) mod daily_rollup;
pub(crate) mod cloud_asr;
mod dual_lane;
mod pool;
mod provider_settings;
mod speech_retry;
mod voice_note;
mod voice_queue;
pub(crate) mod writing;
use pool::LazyProviderPool;
use voice_queue::{minutes_system_prompt, NoteRequest};

pub(crate) use app_update::AppUpdateDto;
pub(crate) use provider_settings::ConfigureProviderParams;

use crate::command::{JobSequence, TrackTranscriptionSpec};
use crate::device::{DeviceHub, DjiRecordingSource};
use crate::{KoeRuntime, RuntimeError};
use dual_lane::{DualTranscriptionPlan, MultiStepOutcome, MultiStepTranscriptionMode};
use koe_client_providers::{
    ProviderConfig, ProviderEvent, ProviderLane, ProviderOutput, ProviderRequest,
    ProviderTask, ThinkingMode, WakeupSignal, MAX_AUDIO_CONCURRENCY,
};
use koe_client_services::product_store::{ProductStore, RecordHeader, StoreError};
use koe_engine::minutes::{
    build_meeting_minutes_system_prompt, parse_meeting_minutes_json, MinutesStyle,
    MinutesValidationError,
};
use koe_engine::product::{
    AllDaySegment, AnalysisStage, AnalysisState, LlmProvider, ProductError, RecordMode,
    RecordOrigin, RequestKey, SearchScope, SpeechEngine,
};
use koe_engine::wav::TRANSCRIPTION_WINDOW_MS;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone)]
enum PendingWork {
    Transcription(RequestKey, Arc<ProviderConfig>),
    Summary(RequestKey, Option<Arc<NoteRequest>>),
    LiveSummary {
        key: RequestKey,
        sources: koe_engine::domain::UtteranceSpine,
    },
    DailyRollup {
        date: String,
        request_key: String,
        model: String,
        grounding: daily_rollup::DailyRollupGrounding,
    },
    Ask(u64),
}

impl PendingWork {
    const fn lane(&self) -> ProviderLane {
        match self {
            Self::Transcription(..) => ProviderLane::Audio,
            Self::Summary(..) | Self::LiveSummary { .. } | Self::DailyRollup { .. } => {
                ProviderLane::Summary
            }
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

fn minutes_retry_prompt(mut system: String) -> String {
    system.push_str(
        "\n上次结果未通过格式校验。请根据原话重新输出完整 JSON。逐段检查 organized，每项必须是对象，不能是字符串。把段落正文放在 text，把该段所依据的原句编号放在 sources 数组。只使用本次输入中存在的编号。"
    );
    system
}

fn retryable_minutes_format(error: &MinutesValidationError) -> bool {
    matches!(error, MinutesValidationError::InvalidJson(_) | MinutesValidationError::UncitedParagraph)
}

fn invalid_minutes(error: MinutesValidationError) -> CompletionError {
    let retryable_json = retryable_minutes_format(&error);
    let category = match error {
        MinutesValidationError::InvalidJson(_) => "JSON 格式或字段无效",
        MinutesValidationError::UncitedParagraph => "整理稿段落缺少来源",
        MinutesValidationError::UnsupportedSchemaVersion(_) => "纪要格式版本不受支持",
        MinutesValidationError::InvalidCitation { .. } => "原句编号无效",
        MinutesValidationError::UngroundedHeardVariant { .. } => "术语听写缺少来源",
        MinutesValidationError::UngroundedWageCalculation { .. } => "工资计算缺少同一句来源",
        MinutesValidationError::BaselessRatioCalculation { .. } => "比例计算缺少同一句来源",
        MinutesValidationError::UncitedPercentageNumber { .. } => "百分比缺少来源",
    };
    let message = format!("模型返回的纪要校验失败（{category}）");
    if retryable_json {
        CompletionError::InvalidMinutesJson(format!("{message}，请重新整理。"))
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
    pub doubao_ready: bool,
    pub credentials_isolated: bool,
    pub credential_state: &'static str,
    pub deepseek_credential_state: &'static str,
    pub doubao_credential_state: &'static str,
    pub text_provider_configured: bool,
    pub cloud_asr_configured: bool,
    pub app_version: String,
    pub app_build: &'a str,
}

pub(crate) struct ProcessingHub {
    #[cfg(test)]
    capture_requests: bool,
    #[cfg(test)]
    captured_task: Option<ProviderTask>,
    provider: LazyProviderPool,
    app_update: app_update::AppUpdateState,
    settings: provider_settings::ProviderSettings,
    credentials: Box<dyn credentials::CredentialStore>,
    pending: BTreeMap<u64, PendingWork>,
    dual_transcriptions: BTreeMap<(String, u64), DualTranscriptionPlan>,
    local_opus_windows: BTreeMap<String, u64>,
    completed: VecDeque<ProviderEvent>,
    auto_transcribe: BTreeSet<String>,
    auto_summarize: BTreeSet<String>,
    one_time_text_summary_allowed: BTreeSet<String>,
    dismissed_text_summary_prompt: BTreeSet<String>,
    pending_retry_record_id: Option<String>,
    prepare_request_seq: u64,
    summary_validation_retried: BTreeSet<(String, u64)>,
    daily_rollups: daily_rollup::DailyRollupStore,
    audio_policy_error: Option<String>,
    #[cfg(any(test, feature = "test-support"))]
    transcription_window_ms_override: Option<u64>,
}

pub(super) struct PollContext<'a> {
    pub(super) store: &'a mut ProductStore,
    pub(super) device: &'a DeviceHub,
    pub(super) job_seq: &'a mut JobSequence,
    pub(super) root: &'a Path,
    pub(super) quitting: bool,
    pub(super) allow_auto_summary: bool,
    pub(super) eff_now: u64,
    pub(super) replay_mode: bool,
    pub(super) error: &'a mut Option<RuntimeError>,
    pub(super) notice: &'a mut Option<String>,
    pub(super) drain_error: &'a mut Option<String>,
}

struct ProviderJobSpec<'a> {
    id: &'a str,
    config: ProviderConfig,
    task: ProviderTask,
    timeout: Duration,
    pending: PendingWork,
}

impl ProcessingHub {
    pub(crate) fn open(
        root: &Path,
        credentials: Box<dyn credentials::CredentialStore>,
        wakeup: WakeupSignal,
    ) -> Result<Self, String> {
        let daily_rollups = daily_rollup::DailyRollupStore::open(root)?;
        Ok(Self::from_parts(daily_rollups, credentials, wakeup))
    }

    pub(crate) fn open_readonly(
        credentials: Box<dyn credentials::CredentialStore>,
        wakeup: WakeupSignal,
    ) -> Self {
        Self::from_parts(daily_rollup::DailyRollupStore::default(), credentials, wakeup)
    }

    fn from_parts(
        daily_rollups: daily_rollup::DailyRollupStore,
        credentials: Box<dyn credentials::CredentialStore>,
        wakeup: WakeupSignal,
    ) -> Self {
        Self {
            #[cfg(test)]
            capture_requests: false,
            #[cfg(test)]
            captured_task: None,
            provider: LazyProviderPool::new(wakeup),
            app_update: Default::default(),
            settings: Default::default(),
            credentials,
            pending: BTreeMap::new(),
            dual_transcriptions: BTreeMap::new(),
            local_opus_windows: BTreeMap::new(),
            completed: VecDeque::new(),
            auto_transcribe: BTreeSet::new(),
            auto_summarize: BTreeSet::new(),
            one_time_text_summary_allowed: BTreeSet::new(),
            dismissed_text_summary_prompt: BTreeSet::new(),
            pending_retry_record_id: None,
            prepare_request_seq: 0,
            summary_validation_retried: BTreeSet::new(),
            daily_rollups,
            audio_policy_error: None,
            #[cfg(any(test, feature = "test-support"))]
            transcription_window_ms_override: None,
        }
    }

    pub(super) fn effective_transcription_window_ms(&self) -> u64 {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(ms) = self.transcription_window_ms_override {
            return ms;
        }
        TRANSCRIPTION_WINDOW_MS
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_transcription_window_ms(&mut self, ms: u64) {
        self.transcription_window_ms_override = Some(ms);
    }

    pub(crate) fn has_ready_work(
        &self,
        store: &ProductStore,
        device: &DeviceHub,
        speech: &crate::speech::SpeechState,
        paused: bool,
        allow_auto_summary: bool,
        cloud_upload_err: bool,
    ) -> bool {
        if self.provider.has_pending_events() || !self.completed.is_empty() {
            return true;
        }
        if paused {
            return false;
        }
        if self
            .auto_summarize
            .iter()
            .any(|id| self.permits_summary(allow_auto_summary, id) && self.auto_summary_ready(store, Some(device), id))
            && self.text_provider_configured_for(store)
            && (!self.has_pending_in_lane(ProviderLane::Summary)
                || self
                    .pending
                    .values()
                    .any(|work| self.is_stale_summary(store, work)))
        {
            return true;
        }
        let cloud_asr_configured = self.cloud_asr_configured_for(store);
        let configured = &store.state().provider.speech_engine;
        let has_ready_local_window = self.local_opus_windows.keys().any(|id| {
            let Some(record) = store.record_header(id) else {
                return true;
            };
            if !record.is_live() {
                return true;
            }
            if record.is_analysis_pending() {
                return false;
            }
            let engine = crate::speech::record_effective_speech_engine(record, configured);
            *engine == SpeechEngine::Cloud
                || speech.speech_ready(engine, cloud_asr_configured, true)
        });
        if has_ready_local_window {
            return true;
        }
        if self.auto_transcribe.is_empty() {
            return false;
        }
        let audio_busy = self.audio_lane_busy();
        let active_asr_key_empty = self.active_asr_key_for(store).is_empty();
        let dji_importing = device.view().dji_case_importing;
        self.auto_transcribe.iter().any(|id| {
            if self.has_pending_transcription(id) || device.awaiting_bean_original(store, id) {
                return false;
            }
            let engine = store.record_header(id).map_or(configured, |record| {
                crate::speech::record_effective_speech_engine(record, configured)
            });
            let blocked_cloud_import = *engine == SpeechEngine::Cloud
                && device.dji_recording_source(id).is_some_and(|source| {
                    source == DjiRecordingSource::LocalImport
                        || (source == DjiRecordingSource::CaseImport
                            && (active_asr_key_empty || cloud_upload_err))
                });
            if blocked_cloud_import || (dji_importing && device.dji_recording_source(id).is_some())
            {
                return false;
            }
            if *engine == SpeechEngine::Cloud {
                !audio_busy && cloud_asr_configured && !cloud_upload_err
            } else {
                speech.speech_ready(engine, cloud_asr_configured, true)
            }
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
            doubao_ready: self.doubao_ready(),
            credentials_isolated: self.credentials_isolated(),
            credential_state: self.credential_state(store),
            deepseek_credential_state: self.deepseek_credential_state(store),
            doubao_credential_state: self.doubao_credential_state(store),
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

    pub(crate) fn cancel_all_transcriptions_for_record(&mut self, id: &str) {
        self.auto_summarize.remove(id);
        self.auto_transcribe.remove(id);
        self.local_opus_windows.remove(id);
        self.dual_transcriptions.retain(|(rid, _), _| rid != id);
        let jobs: Vec<u64> = self
            .pending
            .iter()
            .filter_map(|(op_id, work)| {
                matches!(work, PendingWork::Transcription(key, _) if key.record_id == id)
                    .then_some(*op_id)
            })
            .collect();
        if !jobs.is_empty() {
            for &op_id in &jobs {
                self.provider.cancel(ProviderLane::Audio, op_id);
            }
            self.pending.retain(|op_id, _| !jobs.contains(op_id));
            self.completed
                .retain(|event| !jobs.contains(&event.operation_id));
        }
    }

    pub(crate) fn queue_auto_summarize(&mut self, id: String) {
        if !self.local_opus_windows.contains_key(&id) {
            self.auto_summarize.insert(id);
        }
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
            .any(|work| matches!(work, PendingWork::Transcription(key, _) if key.record_id == id))
    }

    pub(crate) fn has_pending_summary(&self, id: &str) -> bool {
        self.pending.values().any(|work| {
            matches!(
                work,
                PendingWork::Summary(key, _) | PendingWork::LiveSummary { key, .. }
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
                        Some(PendingWork::Transcription(..))
                    )
            })
            || self.auto_transcribe.contains(id)
            || self.local_opus_windows.contains_key(id)
    }

    pub(crate) fn cached_daily_rollup(&self, date: &str) -> Option<&daily_rollup::CachedDailyRollup> {
        self.daily_rollups.get(date)
    }

    pub(crate) fn has_pending_daily_rollup(&self, date: &str) -> bool {
        self.pending
            .values()
            .any(|work| matches!(work, PendingWork::DailyRollup { date: d, .. } if d == date))
    }

    pub(crate) fn has_queued_auto_transcribe(&self) -> bool {
        !self.auto_transcribe.is_empty()
    }

    pub(crate) fn hash_projection_busy(&self, h: &mut impl std::hash::Hasher) -> u64 {
        use std::hash::Hash;
        self.pending.len().hash(h);
        for (op, work) in &self.pending {
            op.hash(h);
            let (kind, id): (u8, Option<&str>) = match work {
                PendingWork::Transcription(k, _) => (0, Some(k.record_id.as_str())),
                PendingWork::Summary(k, _) => (1, Some(k.record_id.as_str())),
                PendingWork::LiveSummary { key, .. } => (2, Some(key.record_id.as_str())),
                PendingWork::Ask(_) => (3, None),
                PendingWork::DailyRollup { date, .. } => (4, Some(date.as_str())),
            };
            kind.hash(h);
            match id {
                Some(s) => {
                    1u8.hash(h);
                    s.len().hash(h);
                    h.write(s.as_bytes());
                }
                None => 0u8.hash(h),
            }
        }
        self.completed.len().hash(h);
        for ev in &self.completed {
            ev.operation_id.hash(h);
            ev.record_id.len().hash(h);
            h.write(ev.record_id.as_bytes());
        }
        self.one_time_text_summary_allowed.hash(h);
        self.dismissed_text_summary_prompt.hash(h);
        self.auto_transcribe.len().hash(h);
        for id in &self.auto_transcribe {
            id.len().hash(h);
            h.write(id.as_bytes());
        }
        self.local_opus_windows.len().hash(h);
        for id in self.local_opus_windows.keys() {
            id.len().hash(h);
            h.write(id.as_bytes());
        }
        self.daily_rollups.revision()
    }

    pub(crate) fn has_pending_or_completed_work_for(&self, id: &str, store: &ProductStore) -> bool {
        let ask_cites_id = |op: Option<u64>| store.state().pending_ask_references(id, op);
        let pending_work_busy = self.pending.values().any(|work| match work {
            PendingWork::Transcription(key, _)
            | PendingWork::Summary(key, _)
            | PendingWork::LiveSummary { key, .. } => key.record_id == id,
            PendingWork::DailyRollup { grounding, .. } => grounding.valid_segments.contains_key(id),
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
        pending_work_busy
            || completed_busy
            || self.local_opus_windows.contains_key(id)
    }

    pub(crate) fn has_queued_auto_work(
        &self,
        store: &ProductStore,
        record_engine: impl Fn(&str) -> SpeechEngine,
        cloud_upload_ok: bool,
        allow_auto_summary: bool,
    ) -> bool {
        (self
            .auto_summarize
            .iter()
            .any(|id| self.permits_summary(allow_auto_summary, id) && self.auto_summary_ready(store, None, id))
            && self.text_provider_configured_for(store))
            || !self.local_opus_windows.is_empty()
            || (!self.auto_transcribe.is_empty()
                && self.auto_transcribe.iter().any(|id| {
                    let engine = record_engine(id);
                    engine != SpeechEngine::Cloud
                        || (self.cloud_asr_configured_for(store) && cloud_upload_ok)
                }))
    }

    pub(crate) fn reset_library_state(&mut self, root: &Path) -> Result<(), String> {
        self.auto_transcribe.clear();
        self.auto_summarize.clear();
        self.pending_retry_record_id = None;
        self.one_time_text_summary_allowed.clear();
        self.dismissed_text_summary_prompt.clear();
        self.local_opus_windows.clear();
        self.dual_transcriptions.clear();
        self.summary_validation_retried.clear();
        self.daily_rollups = daily_rollup::DailyRollupStore::open(root)?;
        Ok(())
    }

    pub(crate) fn detach_records(&mut self, removed_ids: &BTreeSet<String>) {
        for id in removed_ids {
            self.one_time_text_summary_allowed.remove(id);
            self.dismissed_text_summary_prompt.remove(id);
            self.auto_transcribe.remove(id);
            self.auto_summarize.remove(id);
            self.local_opus_windows.remove(id);
        }
        self.summary_validation_retried
            .retain(|(rid, _)| !removed_ids.contains(rid));
    }

    pub(crate) fn pending_mcp_jobs(&self) -> Vec<Value> {
        self.pending
            .iter()
            .map(|(op_id, work)| match work {
                PendingWork::Transcription(key, _) => {
                    json!({"operationId": op_id, "kind": "transcription", "recordId": key.record_id})
                }
                PendingWork::Summary(key, _) | PendingWork::LiveSummary { key, .. } => {
                    json!({"operationId": op_id, "kind": "summary", "recordId": key.record_id})
                }
                PendingWork::DailyRollup { date, .. } => {
                    json!({"operationId": op_id, "kind": "daily_rollup", "date": date})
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
            .filter_map(|(id, work)| matches!(work, PendingWork::Transcription(..)).then_some(*id))
            .collect();
        if !jobs.is_empty() {
            let cancelled = self.provider.cancel_audio();
            self.pending.retain(|id, _| !jobs.contains(id));
            self.completed
                .retain(|event| !jobs.contains(&event.operation_id));
            self.dual_transcriptions.clear();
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

    pub(super) fn set_local_opus_window(&mut self, id: String, next_start_ms: u64) {
        self.local_opus_windows.insert(id, next_start_ms);
    }

    pub(super) fn clear_local_opus_window(&mut self, id: &str) {
        self.local_opus_windows.remove(id);
    }

    pub(super) fn local_opus_window_ids(&self) -> Vec<String> {
        self.local_opus_windows.keys().cloned().collect()
    }

    pub(crate) fn local_opus_window_offset(&self, id: &str) -> Option<u64> {
        self.local_opus_windows.get(id).copied()
    }

    pub(crate) fn has_pending_local_opus_window(&self, id: &str) -> bool {
        self.local_opus_windows.contains_key(id)
    }

    fn next_auto_summarize_id(&self, store: &ProductStore, device: &DeviceHub, allow_auto_summary: bool) -> Option<String> {
        if self.text_provider_configured_for(store) && !self.has_pending_in_lane(ProviderLane::Summary) {
            self.auto_summarize
                .iter()
                .find(|id| {
                    self.permits_summary(allow_auto_summary, id)
                        && self.auto_summary_ready(store, Some(device), id)
                })
                .cloned()
        } else {
            None
        }
    }

    fn retain_and_list_auto_transcribe(
        &mut self,
        is_blocked_cloud_import: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        if self.auto_transcribe.is_empty() {
            return Vec::new();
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
        self.auto_transcribe.iter().cloned().collect()
    }

    fn commit_auto_item_result(
        &mut self,
        id: &str,
        summary: bool,
        result: &Result<(), StartError>,
    ) -> bool {
        let started = self.pending.values().any(|work| match work {
            PendingWork::Transcription(key, _)
            | PendingWork::Summary(key, _)
            | PendingWork::LiveSummary { key, .. } => key.record_id == id,
            PendingWork::DailyRollup { .. } | PendingWork::Ask(_) => false,
        });
        if result.is_ok() || result.as_ref().is_err_and(|e| !e.retryable()) || started {
            if summary {
                self.auto_summarize.remove(id) || started
            } else {
                self.auto_transcribe.remove(id) || started
            }
        } else {
            false
        }
    }

    fn active_audio_count(&self) -> usize {
        self.pending
            .values()
            .filter(|work| work.lane() == ProviderLane::Audio)
            .count()
    }

    fn audio_lane_busy(&self) -> bool {
        self.active_audio_count() >= MAX_AUDIO_CONCURRENCY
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
            PendingWork::Summary(key, note) => {
                store
                    .record_header(&key.record_id)
                    .is_none_or(|r| !r.is_pending_summary_for(key))
                    || note.as_ref().is_some_and(|note| note.outdated(store, key))
            }
            PendingWork::LiveSummary { key, .. } => store
                .record_header(&key.record_id)
                .is_none_or(|r| !r.is_live()),
            PendingWork::Transcription(..)
            | PendingWork::DailyRollup { .. }
            | PendingWork::Ask(_) => false,
        }
    }

    pub(crate) fn reclaim_stale_summaries(&mut self, store: &mut ProductStore) -> Result<(), StoreError> {
        let stale_ids: Vec<u64> = self
            .pending
            .iter()
            .filter_map(|(&id, work)| self.is_stale_summary(store, work).then_some(id))
            .collect();
        if stale_ids.is_empty() {
            return Ok(());
        }
        for &id in &stale_ids {
            if let Some(PendingWork::Summary(key, Some(note))) = self.pending.get(&id) {
                note.release(store, key)?;
            }
            self.provider.cancel(ProviderLane::Summary, id);
            self.pending.remove(&id);
        }
        self.completed
            .retain(|event| !stale_ids.contains(&event.operation_id));
        Ok(())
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

    fn defer_failure(
        &mut self,
        job_seq: &mut JobSequence,
        id: &str,
        pending: PendingWork,
        error: &str,
    ) {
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
        #[cfg(test)]
        if self.capture_requests {
            self.captured_task = Some(spec.task);
            self.pending.insert(operation_id, spec.pending);
            return Ok(());
        }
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

    fn start_summary_job(
        &mut self,
        store: &mut ProductStore,
        job_seq: &mut JobSequence,
        replay_mode: bool,
        id: &str,
        explicit: bool,
    ) -> Result<(), StartError> {
        if replay_mode {
            return Ok(());
        }
        let entry = store.voice_note_entry_id(id).unwrap_or(id);
        if store
            .record_header(entry)
            .is_some_and(|header| writing::has_review(store, header))
        {
            return Err("请先查看或放弃已有新稿".into());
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
        self.reclaim_stale_summaries(store)?;
        if self.has_pending_in_lane(ProviderLane::Summary) {
            return Err(StartError::Other("已有云端任务正在处理，请稍后重试".into()));
        }
        let has_note = store.voice_note_for_record(id).is_some();
        if Self::is_voice_note_source(store, &record)
            && (has_note || store.record_header(id).is_some_and(|h| h.duration_ms() > 600_000))
        {
            if !explicit && !record.has_completed_transcription() {
                return Ok(());
            }
            if !has_note {
                let note = koe_client_services::product_store::VoiceNoteMembers::single(&record);
                store.transact_voice_note(&[id], note, |_| Ok(()))?;
            }
            return self.start_voice_note(store, job_seq, id, explicit);
        }
        let mut system = minutes_system_prompt(store, record.mode);
        if self.summary_validation_retried.contains(&(id.to_owned(), record.content_revision)) {
            system = minutes_retry_prompt(system);
        }
        let sources = record
            .aggregate
            .spine
            .format_numbered_transcript_with_marks(&record.aggregate.bookmarks);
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
                pending: PendingWork::Summary(key.clone(), None),
            },
        );
        if let Err(error) = &result {
            self.defer_failure(job_seq, id, PendingWork::Summary(key, None), error);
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
        self.reclaim_stale_summaries(store)?;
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
        let source_text =
            sources.format_numbered_transcript_with_marks(&record.aggregate.bookmarks);
        let system = minutes_system_prompt(store, record.mode);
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

    fn start_daily_rollup_job(
        &mut self,
        store: &mut ProductStore,
        job_seq: &mut JobSequence,
        replay_mode: bool,
        date: &str,
        model: String,
        input: daily_rollup::DailyRollupInput,
    ) -> Result<(), String> {
        if replay_mode {
            return Ok(());
        }
        self.ensure_configured(store)?;
        self.reclaim_stale_summaries(store).map_err(|e| e.to_string())?;
        if self.has_pending_in_lane(ProviderLane::Summary) {
            return Err("已有云端任务正在处理，请稍后重试".into());
        }
        let job_id = format!("daily-rollup:{date}");
        let pending = PendingWork::DailyRollup {
            date: date.to_owned(),
            request_key: input.request_key,
            model,
            grounding: input.grounding,
        };
        let config = self.chat_config(store);
        let result = self.submit(
            job_seq,
            replay_mode,
            ProviderJobSpec {
                id: &job_id,
                config,
                task: ProviderTask::Chat {
                    system: input.system_prompt,
                    user: input.user_prompt,
                },
                timeout: Duration::from_secs(180),
                pending: pending.clone(),
            },
        );
        if let Err(error) = &result {
            self.defer_failure(job_seq, &job_id, pending, error);
        }
        result
    }

    pub(super) fn poll(&mut self, mut ctx: PollContext<'_>) -> bool {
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
                Err(error) => self.apply_work_error(&mut ctx, &work, error),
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
                    if let PendingWork::Summary(ref key, Some(ref note)) = work {
                        if let Err(error) = note.release(ctx.store, key) {
                            let message = error.to_string();
                            *ctx.drain_error = Some(message.clone());
                            *ctx.error = Some(RuntimeError::External(message));
                            break;
                        }
                    }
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
                    if let PendingWork::Transcription(ref key, _) = work {
                        self.dual_transcriptions
                            .remove(&(key.record_id.clone(), key.attempt));
                    }
                    *ctx.error = None;
                    *ctx.notice = Some("记录已更新，过期的处理结果已忽略".into());
                }
                Err(error) => {
                    if let PendingWork::Transcription(ref key, _) = work {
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
                        PendingWork::Transcription(key, _) | PendingWork::Summary(key, _) => ctx
                            .store
                            .transact_record(&key.record_id, |w| w.fail_analysis(key, &error)),
                        PendingWork::LiveSummary { key, .. } => ctx
                            .store
                            .transact_record(&key.record_id, |w| w.fail_live_summary(key, &error)),
                        PendingWork::DailyRollup { .. } => Ok(()),
                        PendingWork::Ask(operation) => ctx
                            .store
                            .transact_meta_and_items(|w| w.fail_ask(*operation, &error)),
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
                                if let PendingWork::Summary(ref key, None) = work {
                                    if !ctx.quitting
                                        && self.text_provider_configured_for(ctx.store)
                                        && self
                                            .summary_validation_retried
                                            .insert((key.record_id.clone(), key.input_revision))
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
                    if let PendingWork::Summary(ref key, None) = work {
                        self.summary_validation_retried
                            .remove(&(key.record_id.clone(), key.input_revision));
                    }
                    *ctx.error = None;
                }
            }
            self.completed.pop_front();
            self.pending.remove(&event.operation_id);
            if let PendingWork::Summary(key, _) = &work {
                if !self.has_pending_summary(&key.record_id)
                    && !self.auto_summarize.contains(&key.record_id)
                {
                    self.one_time_text_summary_allowed.remove(&key.record_id);
                }
            }
            changed = true;
            if succeeded {
                if let PendingWork::Transcription(key, _) = work {
                    if !self
                        .dual_transcriptions
                        .contains_key(&(key.record_id.clone(), key.attempt))
                        && ctx
                            .store
                            .record_header(&key.record_id)
                            .is_some_and(|h| h.segment_count() > 0)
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

    fn apply_work_error(
        &mut self,
        ctx: &mut PollContext<'_>,
        work: &PendingWork,
        error: &str,
    ) -> Result<(), CompletionError> {
        if let PendingWork::Summary(key, Some(note)) = work {
            return self.accept_voice_note(ctx, key, note, Err(error));
        }
        if let PendingWork::Transcription(key, frozen) = work {
            let dual_key = (key.record_id.clone(), key.attempt);
            if let Some(fallback) = self
                .dual_transcriptions
                .get(&dual_key)
                .filter(|_| frozen.asr_source() != "deepseek")
                .and_then(DualTranscriptionPlan::completed_fallback)
            {
                Self::persist_cloud_transcript(
                    ctx,
                    key,
                    frozen.asr_source(),
                    &fallback,
                    Some(format!(
                        "后续音频转写失败（{error}），已保留已完成音轨的转写结果"
                    )),
                )?;
                self.dual_transcriptions.remove(&dual_key);
                return Ok(());
            }
        }
        Err(CompletionError::Invalid(error.to_owned()))
    }

    fn apply_output(
        &mut self,
        ctx: &mut PollContext<'_>,
        work: &PendingWork,
        id: &str,
        output: ProviderOutput,
    ) -> Result<(), CompletionError> {
        match (work, output) {
            (PendingWork::Transcription(key, frozen), ProviderOutput::Transcript { segments })
                if id == key.record_id =>
            {
                let dual_key = (key.record_id.clone(), key.attempt);
                if let Some(mut plan) = self.dual_transcriptions.get(&dual_key).cloned() {
                    match plan
                        .advance(
                            ctx.device,
                            ctx.root,
                            segments,
                            frozen.asr_source() != "deepseek",
                        )
                        .map_err(CompletionError::Invalid)?
                    {
                        MultiStepOutcome::NextPcm(pcm16) => {
                            let timeout =
                                Duration::from_secs((pcm16.len() as u64 / 32_000 + 120).min(1800));
                            let config =
                                cloud_asr::attach(ctx.root, id, (**frozen).clone(), Some(&plan));
                            if let Err(error) = self.submit(
                                ctx.job_seq,
                                ctx.replay_mode,
                                ProviderJobSpec {
                                    id,
                                    config,
                                    task: ProviderTask::TranscribePcm16 { pcm16 },
                                    timeout,
                                    pending: PendingWork::Transcription(
                                        key.clone(),
                                        frozen.clone(),
                                    ),
                                },
                            ) {
                                if let Some(fallback) = plan
                                    .completed_fallback()
                                    .filter(|_| frozen.asr_source() != "deepseek")
                                {
                                    Self::persist_cloud_transcript(
                                        ctx,
                                        key,
                                        frozen.asr_source(),
                                        &fallback,
                                        Some(format!(
                                            "后续音频提交转写失败（{error}），已保留已完成音轨的转写结果"
                                        )),
                                    )?;
                                    self.dual_transcriptions.remove(&dual_key);
                                    return Ok(());
                                }
                                self.dual_transcriptions.remove(&dual_key);
                                return Err(CompletionError::Invalid(error));
                            }
                            self.dual_transcriptions.insert(dual_key, plan);
                            return Ok(());
                        }
                        MultiStepOutcome::Complete { segments, notice } => {
                            Self::persist_cloud_transcript(
                                ctx,
                                key,
                                frozen.asr_source(),
                                &segments,
                                notice,
                            )?;
                            self.dual_transcriptions.remove(&dual_key);
                            return Ok(());
                        }
                    }
                }
                Self::persist_cloud_transcript(ctx, key, frozen.asr_source(), &segments, None)?;
            }
            (PendingWork::Summary(key, Some(note)), ProviderOutput::Chat { text })
                if id == key.record_id =>
            {
                self.accept_voice_note(ctx, key, note, Ok(&text))?;
            }
            (PendingWork::Summary(key, None), ProviderOutput::Chat { text }) if id == key.record_id => {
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
                if record.published_minutes().is_some() || record.writing.edited.is_some() {
                    ctx.store
                        .transact_record(id, |w| w.stage_summary_review(key, None, minutes))?;
                    *ctx.notice = Some("新稿已生成，请对照原稿复核".into());
                } else {
                    ctx.store
                        .transact_record(id, |w| w.complete_summary(key, minutes))?;
                    *ctx.notice = Some("整理完成，待办与记忆等待你的确认".into());
                }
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
            (
                PendingWork::DailyRollup {
                    date,
                    request_key,
                    model,
                    grounding,
                },
                ProviderOutput::Chat { text },
            ) if id == format!("daily-rollup:{date}")
                || daily_rollup::canonical_date(date)
                    .is_ok_and(|canon| id == format!("daily-rollup:{canon}")) =>
            {
                let canon_date = daily_rollup::canonical_date(date)
                    .unwrap_or_else(|_| date.trim().to_owned());
                let verified = daily_rollup::parse_and_verify_daily_rollup(
                    &text,
                    &canon_date,
                    request_key,
                    model,
                    ctx.eff_now,
                    grounding,
                )
                .map_err(CompletionError::Invalid)?;
                self.daily_rollups
                    .save(ctx.root, verified)
                    .map_err(CompletionError::Invalid)?;
                *ctx.notice = Some("当日 AI 回顾已更新".into());
            }
            (PendingWork::Ask(operation), ProviderOutput::Chat { text }) if id == "ask" => {
                ctx.store.complete_ask(*operation, &text)?
            }
            _ => return Err(CompletionError::Invalid("处理结果与原始请求不匹配".into())),
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn test_pending_is_empty(&self) -> bool { self.pending.is_empty() }
    #[cfg(test)]
    pub(crate) fn test_completed_is_empty(&self) -> bool { self.completed.is_empty() }
    #[cfg(test)]
    pub(crate) fn test_queue_pending_ask(&mut self, job_seq: &mut JobSequence, operation: u64) -> u64 {
        let job = job_seq.alloc();
        self.pending.insert(job, PendingWork::Ask(operation));
        job
    }
    #[cfg(test)]
    pub(crate) fn test_queue_pending_transcription(&mut self, operation: u64, key: RequestKey) {
        self.pending.insert(
            operation,
            PendingWork::Transcription(
                key,
                Arc::new(ProviderConfig::new(
                    String::new(),
                    String::new(),
                    String::new(),
                )),
            ),
        );
    }
    #[cfg(test)]
    pub(super) fn test_setup_fixed_track_plan(
        &mut self,
        store: &ProductStore,
        key: RequestKey,
        operation: u64,
        tracks: Vec<TrackTranscriptionSpec>,
        diarize_dual_speakers: bool,
        first_pcm16: &[u8],
    ) {
        let window_duration_ms = self.effective_transcription_window_ms();
        self.dual_transcriptions.insert(
            (key.record_id.clone(), key.attempt),
            DualTranscriptionPlan::new(
                MultiStepTranscriptionMode::FixedTracks {
                    tracks,
                    diarize_dual_speakers,
                    window_duration_ms,
                    current_offset_ms: 0,
                    has_more: false,
                },
                first_pcm16,
            ),
        );
        let config = self.batch_asr_config(store);
        self.pending
            .insert(operation, PendingWork::Transcription(key, Arc::new(config)));
    }
    #[cfg(test)]
    pub(super) fn test_queue_pending_daily_rollup(
        &mut self,
        operation: u64,
        date: String,
        request_key: String,
        model: String,
        grounding: daily_rollup::DailyRollupGrounding,
    ) {
        self.pending.insert(
            operation,
            PendingWork::DailyRollup {
                date,
                request_key,
                model,
                grounding,
            },
        );
    }
    #[cfg(test)]
    pub(crate) fn test_push_completed(&mut self, event: ProviderEvent) { self.completed.push_back(event); }

    #[cfg(test)]
    pub(crate) fn test_fail_front_completed(&mut self, msg: &str) {
        if let Some(front) = self.completed.front_mut() {
            front.result = Err(msg.to_owned());
        }
    }

    #[cfg(test)]
    pub(crate) fn test_pending_transcription_key(&self, operation: u64) -> Option<RequestKey> {
        match self.pending.get(&operation) {
            Some(PendingWork::Transcription(key, _)) => Some(key.clone()),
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

    pub(crate) fn voice_note_members_ready(
        &self,
        store: &ProductStore,
        device: &DeviceHub,
        id: &str,
    ) -> bool {
        self.voice_note_members_ready_inner(store, device, id)
    }
}

impl KoeRuntime {
    pub(crate) fn reclaim_stale_summaries(&mut self) -> Result<(), String> {
        self.processing.reclaim_stale_summaries(&mut self.store).map_err(|e| e.to_string())
    }

    fn transcription_tracks(
        &self,
        record: &RecordHeader,
    ) -> Option<Vec<TrackTranscriptionSpec>> {
        dual_lane::record_transcription_tracks(&self.device, record)
    }

    pub(crate) fn start_transcription(&mut self, id: &str) -> Result<(), String> {
        if self
            .store
            .voice_note_for_record(id)
            .is_some_and(|note| note.members.len() > 1)
        {
            let mut pending = self.pending_members(id).into_iter();
            if let Some(first) = pending.next() {
                self.start_member_transcription(&first)?;
                self.enqueue_speech_members(pending.collect());
                return Ok(());
            }
        }
        self.start_member_transcription(id)
    }

    fn start_member_transcription(&mut self, id: &str) -> Result<(), String> {
        if self.device.awaiting_bean_original(&self.store, id) {
            return Err("正在核对录音豆原音，请稍后再转写".into());
        }
        self.try_start_transcription(id, true)
            .map_err(|e| e.message())
    }

    fn start_local_transcription(&mut self, id: &str) -> Result<(), StartError> {
        let record = self.store.record_header(id).ok_or("记录不存在")?;
        record.ensure_live().map_err(|e| e.to_string())?;
        if record.is_analysis_pending() {
            return Err("这条记录仍在处理中".into());
        }
        if record.segment_count() > 0
            && !record.is_transcription_interrupted_or_failed()
            && record.next_track_window_ms().is_none()
        {
            return Err("本机转写保留已有原文，请导入新副本后重新转写".into());
        }
        if let Some(specs) = self.transcription_tracks(record) {
            let start = self.local_track_resume_ms(record, &specs)?;
            if !self.start_local_track_window(id, specs, start)? {
                return Err("没有可转写的音频轨".into());
            }
            self.processing.dequeue_auto_transcribe(id);
            return Ok(());
        }
        let record_duration_ms = record.duration_ms();
        let has_prior_segments = record.segment_count() > 0;
        if self
            .device
            .needs_windowed_transcription(&self.root, id, record_duration_ms)
        {
            let resume_ms = if has_prior_segments {
                self.store
                    .try_record(id)?
                    .map_or(0, |r| r.aggregate.spine.max_end_ms())
            } else {
                0
            };
            let window_ms = self.processing.effective_transcription_window_ms();
            let win_start = (resume_ms / window_ms) * window_ms;
            if !self.start_next_local_opus_window(id, win_start, resume_ms)? {
                return Err("没有可转写的音频轨".into());
            }
            self.processing.dequeue_auto_transcribe(id);
            return Ok(());
        }
        let pcm = self.device.decode_transcription_pcm(&self.root, id)?;
        self.start_squeezed_single_file_speech(id, pcm)?;
        self.processing.dequeue_auto_transcribe(id);
        Ok(())
    }

    fn try_start_transcription(&mut self, id: &str, explicit: bool) -> Result<(), StartError> {
        let replacement = self
            .store
            .record_header(id)
            .filter(|_| explicit)
            .and_then(|record| self.retry_engine_override(record))
            .cloned();
        if replacement.is_none() && self.record_speech_engine(id) != SpeechEngine::Cloud {
            return self.start_local_transcription(id);
        }
        let local = replacement.filter(|engine| *engine != SpeechEngine::Cloud);
        if let Some(engine) = &local {
            if !self.can_admit_local_file_speech(engine) {
                return Err("所选本机语音识别尚未就绪，请稍后重试".into());
            }
        } else {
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
        }
        let record = self.store.record_header(id).ok_or("记录不存在")?;
        record.ensure_live().map_err(|e| e.to_string())?;
        if record.is_analysis_pending() {
            return Err("这条记录仍在处理中".into());
        }
        let source_tracks = self.transcription_tracks(record);
        let source_lanes = dual_lane::snapshot_capture_lanes(record);
        let retry =
            if record.segment_count() == 0 {
                None
            } else {
                let all_day = record.all_day_run_id().zip(record.all_day_ordinal()).map(
                    |(run_id, ordinal)| AllDaySegment {
                        run_id: run_id.to_owned(),
                        ordinal,
                    },
                );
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
            let root = self.root.clone();
            let cloned_lanes = dual_lane::clone_lanes_for_retry(
                &root,
                id,
                &new_id,
                source_lanes,
                |asset| self.ensure_opus_preview(asset),
            )?;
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
                    if !cloned_lanes.is_empty() {
                        w.set_capture_lanes(&new_id, cloned_lanes)?;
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
        if let Some(engine) = local {
            // A fresh copy already follows this host's settings. A file without
            // text can stay in place and must stop referring to its old engine.
            if self.record_speech_engine(id) != engine {
                self.processing
                    .commit_provider_record(&mut self.store, id, |w| {
                        w.bind_speech_engine(id, engine)
                    })?;
            }
            return self.start_local_transcription(id);
        }
        let multi_tracks = self
            .store
            .record_header(id)
            .and_then(|record| self.transcription_tracks(record))
            .or_else(|| {
                source_tracks.map(|mut tracks| {
                    if tracks.len() == 1 {
                        tracks[0].asset_id = id.to_owned();
                    }
                    tracks
                })
            });
        let window_duration_ms =
            if self.store.state().provider.asr_model == koe_engine::product::QWEN_FLASH_ASR_MODEL {
                300_000
            } else {
                self.processing.effective_transcription_window_ms()
            };
        let asset = multi_tracks
            .as_ref()
            .and_then(|tracks| tracks.first())
            .map_or(id, |t| t.asset_id.as_str());
        let (pcm16, has_more) =
            self.device
                .decode_transcription_window(&self.root, asset, 0, window_duration_ms)?;
        let multi_step = if let Some(tracks) = multi_tracks {
            Some(MultiStepTranscriptionMode::FixedTracks {
                diarize_dual_speakers: tracks.len() == 2,
                tracks,
                window_duration_ms,
                current_offset_ms: 0,
                has_more,
            })
        } else {
            has_more.then(|| MultiStepTranscriptionMode::Windows {
                asset_id: id.to_owned(),
                window_duration_ms,
                current_offset_ms: 0,
                has_more,
            })
        };
        self.processing.submit_cloud_transcription(
            &self.root,
            &mut self.store,
            &mut self.job_seq,
            self.env.is_replay_mode(),
            id,
            (pcm16, multi_step),
        )
    }

    pub(crate) fn voice_note_members_ready(&self, id: &str) -> bool {
        self.processing
            .voice_note_members_ready(&self.store, &self.device, id)
    }

    pub(crate) fn start_summary(&mut self, id: &str) -> Result<(), String> {
        let entry = self.entry_id(id).to_owned();
        if !self.allows_text_summary_for_record(&entry) {
            self.processing.dismissed_text_summary_prompt.remove(&entry);
            if self.effective_text_summary_consent()
                == koe_engine::product::TextSummaryConsent::LocalOnly
            {
                return Err("已选择仅转写文字，请在设置中允许整理或为本条授权".into());
            }
            return Ok(());
        }
        let target = if self.is_ios() { entry.as_str() } else { id };
        self.try_start_summary(target, true)
            .map_err(|e| e.message())
    }

    fn try_start_summary(&mut self, id: &str, explicit: bool) -> Result<(), StartError> {
        if !self.allows_text_summary_for_record(id) {
            return Err("请先允许发送文字整理".into());
        }
        if self.speech.record_status(id).is_active_capture {
            return self.try_start_live_summary_inner(id);
        }
        self.processing.start_summary_job(
            &mut self.store,
            &mut self.job_seq,
            self.env.is_replay_mode(),
            id,
            explicit,
        )
    }

    pub(crate) fn try_start_live_summary(&mut self, id: &str) -> Result<(), String> {
        self.try_start_live_summary_inner(id)
            .map_err(|e| e.message())
    }

    fn try_start_live_summary_inner(&mut self, id: &str) -> Result<(), StartError> {
        if !self.allows_text_summary_for_record(id) {
            return Err("请先允许发送文字整理".into());
        }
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

    pub(crate) fn start_daily_rollup(&mut self, date: &str, _now: u64) -> Result<(), String> {
        let date = daily_rollup::canonical_date(date)?;
        let day_hydrated =
            daily_rollup::collect_day_records(&self.store, &date, |ts| self.local_date(ts))?;
        let day_records: Vec<&koe_engine::product::ProductRecord> =
            day_hydrated.iter().map(std::sync::Arc::as_ref).collect();
        let model = self.store.state().provider.model.clone();
        let Some(input) = daily_rollup::build_daily_rollup_input(&date, &day_records, &model) else {
            return Err("当日暂无已完成转写的切片，无法生成 AI 回顾".into());
        };
        if let Some(cached) = self.processing.cached_daily_rollup(&date) {
            if cached.request_key == input.request_key {
                self.notice = Some("当日 AI 回顾已是最新，无需重复生成".into());
                return Ok(());
            }
        }
        if self.processing.has_pending_daily_rollup(&date) {
            self.notice = Some("当日 AI 回顾正在生成中…".into());
            return Ok(());
        }
        self.processing.start_daily_rollup_job(
            &mut self.store,
            &mut self.job_seq,
            self.env.is_replay_mode(),
            &date,
            model,
            input,
        )?;
        self.notice = Some("正在生成当日 AI 回顾…".into());
        Ok(())
    }

    pub(crate) fn poll_provider(&mut self) -> bool {
        let eff_now = self.last_now_sec;
        let quitting = self.is_quitting();
        let replay_mode = self.env.is_replay_mode();
        self.processing.poll(PollContext {
            allow_auto_summary: self.allows_auto_text_summary(),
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

    pub(crate) fn drive_analysis_queue(&mut self) -> bool {
        if self.is_quitting() || self.env.is_replay_mode() {
            return false;
        }
        let mut progressed = self.drive_local_opus_windows();
        let _ = self.reclaim_stale_summaries();
        if let Some(id) = self.processing.next_auto_summarize_id(
            &self.store,
            &self.device,
            self.allows_auto_text_summary(),
        ) {
            progressed |= self.drive_next_auto_item(&id, true);
        }
        let active_asr_key_empty = self.active_asr_key().is_empty();
        let cloud_upload_err = self.ensure_meeting_audio_upload().is_err();
        let mut candidates = {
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
            // Imported IDs are content hashes. Prefer the latest audio, leaving in-flight jobs alone.
            candidates.sort_by_cached_key(|id| {
                self.store
                    .record_header(id)
                    .filter(|r| r.origin() == RecordOrigin::ImportedAudio)
                    .map(|r| std::cmp::Reverse(r.created_at_epoch_sec()))
            });
            let dji_importing = self.device.view().dji_case_importing;
            let mut started_local = false;
            for id in candidates {
                if dji_importing && self.device.dji_recording_source(&id).is_some() {
                    // The other TX may still be joining this record.
                    continue;
                }
                if self.processing.has_pending_transcription(&id)
                    || self.device.awaiting_bean_original(&self.store, &id)
                {
                    continue;
                }
                if self.speech_blocker(Some(&id)).is_some() {
                    continue;
                }
                let engine = self.record_speech_engine(&id);
                if engine == SpeechEngine::Cloud {
                    if self.processing.audio_lane_busy() {
                        continue;
                    }
                    progressed |= self.drive_next_auto_item(&id, false);
                } else if !started_local && self.can_admit_local_file_speech(&engine) {
                    progressed |= self.drive_next_auto_item(&id, false);
                    started_local = true;
                }
            }
        }
        progressed
    }

    fn drive_next_auto_item(&mut self, id: &str, summary: bool) -> bool {
        let needed = self.store.record_header(id).is_some_and(|record| {
            record.is_live()
                && if summary {
                    record.segment_count() > 0
                        && (!record.is_analysis_ready_for_current() || record.is_minutes_stale())
                } else if record.is_transcription_interrupted_or_failed()
                    && self.record_speech_engine(id) == SpeechEngine::Cloud
                    && (record.segment_count() == 0
                        || self.store.state().provider.asr_provider
                            == koe_engine::product::CloudAsrProvider::DeepSeek)
                {
                    // Never re-submit an uncertain batch or a checkpoint on its own.
                    // A legacy streaming retry already queued with partial text instead
                    // creates a copy. Pre-submit storage errors must keep it queued.
                    false
                } else {
                    record.segment_count() == 0
                        || record.is_transcription_interrupted()
                        || (record.is_analysis_idle() && record.next_track_window_ms().is_some())
                }
        });
        let result = if !needed {
            Ok(())
        } else if summary {
            self.try_start_summary(id, false)
        } else {
            self.try_start_transcription(id, false)
        };
        let progressed = self
            .processing
            .commit_auto_item_result(id, summary, &result);
        if summary && progressed {
            self.processing.clear_auto_note(&self.store, id);
        }
        if let Err(error) = result {
            self.set_error(error.message());
        }
        progressed
    }

    pub(crate) fn drive_live_minutes(&mut self, elapsed_ms: u64) {
        let processing = self.processing.view(&self.store);
        let can_dispatch =
            !self.is_quitting() && self.allows_auto_text_summary() && processing.text_provider_configured && !processing.summary_busy;
        let Some(id) =
            self.capture
                .advance_live_minutes(&self.store, &self.speech, elapsed_ms, can_dispatch)
        else {
            return;
        };
        if let Err(error) = self.try_start_live_summary(&id) {
            self.set_error(error);
        }
    }
}

pub(super) fn is_free_local_speech_engine(engine: &SpeechEngine) -> bool {
    matches!(
        engine,
        SpeechEngine::AppleSpeech | SpeechEngine::Downloaded(_)
    )
}

#[cfg(test)]
mod tests;
