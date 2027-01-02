use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub(crate) const ALL_DAY_SEGMENT_MS: u64 = 5 * 60 * 1000;

#[derive(Debug)]
pub(crate) struct JobSequence(u64);

impl Default for JobSequence {
    fn default() -> Self {
        Self(1)
    }
}

impl JobSequence {
    pub(crate) fn alloc(&mut self) -> u64 {
        let id = self.0;
        self.0 += 1;
        id
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CaptureOrigin {
    Microphone,
    Bean,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AudioInputTransport {
    Bluetooth,
    Usb,
    BuiltIn,
    External,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AudioInputDescriptor {
    pub id: String,
    pub name: String,
    pub transport: AudioInputTransport,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DjiVolumeDescriptor {
    pub volume_id: String,
    pub label: String,
    pub mount_path: PathBuf,
    pub is_removable: bool,
    #[serde(default)]
    pub staged_read_only: bool,
    pub relative_wav_paths: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DjiVolumeBatch {
    pub index: usize,
    pub last: bool,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Readiness {
    Preparing,
    Ready,
    #[default]
    Unavailable,
}

#[derive(Clone, Copy, Default, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Page {
    #[default]
    Today,
    Notes,
    AllDay,
    Capture,
    Records,
    Detail,
    Tasks,
    Memory,
    Ask,
    LiveMinutes,
    Trash,
    Settings,
}

#[derive(Clone, Copy, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CaptureMode {
    QuickNote,
    AllDay,
    Meeting,
}

impl CaptureMode {
    pub(crate) const fn to_record_mode(self) -> koe_engine::product::RecordMode {
        match self {
            Self::QuickNote => koe_engine::product::RecordMode::QuickNote,
            Self::AllDay => koe_engine::product::RecordMode::AllDay,
            Self::Meeting => koe_engine::product::RecordMode::Meeting,
        }
    }
}

const fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CaptureAction {
    Pause,
    Resume,
    End,
    RetrySave,
    RetryStop,
    Cancel,
}

#[derive(Clone, Copy)]
pub(crate) struct CaptureTiming {
    pub epoch: u64,
    pub captured_start_ns: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DjiActionKind {
    SetTxInternalRecording,
    ImportVolume,
    RememberVolume,
    CleanVerifiedVolume,
}

/// User and UI intents dispatched from the SwiftUI host or CLI/MCP callers.
#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum HostIntent {
    ConfigureDji {
        #[serde(default)]
        auto_stereo_on_dual_tx: Option<bool>,
        #[serde(default)]
        auto_import: Option<bool>,
        #[serde(default)]
        tx_quick_note_sync: Option<bool>,
        #[serde(default)]
        primary_tx_slot: Option<u8>,
        #[serde(default)]
        tx_slot: Option<usize>,
        #[serde(default)]
        tx_float32: Option<bool>,
        #[serde(default)]
        mic_led_off: Option<bool>,
        #[serde(default)]
        noise_cancellation: Option<String>,
        #[serde(default)]
        tx_auto_record_mode: Option<String>,
        #[serde(default)]
        tx_low_battery_auto_record: Option<bool>,
        #[serde(default)]
        rx_channel_mode: Option<String>,
        #[serde(default)]
        rx_safety_track: Option<bool>,
    },
    DjiAction {
        action: DjiActionKind,
        #[serde(default)]
        slot: Option<usize>,
        #[serde(default)]
        active: Option<bool>,
        #[serde(default)]
        volume_id: Option<String>,
        #[serde(default)]
        expected_count: Option<usize>,
        #[serde(default)]
        confirm_token: Option<String>,
    },
    StartSystemAudioMeeting,
    MarkActiveCapture,
    PromoteRecordToMeeting { record_id: String },
    StartCaptureMode {
        mode: CaptureMode,
        #[serde(default)]
        stay_on_page: bool,
    },
    CaptureAction {
        action: CaptureAction,
        #[serde(default)]
        clock_ns: Option<u64>,
    },
    ConfigureSpeech {
        engine: String,
        #[serde(default)]
        model_id: Option<String>,
    },
    PrepareSpeechModel {
        model_id: String,
    },
    CancelSpeechModel,
    StartAllDay {
        source: String,
        #[serde(default)]
        input_id: Option<String>,
    },
    StopAllDay,
    StartMicrophone {
        input_id: String,
        #[serde(default)]
        include_system: bool,
        #[serde(default)]
        clock_ns: Option<u64>,
    },
    SelectCaptureSource {
        source: String,
    },
    SetCaptureSystemAudio {
        enabled: bool,
    },
    PauseMicrophone,
    StopMicrophone,
    CancelMicrophone,
    RetryMicrophoneSave,
    Navigate {
        section: Page,
    },
    Back,
    SelectRecord {
        record_id: String,
    },
    OpenPending {
        record_id: String,
    },
    NextPending {
        record_id: String,
    },
    ResumeListening {
        record_id: String,
    },
    OpenVoiceSource {
        record_id: String,
        segment_id: String,
        input_version: u64,
        mark_ms: Option<u64>,
        detail_id: Option<String>,
    },
    OpenSource {
        record_id: String,
        segment_id: String,
    },
    ImportFile {
        path: String,
    },
    CreateNote {
        title: String,
        text: String,
        #[serde(default)]
        stay_on_page: bool,
    },
    RenameRecord {
        record_id: String,
        title: String,
    },
    SetRecordProject {
        record_id: String,
        #[serde(default)]
        project: Option<String>,
    },
    SelectQuickNoteRecord {
        #[serde(default)]
        record_id: Option<String>,
    },
    SelectAllDayDate {
        date: String,
    },
    GenerateDailyRollup {
        date: String,
    },
    SelectLiveMinutesRecord {
        #[serde(default)]
        record_id: Option<String>,
    },
    SetRecordWindow {
        #[serde(default)]
        window_days: Option<u32>,
    },
    SearchRecords {
        query: String,
        #[serde(default)]
        limit: Option<u32>,
    },
    SetRecordArchived {
        record_id: String,
        archived: bool,
    },
    BatchSetRecordArchived {
        record_ids: Vec<String>,
        archived: bool,
    },
    BatchSetRecordProject {
        record_ids: Vec<String>,
        #[serde(default)]
        project: Option<String>,
    },
    TrashRecord {
        record_id: String,
    },
    BatchTrashRecords {
        record_ids: Vec<String>,
    },
    RestoreRecord {
        record_id: String,
    },
    BatchRestoreRecords {
        record_ids: Vec<String>,
    },
    PurgeRecord {
        record_id: String,
    },
    EmptyTrash,
    DismissUndoTrash,
    ExportWorkspaceMarkdown {
        #[serde(default)]
        record_id: Option<String>,
        #[serde(default)]
        date: Option<String>,
        path: String,
        #[serde(default = "default_true")]
        include_analysis: bool,
        #[serde(default = "default_true")]
        include_sources: bool,
    },
    ExportRecordsMarkdown {
        record_ids: Vec<String>,
        directory: String,
        #[serde(default = "default_true")]
        include_analysis: bool,
        #[serde(default = "default_true")]
        include_sources: bool,
    },
    ReviewItem {
        item_id: String,
        decision: String,
    },
    CompleteTask {
        item_id: String,
        completed: bool,
    },
    EditItem {
        item_id: String,
        text: String,
        due: Option<String>,
    },
    SaveMemory {
        record_id: String,
        segment_id: String,
    },
    CreateTask {
        record_id: String,
        segment_id: String,
    },
    AddHighlight {
        record_id: String,
        segment_id: String,
    },
    EditSegmentText {
        record_id: String,
        segment_id: String,
        text: String,
    },
    SetSegmentSpeaker {
        record_id: String,
        segment_id: String,
        #[serde(default)]
        speaker: Option<String>,
    },
    RenameSpeaker {
        record_id: String,
        from_speaker: String,
        to_speaker: String,
    },
    AdoptMinuteTerm {
        record_id: String,
        term: String,
    },
    Ask {
        question: String,
        scope: String,
        record_id: Option<String>,
    },
    SetAskScope {
        scope: String,
        record_id: Option<String>,
    },
    Transcribe {
        record_id: String,
    },
    SetMeetingAudioPolicy {
        policy: String,
    },
    EditOrganizedText {
        record_id: String,
        input_version: u64,
        revision: u64,
        text: String,
    },
    ReviewSummary {
        record_id: String,
        input_version: u64,
        draft_id: u64,
        accept: bool,
        accepted_change_ids: Vec<String>,
    },
    Summarize {
        record_id: String,
    },
    ConfigureProvider {
        #[serde(default)]
        api_key: Option<String>,
        #[serde(default)]
        deepseek_api_key: Option<String>,
        #[serde(default)]
        doubao_api_key: Option<String>,
        #[serde(default)]
        clear_doubao_api_key: bool,
        #[serde(default)]
        asr_provider: Option<String>,
        #[serde(default)]
        asr_model: Option<String>,
        #[serde(default)]
        llm_provider: Option<String>,
        model: String,
        #[serde(default)]
        enable_thinking: Option<bool>,
        #[serde(default)]
        qwen_workspace_id: Option<String>,
        #[serde(default)]
        asr_endpoint: Option<String>,
        #[serde(default)]
        chat_endpoint: Option<String>,
        #[serde(default)]
        minutes_vocabulary: Option<Vec<String>>,
    },
    ClearProviderCredential {
        #[serde(default)]
        provider: Option<String>,
    },
    RetryProviderCredentials {
        #[serde(default)]
        authorize: bool,
    },
    CheckAppUpdate,
    ClearError,
    Seek {
        position_ms: u64,
    },
    Playback {
        is_playing: bool,
    },
    SelectPlaybackLane {
        lane: String,
    },
    SetPlaybackRate {
        rate: f32,
    },
    DeviceOpenGuide,
    DeviceOnboardingNext,
    DeviceCloseGuide,
    DeviceRefresh,
    DeviceRelease,
    SetBeanAutoDownload {
        enabled: bool,
    },
    SetBleAutoConnect {
        enabled: bool,
    },
    QueueBeanRecording {
        file_id: u32,
        #[serde(default = "default_true")]
        prioritize: bool,
    },
    RequestLocalSpeechPrepare {
        #[serde(default)]
        record_id: Option<String>,
    },
    ResolveSpeechAndTranscribe {
        engine: String,
        #[serde(default)]
        record_id: Option<String>,
        #[serde(default)]
        allow_cloud_audio: bool,
    },
    SetTextSummaryConsent {
        consent: String,
        #[serde(default)]
        record_id: Option<String>,
        #[serde(default)]
        remember: Option<bool>,
    },
    DeviceDownload {
        file_id: u32,
    },
    DeviceDownloadAll,
    DeviceStart,
    DeviceStop,
    ConfigureLibraryBackup {
        interval_days: u32,
        keep_count: u32,
        include_audio: bool,
    },
    CreateLibraryBackup,
    DeleteLibraryBackup {
        id: String,
    },
    PreviewLibraryRestore {
        path: String,
    },
    CancelLibraryRestore,
    ConfirmLibraryRestore {
        token: String,
    },
    SetLocalAudioRetentionDays {
        days: u32,
    },
    ConfigureInboxSync {
        enabled: bool,
        #[serde(default)]
        inbox_dir: Option<String>,
    },
    PollInboxSync,
    AckInboxOutboxExport {
        file_name: String,
        #[serde(default)]
        error: Option<String>,
    },
}

impl HostIntent {
    pub(crate) const fn allowed_while_quitting(&self) -> bool {
        matches!(
            self,
            Self::ClearError
                | Self::DismissUndoTrash
                | Self::Navigate { .. }
                | Self::Back
                | Self::SelectRecord { .. }
                | Self::SelectQuickNoteRecord { .. }
                | Self::SelectAllDayDate { .. }
                | Self::SelectLiveMinutesRecord { .. }
                | Self::SetRecordWindow { .. }
                | Self::SearchRecords { .. }
                | Self::OpenSource { .. }
                | Self::OpenVoiceSource { .. }
                | Self::RetryMicrophoneSave
        )
    }
}

/// Platform hardware and lifecycle adapter callbacks into the runtime.
#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum AdapterEvent {
    DjiUsbConnected { product_id: u16 },
    DjiUsbDisconnected,
    DjiUsbPacket { hex: String },
    DjiOutboundAck { up_to_seq: u64 },
    DjiVolumesChanged {
        volumes: Vec<DjiVolumeDescriptor>,
        batch: Option<DjiVolumeBatch>,
    },
    SyncAudioInputs {
        inputs: Vec<AudioInputDescriptor>,
    },
    SyncAppMetadata {
        version: String,
        build: String,
        #[serde(default)]
        update_endpoint: Option<String>,
        #[serde(default)]
        platform: Option<String>,
        #[serde(default)]
        host_display_name: Option<String>,
        #[serde(default)]
        supports_system_audio: Option<bool>,
        #[serde(default)]
        supports_self_update: Option<bool>,
        #[serde(default)]
        native_speech_label: Option<String>,
    },
    MicrophonePrepared {
        record_id: String,
        session_id: String,
        epoch: u64,
        clock_ns: u64,
    },
    ResumeMicrophone {
        clock_ns: u64,
    },
    MicrophoneStarted {
        record_id: String,
        session_id: String,
        lane: String,
        sample_rate: u32,
    },
    MicrophonePaused {
        record_id: String,
        session_id: String,
        lane: String,
        sequence: u64,
        epoch: u64,
    },
    MicrophoneStopped {
        record_id: String,
        session_id: String,
        lane: String,
        sequence: u64,
        #[serde(default)]
        epoch: Option<u64>,
    },
    MicrophoneFailed {
        record_id: String,
        session_id: String,
        lane: String,
        message: String,
        #[serde(default)]
        epoch: Option<u64>,
    },
    LocalAsrReadiness {
        state: Readiness,
        message: String,
    },
    LocalAsrResult {
        operation_id: u64,
        text: String,
        start_ms: u64,
        end_ms: u64,
        is_final: bool,
    },
    LocalAsrFinished {
        operation_id: u64,
    },
    LocalAsrFailed {
        operation_id: u64,
        message: String,
    },
    DeviceEvent {
        event: String,
        connection_id: String,
        #[serde(default)]
        device_name: Option<String>,
    },
    DeviceDisconnect,
    RequestQuit,
    CancelQuit,
}

impl AdapterEvent {
    pub(crate) const fn allowed_while_quitting(&self) -> bool {
        !matches!(self, Self::ResumeMicrophone { .. } | Self::DeviceDisconnect)
    }

    pub(crate) const fn clears_transient_feedback(&self) -> bool {
        !matches!(
            self,
            Self::DjiUsbConnected { .. }
                | Self::DjiUsbDisconnected
                | Self::DjiUsbPacket { .. }
                | Self::DjiOutboundAck { .. }
                | Self::DjiVolumesChanged { .. }
                | Self::SyncAudioInputs { .. }
                | Self::SyncAppMetadata { .. }
                | Self::LocalAsrReadiness { .. }
                | Self::LocalAsrResult { .. }
                | Self::LocalAsrFinished { .. }
                | Self::LocalAsrFailed { .. }
        )
    }
}

pub(crate) enum DispatchMessage {
    Intent(HostIntent),
    Adapter(AdapterEvent),
}

impl DispatchMessage {
    pub(crate) fn parse(json: &str) -> Result<Self, String> {
        if let Ok(intent) = serde_json::from_str::<HostIntent>(json) {
            return Ok(Self::Intent(intent));
        }
        if let Ok(event) = serde_json::from_str::<AdapterEvent>(json) {
            return Ok(Self::Adapter(event));
        }
        Err("无法识别此操作，请更新 Koe 后重试".to_string())
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Location {
    pub page: Page,
    pub record: Option<String>,
    pub segment: Option<String>,
}

#[derive(Default)]
pub(crate) struct Playback {
    pub missing_source_time: bool,
    pub record: Option<String>,
    pub lane: Option<String>,
    pub request_id: u64,
    pub position_ms: u64,
    pub playing: bool,
    pub rate: Option<f32>,
}

impl Playback {
    pub(crate) fn effective_rate(&self) -> f32 {
        self.rate.unwrap_or(1.0)
    }
}

pub(crate) fn source_ref(
    record: &str,
    segment: &str,
) -> Result<koe_engine::product::SourceRef, String> {
    Ok(koe_engine::product::SourceRef {
        record_id: record.into(),
        segment_id: koe_engine::domain::SegmentId::parse_citation(segment)
            .ok_or("原文片段标识无效")?,
    })
}

pub(crate) fn search_scope(
    scope: &str,
    id: Option<String>,
) -> Result<koe_engine::product::SearchScope, String> {
    match scope {
        "all" => Ok(koe_engine::product::SearchScope::All),
        "record" => Ok(koe_engine::product::SearchScope::Record(
            id.ok_or("先选择一条记录")?,
        )),
        _ => Err("无效的问答范围".into()),
    }
}

#[derive(Clone)]
pub(crate) struct TrackTranscriptionSpec {
    pub asset_id: String,
    pub offset_ms: u64,
    pub speaker: String,
}
