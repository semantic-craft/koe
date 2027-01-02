//! Recording-owned product state shared by native hosts and the CLI.

mod ask;
mod review;
pub use review::glossary_feedback::{
    SegmentTermEdit, TermAdoptionPlan, TermAdoptionReceipt, plan_minute_term_adoption,
};
mod provider;
pub use provider::{
    CloudAsrProvider, CredentialBinding, DEEPSEEK_LLM_MODELS, DEEPSEEK_PRO_TEXT_MODEL,
    DEFAULT_DOUBAO_ASR_MODEL, DEFAULT_DOUBAO_ASR_URL, DOUBAO_ASR_MODELS, DOUBAO_FLASH_ASR_MODEL, DOUBAO_FLASH_ASR_URL,
    DEFAULT_ASR_MODEL, DEFAULT_DASHSCOPE_FILETRANS_ASR_URL, DEFAULT_DASHSCOPE_FLASH_ASR_URL,
    DEFAULT_DASHSCOPE_WS_URL, DEFAULT_DEEPSEEK_ASR_URL, DEFAULT_DEEPSEEK_CHAT_URL,
    DEFAULT_DEEPSEEK_TEXT_MODEL, DEFAULT_QWEN_HOST, DEFAULT_TEXT_MODEL, EndpointValidationError,
    LlmModelOption, LlmProvider, MAX_MINUTES_VOCABULARY_TERM_CHARS, MAX_MINUTES_VOCABULARY_TERMS,
    MeetingAudioPolicy, TextSummaryConsent, MinutesVocabularyError, PROVIDER_CATALOG, ProviderCatalog,
    ProviderConfiguration, QWEN_ASR_MODELS, QWEN_FILETRANS_ASR_MODEL, QWEN_FLASH_ASR_MODEL,
    QWEN_MESSAGE_ASR_MODEL, QWEN_WORKSPACE_HOST_SUFFIX, QwenAsrModelOption, SpeechEngine,
    is_loopback_host_str, is_loopback_http_endpoint, normalize_minutes_vocabulary,
    provider_catalog, valid_reference, validate_provider_endpoint,
};
mod migration;
pub use migration::{ImportedSummary, MigrationReceipt};
mod capture;
mod record;
pub use capture::CaptureLaneRecord;
pub use record::{
    EditedNote, RecordWriting, SummaryDraft, MAX_SPEAKER_NAME_CHARS, MinutesFreshness,
    PersistedProductRecord, RestoredProductRecord, TranscriptFinal, sanitize_speaker_lossy,
};
mod capture_timeline;
pub use capture_timeline::{place_capture_span, CaptureSpan};
mod state;
pub use state::PersistedWorkspaceState;
mod transcript_edit;
pub use transcript_edit::{
    MAX_SEGMENT_TEXT_CHARS, SpeakerName, SpeakerSummary, TranscriptEditReceipt,
};
mod trash;
pub use trash::PurgeReceipt;
mod day_timeline;
pub use day_timeline::{
    ADJOINING_EVENT_MERGE_GAP_SEC, DayEventBlock, DayEventSlice, DayPauseSpan, DayTimeline,
    DayTimelineSpan, DayUnrecordedGap, MIN_INTRA_RECORD_PAUSE_MS, MIN_UNRECORDED_GAP_SEC,
    build_day_timeline,
};
mod meeting_coverage;
pub use meeting_coverage::{ConsolidationStage, MeetingCoverage, compute_meeting_coverage};
mod markdown_export;
pub use markdown_export::{MarkdownExportOptions, format_day_markdown, format_record_markdown};
pub use review::item_dedup::{
    ItemRelation, RelatedItemHint, build_related_item_hints, find_related_item_hint,
};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::NonZeroU64;
use std::ops::Index;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::context::{AskSession, ScoringMode, WorkspaceSearchIndex};
pub use crate::domain::SourceRef;
use crate::domain::{RecordingAggregate, SegmentId};

/// Stable recording identity independent of selection and file names.
pub type RecordId = String;

/// Origin of a real recording or explicit text input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordOrigin {
    /// Native Mac microphone audio.
    Microphone,
    /// D3200 recording.
    Bean,
    /// User-imported audio.
    ImportedAudio,
    /// User-imported text.
    ImportedText,
    /// User-created text note.
    Note,
}

/// Maximum Unicode scalar value count for an optional QuickNote project name.
pub const MAX_PROJECT_NAME_CHARS: usize = 64;

/// Workspace mode under which a recording or note was created.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RecordMode {
    /// Quick thought, idea, or inbox voice/text note (`随心闪记`).
    #[default]
    QuickNote,
    /// Slice of a continuous daily capture run (`全天听记`).
    AllDay,
    /// Dedicated live meeting session (`实时纪要`).
    Meeting,
}

impl RecordMode {
    /// Stable snake_case wire and storage identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QuickNote => "quick_note",
            Self::AllDay => "all_day",
            Self::Meeting => "meeting",
        }
    }

    /// User-facing Chinese workspace label.
    #[must_use]
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::QuickNote => "随心闪记",
            Self::AllDay => "全天听记",
            Self::Meeting => "实时纪要",
        }
    }

    /// Parses a snake_case record mode identifier.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "quick_note" => Some(Self::QuickNote),
            "all_day" => Some(Self::AllDay),
            "meeting" => Some(Self::Meeting),
            _ => None,
        }
    }
}

pub(super) fn normalize_project(project: Option<&str>) -> Result<Option<String>, ProductError> {
    let Some(raw) = project else {
        return Ok(None);
    };
    if raw.chars().any(char::is_control) {
        return Err(ProductError::InvalidInput(
            "项目名称不能包含控制字符".to_string(),
        ));
    }
    let clean = raw.trim();
    if clean.is_empty() {
        return Ok(None);
    }
    if clean.chars().count() > MAX_PROJECT_NAME_CHARS {
        return Err(ProductError::InvalidInput(format!(
            "项目名称不能超过 {MAX_PROJECT_NAME_CHARS} 个字符"
        )));
    }
    Ok(Some(clean.to_string()))
}

/// Resolved evidence suitable for display and source navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    /// Original source identity.
    pub source: SourceRef,
    /// Current recording title.
    pub title: String,
    /// Actual utterance text.
    pub quote: String,
    /// Original offset in milliseconds.
    pub start_ms: u64,
}

/// User-selected search corpus.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SearchScope {
    /// All stored recordings.
    #[default]
    All,
    /// One existing recording.
    Record(String),
}

/// Type of a source-backed review item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    /// Action that can be completed after acceptance.
    Task,
    /// Personal memory retained after acceptance.
    Memory,
}

/// Durable user review state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewState {
    /// Suggested, not yet adopted.
    Proposed,
    /// Explicitly adopted by the user.
    Accepted,
    /// Explicitly dismissed by the user.
    Dismissed,
}

/// Intent to change the review state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewDecision {
    /// Adopt the item.
    Accept,
    /// Dismiss the item.
    Dismiss,
    /// Undo the review decision.
    Reset,
}

/// Durable task or memory whose sources are validated by the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcedItem {
    /// Stable item identity.
    pub id: String,
    /// Task or memory.
    pub kind: ItemKind,
    /// User-facing text, editable without modifying original evidence.
    pub text: String,
    /// Supporting original utterances.
    pub sources: Vec<SourceRef>,
    /// Explicit review decision.
    pub review: ReviewState,
    /// Whether an accepted task was completed.
    pub completed: bool,
    /// Optional human-readable due date.
    pub due: Option<String>,
    /// A user changed the text or date. This survives review resets and later
    /// model output matching the edit.
    pub user_edited: bool,
}

impl SourcedItem {
    /// Only an untouched suggestion can still be owned by a published edition.
    #[must_use]
    pub fn is_unedited_proposal(&self) -> bool {
        self.review == ReviewState::Proposed && !self.user_edited
    }
}

/// An analysis request's stable ownership and input version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestKey {
    /// Recording receiving the result, independent of the visible page.
    pub record_id: String,
    /// Monotonically allocated operation identifier.
    pub attempt: u64,
    /// Recording content revision at request creation.
    pub input_revision: u64,
}

/// Stage of an actual analysis attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalysisStage {
    /// Producing transcript finals.
    Transcribing,
    /// Producing structured minutes from an immutable transcript revision.
    Summarizing,
}

/// The sole authoritative product analysis state for a recording.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AnalysisState {
    /// No analysis attempt is in flight.
    #[default]
    Idle,
    /// A persisted attempt is in flight.
    Pending {
        /// Ownership and input version.
        key: RequestKey,
        /// Actual provider stage.
        stage: AnalysisStage,
    },
    /// Structured minutes were committed for this revision.
    Ready {
        /// Content revision covered by the minutes.
        input_revision: u64,
    },
    /// Provider returned a known error.
    Failed {
        /// Failed attempt.
        key: RequestKey,
        /// User-facing error without credentials.
        message: String,
        /// Stage of the failed attempt when known (`None` for legacy persisted state).
        stage: Option<AnalysisStage>,
    },
    /// A process restart interrupted an attempt whose external outcome is unknown.
    Interrupted {
        /// Interrupted attempt, retained for audit and explicit retry.
        key: RequestKey,
        /// Stage of the interrupted attempt when known (`None` for legacy persisted state).
        stage: Option<AnalysisStage>,
    },
    /// Transcription completed cleanly without recognizing any speech.
    NoSpeech {
        /// Completed transcription attempt.
        key: RequestKey,
    },
}

/// Membership of an ordinary record in an all-day capture run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllDaySegment {
    /// Stable run identity shared by independently persisted records.
    pub run_id: String,
    /// One-based segment order.
    pub ordinal: u64,
}

/// Retention window for soft-deleted recordings in milliseconds (30 days).
pub const TRASH_RETENTION_MS: u64 = 30 * 86_400_000;

/// Default local audio retention window on macOS (`30` days).
pub const DEFAULT_MACOS_AUDIO_RETENTION_DAYS: u32 = 30;

/// Default local audio retention window on mobile hosts (`7` days).
pub const DEFAULT_MOBILE_AUDIO_RETENTION_DAYS: u32 = 7;

/// Maximum configurable local audio retention window (`3,650` days / 10 years).
pub const MAX_AUDIO_RETENTION_DAYS: u32 = 3_650;

/// Validated local audio retention policy (`0` disables automatic local audio eviction).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioRetentionPolicy {
    days: u32,
}

impl AudioRetentionPolicy {
    /// Disabled local audio eviction (`0` days).
    pub const DISABLED: Self = Self { days: 0 };

    /// Default macOS local audio retention policy (`30` days).
    pub const MACOS_DEFAULT: Self = Self {
        days: DEFAULT_MACOS_AUDIO_RETENTION_DAYS,
    };

    /// Default mobile local audio retention policy (`7` days).
    pub const MOBILE_DEFAULT: Self = Self {
        days: DEFAULT_MOBILE_AUDIO_RETENTION_DAYS,
    };

    /// Creates a validated local audio retention policy (`0..=3_650` days).
    pub fn new(days: u32) -> Result<Self, ProductError> {
        if days > MAX_AUDIO_RETENTION_DAYS {
            return Err(ProductError::InvalidInput(format!(
                "本机音频保留天数不能超过 {MAX_AUDIO_RETENTION_DAYS} 天"
            )));
        }
        Ok(Self { days })
    }

    /// Configured retention window in days (`0` when disabled).
    #[must_use]
    pub const fn days(self) -> u32 {
        self.days
    }

    /// Returns `true` when automatic local audio eviction is active (`days > 0`).
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        self.days > 0
    }

    /// Retention window in seconds, or `None` when disabled (`days == 0`).
    #[must_use]
    pub const fn retention_seconds(self) -> Option<u64> {
        if self.days == 0 {
            None
        } else {
            Some((self.days as u64).saturating_mul(86_400))
        }
    }
}

/// Exclusive retention and accidental-deletion protection state of a recording.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RecordRetention {
    /// Normal live recording visible across workspace views and search.
    #[default]
    Active,
    /// Live recording locked against soft-delete and permanent purge.
    Archived,
    /// Soft-deleted recording held in the 30-day trash.
    Trashed {
        /// Non-zero soft-deletion timestamp in Unix milliseconds.
        trashed_at_ms: NonZeroU64,
    },
}

impl RecordRetention {
    /// Constructs a validated retention state from persisted boundary values.
    pub fn from_persisted(
        archived: bool,
        trashed_at_ms: Option<u64>,
    ) -> Result<Self, ProductError> {
        match (archived, trashed_at_ms) {
            (false, None) => Ok(Self::Active),
            (true, None) => Ok(Self::Archived),
            (false, Some(ms)) => NonZeroU64::new(ms)
                .map(|trashed_at_ms| Self::Trashed { trashed_at_ms })
                .ok_or(ProductError::InvalidPersistedState),
            (true, Some(_)) => Err(ProductError::InvalidPersistedState),
        }
    }

    /// Returns `true` when the recording is `Active` or `Archived`.
    #[must_use]
    pub const fn is_live(self) -> bool {
        !matches!(self, Self::Trashed { .. })
    }

    /// Returns `true` when archive protection is enabled.
    #[must_use]
    pub const fn is_archived(self) -> bool {
        matches!(self, Self::Archived)
    }

    /// Returns `true` when the recording is currently in the 30-day trash.
    #[must_use]
    pub const fn is_trashed(self) -> bool {
        matches!(self, Self::Trashed { .. })
    }

    /// Returns the soft-deletion timestamp in Unix milliseconds if trashed.
    #[must_use]
    pub const fn trashed_at_ms(self) -> Option<u64> {
        match self {
            Self::Trashed { trashed_at_ms } => Some(trashed_at_ms.get()),
            Self::Active | Self::Archived => None,
        }
    }

    /// Returns the Unix millisecond timestamp when 30-day trash retention expires.
    #[must_use]
    pub const fn expires_at_ms(self) -> Option<u64> {
        match self {
            Self::Trashed { trashed_at_ms } => {
                Some(trashed_at_ms.get().saturating_add(TRASH_RETENTION_MS))
            }
            Self::Active | Self::Archived => None,
        }
    }

    /// Returns `true` when the recording is trashed and `now_ms >= expires_at_ms`.
    #[must_use]
    pub const fn is_expired_at(self, now_ms: u64) -> bool {
        match self.expires_at_ms() {
            Some(expires_at_ms) => now_ms >= expires_at_ms,
            None => false,
        }
    }
}

/// One recording's content and processing state. Mutations belong to ProductWorkspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductRecord {
    /// Existing canonical utterance/minutes aggregate.
    pub aggregate: RecordingAggregate,
    /// User-facing title.
    pub title: String,
    /// Actual capture/import source.
    pub origin: RecordOrigin,
    /// Workspace mode under which this recording was produced.
    pub mode: RecordMode,
    /// Optional normalized project attribution (`None` represents QuickNote Inbox `"收件箱"`).
    pub project: Option<String>,
    /// Authoritative analysis state.
    pub analysis: AnalysisState,
    /// Independent minutes refresh while transcription continues.
    pub live_summary: AnalysisState,
    /// Content revision, preserved across storage reconstruction.
    pub content_revision: u64,
    pub(super) minutes_revision: Option<u64>,
    /// Manuscript edits and the most recent unpublished revision.
    pub writing: RecordWriting,
    /// Explicit highlighted utterances, including text with no audio timestamp.
    pub highlighted_segments: BTreeSet<SegmentId>,
    /// Expected native lanes, including explicitly interrupted or empty lanes.
    pub capture_lanes: Vec<CaptureLaneRecord>,
    /// Grouping of bounded all-day capture segments.
    pub all_day: Option<AllDaySegment>,
    /// Engine bound to the most recent speech request, used for safe local recovery.
    pub speech_engine: Option<SpeechEngine>,
    /// Next uncommitted local window in each track's own audio timeline.
    pub next_track_window_ms: Option<u64>,
    retention: RecordRetention,
    final_keys: BTreeMap<String, SegmentId>,
    completed_request: Option<RequestKey>,
}

impl ProductRecord {
    /// Current retention state of this recording.
    #[must_use]
    pub const fn retention(&self) -> RecordRetention {
        self.retention
    }

    /// Returns `true` when this recording is not in the trash.
    #[must_use]
    pub const fn is_live(&self) -> bool {
        self.retention.is_live()
    }

    /// Returns `true` when this recording is locked by archive protection.
    #[must_use]
    pub const fn is_archived(&self) -> bool {
        self.retention.is_archived()
    }

    /// Returns `true` when this recording is in the 30-day trash.
    #[must_use]
    pub const fn is_trashed(&self) -> bool {
        self.retention.is_trashed()
    }

    /// Restores validated retention state during workspace reconstruction.
    pub fn restore_retention(&mut self, retention: RecordRetention) {
        self.retention = retention;
    }

    /// Rejects live mutations when this recording is in the trash.
    pub fn ensure_live(&self) -> Result<(), ProductError> {
        if self.is_trashed() {
            Err(ProductError::RecordTrashed)
        } else {
            Ok(())
        }
    }

    /// Returns `true` when this recording carries at least one highlighted segment or bookmark.
    #[must_use]
    pub fn has_highlights(&self) -> bool {
        !self.highlighted_segments.is_empty() || !self.aggregate.bookmarks.is_empty()
    }

    /// Returns `true` when this recording has a non-empty transcript with no active, failed, or interrupted transcription.
    #[must_use]
    pub fn has_completed_transcription(&self) -> bool {
        !self.aggregate.spine.is_empty()
            && !self.has_pending_analysis()
            && !self.capture_lanes.iter().any(|l| l.interruption.is_some())
            && !matches!(
                self.analysis,
                AnalysisState::Failed {
                    stage: None | Some(AnalysisStage::Transcribing),
                    ..
                } | AnalysisState::Interrupted {
                    stage: None | Some(AnalysisStage::Transcribing),
                    ..
                } | AnalysisState::NoSpeech { .. }
            )
    }

    /// Returns `true` when this recording's local audio must never be evicted by automatic retention.
    #[must_use]
    pub fn is_exempt_from_audio_retention(&self) -> bool {
        !self.is_live()
            || self.is_archived()
            || self.has_highlights()
            || !self.has_completed_transcription()
    }

    /// Returns `true` when this recording's local audio is eligible for expiry at `now_epoch_sec` under `policy`.
    #[must_use]
    pub fn is_local_audio_expired_at(
        &self,
        policy: AudioRetentionPolicy,
        now_epoch_sec: u64,
    ) -> bool {
        let Some(window_sec) = policy.retention_seconds() else {
            return false;
        };
        if self.is_exempt_from_audio_retention() || self.aggregate.created_at_epoch_sec == 0 {
            return false;
        }
        now_epoch_sec >= self.aggregate.created_at_epoch_sec.saturating_add(window_sec)
    }
}

/// An immutable, source-scoped provider request produced by a question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskRequest {
    /// Monotonically allocated request identity.
    pub operation: u64,
    /// Exact permitted corpus.
    pub scope: SearchScope,
    /// User question.
    pub question: String,
    /// Grounding rules for the model.
    pub system_prompt: String,
    /// Numbered evidence rendered by the existing AskSession.
    pub source_text: String,
    /// Contextualized question including previous turns.
    pub instruction: String,
    /// Allowed evidence in S1..Sn order, including original text for stale detection.
    pub evidence: Vec<Evidence>,
}

/// Domain rejection; storage and network failures belong to their respective boundaries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProductError {
    /// Recording ID does not exist.
    UnknownRecord,
    /// Item ID does not exist.
    UnknownItem,
    /// Record or utterance in a source is missing.
    InvalidSource,
    /// Segment ID does not exist in the addressed recording's spine.
    SegmentNotFound,
    /// Request belongs to an older attempt or input revision.
    StaleRequest,
    /// An attempt is already pending.
    Busy,
    /// Invalid explicit input.
    InvalidInput(String),
    /// Operation is not valid for this state.
    InvalidTransition,
    /// Generated response is not supported by the allowed sources.
    InvalidEvidence,
    /// Provider or credential configuration failed boundary validation.
    InvalidConfiguration,
    /// Persisted workspace or record state violated domain invariants.
    InvalidPersistedState,
    /// Recording is locked by archive protection and cannot have its transcript/speakers edited or be trashed/purged.
    RecordArchived,
    /// Recording is in the trash and must be restored before live operations.
    RecordTrashed,
}

impl fmt::Display for ProductError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::UnknownRecord => "记录不存在",
            Self::UnknownItem => "待办或记忆不存在",
            Self::InvalidSource => "来源不存在",
            Self::SegmentNotFound => "原文片段不存在",
            Self::StaleRequest => "内容或请求已变化，旧结果未写入",
            Self::Busy => "请求仍在处理中",
            Self::InvalidInput(message) => message,
            Self::InvalidTransition => "当前状态不支持此操作",
            Self::InvalidEvidence => "回答包含缺失、无效或已变化的来源",
            Self::InvalidConfiguration => "服务或凭据配置无效",
            Self::InvalidPersistedState => "工作区持久化状态无效或已损坏",
            Self::RecordArchived => "记录已开启归档保护，请先取消归档后再修改或移入回收站",
            Self::RecordTrashed => "记录已在回收站中，恢复后才能继续操作",
        };
        f.write_str(message)
    }
}

impl std::error::Error for ProductError {}

/// Pure serializable value state used by the persistence boundary, not a wire schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceState {
    /// Non-sensitive provider configuration.
    pub provider_configuration: ProviderConfiguration,
    /// Whether BLE auto-connect to paired D3200 devices is enabled.
    pub ble_auto_connect: bool,
    /// Completed imports, including preserved material that has not been mapped.
    pub migrations: Vec<MigrationReceipt>,
    /// Hardware Bean `file_id` tombstones preventing automatic re-pull after purge.
    pub purged_bean_file_ids: BTreeSet<u32>,
    /// Committed revision.
    pub revision: u64,
    /// Next operation identity.
    pub next_operation: u64,
    /// Owned recordings.
    pub records: Vec<ProductRecord>,
    /// Durable review items.
    pub items: Vec<SourcedItem>,
    /// Existing conversation state machine.
    pub ask_session: AskSession,
    /// Selected question scope.
    pub ask_scope: SearchScope,
    /// Pending immutable evidence request.
    pub pending_ask: Option<AskRequest>,
    /// Last accepted reply identity for idempotent delivery.
    pub last_ask_operation: Option<u64>,
}

/// Recording catalog with independently copy-on-write records.
#[derive(Debug, Clone, Default)]
pub struct VersionedRecords {
    values: BTreeMap<RecordId, Arc<ProductRecord>>,
    versions: BTreeMap<RecordId, u64>,
}

impl Index<&str> for VersionedRecords {
    type Output = ProductRecord;

    fn index(&self, id: &str) -> &Self::Output {
        self.values[id].as_ref()
    }
}

impl PartialEq for VersionedRecords {
    fn eq(&self, other: &Self) -> bool {
        let mut pairs = self.values.iter().zip(&other.values);
        self.values.len() == other.values.len()
            && pairs.all(|((ka, va), (kb, vb))| ka == kb && (Arc::ptr_eq(va, vb) || va == vb))
    }
}

impl Eq for VersionedRecords {}

impl<'a> IntoIterator for &'a VersionedRecords {
    type Item = (&'a RecordId, &'a ProductRecord);
    type IntoIter = std::iter::Map<
        std::collections::btree_map::Iter<'a, RecordId, Arc<ProductRecord>>,
        fn((&'a RecordId, &'a Arc<ProductRecord>)) -> Self::Item,
    >;

    fn into_iter(self) -> Self::IntoIter {
        self.values.iter().map(|(id, record)| (id, record.as_ref()))
    }
}

impl VersionedRecords {
    /// Number of recordings.
    pub fn len(&self) -> usize {
        self.values.len()
    }
    /// Whether there are no recordings.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
    /// Whether the given recording exists.
    pub fn contains_key(&self, id: &str) -> bool {
        self.values.contains_key(id)
    }
    /// Recording identities in key order.
    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &RecordId> + ExactSizeIterator {
        self.values.keys()
    }
    /// The addressed recording.
    pub fn get(&self, id: &str) -> Option<&ProductRecord> {
        self.values.get(id).map(Arc::as_ref)
    }
    /// The stored identity and its recording.
    pub fn get_key_value(&self, id: &str) -> Option<(&RecordId, &ProductRecord)> {
        let (id, record) = self.values.get_key_value(id)?;
        Some((id, record.as_ref()))
    }
    /// Recording entries in key order.
    pub fn iter(&self) -> <&Self as IntoIterator>::IntoIter {
        self.into_iter()
    }
    /// Recordings in key order.
    pub fn values(&self) -> impl DoubleEndedIterator<Item = &ProductRecord> + ExactSizeIterator {
        self.values.values().map(Arc::as_ref)
    }

    /// The addressed recording as a shared pointer.
    #[must_use]
    pub fn get_arc(&self, id: &str) -> Option<Arc<ProductRecord>> {
        self.values.get(id).map(Arc::clone)
    }

    pub(super) fn version(&self, id: &str) -> Option<u64> {
        self.versions.get(id).copied()
    }

    pub(super) fn insert_arc(&mut self, id: RecordId, record: Arc<ProductRecord>, version: u64) {
        self.versions.insert(id.clone(), version);
        self.values.insert(id, record);
    }

    pub(super) fn into_entries(self) -> BTreeMap<RecordId, (Arc<ProductRecord>, u64)> {
        let mut versions = self.versions;
        self.values
            .into_iter()
            .map(|(id, record)| {
                let version = versions.remove(&id).unwrap_or_else(next_record_version);
                (id, (record, version))
            })
            .collect()
    }

    fn insert(&mut self, id: RecordId, record: ProductRecord) -> Option<Arc<ProductRecord>> {
        self.versions.insert(id.clone(), next_record_version());
        self.values.insert(id, Arc::new(record))
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut ProductRecord> {
        let version = self.versions.get_mut(id)?;
        let record = self.values.get_mut(id)?;
        *version = next_record_version();
        Some(Arc::make_mut(record))
    }

    fn remove(&mut self, id: &str) -> Option<Arc<ProductRecord>> {
        self.versions.remove(id);
        self.values.remove(id)
    }
}

fn next_record_version() -> u64 {
    // Transactions can replace the workspace with a restored or independently edited clone.
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Single owner of recording content, sourced review items, and conversation state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductWorkspace {
    provider_configuration: ProviderConfiguration,
    ble_auto_connect: bool,
    migrations: Vec<MigrationReceipt>,
    purged_bean_file_ids: BTreeSet<u32>,
    revision: u64,
    next_operation: u64,
    records: VersionedRecords,
    items: BTreeMap<String, SourcedItem>,
    ask_session: AskSession,
    ask_scope: SearchScope,
    pending_ask: Option<AskRequest>,
    last_ask_operation: Option<u64>,
}

impl Default for ProductWorkspace {
    fn default() -> Self {
        Self::new()
    }
}

impl ProductWorkspace {
    /// Creates an empty workspace with no examples or invented content.
    #[must_use]
    pub fn new() -> Self {
        Self {
            provider_configuration: ProviderConfiguration::default(),
            ble_auto_connect: true,
            migrations: Vec::new(),
            purged_bean_file_ids: BTreeSet::new(),
            revision: 0,
            next_operation: 1,
            records: VersionedRecords::default(),
            items: BTreeMap::new(),
            ask_session: AskSession::new("product-ask", 0),
            ask_scope: SearchScope::All,
            pending_ask: None,
            last_ask_operation: None,
        }
    }

    /// Whether the host should automatically scan and reconnect to D3200 peripherals.
    #[must_use]
    pub fn ble_auto_connect(&self) -> bool {
        self.ble_auto_connect
    }

    /// Updates durable BLE auto-connect preference.
    pub fn set_ble_auto_connect(&mut self, enabled: bool) {
        if self.ble_auto_connect != enabled {
            self.ble_auto_connect = enabled;
            self.changed();
        }
    }

    /// Current mutation revision.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Immutable recording catalog.
    #[must_use]
    pub fn records(&self) -> &VersionedRecords {
        &self.records
    }

    /// Allocates a process-local monotonic recording mutation version.
    #[must_use]
    pub fn alloc_record_version() -> u64 {
        next_record_version()
    }

    /// Clones non-record workspace state with only the provided recording subset installed.
    #[must_use]
    pub fn fork_with_records(
        &self,
        subset: impl IntoIterator<Item = (RecordId, Arc<ProductRecord>, u64)>,
    ) -> Self {
        let mut records = VersionedRecords::default();
        for (id, record, version) in subset {
            records.insert_arc(id, record, version);
        }
        Self {
            provider_configuration: self.provider_configuration.clone(),
            ble_auto_connect: self.ble_auto_connect,
            migrations: self.migrations.clone(),
            purged_bean_file_ids: self.purged_bean_file_ids.clone(),
            revision: self.revision,
            next_operation: self.next_operation,
            records,
            items: self.items.clone(),
            ask_session: self.ask_session.clone(),
            ask_scope: self.ask_scope.clone(),
            pending_ask: self.pending_ask.clone(),
            last_ask_operation: self.last_ask_operation,
        }
    }

    /// Separates non-record workspace metadata from the owned recording entries.
    #[must_use]
    pub fn split_records(mut self) -> (Self, BTreeMap<RecordId, (Arc<ProductRecord>, u64)>) {
        let records = std::mem::take(&mut self.records);
        (self, records.into_entries())
    }

    /// Returns the process-local mutation version of an existing recording.
    ///
    /// Clones share their current versions until a recording is accessed mutably.
    /// Inserting or restoring a recording assigns a fresh version. Purged and
    /// unknown recordings return `None`. Versions are never persisted.
    #[must_use]
    pub fn record_version(&self, id: &str) -> Option<u64> {
        self.records.version(id)
    }

    /// One immutable recording.
    #[must_use]
    pub fn record(&self, id: &str) -> Option<&ProductRecord> {
        self.records.get(id)
    }

    /// Immutable task/memory catalog.
    #[must_use]
    pub fn items(&self) -> &BTreeMap<String, SourcedItem> {
        &self.items
    }

    /// Resolves exactly the addressed recording and utterance.
    pub fn resolve_source(&self, source: &SourceRef) -> Result<Evidence, ProductError> {
        let record = self
            .records
            .get(&source.record_id)
            .ok_or(ProductError::InvalidSource)?;
        let segment = record
            .aggregate
            .spine
            .get(source.segment_id)
            .ok_or(ProductError::InvalidSource)?;
        Ok(Evidence {
            source: source.clone(),
            title: record.title.clone(),
            quote: segment.text.clone(),
            start_ms: segment.start_ms,
        })
    }

    /// Resolves a source only when its owning recording is live.
    pub fn resolve_live_source(&self, source: &SourceRef) -> Result<Evidence, ProductError> {
        let record = self
            .records
            .get(&source.record_id)
            .ok_or(ProductError::InvalidSource)?;
        record.ensure_live()?;
        self.resolve_source(source)
    }

    /// Creates a review candidate, preserving an existing equivalent candidate and its decision.
    pub fn propose_item(
        &mut self,
        kind: ItemKind,
        text: &str,
        sources: Vec<SourceRef>,
    ) -> Result<String, ProductError> {
        self.propose_with_due(kind, text, sources, None)
    }

    fn propose_with_due(
        &mut self,
        kind: ItemKind,
        text: &str,
        sources: Vec<SourceRef>,
        due: Option<String>,
    ) -> Result<String, ProductError> {
        let clean = nonempty(text)?;
        let sources: Vec<_> = sources
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if sources.is_empty() {
            return Err(ProductError::InvalidSource);
        }
        for source in &sources {
            self.resolve_live_source(source)?;
        }
        if let Some(item) = self
            .items
            .values()
            .find(|item| item.kind == kind && item.text == clean && item.sources == sources)
        {
            return Ok(item.id.clone());
        }
        let id = format!("item-{}", self.operation());
        self.items.insert(
            id.clone(),
            SourcedItem {
                id: id.clone(),
                kind,
                text: clean,
                sources,
                review: ReviewState::Proposed,
                completed: false,
                user_edited: false,
                due: due
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty()),
            },
        );
        self.changed();
        Ok(id)
    }

    /// Applies an explicit review decision without changing the underlying recording.
    pub fn review_item(&mut self, id: &str, decision: ReviewDecision) -> Result<(), ProductError> {
        self.ensure_item_live(id)?;
        let item = self.items.get_mut(id).ok_or(ProductError::UnknownItem)?;
        let review = match decision {
            ReviewDecision::Accept => ReviewState::Accepted,
            ReviewDecision::Dismiss => ReviewState::Dismissed,
            ReviewDecision::Reset => ReviewState::Proposed,
        };
        if item.review != review {
            item.review = review;
            if review != ReviewState::Accepted {
                item.completed = false;
            }
            self.changed();
        }
        Ok(())
    }

    /// Completes or reopens an explicitly accepted task.
    pub fn complete_task(&mut self, id: &str, completed: bool) -> Result<(), ProductError> {
        self.ensure_item_live(id)?;
        let item = self.items.get_mut(id).ok_or(ProductError::UnknownItem)?;
        if item.kind != ItemKind::Task || item.review != ReviewState::Accepted {
            return Err(ProductError::InvalidTransition);
        }
        if item.completed != completed {
            item.completed = completed;
            self.changed();
        }
        Ok(())
    }

    /// Edits a task or memory while retaining its original evidence.
    pub fn edit_item(
        &mut self,
        id: &str,
        text: &str,
        due: Option<String>,
    ) -> Result<(), ProductError> {
        let clean = nonempty(text)?;
        let due = due.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        self.ensure_item_live(id)?;
        let item = self.items.get_mut(id).ok_or(ProductError::UnknownItem)?;
        if item.kind == ItemKind::Memory && due.is_some() {
            return Err(ProductError::InvalidTransition);
        }
        if item.text != clean || item.due != due {
            item.text = clean;
            item.due = due;
            item.user_edited = true;
            self.changed();
        }
        Ok(())
    }

    fn ensure_item_live(&self, id: &str) -> Result<(), ProductError> {
        let item = self.items.get(id).ok_or(ProductError::UnknownItem)?;
        if !item.sources.iter().any(|s| {
            self.records
                .get(&s.record_id)
                .is_some_and(ProductRecord::is_live)
        }) {
            return Err(ProductError::RecordTrashed);
        }
        Ok(())
    }

    /// Searches live records using BM25 over transcript segments and record titles.
    pub fn search(
        &self,
        scope: &SearchScope,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Evidence>, ProductError> {
        self.validate_scope(scope)?;
        let record_id = match scope {
            SearchScope::All => None,
            SearchScope::Record(id) => Some(id.as_str()),
        };
        self.build_search_index(record_id)
            .search_scoped(record_id, query, limit, ScoringMode::default())
            .into_iter()
            .map(|hit| {
                self.resolve_live_source(&SourceRef {
                    record_id: hit.record_id,
                    segment_id: hit.segment_id,
                })
            })
            .collect()
    }

    fn build_search_index(&self, scope: Option<&str>) -> WorkspaceSearchIndex {
        let mut index = WorkspaceSearchIndex::default();
        if let Some(wanted) = scope {
            if let Some(record) = self.records.get(wanted).filter(|record| record.is_live()) {
                index.upsert_spine(wanted, &record.title, &record.aggregate.spine);
            }
            return index;
        }
        for (id, record) in &self.records {
            if record.is_live() {
                index.upsert_spine(id, &record.title, &record.aggregate.spine);
            }
        }
        index
    }

    /// Checks that a record-scoped search addresses an existing live recording.
    pub fn validate_scope(&self, scope: &SearchScope) -> Result<(), ProductError> {
        if let SearchScope::Record(id) = scope {
            let record = self.records.get(id).ok_or(ProductError::UnknownRecord)?;
            record.ensure_live()?;
        }
        Ok(())
    }

    /// Materializes or enriches a live recording from a validated audio-less `.koepack` manifest.
    pub fn apply_portable_pack(
        &mut self,
        id: &str,
        pack: &crate::koepack::MaterialPack,
        fallback_created_at_sec: u64,
    ) -> Result<(), ProductError> {
        let origin = if pack.material.device_file_id.is_some_and(|fid| fid > 0)
            || matches!(pack.material.source.as_str(), "bean" | "device")
        {
            RecordOrigin::Bean
        } else {
            RecordOrigin::ImportedText
        };
        let file_id = pack.material.device_file_id.unwrap_or(0);
        let mode = pack
            .material
            .mode
            .as_deref()
            .and_then(RecordMode::parse)
            .unwrap_or(RecordMode::QuickNote);
        let duration_ms = pack
            .material
            .duration_ms
            .unwrap_or_else(|| pack.segments.iter().map(|s| s.end_ms).max().unwrap_or(0));

        if !self.records.contains_key(id) {
            self.insert_record(
                id.to_string(),
                pack.material.title.clone(),
                origin,
                file_id,
                fallback_created_at_sec,
                duration_ms,
            )?;
            if let (Some(ref run_id), Some(ordinal)) = (
                &pack.material.all_day_run_id,
                pack.material.all_day_ordinal,
            ) {
                self.group_all_day(
                    id,
                    AllDaySegment {
                        run_id: run_id.clone(),
                        ordinal,
                    },
                )?;
            } else if mode == RecordMode::Meeting {
                self.promote_record_to_meeting(id)?;
            } else {
                self.set_record_mode(id, mode)?;
            }
        } else {
            if self.record(id).is_some_and(ProductRecord::is_trashed) {
                return Ok(());
            }
            if self.record(id).is_some_and(ProductRecord::is_archived) {
                return Err(ProductError::RecordArchived);
            }
            let can_adopt_portable_spine = self.record(id).is_some_and(|r| {
                r.aggregate.spine.is_empty()
                    || r.aggregate.spine.iter().all(|s| s.provider == "koepack")
            });
            if can_adopt_portable_spine {
                if let Some(rec) = self.records.get_mut(id) {
                    if matches!(
                        rec.analysis,
                        AnalysisState::Pending {
                            stage: AnalysisStage::Transcribing,
                            ..
                        } | AnalysisState::Failed {
                            stage: None | Some(AnalysisStage::Transcribing),
                            ..
                        } | AnalysisState::Interrupted {
                            stage: None | Some(AnalysisStage::Transcribing),
                            ..
                        }
                    ) {
                        rec.analysis = AnalysisState::Idle;
                        self.changed();
                    }
                }
            }
            let should_rename = self.record(id).is_some_and(|r| {
                let incoming = pack.material.title.trim();
                !incoming.is_empty()
                    && r.title != incoming
                    && (can_adopt_portable_spine || r.title.starts_with("录音 "))
            });
            if should_rename {
                self.rename_record(id, &pack.material.title)?;
            }
            if let (Some(ref run_id), Some(ordinal)) = (
                &pack.material.all_day_run_id,
                pack.material.all_day_ordinal,
            ) {
                if self
                    .record(id)
                    .is_some_and(|r| r.all_day.is_none() && r.mode != RecordMode::Meeting)
                {
                    self.group_all_day(
                        id,
                        AllDaySegment {
                            run_id: run_id.clone(),
                            ordinal,
                        },
                    )?;
                }
            } else if mode == RecordMode::Meeting {
                if self
                    .record(id)
                    .is_some_and(|r| r.mode != RecordMode::Meeting)
                {
                    self.promote_record_to_meeting(id)?;
                }
            } else if self
                .record(id)
                .is_some_and(|r| r.all_day.is_none() && r.mode == RecordMode::QuickNote && r.mode != mode)
            {
                self.set_record_mode(id, mode)?;
            }
        }

        if self.record(id).is_some_and(|r| r.aggregate.spine.is_empty()) {
            if !pack.segments.is_empty() {
                for seg in &pack.segments {
                    let seg_id =
                        self.append_transcript(id, &seg.text, seg.start_ms, seg.end_ms, "koepack")?;
                    if seg.speaker.is_some() {
                        self.import_segment_speaker(
                            &SourceRef {
                                record_id: id.to_string(),
                                segment_id: seg_id,
                            },
                            seg.speaker.as_deref(),
                        )?;
                    }
                }
            } else if let Some(ref mins) = pack.minutes {
                for src in &mins.current.sources {
                    self.append_transcript(id, src.as_str(), 0, 0, "koepack")?;
                }
            }
        } else if !pack.segments.is_empty()
            && self.record(id).is_some_and(|r| {
                r.aggregate.spine.len() == pack.segments.len()
                    && r.aggregate.spine.iter().all(|s| s.provider == "koepack")
            })
        {
            for (idx, seg) in pack.segments.iter().enumerate() {
                if let Some(segment_id) = u32::try_from(idx + 1).ok().and_then(SegmentId::new) {
                    let source_ref = SourceRef {
                        record_id: id.to_string(),
                        segment_id,
                    };
                    let needs_text_edit = self
                        .record(id)
                        .and_then(|r| r.aggregate.spine.get(segment_id))
                        .is_some_and(|existing| existing.text.trim() != seg.text.trim());
                    if needs_text_edit {
                        let _ = self.edit_segment_text(&source_ref, &seg.text)?;
                    }
                    let needs_speaker_edit = self
                        .record(id)
                        .and_then(|r| r.aggregate.spine.get(segment_id))
                        .is_some_and(|existing| existing.speaker != seg.speaker);
                    if needs_speaker_edit {
                        self.import_segment_speaker(&source_ref, seg.speaker.as_deref())?;
                    }
                }
            }
        }

        self.finish_capture(id, duration_ms, &pack.bookmarks_ms)?;

        let spine_matches_pack = self.record(id).is_some_and(|r| {
            let expected: Vec<&str> = if !pack.segments.is_empty() {
                pack.segments.iter().map(|s| s.text.trim()).collect()
            } else if let Some(ref mins) = pack.minutes {
                mins.current.sources.iter().map(|s| s.trim()).collect()
            } else {
                Vec::new()
            };
            !expected.is_empty()
                && r.aggregate.spine.len() == expected.len()
                && r.aggregate
                    .spine
                    .iter()
                    .zip(expected.iter())
                    .all(|(seg, exp)| seg.text.trim() == *exp)
        });

        if spine_matches_pack {
            for &ordinal in &pack.highlighted_ordinals {
                if let Some(segment_id) = SegmentId::new(ordinal) {
                    let resolves = self
                        .record(id)
                        .is_some_and(|r| r.aggregate.spine.get(segment_id).is_some());
                    if resolves {
                        self.add_highlight(SourceRef {
                            record_id: id.to_string(),
                            segment_id,
                        })?;
                    }
                }
            }

            if let Some(ref mins) = pack.minutes {
                let parsed_minutes = match self.record(id) {
                    Some(r)
                        if !r.has_pending_analysis()
                            && !r.aggregate.spine.is_empty()
                            && (r.aggregate.minutes.is_none()
                                || r.is_minutes_stale()
                                || r.aggregate.minutes.as_ref().is_some_and(|existing| {
                                    crate::minutes::encode_meeting_minutes_json(existing)
                                        != mins.current.text
                                })) =>
                    {
                        Some(
                            crate::minutes::parse_meeting_minutes_json(
                                &mins.current.text,
                                &r.aggregate.spine,
                            )
                            .map_err(|_| ProductError::InvalidEvidence)?,
                        )
                    }
                    _ => None,
                };
                if let Some(minutes) = parsed_minutes {
                    let key = self.begin_analysis(id, AnalysisStage::Summarizing)?;
                    self.complete_summary(&key, minutes)?;
                }
            }
        }

        Ok(())
    }

    fn changed(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }
    fn operation(&mut self) -> u64 {
        let id = self.next_operation;
        self.next_operation = self.next_operation.saturating_add(1);
        id
    }
}

fn nonempty(value: &str) -> Result<String, ProductError> {
    let clean = value.trim();
    if clean.is_empty() {
        Err(ProductError::InvalidInput("内容不能为空".to_string()))
    } else {
        Ok(clean.to_string())
    }
}
