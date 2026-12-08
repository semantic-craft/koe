//! A single durable product workspace shared by the native host and CLI.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod capture;
mod command;
mod device;
mod diagnostics;
mod dispatch;
/// Centralized 17-tool MCP registry and step/poll dispatcher shared by native host and CLI.
pub mod mcp_surface;
mod observability;
mod processing;
mod projection;
mod speech;
#[cfg(test)]
mod tests;
mod workspace;

use command::{DispatchMessage, Location, Page};
pub(crate) use dispatch::source_ref;
pub use mcp_surface::{drive_mcp_tool_blocking, McpToolCallState, McpToolError};
pub use observability::bridge_path::resolve_bridge_socket_path;
#[cfg(test)]
pub(crate) use observability::bridge_path::resolve_bridge_socket_path_with_env;
pub use observability::env::{RuntimeClock, RuntimeEnv, RuntimeEnvMetadata, RuntimeRng};
pub use observability::flight_recorder::{
    BleGenerationPolicy, DiagnosticsBundle, FlightRecorderEntry, FlightRecorderSnapshot,
    ReplayReport, ReplaySnapshotSummary, RuntimeInput, DIAGNOSTICS_BUNDLE_VERSION,
    MAX_FLIGHT_RECORDER_ENTRIES,
};
/// Secure platform I/O; credential values never enter product snapshots.
pub use processing::credentials;
pub use speech::local_asr::LocalAsrEffect;
pub use speech::LocalSpeechJobView;

use device::DeviceRuntime;
use koe_client_providers::{ProviderLane, ProviderPool};
use koe_client_services::{product_store::ProductStore, recording_assets};
pub use koe_client_services::product_store::{RecordQuery, StoreState};
use koe_engine::{domain::SegmentId, product::*};
use processing::provider_settings::ProviderSettings;
#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// Version of the native JSON snapshot and command contract.
pub const KOE_HOST_SNAPSHOT_VERSION: u32 = 2;
/// Maximum accepted byte length of a native JSON command payload.
pub const MAX_COMMAND_JSON_BYTES: usize = 2 * 1024 * 1024;


/// Borrowed native microphone or system audio PCM16 chunk ingested into [`KoeRuntime`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MicrophonePcmChunk<'a> {
    /// Active recording identifier.
    pub record_id: &'a str,
    /// Active capture session identifier.
    pub session_id: &'a str,
    /// Audio lane name (`"microphone"` or `"system"`).
    pub lane: &'a str,
    /// Monotonic per-lane chunk sequence number.
    pub sequence: u64,
    /// Mono 16-bit PCM sample slice.
    pub samples: &'a [i16],
    /// Optional `(epoch, captured_start_ns)` capture clock timestamp.
    pub timing: Option<(u64, u64)>,
    /// Last projected Unix epoch second cached by the host (`0` when unknown).
    pub last_projected_now_sec: u64,
    /// Wall-clock timestamp in Unix epoch seconds.
    pub now: u64,
}

/// Outcome of attempting to ingest a native microphone PCM chunk.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PcmIngestStatus {
    /// Chunk was accepted and lane sequence advanced by one.
    Accepted = 0,
    /// No active microphone session or lane matches the caller's identity.
    StaleSession = 1,
    /// Session matched, but the chunk was rejected or failed to persist.
    Rejected = 2,
}

/// Summary receipt returned by [`KoeRuntime::ingest_microphone_pcm`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmIngestReceipt {
    /// Resulting runtime view generation after processing the chunk.
    pub generation: u64,
    /// Runtime view generation immediately prior to this chunk.
    pub prev_generation: u64,
    /// Current expected sequence number for the addressed lane (`0` when stale).
    pub next_sequence: u64,
    /// Session recording duration in milliseconds after processing the chunk (`0` when stale).
    pub duration_ms: u64,
    /// Effective wall-clock timestamp in epoch seconds resolved for this receipt.
    pub now_epoch_sec: u64,
    /// Normalized microphone input level scaled to `0..=1000`.
    pub level_milli: u32,
    /// Acceptance classification for the chunk.
    pub status: PcmIngestStatus,
    /// Whether workspace, session, error, notice, draft, or clock changes require a full snapshot.
    pub needs_full_snapshot: bool,
}

/// Summary receipt returned by [`KoeRuntime::report_playback_progress`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackProgressReceipt {
    /// Resulting runtime view generation.
    pub generation: u64,
    /// Runtime view generation immediately prior to this progress report.
    pub prev_generation: u64,
    /// Clamped playback position in milliseconds (`0` when unmatched).
    pub position_ms: u64,
    /// Effective wall-clock timestamp in epoch seconds resolved for this receipt.
    pub now_epoch_sec: u64,
    /// Resulting playing state (`false` when unmatched).
    pub is_playing: bool,
    /// Whether active playback state was applied.
    pub applied: bool,
    /// Whether day rollover, trash retention, or session reconciliation requires a full snapshot.
    pub needs_full_snapshot: bool,
}

#[derive(Clone)]
pub(crate) struct TrackTranscriptionSpec {
    pub asset_id: String,
    pub offset_ms: u64,
    pub speaker: String,
}

#[derive(Clone)]
pub(crate) struct DualTranscriptionPlan {
    pub energy: Vec<processing::dji_bleed::SpeakerEnergy>,
    pub tracks: Vec<TrackTranscriptionSpec>,
    pub current_index: usize,
    pub collected: Vec<koe_client_providers::TranscriptSegment>,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RuntimeError {
    External(String),
    Ingest(String),
}

impl RuntimeError {
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::External(message) | Self::Ingest(message) => message.as_str(),
        }
    }

    pub(crate) const fn is_ingest(&self) -> bool {
        matches!(self, Self::Ingest(_))
    }
}

#[derive(PartialEq, Eq)]
struct SpeechSessionFingerprint {
    id: String,
    source: Option<u8>,
    terminal: bool,
    deferred_batch: bool,
    draining: bool,
    drafts: Vec<String>,
}

pub(crate) struct RuntimeStepEntry {
    day_changed: bool,
    trash_reconciled: bool,
    revision: u64,
    caption_revision: u64,
    error: Option<RuntimeError>,
    lifecycle: observability::lifecycle::LifecycleState,
    capture_state: (u8, bool, Option<capture::SingleShotMode>),
}

/// Serialized application session. Network I/O runs on an owned background worker.
pub struct KoeRuntime {
    // The DJI worker must join before ProductStore releases the workspace lock.
    dji_case: device::dji_case::DjiCase,
    store: ProductStore,
    root: PathBuf,
    generation: u64,
    projection_cache: projection::ProjectionCache,
    selection: workspace::selection::WorkspaceSelection,
    device: DeviceRuntime,
    dji: device::dji::DjiRuntime,
    provider: ProviderPool,
    platform: workspace::platform::HostPlatformProfile,
    app_update: processing::app_update::AppUpdateState,
    settings: ProviderSettings,
    credentials: Box<dyn credentials::CredentialStore>,
    pending: BTreeMap<u64, PendingWork>,
    dual_transcriptions: BTreeMap<(String, u64), DualTranscriptionPlan>,
    completed: std::collections::VecDeque<koe_client_providers::ProviderEvent>,
    captures: capture::Captures,
    local_asr: speech::local_asr::LocalAsr,
    speech: speech::SpeechState,
    capture_studio: capture::studio::CaptureStudioState,
    active_capture: capture::ActiveCaptureSession,
    auto_transcribe: std::collections::BTreeSet<String>,
    auto_summarize: std::collections::BTreeSet<String>,
    summary_validation_retried: std::collections::BTreeSet<(String, u64)>,
    next_job: u64,
    error: Option<RuntimeError>,
    notice: Option<String>,
    audio_policy_error: Option<String>,
    quit: observability::lifecycle::QuitState,
    drain_error: Option<String>,
    undo_trash: Option<workspace::trash::UndoTrashBanner>,
    last_now_sec: u64,
    env: observability::env::RuntimeEnv,
    flight_recorder: observability::flight_recorder::FlightRecorder,
}

impl KoeRuntime {
    /// Opens durable state, rejecting corrupted storage and concurrent writers.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        Self::open_with_credentials(path, Box::<credentials::IsolatedCredentials>::default())
    }

    /// Opens with a platform secure storage adapter.
    pub fn open_with_credentials(
        path: impl AsRef<Path>,
        credentials: Box<dyn credentials::CredentialStore>,
    ) -> Result<Self, String> {
        Self::open_with_env(path, credentials, RuntimeEnv::system())
    }

    /// Opens with an explicit secure storage adapter and injectable [`RuntimeEnv`] boundaries.
    pub fn open_with_env(
        path: impl AsRef<Path>,
        credentials: Box<dyn credentials::CredentialStore>,
        env: RuntimeEnv,
    ) -> Result<Self, String> {
        let root = path.as_ref().to_path_buf();
        let store = ProductStore::open(&root).map_err(|e| e.to_string())?;
        let dji_case = device::dji_case::DjiCase::open(&root)?;
        let mut runtime = Self {
            dji_case,
            store,
            dji: Default::default(),
            speech: speech::SpeechState::new(&root),
            root,
            generation: 1,
            projection_cache: Default::default(),
            selection: Default::default(),
            device: DeviceRuntime::default(),
            provider: ProviderPool::new()?,
            platform: workspace::platform::HostPlatformProfile::default(),
            app_update: Default::default(),
            settings: ProviderSettings::default(),
            credentials,
            pending: BTreeMap::new(),
            dual_transcriptions: BTreeMap::new(),
            completed: std::collections::VecDeque::new(),
            captures: Default::default(),
            local_asr: Default::default(),
            capture_studio: Default::default(),
            active_capture: capture::ActiveCaptureSession::Idle,
            auto_transcribe: Default::default(),
            auto_summarize: Default::default(),
            summary_validation_retried: Default::default(),
            next_job: 1,
            error: None,
            notice: None,
            audio_policy_error: None,
            quit: Default::default(),
            drain_error: None,
            undo_trash: None,
            last_now_sec: 0,
            env,
            flight_recorder: observability::flight_recorder::FlightRecorder::default(),
        };
        runtime.recover_local_captures()?;
        runtime.reconcile_orphan_audio();
        runtime.reclaim_cold_opus_wavs();
        runtime.refresh_audio_storage_summary();
        if let Err(error) = runtime.load_credentials() {
            runtime.set_error(error);
        }
        if let SpeechEngine::Downloaded(id) = runtime
            .store
            .state()
            .provider
            .speech_engine
            .clone()
        {
            let _ = runtime.prepare_speech_model(&id);
        }
        Ok(runtime)
    }

    pub(crate) fn error_str(&self) -> Option<&str> {
        self.error.as_ref().map(RuntimeError::as_str)
    }

    pub(crate) fn set_error(&mut self, error: impl Into<String>) {
        self.error = Some(RuntimeError::External(error.into()));
    }

    pub(crate) fn set_ingest_error(&mut self, error: impl Into<String>) {
        self.error = Some(RuntimeError::Ingest(error.into()));
    }

    pub(crate) fn clear_error(&mut self) {
        self.error = None;
    }

    pub(crate) fn clear_ingest_error(&mut self) {
        if self.error.as_ref().is_some_and(RuntimeError::is_ingest) {
            self.error = None;
        }
    }

    /// Zero-copy view of committed non-record workspace state.
    #[must_use]
    pub fn store_state(&self) -> StoreState<'_> {
        self.store.state()
    }

    /// Returns one committed recording by identifier.
    #[must_use]
    pub fn record(&self, id: &str) -> Option<&ProductRecord> {
        self.store.record(id)
    }

    /// Queries committed recordings matching `query` in deterministic identifier order.
    #[must_use]
    pub fn query_records(&self, query: RecordQuery) -> Vec<&ProductRecord> {
        self.store.query_records(query)
    }

    fn trash_countdown_dirty(&self, eff_now: u64, last_projected_now_sec: u64) -> bool {
        self.store.state().has_trashed_records
            && self
                .store
                .query_records(RecordQuery::Trashed)
                .into_iter()
                .any(|r| {
                    last_projected_now_sec == 0
                        || projection::trash_remaining_days(r, eff_now)
                            != projection::trash_remaining_days(r, last_projected_now_sec)
                })
    }
    /// UI change generation, independent of wall-clock time.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Applies a native command and returns a projection including any operation failure.
    pub fn dispatch_json(&mut self, json: &str, now: u64) -> String {
        self.env.note_now_sec(now);
        // Raw DJI USB fragments must never enter the generic JSON recorder.
        if json.len() <= MAX_COMMAND_JSON_BYTES {
            if let Ok(DispatchMessage::Adapter(command::AdapterEvent::DjiUsbPacket { hex })) =
                DispatchMessage::parse(json)
            {
                return self.dispatch_dji_packet(&hex, now);
            }
        }
        let recorded_input = RuntimeInput::from_dispatch_json(json, now);
        let recorded_input = match &recorded_input {
            RuntimeInput::DispatchJson { command, .. }
                if command.get("type").and_then(Value::as_str) == Some("dji_usb_packet") =>
            {
                RuntimeInput::DispatchJson {
                    command: serde_json::json!({"type": "dji_usb_packet", "hex": ""}),
                    now,
                }
            }
            RuntimeInput::DispatchJson { command, .. }
                if command.get("type").and_then(Value::as_str) == Some("dji_volumes_changed") =>
            {
                RuntimeInput::DispatchJson {
                    command: serde_json::json!({"type": "dji_volumes_changed", "volumes": []}),
                    now,
                }
            }
            _ => recorded_input,
        };
        let result = if json.len() > MAX_COMMAND_JSON_BYTES {
            Err("操作内容过大".into())
        } else {
            DispatchMessage::parse(json).and_then(|message| {
                let clears_feedback = match &message {
                    DispatchMessage::Intent(_) => true,
                    DispatchMessage::Adapter(event) => event.clears_transient_feedback(),
                };
                if clears_feedback {
                    self.clear_error();
                    self.notice = None;
                }
                if let DispatchMessage::Adapter(command::AdapterEvent::DeviceEvent {
                    event,
                    connection_id,
                    ..
                }) = &message
                {
                    let current = self.device.connection.as_deref() == Some(connection_id);
                    let changes_link = match event.as_str() {
                        "connecting" => true,
                        "disconnected" => current,
                        "ready" => current && self.device.session.connection_phase
                            != koe_engine::session::ConnectionPhaseTag::Scanning,
                        "scanning" => !self.device.is_connected(),
                        _ => false,
                    };
                    if changes_link {
                        self.close_all_day_bean_ble(now);
                    }
                }
                self.dispatch_message(message, now)
            })
        };
        if let Err(error) = result {
            self.set_error(error);
        }
        self.generation = self.generation.saturating_add(1);
        self.flight_recorder.record(recorded_input, self.generation);
        self.snapshot_json(now)
    }

    fn captures_projection_fingerprint(&self) -> Vec<SpeechSessionFingerprint> {
        self.captures
            .sessions
            .iter()
            .map(|(id, s)| SpeechSessionFingerprint {
                id: id.clone(),
                source: s.capture_source().map(|source| source as u8),
                terminal: s.is_terminal(),
                deferred_batch: s.is_deferred_batch(),
                draining: s.is_draining(),
                drafts: s.drafts().map(str::to_owned).collect(),
            })
            .collect()
    }

    /// Appends a microphone PCM16 chunk without JSON command serialization or full snapshot projection.
    pub fn ingest_microphone_pcm(&mut self, chunk: MicrophonePcmChunk<'_>) -> PcmIngestReceipt {
        let MicrophonePcmChunk {
            record_id,
            session_id,
            lane,
            sequence,
            samples,
            timing,
            last_projected_now_sec,
            now,
        } = chunk;
        self.env.note_now_sec(now);
        let recorded_input = RuntimeInput::IngestMicrophonePcm {
            record_id: record_id.to_owned(),
            session_id: session_id.to_owned(),
            lane: lane.to_owned(),
            sequence,
            sample_count: samples.len(),
            timing,
            now,
        };
        let prev_generation = self.generation;
        let prev_error = self.error.clone();
        let prev_notice = self.notice.clone();
        let prev_mic_meta = self
            .active_capture
            .microphone()
            .map(|m| m.pcm_meta(lane));
        let prev_drafts = self.captures_projection_fingerprint();
        let entry = self.enter_runtime_step(now);
        let eff_now = if now > 0 { now } else { self.last_now_sec };
        let today = self.local_date(eff_now);
        let prev_day = if last_projected_now_sec > 0 {
            self.local_date(last_projected_now_sec)
        } else {
            None
        };
        let trash_countdown_dirty = self.trash_countdown_dirty(eff_now, last_projected_now_sec);
        let capture_timing = timing.map(|(epoch, captured_start_ns)| command::CaptureTiming {
            epoch,
            captured_start_ns,
        });
        let result = self.microphone_chunk(
            (record_id, session_id, lane),
            sequence,
            samples,
            capture_timing,
        );
        let session_reconciled = match result {
            Ok(()) => self.reconcile_capture_session(),
            Err(ref error) => {
                self.set_ingest_error(error.clone());
                false
            }
        };
        self.generation = self.generation.saturating_add(1);
        self.flight_recorder.record(recorded_input, self.generation);
        let Some((next_sequence, has_lane_error)) = self
            .active_capture
            .microphone()
            .and_then(|m| m.lane_receipt_state(record_id, session_id, lane))
        else {
            if result.is_ok() {
                self.clear_ingest_error();
            }
            return PcmIngestReceipt {
                generation: self.generation,
                prev_generation,
                next_sequence: 0,
                duration_ms: 0,
                now_epoch_sec: eff_now,
                level_milli: 0,
                status: PcmIngestStatus::StaleSession,
                needs_full_snapshot: true,
            };
        };
        let status = if result.is_ok()
            && sequence.checked_add(1) == Some(next_sequence)
            && !has_lane_error
        {
            self.clear_ingest_error();
            PcmIngestStatus::Accepted
        } else {
            PcmIngestStatus::Rejected
        };
        let (duration_ms, level_milli, mic_unchanged) = self
            .active_capture
            .microphone()
            .map_or((0, 0, false), |m| {
                (
                    m.duration_ms(),
                    m.level_milli(),
                    prev_mic_meta.as_ref().is_some_and(|prev| *prev == m.pcm_meta(lane)),
                )
            });
        let clean = status == PcmIngestStatus::Accepted
            && last_projected_now_sec > 0
            && eff_now > 0
            && today.is_some()
            && today == prev_day
            && !entry.trash_reconciled
            && !trash_countdown_dirty
            && self.store.state().revision == entry.revision
            && self.captures.caption_revision == entry.caption_revision
            && self.lifecycle_state() == entry.lifecycle
            && !session_reconciled
            && self.active_capture.state_fingerprint() == entry.capture_state
            && mic_unchanged
            && self.error == prev_error
            && self.notice == prev_notice
            && self.captures_projection_fingerprint() == prev_drafts;
        PcmIngestReceipt {
            generation: self.generation,
            prev_generation,
            next_sequence,
            duration_ms,
            now_epoch_sec: eff_now,
            level_milli,
            status,
            needs_full_snapshot: !clean,
        }
    }

    /// Updates native playhead progress, eliding generation bumps when unchanged and clock state is clean.
    pub fn report_playback_progress(
        &mut self,
        record_id: &str,
        request_id: u64,
        position_ms: u64,
        is_playing: bool,
        last_projected_now_sec: u64,
        now: u64,
    ) -> PlaybackProgressReceipt {
        self.env.note_now_sec(now);
        let recorded_input = RuntimeInput::ReportPlaybackProgress {
            record_id: record_id.to_owned(),
            request_id,
            position_ms,
            is_playing,
            last_projected_now_sec,
            now,
        };
        let prev_generation = self.generation;
        let entry = self.enter_runtime_step(now);
        let eff_now = if now > 0 { now } else { self.last_now_sec };
        let today = self.local_date(eff_now);
        let prev_day = if last_projected_now_sec > 0 {
            self.local_date(last_projected_now_sec)
        } else {
            None
        };
        let trash_countdown_dirty = self.trash_countdown_dirty(eff_now, last_projected_now_sec);
        let session_reconciled = self.reconcile_capture_session();
        let post_hook_changed =
            session_reconciled || self.active_capture.state_fingerprint() != entry.capture_state;
        let clock_dirty = last_projected_now_sec == 0
            || eff_now == 0
            || today.is_none()
            || today != prev_day
            || entry.trash_reconciled
            || trash_countdown_dirty
            || self.store.state().revision != entry.revision
            || post_hook_changed;

        let Some(clamped_pos) = self.clamped_playback_position(record_id, request_id, position_ms)
        else {
            if !clock_dirty {
                return PlaybackProgressReceipt {
                    generation: prev_generation,
                    prev_generation,
                    position_ms: 0,
                    now_epoch_sec: eff_now,
                    is_playing: false,
                    applied: false,
                    needs_full_snapshot: false,
                };
            }
            self.generation = self.generation.saturating_add(1);
            self.flight_recorder.record(recorded_input, self.generation);
            return PlaybackProgressReceipt {
                generation: self.generation,
                prev_generation,
                position_ms: 0,
                now_epoch_sec: eff_now,
                is_playing: false,
                applied: false,
                needs_full_snapshot: true,
            };
        };

        if (clamped_pos, is_playing)
            == (
                self.selection.playback.position_ms,
                self.selection.playback.playing,
            )
            && !clock_dirty
        {
            return PlaybackProgressReceipt {
                generation: prev_generation,
                prev_generation,
                position_ms: clamped_pos,
                now_epoch_sec: eff_now,
                is_playing,
                applied: false,
                needs_full_snapshot: false,
            };
        }

        self.selection.playback.position_ms = clamped_pos;
        self.selection.playback.playing = is_playing;
        self.generation = self.generation.saturating_add(1);
        self.flight_recorder.record(recorded_input, self.generation);
        PlaybackProgressReceipt {
            generation: self.generation,
            prev_generation,
            position_ms: clamped_pos,
            now_epoch_sec: eff_now,
            is_playing,
            applied: true,
            needs_full_snapshot: clock_dirty,
        }
    }

    fn commit<T>(
        &mut self,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, String> {
        self.store.transact(change).map_err(|e| {
            if matches!(
                e,
                koe_client_services::product_store::StoreError::CommitUncertain(_)
                    | koe_client_services::product_store::StoreError::Unavailable
            ) {
                self.settings.mark_all_reopen_required();
            }
            e.to_string()
        })
    }


    pub(crate) fn release_to_phone_block_reason(&self) -> Option<&'static str> {
        use koe_engine::session::TransferPhaseTag;
        let is_macos = self.platform.kind == workspace::platform::HostPlatformKind::Macos;
        if self.is_quitting() || self.store.requires_reopen() {
            return Some("当前状态暂不可释放录音豆蓝牙控制权");
        }
        if matches!(
            self.device.session.transfer.phase,
            TransferPhaseTag::PullingOffline
        ) || self.device.session.is_offline_pull_suspended()
        {
            return Some(if is_macos {
                "正在从录音豆拉取离线录音，请等待完成后再切回手机"
            } else {
                "正在从录音豆拉取离线录音，请等待完成后再释放蓝牙控制"
            });
        }
        if self.is_bean_meeting_recording()
            || self.device.session.device_recording_active
            || self.active_capture.bean_single_shot_mode().is_some()
            || self.active_capture.all_day_is_bean()
            || self.device.session.pending_realtime_subscribe
        {
            return Some(if is_macos {
                "录音豆正在录音，请先停止当前录音再切回手机"
            } else {
                "录音豆正在录音，请先停止当前录音再释放蓝牙控制"
            });
        }
        None
    }

    pub(crate) fn can_release_to_phone(&self) -> bool {
        self.release_to_phone_block_reason().is_none()
    }

    fn reset_bean_preference_if_needed(&mut self) {
        if self.capture_studio.preference == capture::studio::CaptureSourcePreference::Bean {
            self.capture_studio.preference = capture::studio::CaptureSourcePreference::Auto;
        }
    }

    fn disconnect_device_session(&mut self, now: u64) -> Result<(), String> {
        self.close_all_day_bean_ble(now);
        self.device.disconnect();
        self.save_captures(now)?;
        Ok(())
    }

    fn go(&mut self, location: Location) {
        self.selection.go(location);
    }

    fn open_record(&mut self, id: &str, segment: Option<String>) -> Result<(), String> {
        let record = self.store.record(id).ok_or("记录不存在")?;
        record.ensure_live().map_err(|e| e.to_string())?;
        self.go(Location {
            page: Page::Detail,
            record: Some(id.into()),
            segment,
        });
        let _ = self.ensure_opus_preview(id);
        Ok(())
    }

    pub(crate) fn create_quick_note(
        &mut self,
        title: String,
        text: &str,
        select_in_ui: bool,
        now: u64,
    ) -> Result<String, String> {
        if text.trim().is_empty() {
            return Err("先写下一段内容".into());
        }
        let id = format!("note-{now}-{}", self.store.state().revision + 1);
        self.commit(|workspace| {
            workspace.insert_record(id.clone(), title, RecordOrigin::Note, 0, now, 0)?;
            for paragraph in text.lines().map(str::trim).filter(|v| !v.is_empty()) {
                workspace.append_transcript(&id, paragraph, 0, 0, "manual")?;
            }
            Ok(())
        })?;
        if select_in_ui {
            self.selection.selected_quick_note_record = Some(id.clone());
        }
        self.notice = Some("记录已保存".into());
        Ok(id)
    }

    pub(crate) fn accept_segment_item(
        &mut self,
        kind: ItemKind,
        record_id: &str,
        segment_id: &str,
    ) -> Result<String, String> {
        let source = source_ref(record_id, segment_id)?;
        let item_id = self.commit(|w| {
            let evidence = w.resolve_live_source(&source)?;
            let id = w.propose_item(kind, &evidence.quote, vec![source])?;
            w.review_item(&id, ReviewDecision::Accept)?;
            Ok(id)
        })?;
        self.notice = Some("已保存，可从来源返回原文".into());
        Ok(item_id)
    }

    pub(crate) fn highlight_segment(
        &mut self,
        record_id: &str,
        segment_id: &str,
    ) -> Result<(), String> {
        let source = source_ref(record_id, segment_id)?;
        self.commit(|w| w.add_highlight(source))
    }

    pub(crate) fn enter_runtime_step(&mut self, now: u64) -> RuntimeStepEntry {
        let day_changed = self.advance_clock(now);
        let lifecycle = self.lifecycle_state();
        let revision = self.store.state().revision;
        let error = self.error.clone();
        let capture_state = self.active_capture.state_fingerprint();
        let trash_reconciled = if !self.is_quitting() {
            self.reconcile_expired_trash(now)
        } else {
            false
        };
        RuntimeStepEntry {
            day_changed,
            trash_reconciled,
            revision,
            caption_revision: self.captures.caption_revision,
            error,
            lifecycle,
            capture_state,
        }
    }

    pub(crate) fn finish_runtime_step(
        &mut self,
        entry: RuntimeStepEntry,
        extra_changed: bool,
    ) -> bool {
        let session_reconciled = self.reconcile_capture_session();
        let changed = extra_changed
            || entry.day_changed
            || entry.trash_reconciled
            || session_reconciled
            || entry.capture_state != self.active_capture.state_fingerprint()
            || entry.revision != self.store.state().revision
            || entry.caption_revision != self.captures.caption_revision
            || entry.error != self.error
            || entry.lifecycle != self.lifecycle_state();
        if changed {
            self.generation = self.generation.saturating_add(1);
        }
        changed
    }

    /// Feeds real platform notifications into the existing protocol engine.
    pub fn ingest_ble_chunk(&mut self, bytes: &[u8], now: u64) {
        self.env.note_now_sec(now);
        let generation_before = self.generation;
        let initializes_clock = self.last_now_sec == 0 && now > 0;
        let recorded_ble = self.flight_recorder.prepare_ble_chunk(
            bytes,
            &self.device.session,
            self.device.explicitly_disconnected,
        );
        let entry = self.enter_runtime_step(now);
        let transfer_before = self.device.begin_ble_step();
        let notice_before = self.notice.clone();
        let changed = if self.active_capture.all_day_is_bean() {
            self.flight_recorder.begin_bean_checkpoints();
            self.ingest_all_day_bean_ble(bytes, now)
        } else {
            let changed = self.device.ingest(bytes, now);
            if let Err(error) = self.save_captures(now) {
                self.set_error(error);
            }
            changed
        };
        let progress_changed = self.device.ble_progress_changed(
            &transfer_before,
            changed,
            recorded_ble.0.iter().any(|frame| frame.is_file_head()),
        );
        let auto_pull_started = self.maybe_start_auto_offline_pull();
        self.finish_runtime_step(
            entry,
            progress_changed
                || auto_pull_started
                || (self.device.throttle_ble_progress && self.notice != notice_before),
        );
        self.flight_recorder.record_ble_chunk(
            recorded_ble,
            now,
            generation_before,
            self.generation,
            initializes_clock,
        );
    }

    /// Ingests a raw DJI USB Bulk DUML packet without JSON dispatch or snapshot projection.
    pub fn ingest_dji_usb_packet(&mut self, bytes: &[u8], now: u64) -> u64 {
        let _ = self.ingest_dji_usb_bytes_inner(bytes, now);
        self.generation
    }
    /// Advances protocol deadlines and consumes completed provider work.
    pub fn poll_timers(&mut self, elapsed_ms: u64, now: u64) {
        self.env.note_now_sec(now);
        let gen_before = self.generation;
        let transfer_before = self.device.transfer_state();
        let entry = self.enter_runtime_step(now);
        self.drain_error = None;
        let undo_expired = self.tick_undo_trash(elapsed_ms);
        let (mut changed, drained) = if self.active_capture.all_day_is_bean() {
            self.drain_all_day_bean_ble(now)
        } else {
            (false, true)
        };
        if drained {
            match self.device.tick(elapsed_ms.min(60_000), now) {
                Ok(ticked) => changed |= ticked,
                Err(error) => {
                    self.set_error(error);
                    changed = true;
                }
            }
            if let Err(error) = self.save_captures(now) {
                self.set_error(error);
            }
        }
        changed |= self.poll_dji(elapsed_ms);
        changed |= self.poll_dji_import();
        self.tick_local_asr(elapsed_ms);
        let mut completed = self.poll_offline_speech()
            | self.reap_stopped_downloaded_worker()
            | self.drive_downloaded_speech()
            | self.drive_speech_files()
            | self.drive_apple_speech()
            | self.poll_provider()
            | self.poll_captures();
        self.drive_analysis_queue();
        self.drive_live_minutes(elapsed_ms);
        completed |= self.maybe_start_auto_offline_pull();
        self.finish_runtime_step(
            entry,
            changed
                || completed
                || undo_expired
                || (self.device.throttle_ble_progress
                    && transfer_before != self.device.transfer_state()),
        );
        self.flight_recorder.record_poll_step(
            self.generation != gen_before,
            elapsed_ms,
            now,
            self.generation,
        );
    }

    fn advance_clock(&mut self, now: u64) -> bool {
        if now == 0 {
            return false;
        }
        let before = std::mem::replace(&mut self.last_now_sec, now);
        before > 0 && self.local_date(before) != self.local_date(now)
    }

    pub(crate) fn is_device_busy(&self) -> bool {
        use koe_engine::session::TransferPhaseTag;
        self.device.awaiting_stop
            || self.device.session.device_recording_active
            || matches!(
                self.device.session.transfer.phase,
                TransferPhaseTag::PullingOffline | TransferPhaseTag::StreamingRealtime
            )
            || self.device.session.is_offline_pull_suspended()
    }

    pub(crate) fn ensure_device_idle(&self) -> Result<(), String> {
        if self.is_device_busy() {
            Err("请等待当前录音取回或录制结束".into())
        } else {
            Ok(())
        }
    }
    /// Transfers queued protocol frames to the native transport adapter.
    pub fn drain_outbound_ble_frames(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.device.outbound)
    }
    /// Serializes an immutable projection without changing domain state.
    pub fn snapshot_json(&self, now: u64) -> String {
        serde_json::to_string(&self.project_dto(now)).unwrap_or_else(|_| "null".to_owned())
    }
    /// Structured read-only projection for native and CLI clients.
    pub fn snapshot(&self, now: u64) -> Value {
        serde_json::to_value(self.project_dto(now)).unwrap_or(Value::Null)
    }
    /// Advances timers and returns the diagnostic projection shared by CLI and local bridge.
    pub fn doctor_snapshot(&mut self, now: u64) -> Value {
        self.poll_timers(0, now);
        self.doctor_snapshot_readonly()
    }
    pub(crate) fn effective_now_sec(&self, now: u64) -> u64 {
        if now > 0 {
            now
        } else {
            self.last_now_sec
        }
    }

    pub(crate) fn notice_str(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub(crate) fn search_evidence(
        &self,
        scope: &SearchScope,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Evidence>, String> {
        self.store.search(scope, query, limit).map_err(|e| e.to_string())
    }

    pub(crate) fn pending_mcp_jobs(&self) -> Vec<Value> {
        let mut pending_jobs: Vec<Value> = self
            .pending
            .iter()
            .map(|(op_id, work)| match work {
                PendingWork::Transcription(key) => {
                    serde_json::json!({"operationId": op_id, "kind": "transcription", "recordId": key.record_id})
                }
                PendingWork::Summary(key) | PendingWork::LiveSummary { key, .. } => {
                    serde_json::json!({"operationId": op_id, "kind": "summary", "recordId": key.record_id})
                }
                PendingWork::Ask(op) => {
                    serde_json::json!({"operationId": op_id, "kind": "ask", "askOperation": op})
                }
            })
            .collect();
        pending_jobs.extend(self.active_local_speech_jobs().into_iter().map(|job| {
            serde_json::json!({
                "operationId": job.operation_id,
                "kind": "local_transcription",
                "recordId": job.record_id,
                "engine": job.engine
            })
        }));
        pending_jobs
    }

    pub(crate) fn manage_record_if_idle_skip_reason(
        &self,
        record_id: &str,
        action: &str,
    ) -> Option<&'static str> {
        let record = self.store.record(record_id).filter(|r| r.is_live())?;
        match action {
            "transcribe" => {
                if matches!(record.analysis, AnalysisState::Pending { .. })
                    || self
                        .captures
                        .sessions
                        .get(record_id)
                        .is_some_and(|s| !s.is_terminal())
                    || self.pending.values().any(|work| {
                        matches!(work, PendingWork::Transcription(key) if key.record_id == record_id)
                    })
                {
                    return Some("already_processing");
                }
                if self.auto_transcribe.contains(record_id) {
                    return Some("already_queued");
                }
                let can_resume_local_partial = self.record_speech_engine(record_id)
                    != SpeechEngine::Cloud
                    && has_recoverable_partial_transcription(record);
                if !record.aggregate.spine.is_empty() && !can_resume_local_partial {
                    return Some("already_transcribed");
                }
                None
            }
            "summarize" => {
                if matches!(record.analysis, AnalysisState::Pending { .. })
                    || self.pending.values().any(|work| {
                        matches!(
                            work,
                            PendingWork::Summary(key) | PendingWork::LiveSummary { key, .. }
                                if key.record_id == record_id
                        )
                    })
                {
                    return Some("already_processing");
                }
                if self.auto_summarize.contains(record_id) {
                    return Some("already_queued");
                }
                if record.aggregate.minutes.is_some() && !record.is_minutes_stale() {
                    return Some("already_summarized");
                }
                None
            }
            _ => None,
        }
    }

    pub(crate) fn begin_mcp_ask(
        &mut self,
        scope: &SearchScope,
        question: &str,
        now: u64,
    ) -> Result<String, String> {
        self.prepare_mcp_write(now)?;
        let start_res = self.start_ask(scope.clone(), question, now);
        self.generation = self.generation.saturating_add(1);
        if let Err(err) = start_res {
            self.set_error(err.clone());
            return Err(err);
        }
        self.store
            .state()
            .ask_session
            .messages
            .last()
            .map(|m| m.id.clone())
            .ok_or_else(|| "缺少问答消息".to_owned())
    }

    fn prepare_mcp_write(&mut self, now: u64) -> Result<(), String> {
        if self.is_quitting() {
            let _ = self.enter_runtime_step(now);
            return Err("正在退出，请先取消退出再开始新操作".into());
        }
        self.clear_error();
        self.notice = None;
        let _ = self.enter_runtime_step(now);
        Ok(())
    }

    pub(crate) fn run_mcp_message(
        &mut self,
        message: DispatchMessage,
        now: u64,
    ) -> Result<u64, String> {
        self.clear_error();
        self.notice = None;
        let result = self.dispatch_message(message, now);
        if let Err(error) = &result {
            self.set_error(error.clone());
        }
        self.generation = self.generation.saturating_add(1);
        result.map(|()| self.generation)
    }

    pub(crate) fn run_mcp_write<T>(
        &mut self,
        now: u64,
        op: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<(T, u64), String> {
        self.prepare_mcp_write(now)?;
        let result = op(self);
        self.generation = self.generation.saturating_add(1);
        match result {
            Ok(value) => Ok((value, self.generation)),
            Err(error) => {
                self.set_error(error.clone());
                Err(error)
            }
        }
    }

    /// Validates and executes a single MCP tool call step without blocking on network I/O.
    pub fn call_mcp_tool_step(
        &mut self,
        name: &str,
        args: &Value,
        now: u64,
    ) -> Result<McpToolCallState, McpToolError> {
        mcp_surface::dispatch_tool_step(self, name, args, now)
    }
    /// Advances timers and resolves only the assistant message belonging to this MCP call.
    pub fn poll_mcp_ask_for(
        &mut self,
        message_id: &str,
        scope: &SearchScope,
        elapsed_ms: u64,
        now: u64,
    ) -> Option<Result<Value, String>> {
        mcp_surface::poll_ask_for(self, message_id, scope, elapsed_ms, now)
    }
    /// Returns the canonical 17-tool MCP schema array exposed by Koe.
    #[must_use]
    pub fn mcp_tool_definitions() -> Vec<Value> {
        mcp_surface::tool_definitions()
    }
    /// Returns the JSON-RPC `tools/list` result payload (`{"tools": [...]}`).
    #[must_use]
    pub fn mcp_tools_list() -> Value {
        mcp_surface::tools_list()
    }
}

fn has_recoverable_partial_transcription(record: &ProductRecord) -> bool {
    match &record.analysis {
        AnalysisState::Interrupted { key, stage } | AnalysisState::Failed { key, stage, .. } => {
            match stage {
                Some(AnalysisStage::Transcribing) => true,
                Some(AnalysisStage::Summarizing) => false,
                None => {
                    record.completed_request().is_none()
                        && key.input_revision < record.content_revision
                }
            }
        }
        AnalysisState::Idle | AnalysisState::Pending { .. } | AnalysisState::Ready { .. } => false,
    }
}
