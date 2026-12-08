use crate::{
    capture::{
        microphone::{MicrophoneStatus, Phase},
        studio::CaptureSelection,
        ActiveCaptureSession, AllDayActiveSource, AllDayRun, SingleShotMode,
    },
    command::{CaptureAction, CaptureMode},
    *,
};
use koe_engine::frame::DecodedPacket;
use serde::Serialize;
use serde_json::json;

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

impl KoeRuntime {
    pub(crate) fn start_device_recording(&mut self, now: u64) -> Result<(), String> {
        if self.is_quitting() || self.store.requires_reopen() {
            return Err("当前状态暂不可开始录音豆录音".into());
        }
        if self.active_capture.microphone().is_some() {
            return Err("请先结束当前麦克风录音并完成保存".into());
        }
        if !self.active_capture.is_idle() {
            return Err("当前无法开始记录，请检查录音音源或结束当前记录".into());
        }
        if !self.device.is_connected() {
            return Err("请先连接录音豆".into());
        }
        let quitting = self.is_quitting();
        self.device.reset_failed_transfer_if_idle(quitting);
        self.ensure_device_idle()?;
        let outcome = self
            .device
            .session
            .start_realtime_recording(None, now.saturating_mul(1000));
        self.device.accept(outcome);
        Ok(())
    }

    pub(crate) fn stop_device_recording(&mut self) {
        self.device.stop_recording();
    }

    pub(crate) fn start_all_day(
        &mut self,
        source: &str,
        input_id: String,
        now: u64,
    ) -> Result<(), String> {
        if self.active_capture.all_day_run().is_some() {
            return Err("全天听记已在运行".into());
        }
        match source {
            "microphone" => {
                let session = self.build_microphone_session(input_id, false, None, now, false)?;
                let id = format!("day-{now}-{}", self.store.state().revision + 1);
                self.active_capture = ActiveCaptureSession::AllDay {
                    run: AllDayRun {
                        id,
                        stopping: false,
                    },
                    source: AllDayActiveSource::Microphone(Box::new(session)),
                };
            }
            "bean" => {
                self.start_device_recording(now)?;
                let id = format!("day-{now}-{}", self.store.state().revision + 1);
                self.active_capture = ActiveCaptureSession::AllDay {
                    run: AllDayRun {
                        id,
                        stopping: false,
                    },
                    source: AllDayActiveSource::Bean,
                };
            }
            _ => return Err(format!("请选择 {}或录音豆", self.platform.mic_label())),
        }
        self.captures.all_day_vad = None;
        self.captures.bean_backpressured = false;
        Ok(())
    }

    pub(crate) fn stop_all_day(&mut self) -> Result<(), String> {
        let is_mic = match &mut self.active_capture {
            ActiveCaptureSession::AllDay { run, source } => {
                run.stopping = true;
                !matches!(source, AllDayActiveSource::Bean)
            }
            _ => return Ok(()),
        };
        if is_mic {
            self.stop_microphone(false)?;
        } else {
            self.device.stop_recording();
        }
        Ok(())
    }

    pub(crate) fn reconcile_capture_session(&mut self) -> bool {
        match &mut self.active_capture {
            ActiveCaptureSession::Idle | ActiveCaptureSession::SingleShotMic { .. } => false,
            ActiveCaptureSession::BeanSingleShot { .. } => {
                if !self.bean_capture_pending() {
                    self.active_capture = ActiveCaptureSession::Idle;
                    true
                } else {
                    false
                }
            }
            ActiveCaptureSession::AllDay { .. } => {
                let bean_idle_stop = !self.device.session.device_recording_active
                    && self.captures.active.is_empty()
                    && !self.device.session.pending_realtime_subscribe;
                if let ActiveCaptureSession::AllDay { run, source } = &mut self.active_capture {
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
                let done = match &self.active_capture {
                    ActiveCaptureSession::AllDay { run, source } => {
                        run.stopping
                            && match source {
                                AllDayActiveSource::Microphone(_) => false,
                                AllDayActiveSource::DrainingMicrophone => true,
                                AllDayActiveSource::Bean => !self.bean_capture_pending(),
                            }
                            && self.captures.active.is_empty()
                            && !self.captures.sessions.iter().any(|(id, _)| {
                                self.store
                                    .record(id)
                                    .and_then(|r| r.all_day.as_ref())
                                    .is_some_and(|s| s.run_id == run.id)
                            })
                    }
                    _ => false,
                };
                if done {
                    self.captures.all_day_vad = None;
                    self.active_capture = ActiveCaptureSession::Idle;
                }
                done
            }
        }
    }

    pub(crate) fn bean_capture_pending(&self) -> bool {
        self.is_bean_meeting_recording()
            || self.device.session.pending_realtime_subscribe
            || !self.captures.bean_frames.is_empty()
            || !self.captures.active.is_empty()
            || self.device.finalized.iter().any(|recording| {
                recording.is_realtime
                    || self
                        .captures
                        .targets
                        .iter()
                        .any(|(fid, _)| *fid == recording.entry.id)
                    || self
                        .unsaved_bean_capture_record_id(recording.entry.id)
                        .is_some()
            })
    }

    pub(crate) fn start_capture_mode(
        &mut self,
        mode: CaptureMode,
        stay_on_page: bool,
        now: u64,
    ) -> Result<(), String> {
        self.start_selected_capture(
            mode,
            stay_on_page,
            self.capture_selection(),
            self.capture_studio.include_system_audio,
            now,
        )
    }

    pub(crate) fn start_system_audio_meeting(&mut self, now: u64) -> Result<(), String> {
        if !self.platform.supports_system_audio {
            return Err("当前平台不支持系统音频".into());
        }
        let mut selection = self.capture_selection();
        if selection.source == "bean" {
            selection =
                self.capture_selection_for(&super::studio::CaptureSourcePreference::SystemDefault);
        }
        self.start_selected_capture(CaptureMode::Meeting, true, selection, true, now)
    }

    fn start_selected_capture(
        &mut self,
        mode: CaptureMode,
        stay_on_page: bool,
        selection: CaptureSelection,
        include_system_audio: bool,
        now: u64,
    ) -> Result<(), String> {
        if !self.can_start_capture_mode(&selection) {
            return Err("当前无法开始记录，请检查录音音源或结束当前记录".into());
        }
        let bean = selection.source == "bean";
        let single_mode = match mode {
            CaptureMode::AllDay => {
                self.start_all_day(
                    if bean { "bean" } else { "microphone" },
                    selection.input_id,
                    now,
                )?;
                return Ok(());
            }
            CaptureMode::QuickNote => SingleShotMode::QuickNote,
            CaptureMode::Meeting => SingleShotMode::Meeting,
        };
        if bean {
            self.start_device_recording(now)?;
            self.active_capture = ActiveCaptureSession::BeanSingleShot { mode: single_mode };
        } else {
            let session = self.build_microphone_session(
                selection.input_id,
                include_system_audio,
                None,
                now,
                true,
            )?;
            let record_id = session.current_record_id().to_owned();
            self.active_capture = ActiveCaptureSession::SingleShotMic {
                session: Box::new(session),
                mode: Some(single_mode),
            };
            if single_mode == SingleShotMode::Meeting {
                self.selection.selected_live_minutes_record = Some(record_id);
            }
        }
        if single_mode == SingleShotMode::Meeting && !stay_on_page {
            self.go(Location {
                page: Page::LiveMinutes,
                ..Location::default()
            });
        }
        Ok(())
    }

    pub(crate) fn ingest_all_day_bean_ble(&mut self, bytes: &[u8], now: u64) -> bool {
        if self.device.explicitly_disconnected {
            return false;
        }
        let mut frames = self.device.session.reassemble_ble_frames(bytes).into_iter();
        let mut changed = frames.len() != 0;
        loop {
            let room = MAX_DEFERRED_BEAN_FRAMES - self.captures.bean_frames.len();
            self.captures.bean_frames.extend(frames.by_ref().take(room));
            let (progress, drained) = self.drain_all_day_bean_ble(now);
            changed |= progress;
            if frames.len() == 0 {
                break;
            }
            if !drained && self.captures.bean_frames.len() == MAX_DEFERRED_BEAN_FRAMES {
                if !self.captures.bean_backpressured {
                    self.captures.bean_backpressured = true;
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
            let Some(frame) = self.captures.bean_frames.pop_front() else {
                return (changed, true);
            };
            changed |= self.apply_all_day_bean_frame(&frame, now);
        }
    }

    fn apply_all_day_bean_frame(&mut self, frame: &DecodedPacket, now: u64) -> bool {
        let was_paused = self.device.session.realtime_paused();
        let outcome = self.device.session.ingest_ble_frame(frame, now);
        let changed = self.device.accept(outcome);
        if was_paused != self.device.session.realtime_paused() {
            if let Some(vad) = &mut self.captures.all_day_vad {
                vad.on_pause_resume();
            }
        }
        changed
    }

    pub(crate) fn close_all_day_bean_ble(&mut self, now: u64) {
        if self.active_capture.all_day_is_bean() && !self.drain_all_day_bean_ble(now).1 {
            // The old link still owns these frames and its decryptor. Only disk work can wait.
            self.checkpoint_deferred_bean(now);
            while let Some(frame) = self.captures.bean_frames.pop_front() {
                self.apply_all_day_bean_frame(&frame, now);
                self.checkpoint_deferred_bean(now);
            }
        }
        self.captures.bean_backpressured = false;
    }

    pub(crate) fn capture_action(
        &mut self,
        action: CaptureAction,
        clock_ns: Option<u64>,
    ) -> Result<(), String> {
        if self.active_capture.microphone().is_none()
            && self.is_bean_meeting_recording()
            && matches!(action, CaptureAction::Pause | CaptureAction::Resume)
        {
            let frame = self
                .device
                .session
                .set_realtime_paused(matches!(action, CaptureAction::Pause))
                .ok_or("当前录音豆状态无法暂停或继续")?;
            self.device.outbound.push(frame);
            return Ok(());
        }
        match action {
            CaptureAction::Pause => self.pause_microphone(),
            CaptureAction::Resume => {
                self.resume_microphone(clock_ns.ok_or("缺少恢复录音的采样时钟")?)
            }
            CaptureAction::End => {
                if self.active_capture.all_day_run().is_some() {
                    self.stop_all_day()
                } else if self.active_capture.microphone().is_some() {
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

    pub(crate) fn can_start_capture_mode(&self, selection: &CaptureSelection) -> bool {
        selection.can_start && self.active_capture.is_idle()
    }

    pub(crate) fn active_capture_json(
        &self,
        microphone: Option<&MicrophoneStatus>,
        live_duration_ms: u64,
    ) -> Value {
        let run = self.active_capture.all_day_run();
        let can_control = !self.is_quitting() && !self.store.requires_reopen();
        let mut actions = Vec::new();
        if let Some((mic, status)) = self.active_capture.microphone().zip(microphone) {
            let mode = self
                .active_capture
                .active_capture_mode_tag(false)
                .unwrap_or(CaptureMode::QuickNote);
            if can_control {
                if mic.save_error.is_some() {
                    actions.push(CaptureAction::RetrySave);
                    if mic.phase != Phase::Saving && run.is_none() {
                        actions.push(CaptureAction::Cancel);
                    }
                } else {
                    if mic.can_pause() {
                        actions.push(CaptureAction::Pause);
                    } else if mic.phase == Phase::Paused {
                        actions.push(CaptureAction::Resume);
                    }
                    if matches!(
                        mic.phase,
                        Phase::Starting | Phase::Recording | Phase::Pausing | Phase::Paused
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
                error: mic.save_error.as_deref().or(status.interruption),
                level: Some(mic.level),
            });
        }
        if let Some(mode) = self
            .active_capture
            .active_capture_mode_tag(self.is_bean_meeting_recording())
        {
            if can_control && self.device.awaiting_stop {
                actions.push(CaptureAction::RetryStop);
            } else if can_control
                && self.is_bean_meeting_recording()
                && !self.device.session.transfer.quiet_draining
            {
                if self.platform.kind == crate::workspace::platform::HostPlatformKind::Android
                    && !self.captures.active.is_empty()
                {
                    actions.push(if self.device.session.realtime_paused() {
                        CaptureAction::Resume
                    } else {
                        CaptureAction::Pause
                    });
                }
                actions.push(CaptureAction::End);
            }
            let mic_fallback_label;
            let source_label = if self.active_capture.all_day_is_microphone() {
                mic_fallback_label = self.platform.mic_label();
                mic_fallback_label.as_str()
            } else {
                self.device
                    .device_name
                    .as_deref()
                    .unwrap_or("Soundcore Work")
            };
            return json!(ActiveCapture {
                mode,
                phase: if self.device.awaiting_stop
                    || self.device.session.transfer.quiet_draining
                    || run.is_some_and(|r| r.stopping)
                    || !self.is_bean_meeting_recording()
                {
                    "stopping"
                } else if self.device.session.realtime_paused() {
                    "paused"
                } else if self.captures.active.is_empty() {
                    "starting"
                } else {
                    "recording"
                },
                source_label,
                duration_ms: live_duration_ms,
                actions,
                error: self.drain_error.as_deref(),
                level: None,
            });
        }
        Value::Null
    }
}
