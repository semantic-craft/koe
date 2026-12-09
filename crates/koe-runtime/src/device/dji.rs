//! Runtime-owned DJI USB transport and telemetry.
use super::{
    dji_case::{DjiCasePreferencePatch, DjiCaseSnapshot},
    DeviceHub,
};
use chrono::{Datelike, FixedOffset, Local, TimeZone, Timelike};
use koe_engine::dji::duml::{
    self, DjiAutoRecordMode, DjiChannelMode, DjiClockTime, DjiEvent, DjiNoiseCancellation,
    DjiSession, DumlFramer,
};
use serde::Serialize;
use std::{collections::VecDeque, path::Path};

const REMOTE_REC_GUARD_MS: u64 = 5_000;
const REMOTE_REC_GUARD_SEC: u64 = 5;

#[derive(Clone, Copy)]
struct PendingRemoteRec {
    expected_active: bool,
    duml_seq: u16,
    created_at_sec: u64,
    remaining_ms: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Outbound {
    seq: u64,
    hex: String,
}
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Transmitter {
    slot: usize,
    connected: bool,
    battery_level: Option<u8>,
    charging: bool,
    internal_recording: bool,
    float32_recording: bool,
    mic_led_off: bool,
    noise_cancellation: String,
    auto_record_mode: String,
    low_battery_auto_record: bool,
    recording_time_remaining_tenths: Option<u16>,
    input_level: Option<u8>,
}
#[derive(PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Telemetry {
    connected: bool,
    product_id: Option<u16>,
    device_name: Option<String>,
    firmware_version: Option<String>,
    rx_battery_level: Option<u8>,
    rx_charging: bool,
    rx_channel_mode: Option<String>,
    rx_safety_track: bool,
    mic_led_off: bool,
    noise_cancellation: String,
    audio_ready: bool,
    status_hint: Option<String>,
    transmitters: Vec<Transmitter>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DjiSnapshotDto {
    #[serde(flatten)]
    telemetry: Telemetry,
    #[serde(flatten)]
    case: DjiCaseSnapshot,
    pending_outbound: VecDeque<Outbound>,
}
#[derive(Default, PartialEq, Eq)]
enum AutoStereo {
    #[default]
    Idle,
    AwaitingStereo(u16),
    AwaitingMono(u16),
    Confirmed,
}

#[derive(Default)]
pub(super) struct DjiRuntime {
    framer: DumlFramer,
    session: DjiSession,
    product_id: Option<u16>,
    clock_queued: bool,
    dual_tx_active: bool,
    auto_stereo: AutoStereo,
    duml_seq: u16,
    next_seq: u64,
    pending: VecDeque<Outbound>,
    status_hint: Option<String>,
    tx_quicknote_trigger: Option<(usize, String)>,
    pending_remote_rec: [VecDeque<PendingRemoteRec>; 4],
}
impl DjiRuntime {
    fn on_usb_connected(&mut self, product_id: u16) {
        self.on_usb_disconnected();
        self.session.set_connected(true);
        self.product_id = Some(product_id);
    }
    fn on_usb_disconnected(&mut self) {
        self.framer.reset();
        self.session = DjiSession::default();
        self.product_id = None;
        self.clock_queued = false;
        self.dual_tx_active = false;
        self.auto_stereo = AutoStereo::Idle;
        self.duml_seq = 0;
        self.pending.clear();
        self.status_hint = None;
        self.tx_quicknote_trigger = None;
        for slot_queue in &mut self.pending_remote_rec {
            slot_queue.clear();
        }
    }
    fn next_duml_seq(&mut self) -> u16 {
        self.duml_seq = self.duml_seq.wrapping_add(1);
        if self.duml_seq == 0 {
            self.duml_seq = 1;
        }
        self.duml_seq
    }
    fn has_any_online_tx(&self) -> bool {
        (0..4).any(|slot| self.session.tx(slot).is_some())
    }
    fn any_tx_internal_recording(&self) -> bool {
        (0..4).any(|slot| self.session.tx(slot).is_some_and(|tx| tx.internal_recording()))
    }
    fn update_auto_stereo(&mut self, enabled: bool, locked: bool) -> Result<bool, String> {
        let Some(rx) = self.session.receiver().0 else {
            return Ok(false);
        };
        let mode = rx.channel_mode();
        let active = (0..4)
            .filter(|&slot| self.session.tx(slot).is_some_and(|tx| !tx.charging()))
            .count();
        if !enabled {
            self.auto_stereo = AutoStereo::Idle;
            self.dual_tx_active = active >= 2;
            return Ok(false);
        }
        match (&self.auto_stereo, mode) {
            (AutoStereo::AwaitingStereo(_), DjiChannelMode::Stereo) => {
                self.auto_stereo = AutoStereo::Confirmed
            }
            (AutoStereo::AwaitingMono(_), DjiChannelMode::Mono) => self.auto_stereo = AutoStereo::Idle,
            (AutoStereo::AwaitingMono(_), _) => return Ok(false),
            (AutoStereo::Confirmed, DjiChannelMode::Mono | DjiChannelMode::Quadraphonic) => {
                self.auto_stereo = AutoStereo::Idle
            }
            _ => {}
        }
        if locked {
            return Ok(false);
        }
        let was_dual = std::mem::replace(&mut self.dual_tx_active, active >= 2);
        if active >= 2
            && !was_dual
            && mode == DjiChannelMode::Mono
            && self.auto_stereo == AutoStereo::Idle
        {
            self.set_rx_channel_mode(DjiChannelMode::Stereo)?;
            self.auto_stereo = AutoStereo::AwaitingStereo(self.duml_seq);
            return Ok(true);
        }
        if active == 1 && self.auto_stereo == AutoStereo::Confirmed {
            self.set_rx_channel_mode(DjiChannelMode::Mono)?;
            self.auto_stereo = AutoStereo::AwaitingMono(self.duml_seq);
            return Ok(true);
        }
        Ok(false)
    }
    fn ensure_connected(&self) -> Result<(), String> {
        if !self.is_connected() {
            return Err("请先通过 USB 连接 DJI 接收器".into());
        }
        Ok(())
    }
    fn ensure_online_tx(&self, slot: usize) -> Result<duml::DjiTxStatus, String> {
        self.ensure_connected()?;
        if slot >= 4 {
            return Err("无效的 DJI 发射器槽位".into());
        }
        self.session
            .tx(slot)
            .copied()
            .ok_or_else(|| format!("DJI TX{} 当前未在线", slot + 1))
    }
    fn ensure_any_online_tx(&self) -> Result<(), String> {
        self.ensure_connected()?;
        if !self.has_any_online_tx() {
            return Err("请先连接至少一颗 DJI 发射器".into());
        }
        Ok(())
    }
    fn enqueue_duml(&mut self, bytes: &[u8]) -> Result<(), String> {
        if !self.session.queue_command(bytes) {
            return Err("DJI 指令队列已满或设备已断开".into());
        }
        let _ = self.release_outbound(0);
        Ok(())
    }
    fn prepare_duml_patch(
        &self,
        patch: &DjiConfigPatch,
        recording_locked: bool,
    ) -> Result<Option<ValidatedDumlPatch>, String> {
        let has_per_tx = patch.tx_float32.is_some()
            || patch.tx_auto_record_mode.is_some()
            || patch.tx_low_battery_auto_record.is_some();
        if let Some(slot) = patch.tx_slot {
            if !has_per_tx {
                if slot >= 4 {
                    return Err("无效的 DJI 发射器槽位".into());
                }
                return Err("指定 DJI 发射器槽位时需至少包含一项发射器设置".into());
            }
        }
        let has_duml = has_per_tx
            || patch.mic_led_off.is_some()
            || patch.noise_cancellation.is_some()
            || patch.rx_channel_mode.is_some()
            || patch.rx_safety_track.is_some();
        if !has_duml {
            return Ok(None);
        }

        let mut frame_count = 0usize;
        let tx_slot = if has_per_tx {
            let slot = patch.tx_slot.ok_or("缺少 DJI 发射器槽位")?;
            let _ = self.ensure_online_tx(slot)?;
            slot
        } else {
            0
        };
        if patch.tx_float32.is_some() {
            frame_count += 1;
        }
        if patch.mic_led_off.is_some() {
            self.ensure_any_online_tx()?;
            frame_count += 1;
        }
        let noise_cancellation = patch
            .noise_cancellation
            .as_deref()
            .map(|level| {
                self.ensure_any_online_tx()?;
                let parsed = DjiNoiseCancellation::parse(level)
                    .ok_or("无效的 AI 降噪档位（仅支持关闭/基础/强）")?;
                frame_count += if parsed == DjiNoiseCancellation::Off {
                    1
                } else {
                    2
                };
                Ok::<_, String>(parsed)
            })
            .transpose()?;
        let tx_auto_record_mode = patch
            .tx_auto_record_mode
            .as_deref()
            .map(|mode| {
                DjiAutoRecordMode::parse(mode)
                    .ok_or_else(|| "无效的自动内录策略（仅支持关闭/开机/随 RX）".to_string())
            })
            .transpose()?;
        if tx_auto_record_mode.is_some() {
            frame_count += 1;
        }
        if patch.tx_low_battery_auto_record.is_some() {
            frame_count += 1;
        }
        let rx_channel_mode = patch
            .rx_channel_mode
            .as_deref()
            .map(|mode| {
                let parsed = DjiChannelMode::parse(mode)
                    .ok_or("无效的 DJI 声道模式（仅支持单声道/双人立体声/四声道）")?;
                if recording_locked {
                    return Err("录音进行中无法切换 DJI 声道模式，请先结束当前录音".into());
                }
                self.ensure_connected()?;
                if parsed == DjiChannelMode::Quadraphonic && self.any_tx_internal_recording() {
                    return Err("发射器正在内录，切换四声道会重启接收器，请先停止内录".into());
                }
                Ok::<_, String>(parsed)
            })
            .transpose()?;
        if rx_channel_mode.is_some() {
            frame_count += 1;
        }
        if patch.rx_safety_track.is_some() {
            if recording_locked {
                return Err("录音进行中无法切换 DJI 安全轨，请先结束当前录音".into());
            }
            self.ensure_connected()?;
            frame_count += 1;
        }
        if !self.session.can_queue_commands(frame_count) {
            return Err("DJI 指令队列已满或设备已断开".into());
        }
        Ok(Some(ValidatedDumlPatch {
            tx_slot,
            tx_float32: patch.tx_float32,
            mic_led_off: patch.mic_led_off,
            noise_cancellation,
            tx_auto_record_mode,
            tx_low_battery_auto_record: patch.tx_low_battery_auto_record,
            rx_channel_mode,
            rx_safety_track: patch.rx_safety_track,
        }))
    }
    fn apply_validated_duml_patch(&mut self, patch: ValidatedDumlPatch) -> Result<(), String> {
        let slot = patch.tx_slot;
        if let Some(enabled) = patch.tx_float32 {
            let seq = self.next_duml_seq();
            let frame =
                duml::encode_set_tx_float32(seq, slot, enabled).ok_or("无效的 DJI 发射器槽位")?;
            self.enqueue_duml(&frame)?;
            self.status_hint = Some(format!(
                "已下发 TX{} 32-bit Float {}，等待硬件回读",
                slot + 1,
                if enabled { "开启" } else { "关闭" }
            ));
        }
        if let Some(enabled) = patch.mic_led_off {
            let seq = self.next_duml_seq();
            let frame = duml::encode_set_mic_led_off(seq, enabled);
            self.enqueue_duml(&frame)?;
            self.status_hint = Some(
                if enabled {
                    "已下发熄灭麦克风指示灯，等待硬件回读"
                } else {
                    "已下发恢复麦克风指示灯，等待硬件回读"
                }
                .into(),
            );
        }
        if let Some(parsed) = patch.noise_cancellation {
            let seq_start = self.next_duml_seq();
            let frames = duml::encode_set_noise_cancellation(seq_start, parsed);
            if frames.len() == 2 {
                let _ = self.next_duml_seq();
            }
            for frame in &frames {
                self.enqueue_duml(frame)?;
            }
            let label = match parsed {
                DjiNoiseCancellation::Off => "关闭",
                DjiNoiseCancellation::Basic => "基础",
                DjiNoiseCancellation::Strong => "强",
            };
            self.status_hint = Some(format!("已下发 AI 降噪：{label}，等待硬件回读"));
        }
        if let Some(parsed) = patch.tx_auto_record_mode {
            let seq = self.next_duml_seq();
            let frame = duml::encode_set_tx_auto_record_mode(seq, slot, parsed)
                .ok_or("无效的 DJI 发射器槽位")?;
            self.enqueue_duml(&frame)?;
            let label = match parsed {
                DjiAutoRecordMode::Off => "关闭",
                DjiAutoRecordMode::Startup => "开机自动内录",
                DjiAutoRecordMode::WithRx => "随 RX 自动内录",
            };
            self.status_hint = Some(format!(
                "已下发 TX{} 自动内录策略：{label}，等待硬件回读",
                slot + 1
            ));
        }
        if let Some(enabled) = patch.tx_low_battery_auto_record {
            let seq = self.next_duml_seq();
            let frame = duml::encode_set_tx_low_battery_auto_record(seq, slot, enabled)
                .ok_or("无效的 DJI 发射器槽位")?;
            self.enqueue_duml(&frame)?;
            self.status_hint = Some(format!(
                "已下发 TX{} 低电量自动内录{}，等待硬件回读",
                slot + 1,
                if enabled { "开启" } else { "关闭" }
            ));
        }
        if let Some(mode) = patch.rx_channel_mode {
            self.set_rx_channel_mode(mode)?;
        }
        if let Some(enabled) = patch.rx_safety_track {
            let seq = self.next_duml_seq();
            let frame = duml::encode_set_rx_safety_track(seq, enabled);
            self.enqueue_duml(&frame)?;
            self.status_hint = Some(
                if enabled {
                    "已下发开启安全轨，等待硬件回读"
                } else {
                    "已下发关闭安全轨，等待硬件回读"
                }
                .into(),
            );
        }
        Ok(())
    }
    fn set_rx_channel_mode(&mut self, mode: DjiChannelMode) -> Result<(), String> {
        self.ensure_connected()?;
        if mode == DjiChannelMode::Quadraphonic && self.any_tx_internal_recording() {
            return Err("发射器正在内录，切换四声道会重启接收器，请先停止内录".into());
        }
        let seq = self.next_duml_seq();
        let frame = duml::encode_set_rx_channel_mode(seq, mode);
        self.enqueue_duml(&frame)?;
        self.auto_stereo = AutoStereo::Idle;
        self.status_hint = Some(match mode {
            DjiChannelMode::Mono => "已下发单声道模式，等待硬件回读".into(),
            DjiChannelMode::Stereo => "已下发双人立体声模式，等待硬件回读".into(),
            DjiChannelMode::Quadraphonic => "已下发四声道模式（接收器可能会重启）".into(),
        });
        Ok(())
    }
    fn set_tx_internal_recording(
        &mut self,
        slot: usize,
        active: bool,
        now: u64,
    ) -> Result<(), String> {
        let tx = self.ensure_online_tx(slot)?;
        if active && tx.charging() {
            return Err(format!("DJI TX{} 在充电仓中，请取出后再开启内录", slot + 1));
        }
        let seq = self.next_duml_seq();
        let frame = duml::encode_set_tx_internal_recording(seq, slot, active)
            .ok_or_else(|| "无效的 DJI 发射器槽位".to_string())?;
        self.enqueue_duml(&frame)?;
        if tx.internal_recording() != active {
            let queue = &mut self.pending_remote_rec[slot];
            if queue.len() >= 8 {
                queue.pop_front();
            }
            queue.push_back(PendingRemoteRec {
                expected_active: active,
                duml_seq: seq,
                created_at_sec: now,
                remaining_ms: REMOTE_REC_GUARD_MS,
            });
        }
        self.status_hint = Some(format!(
            "已下发远程{} DJI TX{} 内录，等待硬件回读",
            if active { "开启" } else { "停止" },
            slot + 1
        ));
        Ok(())
    }
    fn prune_remote_rec_by_now(&mut self, now: u64) {
        for queue in &mut self.pending_remote_rec {
            queue.retain(|entry| now.saturating_sub(entry.created_at_sec) <= REMOTE_REC_GUARD_SEC);
        }
    }
    fn prune_remote_rec_by_elapsed(&mut self, elapsed: u64) {
        for queue in &mut self.pending_remote_rec {
            for entry in queue.iter_mut() {
                entry.remaining_ms = entry.remaining_ms.saturating_sub(elapsed);
            }
            queue.retain(|entry| entry.remaining_ms > 0);
        }
    }
    fn consume_remote_rec_transition(&mut self, slot: usize, active: bool) -> bool {
        let Some(queue) = self.pending_remote_rec.get_mut(slot) else {
            return false;
        };
        if let Some(pos) = queue.iter().position(|entry| entry.expected_active == active) {
            queue.remove(pos);
            return true;
        }
        false
    }
    fn clear_remote_rec_by_seq(&mut self, duml_seq: u16) {
        for queue in &mut self.pending_remote_rec {
            queue.retain(|entry| entry.duml_seq != duml_seq);
        }
    }
    fn tx_quicknote_trigger(&self) -> Option<(usize, &str)> {
        self.tx_quicknote_trigger
            .as_ref()
            .map(|(slot, id)| (*slot, id.as_str()))
    }
    fn set_tx_quicknote_trigger(&mut self, slot: usize, record_id: String) {
        self.tx_quicknote_trigger = Some((slot, record_id));
    }
    fn clear_tx_quicknote_trigger(&mut self) {
        self.tx_quicknote_trigger = None;
    }
    pub(super) fn clear_tx_quicknote_trigger_if_matches(&mut self, record_id: &str) {
        if self
            .tx_quicknote_trigger
            .as_ref()
            .is_some_and(|(_, id)| id == record_id)
        {
            self.tx_quicknote_trigger = None;
        }
    }
    pub(super) fn is_connected(&self) -> bool {
        self.session.connected()
    }
    pub(super) fn is_audio_ready(&self) -> bool {
        self.session.is_audio_ready()
    }
    pub(super) fn is_stereo_split_ready(&self) -> bool {
        let (rx, _) = self.session.receiver();
        let stereo = rx.is_some_and(|r| r.stereo());
        let active_txs = (0..4)
            .filter(|&slot| self.session.tx(slot).is_some_and(|tx| !tx.charging()))
            .count();
        self.is_connected() && stereo && active_txs >= 2
    }
    pub(super) fn display_name(&self) -> String {
        self.session
            .receiver()
            .1
            .map(|id| id.device_name().trim())
            .filter(|name| !name.is_empty())
            .unwrap_or("DJI Mic Mini 2S")
            .to_owned()
    }
    pub(super) fn has_charging_tx(&self) -> bool {
        (0..4).any(|slot| self.session.tx(slot).is_some_and(|tx| tx.charging()))
    }
    pub(super) fn online_tx_summary(&self) -> Option<String> {
        let mut parts = Vec::new();
        for slot in 0..4 {
            let Some(tx) = self.session.tx(slot) else {
                continue;
            };
            if tx.charging() {
                continue;
            }
            let battery = match tx.battery_level() {
                1 => "满电",
                2 | 3 => "电量充足",
                4 | 5 => "电量中等",
                6 => "电量偏低",
                7 => "电量不足",
                _ => "在线",
            };
            if tx.internal_recording() {
                parts.push(format!("TX{} {battery}（内录中）", slot + 1));
            } else {
                parts.push(format!("TX{} {battery}", slot + 1));
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("  |  "))
        }
    }

    fn ingest_usb_packet(
        &mut self,
        hex: &str,
        now: u64,
        offset: Option<i32>,
    ) -> Result<(bool, String, Vec<DjiEvent>), String> {
        let bytes = decode_dji_usb_hex(hex)?;
        self.ingest_usb_bytes(&bytes, now, offset)
    }

    fn ingest_usb_bytes(
        &mut self,
        bytes: &[u8],
        now: u64,
        offset: Option<i32>,
    ) -> Result<(bool, String, Vec<DjiEvent>), String> {
        if bytes.len() > 1024 {
            return Err("DJI USB 数据格式无效".into());
        }
        if !self.is_connected() {
            return Ok((false, String::new(), Vec::new()));
        }
        let before = self.telemetry(false);
        self.prune_remote_rec_by_now(now);
        let mut safe = String::new();
        let mut events = Vec::new();
        for frame in self.framer.push(bytes) {
            if let Some(redacted) = duml::redact_frame(frame.raw()) {
                if let Some(redacted_bytes) = redacted.bytes() {
                    push_hex(&mut safe, redacted_bytes);
                }
            }
            let update = self.session.ingest(&frame);
            for event in update.events() {
                match *event {
                    DjiEvent::TxInternalRecordingChanged { slot, active } => {
                        if self.consume_remote_rec_transition(slot, active) {
                            self.status_hint = Some(format!(
                                "已远程{} DJI TX{} 内录",
                                if active { "开启" } else { "停止" },
                                slot + 1
                            ));
                            continue;
                        }
                        self.status_hint = Some(format!(
                            "DJI TX{} {}",
                            slot + 1,
                            if active { "开始内录" } else { "结束内录" }
                        ));
                        events.push(event.clone());
                    }
                    DjiEvent::CommandAck { seq, status } => {
                        if status != 0 {
                            self.clear_remote_rec_by_seq(seq);
                            if matches!(self.auto_stereo, AutoStereo::AwaitingMono(pending) | AutoStereo::AwaitingStereo(pending) if seq == pending) {
                                self.auto_stereo = AutoStereo::Idle;
                            }
                            self.status_hint =
                                Some(format!("DJI 硬件拒绝了设置指令（状态码 0x{status:02x}）"));
                        }
                        events.push(event.clone());
                    }
                    DjiEvent::AllTransmittersUnavailable => {
                        events.push(event.clone());
                    }
                }
            }
            if !self.clock_queued && frame.src() == 0x5a {
                if let Some(time) = clock_time(now, offset) {
                    let seq = self.next_duml_seq();
                    self.clock_queued =
                        self.session.queue_command(&duml::encode_set_time(seq, time));
                }
            }
        }
        let changed = self.telemetry(false) != before;
        Ok((self.release_outbound(0) || changed, safe, events))
    }
    fn release_outbound(&mut self, elapsed: u64) -> bool {
        if self.pending.len() >= 16 {
            return false;
        }
        if let Some(bytes) = self.session.drain_ready_outbound(elapsed) {
            self.next_seq = self.next_seq.saturating_add(1);
            self.pending.push_back(Outbound {
                seq: self.next_seq,
                hex: encode_hex(&bytes),
            });
            return true;
        }
        false
    }
    fn ack(&mut self, seq: u64) -> bool {
        let len = self.pending.len();
        self.pending.retain(|p| p.seq > seq);
        len != self.pending.len()
    }
    fn poll(&mut self, elapsed: u64, recording: bool) -> (bool, bool) {
        self.prune_remote_rec_by_elapsed(elapsed);
        self.session.set_recording_active(recording);
        let pause = self
            .session
            .poll_elapsed_ms(elapsed)
            .contains(&DjiEvent::AllTransmittersUnavailable);
        (self.release_outbound(elapsed), pause)
    }

    pub(super) fn next_timer_delay_ms(&self, recording_active: bool) -> Option<u64> {
        let mut best = self
            .session
            .next_timer_delay_ms(recording_active, self.pending.len() < 16);
        for queue in &self.pending_remote_rec {
            for entry in queue {
                let d = entry.remaining_ms;
                best = Some(best.map_or(d, |cur| cur.min(d)));
            }
        }
        best
    }
    fn telemetry(&self, include_levels: bool) -> Telemetry {
        let (rx, identity) = self.session.receiver();
        let first_tx = (0..4).find_map(|slot| self.session.tx(slot));
        let noise_cancellation = first_tx
            .map(|tx| tx.noise_cancellation())
            .or_else(|| rx.map(|r| r.noise_cancellation()))
            .unwrap_or(DjiNoiseCancellation::Off);
        Telemetry {
            connected: self.is_connected(),
            product_id: self.product_id,
            device_name: identity.map(|i| i.device_name().to_owned()),
            firmware_version: identity.map(|i| i.firmware_version().to_owned()),
            rx_battery_level: rx.map(|r| r.battery_level()),
            rx_charging: rx.is_some_and(|r| r.charging()),
            rx_channel_mode: rx.map(|r| r.channel_mode().as_str().to_owned()),
            rx_safety_track: rx.is_some_and(|r| r.safety_track()),
            mic_led_off: first_tx.is_some_and(|tx| tx.mic_led_off()),
            noise_cancellation: noise_cancellation.as_str().to_owned(),
            audio_ready: self.is_audio_ready(),
            status_hint: self.status_hint.clone(),
            transmitters: (0..4)
                .map(|slot| {
                    let tx = self.session.tx(slot);
                    Transmitter {
                        slot,
                        connected: tx.is_some(),
                        battery_level: tx.map(|t| t.battery_level()),
                        charging: tx.is_some_and(|t| t.charging()),
                        internal_recording: tx.is_some_and(|t| t.internal_recording()),
                        float32_recording: tx.is_some_and(|t| t.float32_recording()),
                        mic_led_off: tx.is_some_and(|t| t.mic_led_off()),
                        noise_cancellation: tx
                            .map(|t| t.noise_cancellation())
                            .unwrap_or(DjiNoiseCancellation::Off)
                            .as_str()
                            .to_owned(),
                        auto_record_mode: tx
                            .map(|t| t.auto_record_mode())
                            .unwrap_or(DjiAutoRecordMode::Off)
                            .as_str()
                            .to_owned(),
                        low_battery_auto_record: tx.is_some_and(|t| t.low_battery_auto_record()),
                        recording_time_remaining_tenths: tx
                            .map(|t| t.recording_time_remaining_tenths()),
                        input_level: if include_levels {
                            self.session.tx_level(slot)
                        } else {
                            None
                        },
                    }
                })
                .collect(),
        }
    }
    pub(super) fn snapshot(&self, case: DjiCaseSnapshot) -> DjiSnapshotDto {
        DjiSnapshotDto {
            telemetry: self.telemetry(true),
            case,
            pending_outbound: self.pending.clone(),
        }
    }

    fn note_hint(&mut self, hint: &str) {
        self.status_hint = Some(hint.into());
    }
}

fn decode_dji_usb_hex(hex: &str) -> Result<Vec<u8>, String> {
    if hex.len() > 2048
        || !hex.len().is_multiple_of(2)
        || !hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("DJI USB 数据格式无效".into());
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "DJI USB 数据格式无效".into())
}

fn push_hex(out: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.reserve(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    push_hex(&mut out, bytes);
    out
}
fn clock_time(now: u64, offset: Option<i32>) -> Option<DjiClockTime> {
    let now = i64::try_from(now).ok()?;
    let t = match offset {
        Some(offset) => FixedOffset::east_opt(offset)?
            .timestamp_opt(now, 0)
            .single()?
            .naive_local(),
        None => Local.timestamp_opt(now, 0).single()?.naive_local(),
    };
    DjiClockTime::new(
        t.year().try_into().ok()?,
        t.month() as u8,
        t.day() as u8,
        t.hour() as u8,
        t.minute() as u8,
        t.second() as u8,
    )
}

pub(crate) enum DjiUsbAdapterEvent {
    Connected { product_id: u16 },
    Disconnected,
    OutboundAck { up_to_seq: u64 },
}

#[derive(Default)]
pub(crate) struct DjiConfigPatch {
    pub auto_stereo_on_dual_tx: Option<bool>,
    pub auto_import: Option<bool>,
    pub tx_quick_note_sync: Option<bool>,
    pub primary_tx_slot: Option<u8>,
    pub tx_slot: Option<usize>,
    pub tx_float32: Option<bool>,
    pub mic_led_off: Option<bool>,
    pub noise_cancellation: Option<String>,
    pub tx_auto_record_mode: Option<String>,
    pub tx_low_battery_auto_record: Option<bool>,
    pub rx_channel_mode: Option<String>,
    pub rx_safety_track: Option<bool>,
}

struct ValidatedDumlPatch {
    tx_slot: usize,
    tx_float32: Option<bool>,
    mic_led_off: Option<bool>,
    noise_cancellation: Option<DjiNoiseCancellation>,
    tx_auto_record_mode: Option<DjiAutoRecordMode>,
    tx_low_battery_auto_record: Option<bool>,
    rx_channel_mode: Option<DjiChannelMode>,
    rx_safety_track: Option<bool>,
}

pub(crate) struct DjiPollOutcome {
    pub changed: bool,
    pub error: Option<String>,
    pub notice: Option<String>,
}

pub(crate) enum DjiTxRecordingIntent {
    None,
    StartQuickNote,
    EndQuickNote,
}

pub(crate) enum DjiUsbInput<'a> {
    Hex(&'a str),
    Bytes(&'a [u8]),
}

#[derive(Default)]
pub(crate) struct DjiUsbIngestOutcome {
    pub changed: bool,
    pub safe_hex: String,
    pub tx_recording_changes: Vec<(usize, bool)>,
}

impl DeviceHub {
    pub(crate) fn handle_dji_usb_event(&mut self, event: DjiUsbAdapterEvent) {
        match event {
            DjiUsbAdapterEvent::Connected { product_id } => self.dji.on_usb_connected(product_id),
            DjiUsbAdapterEvent::Disconnected => self.dji.on_usb_disconnected(),
            DjiUsbAdapterEvent::OutboundAck { up_to_seq } => {
                self.dji.ack(up_to_seq);
            }
        }
    }

    pub(crate) fn apply_dji_config(
        &mut self,
        root: &Path,
        patch: DjiConfigPatch,
        recording_locked: bool,
    ) -> Result<(), String> {
        let pref_patch = DjiCasePreferencePatch {
            auto_stereo_on_dual_tx: patch.auto_stereo_on_dual_tx,
            auto_import: patch.auto_import,
            tx_quick_note_sync: patch.tx_quick_note_sync,
            primary_tx_slot: patch.primary_tx_slot,
        };
        let has_pref = !pref_patch.is_empty();
        self.dji_case.validate_preferences(&pref_patch)?;
        let duml_patch = self.dji.prepare_duml_patch(&patch, recording_locked)?;
        if !has_pref && duml_patch.is_none() {
            return Err("至少需要指定一项 DJI 设置".into());
        }
        if has_pref {
            self.dji_case.apply_preferences(root, pref_patch)?;
        }
        if let Some(validated) = duml_patch {
            self.dji.apply_validated_duml_patch(validated)?;
        }
        Ok(())
    }

    pub(crate) fn set_dji_tx_internal_recording(
        &mut self,
        slot: usize,
        active: bool,
        now: u64,
    ) -> Result<(), String> {
        self.dji.set_tx_internal_recording(slot, active, now)
    }

    pub(crate) fn remember_dji_volume(
        &mut self,
        root: &Path,
        volume_id: &str,
    ) -> Result<(), String> {
        self.dji_case.remember(root, volume_id)
    }

    pub(crate) fn clear_dji_quicknote_if_matches(&mut self, record_id: &str) {
        self.dji.clear_tx_quicknote_trigger_if_matches(record_id);
    }

    pub(crate) fn ingest_dji_usb_input(
        &mut self,
        input: DjiUsbInput<'_>,
        now: u64,
        offset: Option<i32>,
    ) -> Result<DjiUsbIngestOutcome, String> {
        let (changed, safe_hex, events) = match input {
            DjiUsbInput::Hex(hex) => self.dji.ingest_usb_packet(hex, now, offset)?,
            DjiUsbInput::Bytes(bytes) => self.dji.ingest_usb_bytes(bytes, now, offset)?,
        };
        let tx_recording_changes = events
            .into_iter()
            .filter_map(|event| match event {
                DjiEvent::TxInternalRecordingChanged { slot, active } => Some((slot, active)),
                _ => None,
            })
            .collect();
        Ok(DjiUsbIngestOutcome {
            changed,
            safe_hex,
            tx_recording_changes,
        })
    }

    pub(crate) fn begin_dji_tx_recording_step(
        &mut self,
        slot: usize,
        active: bool,
        active_idle: bool,
        can_start: bool,
        quicknote_record_id: Option<&str>,
    ) -> DjiTxRecordingIntent {
        if active_idle {
            self.dji.clear_tx_quicknote_trigger();
        }
        if active {
            if self.dji_case.tx_quick_note_sync_enabled() && can_start {
                DjiTxRecordingIntent::StartQuickNote
            } else {
                DjiTxRecordingIntent::None
            }
        } else {
            let matches_trigger = self
                .dji
                .tx_quicknote_trigger()
                .is_some_and(|(triggered_slot, triggered_id)| {
                    triggered_slot == slot && quicknote_record_id == Some(triggered_id)
                });
            if matches_trigger {
                self.dji.clear_tx_quicknote_trigger();
                DjiTxRecordingIntent::EndQuickNote
            } else {
                DjiTxRecordingIntent::None
            }
        }
    }

    pub(crate) fn complete_dji_quicknote(&mut self, slot: usize, record_id: Option<String>) -> String {
        let hint = if let Some(record_id) = record_id {
            self.dji.set_tx_quicknote_trigger(slot, record_id);
            format!("DJI TX{} 内录键已启动桌面随心闪记", slot + 1)
        } else {
            format!("DJI TX{} 停止内录，已结束桌面随心闪记", slot + 1)
        };
        self.dji.note_hint(&hint);
        hint
    }

    pub(crate) fn reconcile_dji_auto_stereo(&mut self, locked: bool) -> Result<bool, String> {
        self.dji
            .update_auto_stereo(self.dji_case.auto_stereo_on_dual_tx(), locked)
    }

    pub(crate) fn poll_dji_tick(&mut self, elapsed: u64, recording: bool) -> (bool, bool) {
        self.dji.poll(elapsed, recording)
    }

    pub(crate) fn finish_dji_poll(
        &mut self,
        locked: bool,
        pause_ok: Option<bool>,
    ) -> DjiPollOutcome {
        let notice = pause_ok.map(|ok| {
            let hint = if ok {
                "DJI 发射器在充电仓中，已暂停录音，避免录空"
            } else {
                "DJI 发射器在充电仓中，当前无法暂停录音，请检查音源"
            };
            self.dji.note_hint(hint);
            hint.to_owned()
        });
        let (stereo_changed, error) = match self.reconcile_dji_auto_stereo(locked) {
            Ok(c) => (c, None),
            Err(error) => (true, Some(error)),
        };
        DjiPollOutcome {
            changed: stereo_changed || pause_ok.is_some(),
            error,
            notice,
        }
    }
}
