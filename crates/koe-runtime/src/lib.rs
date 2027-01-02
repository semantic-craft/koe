//! A single durable product workspace shared by the native host and CLI.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod capture;
mod command;
mod device;
mod diagnostics;
mod dispatch;
mod host;
mod inbox_bridge;
use workspace::library_backup;
/// Centralized 28-tool MCP registry and step/poll dispatcher shared by native host and CLI.
pub mod mcp_surface;
mod observability;
mod processing;
mod projection;
mod speech;
#[cfg(test)]
mod tests;
mod workspace;

use command::{DispatchMessage, Location, Page};
pub(crate) use command::source_ref;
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

use capture::CaptureSelection;
use device::{BleCommand, DeviceHub, SaveRecordingContext};
pub use koe_client_providers::WakeupSignal;
use koe_client_services::product_store::ProductStore;
pub use koe_client_services::product_store::{RecordHeader, RecordQuery, StoreState};
use koe_engine::{product::*, session::TransferPhaseTag};
use processing::ProcessingHub;
use speech::{FileSpeechTrack, LocalAsrInput, SpeechHost, SpeechModelCommand};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Version of the native JSON snapshot and command contract.
pub const KOE_HOST_SNAPSHOT_VERSION: u32 = 2;
/// Maximum accepted byte length of a native JSON command payload.
pub const MAX_COMMAND_JSON_BYTES: usize = 2 * 1024 * 1024;
const POLL_RETRY_INITIAL_MS: u64 = 500;
const POLL_RETRY_MAX_MS: u64 = 30_000;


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

pub(crate) struct RuntimeStepEntry {
    day_changed: bool,
    trash_reconciled: bool,
    revision: u64,
    caption_revision: u64,
    error: Option<RuntimeError>,
    lifecycle: observability::lifecycle::LifecycleState,
    capture_state: capture::CaptureStateFingerprint,
}

/// Serialized application session. Network I/O runs on an owned background worker.
pub struct KoeRuntime {
    // The DJI worker must join before ProductStore releases the workspace lock.
    device: DeviceHub,
    listening: capture::ListeningState,
    library_backup: library_backup::LibraryBackup,
    store: ProductStore,
    root: PathBuf,
    generation: u64,
    projection_cache: projection::ProjectionCache,
    selection: host::selection::WorkspaceSelection,
    processing: ProcessingHub,
    platform: host::platform::HostPlatformProfile,
    retention: inbox_bridge::RetentionState,
    inbox_bridge: inbox_bridge::InboxBridgeState,
    capture: capture::CaptureHub,
    speech: speech::SpeechState,
    job_seq: command::JobSequence,
    error: Option<RuntimeError>,
    notice: Option<String>,
    quit: observability::lifecycle::QuitState,
    drain_error: Option<String>,
    poll_retry_remaining_ms: u64,
    poll_retry_backoff_ms: u64,
    undo_trash: Option<workspace::trash::UndoTrashBanner>,
    last_now_sec: u64,
    env: observability::env::RuntimeEnv,
    flight_recorder: observability::flight_recorder::FlightRecorder,
    confirm_tokens: mcp_surface::ConfirmTokenStore,
    window_request_seq: u64,
    window_request_action: Option<String>,
    wakeup: WakeupSignal,
    readonly_fast: bool,
    startup_audio_housekeeping_pending: bool,
    startup_speech_prep_model: Option<String>,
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
        let wakeup = WakeupSignal::new();
        let store = ProductStore::open(&root).map_err(|e| e.to_string())?;
        store.set_hydrated_cache_capacity(16);
        let device = DeviceHub::open(&root, wakeup.clone())?;
        let retention = inbox_bridge::RetentionState::open(&root)?;
        let inbox_bridge = inbox_bridge::InboxBridgeState::open(&root)?;
        let processing = ProcessingHub::open(&root, credentials, wakeup.clone())?;
        let speech = speech::SpeechState::new(&root, wakeup.clone());
        let mut runtime = Self {
            library_backup: if env.is_replay_mode() {
                Default::default()
            } else {
                library_backup::LibraryBackup::open(&root)
            },
            listening: if env.is_replay_mode() {
                Default::default()
            } else {
                capture::ListeningState::open(&root)
            },
            device,
            store,
            speech,
            root,
            generation: 1,
            projection_cache: Default::default(),
            selection: Default::default(),
            processing,
            platform: host::platform::HostPlatformProfile::default(),
            retention,
            inbox_bridge,
            capture: Default::default(),
            job_seq: command::JobSequence::default(),
            error: None,
            notice: None,
            quit: Default::default(),
            drain_error: None,
            poll_retry_remaining_ms: 0,
            poll_retry_backoff_ms: 0,
            undo_trash: None,
            last_now_sec: 0,
            env,
            flight_recorder: observability::flight_recorder::FlightRecorder::default(),
            confirm_tokens: mcp_surface::ConfirmTokenStore::default(),
            window_request_seq: 0,
            window_request_action: None,
            wakeup,
            readonly_fast: false,
            startup_audio_housekeeping_pending: true,
            startup_speech_prep_model: None,
        };
        runtime.recover_local_captures()?;
        runtime.reconcile_orphan_audio_files_only();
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
            if !runtime.is_ios() {
                if runtime.processing.has_queued_auto_transcribe() {
                    let _ = runtime.prepare_speech_model(&id);
                } else {
                    runtime.startup_speech_prep_model = Some(id);
                }
            }
        }
        Ok(runtime)
    }

    /// Opens a lightweight read-only runtime for side-effect-free CLI inspection commands.
    ///
    /// Skips exclusive workspace lock acquisition, WAL recovery, startup scans, credential
    /// loading, and background worker thread initialization.
    pub fn open_readonly_fast(path: impl AsRef<Path>) -> Result<Self, String> {
        let root = path.as_ref().to_path_buf();
        let wakeup = WakeupSignal::new();
        let store = ProductStore::open_readonly_fast(&root).map_err(|e| e.to_string())?;
        let device = DeviceHub::open_readonly(wakeup.clone());
        let retention = inbox_bridge::RetentionState::default();
        let inbox_bridge = inbox_bridge::InboxBridgeState::default();
        let processing = ProcessingHub::open_readonly(
            Box::<credentials::IsolatedCredentials>::default(),
            wakeup.clone(),
        );
        let speech = speech::SpeechState::new(&root, wakeup.clone());
        Ok(Self {
            listening: Default::default(),
            device,
            store,
            speech,
            root,
            generation: 1,
            projection_cache: Default::default(),
            selection: Default::default(),
            processing,
            platform: host::platform::HostPlatformProfile::default(),
            retention,
            inbox_bridge,
            capture: Default::default(),
            job_seq: command::JobSequence::default(),
            error: None,
            notice: None,
            quit: Default::default(),
            drain_error: None,
            poll_retry_remaining_ms: 0,
            poll_retry_backoff_ms: 0,
            undo_trash: None,
            last_now_sec: 0,
            env: RuntimeEnv::system(),
            flight_recorder: observability::flight_recorder::FlightRecorder::default(),
            confirm_tokens: mcp_surface::ConfirmTokenStore::default(),
            window_request_seq: 0,
            window_request_action: None,
            wakeup,
            readonly_fast: true,
            library_backup: Default::default(),
            startup_audio_housekeeping_pending: false,
            startup_speech_prep_model: None,
        })
    }

    /// Reports whether this runtime was opened with [`Self::open_readonly_fast`].
    #[must_use]
    pub const fn is_readonly_fast(&self) -> bool {
        self.readonly_fast
    }

    /// Returns a clone of the wakeup signal triggered by background async producers.
    #[must_use]
    pub fn wakeup_signal(&self) -> WakeupSignal {
        self.wakeup.clone()
    }

    /// Returns milliseconds until the next active deadline, `Some(0)` if queued async work is
    /// ready to drain immediately, or `None` when the runtime is completely idle.
    #[must_use]
    pub fn next_timer_delay_ms(&self, now_epoch_sec: u64) -> Option<u64> {
        self.compute_timer_delay_ms(now_epoch_sec, self.poll_retry_remaining_ms)
    }

    fn has_immediate_work(&self, now_epoch_sec: u64) -> bool {
        self.compute_timer_delay_ms(now_epoch_sec, 0) == Some(0)
    }

    fn reset_poll_retry_backoff(&mut self) {
        self.poll_retry_remaining_ms = 0;
        self.poll_retry_backoff_ms = 0;
    }

    fn compute_timer_delay_ms(&self, now_epoch_sec: u64, immediate_delay_ms: u64) -> Option<u64> {
        fn min_delay(best: &mut Option<u64>, delay: Option<u64>, immediate_delay_ms: u64) {
            if let Some(d) = delay {
                let effective = if d == 0 { immediate_delay_ms } else { d };
                *best = Some(best.map_or(effective, |cur| cur.min(effective)));
            }
        }

        let mut best: Option<u64> = None;
        min_delay(
            &mut best,
            self.library_backup.next_delay(now_epoch_sec),
            immediate_delay_ms,
        );
        let cloud_upload_err = self.ensure_meeting_audio_upload().is_err();
        if self.processing.has_ready_work(
            &self.store,
            &self.device,
            &self.speech,
            self.is_quitting() || self.env.is_replay_mode(),
            self.allows_auto_text_summary(),
            cloud_upload_err,
        ) {
            min_delay(&mut best, Some(0), immediate_delay_ms);
            if best == Some(0) {
                return Some(0);
            }
        }

        let dji_recording_active = self.capture.view().mic_recording_for_dji;
        min_delay(
            &mut best,
            self.device.next_timer_delay_ms(dji_recording_active),
            immediate_delay_ms,
        );
        if best == Some(0) {
            return Some(0);
        }

        min_delay(&mut best, self.speech.next_timer_delay_ms(), immediate_delay_ms);
        if best == Some(0) {
            return Some(0);
        }

        let proc_view = self.processing.view(&self.store);
        let can_dispatch_live_minutes =
            !self.is_quitting() && self.allows_auto_text_summary() && proc_view.text_provider_configured && !proc_view.summary_busy;
        min_delay(
            &mut best,
            self.capture.next_timer_delay_ms(
                &self.store,
                &self.speech,
                can_dispatch_live_minutes,
            ),
            immediate_delay_ms,
        );
        if best == Some(0) {
            return Some(0);
        }

        min_delay(
            &mut best,
            self.next_trash_timer_delay_ms(now_epoch_sec),
            immediate_delay_ms,
        );
        best
    }

    pub(crate) fn is_quitting(&self) -> bool {
        self.quit == observability::lifecycle::QuitState::Draining
    }

    pub(crate) fn request_quit(&mut self) {
        if self.is_quitting() {
            return;
        }
        self.quit = observability::lifecycle::QuitState::Draining;
        self.cancel_app_update_check();
        self.device.cancel_queued_dji_imports();
        self.device.clear_pull_requests();
        let _ = self.stop_microphone(false);
        let _ = self
            .device
            .apply_ble_command(BleCommand::StopRecording { only_if_active: true }, &self.env);
    }

    pub(crate) fn lifecycle_state(&self) -> observability::lifecycle::LifecycleState {
        use koe_engine::session::TransferPhaseTag;
        let dev = self.device.view();
        let proc_view = self.processing.view(&self.store);
        let cap = self.capture.view();
        let owned_work = self.library_backup.busy()
            || cap.has_microphone
            || dev.ble_busy
            || dev.ble_has_pending_transfer_or_subscribe
            || dev.ble_has_pending_captures_or_finalized
            || self.speech.view().has_sessions
            || self.capture.has_pending_bean_salvage(&self.device, &self.store)
            || dev.dji_case_importing
            || proc_view.has_pending_or_completed
            || (self.is_quitting() && dev.ble_transfer_phase == TransferPhaseTag::Failed);
        let cloud_upload_ok = self.ensure_meeting_audio_upload().is_ok();
        let queued_work = !self.is_quitting()
            && self.processing.has_queued_auto_work(
                &self.store,
                |id| self.record_speech_engine(id),
                cloud_upload_ok,
                self.allows_auto_text_summary(),
            );
        let failure = if self.store.requires_reopen() {
            Some("无法确认保存结果，退出已暂停。请保留应用并恢复存储后处理。".to_string())
        } else if let Some(error) = cap.mic_save_error {
            Some(error.to_owned())
        } else if let Some(error) = &self.drain_error {
            Some(error.clone())
        } else if dev.ble_offline_pull_suspended {
            Some("录音取回已暂停，请重新连接录音豆，或取消退出继续处理。".into())
        } else if dev.ble_transfer_phase == TransferPhaseTag::Failed {
            Some("录音取回失败，退出已暂停。请取消退出后重试取回。".into())
        } else if dev.ble_awaiting_stop && !dev.ble_connected {
            Some("正在等待录音豆确认停止，请恢复连接，或取消退出。".into())
        } else {
            None
        };
        let phase = if !self.is_quitting() {
            "running"
        } else if failure.is_some() {
            "blocked"
        } else if owned_work {
            "draining"
        } else {
            "ready"
        };
        observability::lifecycle::LifecycleState::new(
            owned_work || queued_work || self.store.requires_reopen(),
            phase,
            if self.is_quitting() {
                failure.or_else(|| {
                    (phase == "draining").then(|| "正在结束录音并保存结果，完成后将自动退出。".into())
                })
            } else {
                None
            },
            self.window_request_seq,
            self.window_request_action.clone(),
        )
    }

    pub(crate) fn quit_blocker_codes(&self) -> Vec<&'static str> {
        use koe_engine::session::TransferPhaseTag;
        let dev = self.device.view();
        let cap = self.capture.view();
        let mut blockers = Vec::new();
        if self.store.requires_reopen() {
            blockers.push("store_requires_reopen");
        }
        if cap.mic_save_error.is_some() {
            blockers.push("microphone_save_error");
        }
        if self.drain_error.is_some() {
            blockers.push("drain_error");
        }
        if dev.ble_offline_pull_suspended {
            blockers.push("offline_pull_suspended");
        }
        if dev.ble_transfer_phase == TransferPhaseTag::Failed {
            blockers.push("transfer_failed");
        }
        if dev.ble_awaiting_stop && !dev.ble_connected {
            blockers.push("awaiting_stop_disconnected");
        }
        if cap.has_microphone {
            blockers.push("active_microphone");
        }
        if dev.ble_busy || dev.ble_has_pending_transfer_or_subscribe {
            blockers.push("device_busy");
        }
        if dev.ble_has_pending_captures_or_finalized
            || self.speech.view().has_sessions
            || self.capture.has_pending_bean_salvage(&self.device, &self.store)
        {
            blockers.push("pending_captures");
        }
        let proc_view = self.processing.view(&self.store);
        if proc_view.pending_count > 0 {
            blockers.push("pending_provider_work");
        }
        if proc_view.completed_count > 0 {
            blockers.push("completed_queue_nonempty");
        }
        if dev.dji_case_importing {
            blockers.push("dji_import");
        }
        blockers
    }

    pub(crate) fn lifecycle_dto(&self) -> observability::lifecycle::LifecycleSnapshotDto {
        self.lifecycle_state().into_dto()
    }

    pub(crate) fn save_captures(&mut self, now: u64) -> Result<(), String> {
        let result = self
            .process_capture_events(now)
            .and_then(|()| self.save_device_recordings(now));
        if let Err(error) = &result {
            self.drain_error = Some(error.clone());
        }
        result
    }

    fn with_speech<R>(
        &mut self,
        poll: bool,
        op: impl FnOnce(&mut speech::SpeechState, &mut SpeechHost<'_>) -> R,
    ) -> R {
        let replay_mode = self.env.is_replay_mode();
        let cloud_configured = self.cloud_asr_configured();
        let upload_blocked = self.ensure_meeting_audio_upload().err();
        let asr_key = self.active_asr_key().to_owned();
        let mut error_out = None;
        let result = {
            let mut host = SpeechHost {
                store: &mut self.store,
                job_seq: &mut self.job_seq,
                replay_mode,
                cloud_configured,
                upload_blocked: upload_blocked.as_deref(),
                asr_key: &asr_key,
                notice: &mut self.notice,
                error_out: &mut error_out,
            };
            op(&mut self.speech, &mut host)
        };
        if self.store.requires_reopen() {
            self.processing.mark_reopen_required();
        }
        if let Some(err) = error_out {
            self.set_error(err);
        }
        if poll {
            self.poll_captures();
        }
        result
    }

    pub(crate) fn capture_saved(&mut self, id: &str) -> bool {
        self.capture.clear_unsaved_bean_cleanup(id);
        self.speech.mark_saved(id, false)
    }

    pub(crate) fn poll_captures(&mut self) -> bool {
        let processing = &self.processing;
        let outcome = self
            .speech
            .poll_sessions(&mut self.store, &self.root, |id| {
                processing.local_opus_window_offset(id)
            });
        if self.store.requires_reopen() {
            self.processing.mark_reopen_required();
        }
        let mut changed = outcome.changed;
        for id in outcome.final_record_ids {
            self.capture.observe_live_minutes_final(&id);
        }
        self.capture.prune_live_minutes_schedules(&self.speech);
        for id in outcome.deferred_ready_ids {
            if !self.processing.is_auto_transcribe_queued(&id) {
                self.processing.enqueue_auto_transcribe([id]);
                changed = true;
            }
        }
        for id in outcome.completed_ids {
            self.processing.queue_auto_summarize(id);
        }
        if changed && !outcome.changed {
            self.speech.bump_caption_revision();
        }
        if let Some(drain_err) = outcome.drain_error {
            self.drain_error = Some(drain_err);
        }
        match outcome.error_action {
            Some(Some(err)) => self.set_error(err),
            Some(None) => self.clear_error(),
            None => {}
        }
        changed
    }

    /// Returns read-only views of all active on-device speech transcription sessions.
    #[must_use]
    pub fn active_local_speech_jobs(&self) -> Vec<LocalSpeechJobView> {
        self.speech.active_local_speech_jobs()
    }

    /// Transfers a bounded FIFO batch of typed Apple recognition effects to its native adapter.
    pub fn drain_local_asr_effects(&mut self) -> Vec<LocalAsrEffect> {
        self.speech.drain_local_asr_effects()
    }

    /// Transfers a bounded FIFO batch of Apple recognition effects as binary C ABI frames.
    pub fn drain_local_asr_binary(&mut self) -> Vec<u8> {
        self.speech.drain_local_asr_binary()
    }

    pub(crate) fn record_speech_engine(&self, id: &str) -> SpeechEngine {
        speech::record_speech_engine(&self.store, id)
    }

    pub(crate) fn speech_ready(&self, engine: &SpeechEngine) -> bool {
        self.speech
            .speech_ready(engine, self.cloud_asr_configured(), false)
    }

    pub(crate) fn can_admit_local_file_speech(&self, engine: &SpeechEngine) -> bool {
        self.speech
            .speech_ready(engine, self.cloud_asr_configured(), true)
    }

    pub(crate) fn configure_speech(
        &mut self,
        engine: &str,
        model_id: Option<String>,
    ) -> Result<(), String> {
        let replay_mode = self.env.is_replay_mode();
        let result = self.speech.apply_model_command(
            &mut self.store,
            SpeechModelCommand::Configure {
                engine,
                model_id,
                replay_mode,
            },
            &mut self.notice,
        );
        if self.store.requires_reopen() {
            self.processing.mark_reopen_required();
        }
        result
    }

    pub(crate) fn prepare_speech_model(&mut self, id: &str) -> Result<(), String> {
        let replay_mode = self.env.is_replay_mode();
        self.speech.apply_model_command(
            &mut self.store,
            SpeechModelCommand::Prepare {
                model_id: id,
                replay_mode,
            },
            &mut self.notice,
        )
    }

    pub(crate) fn cancel_speech_model(&mut self) {
        let _ = self.speech.apply_model_command(
            &mut self.store,
            SpeechModelCommand::Cancel,
            &mut self.notice,
        );
    }

    pub(crate) fn speech_dto(&self) -> speech::SpeechSnapshotDto<'_> {
        let mut dto = self.speech.speech_dto(&self.store);
        if self.is_ios() {
            dto.supports_downloaded_models = Some(false);
            dto.prepare_request_seq = self.processing.prepare_request_seq();
            dto.pending_retry_record_id = self.pending_speech_retry();
            dto.blocker = self.speech_blocker(
                dto.pending_retry_record_id
                    .or_else(|| self.selected_speech_member()),
            );
        }
        dto
    }

    pub(crate) fn live_caption_dto(&self) -> Option<speech::LiveCaptionDto<'_>> {
        self.speech.live_caption_dto(&self.store)
    }

    pub(crate) fn local_capture_record_ids(&self) -> std::collections::BTreeSet<String> {
        self.speech
            .session_summaries()
            .into_iter()
            .filter(|s| !s.is_cloud)
            .map(|s| s.id.clone())
            .collect()
    }

    pub(crate) fn cancel_cloud_captures(&mut self) {
        self.speech.cancel_cloud_captures();
    }

    pub(crate) fn cancel_capture_speech(&mut self, id: &str) {
        self.speech.cancel_capture_speech(id);
    }

    pub(crate) fn start_file_speech(&mut self, id: &str, pcm: Vec<u8>) -> Result<(), String> {
        self.start_file_speech_tracks(
            id,
            vec![FileSpeechTrack {
                pcm,
                offset_ms: 0,
                speaker: None,
            }],
        )
    }

    pub(crate) fn start_file_speech_tracks(
        &mut self,
        id: &str,
        tracks: Vec<FileSpeechTrack>,
    ) -> Result<(), String> {
        self.with_speech(true, |speech, host| {
            speech.start_file_speech_tracks(host, id, tracks)
        })
    }

    pub(crate) fn feed_speech(
        &mut self,
        id: &str,
        pcm16: &[u8],
        source: Option<command::CaptureOrigin>,
    ) -> Result<(), String> {
        self.with_speech(true, |speech, host| speech.feed_speech(host, id, pcm16, source))
    }

    pub(crate) fn feed_dual_lane_speech(
        &mut self,
        id: &str,
        lane: &str,
        offset_ms: u64,
        pcm16: &[u8],
        source: Option<command::CaptureOrigin>,
    ) -> Result<(), String> {
        self.with_speech(true, |speech, host| {
            speech.feed_dual_lane_speech(host, id, lane, offset_ms, pcm16, source)
        })
    }

    pub(crate) fn finish_speech(&mut self, id: &str) {
        self.with_speech(true, |speech, host| {
            speech.finish_speech(host, id);
        });
    }

    pub(crate) fn poll_speech_timers(&mut self, elapsed_ms: u64) -> bool {
        self.with_speech(false, |speech, host| speech.poll_timers(host, elapsed_ms))
    }

    fn apply_local_asr_input(&mut self, event: LocalAsrInput) -> Result<(), String> {
        self.with_speech(true, |speech, host| speech.apply_local_asr_event(host, event))
    }

    pub(crate) fn local_asr_readiness(
        &mut self,
        state: command::Readiness,
        message: String,
    ) -> Result<(), String> {
        self.apply_local_asr_input(LocalAsrInput::Readiness { state, message })
    }

    pub(crate) fn local_asr_result(
        &mut self,
        operation_id: u64,
        text: String,
        start_ms: u64,
        end_ms: u64,
        is_final: bool,
    ) -> Result<(), String> {
        self.apply_local_asr_input(LocalAsrInput::Result {
            operation_id,
            text,
            start_ms,
            end_ms,
            is_final,
        })
    }

    pub(crate) fn local_asr_finished(&mut self, operation_id: u64) {
        let _ = self.apply_local_asr_input(LocalAsrInput::Finished { operation_id });
    }

    pub(crate) fn local_asr_failed(&mut self, operation_id: u64, message: String) {
        let _ = self.apply_local_asr_input(LocalAsrInput::Failed {
            operation_id,
            message,
        });
    }

    #[cfg(all(test, feature = "offline-speech"))]
    pub(crate) fn mark_downloaded_model_ready_for_test(&mut self, model_id: &str) {
        self.speech.mark_downloaded_model_ready_for_test(model_id);
    }

    #[cfg(all(test, feature = "offline-speech"))]
    pub(crate) fn drain_offline_worker_slots_for_test(&mut self) -> usize {
        self.speech.drain_offline_worker_slots_for_test()
    }

    #[cfg(test)]
    pub(crate) fn accept_offline_speech_event(
        &mut self,
        event: koe_client_providers::OfflineSpeechEvent,
    ) {
        self.with_speech(true, |speech, host| {
            speech.accept_offline_speech_event(host, event);
        });
    }

    #[cfg(all(test, feature = "offline-speech"))]
    pub(crate) fn test_drive_speech_files(&mut self) -> bool {
        self.with_speech(true, |speech, host| speech.test_drive_speech_files(host))
    }

    #[cfg(all(test, feature = "offline-speech"))]
    pub(crate) fn test_poll_offline_speech(&mut self) -> bool {
        self.with_speech(true, |speech, host| speech.test_poll_offline_speech(host))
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

    /// Returns lightweight committed metadata for one recording without hydrating segments.
    #[must_use]
    pub fn record_header(&self, id: &str) -> Option<&RecordHeader> {
        self.store.record_header(id)
    }

    fn is_ios(&self) -> bool {
        self.platform.kind == host::platform::HostPlatformKind::Ios
    }

    fn entry_id<'a>(&'a self, id: &'a str) -> &'a str {
        self.store.voice_note_entry_id(id).unwrap_or(id)
    }

    /// Queries lightweight committed recording headers matching `query` in deterministic identifier order.
    #[must_use]
    pub fn query_headers(&self, query: RecordQuery) -> Vec<&RecordHeader> {
        self.store.query_headers(query)
    }

    /// Returns one committed recording by identifier.
    #[must_use]
    pub fn record(&self, id: &str) -> Option<std::sync::Arc<ProductRecord>> {
        self.store.record(id)
    }

    /// Queries committed recordings matching `query` in deterministic identifier order.
    #[must_use]
    pub fn query_records(&self, query: RecordQuery) -> Vec<std::sync::Arc<ProductRecord>> {
        self.store.query_records(query)
    }

    /// Returns how many times the underlying store hydrated the full recording corpus.
    #[must_use]
    pub fn store_full_hydration_count(&self) -> u64 {
        self.store.full_hydration_count()
    }

    fn trash_countdown_dirty(&self, eff_now: u64, last_projected_now_sec: u64) -> bool {
        self.store.state().has_trashed_records
            && self
                .store
                .query_headers(RecordQuery::Trashed)
                .into_iter()
                .any(|h| {
                    last_projected_now_sec == 0
                        || projection::trash_remaining_days(h, eff_now)
                            != projection::trash_remaining_days(h, last_projected_now_sec)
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
                    if self.device.ble_event_changes_link(event, connection_id) {
                        self.close_all_day_bean_ble(now);
                    }
                }
                self.dispatch_message(message, now)
            })
        };
        match result {
            Ok(()) => self.reset_poll_retry_backoff(),
            Err(error) => self.set_error(error),
        }
        self.generation = self.generation.saturating_add(1);
        self.flight_recorder.record(recorded_input, self.generation);
        self.snapshot_json(now)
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
        let prev_mic_meta = self.capture.mic_pcm_meta(lane);
        let prev_drafts = self.speech.projection_fingerprint();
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
            Ok(()) => {
                self.reset_poll_retry_backoff();
                self.capture
                    .reconcile_session(&self.root, &self.store, &self.device, &self.speech)
            }
            Err(ref error) => {
                self.set_ingest_error(error.clone());
                false
            }
        };
        self.generation = self.generation.saturating_add(1);
        self.flight_recorder.record(recorded_input, self.generation);
        let Some(mic_receipt) = self.capture.mic_pcm_receipt(
            record_id,
            session_id,
            lane,
            prev_mic_meta.as_ref(),
        ) else {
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
            && sequence.checked_add(1) == Some(mic_receipt.next_sequence)
            && !mic_receipt.has_lane_error
        {
            self.clear_ingest_error();
            PcmIngestStatus::Accepted
        } else {
            PcmIngestStatus::Rejected
        };
        let cap = self.capture.view();
        let clean = status == PcmIngestStatus::Accepted
            && last_projected_now_sec > 0
            && eff_now > 0
            && today.is_some()
            && today == prev_day
            && !entry.trash_reconciled
            && !trash_countdown_dirty
            && self.store.state().revision == entry.revision
            && self.speech.view().caption_revision == entry.caption_revision
            && self.lifecycle_state() == entry.lifecycle
            && !session_reconciled
            && cap.state_fingerprint == entry.capture_state
            && mic_receipt.unchanged
            && self.error == prev_error
            && self.notice == prev_notice
            && self.speech.projection_fingerprint() == prev_drafts;
        PcmIngestReceipt {
            generation: self.generation,
            prev_generation,
            next_sequence: mic_receipt.next_sequence,
            duration_ms: mic_receipt.duration_ms,
            now_epoch_sec: eff_now,
            level_milli: mic_receipt.level_milli,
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
        let session_reconciled = self.capture.reconcile_session(&self.root, &self.store, &self.device, &self.speech);
        let post_hook_changed =
            session_reconciled || self.capture.view().state_fingerprint != entry.capture_state;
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

        let listening_dirty = self.remember_listening(record_id, clamped_pos, is_playing);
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
            needs_full_snapshot: clock_dirty || listening_dirty,
        }
    }

    fn finish_store_commit<T>(
        &mut self,
        result: Result<T, koe_client_services::product_store::StoreError>,
    ) -> Result<T, String> {
        let mapped = result.map_err(|e| {
            if matches!(
                e,
                koe_client_services::product_store::StoreError::CommitUncertain(_)
                    | koe_client_services::product_store::StoreError::Unavailable
            ) {
                self.processing.mark_reopen_required();
            }
            e.to_string()
        });
        if mapped.is_ok() {
            self.reset_poll_retry_backoff();
        }
        mapped
    }

    #[cfg(test)]
    fn commit<T>(
        &mut self,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, String> {
        let result = self.store.transact(change);
        self.finish_store_commit(result)
    }

    fn commit_meta_and_items<T>(
        &mut self,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, String> {
        let result = self.store.transact_meta_and_items(change);
        self.finish_store_commit(result)
    }

    fn commit_item<T>(
        &mut self,
        item_id: &str,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, String> {
        let result = self.store.transact_item(item_id, change);
        self.finish_store_commit(result)
    }

    fn commit_record<T>(
        &mut self,
        record_id: &str,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, String> {
        let result = self.store.transact_record(record_id, change);
        self.finish_store_commit(result)
    }

    fn commit_records<T, S: AsRef<str>>(
        &mut self,
        record_ids: &[S],
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, String> {
        let result = self.store.transact_records(record_ids, change);
        self.finish_store_commit(result)
    }

    fn commit_purge<T, S: AsRef<str>>(
        &mut self,
        target_ids: &[S],
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, String> {
        let result = self.store.transact_purge(target_ids, change);
        let receipt = self.finish_store_commit(result)?;
        for id in target_ids {
            if self.store.record_header(id.as_ref()).is_none() {
                processing::cloud_asr::clear(&self.root, id.as_ref());
            }
        }
        Ok(receipt)
    }


    pub(crate) fn release_to_phone_block_reason(&self) -> Option<&'static str> {
        let is_macos = self.platform.kind == host::platform::HostPlatformKind::Macos;
        if self.is_quitting() || self.store.requires_reopen() {
            return Some("当前状态暂不可释放录音豆蓝牙控制权");
        }
        let dev = self.device.view();
        let cap = self.capture.view();
        if self.is_bean_meeting_recording()
            || cap.bean_single_shot_mode.is_some()
            || cap.all_day_is_bean
            || dev.ble_pending_realtime_subscribe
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
        self.capture.reset_bean_preference_if_needed();
    }

    fn disconnect_device_session(&mut self, now: u64) -> Result<(), String> {
        self.close_all_day_bean_ble(now);
        let _ = self.device.apply_ble_command(BleCommand::Disconnect, &self.env);
        self.save_captures(now)?;
        Ok(())
    }

    fn go(&mut self, location: Location) {
        self.selection.go(location);
    }

    fn open_record(&mut self, id: &str, segment: Option<String>) -> Result<(), String> {
        let header = self.store.record_header(id).ok_or("记录不存在")?;
        header.ensure_live().map_err(|e| e.to_string())?;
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
        self.commit_record(&id, |workspace| {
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
        let item_id = self.commit_record(record_id, |w| {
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
        self.commit_record(record_id, |w| w.add_highlight(source))
    }

    pub(crate) fn enter_runtime_step(&mut self, now: u64) -> RuntimeStepEntry {
        let day_changed = self.advance_clock(now);
        let lifecycle = self.lifecycle_state();
        let revision = self.store.state().revision;
        let error = self.error.clone();
        let cap = self.capture.view();
        let capture_state = cap.state_fingerprint;
        let caption_revision = self.speech.view().caption_revision;
        let trash_reconciled = if !self.is_quitting() {
            self.reconcile_expired_trash(now)
        } else {
            false
        };
        RuntimeStepEntry {
            day_changed,
            trash_reconciled,
            revision,
            caption_revision,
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
        self.finish_runtime_step_outcome(entry, extra_changed).0
    }

    fn finish_runtime_step_outcome(
        &mut self,
        entry: RuntimeStepEntry,
        extra_changed: bool,
    ) -> (bool, bool) {
        let session_reconciled = self.capture.reconcile_session(&self.root, &self.store, &self.device, &self.speech);
        let cap = self.capture.view();
        let non_error_progress = extra_changed
            || entry.day_changed
            || session_reconciled
            || entry.capture_state != cap.state_fingerprint
            || entry.revision != self.store.state().revision
            || entry.caption_revision != self.speech.view().caption_revision;
        let changed = non_error_progress
            || entry.trash_reconciled
            || entry.error != self.error
            || entry.lifecycle != self.lifecycle_state();
        if changed {
            self.generation = self.generation.saturating_add(1);
        }
        (changed, non_error_progress)
    }

    /// Feeds real platform notifications into the existing protocol engine.
    pub fn ingest_ble_chunk(&mut self, bytes: &[u8], now: u64) {
        self.env.note_now_sec(now);
        let generation_before = self.generation;
        let initializes_clock = self.last_now_sec == 0 && now > 0;
        let recorded_ble = self
            .device
            .prepare_ble_flight_record(bytes, &mut self.flight_recorder);
        let entry = self.enter_runtime_step(now);
        let transfer_before = self.device.begin_ble_step();
        let notice_before = self.notice.clone();
        let changed = if self.capture.view().all_day_is_bean {
            self.flight_recorder.begin_bean_checkpoints();
            self.ingest_all_day_bean_ble(bytes, now)
        } else {
            let changed = self.device.ingest_ble_chunk(bytes, now);
            if let Err(error) = self.save_captures(now) {
                self.set_error(error);
            }
            changed
        };
        let progress_changed = self.device.finish_ble_chunk_progress(
            &transfer_before,
            changed,
            recorded_ble.0.iter().any(|frame| frame.is_file_head()),
        );
        let auto_pull_started = self.maybe_start_auto_offline_pull();
        let throttle_ble_progress = self.device.view().ble_throttle_progress;
        if changed || auto_pull_started {
            self.reset_poll_retry_backoff();
        }
        self.finish_runtime_step(
            entry,
            progress_changed
                || auto_pull_started
                || (throttle_ble_progress && self.notice != notice_before),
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
        let gen_before = self.generation;
        let _ = self.ingest_dji_usb_bytes_inner(bytes, now);
        if self.generation != gen_before {
            self.reset_poll_retry_backoff();
        }
        self.generation
    }
    /// Advances protocol deadlines and consumes completed provider work.
    pub fn poll_timers(&mut self, elapsed_ms: u64, now: u64) {
        if self.readonly_fast {
            return;
        }
        if std::mem::take(&mut self.startup_audio_housekeeping_pending) {
            self.reclaim_cold_opus_wavs();
            self.capture.refresh_audio_storage(&self.root);
        }
        if let Some(model_id) = self.startup_speech_prep_model.take() {
            if !self.is_ios() && matches!(
                &self.store.state().provider.speech_engine,
                SpeechEngine::Downloaded(id) if *id == model_id
            ) && !self.speech.speech_ready(&SpeechEngine::Downloaded(model_id.clone()), false, false)
            {
                let _ = self.prepare_speech_model(&model_id);
            }
        }
        self.env.note_now_sec(now);
        self.poll_retry_remaining_ms = self.poll_retry_remaining_ms.saturating_sub(elapsed_ms);
        let had_immediate_before = self.has_immediate_work(now);
        let rev_before = self.store.state().revision;
        let gen_before = self.generation;
        let transfer_before = self.device.view().ble_transfer;
        let entry = self.enter_runtime_step(now);
        self.drain_error = None;
        let undo_expired = self.tick_undo_trash(elapsed_ms);
        let (mut changed, drained) = if self.capture.view().all_day_is_bean {
            self.drain_all_day_bean_ble(now)
        } else {
            (false, true)
        };
        if drained {
            match self.device.tick_ble(elapsed_ms.min(60_000), now) {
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
        let mut completed = self.poll_speech_timers(elapsed_ms)
            | self.poll_provider()
            | self.poll_captures();
        changed |= self.poll_inbox_on_timer(elapsed_ms, now);
        let analysis_progressed = self.drive_analysis_queue();
        self.drive_live_minutes(elapsed_ms);
        completed |= self.maybe_start_auto_offline_pull();
        changed |= self.poll_library_backup(now);
        changed |= self
            .sweep_expired_local_audio(self.effective_now_sec(now))
            .removed_files
            > 0;
        let dev = self.device.view();
        let (_, non_error_progress) = self.finish_runtime_step_outcome(
            entry,
            changed
                || completed
                || undo_expired
                || (dev.ble_throttle_progress && transfer_before != dev.ble_transfer),
        );
        let stalled_immediate = self.drain_error.is_some()
            || (had_immediate_before
                && self.has_immediate_work(now)
                && self.store.state().revision == rev_before
                && !analysis_progressed
                && (self.generation == gen_before || !non_error_progress));
        if stalled_immediate {
            self.poll_retry_backoff_ms = if self.poll_retry_backoff_ms == 0 {
                POLL_RETRY_INITIAL_MS
            } else {
                self.poll_retry_backoff_ms
                    .saturating_mul(2)
                    .min(POLL_RETRY_MAX_MS)
            };
            self.poll_retry_remaining_ms = self.poll_retry_backoff_ms;
        } else {
            self.reset_poll_retry_backoff();
        }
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
        self.device.view().ble_busy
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
        self.device.drain_outbound_ble()
    }
    /// Serializes an immutable projection without changing domain state.
    pub fn snapshot_json(&self, now: u64) -> String {
        self.projection_cache
            .serialize_snapshot_json(&self.project_dto(now))
    }
    /// Structured read-only projection for native and CLI clients.
    pub fn snapshot(&self, now: u64) -> Value {
        serde_json::to_value(self.project_dto(now)).unwrap_or(Value::Null)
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
        let mut pending_jobs = self.processing.pending_mcp_jobs();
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
        let header = self.store.record_header(record_id).filter(|h| h.is_live())?;
        match action {
            "transcribe" => {
                if header.is_analysis_pending()
                    || self.speech.record_status(record_id).is_active
                    || self.processing.has_pending_transcription(record_id)
                {
                    return Some("already_processing");
                }
                if self.processing.is_auto_transcribe_queued(record_id) {
                    return Some("already_queued");
                }
                let can_resume_local_partial = self.record_speech_engine(record_id)
                    != SpeechEngine::Cloud
                    && header.has_recoverable_partial_transcription();
                if header.segment_count() > 0 && !can_resume_local_partial {
                    return Some("already_transcribed");
                }
                None
            }
            "summarize" => {
                if header.is_analysis_pending()
                    || self.processing.has_pending_summary(record_id)
                {
                    return Some("already_processing");
                }
                if self.processing.is_auto_summarize_queued(record_id) {
                    return Some("already_queued");
                }
                if header.has_minutes() && !header.is_minutes_stale() {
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
        self.reset_poll_retry_backoff();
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
        match &result {
            Ok(()) => self.reset_poll_retry_backoff(),
            Err(error) => self.set_error(error.clone()),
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
            Ok(value) => {
                self.reset_poll_retry_backoff();
                Ok((value, self.generation))
            }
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
    /// Returns the canonical 28-tool MCP schema array exposed by Koe.
    #[must_use]
    pub fn mcp_tool_definitions() -> Vec<Value> {
        mcp_surface::tool_definitions()
    }
    /// Returns the JSON-RPC `tools/list` result payload (`{"tools": [...]}`).
    #[must_use]
    pub fn mcp_tools_list() -> Value {
        mcp_surface::tools_list()
    }
    /// Returns whether an MCP tool is strictly read-only and safe to retry on disconnect.
    #[must_use]
    pub fn is_mcp_read_only_tool(name: &str) -> bool {
        mcp_surface::is_read_only_tool(name)
    }

    /// Overrides the all-day VAD segmenter configuration (and derived Bean hard cap) for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_all_day_vad_config(&mut self, config: koe_engine::VadSegmenterConfig) {
        self.capture.set_all_day_vad_config(config);
        self.device.set_offline_all_day_vad_config(config);
    }

    /// Overrides the offline Bean duration threshold separating QuickNote from AllDay for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_offline_all_day_min_duration_ms(&mut self, ms: u64) {
        self.device.set_offline_all_day_min_duration_ms(ms);
    }

    /// Overrides the DJI charging-case duration threshold separating QuickNote from AllDay for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_dji_import_all_day_threshold_ms(&mut self, ms: u64) {
        self.device.set_dji_import_all_day_threshold_ms(ms);
    }

    /// Overrides the bounded transcription window duration for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_transcription_window_ms(&mut self, ms: u64) {
        self.processing.set_transcription_window_ms(ms);
        self.device.set_transcription_window_ms(ms);
    }

    pub(crate) fn window_request_state(&self) -> (u64, Option<&str>) {
        (self.window_request_seq, self.window_request_action.as_deref())
    }

    pub(crate) fn request_window_action(&mut self, action: &str) -> (u64, u64) {
        self.window_request_seq = self.window_request_seq.saturating_add(1);
        self.window_request_action = Some(action.to_owned());
        self.generation = self.generation.saturating_add(1);
        (self.window_request_seq, self.generation)
    }

    pub(crate) fn ensure_opus_preview(&mut self, id: &str) -> Result<bool, String> {
        let marks_ms: Vec<u64> = self
            .store
            .record(id)
            .map(|r| r.aggregate.bookmarks.clone())
            .unwrap_or_default();
        let materialized = self.device.ensure_opus_preview(&self.root, id, &marks_ms)?;
        if materialized {
            self.reclaim_cold_opus_wavs_protecting(id);
            self.refresh_audio_storage_summary();
        }
        Ok(materialized)
    }

    pub(crate) fn maybe_start_auto_offline_pull(&mut self) -> bool {
        if let Some(error) = self.device.take_failed_transcribe_pull() {
            self.set_error(error);
        }
        if let Err(error) =
            self.device
                .reconcile_catalog_history(&self.root, &self.store, self.last_now_sec)
        {
            self.set_error(error);
        }
        let quitting = self.is_quitting();
        let window = u64::from(self.effective_audio_retention_days()) * 86_400;
        let auto_sync_cutoff_epoch_sec =
            (window > 0 && self.last_now_sec > window).then(|| self.last_now_sec - window);
        let evicted_bean_ids = self.retention.evicted_bean_file_ids();
        let salvage = quitting.then(|| self.capture.unsaved_cleanup_candidates());
        let (started, skip_error) = self.capture.with_bean_queues_mut(|active, targets| {
            self.device.maybe_start_auto_offline_pull(
                &self.root,
                &self.store,
                evicted_bean_ids,
                auto_sync_cutoff_epoch_sec,
                salvage.as_deref(),
                (active, targets),
                self.last_now_sec,
            )
        });
        if let Some(error) = skip_error {
            self.set_error(error);
        }
        started
    }

    pub(crate) fn save_device_recordings(&mut self, now: u64) -> Result<(), String> {
        loop {
            let realtime_group = self
                .capture
                .all_day_group(&self.store, command::CaptureOrigin::Bean);
            let realtime_mode = self
                .capture
                .view()
                .bean_single_shot_mode
                .map(command::CaptureMode::to_record_mode);
            let result = self.capture.with_bean_queues_mut(|active, targets| {
                self.device.save_next_device_recording(SaveRecordingContext {
                    root: &self.root,
                    store: &mut self.store,
                    active,
                    targets,
                    realtime_group,
                    realtime_mode,
                    now,
                })
            });
            if result.reopen_required {
                self.processing.mark_reopen_required();
            }
            if result.storage_dirty {
                self.refresh_audio_storage_summary();
            }
            let Some(saved) = result.saved? else {
                break;
            };
            if saved.was_trashed {
                self.clear_undo_trash_for(&saved.id);
            }
            self.clear_error();
            self.notice = Some(saved.notice.into());
            if saved.reset_live_speech {
                self.processing
                    .cancel_all_transcriptions_for_record(&saved.id);
                self.cancel_capture_speech(&saved.id);
            }
            let had_live = self.capture_saved(&saved.id);
            self.reclaim_cold_opus_wavs_protecting(&saved.id);
            self.refresh_audio_storage_summary();
            if self.device.skip_auto_transcribe_on_save(&saved, &self.root) {
                continue;
            }
            let already_transcribed = self.store.record_header(&saved.id).is_some_and(|h| {
                h.segment_count() > 0 && !h.has_recoverable_partial_transcription()
            });
            // Only the last saved member can consume the intent for the entire file.
            if let Some(fid) = saved
                .completed_file
                .filter(|fid| self.device.queued_for_transcribe(*fid))
            {
                self.enqueue_speech_members(self.pending_members(&saved.id));
                self.device.finish_transcribe_file(fid);
            }
            if saved.should_auto_transcribe && !had_live && !already_transcribed {
                self.processing.enqueue_auto_transcribe([saved.id]);
            }
        }
        Ok(())
    }

    pub(crate) fn is_bean_meeting_recording(&self) -> bool {
        let dev = self.device.view();
        dev.ble_recording_active
            || dev.ble_awaiting_stop
            || matches!(dev.ble_transfer_phase, TransferPhaseTag::StreamingRealtime)
    }

    pub(crate) fn refresh_audio_storage_summary(&mut self) {
        self.device.invalidate_audio_inventory();
        self.capture.refresh_audio_storage(&self.root);
    }

    pub(crate) fn capture_selection(&self) -> CaptureSelection {
        let dev = self.device.view();
        self.capture.selection(
            &dev,
            &self.platform,
            self.is_quitting() || self.store.requires_reopen(),
            self.is_bean_meeting_recording(),
        )
    }

    pub(crate) fn bean_control_owner(&self) -> device::BeanControlOwner {
        self.device
            .bean_control_owner(self.store.state().ble_auto_connect)
    }

    pub(crate) fn local_date(&self, epoch: u64) -> Option<chrono::NaiveDate> {
        self.env.local_date(epoch)
    }
}
