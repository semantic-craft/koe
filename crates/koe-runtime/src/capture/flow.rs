use super::microphone::{MicSessionRequest, MicrophoneStatus};
use super::studio::CaptureSelection;
use super::{ActiveCaptureSession, AllDayActiveSource, AllDayRun, CaptureHub, SingleShotMode};
use crate::command::{CaptureAction, CaptureMode};
use crate::device::{DeviceHub, DeviceView};
use crate::observability::env::RuntimeEnv;
use crate::workspace::platform::{HostPlatformKind, HostPlatformProfile};
use crate::workspace::selection::WorkspaceSelection;
use crate::*;
use koe_engine::frame::DecodedPacket;
use koe_engine::session::TransferPhaseTag;
use serde::Serialize;
use serde_json::{json, Value};

const MAX_DEFERRED_BEAN_FRAMES: usize = 2_048;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ActiveCapture<'a> {
    mode: CaptureMode,
    phase: &'a str,
    source_label: &'a str,
    duration_ms: u64,
    actions: Vec<CaptureAction>,
    error: Option<&'a str>,
    level: Option<f64>,
}

pub(crate) struct CaptureFlowDeps<'a> {
    pub device: &'a mut DeviceHub,
    pub store: &'a ProductStore,
    pub selection: &'a mut WorkspaceSelection,
    pub platform: &'a HostPlatformProfile,
    pub env: &'a RuntimeEnv,
    pub quitting: bool,
    pub now: u64,
}

fn is_bean_meeting_recording(dev: &DeviceView<'_>) -> bool {
    dev.ble_recording_active
        || dev.ble_awaiting_stop
        || matches!(dev.ble_transfer_phase, TransferPhaseTag::StreamingRealtime)
}

impl CaptureHub {
    pub(crate) fn start_device_recording(
        &self,
        device: &mut DeviceHub,
        env: &RuntimeEnv,
        quitting: bool,
        requires_reopen: bool,
        now: u64,
    ) -> Result<(), String> {
        if quitting || requires_reopen {
            return Err("当前状态暂不可开始录音豆录音".into());
        }
        if self.active.microphone().is_some() {
            return Err("请先结束当前麦克风录音并完成保存".into());
        }
        if !self.active.is_idle() {
            return Err("当前无法开始记录，请检查录音音源或结束当前记录".into());
        }
        device.apply_ble_command(
            crate::device::BleCommand::StartRecording { quitting, now },
            env,
        )
    }

    pub(crate) fn start_all_day(
        &mut self,
        source: &str,
        input_id: String,
        deps: CaptureFlowDeps<'_>,
    ) -> Result<(), String> {
        if self.active.all_day_run().is_some() {
            return Err("全天听记已在运行".into());
        }
        let dev = deps.device.view();
        let bean_recording = is_bean_meeting_recording(&dev);
        match source {
            "microphone" => {
                let session = self.build_microphone_session(MicSessionRequest {
                    input_id,
                    include_system: false,
                    clock_ns: None,
                    now: deps.now,
                    allow_stereo_split: false,
                    dji_stereo_split_ready: dev.dji_stereo_split_ready,
                    supports_system_audio: deps.platform.supports_system_audio,
                    requires_reopen: deps.store.requires_reopen(),
                    bean_recording,
                    nonce: deps.env.next_nonce(),
                })?;
                let id = format!("day-{}-{}", deps.now, deps.store.state().revision + 1);
                self.active = ActiveCaptureSession::AllDay {
                    run: AllDayRun {
                        id,
                        stopping: false,
                    },
                    source: AllDayActiveSource::Microphone(Box::new(session)),
                };
            }
            "bean" => {
                self.start_device_recording(
                    deps.device,
                    deps.env,
                    deps.quitting,
                    deps.store.requires_reopen(),
                    deps.now,
                )?;
                let id = format!("day-{}-{}", deps.now, deps.store.state().revision + 1);
                self.active = ActiveCaptureSession::AllDay {
                    run: AllDayRun {
                        id,
                        stopping: false,
                    },
                    source: AllDayActiveSource::Bean,
                };
            }
            _ => return Err(format!("请选择 {}或录音豆", deps.platform.mic_label())),
        }
        self.captures.all_day_vad = None;
        self.captures.bean_backpressured = false;
        Ok(())
    }

    pub(crate) fn stop_all_day(
        &mut self,
        device: &mut DeviceHub,
        env: &RuntimeEnv,
    ) -> Result<(), String> {
        let is_mic = match &mut self.active {
            ActiveCaptureSession::AllDay { run, source } => {
                run.stopping = true;
                !matches!(source, AllDayActiveSource::Bean)
            }
            _ => return Ok(()),
        };
        if is_mic {
            if let Some(id) = self.begin_stop_microphone(false)? {
                device.clear_dji_quicknote_if_matches(&id);
            }
        } else {
            let _ = device.apply_ble_command(
                crate::device::BleCommand::StopRecording {
                    only_if_active: false,
                },
                env,
            );
        }
        Ok(())
    }

    pub(crate) fn reconcile_session(
        &mut self,
        root: &Path,
        store: &ProductStore,
        device: &DeviceHub,
    ) -> bool {
        match &mut self.active {
            ActiveCaptureSession::Idle | ActiveCaptureSession::SingleShotMic { .. } => false,
            ActiveCaptureSession::BeanSingleShot { .. } => {
                if !self.bean_capture_pending(root, store, device) {
                    self.active = ActiveCaptureSession::Idle;
                    true
                } else {
                    false
                }
            }
            ActiveCaptureSession::AllDay { .. } => {
                let dev = device.view();
                let bean_idle_stop = !dev.ble_recording_active
                    && self.captures.active.is_empty()
                    && !dev.ble_pending_realtime_subscribe;
                if let ActiveCaptureSession::AllDay { run, source } = &mut self.active {
                    match source {
                        AllDayActiveSource::DrainingMicrophone => {
                            run.stopping = true;
                        }
                        AllDayActiveSource::Bean if bean_idle_stop => {
                            run.stopping = true;
                        }
                        AllDayActiveSource::Bean | AllDayActiveSource::Microphone(_) => {}
                    }
                }
                let done = match &self.active {
                    ActiveCaptureSession::AllDay { run, source } => {
                        run.stopping
                            && match source {
                                AllDayActiveSource::Microphone(_) => false,
                                AllDayActiveSource::DrainingMicrophone => true,
                                AllDayActiveSource::Bean => {
                                    !self.bean_capture_pending(root, store, device)
                                }
                            }
                            && self.captures.active.is_empty()
                            && !self.captures.sessions.iter().any(|(id, _)| {
                                store
                                    .record(id)
                                    .and_then(|r| r.all_day.as_ref())
                                    .is_some_and(|s| s.run_id == run.id)
                            })
                    }
                    _ => false,
                };
                if done {
                    self.captures.all_day_vad = None;
                    self.active = ActiveCaptureSession::Idle;
                }
                done
            }
        }
    }

    pub(crate) fn bean_capture_pending(
        &self,
        root: &Path,
        store: &ProductStore,
        device: &DeviceHub,
    ) -> bool {
        let dev = device.view();
        is_bean_meeting_recording(&dev)
            || dev.ble_pending_realtime_subscribe
            || !self.captures.bean_frames.is_empty()
            || !self.captures.active.is_empty()
            || device.has_pending_bean_finalized(
                root,
                store,
                &self.captures.active,
                &self.captures.targets,
            )
    }

    pub(crate) fn start_capture_mode(
        &mut self,
        mode: CaptureMode,
        stay_on_page: bool,
        deps: CaptureFlowDeps<'_>,
    ) -> Result<(), String> {
        let dev = deps.device.view();
        let blocked = deps.quitting || deps.store.requires_reopen();
        let bean_recording = is_bean_meeting_recording(&dev);
        let selection = self.selection(&dev, deps.platform, blocked, bean_recording);
        let include_system_audio = self.studio.include_system_audio;
        self.start_selected_capture(mode, stay_on_page, selection, include_system_audio, deps)
    }

    pub(crate) fn start_system_audio_meeting(
        &mut self,
        deps: CaptureFlowDeps<'_>,
    ) -> Result<(), String> {
        if !deps.platform.supports_system_audio {
            return Err("当前平台不支持系统音频".into());
        }
        let dev = deps.device.view();
        let blocked = deps.quitting || deps.store.requires_reopen();
        let bean_recording = is_bean_meeting_recording(&dev);
        let mut selection = self.selection(&dev, deps.platform, blocked, bean_recording);
        if selection.source == "bean" {
            selection = self.system_default_selection(&dev, deps.platform, blocked, bean_recording);
        }
        self.start_selected_capture(CaptureMode::Meeting, true, selection, true, deps)
    }

    fn start_selected_capture(
        &mut self,
        mode: CaptureMode,
        stay_on_page: bool,
        selection: CaptureSelection,
        include_system_audio: bool,
        deps: CaptureFlowDeps<'_>,
    ) -> Result<(), String> {
        if !(selection.can_start && self.active.is_idle()) {
            return Err("当前无法开始记录，请检查录音音源或结束当前记录".into());
        }
        let bean = selection.source == "bean";
        let single_mode = match mode {
            CaptureMode::AllDay => {
                return self.start_all_day(
                    if bean { "bean" } else { "microphone" },
                    selection.input_id,
                    deps,
                );
            }
            CaptureMode::QuickNote => SingleShotMode::QuickNote,
            CaptureMode::Meeting => SingleShotMode::Meeting,
        };
        if bean {
            self.start_device_recording(
                deps.device,
                deps.env,
                deps.quitting,
                deps.store.requires_reopen(),
                deps.now,
            )?;
            self.active = ActiveCaptureSession::BeanSingleShot { mode: single_mode };
        } else {
            let dev = deps.device.view();
            let bean_recording = is_bean_meeting_recording(&dev);
            let session = self.build_microphone_session(MicSessionRequest {
                input_id: selection.input_id,
                include_system: include_system_audio,
                clock_ns: None,
                now: deps.now,
                allow_stereo_split: true,
                dji_stereo_split_ready: dev.dji_stereo_split_ready,
                supports_system_audio: deps.platform.supports_system_audio,
                requires_reopen: deps.store.requires_reopen(),
                bean_recording,
                nonce: deps.env.next_nonce(),
            })?;
            let record_id = session.current_record_id().to_owned();
            self.active = ActiveCaptureSession::SingleShotMic {
                session: Box::new(session),
                mode: Some(single_mode),
            };
            if single_mode == SingleShotMode::Meeting {
                deps.selection.selected_live_minutes_record = Some(record_id);
            }
        }
        if single_mode == SingleShotMode::Meeting && !stay_on_page {
            deps.selection.go(Location {
                page: Page::LiveMinutes,
                ..Location::default()
            });
        }
        Ok(())
    }

    fn apply_all_day_bean_frame(
        &mut self,
        device: &mut DeviceHub,
        frame: &DecodedPacket,
        now: u64,
    ) -> bool {
        let (changed, pause_toggled) = device.ingest_ble_frame(frame, now);
        if pause_toggled {
            if let Some(vad) = &mut self.captures.all_day_vad {
                vad.on_pause_resume();
            }
        }
        changed
    }

    fn enqueue_bean_ble_frames(&mut self, frames: &mut std::vec::IntoIter<DecodedPacket>) {
        let room = MAX_DEFERRED_BEAN_FRAMES - self.captures.bean_frames.len();
        self.captures.bean_frames.extend(frames.by_ref().take(room));
    }

    fn note_bean_backpressure(&mut self, drained: bool) -> (bool, bool) {
        if !drained && self.captures.bean_frames.len() == MAX_DEFERRED_BEAN_FRAMES {
            let first_trip = !self.captures.bean_backpressured;
            self.captures.bean_backpressured = true;
            (true, first_trip)
        } else {
            (false, false)
        }
    }

    fn pop_and_apply_bean_frame(&mut self, device: &mut DeviceHub, now: u64) -> Option<bool> {
        let frame = self.captures.bean_frames.pop_front()?;
        Some(self.apply_all_day_bean_frame(device, &frame, now))
    }

    fn flush_deferred_bean_frames(&mut self, device: &mut DeviceHub, now: u64) {
        // The old link still owns these frames and its decryptor. Only disk work can wait.
        self.checkpoint_deferred_bean(device, now);
        while let Some(frame) = self.captures.bean_frames.pop_front() {
            self.apply_all_day_bean_frame(device, &frame, now);
            self.checkpoint_deferred_bean(device, now);
        }
    }

    pub(crate) fn close_bean_ble_step(
        &mut self,
        drained_all_day: bool,
        device: &mut DeviceHub,
        now: u64,
    ) {
        if !drained_all_day {
            self.flush_deferred_bean_frames(device, now);
        }
        self.captures.bean_backpressured = false;
    }

    pub(crate) fn active_capture_json(
        &self,
        microphone: Option<&MicrophoneStatus>,
        live_duration_ms: u64,
        dev: &DeviceView<'_>,
        platform: &HostPlatformProfile,
        can_control: bool,
        drain_error: Option<&str>,
    ) -> Value {
        let run = self.active.all_day_run();
        if let Some((mic, status)) = self.active.microphone().zip(microphone) {
            let mut actions = Vec::new();
            let mode = self
                .active
                .active_capture_mode_tag(false)
                .unwrap_or(CaptureMode::QuickNote);
            if can_control {
                if mic.save_error().is_some() {
                    actions.push(CaptureAction::RetrySave);
                    if !mic.is_saving() && run.is_none() {
                        actions.push(CaptureAction::Cancel);
                    }
                } else {
                    if mic.can_pause() {
                        actions.push(CaptureAction::Pause);
                    } else if mic.is_paused() {
                        actions.push(CaptureAction::Resume);
                    }
                    if matches!(
                        mic.live_minutes_phase(),
                        "starting" | "recording" | "paused"
                    ) {
                        actions.push(CaptureAction::End);
                        if run.is_none() {
                            actions.push(CaptureAction::Cancel);
                        }
                    }
                }
            }
            return json!(ActiveCapture {
                mode,
                phase: status.phase,
                source_label: &status.input_label,
                duration_ms: status.duration_ms,
                actions,
                error: mic.save_error().or(status.interruption),
                level: Some(mic.level()),
            });
        }
        let bean_recording = is_bean_meeting_recording(dev);
        if let Some(mode) = self.active.active_capture_mode_tag(bean_recording) {
            let mut actions = Vec::new();
            if can_control && dev.ble_awaiting_stop {
                actions.push(CaptureAction::RetryStop);
            } else if can_control && bean_recording && !dev.ble_quiet_draining {
                if platform.kind == HostPlatformKind::Android && !self.captures.active.is_empty() {
                    actions.push(if dev.ble_realtime_paused {
                        CaptureAction::Resume
                    } else {
                        CaptureAction::Pause
                    });
                }
                actions.push(CaptureAction::End);
            }
            let mic_fallback_label;
            let source_label = if self.active.all_day_is_microphone() {
                mic_fallback_label = platform.mic_label();
                mic_fallback_label.as_str()
            } else {
                dev.ble_device_name.unwrap_or("Soundcore Work")
            };
            return json!(ActiveCapture {
                mode,
                phase: if dev.ble_awaiting_stop
                    || dev.ble_quiet_draining
                    || run.is_some_and(|r| r.stopping)
                    || !bean_recording
                {
                    "stopping"
                } else if dev.ble_realtime_paused {
                    "paused"
                } else if self.captures.active.is_empty() {
                    "starting"
                } else {
                    "recording"
                },
                source_label,
                duration_ms: live_duration_ms,
                actions,
                error: drain_error,
                level: None,
            });
        }
        Value::Null
    }
}

impl KoeRuntime {
    pub(crate) fn stop_device_recording(&mut self) {
        let _ = self.device.apply_ble_command(
            crate::device::BleCommand::StopRecording {
                only_if_active: false,
            },
            &self.env,
        );
    }

    pub(crate) fn ingest_all_day_bean_ble(&mut self, bytes: &[u8], now: u64) -> bool {
        let mut frames = self.device.reassemble_ble_frames(bytes).into_iter();
        let mut changed = frames.len() != 0;
        loop {
            self.capture.enqueue_bean_ble_frames(&mut frames);
            let (progress, drained) = self.drain_all_day_bean_ble(now);
            changed |= progress;
            if frames.len() == 0 {
                break;
            }
            let (full, stop_device) = self.capture.note_bean_backpressure(drained);
            if full {
                if stop_device {
                    self.stop_device_recording();
                }
                self.set_error("录音豆音频持续保存失败，缓冲已满，已请求停止录音");
                break;
            }
        }
        changed
    }

    pub(crate) fn drain_all_day_bean_ble(&mut self, now: u64) -> (bool, bool) {
        let mut changed = false;
        loop {
            // FILE_DONE and timer-driven finalization must see the buffer after checkpointing.
            if let Err(error) = self.save_captures(now) {
                self.set_error(error);
                return (changed, false);
            }
            let Some(step_changed) = self
                .capture
                .pop_and_apply_bean_frame(&mut self.device, now)
            else {
                return (changed, true);
            };
            changed |= step_changed;
        }
    }

    pub(crate) fn close_all_day_bean_ble(&mut self, now: u64) {
        let drained = !self.capture.view().all_day_is_bean || self.drain_all_day_bean_ble(now).1;
        self.capture
            .close_bean_ble_step(drained, &mut self.device, now);
    }

    pub(crate) fn capture_action(
        &mut self,
        action: CaptureAction,
        clock_ns: Option<u64>,
    ) -> Result<(), String> {
        let cap = self.capture.view();
        if !cap.has_microphone
            && self.is_bean_meeting_recording()
            && matches!(action, CaptureAction::Pause | CaptureAction::Resume)
        {
            return self.device.apply_ble_command(
                crate::device::BleCommand::SetRealtimePaused(matches!(action, CaptureAction::Pause)),
                &self.env,
            );
        }
        match action {
            CaptureAction::Pause => self.capture.pause_microphone(),
            CaptureAction::Resume => self
                .capture
                .resume_microphone(clock_ns.ok_or("缺少恢复录音的采样时钟")?),
            CaptureAction::End => {
                if cap.all_day_active {
                    self.capture.stop_all_day(&mut self.device, &self.env)
                } else if cap.has_microphone {
                    self.stop_microphone(false)
                } else if self.is_bean_meeting_recording() {
                    self.stop_device_recording();
                    Ok(())
                } else {
                    Ok(())
                }
            }
            CaptureAction::RetryStop => {
                self.stop_device_recording();
                Ok(())
            }
            CaptureAction::RetrySave => self.save_microphone(),
            CaptureAction::Cancel => self.stop_microphone(true),
        }
    }
}
