//! Runtime-owned DJI USB transport and telemetry.
use super::dji_case::DjiCaseSnapshot;
use crate::KoeRuntime;
use chrono::{Datelike, FixedOffset, Local, TimeZone, Timelike};
use koe_engine::dji::duml::{self, DjiClockTime, DjiEvent, DjiSession, DumlFramer};
use serde::Serialize;
use std::collections::VecDeque;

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
#[derive(Default)]
pub(crate) struct DjiRuntime {
    framer: DumlFramer,
    session: DjiSession,
    product_id: Option<u16>,
    clock_queued: bool,
    next_seq: u64,
    pending: VecDeque<Outbound>,
    status_hint: Option<String>,
    tx_quicknote_trigger: Option<(usize, String)>,
}
impl DjiRuntime {
    pub(crate) fn on_usb_connected(&mut self, product_id: u16) {
        self.on_usb_disconnected();
        self.session.set_connected(true);
        self.product_id = Some(product_id);
    }
    pub(crate) fn on_usb_disconnected(&mut self) {
        self.framer.reset();
        self.session = DjiSession::default();
        self.product_id = None;
        self.clock_queued = false;
        self.pending.clear();
        self.status_hint = None;
        self.tx_quicknote_trigger = None;
    }
    pub(crate) fn tx_quicknote_trigger(&self) -> Option<(usize, &str)> {
        self.tx_quicknote_trigger
            .as_ref()
            .map(|(slot, id)| (*slot, id.as_str()))
    }
    pub(crate) fn set_tx_quicknote_trigger(&mut self, slot: usize, record_id: String) {
        self.tx_quicknote_trigger = Some((slot, record_id));
    }
    pub(crate) fn clear_tx_quicknote_trigger(&mut self) {
        self.tx_quicknote_trigger = None;
    }
    pub(crate) fn clear_tx_quicknote_trigger_if_matches(&mut self, record_id: &str) {
        if self
            .tx_quicknote_trigger
            .as_ref()
            .is_some_and(|(_, id)| id == record_id)
        {
            self.tx_quicknote_trigger = None;
        }
    }
    pub(crate) fn is_connected(&self) -> bool {
        self.session.connected()
    }
    pub(crate) fn is_audio_ready(&self) -> bool {
        self.session.is_audio_ready()
    }
    pub(crate) fn display_name(&self) -> String {
        self.session
            .receiver()
            .1
            .map(|id| id.device_name().trim())
            .filter(|name| !name.is_empty())
            .unwrap_or("DJI Mic Mini 2S")
            .to_owned()
    }
    pub(crate) fn has_charging_tx(&self) -> bool {
        (0..4).any(|slot| self.session.tx(slot).is_some_and(|tx| tx.charging()))
    }
    pub(crate) fn online_tx_summary(&self) -> Option<String> {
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

    /// Returns sanitized complete frames for the boundary recorder and any DUML events.
    pub(crate) fn ingest_usb_packet(
        &mut self,
        hex: &str,
        now: u64,
        offset: Option<i32>,
    ) -> Result<(bool, String, Vec<DjiEvent>), String> {
        if hex.len() > 2048
            || !hex.len().is_multiple_of(2)
            || !hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("DJI USB 数据格式无效".into());
        }
        if !self.is_connected() {
            return Ok((false, String::new(), Vec::new()));
        }
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "DJI USB 数据格式无效")?;
        let before = self.telemetry(false);
        let mut safe = String::new();
        let mut events = Vec::new();
        for frame in self.framer.push(&bytes) {
            if let Some(redacted) = duml::redact_frame(frame.raw()) {
                if let Some(bytes) = redacted.bytes() {
                    safe.push_str(&encode_hex(bytes));
                }
            }
            let update = self.session.ingest(&frame);
            for event in update.events() {
                if let DjiEvent::TxInternalRecordingChanged { slot, active } = event {
                    self.status_hint = Some(format!(
                        "DJI TX{} {}",
                        slot + 1,
                        if *active {
                            "开始内录"
                        } else {
                            "结束内录"
                        }
                    ));
                }
                events.push(event.clone());
            }
            if !self.clock_queued && frame.src() == 0x5a {
                if let Some(time) = clock_time(now, offset) {
                    self.clock_queued = self.session.queue_command(&duml::encode_set_time(1, time));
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
    pub(crate) fn ack(&mut self, seq: u64) -> bool {
        let len = self.pending.len();
        self.pending.retain(|p| p.seq > seq);
        len != self.pending.len()
    }
    pub(crate) fn poll(&mut self, elapsed: u64, recording: bool) -> (bool, bool) {
        self.session.set_recording_active(recording);
        let pause = self
            .session
            .poll_elapsed_ms(elapsed)
            .contains(&DjiEvent::AllTransmittersUnavailable);
        (self.release_outbound(elapsed), pause)
    }
    fn telemetry(&self, include_levels: bool) -> Telemetry {
        let (rx, identity) = self.session.receiver();
        Telemetry {
            connected: self.is_connected(),
            product_id: self.product_id,
            device_name: identity.map(|i| i.device_name().to_owned()),
            firmware_version: identity.map(|i| i.firmware_version().to_owned()),
            rx_battery_level: rx.map(|r| r.battery_level()),
            rx_charging: rx.is_some_and(|r| r.charging()),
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
    pub(crate) fn snapshot(&self, case: DjiCaseSnapshot) -> DjiSnapshotDto {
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

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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

impl KoeRuntime {
    pub(crate) fn dispatch_dji_packet(&mut self, hex: &str, now: u64) -> String {
        let entry = self.enter_runtime_step(now);
        let now = if now == 0 {
            self.env.clock().now_sec()
        } else {
            now
        };
        let (mut changed, safe, events) = match self
            .dji
            .ingest_usb_packet(hex, now, self.env.tz_offset_secs())
        {
            Ok(result) => result,
            Err(error) => {
                self.set_error(error);
                (false, String::new(), Vec::new())
            }
        };
        for event in events {
            if let DjiEvent::TxInternalRecordingChanged { slot, active } = event {
                changed |= self.handle_dji_tx_internal_recording_changed(slot, active, now);
            }
        }
        self.finish_runtime_step(entry, changed);
        if !safe.is_empty() {
            self.flight_recorder.record(
                crate::RuntimeInput::DispatchJson {
                    command: serde_json::json!({"type":"dji_usb_packet","hex":safe}),
                    now,
                },
                self.generation,
            );
        }
        self.snapshot_json(now)
    }

    fn handle_dji_tx_internal_recording_changed(
        &mut self,
        slot: usize,
        active: bool,
        now: u64,
    ) -> bool {
        use crate::capture::{ActiveCaptureSession, SingleShotMode};
        use crate::command::CaptureAction;

        if self.active_capture.is_idle() {
            self.dji.clear_tx_quicknote_trigger();
        }
        if active {
            if !self.dji_case.tx_quick_note_sync_enabled()
                || self.is_quitting()
                || self.store.requires_reopen()
                || !self.dji_ready()
                || !self.active_capture.is_idle()
                || self.is_bean_meeting_recording()
            {
                return false;
            }
            let Some(dji_input_id) = self.dji_audio_input().map(|input| input.id.clone()) else {
                return false;
            };
            let include_system =
                self.platform.supports_system_audio && self.capture_studio.include_system_audio;
            match self.build_microphone_session(dji_input_id, include_system, None, now) {
                Ok(mut session) => {
                    session.set_dji_tx_slot(slot);
                    let record_id = session.current_record_id().to_owned();
                    self.active_capture = ActiveCaptureSession::SingleShotMic {
                        session: Box::new(session),
                        mode: Some(SingleShotMode::QuickNote),
                    };
                    self.dji.set_tx_quicknote_trigger(slot, record_id);
                    let hint = format!("DJI TX{} 内录键已启动桌面随心闪记", slot + 1);
                    self.notice = Some(hint.clone());
                    self.dji.note_hint(&hint);
                    true
                }
                Err(_) => false,
            }
        } else {
            let matches_trigger = self.dji.tx_quicknote_trigger().is_some_and(
                |(triggered_slot, triggered_id)| {
                    triggered_slot == slot
                        && self.active_capture.single_shot_mic_mode()
                            == Some(SingleShotMode::QuickNote)
                        && self.active_capture.microphone().is_some_and(|m| {
                            m.current_record_id() == triggered_id && m.uses_dji_input()
                        })
                },
            );
            if !matches_trigger {
                return false;
            }
            self.dji.clear_tx_quicknote_trigger();
            if self.capture_action(CaptureAction::End, None).is_ok() {
                let hint = format!("DJI TX{} 停止内录，已结束桌面随心闪记", slot + 1);
                self.notice = Some(hint.clone());
                self.dji.note_hint(&hint);
                true
            } else {
                false
            }
        }
    }
    pub(crate) fn poll_dji(&mut self, elapsed: u64) -> bool {
        use crate::capture::microphone::Phase;
        let recording = self.active_capture.microphone().is_some_and(|m| {
            matches!(m.phase, Phase::Starting | Phase::Recording) && m.uses_dji_input()
        });
        let (changed, pause) = self.dji.poll(elapsed, recording);
        if pause {
            let hint = if self.pause_microphone().is_ok() {
                "DJI 发射器在充电仓中，已暂停录音，避免录空"
            } else {
                "DJI 发射器在充电仓中，当前无法暂停录音，请检查音源"
            };
            self.notice = Some(hint.into());
            self.dji.note_hint(hint);
        }
        changed || pause
    }
}
