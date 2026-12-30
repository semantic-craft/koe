use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use koe_engine::audio::silence_squeeze::SilenceSqueezePlan;
use koe_engine::product::{
    DEFAULT_ASR_MODEL, DEFAULT_DASHSCOPE_WS_URL, DEFAULT_DEEPSEEK_CHAT_URL, DEFAULT_TEXT_MODEL,
    EndpointValidationError, validate_provider_endpoint,
};
use serde_json::{Map, Value};
use tokio::sync::{mpsc, oneshot, watch};

mod asr;
mod chat;
mod doubao;
mod http_asr;
mod live;
#[cfg(test)]
mod test_support;
mod update;

use crate::http_client::is_loopback_host;
pub use crate::http_client::validate_remote_http_url;
use crate::wakeup::WakeupSignal;
pub use live::{LiveEvent, LiveTranscription};
pub use update::{
    parse_release_payload, validate_update_endpoint, ReleaseAsset, RemoteRelease,
    UpdateCheckOutcome,
};

const LANE_COUNT: usize = 4;

/// Maximum concurrent batch cloud audio transcription tasks accepted by [`ProviderLane::Audio`].
pub const MAX_AUDIO_CONCURRENCY: usize = 3;

/// Maximum queued control commands accepted by [`ProviderPool`] before applying backpressure.
pub const PROVIDER_CONTROL_CHANNEL_CAPACITY: usize = 32;
/// Maximum buffered completion events retained by [`ProviderPool`] awaiting [`ProviderPool::poll`].
pub const PROVIDER_EVENT_CHANNEL_CAPACITY: usize = 32;

const fn lane_capacity(lane: ProviderLane) -> usize {
    match lane {
        ProviderLane::Audio => MAX_AUDIO_CONCURRENCY,
        ProviderLane::Summary | ProviderLane::Ask | ProviderLane::Update => 1,
    }
}

const MAX_PCM_BYTES: usize = 256 * 1024 * 1024;
const MAX_WS_PCM_BYTES: usize = 64 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Documented Beijing public DashScope ASR endpoint; a workspace-specific WSS URL may override it.
pub const DASHSCOPE_ASR_ENDPOINT: &str = DEFAULT_DASHSCOPE_WS_URL;
/// Default DeepSeek official OpenAI-compatible chat endpoint.
pub const DEEPSEEK_CHAT_ENDPOINT: &str = DEFAULT_DEEPSEEK_CHAT_URL;
/// Default real-time ASR model (Qwen primary).
pub const DASHSCOPE_ASR_MODEL: &str = DEFAULT_ASR_MODEL;
/// Default general-purpose chat model (DeepSeek 4.1 Flash).
pub const DEEPSEEK_CHAT_MODEL: &str = DEFAULT_TEXT_MODEL;

/// Provider-specific thinking control sent in chat completion payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingMode {
    /// DeepSeek official `thinking: { "type": "enabled" | "disabled" }`.
    DeepSeek(bool),
}

/// Wire protocol used for batch cloud audio transcription.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AsrTransportMode {
    /// DashScope duplex WebSocket protocol (`run-task` / binary PCM / `finish-task`).
    #[default]
    DashScopeWebSocket,
    /// DashScope synchronous HTTP multimodal-generation (`qwen-audio-3.1-asr-flash`, <= 5 min).
    DashScopeFlashHttp,
    /// DashScope asynchronous file transcription (`qwen-audio-3.1-asr-flash-filetrans`).
    DashScopeFiletransHttp,
    /// DeepSeek official multipart WAV upload (`POST /v1/tools/asr`, auto silence-split <= 110s).
    DeepSeekHttp,
    /// Volcengine synchronous recording recognition.
    DoubaoFlashHttp,
    /// Seed-ASR 2.0 WebSocket post-recording recognition.
    DoubaoSeedWebSocket,
}

/// Identity of one DeepSeek request, before track and window offsets are added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsrChunk {
    /// Digest of the original PCM window and the credential-free ASR recipe.
    pub source_sha256: String,
    /// Zero-based position in the silence-split window.
    pub index: usize,
    /// Start on the original (unsqueezed) window timeline.
    pub start_ms: u64,
    /// Exclusive end on the original (unsqueezed) window timeline.
    pub end_ms: u64,
}

/// Optional durable store scoped to a single track and window by the caller.
/// Both methods run on blocking workers. Failures must be safe to show to the user.
pub trait AsrCheckpoint: Send + Sync {
    /// Returns a verified result, including empty text for a confirmed silent chunk.
    fn load(&self, chunk: &AsrChunk) -> Result<Option<String>, String>;

    /// Commit this result before the next potentially billable upload.
    fn save(&self, chunk: &AsrChunk, text: &str) -> Result<(), String>;
}

/// Per-request connection settings. Credentials are never read from disk or the environment.
#[derive(Clone)]
pub struct ProviderConfig {
    pub(super) endpoint: String,
    pub(super) model: String,
    pub(super) api_key: String,
    pub(super) thinking: Option<ThinkingMode>,
    pub(super) asr_mode: AsrTransportMode,
    pub(super) vocabulary: Vec<String>,
    asr_checkpoint: Option<Arc<dyn AsrCheckpoint>>,
}

impl ProviderConfig {
    /// Uses a complete WebSocket or chat-completions endpoint and an explicit credential.
    #[must_use]
    pub fn new(endpoint: String, model: String, api_key: String) -> Self {
        Self {
            endpoint,
            model,
            api_key,
            thinking: None,
            asr_mode: AsrTransportMode::DashScopeWebSocket,
            vocabulary: Vec::new(),
            asr_checkpoint: None,
        }
    }

    /// Stable transcript attribution for the transport actually submitted.
    pub const fn asr_source(&self) -> &'static str {
        match self.asr_mode {
            AsrTransportMode::DoubaoFlashHttp | AsrTransportMode::DoubaoSeedWebSocket => "doubao",
            AsrTransportMode::DeepSeekHttp => "deepseek",
            _ => "dashscope",
        }
    }

    /// Configures provider-specific thinking mode for chat requests.
    #[must_use]
    pub const fn with_thinking(mut self, thinking: Option<ThinkingMode>) -> Self {
        self.thinking = thinking;
        self
    }

    /// Configures the wire protocol used for batch ASR transcription.
    #[must_use]
    pub const fn with_asr_mode(mut self, asr_mode: AsrTransportMode) -> Self {
        self.asr_mode = asr_mode;
        self
    }

    /// Attach a per-window recovery store for DeepSeek batch transcription only.
    #[must_use]
    pub fn with_asr_checkpoint(mut self, checkpoint: Arc<dyn AsrCheckpoint>) -> Self {
        self.asr_checkpoint = Some(checkpoint);
        self
    }

    /// Configures normalized ASR hot-word terms injected into supported cloud ASR requests.
    #[must_use]
    pub fn with_vocabulary(mut self, terms: &[String]) -> Self {
        self.vocabulary = crate::sanitize_asr_vocabulary(terms);
        self
    }

    /// Empty credential-free configuration for unauthenticated tasks such as [`ProviderTask::CheckUpdate`].
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            endpoint: String::new(),
            model: String::new(),
            api_key: String::new(),
            thinking: None,
            asr_mode: AsrTransportMode::DashScopeWebSocket,
            vocabulary: Vec::new(),
            asr_checkpoint: None,
        }
    }
}

impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("endpoint", &"<configured>")
            .field("model", &self.model)
            .field("api_key", &"<redacted>")
            .field("vocabulary_count", &self.vocabulary.len())
            .finish()
    }
}

/// Work performed by the provider thread. No task retries automatically.
pub enum ProviderTask {
    /// Transcribe signed little-endian PCM, 16 kHz, mono, without a WAV header.
    TranscribePcm16 {
        /// Owned PCM bytes, bounded to 64 MiB at submission.
        pcm16: Vec<u8>,
    },
    /// Request a complete non-streaming OpenAI-compatible chat response.
    Chat {
        /// Instruction message.
        system: String,
        /// User message, including any validated source material.
        user: String,
    },
    /// Query GitHub Releases metadata for the latest stable Koe version.
    CheckUpdate {
        /// Validated HTTPS GitHub API URL (or loopback HTTP URL in tests).
        endpoint: String,
        /// Explicit ASCII `User-Agent` header (`Koe/<version>`).
        user_agent: String,
    },
}

/// A request whose completion retains its original operation and recording identity.
pub struct ProviderRequest {
    /// Caller-owned attempt identifier.
    pub operation_id: u64,
    /// Destination recording; navigation changes cannot redirect a completion.
    pub record_id: String,
    /// Explicit model, endpoint and credential.
    pub config: ProviderConfig,
    /// Task payload.
    pub task: ProviderTask,
    /// Total deadline, including connection, upload and response; at most 30 minutes.
    pub timeout: Duration,
}

/// A finalized sentence with timing from the ASR provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptSegment {
    /// Start offset in milliseconds.
    pub start_ms: u64,
    /// End offset in milliseconds.
    pub end_ms: u64,
    /// Recognized text.
    pub text: String,
    /// Optional diarized speaker label (e.g. `说话人 1`).
    pub speaker: Option<String>,
}

/// Successfully completed provider work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderOutput {
    /// ASR result, released only after the matching task-finished event.
    Transcript {
        /// Final sentences ordered by provider sentence identifier.
        segments: Vec<TranscriptSegment>,
    },
    /// Complete chat response text.
    Chat {
        /// Provider response, not a local substitute.
        text: String,
    },
    /// GitHub Releases metadata lookup outcome.
    UpdateCheck(UpdateCheckOutcome),
}

/// Terminal result of exactly one accepted attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderEvent {
    /// Original operation identifier.
    pub operation_id: u64,
    /// Original recording identifier.
    pub record_id: String,
    /// Provider output or a credential-safe diagnostic.
    pub result: Result<ProviderOutput, String>,
}

/// Isolated execution lane inside [`ProviderPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderLane {
    /// Batch cloud audio transcription (`TranscribePcm16`).
    Audio = 0,
    /// Post-session or live meeting summary (`Summary` / `LiveSummary`).
    Summary = 1,
    /// Cross-record Q&A (`Ask`).
    Ask = 2,
    /// Application release metadata check (`CheckUpdate`).
    Update = 3,
}

enum PoolControl {
    Submit {
        lane: ProviderLane,
        request: Box<ProviderRequest>,
    },
    Cancel {
        lane: ProviderLane,
        operation_id: u64,
    },
    CancelAudioAndWait(oneshot::Sender<()>),
}

/// Multi-lane bounded background provider pool running on one Tokio runtime thread.
///
/// Batch audio transcription runs up to [`MAX_AUDIO_CONCURRENCY`] concurrent slots while summary,
/// Q&A, and update checks run in separate single-slot lanes so a slow operation never blocks
/// another lane, and stale tasks cancel without joining threads.
pub struct ProviderPool {
    controls: Option<mpsc::Sender<PoolControl>>,
    events: mpsc::Receiver<(ProviderLane, ProviderEvent)>,
    shutdown: watch::Sender<bool>,
    active_ops: [Vec<u64>; LANE_COUNT],
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ProviderPool {
    /// Starts an isolated multi-lane async runtime on one background thread.
    pub fn new() -> Result<Self, String> {
        Self::with_wakeup(WakeupSignal::new())
    }

    /// Starts an isolated multi-lane async runtime that fires `wakeup` on every completed event.
    pub fn with_wakeup(wakeup: WakeupSignal) -> Result<Self, String> {
        Self::with_capacities(
            PROVIDER_CONTROL_CHANNEL_CAPACITY,
            PROVIDER_EVENT_CHANNEL_CAPACITY,
            wakeup,
        )
    }

    fn with_capacities(
        control_cap: usize,
        event_cap: usize,
        wakeup: WakeupSignal,
    ) -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "无法创建云端工作线程".to_string())?;
        let (controls, mut rx) = mpsc::channel::<PoolControl>(control_cap.max(1));
        let (events_tx, events) = mpsc::channel::<(ProviderLane, ProviderEvent)>(event_cap.max(1));
        let (shutdown, mut shutdown_rx) = watch::channel(false);
        let thread = std::thread::Builder::new()
            .name("koe-provider-pool".into())
            .spawn(move || {
                runtime.block_on(async {
                    let mut slots: [Vec<(u64, tokio::task::JoinHandle<()>)>; LANE_COUNT] =
                        std::array::from_fn(|_| Vec::new());
                    loop {
                        let control = tokio::select! {
                            biased;
                            _ = shutdown_rx.changed() => break,
                            control = rx.recv() => match control {
                                Some(control) => control,
                                None => break,
                            },
                        };
                        match control {
                            PoolControl::Submit { lane, request } => {
                                let idx = lane as usize;
                                slots[idx].retain(|(_, handle)| !handle.is_finished());
                                if lane_capacity(lane) == 1 {
                                    for (_, existing) in slots[idx].drain(..) {
                                        existing.abort();
                                    }
                                }
                                let op_id = request.operation_id;
                                let record_id = request.record_id;
                                let timeout = request.timeout;
                                let config = request.config;
                                let task = request.task;
                                let tx = events_tx.clone();
                                let task_wakeup = wakeup.clone();
                                let handle = tokio::spawn(async move {
                                    let result =
                                        tokio::time::timeout(timeout, execute(config, task))
                                            .await
                                            .unwrap_or_else(|_| {
                                                if lane == ProviderLane::Update {
                                                    Err("更新检查连接超时，请检查网络后重试。"
                                                        .into())
                                                } else {
                                                    Err("云端请求超时，结果未知；未自动重试".into())
                                                }
                                            });
                                    if tx
                                        .send((
                                            lane,
                                            ProviderEvent {
                                                operation_id: op_id,
                                                record_id,
                                                result,
                                            },
                                        ))
                                        .await
                                        .is_ok()
                                    {
                                        task_wakeup.notify();
                                    }
                                });
                                slots[idx].push((op_id, handle));
                            }
                            PoolControl::Cancel { lane, operation_id } => {
                                let idx = lane as usize;
                                slots[idx].retain(|(id, handle)| {
                                    if *id == operation_id {
                                        handle.abort();
                                        false
                                    } else {
                                        !handle.is_finished()
                                    }
                                });
                            }
                            PoolControl::CancelAudioAndWait(ack) => {
                                let idx = ProviderLane::Audio as usize;
                                let handles = std::mem::take(&mut slots[idx]);
                                for (_, handle) in &handles {
                                    handle.abort();
                                }
                                for (_, handle) in handles {
                                    let _ = handle.await;
                                }
                                let _ = ack.send(());
                            }
                        }
                    }
                    let mut remaining = Vec::new();
                    for lane_slots in &mut slots {
                        remaining.append(lane_slots);
                    }
                    for (_, handle) in &remaining {
                        handle.abort();
                    }
                    for (_, handle) in remaining {
                        let _ = handle.await;
                    }
                });
                runtime.shutdown_timeout(Duration::from_millis(100));
            })
            .map_err(|_| "无法启动云端工作线程".to_string())?;
        Ok(Self {
            controls: Some(controls),
            events,
            shutdown,
            active_ops: std::array::from_fn(|_| Vec::new()),
            thread: Some(thread),
        })
    }

    /// Returns whether `lane` has reached its active concurrency capacity.
    #[must_use]
    pub fn is_lane_busy(&self, lane: ProviderLane) -> bool {
        self.active_ops[lane as usize].len() >= lane_capacity(lane)
    }

    /// Returns the number of unpolled active operations currently tracked on `lane`.
    #[must_use]
    pub fn active_lane_count(&self, lane: ProviderLane) -> usize {
        self.active_ops[lane as usize].len()
    }

    /// Submits one task onto `lane`, rejecting invalid requests or a full lane without blocking.
    pub fn submit(&mut self, lane: ProviderLane, request: ProviderRequest) -> Result<(), String> {
        validate(&request)?;
        let idx = lane as usize;
        if self.active_ops[idx].len() >= lane_capacity(lane) {
            return Err("已有云端任务正在处理，请稍后重试".into());
        }
        let op_id = request.operation_id;
        let controls = self.controls.as_ref().ok_or("云端工作线程不可用")?;
        controls
            .try_send(PoolControl::Submit {
                lane,
                request: Box::new(request),
            })
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => {
                    "云端任务控制队列已满，请稍后重试".to_string()
                }
                mpsc::error::TrySendError::Closed(_) => "云端工作线程不可用".to_string(),
            })?;
        self.active_ops[idx].push(op_id);
        Ok(())
    }

    /// Cancels an in-flight operation on `lane` without blocking the caller thread.
    pub fn cancel(&mut self, lane: ProviderLane, operation_id: u64) {
        let idx = lane as usize;
        if let Some(pos) = self.active_ops[idx]
            .iter()
            .position(|&id| id == operation_id)
        {
            self.active_ops[idx].swap_remove(pos);
            if let Some(controls) = &self.controls {
                let _ = controls.try_send(PoolControl::Cancel {
                    lane,
                    operation_id,
                });
            }
        }
    }

    /// Cancels all active audio transcriptions and waits until their transport tasks stop.
    ///
    /// Summary and Q&A lanes continue unaffected.
    pub fn cancel_audio(&mut self) -> Result<(), String> {
        let idx = ProviderLane::Audio as usize;
        if self.active_ops[idx].is_empty() {
            return Ok(());
        }
        self.active_ops[idx].clear();
        let (tx, rx) = oneshot::channel();
        let controls = self.controls.as_ref().ok_or("云端工作线程不可用")?;
        controls
            .blocking_send(PoolControl::CancelAudioAndWait(tx))
            .map_err(|_| "云端工作线程不可用".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "云端工作线程不可用".to_string())
    }

    /// Reports whether any completed event is queued for [`ProviderPool::poll`].
    #[must_use]
    pub fn has_pending_events(&self) -> bool {
        !self.events.is_empty()
    }

    /// Drains completed non-cancelled events without blocking.
    pub fn poll(&mut self) -> Vec<ProviderEvent> {
        let mut results = Vec::new();
        while let Ok((lane, event)) = self.events.try_recv() {
            let idx = lane as usize;
            if let Some(pos) = self.active_ops[idx]
                .iter()
                .position(|&id| id == event.operation_id)
            {
                self.active_ops[idx].swap_remove(pos);
                results.push(event);
            }
        }
        results
    }
}

impl Drop for ProviderPool {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        self.controls.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn validate(request: &ProviderRequest) -> Result<(), String> {
    if request.record_id.trim().is_empty() {
        return Err("缺少记录标识".into());
    }
    if request.timeout.is_zero() || request.timeout > Duration::from_secs(1_800) {
        return Err("云端请求超时设置必须在 0 到 30 分钟之间".into());
    }
    let (secure, local, require_model) = match &request.task {
        ProviderTask::TranscribePcm16 { pcm16 } => {
            let max_pcm_bytes = match request.config.asr_mode {
                AsrTransportMode::DashScopeWebSocket => MAX_WS_PCM_BYTES,
                _ => MAX_PCM_BYTES,
            };
            if pcm16.is_empty() || pcm16.len() % 2 != 0 || pcm16.len() > max_pcm_bytes {
                return Err(format!(
                    "音频必须为非空 16 位 PCM，且不能超过 {} MiB",
                    max_pcm_bytes / (1024 * 1024)
                ));
            }
            use koe_engine::product::CloudAsrProvider;
            let provider = match request.config.asr_mode {
                AsrTransportMode::DoubaoFlashHttp | AsrTransportMode::DoubaoSeedWebSocket => {
                    CloudAsrProvider::Doubao
                }
                AsrTransportMode::DeepSeekHttp => CloudAsrProvider::DeepSeek,
                _ => CloudAsrProvider::Qwen,
            };
            if !provider.accepts_route(&request.config.endpoint, &request.config.model) {
                return Err("语音服务商、模型和地址不匹配".into());
            }
            match request.config.asr_mode {
                AsrTransportMode::DoubaoFlashHttp => ("https", "http", true),
                AsrTransportMode::DashScopeWebSocket | AsrTransportMode::DoubaoSeedWebSocket => {
                    ("wss", "ws", true)
                }
                AsrTransportMode::DashScopeFlashHttp | AsrTransportMode::DashScopeFiletransHttp => {
                    ("https", "http", true)
                }
                AsrTransportMode::DeepSeekHttp => ("https", "http", false),
            }
        }
        ProviderTask::Chat { system, user } => {
            if user.trim().is_empty() || system.len().saturating_add(user.len()) > MAX_TEXT_BYTES {
                return Err("问答内容为空或超过 2 MiB 限制".into());
            }
            ("https", "http", true)
        }
        ProviderTask::CheckUpdate {
            endpoint,
            user_agent,
        } => {
            update::validate_update_endpoint(endpoint)?;
            update::validate_user_agent(user_agent)?;
            return Ok(());
        }
    };
    validate_endpoint_inner(&request.config, secure, local, require_model)
}

fn validate_endpoint(config: &ProviderConfig, secure: &str, local: &str) -> Result<(), String> {
    validate_endpoint_inner(config, secure, local, true)
}

fn validate_endpoint_inner(
    config: &ProviderConfig,
    secure: &str,
    local: &str,
    require_model: bool,
) -> Result<(), String> {
    if require_model && config.model.trim().is_empty() {
        return Err("缺少模型名称".into());
    }
    let validated_loopback =
        validate_provider_endpoint(&config.endpoint, &[secure, local]).map_err(|err| match err {
            EndpointValidationError::DisallowedComponents => {
                "云端地址不能包含账户、密码、查询参数或片段".to_string()
            }
            EndpointValidationError::UnsupportedScheme
            | EndpointValidationError::InsecureNonLoopback => {
                "云端地址必须加密；仅本机服务允许明文连接".to_string()
            }
            EndpointValidationError::InvalidSyntax => "云端地址无效".to_string(),
        })?;
    let url = reqwest::Url::parse(&config.endpoint).map_err(|_| "云端地址无效")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("云端地址不能包含账户、密码、查询参数或片段".into());
    }
    let loopback = validated_loopback && is_loopback_host(&url);
    let keyless_local = loopback
        && ((secure == "https" && url.scheme() == "http")
            || config.asr_mode == AsrTransportMode::DoubaoSeedWebSocket);
    if config.api_key.trim().is_empty() && !keyless_local {
        return Err("尚未配置云端 API Key".into());
    }
    if url.scheme() != secure && !(url.scheme() == local && loopback) {
        return Err("云端地址必须加密；仅本机服务允许明文连接".into());
    }
    Ok(())
}

const QWEN_ASR_HOTWORD_WEIGHT: u64 = 4;
const QWEN_AUDIO_3_PREFIX: &str = "qwen-audio-3.";
const QWEN_ASYNC_FUN_ASR_MODEL: &str = "fun-asr";
const QWEN_HOTWORD_MAX_NON_ASCII_CHARS: usize = 15;
const QWEN_HOTWORD_MAX_ASCII_WORDS: usize = 7;

fn qwen_model_supports_inline_vocabulary(model: &str) -> bool {
    let model = model.trim();
    model
        .get(..QWEN_AUDIO_3_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(QWEN_AUDIO_3_PREFIX))
        || model.eq_ignore_ascii_case(QWEN_ASYNC_FUN_ASR_MODEL)
}

fn is_valid_qwen_hotword(term: &str) -> bool {
    if term.is_empty() {
        return false;
    }
    if term.is_ascii() {
        term.split_whitespace().count() <= QWEN_HOTWORD_MAX_ASCII_WORDS
    } else {
        term.chars().count() <= QWEN_HOTWORD_MAX_NON_ASCII_CHARS
    }
}

pub(super) fn qwen_vocabulary_object(model: &str, terms: &[String]) -> Option<Map<String, Value>> {
    if terms.is_empty() || !qwen_model_supports_inline_vocabulary(model) {
        return None;
    }
    let mut map = Map::new();
    for term in terms.iter().filter(|term| is_valid_qwen_hotword(term)) {
        map.insert(term.clone(), Value::from(QWEN_ASR_HOTWORD_WEIGHT));
    }
    (!map.is_empty()).then_some(map)
}

struct PreparedCloudAudio {
    pcm16: Vec<u8>,
    plan: SilenceSqueezePlan,
    source_sha256: Option<String>,
}

async fn squeeze_cloud_pcm16(
    pcm16: Vec<u8>,
    config: &ProviderConfig,
) -> Result<PreparedCloudAudio, String> {
    // Bump the recipe if normalization, the splitter, or the upload format changes.
    // The endpoint and model are bound by digest; credentials never participate.
    let recipe = (config.asr_mode == AsrTransportMode::DeepSeekHttp
        && config.asr_checkpoint.is_some())
    .then(|| {
        serde_json::json!(["deepseek-pcm16-squeeze-v1", config.endpoint, config.model]).to_string()
    });
    let outcome = tokio::task::spawn_blocking(move || {
        let source_sha256 = recipe.map(|recipe| {
            let mut hasher = koe_engine::hash::Sha256::new();
            hasher.update(recipe.as_bytes());
            hasher.update(&pcm16);
            hasher.finalize_hex()
        });
        let plan = SilenceSqueezePlan::analyze_pcm16_le(&pcm16);
        let pcm16 = if plan.was_squeezed() {
            plan.squeeze_pcm16_le(&pcm16)
        } else {
            pcm16
        };
        PreparedCloudAudio {
            pcm16,
            plan,
            source_sha256,
        }
    })
    .await;
    match outcome {
        Ok(prepared) => Ok(prepared),
        Err(err) if err.is_cancelled() => Err("语音预处理任务已取消".to_string()),
        Err(_) => Err("语音预处理任务异常中断".to_string()),
    }
}

fn map_squeezed_end_ms(plan: &SilenceSqueezePlan, start_ms: u64, end_ms: u64) -> u64 {
    if !plan.was_squeezed() {
        return end_ms.max(start_ms);
    }
    let mapped_start = plan.map_squeezed_ms_to_original_ms(start_ms);
    let clamped_end = end_ms.min(plan.squeezed_duration_ms());
    if clamped_end <= start_ms {
        return mapped_start;
    }
    // Map the final covered millisecond (end - 1) + 1 so an exclusive end on a
    // splice boundary stays at the preceding span's end rather than jumping silence.
    plan.map_squeezed_ms_to_original_ms(clamped_end - 1)
        .saturating_add(1)
        .max(mapped_start)
}

fn remap_transcript_segments(plan: &SilenceSqueezePlan, segments: &mut [TranscriptSegment]) {
    if !plan.was_squeezed() {
        return;
    }
    for segment in segments {
        let start = plan.map_squeezed_ms_to_original_ms(segment.start_ms);
        let end = map_squeezed_end_ms(plan, segment.start_ms, segment.end_ms);
        segment.start_ms = start;
        segment.end_ms = end;
    }
}

const fn should_squeeze_cloud_pcm16(mode: AsrTransportMode) -> bool {
    !matches!(
        mode,
        AsrTransportMode::DashScopeFiletransHttp
            | AsrTransportMode::DoubaoFlashHttp
            | AsrTransportMode::DoubaoSeedWebSocket
    )
}

async fn execute(config: ProviderConfig, task: ProviderTask) -> Result<ProviderOutput, String> {
    match task {
        ProviderTask::TranscribePcm16 { pcm16 } => {
            let (pcm16, plan, source_sha256) = if should_squeeze_cloud_pcm16(config.asr_mode) {
                let prepared = squeeze_cloud_pcm16(pcm16, &config).await?;
                (prepared.pcm16, Some(prepared.plan), prepared.source_sha256)
            } else {
                (pcm16, None, None)
            };
            let mut output = match config.asr_mode {
                AsrTransportMode::DashScopeWebSocket => asr::transcribe(&config, &pcm16).await?,
                AsrTransportMode::DashScopeFlashHttp => {
                    http_asr::transcribe_qwen_flash(&config, pcm16).await?
                }
                AsrTransportMode::DashScopeFiletransHttp => {
                    http_asr::transcribe_qwen_filetrans(&config, pcm16).await?
                }
                AsrTransportMode::DoubaoSeedWebSocket => {
                    doubao::transcribe(&config, &pcm16).await?
                }
                AsrTransportMode::DoubaoFlashHttp => {
                    http_asr::transcribe_doubao(&config, pcm16).await?
                }
                AsrTransportMode::DeepSeekHttp => {
                    http_asr::transcribe_deepseek(&config, pcm16, plan.as_ref().zip(source_sha256))
                        .await?
                }
            };
            if let (Some(plan), ProviderOutput::Transcript { segments }) = (&plan, &mut output) {
                remap_transcript_segments(plan, segments);
            }
            Ok(output)
        }
        ProviderTask::Chat { system, user } => chat::complete(&config, &system, &user).await,
        ProviderTask::CheckUpdate {
            endpoint,
            user_agent,
        } => update::check_latest(&endpoint, &user_agent).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_endpoint_rejects_query_parameters_identically_to_provider_configuration() {
        let cfg = ProviderConfig::new(
            "https://api.deepseek.com/chat/completions?token=secret".into(),
            "deepseek-flash".into(),
            "sk-test".into(),
        );
        assert!(validate_endpoint(&cfg, "https", "http").is_err());

        let lan = ProviderConfig::new(
            "http://192.168.1.5/v1/chat/completions".into(),
            "local".into(),
            "sk-test".into(),
        );
        assert!(validate_endpoint(&lan, "https", "http").is_err());

        let loopback = ProviderConfig::new(
            "http://127.0.0.1:8080/v1/chat/completions".into(),
            "local".into(),
            String::new(),
        );
        assert!(validate_endpoint(&loopback, "https", "http").is_ok());
    }

    #[test]
    fn provider_pool_enforces_bounded_control_and_event_channels_and_drops_cleanly() {
        let (tx, _rx) = mpsc::channel::<PoolControl>(2);
        let req = || ProviderRequest {
            operation_id: 1,
            record_id: "r1".into(),
            config: ProviderConfig::new(
                "http://127.0.0.1:9/chat/completions".into(),
                "local".into(),
                String::new(),
            ),
            task: ProviderTask::Chat {
                system: "sys".into(),
                user: "hi".into(),
            },
            timeout: Duration::from_secs(1),
        };
        let (events_tx, events_rx) = mpsc::channel::<(ProviderLane, ProviderEvent)>(2);
        let (shutdown, _) = watch::channel(false);
        let mut pool = ProviderPool {
            controls: Some(tx),
            events: events_rx,
            shutdown,
            active_ops: std::array::from_fn(|_| Vec::new()),
            thread: None,
        };
        assert!(pool.submit(ProviderLane::Ask, req()).is_ok());
        assert!(pool.submit(ProviderLane::Summary, req()).is_ok());
        let overflow = pool.submit(ProviderLane::Audio, ProviderRequest {
            operation_id: 3,
            record_id: "r1".into(),
            config: ProviderConfig::new(
                "http://127.0.0.1:9/v1/tools/asr".into(),
                String::new(),
                String::new(),
            )
            .with_asr_mode(AsrTransportMode::DeepSeekHttp),
            task: ProviderTask::TranscribePcm16 {
                pcm16: vec![0, 0, 1, 0],
            },
            timeout: Duration::from_secs(1),
        });
        assert!(overflow.is_err());
        assert!(!pool.is_lane_busy(ProviderLane::Audio));

        for op in 1..=2u64 {
            assert!(events_tx
                .try_send((
                    ProviderLane::Ask,
                    ProviderEvent {
                        operation_id: op,
                        record_id: "r1".into(),
                        result: Err("boom".into()),
                    },
                ))
                .is_ok());
        }
        assert!(events_tx
            .try_send((
                ProviderLane::Ask,
                ProviderEvent {
                    operation_id: 3,
                    record_id: "r1".into(),
                    result: Err("overflow".into()),
                },
            ))
            .is_err());

        let live_pool = ProviderPool::with_capacities(2, 2, WakeupSignal::new()).unwrap();
        drop(live_pool);
    }

    #[test]
    fn remap_transcript_segments_keeps_exact_splice_end_inside_preceding_span() {
        use std::f64::consts::PI;

        let speech_ms = 2_000usize;
        let pause_ms = 5_000usize;
        let mut pcm = Vec::with_capacity((speech_ms * 2 + pause_ms) * 32);
        for i in 0..(speech_ms * 16) {
            let s = (10_000.0 * (2.0 * PI * 440.0 * (i as f64 / 16_000.0)).sin()).round() as i16;
            pcm.extend_from_slice(&s.to_le_bytes());
        }
        pcm.extend(std::iter::repeat_n(0u8, pause_ms * 32));
        for i in 0..(speech_ms * 16) {
            let s = (10_000.0 * (2.0 * PI * 440.0 * (i as f64 / 16_000.0)).sin()).round() as i16;
            pcm.extend_from_slice(&s.to_le_bytes());
        }

        let plan = SilenceSqueezePlan::analyze_pcm16_le(&pcm);
        assert!(plan.was_squeezed());
        let splice_ms = (speech_ms as u64) + 250;
        let span0_orig_end = splice_ms;

        let mut segments = vec![
            TranscriptSegment {
                start_ms: 0,
                end_ms: splice_ms,
                text: "first".into(),
                speaker: None,
            },
            TranscriptSegment {
                start_ms: splice_ms + 250,
                end_ms: splice_ms + 250 + speech_ms as u64,
                text: "second".into(),
                speaker: None,
            },
        ];
        remap_transcript_segments(&plan, &mut segments);
        assert_eq!(segments[0].start_ms, 0);
        assert_eq!(
            segments[0].end_ms, span0_orig_end,
            "end_ms on splice boundary must not jump across cut silence"
        );
        assert_eq!(segments[1].start_ms, (speech_ms + pause_ms) as u64);
        assert_eq!(segments[1].end_ms, (speech_ms * 2 + pause_ms) as u64);
    }

    struct SavedResult(String);

    impl AsrCheckpoint for SavedResult {
        fn load(&self, _: &AsrChunk) -> Result<Option<String>, String> {
            Ok(Some(self.0.clone()))
        }

        fn save(&self, _: &AsrChunk, _: &str) -> Result<(), String> {
            panic!("a verified chunk must never be resubmitted")
        }
    }

    #[test]
    fn deepseek_checkpoint_binds_unsqueezed_audio_route_and_model_but_not_credentials() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/asr", listener.local_addr().unwrap());
        let config = ProviderConfig::new(endpoint, "model-a".into(), "fixture-a".into())
            .with_asr_mode(AsrTransportMode::DeepSeekHttp)
            .with_asr_checkpoint(Arc::new(SavedResult("saved".into())));
        let pcm = vec![0; 32_000 * 4];
        let prepare =
            |pcm, cfg: &ProviderConfig| rt.block_on(squeeze_cloud_pcm16(pcm, cfg)).unwrap();
        let original = prepare(pcm.clone(), &config);
        assert!(original.plan.was_squeezed());
        let mut changed = pcm.clone();
        changed[32_000] = 1;
        let other = prepare(changed, &config);
        assert_eq!(other.pcm16, original.pcm16);
        assert_ne!(other.source_sha256, original.source_sha256);
        let mut rotated = config.clone();
        rotated.api_key = "fixture-b".into();
        assert_eq!(
            prepare(pcm.clone(), &rotated).source_sha256,
            original.source_sha256
        );
        rotated.model = "model-b".into();
        assert_ne!(
            prepare(pcm.clone(), &rotated).source_sha256,
            original.source_sha256
        );
        rotated = config.clone();
        rotated.endpoint.push_str("/v2");
        assert_ne!(
            prepare(pcm.clone(), &rotated).source_sha256,
            original.source_sha256
        );

        let task = || ProviderTask::TranscribePcm16 { pcm16: pcm.clone() };
        let result = rt.block_on(execute(config.clone(), task())).unwrap();
        assert_eq!(
            result,
            ProviderOutput::Transcript {
                segments: vec![TranscriptSegment {
                    start_ms: 0,
                    end_ms: 4_000,
                    speaker: None,
                    text: "saved".into(),
                }]
            }
        );
        let oversized =
            config.with_asr_checkpoint(Arc::new(SavedResult("x".repeat(MAX_RESPONSE_BYTES + 1))));
        let err = rt.block_on(execute(oversized, task())).unwrap_err();
        assert!(err.contains("4 MiB"));
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn should_squeeze_cloud_pcm16_bypasses_diarized_recording_services() {
        assert!(!should_squeeze_cloud_pcm16(
            AsrTransportMode::DashScopeFiletransHttp
        ));
        assert!(should_squeeze_cloud_pcm16(
            AsrTransportMode::DashScopeWebSocket
        ));
        assert!(should_squeeze_cloud_pcm16(
            AsrTransportMode::DashScopeFlashHttp
        ));
        assert!(should_squeeze_cloud_pcm16(AsrTransportMode::DeepSeekHttp));
    }
}
