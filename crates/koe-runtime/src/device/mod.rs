mod custody;
mod dji;
mod dji_case;
mod replay;

pub(crate) use custody::SaveRecordingContext;
#[cfg(test)]
pub(crate) use custody::OFFLINE_ALL_DAY_MIN_DURATION_MS;
pub(crate) use dji::{
    DjiConfigPatch, DjiSnapshotDto, DjiTxRecordingIntent, DjiUsbAdapterEvent,
    DjiUsbIngestOutcome, DjiUsbInput,
};
pub(crate) use dji_case::{AudioInventoryUpdate, DjiImportContext, DjiRecordingSource};
pub(crate) use replay::BleReplay;

use crate::observability::{
    env::RuntimeEnv,
    flight_recorder::{FlightRecorder, ScrubbedBleFrame},
};
use koe_client_providers::{
    D3200WifiClient, D3200WifiTlsMode, D3200WifiTransferConfig, WakeupSignal,
};
use koe_client_services::product_store::{ProductStore, RecordHeader};
use koe_engine::{
    commands::DeviceCommands,
    frame::DecodedPacket,
    product::{ProductError, ProductWorkspace},
    protocol::{
        binding::{BindingAuthState, BindingCredentials},
        wifi::{WifiSoftApEndpoint, WifiSyncOptions, WifiSyncReceipt},
    },
    session::{
        CaptureEvent, ConnectionPhaseTag, FinalizedRecording, OfflinePullStaging, RecordingEntry,
        SessionIngestOutcome, TransferPhaseTag, TransferSnapshot, TransportSession,
        VerifiedCustodyReceipt,
    },
    transport::OPUS_FRAME_BYTES,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    path::Path,
};

const MAX_MANUAL_PULL_QUEUE: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DeviceModalState {
    #[default]
    Hidden,
    ConnectGuide,
    Onboarding {
        step: u8,
    },
}

struct OnboardingStepSpec {
    title: &'static str,
    subtitle: &'static str,
    image_name: &'static str,
    highlight_target: &'static str,
    primary_label: &'static str,
}

const ONBOARDING_STEPS: [OnboardingStepSpec; 5] = [
    OnboardingStepSpec { title: "连接成功", subtitle: "录音豆与充电仓已就绪", image_name: "guide_connect_device", highlight_target: "none", primary_label: "继续" },
    OnboardingStepSpec { title: "开始录音", subtitle: "按一下录音豆侧边按键即可开始或结束录音", image_name: "guide_record", highlight_target: "record_button", primary_label: "下一步" },
    OnboardingStepSpec { title: "标记重点", subtitle: "录音过程中双击录音豆正面面板，自动标记关键时刻", image_name: "guide_mark", highlight_target: "center", primary_label: "下一步" },
    OnboardingStepSpec { title: "佩戴麦克风", subtitle: "支持衣领夹持或磁吸佩戴，保持麦克风朝向说话人", image_name: "guide_wear", highlight_target: "none", primary_label: "下一步" },
    OnboardingStepSpec { title: "下载录音", subtitle: "连接后查看离线录音。取回后到「记录」回听，转写和整理取决于服务设置。", image_name: "guide_sync", highlight_target: "none", primary_label: "我知道了" },
];

pub(crate) struct DeviceHub {
    dji_case: dji_case::DjiCase,
    dji: dji::DjiRuntime,
    session: TransportSession,
    awaiting_stop: bool,
    connection: Option<String>,
    device_name: Option<String>,
    modal: DeviceModalState,
    guide_user_requested: bool,
    onboarding_shown_in_session: bool,
    outbound: Vec<Vec<u8>>,
    finalized: Vec<FinalizedRecording>,
    explicitly_disconnected: bool,
    explicit_disconnect_count: u64,
    captures: VecDeque<CaptureEvent>,
    auto_pull_attempted: std::collections::BTreeSet<u32>,
    queued_transcribe_device_key: Option<String>,
    queued_transcribe_files: BTreeMap<u32, u32>,
    skip_auto_transcribe_on_save: std::collections::BTreeSet<u32>,
    manual_pull_queue: VecDeque<u32>,
    manual_pull_durations: HashMap<u32, u32>,
    manual_pull_known_trashed: HashMap<u32, usize>,
    active_pull_is_manual: bool,
    resume_after_disconnect: bool,
    preempting: bool,
    allow_historical_auto_pull: bool,
    throttle_ble_progress: bool,
    immediate_ble_change: bool,
    pending_start_ms: u64,
    handshake_retry_ms: u64,
    handshake_retried: bool,
    status_poll_elapsed_ms: u64,
    audio_inventory_cache: custody::AudioInventoryCache,
    auto_pull_idle_key: Option<custody::AutoPullIdleKey>,
    catalog_history: custody::CatalogHistory,
    #[cfg(any(test, feature = "test-support"))]
    offline_all_day_min_duration_ms_override: Option<u64>,
    #[cfg(any(test, feature = "test-support"))]
    offline_all_day_vad_config_override: Option<koe_engine::VadSegmenterConfig>,
    #[cfg(any(test, feature = "test-support"))]
    transcription_window_ms_override: Option<u64>,
    #[cfg(test)]
    auto_pull_evals: std::cell::Cell<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BeanControlOwner {
    ThisDevice,
    Released,
}

impl DeviceHub {
    fn reset_failed_transfer_if_idle(&mut self, quitting: bool) {
        if !quitting
            && matches!(
                self.session.transfer.phase,
                TransferPhaseTag::Failed
            )
        {
            self.session.reset_active_transfer();
            self.active_pull_is_manual = false;
        }
    }

    fn stop_recording(&mut self) {
        if self.awaiting_stop {
            self.outbound.push(DeviceCommands::pause_record());
            return;
        }
        self.awaiting_stop |= self.session.device_recording_active
            || self.session.pending_realtime_subscribe
            || (self.session.active_is_realtime && !self.session.transfer.quiet_draining);
        let outcome = self.session.stop_realtime_recording();
        self.accept(outcome);
    }

    pub(super) fn is_connected(&self) -> bool {
        self.session.status().authenticated
    }

    fn open_guide(&mut self) {
        if self.is_connected() {
            self.modal = DeviceModalState::Onboarding { step: 0 };
            self.outbound.push(DeviceCommands::get_device_info());
        } else {
            self.modal = DeviceModalState::ConnectGuide;
            self.guide_user_requested = true;
        }
    }

    fn onboarding_next(&mut self) {
        self.modal = match self.modal {
            DeviceModalState::Onboarding { step }
                if usize::from(step) + 1 < ONBOARDING_STEPS.len() =>
            {
                DeviceModalState::Onboarding { step: step + 1 }
            }
            _ => DeviceModalState::Hidden,
        };
        self.guide_user_requested = false;
    }

    fn close_guide(&mut self) {
        self.modal = DeviceModalState::Hidden;
        self.guide_user_requested = false;
    }

    fn refresh(&mut self, now: u64) {
        self.auto_pull_attempted.clear();
        self.auto_pull_idle_key = None;
        self.outbound.extend(self.session.refresh_frames_at(now));
    }

    pub(crate) fn defer_in_flight_auto_transcribe(&mut self) {
        let skip = &mut self.skip_auto_transcribe_on_save;
        skip.extend(self.session.active_offline_file_id());
        skip.extend(&self.manual_pull_queue);
        skip.extend(self.queued_transcribe_files.keys());
        skip.extend(self.finalized.iter().map(|recording| recording.entry.id));
        self.queued_transcribe_files.clear();
        self.queued_transcribe_device_key = None;
    }

    pub(crate) fn reset_pull_session(&mut self) {
        self.clear_pull_requests();
        self.skip_auto_transcribe_on_save.clear();
    }

    pub(crate) fn clear_pull_requests(&mut self) {
        self.preempting = false;
        self.queued_transcribe_device_key = None;
        self.queued_transcribe_files.clear();
        self.manual_pull_queue.clear();
        self.manual_pull_durations.clear();
        self.manual_pull_known_trashed.clear();
        self.active_pull_is_manual = false;
        self.allow_historical_auto_pull = false;
        self.auto_pull_idle_key = None;
    }

    fn disconnect(&mut self) {
        self.catalog_history.reset_link();
        self.reset_pull_session();
        self.explicitly_disconnected = true;
        self.explicit_disconnect_count = self.explicit_disconnect_count.saturating_add(1);
        self.connection = None;
        self.awaiting_stop = false;
        self.pending_start_ms = 0;
        self.outbound.clear();
        self.auto_pull_attempted.clear();
        self.handshake_retry_ms = 0;
        self.handshake_retried = false;
        self.status_poll_elapsed_ms = 0;
        self.session.on_disconnected();
        self.resume_after_disconnect = false;
        self.collect_finalized();
        self.modal = DeviceModalState::Hidden;
        self.guide_user_requested = false;
    }

    fn guide_dto(&self) -> Option<GuideDto> {
        match self.modal {
            DeviceModalState::Hidden => None,
            DeviceModalState::ConnectGuide => Some(GuideDto {
                mode: "connect_guide",
                step: 0,
                total_steps: ONBOARDING_STEPS.len(),
                title: "连接 Soundcore Work",
                subtitle: "将录音豆放入充电盒，靠近本机后扫描。",
                image_name: "guide_connect_case",
                highlight_target: "case_button",
                primary_label: "重新扫描",
            }),
            DeviceModalState::Onboarding { step } => {
                let idx = usize::from(step).min(ONBOARDING_STEPS.len() - 1);
                let spec = &ONBOARDING_STEPS[idx];
                Some(GuideDto {
                    mode: "onboarding",
                    step: idx,
                    total_steps: ONBOARDING_STEPS.len(),
                    title: spec.title,
                    subtitle: spec.subtitle,
                    image_name: spec.image_name,
                    highlight_target: spec.highlight_target,
                    primary_label: spec.primary_label,
                })
            }
        }
    }

    fn event(
        &mut self,
        event: &str,
        connection: &str,
        device_name: Option<&str>,
        env: &RuntimeEnv,
    ) -> Result<(), String> {
        if let Some(name) = device_name.map(str::trim).filter(|s| !s.is_empty()) {
            self.device_name = Some(name.replace('·', " "));
        }
        match event {
            "scanning" => {
                self.explicitly_disconnected = false;
                if !self.is_connected() {
                    self.connection = Some(connection.to_owned());
                    self.outbound.clear();
                    self.handshake_retry_ms = 0;
                    self.handshake_retried = false;
                    self.session.on_scanning();
                }
            }
            "connecting" => {
                self.catalog_history.reset_link();
                self.explicitly_disconnected = false;
                self.connection = Some(connection.to_string());
                self.outbound.clear();
                self.handshake_retry_ms = 0;
                self.handshake_retried = false;
                self.session.on_connecting();
            }
            "ready"
                if self.connection.as_deref() == Some(connection)
                    && self.session.connection_phase != ConnectionPhaseTag::Scanning =>
            {
                self.explicitly_disconnected = false;
                let mut private_key = [0u8; 32];
                env.fill_random(&mut private_key)?;
                let frames = self
                    .session
                    .on_gatt_ready(private_key)
                    .ok_or("设备握手未能启动")?;
                self.handshake_retry_ms = 0;
                self.handshake_retried = false;
                self.outbound.extend(frames);
            }
            "disconnected" if self.connection.as_deref() == Some(connection) => {
                self.catalog_history.reset_link();
                self.connection = None;
                self.outbound.clear();
                self.auto_pull_attempted.clear();
                self.auto_pull_idle_key = None;
                self.handshake_retry_ms = 0;
                self.handshake_retried = false;
                self.status_poll_elapsed_ms = 0;
                // A preemption or err=4 link reset uses this same event. Keep the FIFO and its durations.
                self.allow_historical_auto_pull = false;
                let was_reconnect_reset = self.session.offline_reconnect_pending();
                self.session.on_transport_interrupted();
                self.resume_after_disconnect = self.session.is_offline_pull_suspended();
                self.preempting = (self.preempting || was_reconnect_reset) && self.resume_after_disconnect;
                self.collect_finalized();
            }
            "ready" | "disconnected" => return Ok(()),
            _ => return Err("无法识别设备事件".into()),
        }
        Ok(())
    }

    fn ble_progress_changed(
        &self,
        before: &TransferSnapshot,
        changed: bool,
        file_head_parsed: bool,
    ) -> bool {
        if !self.throttle_ble_progress {
            return changed;
        }
        self.immediate_ble_change
            || self
                .session
                .ble_progress_changed(before, changed, file_head_parsed)
    }

    fn ingest(&mut self, bytes: &[u8], now: u64) -> bool {
        if self.explicitly_disconnected {
            return false;
        }
        let outcome = self.session.ingest_ble_chunk(bytes, now);
        self.accept(outcome)
    }

    fn tick(&mut self, elapsed_ms: u64, now: u64) -> Result<bool, String> {
        let status = self.session.status();
        if status.awaiting_realtime_start {
            self.pending_start_ms = self.pending_start_ms.saturating_add(elapsed_ms);
            if self.pending_start_ms >= 15_000 {
                self.stop_recording();
                self.pending_start_ms = 0;
                return Err("录音豆未确认开始录音，已发送停止指令；请检查设备后重试".into());
            }
        } else {
            self.pending_start_ms = 0;
        }

        let mut handshake_retried_now = false;
        if self.session.connection_phase == ConnectionPhaseTag::Handshaking {
            self.handshake_retry_ms = self.handshake_retry_ms.saturating_add(elapsed_ms);
            if self.handshake_retry_ms >= 2_000 && !self.handshake_retried {
                self.handshake_retried = true;
                let retry_frames = self.session.handshake_retry_frames();
                handshake_retried_now = !retry_frames.is_empty();
                self.outbound.extend(retry_frames);
            }
        } else {
            self.handshake_retry_ms = 0;
            self.handshake_retried = false;
        }

        let outcome = self.session.poll_timers(elapsed_ms, now);
        let mut changed = self.accept(outcome) || handshake_retried_now;
        if self.connection.is_some()
            && self.outbound.is_empty()
            && self.session.status().can_poll_device_info
        {
            self.status_poll_elapsed_ms = self.status_poll_elapsed_ms.saturating_add(elapsed_ms);
            if self.status_poll_elapsed_ms >= 5_000 {
                self.status_poll_elapsed_ms = 0;
                self.outbound.push(DeviceCommands::get_device_info());
                changed = true;
            }
        } else {
            self.status_poll_elapsed_ms = 0;
        }
        Ok(changed)
    }

    fn accept(&mut self, outcome: SessionIngestOutcome) -> bool {
        let changed = outcome != SessionIngestOutcome::default();
        if outcome.catalog_updated && outcome.completed_catalog.is_none() {
            self.catalog_history.incomplete();
        }
        if outcome.completed_catalog.is_some()
            || outcome.telemetry_updated
            || outcome.session_key_established
            || outcome.binding_auth_updated
        {
            let status = self.session.status();
            if status.handshake_complete {
                let serial = status.telemetry.as_ref().map(|t| t.serial_number.as_str());
                if self
                    .catalog_history
                    .observe(serial, outcome.completed_catalog)
                {
                    self.session
                        .detach_previous_recorder(outcome.catalog_updated);
                    self.reset_pull_session();
                    self.resume_after_disconnect = false;
                    self.auto_pull_attempted.clear();
                }
            }
        }
        self.immediate_ble_change |= changed
            && (outcome.slices_unpacked_count == 0
                || outcome.telemetry_updated
                || outcome.session_key_established
                || outcome.recording_stopped
                || outcome.visible_catalog_progressed
                || outcome.catalog_updated
                || !outcome.new_marks_ms.is_empty()
                || outcome.finalized_file_id.is_some()
                || outcome.binding_auth_updated
                || outcome.wifi_endpoint_updated
                || !outcome.outbound_tx_frames.is_empty());
        if outcome.recording_stopped {
            self.awaiting_stop = false;
        } else if outcome.session_key_established && self.awaiting_stop {
            self.outbound.push(DeviceCommands::pause_record());
        }
        self.outbound.extend(outcome.outbound_tx_frames);
        if (outcome.telemetry_updated || outcome.session_key_established)
            && self.session.status().handshake_complete
        {
            self.handshake_retry_ms = 0;
            self.handshake_retried = false;
            if self.modal == DeviceModalState::ConnectGuide
                || (self.guide_user_requested && !self.onboarding_shown_in_session)
            {
                self.modal = DeviceModalState::Onboarding { step: 0 };
                self.onboarding_shown_in_session = true;
                self.guide_user_requested = false;
            }
        }
        if (self.session.device_recording_active || self.session.active_is_realtime)
            && (!self.manual_pull_queue.is_empty() || self.allow_historical_auto_pull)
        {
            if self.queued_transcribe_device_key.is_some()
                && self.queued_transcribe_device_key.as_deref() == self.catalog_history.confirmed_owner()
            {
                // The scheduler waits for realtime to end. Keep only accepted user requests.
                self.manual_pull_queue
                    .retain(|id| self.queued_transcribe_files.contains_key(id));
                self.manual_pull_durations
                    .retain(|id, _| self.queued_transcribe_files.contains_key(id));
                self.manual_pull_known_trashed
                    .retain(|id, _| self.queued_transcribe_files.contains_key(id));
                self.allow_historical_auto_pull = false;
                self.auto_pull_idle_key = None;
            } else {
                self.clear_pull_requests();
            }
        }
        if !self.session.is_offline_pull_suspended() {
            self.preempting = false;
            self.resume_after_disconnect = false;
        }
        if self.session.active_offline_file_id().is_none() {
            self.active_pull_is_manual = false;
        }
        if outcome.catalog_updated
            || outcome.finalized_file_id.is_some()
            || outcome.session_key_established
        {
            self.auto_pull_idle_key = None;
        }
        self.collect_finalized();
        changed
    }

    fn collect_finalized(&mut self) {
        while let Some(recording) = self.session.take_next_finalized() {
            self.finalized.push(recording);
        }
        self.immediate_ble_change |= self.session.drain_capture_events(&mut self.captures);
    }

    fn invalidate_audio_inventory_cache(&self) {
        self.audio_inventory_cache.invalidate();
    }

    fn decoder_factory(&self) -> Option<koe_engine::wav::OpusDecoderFactory> {
        self.session.decoder_factory()
    }

    fn audio_inventory(
        &self,
        root: &Path,
    ) -> Option<std::sync::Arc<std::collections::HashMap<String, u8>>> {
        self.audio_inventory_cache.get_or_scan(root)
    }

    #[cfg(test)]
    fn audio_inventory_scan_count(&self) -> usize {
        self.audio_inventory_cache.scan_count()
    }

    fn is_busy(&self) -> bool {
        self.awaiting_stop
            || self.session.device_recording_active
            || matches!(
                self.session.transfer.phase,
                TransferPhaseTag::PullingOffline | TransferPhaseTag::StreamingRealtime
            )
            || self.session.is_offline_pull_suspended()
    }

    fn catalog_can_salvage(&self, file_id: u32) -> bool {
        self.session.iter_catalog().any(|entry| {
            entry.file_id == file_id && entry.has_duration() && entry.end_time != Some(0)
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GuideDto {
    mode: &'static str,
    step: usize,
    total_steps: usize,
    title: &'static str,
    subtitle: &'static str,
    image_name: &'static str,
    highlight_target: &'static str,
    primary_label: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceFileDto<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    display_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at_epoch_sec: Option<u64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    queued_for_transcribe: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    entry_record_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    record_stage: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    record_title: Option<String>,
    id: u32,
    title: String,
    duration_ms: u32,
    synced: bool,
    downloading: bool,
    queued: bool,
    record_id: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeviceDto<'a> {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    catalog_loading: bool,
    phase: &'static str,
    state: &'static str,
    status_detail: String,
    connected: bool,
    busy: bool,
    stopping: bool,
    recording: bool,
    transfer_phase: &'static str,
    transfer_error_code: u8,
    audio_decrypt_ready: bool,
    live_duration_ms: u64,
    live_bytes: u32,
    live_record_id: Option<&'a str>,
    device_name: &'a str,
    battery_percent: Option<u8>,
    charging: bool,
    box_battery_percent: Option<u8>,
    box_charging: bool,
    serial_number: String,
    firmware_version: String,
    storage_label: String,
    storage_used_ratio: Option<f64>,
    files: Vec<DeviceFileDto<'a>>,
    progress: f64,
    auto_connect: bool,
    auto_download: bool,
    catalog_history: Option<custody::CatalogDto>,
    explicit_disconnect_count: u64,
    teardown_stop_frames_hex: Vec<String>,
    guide: Option<GuideDto>,
}

pub(crate) struct DeviceView<'a> {
    pub ble_connected: bool,
    pub ble_busy: bool,
    pub ble_device_name: Option<&'a str>,
    pub ble_connection_phase: ConnectionPhaseTag,
    pub ble_transfer: TransferSnapshot,
    pub ble_transfer_phase: TransferPhaseTag,
    pub ble_quiet_draining: bool,
    pub ble_awaiting_stop: bool,
    pub ble_recording_active: bool,
    pub ble_realtime_paused: bool,
    pub ble_pending_realtime_subscribe: bool,
    pub ble_offline_pull_suspended: bool,
    pub ble_has_pending_transfer_or_subscribe: bool,
    pub ble_has_pending_captures_or_finalized: bool,
    pub ble_received_slices: u32,
    pub ble_realtime_file_id: Option<u32>,
    pub ble_throttle_progress: bool,
    pub dji_connected: bool,
    pub dji_audio_ready: bool,
    pub dji_stereo_split_ready: bool,
    pub dji_has_charging_tx: bool,
    pub dji_display_name: String,
    pub dji_online_tx_summary: Option<String>,
    pub dji_case_has_volumes: bool,
    pub dji_case_importing: bool,
    pub dji_case_picker_summary: (Option<String>, Option<String>),
}

pub(crate) enum BleCommand<'a> {
    AdapterEvent {
        event: &'a str,
        connection_id: &'a str,
        device_name: Option<&'a str>,
    },
    Disconnect,
    ResetFailedIfIdle {
        quitting: bool,
    },
    OpenGuide,
    OnboardingNext,
    CloseGuide,
    Refresh {
        now: u64,
    },
    StartRecording {
        quitting: bool,
        now: u64,
    },
    StopRecording {
        only_if_active: bool,
    },
    SetRealtimePaused(bool),
    DownloadAll,
    SetProgressThrottling(bool),
}

pub(crate) struct BeanCaptureStepInfo {
    pub realtime_file_matches: bool,
    pub total_slice_offset: u32,
    pub received_slices: u32,
    pub is_last_audio_for_file: bool,
    pub queued_samples: u64,
    pub has_realtime_finalized_for_file: bool,
}

impl DeviceHub {
    pub(crate) fn open(root: &Path, wakeup: WakeupSignal) -> Result<Self, String> {
        let dji_case = dji_case::DjiCase::open(root, wakeup)?;
        let mut hub = Self::from_case(dji_case);
        hub.catalog_history = custody::CatalogHistory::open(root);
        let _ = hub.offline_staging_handle(root);
        Ok(hub)
    }

    pub(crate) fn open_readonly(wakeup: WakeupSignal) -> Self {
        Self::from_case(dji_case::DjiCase::open_readonly(wakeup))
    }

    fn from_case(dji_case: dji_case::DjiCase) -> Self {
        let mut session = TransportSession::with_decoder_factory(Some(koe_opus::create_libopus_decoder));
        session.set_defer_auto_resume(true);
        session.reconnect_on_busy = cfg!(target_vendor = "apple");
        Self {
            dji_case,
            dji: dji::DjiRuntime::default(),
            session,
            awaiting_stop: false,
            connection: None,
            device_name: None,
            modal: DeviceModalState::Hidden,
            guide_user_requested: false,
            onboarding_shown_in_session: false,
            outbound: Vec::new(),
            finalized: Vec::new(),
            explicitly_disconnected: false,
            explicit_disconnect_count: 0,
            captures: Default::default(),
            auto_pull_attempted: Default::default(),
            queued_transcribe_device_key: None,
            queued_transcribe_files: BTreeMap::new(),
            skip_auto_transcribe_on_save: Default::default(),
            manual_pull_queue: VecDeque::new(),
            manual_pull_durations: HashMap::new(),
            manual_pull_known_trashed: HashMap::new(),
            active_pull_is_manual: false,
            resume_after_disconnect: false,
            preempting: false,
            allow_historical_auto_pull: false,
            throttle_ble_progress: true,
            immediate_ble_change: false,
            pending_start_ms: 0,
            handshake_retry_ms: 0,
            handshake_retried: false,
            status_poll_elapsed_ms: 0,
            audio_inventory_cache: custody::AudioInventoryCache::default(),
            auto_pull_idle_key: None,
            catalog_history: custody::CatalogHistory::default(),
            #[cfg(any(test, feature = "test-support"))]
            offline_all_day_min_duration_ms_override: None,
            #[cfg(any(test, feature = "test-support"))]
            offline_all_day_vad_config_override: None,
            #[cfg(any(test, feature = "test-support"))]
            transcription_window_ms_override: None,
            #[cfg(test)]
            auto_pull_evals: std::cell::Cell::new(0),
        }
    }

    pub(super) fn effective_offline_all_day_min_duration_ms(&self) -> u64 {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(ms) = self.offline_all_day_min_duration_ms_override {
            return ms;
        }
        custody::OFFLINE_ALL_DAY_MIN_DURATION_MS
    }

    pub(super) fn effective_offline_all_day_vad_config(&self) -> koe_engine::VadSegmenterConfig {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(cfg) = self.offline_all_day_vad_config_override {
            return cfg;
        }
        koe_engine::VadSegmenterConfig::default()
    }

    pub(super) fn effective_transcription_window_ms(&self) -> u64 {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(ms) = self.transcription_window_ms_override {
            return ms;
        }
        koe_engine::wav::TRANSCRIPTION_WINDOW_MS
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_offline_all_day_min_duration_ms(&mut self, ms: u64) {
        self.offline_all_day_min_duration_ms_override = Some(ms);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_offline_all_day_vad_config(&mut self, cfg: koe_engine::VadSegmenterConfig) {
        self.offline_all_day_vad_config_override = Some(cfg);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_dji_import_all_day_threshold_ms(&mut self, ms: u64) {
        self.dji_case.set_import_all_day_threshold_ms(ms);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_transcription_window_ms(&mut self, ms: u64) {
        self.transcription_window_ms_override = Some(ms);
    }

    pub(crate) fn next_timer_delay_ms(&self, dji_recording_active: bool) -> Option<u64> {
        if !self.finalized.is_empty()
            || !self.captures.is_empty()
            || self.dji_case.has_ready_work()
        {
            return Some(0);
        }
        let mut best: Option<u64> = None;
        let mut consider = |delay: Option<u64>| {
            if let Some(d) = delay {
                best = Some(best.map_or(d, |cur| cur.min(d)));
            }
        };
        let status = self.session.status();
        if status.awaiting_realtime_start {
            consider(Some(15_000u64.saturating_sub(self.pending_start_ms)));
        }
        if self.session.connection_phase == ConnectionPhaseTag::Handshaking
            && !self.handshake_retried
        {
            consider(Some(2_000u64.saturating_sub(self.handshake_retry_ms)));
        }
        if self.connection.is_some() && status.can_poll_device_info {
            consider(Some(5_000u64.saturating_sub(self.status_poll_elapsed_ms)));
        }
        consider(self.session.next_timer_delay_ms());
        consider(self.dji.next_timer_delay_ms(dji_recording_active));
        best
    }

    pub(crate) fn view(&self) -> DeviceView<'_> {
        let session = &self.session;
        let status = session.status();
        DeviceView {
            ble_connected: self.is_connected(),
            ble_busy: self.is_busy(),
            ble_device_name: self.device_name.as_deref(),
            ble_connection_phase: session.connection_phase,
            ble_transfer: session.transfer_snapshot(),
            ble_transfer_phase: session.transfer.phase,
            ble_quiet_draining: session.transfer.quiet_draining,
            ble_awaiting_stop: self.awaiting_stop,
            ble_recording_active: session.device_recording_active,
            ble_realtime_paused: session.realtime_paused(),
            ble_pending_realtime_subscribe: session.pending_realtime_subscribe,
            ble_offline_pull_suspended: session.is_offline_pull_suspended(),
            ble_has_pending_transfer_or_subscribe: status.has_pending_transfer_or_subscribe,
            ble_has_pending_captures_or_finalized: !self.finalized.is_empty()
                || !self.captures.is_empty(),
            ble_received_slices: session.received_slice_count(),
            ble_realtime_file_id: status.realtime_file_id,
            ble_throttle_progress: self.throttle_ble_progress,
            dji_connected: self.dji.is_connected(),
            dji_audio_ready: self.dji.is_audio_ready(),
            dji_stereo_split_ready: self.dji.is_stereo_split_ready(),
            dji_has_charging_tx: self.dji.has_charging_tx(),
            dji_display_name: self.dji.display_name(),
            dji_online_tx_summary: self.dji.online_tx_summary(),
            dji_case_has_volumes: self.dji_case.has_volumes(),
            dji_case_importing: self.dji_case.importing(),
            dji_case_picker_summary: self.dji_case.picker_summary(),
        }
    }

    pub(crate) fn live_bean_record_id<'a>(
        &self,
        active: &'a std::collections::BTreeMap<u32, String>,
    ) -> Option<&'a str> {
        active
            .iter()
            .find(|&(&fid, _)| self.session.is_file_in_flight(fid))
            .map(|(_, id)| id)
            .or_else(|| active.values().next())
            .map(String::as_str)
    }

    pub(crate) fn ble_event_changes_link(&self, event: &str, connection_id: &str) -> bool {
        let current = self.connection.as_deref() == Some(connection_id);
        match event {
            "connecting" => true,
            "disconnected" => current,
            "ready" => current && self.session.connection_phase != ConnectionPhaseTag::Scanning,
            "scanning" => !self.is_connected(),
            _ => false,
        }
    }

    pub(crate) fn apply_ble_command(
        &mut self,
        cmd: BleCommand<'_>,
        env: &RuntimeEnv,
    ) -> Result<(), String> {
        match cmd {
            BleCommand::AdapterEvent {
                event,
                connection_id,
                device_name,
            } => self.event(event, connection_id, device_name, env)?,
            BleCommand::Disconnect => self.disconnect(),
            BleCommand::ResetFailedIfIdle { quitting } => {
                self.reset_failed_transfer_if_idle(quitting);
            }
            BleCommand::OpenGuide => self.open_guide(),
            BleCommand::OnboardingNext => self.onboarding_next(),
            BleCommand::CloseGuide => self.close_guide(),
            BleCommand::Refresh { now } => self.refresh(now),
            BleCommand::StartRecording { quitting, now } => {
                if !self.is_connected() {
                    return Err("请先连接录音豆".into());
                }
                self.reset_failed_transfer_if_idle(quitting);
                if self.is_busy() {
                    return Err("请等待当前录音取回或录制结束".into());
                }
                self.clear_pull_requests();
                let outcome = self
                    .session
                    .start_realtime_recording(None, now.saturating_mul(1000));
                self.accept(outcome);
            }
            BleCommand::StopRecording { only_if_active } => {
                let session = &self.session;
                let active = self.awaiting_stop
                    || session.device_recording_active
                    || session.pending_realtime_subscribe
                    || (session.active_is_realtime && !session.transfer.quiet_draining);
                if !only_if_active || active {
                    self.stop_recording();
                }
            }
            BleCommand::SetRealtimePaused(paused) => {
                let frame = self
                    .session
                    .set_realtime_paused(paused)
                    .ok_or("当前录音豆状态无法暂停或继续")?;
                self.outbound.push(frame);
            }
            BleCommand::DownloadAll => {
                self.allow_historical_auto_pull = true;
                self.auto_pull_attempted.clear();
                self.auto_pull_idle_key = None;
            }
            BleCommand::SetProgressThrottling(throttled) => {
                self.throttle_ble_progress = throttled;
            }
        }
        Ok(())
    }

    fn realtime_busy(&self) -> bool {
        self.awaiting_stop
            || self.session.device_recording_active
            || self.session.active_is_realtime
            || self.session.pending_realtime_subscribe
    }

    fn preempt_background_pull(&mut self) -> bool {
        let Some(previous) = self.session.suspend_offline_pull_for_preemption() else {
            return false;
        };
        self.preempting = true;
        self.auto_pull_attempted.remove(&previous);
        self.auto_pull_idle_key = None;
        true
    }

    fn begin_manual_pull(&mut self, file_id: u32, duration_ms: u32, now: u64) {
        self.active_pull_is_manual = true;
        self.auto_pull_idle_key = None;
        self.outbound.push(
            self.session
                .begin_offline_pull_at(file_id, duration_ms, now),
        );
    }

    pub(crate) fn queued_for_transcribe(&self, file_id: u32) -> bool {
        self.queued_transcribe_files.contains_key(&file_id)
            && self.queued_transcribe_device_key.as_deref()
                == self.catalog_history.confirmed_owner()
    }

    pub(crate) fn finish_transcribe_file(&mut self, file_id: u32) {
        self.queued_transcribe_files.remove(&file_id);
        if self.queued_transcribe_files.is_empty() {
            self.queued_transcribe_device_key = None;
        }
    }

    pub(crate) fn take_failed_transcribe_pull(&mut self) -> Option<String> {
        let transfer = self.session.transfer;
        let id = transfer.file_id;
        if transfer.phase != TransferPhaseTag::Failed
            || self.session.is_offline_pull_suspended()
            || !self.queued_for_transcribe(id)
        {
            return None;
        }
        self.finish_transcribe_file(id);
        self.manual_pull_queue.retain(|&queued| queued != id);
        self.manual_pull_durations.remove(&id);
        self.manual_pull_known_trashed.remove(&id);
        Some(format!("录音取回失败（设备错误 {}），请重试。", transfer.error_code))
    }

    // None preserves the original DeviceDownload FIFO. Some represents a request to transcribe.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn download_ble_file_with_options(
        &mut self,
        file_id: u32,
        prioritize: Option<bool>,
        quitting: bool,
        root: &Path,
        store: &mut ProductStore,
        now: u64,
        on_catalog_match: impl FnOnce(&mut ProductStore, u32) -> Result<(), String>,
    ) -> Result<Option<String>, String> {
        let connected = self.is_connected();
        if !connected && prioritize.is_none() {
            return Err("请先连接录音豆".into());
        }
        let owner = if prioritize.is_some() {
            Some(
                self.catalog_history
                    .confirmed_owner()
                    .ok_or("请先确认录音豆身份")?
                    .to_owned(),
            )
        } else {
            None
        };
        let index = self.visible_catalog_record_index(root, store);
        let entry = index.get(&file_id);
        if entry.is_some_and(|e| e.synced) && prioritize.is_some() {
            let record = entry
                .and_then(|e| e.latest_record)
                .ok_or("录音已删除或无法打开")?;
            let id = store
                .voice_note_entry_id(record.id())
                .unwrap_or(record.id())
                .to_owned();
            self.skip_auto_transcribe_on_save.remove(&file_id);
            return Ok(Some(id));
        }
        if self.realtime_busy() {
            return Err("请等待当前录制结束".into());
        }
        let duration_ms = entry
            .map(|e| e.file.duration_ms)
            .or_else(|| {
                self.manual_pull_durations
                    .get(&file_id)
                    .copied()
                    .filter(|_| prioritize.is_none())
            })
            .ok_or("设备上没有这条录音")?;
        if entry.is_some_and(|e| e.synced) {
            return Ok(None);
        }
        if let Some(entry) = entry.filter(|_| prioritize.is_some()) {
            koe_client_services::recording_assets::check_bean_space(root, entry.file)?;
        }
        self.reset_failed_transfer_if_idle(quitting);
        let active = self.session.active_offline_file_id();
        let promote = active == Some(file_id) && !self.session.offline_reconnect_pending();
        let queued = self.manual_pull_queue.contains(&file_id);
        if !promote && !queued && self.manual_pull_queue.len() >= MAX_MANUAL_PULL_QUEUE {
            return Err("取回队列已满，请稍后重试".into());
        }
        on_catalog_match(store, file_id)?;
        self.catalog_history.restore_download(root, file_id)?;
        if promote {
            self.active_pull_is_manual = true;
        } else if !queued || prioritize == Some(true) {
            if queued {
                self.manual_pull_queue.retain(|&id| id != file_id);
            }
            if connected && active.is_none() {
                self.begin_manual_pull(file_id, duration_ms, now);
            } else {
                if prioritize == Some(true) {
                    self.manual_pull_queue.push_front(file_id);
                } else {
                    self.manual_pull_queue.push_back(file_id);
                }
                self.manual_pull_durations.insert(file_id, duration_ms);
                self.manual_pull_known_trashed
                    .insert(file_id, Self::bean_trashed_count(store, file_id));
                if connected
                    && prioritize != Some(false)
                    && !self.active_pull_is_manual
                    && store.state().ble_auto_connect
                    && self.session.reconnect_on_busy
                    && self.session.is_pulling_offline()
                {
                    self.preempt_background_pull();
                }
            }
        }
        if let Some(owner) = owner {
            self.skip_auto_transcribe_on_save.remove(&file_id);
            self.queued_transcribe_device_key = Some(owner);
            self.queued_transcribe_files
                .insert(file_id, duration_ms.div_ceil(1000));
        }
        Ok(None)
    }

    pub(crate) fn prepare_ble_flight_record(
        &self,
        bytes: &[u8],
        recorder: &mut FlightRecorder,
    ) -> (Vec<ScrubbedBleFrame>, usize) {
        recorder.prepare_ble_chunk(bytes, &self.session, self.explicitly_disconnected)
    }

    pub(crate) fn ingest_ble_chunk(&mut self, bytes: &[u8], now: u64) -> bool {
        self.ingest(bytes, now)
    }

    pub(crate) fn finish_ble_chunk_progress(
        &mut self,
        before: &TransferSnapshot,
        changed: bool,
        file_head_parsed: bool,
    ) -> bool {
        self.ble_progress_changed(before, changed, file_head_parsed)
    }

    pub(crate) fn begin_ble_step(&mut self) -> TransferSnapshot {
        self.immediate_ble_change = false;
        self.session.transfer_snapshot()
    }

    pub(crate) fn reassemble_ble_frames(&mut self, bytes: &[u8]) -> Vec<DecodedPacket> {
        if self.explicitly_disconnected {
            return Vec::new();
        }
        self.session.reassemble_ble_frames(bytes)
    }

    pub(crate) fn ingest_ble_frame(&mut self, frame: &DecodedPacket, now: u64) -> (bool, bool) {
        let was_paused = self.session.realtime_paused();
        let outcome = self.session.ingest_ble_frame(frame, now);
        let changed = self.accept(outcome);
        let pause_toggled = was_paused != self.session.realtime_paused();
        (changed, pause_toggled)
    }

    pub(crate) fn tick_ble(&mut self, elapsed_ms: u64, now: u64) -> Result<bool, String> {
        self.tick(elapsed_ms, now)
    }

    pub(crate) fn bean_control_owner(&self, ble_auto_connect: bool) -> BeanControlOwner {
        let dev = self.view();
        if !ble_auto_connect
            && !dev.ble_connected
            && matches!(dev.ble_connection_phase, ConnectionPhaseTag::Disconnected)
        {
            BeanControlOwner::Released
        } else {
            BeanControlOwner::ThisDevice
        }
    }

    pub(crate) fn drain_outbound_ble(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.outbound)
    }

    pub(crate) fn snapshot_dtos<'a>(
        &'a self,
        runtime: &'a crate::KoeRuntime,
        live_record_id: Option<&'a str>,
        live_duration_ms: u64,
    ) -> (DeviceDto<'a>, DjiSnapshotDto) {
        (
            self.device_dto(runtime, live_record_id, live_duration_ms),
            self.dji.snapshot(self.dji_case.snapshot()),
        )
    }

    fn device_dto<'a>(
        &'a self,
        runtime: &'a crate::KoeRuntime,
        live_record_id: Option<&'a str>,
        live_duration_ms: u64,
    ) -> DeviceDto<'a> {
        let root = &runtime.root;
        let store = &runtime.store;
        let ios = runtime.is_ios();
        let device = &self.session;
        let (device_phase, device_state) = match device.connection_phase {
            ConnectionPhaseTag::Disconnected => ("disconnected", "未连接"),
            ConnectionPhaseTag::Scanning => ("scanning", "正在查找录音豆"),
            ConnectionPhaseTag::Connecting => ("connecting", "正在连接"),
            ConnectionPhaseTag::Handshaking => ("handshaking", "正在握手"),
            ConnectionPhaseTag::Connected => ("connected", "已连接"),
        };
        let session_status = device.status();
        let connected = self.is_connected();
        let telemetry = session_status.telemetry;
        let battery_pct = telemetry.as_ref().and_then(|t| t.battery_percent);
        let box_battery_pct = telemetry.as_ref().and_then(|t| t.box_battery_percent);
        let status_detail = match device.connection_phase {
            ConnectionPhaseTag::Disconnected => {
                "未连接。请检查蓝牙，确认其他设备没有占用录音豆。".to_string()
            }
            ConnectionPhaseTag::Scanning => "正在等待录音豆蓝牙广播…".to_string(),
            ConnectionPhaseTag::Connecting => "正在建立蓝牙连接…".to_string(),
            ConnectionPhaseTag::Handshaking => "正在完成安全握手与电量同步…".to_string(),
            ConnectionPhaseTag::Connected => {
                if let Some(err) = device.binding_auth_error() {
                    err.user_message()
                } else {
                    match (battery_pct, box_battery_pct) {
                        (Some(mic), Some(case_pct)) => format!("麦克风 {mic}%  充电仓 {case_pct}%"),
                        (Some(mic), None) => format!("麦克风 {mic}%"),
                        _ => "已就绪".to_string(),
                    }
                }
            }
        };
        let device_name = self.device_name.as_deref().unwrap_or("Soundcore Work");
        let file_index = if ios {
            self.visible_catalog_record_index(root, store)
        } else {
            self.catalog_record_index(root, store)
        };
        let mut files: Vec<_> = if ios {
            device.iter_visible_catalog().collect()
        } else {
            device.iter_catalog().collect()
        };
        if ios {
            files.sort_unstable_by_key(|file| std::cmp::Reverse(file.file_id));
        }
        let files = files
            .into_iter()
            .map(|file| {
                let entry = file_index.get(&file.file_id);
                let synced = entry.is_some_and(|entry| entry.synced);
                let record = entry
                    .filter(|_| ios && synced)
                    .and_then(|e| e.latest_record)
                    .and_then(|r| store.record_header(runtime.entry_id(r.id())));
                let epoch = ios && koe_engine::commands::is_synced_epoch_file_id(file.file_id);
                DeviceFileDto {
                    display_title: if epoch {
                        runtime.env.bean_title(file.file_id)
                    } else {
                        None
                    },
                    created_at_epoch_sec: epoch.then_some(u64::from(file.file_id)),
                    queued_for_transcribe: ios
                        && !synced
                        && self.queued_for_transcribe(file.file_id),
                    entry_record_id: record.map(|r| r.id().to_owned()),
                    record_stage: record.and_then(|r| runtime.record_stage(r)),
                    record_title: record
                        .filter(|r| !r.title().starts_with("录音 "))
                        .map(|r| r.title().to_owned()),
                    id: file.file_id,
                    title: format!("录音 {}", file.file_id),
                    duration_ms: file.duration_ms,
                    synced,
                    downloading: session_status.downloading_file_id == Some(file.file_id),
                    queued: !synced
                        && session_status.downloading_file_id != Some(file.file_id)
                        && self.manual_pull_queue.contains(&file.file_id),
                    record_id: entry
                        .filter(|entry| entry.synced)
                        .and_then(|entry| entry.latest_record)
                        .map(RecordHeader::id),
                }
            })
            .collect();
        let storage_used_ratio = telemetry.as_ref().and_then(|t| t.storage_used_ratio);
        let progress = if device.transfer.expected_wire_bytes > 0 {
            (f64::from(device.transfer.received_wire_bytes)
                / f64::from(device.transfer.expected_wire_bytes))
            .clamp(0.0, 1.0)
        } else {
            0.0
        };
        let restoring = !connected
            && device.is_offline_pull_suspended()
            && self.resume_after_disconnect
            && !self.explicitly_disconnected
            && store.state().ble_auto_connect
            && (self.preempting || !self.manual_pull_queue.is_empty());
        let transfer_phase = if device.offline_reconnect_pending() || restoring {
            "reconnecting"
        } else if device.is_offline_pull_suspended() {
            "suspended"
        } else {
            match device.transfer.phase {
                TransferPhaseTag::Idle | TransferPhaseTag::QueryingCatalog => "idle",
                TransferPhaseTag::StreamingRealtime => "streaming_realtime",
                TransferPhaseTag::PullingOffline => "pulling_offline",
                TransferPhaseTag::Failed => "failed",
            }
        };
        let device_busy = self.is_busy();
        let device_recording = device.device_recording_active;
        let teardown_stop_frames_hex = if device_recording {
            vec![koe_engine::prng::to_hex_upper(
                &DeviceCommands::pause_record(),
            )]
        } else {
            Vec::new()
        };
        let (charging, box_charging, serial_number, firmware_version, storage_label) =
            match telemetry {
                Some(t) => (
                    t.charging,
                    t.box_charging,
                    t.serial_number,
                    t.firmware_version,
                    t.storage_label,
                ),
                None => (false, false, String::new(), String::new(), "—".to_string()),
            };
        DeviceDto {
            catalog_loading: ios && device.is_catalog_loading(),
            phase: device_phase,
            state: if restoring { "正在重新连接" } else { device_state },
            status_detail: if restoring {
                "连接后将继续取回离线录音。".into()
            } else {
                status_detail
            },
            connected,
            busy: device_busy,
            stopping: self.awaiting_stop,
            recording: device_recording,
            transfer_phase,
            transfer_error_code: device.transfer.error_code,
            audio_decrypt_ready: session_status.decrypt_ready,
            live_duration_ms,
            live_bytes: device.transfer.received_wire_bytes,
            live_record_id,
            device_name,
            battery_percent: battery_pct,
            charging,
            box_battery_percent: box_battery_pct,
            box_charging,
            serial_number,
            firmware_version,
            storage_label,
            storage_used_ratio,
            files,
            progress,
            auto_connect: store.state().ble_auto_connect,
            auto_download: self.catalog_history.auto_download(),
            catalog_history: self.catalog_history.dto(
                store,
                connected,
                device.is_catalog_loading(),
            ),
            explicit_disconnect_count: self.explicit_disconnect_count,
            teardown_stop_frames_hex,
            guide: self.guide_dto(),
        }
    }
    pub(crate) fn dji_verified_local_count(&self) -> usize {
        self.dji_case.verified_local_count()
    }

    pub(crate) fn secondary_hardware_mcp_json(&self) -> serde_json::Value {
        let dji_val = serde_json::to_value(self.dji.snapshot(self.dji_case.snapshot()))
            .unwrap_or(serde_json::Value::Null);
        let online_tx = dji_val
            .get("transmitters")
            .and_then(serde_json::Value::as_array)
            .map_or(0, |arr| {
                arr.iter()
                    .filter(|tx| {
                        tx.get("connected").and_then(serde_json::Value::as_bool) == Some(true)
                    })
                    .count()
            });
        let mounted_volumes = dji_val
            .get("volumes")
            .and_then(serde_json::Value::as_array)
            .map_or(0, Vec::len);
        serde_json::json!({
            "kind": "dji_mic_mini_2s",
            "connected": dji_val
                .get("connected")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            "audioReady": dji_val
                .get("audioReady")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            "deviceName": dji_val
                .get("deviceName")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            "firmwareVersion": dji_val
                .get("firmwareVersion")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            "rxBatteryLevel": dji_val
                .get("rxBatteryLevel")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            "rxChannelMode": dji_val
                .get("rxChannelMode")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            "onlineTransmitters": online_tx,
            "mountedCaseVolumes": mounted_volumes,
            "caseImporting": self.dji_case.importing(),
        })
    }

    pub(crate) fn hash_projection_in_flight(&self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        let status = self.session.status();
        status.downloading_file_id.hash(h);
        status.realtime_file_id.hash(h);
        self.session.transfer.file_id.hash(h);
        self.finalized.len().hash(h);
        for r in &self.finalized {
            r.entry.id.hash(h);
            r.ogg_opus_bytes.len().hash(h);
        }
    }

    pub(crate) fn set_binding_credentials(&mut self, credentials: Option<BindingCredentials>) -> bool {
        let before = self.session.binding_auth_state();
        self.session.set_binding_credentials(credentials);
        self.session.binding_auth_state() != before
    }

    pub(crate) fn retry_binding_auth(&mut self, now_epoch_sec: u64) -> bool {
        let outcome = self.session.retry_binding_auth(now_epoch_sec);
        self.accept(outcome)
    }

    pub(crate) fn set_binding_auth_nonce_override(&mut self, nonce: Option<[u8; 16]>) {
        self.session.set_binding_auth_nonce_override(nonce);
    }

    pub(crate) fn binding_auth_state(&self) -> BindingAuthState {
        self.session.binding_auth_state()
    }

    pub(crate) fn custody_receipt(&self, file_id: u32) -> Option<VerifiedCustodyReceipt> {
        self.session.custody_receipt(file_id).cloned()
    }

    pub(crate) fn wifi_softap_endpoint(&self) -> Option<WifiSoftApEndpoint> {
        self.session.wifi_softap_endpoint()
    }

    pub(crate) fn request_open_wifi_softap(
        &mut self,
        ssid: &str,
        password: &str,
    ) -> Result<(), String> {
        let frame = self
            .session
            .request_open_wifi_softap(ssid, password)
            .map_err(|e| e.to_string())?;
        self.outbound.push(frame);
        Ok(())
    }

    pub(crate) fn request_close_wifi_softap(&mut self) {
        let frame = self.session.request_close_wifi_softap();
        self.outbound.push(frame);
    }

    pub(crate) fn active_session_key(&self) -> Option<[u8; 32]> {
        self.session.session_key()
    }

    pub(crate) fn queue_staged_wifi_recording(
        &mut self,
        file_id: u32,
        received_slices: u32,
        marks_ms: Vec<u64>,
        now_epoch_sec: u64,
    ) {
        let pcm_duration_ms = u64::from(received_slices).saturating_mul(20);
        let duration_ms = pcm_duration_ms.max(400);
        let mut clamped_marks: Vec<u64> = marks_ms
            .into_iter()
            .map(|m| m.min(pcm_duration_ms))
            .collect();
        clamped_marks.sort_unstable();
        clamped_marks.dedup();
        self.finalized.push(FinalizedRecording {
            entry: RecordingEntry {
                id: file_id,
                bean_file_id: file_id,
                created_at_epoch_sec: now_epoch_sec,
                duration_ms,
                byte_count: received_slices.saturating_mul(OPUS_FRAME_BYTES as u32),
                marks_ms: clamped_marks,
            },
            ogg_opus_bytes: Vec::new(),
            raw_opus_frames: Vec::new(),
            is_realtime: false,
            is_complete: true,
            base_slice_offset: 0,
        });
    }
}

impl crate::KoeRuntime {
    /// Configures optional `03.56+` / `03.68` binding credentials for per-connection `0B/8B` auth.
    pub fn set_bean_binding_credentials(&mut self, credentials: Option<BindingCredentials>) {
        if self.device.set_binding_credentials(credentials) {
            self.generation = self.generation.saturating_add(1);
        }
    }

    /// Triggers `0B/03` + `0B/8B` authentication immediately on an active `03.56+` connection
    /// after credentials are supplied or updated, returning `true` when state changed.
    pub fn retry_bean_binding_auth(&mut self, now_epoch_sec: u64) -> bool {
        let changed = self.device.retry_binding_auth(now_epoch_sec);
        if changed {
            self.generation = self.generation.saturating_add(1);
        }
        changed
    }

    /// Overrides the 16-byte `0B/8B` AES-CTR nonce for deterministic protocol testing.
    pub fn set_bean_binding_auth_nonce_override(&mut self, nonce: Option<[u8; 16]>) {
        self.device.set_binding_auth_nonce_override(nonce);
    }

    /// Returns the active D3200 `03.56+` binding authentication state.
    #[must_use]
    pub fn bean_binding_auth_state(&self) -> BindingAuthState {
        self.device.binding_auth_state()
    }

    /// Returns the verified disk `fsync` custody receipt for `file_id`, if recorded.
    #[must_use]
    pub fn bean_custody_receipt(&self, file_id: u32) -> Option<VerifiedCustodyReceipt> {
        self.device.custody_receipt(file_id)
    }

    /// Returns the latest D3200 SoftAP endpoint reported by a `0x1A/0x05` response.
    #[must_use]
    pub fn bean_wifi_softap_endpoint(&self) -> Option<WifiSoftApEndpoint> {
        self.device.wifi_softap_endpoint()
    }

    /// Explicitly queues a `0x1A/0x05` D3200 SoftAP open command (strictly opt-in; never auto-sent).
    pub fn request_bean_wifi_softap_open(
        &mut self,
        ssid: &str,
        password: &str,
    ) -> Result<(), String> {
        self.device.request_open_wifi_softap(ssid, password)
    }

    /// Explicitly queues a `0x1A/0x02` D3200 SoftAP close command.
    pub fn request_bean_wifi_softap_close(&mut self) {
        self.device.request_close_wifi_softap();
    }

    /// Returns the shared disk `.part` staging sink used by both BLE and Wi-Fi SoftAP offline pulls.
    #[must_use]
    pub fn bean_offline_staging(&self) -> Option<std::sync::Arc<dyn OfflinePullStaging>> {
        self.device.offline_staging_handle(&self.root)
    }

    /// Explicitly pulls `file_id` from a D3200 Wi-Fi SoftAP WebSocket endpoint directly into
    /// Koe's shared `.part` staging, commits `.opus` + `ProductStore`, and issues a verified
    /// disk custody receipt. Never switches system Wi-Fi automatically.
    pub fn sync_bean_file_over_wifi(
        &mut self,
        options: &WifiSyncOptions,
        file_id: u32,
        session_key: Option<[u8; 32]>,
        now_epoch_sec: u64,
    ) -> Result<WifiSyncReceipt, String> {
        let staging = self
            .device
            .offline_staging_handle(&self.root)
            .ok_or_else(|| "离线录音暂存目录不可用".to_string())?;
        let effective_key = session_key.or_else(|| self.device.active_session_key());
        let tls_mode = match options.pinned_cert_sha256 {
            Some(pin) => D3200WifiTlsMode::PinnedSha256(pin),
            None => D3200WifiTlsMode::PlaintextWs,
        };
        let config = D3200WifiTransferConfig {
            endpoint: options.endpoint,
            udp_keepalive_port: options.udp_keepalive_port,
            udp_keepalive_interval: std::time::Duration::from_millis(
                options.udp_keepalive_interval_ms.max(5),
            ),
            tls_mode,
            connect_timeout: std::time::Duration::from_millis(options.connect_timeout_ms.max(100)),
            idle_timeout: std::time::Duration::from_millis(options.idle_timeout_ms.max(100)),
        };

        let transfer = D3200WifiClient::pull_file_to_staging_blocking(
            &config,
            file_id,
            effective_key.as_ref(),
            staging.as_ref(),
        )
        .map_err(|e| e.to_string())?;

        if transfer.received_slices == 0 {
            return Err("Wi-Fi 传输未收到任何有效音频分片".into());
        }

        let before_ids: std::collections::BTreeSet<String> = self
            .store
            .query_headers(crate::RecordQuery::All)
            .into_iter()
            .filter(|r| {
                r.origin() == koe_engine::product::RecordOrigin::Bean && r.file_id() == file_id
            })
            .map(|r| r.id().to_owned())
            .collect();

        self.device.queue_staged_wifi_recording(
            file_id,
            transfer.received_slices,
            transfer.marks_ms,
            now_epoch_sec,
        );
        self.save_device_recordings(now_epoch_sec)?;
        self.generation = self.generation.saturating_add(1);

        let mut record_ids: Vec<String> = self
            .store
            .query_headers(crate::RecordQuery::All)
            .into_iter()
            .filter(|r| {
                r.origin() == koe_engine::product::RecordOrigin::Bean
                    && r.file_id() == file_id
                    && !before_ids.contains(r.id())
            })
            .map(|r| r.id().to_owned())
            .collect();
        if record_ids.is_empty() {
            record_ids = self
                .store
                .query_headers(crate::RecordQuery::All)
                .into_iter()
                .filter(|r| {
                    r.origin() == koe_engine::product::RecordOrigin::Bean && r.file_id() == file_id
                })
                .map(|r| r.id().to_owned())
                .collect();
        }

        Ok(WifiSyncReceipt {
            file_id,
            expected_wire_bytes: transfer.expected_wire_bytes,
            received_slices: transfer.received_slices,
            newly_downloaded_slices: transfer.newly_downloaded_slices,
            wire_bytes_received: transfer.wire_bytes_received,
            udp_keepalives_sent: transfer.udp_keepalives_sent,
            record_ids,
            custody_receipt: self.bean_custody_receipt(file_id),
        })
    }
}

pub(super) fn transact_store_record<T>(
    store: &mut ProductStore,
    reopen_required: &mut bool,
    record_id: &str,
    change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
) -> Result<T, String> {
    store.transact_record(record_id, change).map_err(|e| {
        if matches!(
            e,
            koe_client_services::product_store::StoreError::CommitUncertain(_)
                | koe_client_services::product_store::StoreError::Unavailable
        ) {
            *reopen_required = true;
        }
        e.to_string()
    })
}

#[cfg(test)]
impl DeviceHub {
    pub(crate) fn test_session(&self) -> &TransportSession {
        &self.session
    }

    pub(crate) fn test_session_mut(&mut self) -> &mut TransportSession {
        &mut self.session
    }

    pub(crate) fn test_captures_mut(&mut self) -> &mut std::collections::VecDeque<CaptureEvent> {
        &mut self.captures
    }

    pub(crate) fn test_finalized(&self) -> &[FinalizedRecording] {
        &self.finalized
    }

    pub(crate) fn test_finalized_mut(&mut self) -> &mut Vec<FinalizedRecording> {
        &mut self.finalized
    }

    pub(crate) fn test_set_connection(&mut self, conn: Option<String>) {
        self.connection = conn;
    }

    pub(crate) fn test_is_connected(&self) -> bool {
        self.is_connected()
    }

    pub(crate) fn test_refresh(&mut self) {
        self.refresh(0);
    }

    pub(crate) fn test_collect_finalized(&mut self) {
        self.collect_finalized();
    }

    pub(crate) fn test_accept(&mut self, outcome: SessionIngestOutcome) -> bool {
        self.accept(outcome)
    }

    pub(crate) fn test_decoder_factory(&self) -> Option<koe_engine::wav::OpusDecoderFactory> {
        self.decoder_factory()
    }

    pub(crate) fn test_audio_inventory(
        &self,
        root: &Path,
    ) -> Option<std::sync::Arc<std::collections::HashMap<String, u8>>> {
        self.audio_inventory(root)
    }

    pub(crate) fn test_audio_inventory_scan_count(&self) -> usize {
        self.audio_inventory_scan_count()
    }

    pub(crate) fn test_audio_inventory_stat_count(&self) -> usize {
        self.audio_inventory_cache.stat_check_count()
    }

    pub(crate) fn test_auto_pull_eval_count(&self) -> usize {
        self.auto_pull_evals.get()
    }

    pub(crate) fn test_invalidate_audio_inventory(&self) {
        self.invalidate_audio_inventory_cache();
    }

    pub(crate) fn test_record_verified_local_sha256(
        &mut self,
        root: &Path,
        id: &str,
        sha256: &str,
    ) -> Result<(), String> {
        self.dji_case.test_record_verified_local_sha256(root, id, sha256)
    }
}
