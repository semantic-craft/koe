pub(crate) mod custody;
pub(crate) mod dji;
pub(crate) mod dji_case;

use koe_engine::transport::SLICE_RECORD_BYTES;
use koe_engine::{
    commands::DeviceCommands,
    crypto::DeviceCrypto,
    session::{
        CaptureEvent, ConnectionPhaseTag, FinalizedRecording, SessionIngestOutcome,
        TransferPhaseTag, TransferProgress, TransportSession,
    },
};
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DeviceModalState {
    #[default]
    Hidden,
    ConnectGuide,
    Onboarding {
        step: u8,
    },
}

pub(crate) struct OnboardingStepSpec {
    pub title: &'static str,
    pub subtitle: &'static str,
    pub image_name: &'static str,
    pub highlight_target: &'static str,
    pub primary_label: &'static str,
}

pub(crate) const ONBOARDING_STEPS: [OnboardingStepSpec; 5] = [
    OnboardingStepSpec { title: "连接成功", subtitle: "录音豆与充电仓已就绪", image_name: "guide_connect_device", highlight_target: "none", primary_label: "继续" },
    OnboardingStepSpec { title: "开始录音", subtitle: "按一下录音豆侧边按键即可开始或结束录音", image_name: "guide_record", highlight_target: "record_button", primary_label: "下一步" },
    OnboardingStepSpec { title: "标记重点", subtitle: "录音过程中双击录音豆正面面板，自动标记关键时刻", image_name: "guide_mark", highlight_target: "center", primary_label: "下一步" },
    OnboardingStepSpec { title: "佩戴麦克风", subtitle: "支持衣领夹持或磁吸佩戴，保持麦克风朝向说话人", image_name: "guide_wear", highlight_target: "none", primary_label: "下一步" },
    OnboardingStepSpec { title: "下载录音", subtitle: "连接 Koe 后自动同步录音目录并取回音频生成纪要", image_name: "guide_sync", highlight_target: "none", primary_label: "我知道了" },
];

#[derive(PartialEq, Eq)]
pub(crate) struct DeviceTransferState {
    connection: ConnectionPhaseTag,
    transfer: TransferProgress,
    active_file_id: Option<u32>,
    suspended: bool,
    recording: bool,
    paused: bool,
    pending_subscribe: bool,
    decrypt_ready: bool,
}

impl DeviceTransferState {
    fn same_phase(&self, other: &Self) -> bool {
        // The engine extends an underreported file size to the received byte count.
        // An actual file head is handled separately at the notification boundary.
        let offline_size_grew = self.transfer.phase == TransferPhaseTag::PullingOffline
            && other.transfer.phase == TransferPhaseTag::PullingOffline
            && self.transfer.expected_wire_bytes > 0
            && other.transfer.expected_wire_bytes > self.transfer.expected_wire_bytes
            && other.transfer.expected_wire_bytes == other.transfer.received_wire_bytes;
        self.connection == other.connection
            && self.active_file_id == other.active_file_id
            && self.suspended == other.suspended
            && self.recording == other.recording
            && self.paused == other.paused
            && self.pending_subscribe == other.pending_subscribe
            && self.decrypt_ready == other.decrypt_ready
            && self.transfer
                == TransferProgress {
                    received_wire_bytes: self.transfer.received_wire_bytes,
                    expected_wire_bytes: if offline_size_grew {
                        self.transfer.expected_wire_bytes
                    } else {
                        other.transfer.expected_wire_bytes
                    },
                    ..other.transfer
                }
    }
}

pub(crate) struct DeviceRuntime {
    pub session: TransportSession,
    pub awaiting_stop: bool,
    pub connection: Option<String>,
    pub device_name: Option<String>,
    pub modal: DeviceModalState,
    pub guide_user_requested: bool,
    pub onboarding_shown_in_session: bool,
    pub outbound: Vec<Vec<u8>>,
    pub finalized: Vec<FinalizedRecording>,
    pub explicitly_disconnected: bool,
    pub explicit_disconnect_count: u64,
    pub captures: std::collections::VecDeque<CaptureEvent>,
    pub auto_pull_attempted: std::collections::BTreeSet<u32>,
    pub(crate) throttle_ble_progress: bool,
    immediate_ble_change: bool,
    pending_start_ms: u64,
    handshake_retry_ms: u64,
    handshake_retried: bool,
    status_poll_elapsed_ms: u64,
    audio_inventory_cache: custody::AudioInventoryCache,
}

impl DeviceRuntime {
    pub(crate) fn invalidate_audio_inventory_cache(&self) {
        self.audio_inventory_cache.invalidate();
    }

    pub(crate) fn decoder_factory(&self) -> Option<koe_engine::wav::OpusDecoderFactory> {
        self.session.decoder_factory()
    }

    pub(super) fn audio_inventory(
        &self,
        root: &std::path::Path,
    ) -> Option<std::sync::Arc<std::collections::HashMap<String, u8>>> {
        self.audio_inventory_cache.get_or_scan(root)
    }

    #[cfg(test)]
    pub(super) fn audio_inventory_scan_count(&self) -> usize {
        self.audio_inventory_cache.scan_count()
    }
}

impl Default for DeviceRuntime {
    fn default() -> Self {
        Self {
            session: TransportSession::with_decoder_factory(Some(koe_opus::create_libopus_decoder)),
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
            throttle_ble_progress: true,
            immediate_ble_change: false,
            pending_start_ms: 0,
            handshake_retry_ms: 0,
            handshake_retried: false,
            status_poll_elapsed_ms: 0,
            audio_inventory_cache: custody::AudioInventoryCache::default(),
        }
    }
}

impl DeviceRuntime {
    pub(super) fn reset_failed_transfer_if_idle(&mut self, quitting: bool) {
        if !quitting
            && matches!(
                self.session.transfer.phase,
                TransferPhaseTag::Failed
            )
        {
            self.session.reset_active_transfer();
        }
    }

    pub fn stop_recording(&mut self) {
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

    pub fn is_connected(&self) -> bool {
        self.session.session_key.is_some()
            && self.session.connection_phase != ConnectionPhaseTag::Handshaking
    }

    pub fn open_guide(&mut self) {
        if self.is_connected() {
            self.modal = DeviceModalState::Onboarding { step: 0 };
            self.outbound.push(DeviceCommands::get_device_info());
        } else {
            self.modal = DeviceModalState::ConnectGuide;
            self.guide_user_requested = true;
        }
    }

    pub fn onboarding_next(&mut self) {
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

    pub fn close_guide(&mut self) {
        self.modal = DeviceModalState::Hidden;
        self.guide_user_requested = false;
    }

    pub fn refresh(&mut self) {
        self.auto_pull_attempted.clear();
        if self.session.session_key.is_some() {
            self.outbound.push(DeviceCommands::get_device_info());
            let frame = self.session.request_full_catalog();
            if !frame.is_empty() {
                self.outbound.push(frame);
            }
        }
    }

    pub fn disconnect(&mut self) {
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
                subtitle: "将麦克风放入充电仓，短按充电仓下方按钮完成连接",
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

    pub fn event(
        &mut self,
        event: &str,
        connection: &str,
        device_name: Option<&str>,
        env: &crate::observability::env::RuntimeEnv,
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
                self.connection = None;
                self.outbound.clear();
                self.auto_pull_attempted.clear();
                self.handshake_retry_ms = 0;
                self.handshake_retried = false;
                self.status_poll_elapsed_ms = 0;
                self.session.on_transport_interrupted();
                self.collect_finalized();
            }
            "ready" | "disconnected" => return Ok(()),
            _ => return Err("无法识别设备事件".into()),
        }
        Ok(())
    }

    pub(crate) fn transfer_state(&self) -> DeviceTransferState {
        let session = &self.session;
        DeviceTransferState {
            connection: session.connection_phase,
            transfer: session.transfer,
            active_file_id: session.active_file_id,
            suspended: session.is_offline_pull_suspended(),
            recording: session.device_recording_active,
            paused: session.realtime_paused(),
            pending_subscribe: session.pending_realtime_subscribe,
            decrypt_ready: session.active_file_key.is_some() && session.active_nonce.is_some(),
        }
    }

    pub(crate) fn begin_ble_step(&mut self) -> DeviceTransferState {
        self.immediate_ble_change = false;
        self.transfer_state()
    }

    pub(crate) fn ble_progress_changed(
        &self,
        before: &DeviceTransferState,
        changed: bool,
        file_head_parsed: bool,
    ) -> bool {
        if !self.throttle_ble_progress {
            return changed;
        }
        let after = self.transfer_state();
        if !before.same_phase(&after) || self.immediate_ble_change || file_head_parsed {
            return true;
        }
        let previous_bytes = u64::from(before.transfer.received_wire_bytes);
        let bytes = u64::from(after.transfer.received_wire_bytes);
        if !changed || previous_bytes == bytes {
            return changed;
        }
        let (previous_bucket, bucket) = match after.transfer.phase {
            TransferPhaseTag::PullingOffline if after.transfer.expected_wire_bytes > 0 => {
                (
                    previous_bytes * 100 / u64::from(before.transfer.expected_wire_bytes),
                    bytes * 100 / u64::from(after.transfer.expected_wire_bytes),
                )
            }
            // A wire slice represents 20 ms. Wire counts remain the same for replay's synthetic Opus.
            TransferPhaseTag::StreamingRealtime => {
                let bucket_bytes = (SLICE_RECORD_BYTES as u64) * 25;
                (previous_bytes / bucket_bytes, bytes / bucket_bytes)
            }
            _ => return changed,
        };
        previous_bytes == 0 || previous_bucket != bucket
    }

    pub fn ingest(&mut self, bytes: &[u8], now: u64) -> bool {
        if self.explicitly_disconnected {
            return false;
        }
        let outcome = self.session.ingest_ble_chunk(bytes, now);
        self.accept(outcome)
    }

    pub fn tick(&mut self, elapsed_ms: u64, now: u64) -> Result<bool, String> {
        if self.session.pending_realtime_subscribe && self.session.active_file_id.is_none() {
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
                if self.session.session_key.is_none() {
                    if let Some(priv_key) = self.session.ecdh_private_key {
                        if let Some(pub_key) = DeviceCrypto::p256_public_key(&priv_key) {
                            self.outbound
                                .push(DeviceCommands::notify_encrypt_public_key(&pub_key));
                            handshake_retried_now = true;
                        }
                    }
                }
                if self.session.telemetry.is_none() {
                    self.outbound.push(DeviceCommands::get_device_info());
                    handshake_retried_now = true;
                }
            }
        } else {
            self.handshake_retry_ms = 0;
            self.handshake_retried = false;
        }

        let outcome = self.session.poll_timers(elapsed_ms, now);
        let mut changed = self.accept(outcome) || handshake_retried_now;
        if self.connection.is_some()
            && self.is_connected()
            && self.outbound.is_empty()
            && !self.session.pending_realtime_subscribe
            && !self.session.is_catalog_loading()
            && self.session.active_file_id.is_none()
            && matches!(
                self.session.transfer.phase,
                TransferPhaseTag::Idle | TransferPhaseTag::Failed
            )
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

    pub fn accept(&mut self, outcome: SessionIngestOutcome) -> bool {
        let changed = outcome != SessionIngestOutcome::default();
        self.immediate_ble_change |= changed
            && (outcome.slices_unpacked_count == 0
                || outcome.telemetry_updated
                || outcome.session_key_established
                || outcome.recording_stopped
                || outcome.catalog_updated
                || !outcome.new_marks_ms.is_empty()
                || outcome.finalized_file_id.is_some()
                || !outcome.outbound_tx_frames.is_empty());
        if outcome.recording_stopped {
            self.awaiting_stop = false;
        } else if outcome.session_key_established && self.awaiting_stop {
            self.outbound.push(DeviceCommands::pause_record());
        }
        self.outbound.extend(outcome.outbound_tx_frames);
        if (outcome.telemetry_updated || outcome.session_key_established)
            && self.is_connected()
            && self.session.telemetry.is_some()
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
        if outcome.session_key_established
            && self.is_connected()
            && self.session.is_offline_pull_suspended()
        {
            if let Some(frame) = self.session.resume_offline_pull() {
                self.outbound.push(frame);
            }
        }
        self.collect_finalized();
        changed
    }

    fn collect_finalized(&mut self) {
        while let Some(recording) = self.session.take_next_finalized() {
            self.finalized.push(recording);
        }
        let events = self.session.take_capture_events();
        self.immediate_ble_change |= events.iter().any(|event| {
            matches!(
                event,
                CaptureEvent::Started { .. } | CaptureEvent::Finished { .. }
            )
        });
        self.captures.extend(events);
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
    id: u32,
    title: String,
    duration_ms: u32,
    synced: bool,
    downloading: bool,
    record_id: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeviceDto<'a> {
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
    serial_number: &'a str,
    firmware_version: &'a str,
    storage_label: String,
    storage_used_ratio: Option<f64>,
    files: Vec<DeviceFileDto<'a>>,
    progress: f64,
    auto_connect: bool,
    explicit_disconnect_count: u64,
    teardown_stop_frames_hex: Vec<String>,
    guide: Option<GuideDto>,
}

impl crate::KoeRuntime {
    pub(crate) fn device_json(&self) -> Value {
        let (live_record_id, live_duration_ms) = self.live_bean_capture_progress();
        serde_json::to_value(self.device_dto(live_record_id, live_duration_ms))
            .unwrap_or(Value::Null)
    }

    pub(crate) fn device_dto<'a>(
        &'a self,
        live_record_id: Option<&'a str>,
        live_duration_ms: u64,
    ) -> DeviceDto<'a> {
        let device = &self.device.session;
        let (device_phase, device_state) = match device.connection_phase {
            ConnectionPhaseTag::Disconnected => ("disconnected", "未连接"),
            ConnectionPhaseTag::Scanning => ("scanning", "正在查找录音豆"),
            ConnectionPhaseTag::Connecting => ("connecting", "正在连接"),
            ConnectionPhaseTag::Handshaking => ("handshaking", "正在握手"),
            ConnectionPhaseTag::Connected => ("connected", "已连接"),
        };
        let connected = self.device.is_connected();
        let telemetry = device.telemetry.as_ref();
        let battery_pct = telemetry.and_then(|t| t.battery);
        let box_battery_pct = telemetry.and_then(|t| t.box_battery);
        let status_detail = match device.connection_phase {
            ConnectionPhaseTag::Disconnected => {
                "将麦克风放入充电仓，短按下方按钮开启广播".to_string()
            }
            ConnectionPhaseTag::Scanning => "正在等待录音豆蓝牙广播…".to_string(),
            ConnectionPhaseTag::Connecting => "正在建立蓝牙连接…".to_string(),
            ConnectionPhaseTag::Handshaking => "正在完成安全握手与电量同步…".to_string(),
            ConnectionPhaseTag::Connected => match (battery_pct, box_battery_pct) {
                (Some(mic), Some(case_pct)) => format!("麦克风 {mic}%  充电仓 {case_pct}%"),
                (Some(mic), None) => format!("麦克风 {mic}%"),
                _ => "已就绪".to_string(),
            },
        };
        let device_name = self
            .device
            .device_name
            .as_deref()
            .unwrap_or("Soundcore Work");
        let file_index = self.catalog_record_index();
        let files = device
            .catalog
            .iter()
            .map(|file| {
                let entry = file_index.get(&file.file_id);
                let synced = entry.is_some_and(|entry| entry.synced);
                DeviceFileDto {
                    id: file.file_id,
                    title: format!("录音 {}", file.file_id),
                    duration_ms: file.duration_ms,
                    synced,
                    downloading: device.active_file_id == Some(file.file_id)
                        && device.transfer.phase == TransferPhaseTag::PullingOffline,
                    record_id: entry
                        .filter(|entry| entry.synced)
                        .and_then(|entry| entry.latest_record)
                        .map(|record| record.aggregate.recording_id.as_str()),
                }
            })
            .collect();
        let storage_used_ratio = telemetry.and_then(|t| {
            let total = u64::from(t.total_memory_kb?);
            let free = u64::from(t.free_memory_kb?).min(total);
            (total > 0).then_some(((total - free) as f64 / total as f64).clamp(0.0, 1.0))
        });
        let progress = if device.transfer.expected_wire_bytes > 0 {
            (f64::from(device.transfer.received_wire_bytes)
                / f64::from(device.transfer.expected_wire_bytes))
            .clamp(0.0, 1.0)
        } else {
            0.0
        };
        let transfer_phase = if device.is_offline_pull_suspended() {
            "suspended"
        } else {
            match device.transfer.phase {
                TransferPhaseTag::Idle | TransferPhaseTag::QueryingCatalog => "idle",
                TransferPhaseTag::StreamingRealtime => "streaming_realtime",
                TransferPhaseTag::PullingOffline => "pulling_offline",
                TransferPhaseTag::Failed => "failed",
            }
        };
        let device_busy = self.is_device_busy();
        let device_recording = device.device_recording_active;
        let teardown_stop_frames_hex = if device_recording {
            vec![koe_engine::prng::to_hex_upper(
                &DeviceCommands::pause_record(),
            )]
        } else {
            Vec::new()
        };
        DeviceDto {
            phase: device_phase,
            state: device_state,
            status_detail,
            connected,
            busy: device_busy,
            stopping: self.device.awaiting_stop,
            recording: device_recording,
            transfer_phase,
            transfer_error_code: device.transfer.error_code,
            audio_decrypt_ready: device.active_file_key.is_some() && device.active_nonce.is_some(),
            live_duration_ms,
            live_bytes: device.transfer.received_wire_bytes,
            live_record_id,
            device_name,
            battery_percent: battery_pct,
            charging: telemetry.is_some_and(|t| t.charging),
            box_battery_percent: box_battery_pct,
            box_charging: telemetry.is_some_and(|t| t.box_charging),
            serial_number: telemetry.map_or("", |t| t.serial_number.as_str()),
            firmware_version: telemetry.map_or("", |t| t.firmware_version.as_str()),
            storage_label: telemetry
                .map(|t| t.storage_label())
                .unwrap_or_else(|| "—".to_string()),
            storage_used_ratio,
            files,
            progress,
            auto_connect: self.workspace().ble_auto_connect(),
            explicit_disconnect_count: self.device.explicit_disconnect_count,
            teardown_stop_frames_hex,
            guide: self.device.guide_dto(),
        }
    }
}
