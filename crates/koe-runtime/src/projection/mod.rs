mod all_day;
mod live_minutes;
mod mode_workspaces;
mod records;
mod pending;

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap},
    hash::{Hash, Hasher},
    sync::Arc,
};

use crate::capture::{
    ActiveCapture, CaptureSelection, CaptureStudioDto, MicrophoneSnapshotDto, MicrophoneStatus,
    PlaybackSnapshotDto,
};
use crate::command::Page;
use crate::device;
use crate::host::platform::PlatformProfileDto;
use crate::observability::lifecycle::LifecycleSnapshotDto;
use crate::processing::AppUpdateDto;
use crate::projection::live_minutes::{
    SourceView, StructuredMinutesDto, SummarySection, TranscriptLine,
};
use crate::projection::records::RecordWindowFilter;
use crate::speech::{LiveCaptionDto, SpeechSnapshotDto};
use crate::{KoeRuntime, RecordHeader, RecordQuery, KOE_HOST_SNAPSHOT_VERSION};
use koe_client_services::recording_assets;
use koe_engine::context::{AskRole, AskStatus};
use koe_engine::product::{
    provider_catalog, ItemKind, MeetingAudioPolicy, ProductRecord, ProviderCatalog,
    ProviderConfiguration, RecordOrigin, ReviewState, SearchScope, SourceRef, SpeechEngine,
};
use serde::{ser::SerializeSeq, Serialize, Serializer};
use serde_json::{
    value::{to_raw_value, RawValue},
    Value,
};

// A projection can own a row or section once and serialize it into several views.
struct Shared<T>(Arc<T>);

impl<T> Shared<T> {
    fn new(value: T) -> Self {
        Self(Arc::new(value))
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: Serialize> Serialize for Shared<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.as_ref().serialize(serializer)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LiveRecordRowDto<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    display_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bean_offline_note: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    record_stage: Option<&'static str>,
    id: &'a str,
    title: &'a str,
    created_at_epoch_sec: u64,
    duration_ms: u64,
    source: String,
    mode: &'static str,
    project: Option<&'a str>,
    run_id: Option<&'a str>,
    ordinal: Option<u64>,
    status: &'static str,
    segment_count: usize,
    preview: String,
    summary_preview: Option<String>,
    archived: bool,
    can_trash: bool,
    is_transcribing: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReviewCountsDto {
    proposed_task_count: usize,
    proposed_memory_count: usize,
    proposed_action_count: usize,
    active_memory_count: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QwenAsrModelOptionDto {
    id: &'static str,
    note: &'static str,
    badge: Option<&'static str>,
    is_realtime: bool,
    endpoint_label: &'static str,
    path: &'static str,
    non_realtime_warning: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LlmModelOptionDto {
    id: &'static str,
    primary_badge: &'static str,
    primary_badge_recommended: bool,
    meta_badges: &'static [&'static str],
    description: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderCatalogDto {
    qwen_asr_models: Vec<QwenAsrModelOptionDto>,
    doubao_asr_models: Vec<QwenAsrModelOptionDto>,
    deepseek_llm_models: Vec<LlmModelOptionDto>,
    default_qwen_host: &'static str,
    qwen_workspace_host_suffix: &'static str,
    default_deepseek_asr_endpoint: &'static str,
    default_doubao_asr_endpoint: &'static str,
    default_deepseek_chat_endpoint: &'static str,
    default_qwen_asr_model: &'static str,
    default_doubao_asr_model: &'static str,
    default_deepseek_llm_model: &'static str,
}

impl From<&koe_engine::product::QwenAsrModelOption> for QwenAsrModelOptionDto {
    fn from(m: &koe_engine::product::QwenAsrModelOption) -> Self {
        Self {
            id: m.id,
            note: m.note,
            badge: m.badge,
            is_realtime: m.is_realtime,
            endpoint_label: m.endpoint_label,
            path: m.path,
            non_realtime_warning: m.non_realtime_warning,
        }
    }
}

impl ProviderCatalogDto {
    fn from_domain(catalog: ProviderCatalog) -> Self {
        Self {
            qwen_asr_models: catalog
                .qwen_asr_models
                .iter()
                .map(QwenAsrModelOptionDto::from)
                .collect(),
            doubao_asr_models: catalog
                .doubao_asr_models
                .iter()
                .map(QwenAsrModelOptionDto::from)
                .collect(),
            deepseek_llm_models: catalog
                .deepseek_llm_models
                .iter()
                .map(|m| LlmModelOptionDto {
                    id: m.id,
                    primary_badge: m.primary_badge,
                    primary_badge_recommended: m.primary_badge_recommended,
                    meta_badges: m.meta_badges,
                    description: m.description,
                })
                .collect(),
            default_qwen_host: catalog.default_qwen_host,
            qwen_workspace_host_suffix: catalog.qwen_workspace_host_suffix,
            default_deepseek_asr_endpoint: catalog.default_deepseek_asr_endpoint,
            default_doubao_asr_endpoint: catalog.default_doubao_asr_endpoint,
            default_deepseek_chat_endpoint: catalog.default_deepseek_chat_endpoint,
            default_qwen_asr_model: catalog.default_qwen_asr_model,
            default_doubao_asr_model: catalog.default_doubao_asr_model,
            default_deepseek_llm_model: catalog.default_deepseek_llm_model,
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RelatedItemHintDto {
    existing_item_id: String,
    existing_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    existing_due: Option<String>,
    relation: &'static str,
    score_milli: u16,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SourcedItemRowDto<'a> {
    id: &'a str,
    text: &'a str,
    state: &'static str,
    completed: bool,
    due: Option<&'a str>,
    sources: Vec<SourceView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    related_hint: Option<RelatedItemHintDto>,
}

#[derive(Clone, Serialize)]
struct WorkspaceItemDto<'a> {
    kind: &'static str,
    #[serde(flatten)]
    row: Shared<SourcedItemRowDto<'a>>,
}

#[derive(Default)]
struct SourcedItems<'a> {
    tasks: Vec<Shared<SourcedItemRowDto<'a>>>,
    memories: Vec<Shared<SourcedItemRowDto<'a>>>,
    workspace_rows: Vec<WorkspaceItemDto<'a>>,
    by_record: HashMap<&'a str, Vec<usize>>,
}

impl<'a> SourcedItems<'a> {
    fn for_record(&self, id: &str) -> Vec<WorkspaceItemDto<'a>> {
        self.by_record
            .get(id)
            .into_iter()
            .flatten()
            .map(|&index| self.workspace_rows[index].clone())
            .collect()
    }

    fn for_day(
        &self,
        records: &[&RecordHeader],
    ) -> impl Iterator<Item = WorkspaceItemDto<'a>> + '_ {
        // Indices retain workspace item order while merging and deduplicating records' matches.
        let indices: BTreeSet<_> = records
            .iter()
            .filter_map(|record| self.by_record.get(record.id()))
            .flatten()
            .copied()
            .collect();
        indices
            .into_iter()
            .map(|index| self.workspace_rows[index].clone())
    }
}

struct WorkspaceProjection<'a, 'p> {
    records: &'p [&'a RecordHeader],
    window: &'p RecordWindowFilter<'a>,
    items: &'p SourcedItems<'a>,
    live_record_id: Option<&'a str>,
    live_duration_ms: u64,
    microphone: Option<&'p MicrophoneStatus<'a>>,
    capture_selection: &'p CaptureSelection,
}

type MinutesSections = Shared<Vec<SummarySection>>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AskMessageDto<'a> {
    id: &'a str,
    role: &'static str,
    text: &'a str,
    mode: &'static str,
    sources: Vec<SourceView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AskSnapshotDto<'a> {
    scope: &'static str,
    record_id: Option<&'a str>,
    phase: &'static str,
    messages: Vec<AskMessageDto<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderSnapshotDto<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    text_summary_consent: Option<&'static str>,
    meeting_audio_policy: &'static str,
    meeting_audio_policy_error: Option<&'a str>,
    meeting_audio_status: Option<String>,
    configured: bool,
    qwen_configured: bool,
    deepseek_configured: bool,
    doubao_configured: bool,
    asr_configured: bool,
    asr_is_realtime: bool,
    asr_provider: &'static str,
    asr_model: &'a str,
    llm_provider: &'static str,
    model: &'a str,
    enable_thinking: bool,
    qwen_workspace_id: &'a str,
    asr_endpoint: &'a str,
    chat_endpoint: &'a str,
    default_asr_endpoint: String,
    default_chat_endpoint: String,
    catalog: ProviderCatalogDto,
    credential_state: &'static str,
    deepseek_credential_state: &'static str,
    doubao_credential_state: &'static str,
    isolated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TrashRecordRowDto<'a> {
    id: &'a str,
    title: &'a str,
    created_at_epoch_sec: u64,
    duration_ms: u64,
    source: String,
    segment_count: usize,
    preview: String,
    trashed_at_ms: u64,
    expires_at_ms: u64,
    remaining_days: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UndoTrashDto<'a> {
    record_id: &'a str,
    title: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    record_ids: Option<&'a [String]>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SpeakerSummaryDto {
    name: String,
    segment_count: usize,
    first_segment_id: String,
}

#[derive(Serialize)]
struct ImportedSummaryDto<'a> {
    imported: bool,
    title: String,
    text: &'a str,
    sources: [SourceView; 0],
}

struct DetailSummaryDto<'a> {
    imported: Vec<ImportedSummaryDto<'a>>,
    minutes: MinutesSections,
}

impl Serialize for DetailSummaryDto<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.imported.len() + self.minutes.0.len()))?;
        for section in &self.imported {
            seq.serialize_element(section)?;
        }
        for section in self.minutes.0.iter() {
            seq.serialize_element(section)?;
        }
        seq.end()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CaptureSpanDto {
    epoch: u64,
    start_ns: u64,
    sample_offset: u64,
    sample_count: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CaptureLaneDto {
    lane: String,
    audio_path: Option<String>,
    sample_rate: Option<u32>,
    duration_ms: u64,
    interruption: Option<String>,
    timeline: Vec<CaptureSpanDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RecordDetailDto<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    display_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bean_offline_note: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    record_stage: Option<&'static str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    needs_text_summary_consent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_version: Option<u64>,
    id: &'a str,
    title: &'a str,
    created_at_epoch_sec: u64,
    duration_ms: u64,
    source: String,
    mode: &'static str,
    project: Option<&'a str>,
    run_id: Option<&'a str>,
    ordinal: Option<u64>,
    status: &'static str,
    archived: bool,
    segments: Vec<TranscriptLine>,
    speakers: Vec<SpeakerSummaryDto>,
    minutes_stale: bool,
    structured_minutes: Option<StructuredMinutesDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    writing: Option<crate::processing::writing::WritingDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_engine_hint: Option<String>,
    completed_cloud_chunks: usize,
    can_edit_transcript: bool,
    capture_lanes: Vec<CaptureLaneDto>,
    summary: DetailSummaryDto<'a>,
    highlights: Vec<SourceView>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unaligned_marks_ms: Vec<u64>,
    audio_path: Option<String>,
    can_retranscribe: bool,
    is_processing: bool,
    can_trash: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SnapshotDto<'a> {
    platform: PlatformProfileDto<'a>,
    speech: SpeechSnapshotDto<'a>,
    lifecycle: LifecycleSnapshotDto,
    active_capture: Option<ActiveCapture<'a>>,
    microphone: Option<MicrophoneSnapshotDto<'a>>,
    capture: CaptureStudioDto<'a>,
    version: u32,
    generation: u64,
    section: Page,
    can_go_back: bool,
    selected_record_id: Option<&'a str>,
    focus_segment_id: Option<&'a str>,
    #[serde(flatten, serialize_with = "serialize_fragments")]
    fragments: FragmentResult,
    undo_trash: Option<UndoTrashDto<'a>>,
    detail: Option<RecordDetailDto<'a>>,
    ask: AskSnapshotDto<'a>,
    device: device::DeviceDto<'a>,
    dji: device::DjiSnapshotDto,
    live_caption: Option<LiveCaptionDto<'a>>,
    app_update: AppUpdateDto<'a>,
    provider: ProviderSnapshotDto<'a>,
    playback: PlaybackSnapshotDto,
    resume_listening: Option<crate::capture::ResumeListening<'a>>,
    library_backup: crate::workspace::library_backup::BackupDto<'a>,
    inbox_sync: crate::inbox_bridge::InboxSyncDto,
    error: Option<&'a str>,
    notice: Option<&'a str>,
}

// Each field must remain a raw JSON value (not a JSON-encoded string).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectionFragments {
    records: Box<RawValue>,
    record_window: Box<RawValue>,
    record_search: Box<RawValue>,
    pending_queue: Box<RawValue>,
    trash_records: Box<RawValue>,
    tasks: Box<RawValue>,
    memories: Box<RawValue>,
    review_counts: Box<RawValue>,
    workspaces: Box<RawValue>,
}

type TodayAllDayCache = Option<(u64, Option<chrono::NaiveDate>, (usize, u64))>;

#[derive(Default)]
pub(crate) struct ProjectionCache {
    fragments: RefCell<Option<(ProjectionKey, Shared<ProjectionFragments>)>>,
    last_json_len: Cell<usize>,
    today_all_day: RefCell<TodayAllDayCache>,
}

impl ProjectionCache {
    pub(crate) fn serialize_snapshot_json(&self, dto: &SnapshotDto<'_>) -> String {
        let cap = self.last_json_len.get().max(4096);
        let mut buf = Vec::with_capacity(cap + cap / 16);
        if serde_json::to_writer(&mut buf, dto).is_ok() {
            if let Ok(json) = String::from_utf8(buf) {
                self.last_json_len.set(json.len());
                return json;
            }
        }
        "null".to_owned()
    }

    fn fragments_or_init(
        &self,
        revision: u64,
        key: ProjectionKey,
        build: impl FnOnce() -> FragmentResult,
    ) -> FragmentResult {
        if revision != u64::MAX {
            if let Some((old, cached)) = self.fragments.borrow().as_ref() {
                if *old == key {
                    return Ok(cached.clone());
                }
            }
        }
        let fragments = build()?;
        *self.fragments.borrow_mut() = Some((key, fragments.clone()));
        Ok(fragments)
    }

    pub(super) fn today_all_day_or_compute(
        &self,
        revision: u64,
        today: Option<chrono::NaiveDate>,
        compute: impl FnOnce() -> (usize, u64),
    ) -> (usize, u64) {
        if revision != u64::MAX {
            if let Some((rev, date, summary)) = self.today_all_day.borrow().as_ref() {
                if *rev == revision && *date == today {
                    return *summary;
                }
            }
        }
        let summary = compute();
        if revision != u64::MAX {
            *self.today_all_day.borrow_mut() = Some((revision, today, summary));
        }
        summary
    }
}

struct ProjectionHasher(u64, u64);

impl ProjectionHasher {
    const fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325, 0x9e37_79b9_7f4a_7c15)
    }

    fn write_str_val(&mut self, value: &str) {
        value.len().hash(self);
        self.write(value.as_bytes());
    }

    fn write_opt_str(&mut self, value: Option<&str>) {
        match value {
            Some(s) => {
                1u8.hash(self);
                self.write_str_val(s);
            }
            None => 0u8.hash(self),
        }
    }

    const fn digest(self) -> (u64, u64) {
        (self.0, self.1)
    }
}

impl Hasher for ProjectionHasher {
    fn finish(&self) -> u64 {
        self.0 ^ self.1.rotate_left(32)
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut h0 = self.0;
        let mut h1 = self.1;
        for &b in bytes {
            h0 ^= u64::from(b);
            h0 = h0.wrapping_mul(0x0100_0000_01b3);
            h1 = h1.rotate_left(7) ^ u64::from(b);
            h1 = h1.wrapping_mul(0x9e37_79b1_85eb_ca87);
        }
        self.0 = h0;
        self.1 = h1;
    }
}

#[derive(PartialEq, Eq)]
struct ProjectionKey {
    revision: u64,
    now_is_zero: bool,
    tz_offset_secs: Option<i32>,
    effective_tz_offset_secs: i32,
    local_date: Option<chrono::NaiveDate>,
    record_window_days: Option<u32>,
    in_window_count: Option<usize>,
    record_search_limit: usize,
    live_duration_ms: u64,
    is_quitting: bool,
    requires_reopen: bool,
    text_provider_configured: bool,
    platform_kind: &'static str,
    cap_active_tag: &'static str,
    active_capture_mode_tag: Option<crate::command::CaptureMode>,
    daily_rollup_revision: u64,
    bean_pending: bool,
    ble_connection_phase: u8,
    ble_transfer_phase: u8,
    ble_quiet_draining: bool,
    ble_awaiting_stop: bool,
    ble_recording_active: bool,
    ble_realtime_paused: bool,
    ble_connected: bool,
    ble_busy: bool,
    can_release_to_phone: bool,
    dji_connected: bool,
    dji_audio_ready: bool,
    dji_has_charging_tx: bool,
    dji_ready: bool,
    dji_case_has_volumes: bool,
    dji_case_importing: bool,
    dji_verified_local_count: usize,
    selection_can_start: bool,
    dynamic_fingerprint: (u64, u64),
}

type FragmentResult = Result<Shared<ProjectionFragments>, serde_json::Error>;

fn serialize_fragments<S: Serializer>(value: &FragmentResult, serializer: S) -> Result<S::Ok, S::Error> {
    value.as_ref().map_err(serde::ser::Error::custom)?.serialize(serializer)
}

fn serialize_value<T: Serialize>(value: T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

impl KoeRuntime {
    pub(crate) fn sorted_records(&self) -> Vec<&RecordHeader> {
        let mut records = self.store.query_headers(RecordQuery::All);
        records.sort_by(|a, b| {
            b.created_at_epoch_sec()
                .cmp(&a.created_at_epoch_sec())
                .then_with(|| b.id().cmp(a.id()))
        });
        records
    }

    pub(super) fn live_record_row_dto<'a>(
        &self,
        record: &'a RecordHeader,
        live_record_id: Option<&str>,
        live_duration_ms: u64,
    ) -> LiveRecordRowDto<'a> {
        let is_live = Some(record.id()) == live_record_id;
        let duration_ms = if is_live {
            record.duration_ms().max(live_duration_ms)
        } else {
            record.duration_ms()
        };
        let preview = (record.segment_count() > 0)
            .then(|| {
                if is_live {
                    record.last_segment_preview()
                } else {
                    record.first_segment_preview()
                }
            })
            .or_else(|| self.speech.record_status(record.id()).draft)
            .map(|text| text.chars().take(100).collect::<String>())
            .unwrap_or_default();
        LiveRecordRowDto {
            display_title: self.display_title(record),
            bean_offline_note: self.bean_offline_note(record),
            record_stage: self.record_stage(record),
            id: record.id(),
            title: record.title(),
            created_at_epoch_sec: record.created_at_epoch_sec(),
            duration_ms,
            source: self.record_source_label(record),
            mode: record.mode().as_str(),
            project: record.project(),
            run_id: record.all_day_run_id(),
            ordinal: record.all_day_ordinal(),
            status: self.record_status(record),
            segment_count: record.segment_count(),
            preview,
            summary_preview: self
                .current_minutes_summary(record)
                .and_then(|summary| records::summary_preview(record.title(), &summary)),
            archived: record.is_archived(),
            can_trash: self.record_can_trash(record),
            is_transcribing: self.is_record_transcribing(record),
        }
    }

    pub(crate) fn is_record_transcribing(&self, record: &RecordHeader) -> bool {
        record.is_transcribing() || self.has_active_local_opus_window(record)
    }

    fn has_active_local_opus_window(&self, record: &RecordHeader) -> bool {
        self.processing.has_pending_local_opus_window(record.id())
            && !record.is_transcription_interrupted_or_failed()
    }

    fn record_can_trash(&self, record: &RecordHeader) -> bool {
        !record.is_archived()
            && !self.is_quitting()
            && !self.store.requires_reopen()
            && self.ensure_record_deletable(record.id()).is_ok()
    }

    pub(crate) fn live_record_row_json(
        &self,
        record: &RecordHeader,
        live_record_id: Option<&str>,
        live_duration_ms: u64,
    ) -> Value {
        serialize_value(self.live_record_row_dto(record, live_record_id, live_duration_ms))
    }

    fn sourced_items(&self) -> SourcedItems<'_> {
        let visible: Vec<_> = self
            .store
            .state()
            .items
            .values()
            .filter_map(|item| {
                let sources: Vec<_> = item
                    .sources
                    .iter()
                    .filter_map(|s| self.source_view(&s.record_id, s.segment_id))
                    .collect();
                (!sources.is_empty()).then_some((item, sources))
            })
            .collect();
        let mut hints = if std::env::var_os("KOE_NO_ITEM_DEDUP_HINTS").is_none()
            && visible
                .iter()
                .any(|(i, _)| i.review == ReviewState::Proposed && !i.completed)
        {
            let snapshot: Vec<_> = visible.iter().map(|(i, _)| (*i).clone()).collect();
            koe_engine::product::build_related_item_hints(&snapshot)
        } else {
            std::collections::BTreeMap::new()
        };
        let mut projected = SourcedItems::default();
        for (item, sources) in visible {
            let state = match item.review {
                ReviewState::Proposed => "proposed",
                ReviewState::Accepted => "accepted",
                ReviewState::Dismissed => "dismissed",
            };
            let related_hint = hints.remove(&item.id).map(|h| RelatedItemHintDto {
                existing_item_id: h.existing_item_id,
                existing_text: h.existing_text,
                existing_due: h.existing_due,
                relation: match h.relation {
                    koe_engine::product::ItemRelation::PossibleDuplicate => "possible_duplicate",
                    koe_engine::product::ItemRelation::PossibleUpdate => "possible_update",
                },
                score_milli: h.score_milli,
            });
            let row = Shared::new(SourcedItemRowDto {
                id: &item.id,
                text: &item.text,
                state,
                completed: item.completed,
                due: item.due.as_deref(),
                sources,
                related_hint,
            });
            let (rows, kind) = match item.kind {
                ItemKind::Task => (&mut projected.tasks, "task"),
                ItemKind::Memory => (&mut projected.memories, "memory"),
            };
            rows.push(row.clone());
            if item.review != ReviewState::Dismissed {
                let index = projected.workspace_rows.len();
                projected
                    .workspace_rows
                    .push(WorkspaceItemDto { kind, row });
                // Membership uses the original references even if a particular source no longer resolves.
                for source in &item.sources {
                    let indices = projected
                        .by_record
                        .entry(source.record_id.as_str())
                        .or_default();
                    if indices.last() != Some(&index) {
                        indices.push(index);
                    }
                }
            }
        }
        projected
    }

    pub(crate) fn tasks_and_memories_json(&self) -> (Vec<Value>, Vec<Value>) {
        let items = self.sourced_items();
        (
            items.tasks.into_iter().map(serialize_value).collect(),
            items.memories.into_iter().map(serialize_value).collect(),
        )
    }

    pub(crate) fn ask_phase(&self) -> &'static str {
        let ask = self.store.state().ask_session;
        if ask.in_flight {
            "pending"
        } else if ask
            .messages
            .last()
            .is_some_and(|m| m.status == AskStatus::Failed)
        {
            "failed"
        } else if ask.messages.is_empty() {
            "idle"
        } else {
            "ready"
        }
    }

    fn ask_dto(&self) -> AskSnapshotDto<'_> {
        let state = self.store.state();
        let ask = state.ask_session;
        let messages: Vec<_> = ask
            .messages
            .iter()
            .map(|m| {
                let sources: Vec<_> = m
                    .sources
                    .iter()
                    .filter_map(|line| {
                        self.source_view(&line.source.recording_key, line.source.segment_id)
                    })
                    .collect();
                AskMessageDto {
                    id: &m.id,
                    role: if m.role == AskRole::User {
                        "user"
                    } else {
                        "assistant"
                    },
                    text: &m.text,
                    mode: if m.notice { "retrieval" } else { "answer" },
                    sources,
                }
            })
            .collect();
        let (scope, record_id) = match state.ask_scope {
            SearchScope::All => ("all", None),
            SearchScope::Record(id) => ("record", Some(id.as_str())),
        };
        AskSnapshotDto {
            scope,
            record_id,
            phase: self.ask_phase(),
            messages,
        }
    }

    pub(crate) fn ask_json(&self) -> Value {
        serialize_value(self.ask_dto())
    }

    fn provider_dto(&self) -> ProviderSnapshotDto<'_> {
        let config = self.store.state().provider;
        let proc_view = self.processing.view(&self.store);
        use koe_engine::product::TextSummaryConsent;
        ProviderSnapshotDto {
            text_summary_consent: match config.text_summary_consent {
                TextSummaryConsent::Unset if !self.is_ios() => None,
                TextSummaryConsent::Unset | TextSummaryConsent::Ask => Some("ask"),
                TextSummaryConsent::Allowed => Some("allowed"),
                TextSummaryConsent::LocalOnly => Some("local_only"),
            },
            meeting_audio_policy: config.meeting_audio_policy.as_str(),
            meeting_audio_policy_error: proc_view.audio_policy_error,
            meeting_audio_status: if config.meeting_audio_policy == MeetingAudioPolicy::LocalOnly {
                Some("音频只保存在本机；云端语音上传已关闭。".to_string())
            } else {
                self.ensure_meeting_audio_upload().err()
            },
            configured: proc_view.text_provider_configured,
            qwen_configured: proc_view.qwen_ready,
            deepseek_configured: proc_view.deepseek_ready,
            doubao_configured: proc_view.doubao_ready,
            asr_configured: proc_view.cloud_asr_configured,
            asr_is_realtime: config.is_realtime_cloud_asr(),
            asr_provider: config.asr_provider.as_str(),
            asr_model: &config.asr_model,
            llm_provider: config.llm_provider.as_str(),
            model: &config.model,
            enable_thinking: config.enable_thinking,
            qwen_workspace_id: &config.qwen_workspace_id,
            asr_endpoint: &config.asr_endpoint,
            chat_endpoint: &config.chat_endpoint,
            default_asr_endpoint: ProviderConfiguration::default_asr_endpoint(
                config.asr_provider,
                &config.asr_model,
                &config.qwen_workspace_id,
            ),
            default_chat_endpoint: ProviderConfiguration::default_chat_endpoint(
                config.llm_provider,
            ),
            catalog: ProviderCatalogDto::from_domain(provider_catalog()),
            credential_state: proc_view.credential_state,
            deepseek_credential_state: proc_view.deepseek_credential_state,
            doubao_credential_state: proc_view.doubao_credential_state,
            isolated: proc_view.credentials_isolated,
        }
    }

    pub(crate) fn provider_json(&self) -> Value {
        serialize_value(self.provider_dto())
    }

    fn projection_key(
        &self,
        now: u64,
        live: (Option<&str>, u64),
        dev: &device::DeviceView<'_>,
        mic: Option<&MicrophoneStatus>,
        selection: &CaptureSelection,
    ) -> ProjectionKey {
        let store_state = self.store.state();
        let cap = self.capture.view();
        let dji_ready = dev.dji_audio_ready && cap.dji_audio_input_id.is_some();
        let bean_pending = cap.bean_single_shot_mode.is_some()
            && self
                .capture
                .bean_capture_pending(&self.root, &self.store, &self.device);
        let dji_verified_local_count = self.device.dji_verified_local_count();
        let in_window_count = self.window_in_range_count(now);

        let mut h = ProjectionHasher::new();
        h.write_str_val(self.selection.record_search_query());
        h.write_opt_str(self.selection.pending_id.as_deref());
        h.write_opt_str(self.selection.location.record.as_deref());
        h.write_opt_str(self.selection.playback.record.as_deref());
        h.write_opt_str(self.selection.selected_quick_note_record.as_deref());
        h.write_opt_str(self.selection.selected_live_minutes_record.as_deref());
        h.write_opt_str(live.0);
        match &store_state.ask_scope {
            koe_engine::product::SearchScope::Record(id) => {
                1u8.hash(&mut h);
                h.write_str_val(id);
            }
            _ => 0u8.hash(&mut h),
        }
        h.write_opt_str(cap.active_mic_record_id);
        h.write_opt_str(cap.dji_quicknote_record_id);
        h.write_opt_str(cap.first_active_bean_record_id);
        self.capture.hash_active_capture_ids(&mut h);
        self.speech.hash_session_ids(&mut h);
        h.write_opt_str(self.selection.selected_all_day_date.as_deref());
        self.is_ios().hash(&mut h);
        h.write_str_val(&self.platform.host_display_name);
        self.capture.hash_projection_key(mic, &mut h);
        self.speech.hash_session_summaries(&mut h);
        self.device.hash_projection_in_flight(&mut h);
        let daily_rollup_revision = self.processing.hash_projection_busy(&mut h);
        h.write_opt_str(dev.ble_device_name);
        h.write_opt_str(dev.dji_online_tx_summary.as_deref());
        h.write_opt_str(dev.dji_case_picker_summary.0.as_deref());
        h.write_opt_str(dev.dji_case_picker_summary.1.as_deref());
        h.write_str_val(&selection.source);
        h.write_str_val(&selection.label);
        h.write_str_val(&selection.badge);
        h.write_opt_str(selection.active_source.as_deref());
        if store_state.has_trashed_records {
            1u8.hash(&mut h);
            let trashed = self.store.query_headers(RecordQuery::Trashed);
            trashed.len().hash(&mut h);
            for r in trashed {
                trash_remaining_days(r, now).hash(&mut h);
            }
        } else {
            0u8.hash(&mut h);
        }

        ProjectionKey {
            revision: store_state.revision,
            now_is_zero: now == 0,
            tz_offset_secs: self.env.tz_offset_secs(),
            effective_tz_offset_secs: self.env.effective_tz_offset_secs(),
            local_date: self.local_date(now),
            record_window_days: self.selection.record_window_days(),
            in_window_count,
            record_search_limit: self.selection.record_search_limit(),
            live_duration_ms: live.1,
            is_quitting: self.is_quitting(),
            requires_reopen: self.store.requires_reopen(),
            text_provider_configured: self.text_provider_configured(),
            platform_kind: self.platform.kind.as_str(),
            cap_active_tag: cap.active_tag,
            active_capture_mode_tag: self.active_capture_mode_tag(),
            daily_rollup_revision,
            bean_pending,
            ble_connection_phase: dev.ble_connection_phase as u8,
            ble_transfer_phase: dev.ble_transfer_phase as u8,
            ble_quiet_draining: dev.ble_quiet_draining,
            ble_awaiting_stop: dev.ble_awaiting_stop,
            ble_recording_active: dev.ble_recording_active,
            ble_realtime_paused: dev.ble_realtime_paused,
            ble_connected: dev.ble_connected,
            ble_busy: dev.ble_busy,
            can_release_to_phone: self.can_release_to_phone(),
            dji_connected: dev.dji_connected,
            dji_audio_ready: dev.dji_audio_ready,
            dji_has_charging_tx: dev.dji_has_charging_tx,
            dji_ready,
            dji_case_has_volumes: dev.dji_case_has_volumes,
            dji_case_importing: dev.dji_case_importing,
            dji_verified_local_count,
            selection_can_start: selection.can_start,
            dynamic_fingerprint: h.digest(),
        }
    }

    fn projection_fragments(
        &self,
        now: u64,
        (live_record_id, live_duration_ms): (Option<&str>, u64),
        dev: &device::DeviceView<'_>,
        microphone: Option<&MicrophoneStatus>,
        capture_selection: &CaptureSelection,
    ) -> FragmentResult {
        let key = self.projection_key(now, (live_record_id, live_duration_ms), dev, microphone, capture_selection);
        self.projection_cache
            .fragments_or_init(self.store.state().revision, key, || {
                let _ = self.store.load_all_minutes_summaries();
                let mut entries: Vec<_> = self.live_entries().collect();
                entries.sort_by_cached_key(|r| std::cmp::Reverse((self.entry_created_at(r), r.id())));
                let window = self.build_record_window_filter(now, live_record_id);
                let (rows, record_window, record_search) =
                    self.project_records_and_search(&entries, &window, live_record_id, live_duration_ms);
                let mut trashed_records = self.store.query_headers(RecordQuery::Trashed);
                trashed_records.sort_by(|a, b| {
                    b.retention()
                        .trashed_at_ms()
                        .cmp(&a.retention().trashed_at_ms())
                        .then_with(|| b.created_at_epoch_sec().cmp(&a.created_at_epoch_sec()))
                        .then_with(|| a.id().cmp(b.id()))
                });
                let trash_rows: Vec<_> = trashed_records
                    .iter()
                    .filter_map(|record| {
                        let trashed_at_ms = record.retention().trashed_at_ms()?;
                        let expires_at_ms = record.retention().expires_at_ms()?;
                        let remaining_days = trash_remaining_days(record, now)?;
                        let preview = if record.segment_count() > 0 {
                            record.first_segment_preview().chars().take(100).collect()
                        } else {
                            String::new()
                        };
                        Some(TrashRecordRowDto {
                            id: record.id(),
                            title: record.title(),
                            created_at_epoch_sec: record.created_at_epoch_sec(),
                            duration_ms: record.duration_ms(),
                            source: self.record_source_label(record),
                            segment_count: record.segment_count(),
                            preview,
                            trashed_at_ms,
                            expires_at_ms,
                            remaining_days,
                        })
                    })
                    .collect();
                let items = self.sourced_items();
                let proposed_task_count = items
                    .tasks
                    .iter()
                    .filter(|t| t.0.state == "proposed")
                    .count();
                let proposed_memory_count = items
                    .memories
                    .iter()
                    .filter(|m| m.0.state == "proposed")
                    .count();
                let active_memory_count = items
                    .memories
                    .iter()
                    .filter(|m| m.0.state != "dismissed")
                    .count();
                let review_counts = ReviewCountsDto {
                    proposed_task_count,
                    proposed_memory_count,
                    proposed_action_count: proposed_task_count + proposed_memory_count,
                    active_memory_count,
                };
                let workspaces = self.mode_workspaces_dto(
                    now,
                    &WorkspaceProjection {
                        records: &entries,
                        window: &window,
                        items: &items,
                        live_record_id,
                        live_duration_ms,
                        microphone,
                        capture_selection,
                    },
                );
                Ok(Shared::new(ProjectionFragments {
                    records: to_raw_value(&rows)?,
                    record_window: to_raw_value(&record_window)?,
                    record_search: to_raw_value(&record_search)?,
                    pending_queue: to_raw_value(&self.pending_queue(&entries))?,
                    trash_records: to_raw_value(&trash_rows)?,
                    tasks: to_raw_value(&items.tasks)?,
                    memories: to_raw_value(&items.memories)?,
                    review_counts: to_raw_value(&review_counts)?,
                    workspaces: to_raw_value(&workspaces)?,
                }))
            })
    }

    pub(crate) fn project_dto(&self, now: u64) -> SnapshotDto<'_> {
        let (live_record_id, live_duration_ms) = self.live_bean_capture_progress();
        let now = if now > 0 { now } else { self.last_now_sec };
        let dev = self.device.view();
        let microphone = self
            .capture
            .microphone_status(&dev.dji_display_name, &self.platform);
        let capture_selection = self.capture_selection();
        let fragments = self.projection_fragments(
            now,
            (live_record_id, live_duration_ms),
            &dev,
            microphone.as_ref(),
            &capture_selection,
        );
        let undo_trash = self.undo_trash.as_ref().map(|b| UndoTrashDto {
            record_id: &b.record_id,
            title: &b.title,
            record_ids: (b.record_ids.len() > 1).then_some(b.record_ids.as_slice()),
        });
        let detail = self
            .selection
            .location
            .record
            .as_deref()
            .and_then(|id| self.store.record_header(id))
            .filter(|r| r.is_live())
            .and_then(|header| {
                let record = self.store.record(header.id())?;
                Some(self.detail_dto(header, &record, live_record_id, live_duration_ms, true))
            });
        let (device, dji) =
            self.device
                .snapshot_dtos(self, live_record_id, live_duration_ms);
        let can_control = !self.is_quitting() && !self.store.requires_reopen();
        SnapshotDto {
            platform: self.platform.to_dto(),
            speech: self.speech_dto(),
            lifecycle: self.lifecycle_dto(),
            active_capture: self.capture.active_capture_dto(
                microphone.as_ref(),
                live_duration_ms,
                &dev,
                &self.platform,
                can_control,
                self.drain_error.as_deref(),
            ),
            microphone: self.capture.microphone_dto(microphone.as_ref()),
            capture: self
                .capture
                .studio_dto(capture_selection, &self.platform, &self.root),
            version: KOE_HOST_SNAPSHOT_VERSION,
            generation: self.generation,
            section: self.selection.location.page,
            can_go_back: !self.selection.back.is_empty(),
            selected_record_id: self.selection.location.record.as_deref(),
            focus_segment_id: self.selection.location.segment.as_deref(),
            fragments,
            undo_trash,
            detail,
            ask: self.ask_dto(),
            device,
            dji,
            live_caption: self.live_caption_dto(),
            app_update: self.app_update_dto(),
            provider: self.provider_dto(),
            playback: self.playback_dto(),
            resume_listening: self.resume_listening_dto(),
            library_backup: self.library_backup.dto(),
            inbox_sync: self.inbox_sync_dto(now),
            error: self.error_str(),
            notice: self.notice.as_deref(),
        }
    }

    fn reading_input_version(
        &self,
        header: &RecordHeader,
        whole_entry: bool,
        record: Option<&ProductRecord>,
    ) -> Option<u64> {
        if let Some(id) = self.store.voice_note_entry_id(header.id()).filter(|_| whole_entry) {
            return self.store.voice_note_input_version(id).ok().flatten();
        }
        record
            .filter(|record| record.mode == koe_engine::product::RecordMode::Meeting || !record.aggregate.bookmarks.is_empty())
            .map(|record| record.content_revision)
    }

    fn entry_reading(
        &self,
        header: &RecordHeader,
        record: &ProductRecord,
    ) -> Option<(ProductRecord, koe_client_services::product_store::VoiceNoteRead)> {
        if !self.uses_voice_note_edition(header) {
            return None;
        }
        let id = self.entry_id(header.id());
        let read = self.store.voice_note_read(id).ok()??;
        let mut whole = record.clone();
        whole.aggregate = read.aggregate.clone();
        whole.aggregate.minutes = self.store.voice_note_edition(id).ok().flatten();
        whole.highlighted_segments.clear();
        for member in &read.members.members {
            let local = self.store.record(&member.record_id)?;
            for &segment_id in &local.highlighted_segments {
                let source = koe_engine::product::SourceRef {
                    record_id: member.record_id.clone(),
                    segment_id,
                };
                if let Some(id) = read.segment_id(&source) {
                    whole.highlighted_segments.insert(id);
                }
            }
        }
        Some((whole, read))
    }

    fn reading_transcript(
        &self,
        header: &RecordHeader,
        record: &ProductRecord,
        read: Option<&koe_client_services::product_store::VoiceNoteRead>,
    ) -> (Vec<TranscriptLine>, Vec<u64>) {
        let aggregate = &record.aggregate;
        // Timing survives a text-only restore. Check each physical file once, independent
        // of which file is selected in the player.
        let playable: BTreeSet<_> = read
            .into_iter()
            .flat_map(|r| r.members.members.iter().map(|m| m.record_id.as_str()))
            .chain(read.is_none().then_some(header.id()))
            .filter(|id| self.has_playback_audio(id))
            .collect();
        let mut lines: Vec<_> = aggregate
            .spine
            .iter()
            .map(|line| TranscriptLine::from_reading(line, read, record, &playable))
            .collect();
        // The note ledger preserves repeated taps. Aggregate bookmarks can be deduplicated.
        let marks = self
            .store
            .voice_note_for_record(header.id())
            .map_or(&aggregate.bookmarks, |note| &note.marks_ms);
        if read.is_none() && self.is_partial_record(header) {
            // Local timestamps cannot locate a mark on a missing whole-note timeline.
            return (lines, marks.clone());
        }
        let mut unaligned = Vec::new();
        for &ms in marks {
            // Match open_voice_source exactly: a cut belongs to the following sentence.
            let index = aggregate
                .spine
                .iter()
                .position(|line| line.start_ms <= ms && ms < line.end_ms);
            if let Some(index) = index {
                lines[index].marks_ms.push(ms);
            } else {
                unaligned.push(ms);
            }
        }
        (lines, unaligned)
    }

    fn detail_dto<'a>(
        &'a self,
        header: &'a RecordHeader,
        record: &ProductRecord,
        live_record_id: Option<&str>,
        live_duration_ms: u64,
        whole_entry: bool,
    ) -> RecordDetailDto<'a> {
        let reading = whole_entry
            .then(|| self.entry_reading(header, record))
            .flatten();
        let read = reading.as_ref().map(|(_, read)| read);
        let record = reading.as_ref().map_or(record, |(whole, _)| whole);
        let aggregate = &record.aggregate;
        let minutes_stale = read.is_none() && header.is_minutes_stale();
        let (structured_minutes, minutes) = if minutes_stale
            || (whole_entry && read.is_none() && self.uses_voice_note_edition(header))
        {
            (None, Shared::new(Vec::new()))
        } else {
            (
                StructuredMinutesDto::from_current(record, read.is_some()).ok(),
                Shared::new(self.reading_sections(record, read)),
            )
        };
        let duration_ms = if let Some(read) = read {
            read.members.source_duration_ms
        } else if Some(header.id()) == live_record_id {
            header.duration_ms().max(live_duration_ms)
        } else {
            header.duration_ms()
        };
        let (segments, unaligned_marks_ms) = self.reading_transcript(header, record, read);
        let speakers: Vec<_> = record
            .distinct_speakers()
            .into_iter()
            .map(|sp| SpeakerSummaryDto {
                name: sp.name,
                segment_count: sp.segment_count,
                first_segment_id: sp.first_segment_id.to_string(),
            })
            .collect();
        let imported = self
            .store
            .state()
            .migrations
            .iter()
            .flat_map(|migration| &migration.summaries)
            .filter(|summary| summary.record_id == header.id())
            .map(|summary| ImportedSummaryDto {
                imported: true,
                title: format!("旧版纪要（未验证来源） {}", summary.slot),
                text: &summary.text,
                sources: [],
            })
            .collect();
        let highlights = aggregate
            .spine
            .iter()
            .zip(&segments)
            .filter(|(line, view)| {
                !view.marks_ms.is_empty() || record.highlighted_segments.contains(&line.id)
            })
            .filter_map(|(line, view)| {
                let mut source = self.reading_source(header.id(), line.id, read)?;
                source.marks_ms.clone_from(&view.marks_ms);
                Some(source)
            })
            .collect();
        let audio = recording_assets::audio_path(&self.root, header.id())
            .ok()
            .filter(|p| p.exists())
            .or_else(|| {
                recording_assets::opus_path(&self.root, header.id())
                    .ok()
                    .filter(|p| p.is_file())
            });
        let capture_lanes: Vec<_> = record
            .capture_lanes
            .iter()
            .map(|l| {
                let path = l
                    .asset_id
                    .as_ref()
                    .and_then(|id| recording_assets::audio_path(&self.root, id).ok())
                    .filter(|p| p.is_file());
                CaptureLaneDto {
                    lane: l.lane.clone(),
                    audio_path: path.map(|p| p.to_string_lossy().into_owned()),
                    sample_rate: l.sample_rate,
                    duration_ms: l.duration_ms,
                    interruption: l.interruption.clone(),
                    timeline: l
                        .timeline
                        .iter()
                        .map(|s| CaptureSpanDto {
                            epoch: s.epoch,
                            start_ns: s.start_ns,
                            sample_offset: s.sample_offset,
                            sample_count: s.sample_count,
                        })
                        .collect(),
                }
            })
            .collect();
        let has_pending_local_window = self.has_active_local_opus_window(header);
        let checking_original = self.checking_bean_original(header);
        let can_retranscribe = self.has_transcription_audio(header)
            && !checking_original
            && !has_pending_local_window
            && (header.is_analysis_failed()
                || header.is_analysis_interrupted()
                || header.is_analysis_no_speech()
                || (header.is_analysis_idle() && header.next_track_window_ms().is_some()));
        let record_stage = self.record_stage(header);
        RecordDetailDto {
            display_title: self.display_title(header),
            bean_offline_note: self.bean_offline_note(header),
            record_stage,
            needs_text_summary_consent: record_stage == Some("needs_consent"),
            input_version: self.reading_input_version(header, whole_entry, Some(record)),
            id: header.id(),
            title: header.title(),
            created_at_epoch_sec: header.created_at_epoch_sec(),
            duration_ms,
            source: self.record_source_label(header),
            mode: header.mode().as_str(),
            project: header.project(),
            run_id: header.all_day_run_id(),
            ordinal: header.all_day_ordinal(),
            status: self.record_status(header),
            archived: header.is_archived(),
            segments,
            speakers,
            minutes_stale,
            structured_minutes,
            writing: self.writing_dto(record, read.is_some(), minutes_stale),
            retry_engine_hint: can_retranscribe
                .then(|| self.retry_engine_hint(header))
                .flatten(),
            completed_cloud_chunks: if header.is_transcription_interrupted_or_failed() {
                crate::processing::cloud_asr::completed_chunks(&self.root, header.id())
            } else {
                0
            },
            can_edit_transcript: self.can_edit_record(header.id()),
            capture_lanes,
            summary: DetailSummaryDto { imported, minutes },
            highlights,
            unaligned_marks_ms,
            audio_path: audio.map(|p| p.to_string_lossy().to_string()),
            can_retranscribe,
            is_processing: checking_original || header.is_analysis_pending() || has_pending_local_window,
            can_trash: self.record_can_trash(header),
        }
    }

    fn retry_engine_hint(&self, header: &RecordHeader) -> Option<String> {
        let action = match self.retry_engine_override(header)? {
            SpeechEngine::Cloud => {
                if let Err(blocked) = self.ensure_meeting_audio_upload() {
                    return Some(blocked);
                }
                if !self.cloud_asr_configured() {
                    return Some(
                        "原来的本机引擎在此设备不可用。请先在设置中配置云端语音识别。".into(),
                    );
                }
                "重试会上传原音到云端，可能计费。"
            }
            _ => "重试会使用所选的本机语音识别。",
        };
        let mut hint = format!("原来的本机引擎在此设备不可用。{action}");
        if header.segment_count() > 0 {
            hint.push_str("结果将存到新副本。");
        }
        Some(hint)
    }

    fn checking_bean_original(&self, record: &RecordHeader) -> bool {
        record.duration_ms() > 0
            && record.is_analysis_no_speech()
            && self.device.awaiting_bean_original(&self.store, record.id())
    }

    fn bean_offline_note(&self, record: &RecordHeader) -> Option<bool> {
        if !self.is_ios() || record.origin() != RecordOrigin::Bean {
            return None;
        }
        let offline = if record.is_all_day_grouped() {
            device::DeviceHub::is_offline_bean_all_day_segment(record)
                && self
                    .store
                    .voice_note_for_record(record.id())
                    .is_some_and(|note| {
                        device::DeviceHub::is_offline_bean_batch(&note.batch_id, record.file_id())
                    })
        } else {
            record.id().starts_with("bean-")
                || self
                    .store
                    .voice_note_for_record(record.id())
                    .is_some_and(|note| {
                        device::DeviceHub::is_offline_bean_batch(&note.batch_id, record.file_id())
                    })
        };
        offline.then_some(true)
    }

    fn display_title(&self, record: &RecordHeader) -> Option<String> {
        if self.bean_offline_note(record).is_some() && record.title().starts_with("录音 ") {
            self.env.bean_title(record.file_id())
        } else {
            None
        }
    }

    pub(crate) fn record_stage(&self, record: &RecordHeader) -> Option<&'static str> {
        if !self.is_ios() {
            return None;
        }
        let entry = self
            .store
            .record_header(self.entry_id(record.id()))
            .unwrap_or(record);
        let note = self.store.voice_note_for_record(entry.id());
        let mut pending = false;
        let mut failed = false;
        let mut has_text = false;
        for part in note
            .into_iter()
            .flat_map(|n| &n.members)
            .filter_map(|m| self.store.record_header(&m.record_id))
            .chain(note.is_none().then_some(entry))
        {
            if part.is_transcribing_pending() || self.has_active_local_opus_window(part) {
                return Some("transcribing");
            }
            if part.is_summarizing_pending() || self.processing.has_pending_summary(part.id()) {
                return Some("summarizing");
            }
            failed |= part.is_analysis_failed() || part.is_analysis_interrupted();
            pending |= !part.is_analysis_no_speech()
                && (part.segment_count() == 0 || part.next_track_window_ms().is_some());
            has_text |= part.segment_count() > 0;
        }
        Some(if failed {
            "failed"
        } else if pending {
            "pending_transcribe"
        } else if !has_text {
            "no_speech"
        } else if self.needs_text_summary_consent(entry.id())
            && !self.has_summary_review(entry)
            && self.current_minutes_summary(entry).is_none()
        {
            "needs_consent"
        } else {
            "ready"
        })
    }

    pub(crate) fn record_status(&self, record: &RecordHeader) -> &'static str {
        if self.checking_bean_original(record) {
            "核对原音中"
        } else if record.is_transcribing_pending() || self.has_active_local_opus_window(record) {
            "转写中"
        } else if record.is_summarizing_pending() {
            "整理中"
        } else if record.is_analysis_failed() {
            "处理失败"
        } else if record.is_analysis_interrupted() {
            "处理已中断"
        } else if record.is_analysis_no_speech() {
            "无语音"
        } else if record.has_interrupted_capture_lane() {
            "采集不完整"
        } else if record.segment_count() == 0
            && record.origin() == RecordOrigin::ImportedAudio
            && self.device.dji_recording_source(record.id()).is_some()
            && !self.processing.is_auto_transcribe_queued(record.id())
            && self.record_speech_engine(record.id()) == SpeechEngine::Cloud
        {
            "待手动转写"
        } else if record.segment_count() == 0 {
            "等待转写"
        } else if self.has_summary_review(record) {
            "新稿待复核"
        } else if self.edition_preview(record).is_some() {
            "已整理"
        } else if self.requires_whole_note(record) {
            "待整理"
        } else if record.is_minutes_stale() {
            "原文已变更待重算"
        } else if record.has_minutes() {
            "已整理"
        } else {
            "已有文字"
        }
    }

    pub(crate) fn record_source_label(&self, record: &RecordHeader) -> String {
        if record.has_dji_tx_lanes() || self.device.dji_recording_source(record.id()).is_some() {
            return "DJI Mic Mini 2S".into();
        }
        match record.origin() {
            RecordOrigin::Microphone if record.has_audio_lane("system") => {
                if record.has_audio_lane("microphone") {
                    "麦克风与系统音频".into()
                } else {
                    "系统音频".into()
                }
            }
            RecordOrigin::Microphone => self.platform.mic_label(),
            RecordOrigin::Bean => "录音豆".into(),
            RecordOrigin::ImportedAudio => "导入音频".into(),
            RecordOrigin::ImportedText => "导入文字".into(),
            RecordOrigin::Note => "随手记".into(),
        }
    }

    pub(crate) fn record_detail_json(&self, id: &str) -> Result<Value, String> {
        let header = self.store.record_header(id).ok_or("记录不存在")?;
        header.ensure_live().map_err(|e| e.to_string())?;
        let record = self.store.record(id).ok_or("记录不存在")?;
        let (live_record_id, live_duration_ms) = self.live_bean_capture_progress();
        let mut detail = serialize_value(self.detail_dto(
            header,
            &record,
            live_record_id,
            live_duration_ms,
            self.entry_id(id) == id,
        ));
        detail["contentRevision"] = record.content_revision.into();
        Ok(detail)
    }

    pub(crate) fn source_json(&self, source: &SourceRef) -> Option<Value> {
        self.source_view(&source.record_id, source.segment_id)
            .map(serialize_value)
    }
}

pub(crate) fn trash_remaining_days(record: &RecordHeader, now_sec: u64) -> Option<u64> {
    let trashed_at_ms = record.retention().trashed_at_ms()?;
    let expires_at_ms = record.retention().expires_at_ms()?;
    let reference_now_ms = if now_sec > 0 {
        now_sec.saturating_mul(1000)
    } else {
        trashed_at_ms
    };
    Some(if reference_now_ms < expires_at_ms {
        expires_at_ms
            .saturating_sub(reference_now_ms)
            .div_ceil(86_400_000)
            .clamp(1, 30)
    } else {
        0
    })
}

pub(crate) fn origin_slug(source: RecordOrigin) -> &'static str {
    match source {
        RecordOrigin::Microphone => "microphone",
        RecordOrigin::Bean => "bean",
        RecordOrigin::ImportedAudio => "imported_audio",
        RecordOrigin::ImportedText => "imported_text",
        RecordOrigin::Note => "note",
    }
}
