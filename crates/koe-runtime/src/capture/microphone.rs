use super::CaptureHub;
use super::{ActiveCaptureSession, SingleShotMode, TakenMicSlot};
use crate::command::CaptureTiming;
use crate::device::DeviceHub;
use crate::processing::ProcessingHub;
use crate::speech::CaptureOrigin;
use crate::workspace::platform::HostPlatformProfile;
use crate::workspace::selection::WorkspaceSelection;
use crate::*;
use koe_client_services::capture_asset::{AppendOutcome, CaptureAsset};
use koe_engine::product::{place_capture_span, CaptureLaneRecord, CaptureSpan};
use koe_engine::session::TransferPhaseTag;
use koe_engine::SegmentDecision;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Starting,
    Recording,
    Pausing,
    Paused,
    Stopping,
    CapacityReached,
    Cancelling,
    Saving,
}

#[derive(Clone, Copy)]
struct CallbackProgress {
    written_samples: usize,
    delivered_samples: usize,
    pending_rollover: bool,
    detect_rollover: bool,
    expected_len: usize,
    clock: Option<(u64, u64)>,
}

struct Lane {
    timeline: Vec<CaptureSpan>,
    paused: bool,
    asset_id: String,
    next_sequence: u64,
    callback: Option<CallbackProgress>,
    asset: Option<CaptureAsset>,
    sample_rate: Option<u32>,
    producer_stopped: bool,
    interruption: Option<String>,
    save_error: Option<String>,
}

pub(super) struct MicrophoneSession {
    record_id: String,
    current_record_id: String,
    segment_offset_ns: u64,
    session_id: String,
    input_id: String,
    dji_input: bool,
    dji_stereo_split: bool,
    dji_tx_slot: Option<usize>,
    created_at: u64,
    segment_started_at: Option<u64>,
    clock_ns: Option<u64>,
    epoch: u64,
    epoch_offset_ns: u64,
    phase: Phase,
    lanes: BTreeMap<String, Lane>,
    level: f64,
    save_error: Option<String>,
}

pub(crate) struct MicrophoneStatus<'a> {
    pub phase: &'static str,
    pub duration_ms: u64,
    pub input_label: String,
    input_badge: String,
    pub interruption: Option<&'a str>,
}

#[derive(PartialEq, Eq)]
pub(crate) struct PcmMicMeta {
    record_id: String,
    phase: Phase,
    lane_count: usize,
    save_error: Option<String>,
    interruption: Option<String>,
    lane_error: Option<String>,
}

pub(crate) struct MicPcmReceipt {
    pub next_sequence: u64,
    pub has_lane_error: bool,
    pub duration_ms: u64,
    pub level_milli: u32,
    pub unchanged: bool,
}

pub(super) struct MicSessionRequest {
    pub input_id: String,
    pub include_system: bool,
    pub clock_ns: Option<u64>,
    pub now: u64,
    pub allow_stereo_split: bool,
    pub dji_stereo_split_ready: bool,
    pub supports_system_audio: bool,
    pub requires_reopen: bool,
    pub bean_recording: bool,
    pub nonce: u64,
}

enum MicChunkAck {
    Delivered,
    Rotated,
}

pub(crate) struct MicChunkDriver {
    progress: CallbackProgress,
    rate: u32,
    next_sequence: u64,
    pending_ack: Option<MicChunkAck>,
}

pub(crate) struct MicDelivery {
    pub record_id: String,
    pub mic_mode: Option<RecordMode>,
    pub created: u64,
    pub dual: bool,
    pub dji_stereo_split: bool,
    pub dji_tx_slot: Option<usize>,
    pub uses_dji_input: bool,
    pub start: usize,
    pub end: usize,
    pub rate: u32,
}

pub(crate) enum MicChunkStep {
    Done,
    Deliver(MicDelivery),
    Rotate,
}

pub(crate) enum MicSavePrep {
    Done,
    CancelUncommitted(String),
    Continue,
}

pub(crate) struct MicSaveOutcome {
    pub finish_speech_id: Option<String>,
    pub dji_stereo_split: bool,
    pub open_record_id: Option<String>,
    pub notice: Option<String>,
}

impl MicrophoneSession {
    pub(super) fn input_id(&self) -> &str {
        &self.input_id
    }

    pub(super) fn uses_dji_input(&self) -> bool {
        self.dji_input
    }

    pub(super) fn is_paused(&self) -> bool {
        self.phase == Phase::Paused
    }

    pub(super) fn is_recording_or_starting(&self) -> bool {
        matches!(self.phase, Phase::Starting | Phase::Recording)
    }

    pub(super) fn is_saving(&self) -> bool {
        self.phase == Phase::Saving
    }

    pub(super) fn save_error(&self) -> Option<&str> {
        self.save_error.as_deref()
    }

    pub(super) fn level(&self) -> f64 {
        self.level
    }

    pub(super) fn live_minutes_phase(&self) -> &'static str {
        match self.phase {
            Phase::Starting => "starting",
            Phase::Recording | Phase::Pausing => "recording",
            Phase::Paused => "paused",
            Phase::Stopping | Phase::CapacityReached | Phase::Cancelling | Phase::Saving => {
                "finishing"
            }
        }
    }

    pub(super) fn set_dji_tx_slot(&mut self, slot: usize) {
        self.dji_tx_slot = Some(slot);
    }

    pub(super) fn can_pause(&self) -> bool {
        self.phase == Phase::Recording && self.clock_ns.is_some()
    }

    pub(super) fn lane_count(&self) -> usize {
        self.lanes.len()
    }

    pub(super) fn duration_ms(&self) -> u64 {
        let lane_ms = self
            .lanes
            .values()
            .map(|l| {
                l.timeline
                    .last()
                    .and_then(|s| s.end_ns(l.sample_rate?))
                    .map_or_else(
                        || l.asset.as_ref().map_or(0, |a| a.duration_ms()),
                        |n| n / 1_000_000,
                    )
            })
            .max()
            .unwrap_or(0);
        lane_ms + self.segment_offset_ns / 1_000_000
    }

    fn level_milli(&self) -> u32 {
        (self.level.clamp(0.0, 1.0) * 1000.0).round() as u32
    }

    fn pcm_meta(&self, lane: &str) -> PcmMicMeta {
        PcmMicMeta {
            record_id: self.current_record_id.clone(),
            phase: self.phase,
            lane_count: self.lanes.len(),
            save_error: self.save_error.clone(),
            interruption: self
                .lanes
                .values()
                .find_map(|l| l.interruption.clone()),
            lane_error: self.lanes.get(lane).and_then(|l| l.save_error.clone()),
        }
    }

    pub(super) fn current_record_id(&self) -> &str {
        &self.current_record_id
    }

    pub(super) fn owns_id(&self, id: &str) -> bool {
        self.current_record_id == id || self.lanes.values().any(|l| l.asset_id == id)
    }

    pub(super) fn audio_filenames(&self) -> BTreeSet<String> {
        let mut files = BTreeSet::from([
            format!("{}.wav", self.record_id),
            format!("{}.opus", self.record_id),
        ]);
        for lane in self.lanes.values() {
            files.insert(format!("{}.wav", lane.asset_id));
        }
        files
    }

    fn matches(&self, record: &str, session: &str, lane: &str) -> bool {
        self.record_id == record && self.session_id == session && self.lanes.contains_key(lane)
    }

    fn lane_receipt_state(&self, record: &str, session: &str, lane: &str) -> Option<(u64, bool)> {
        if !self.matches(record, session, lane) {
            return None;
        }
        let lane = self.lanes.get(lane)?;
        Some((lane.next_sequence, lane.save_error.is_some()))
    }

    fn refresh_error(&mut self) {
        self.save_error = self.lanes.values().find_map(|l| l.save_error.clone());
    }

    /// A lane failure only ends the session once no lane can still deliver audio.
    fn all_lanes_failed_or_stopped(&self) -> bool {
        self.lanes
            .values()
            .all(|l| l.producer_stopped || l.interruption.is_some())
    }

    fn lanes_ready(&self) -> bool {
        self.lanes
            .values()
            .all(|l| l.asset.is_some() || l.producer_stopped)
            && self.lanes.values().any(|l| l.asset.is_some())
    }

    fn lanes_paused(&self) -> bool {
        self.lanes.values().all(|l| l.paused || l.producer_stopped)
    }
}

impl CaptureHub {
    pub(crate) fn mic_pcm_meta(&self, lane: &str) -> Option<PcmMicMeta> {
        self.active.microphone().map(|m| m.pcm_meta(lane))
    }

    pub(crate) fn mic_pcm_receipt(
        &self,
        record_id: &str,
        session_id: &str,
        lane: &str,
        prev_meta: Option<&PcmMicMeta>,
    ) -> Option<MicPcmReceipt> {
        let m = self.active.microphone()?;
        let (next_sequence, has_lane_error) = m.lane_receipt_state(record_id, session_id, lane)?;
        let unchanged = prev_meta.is_some_and(|prev| *prev == m.pcm_meta(lane));
        Some(MicPcmReceipt {
            next_sequence,
            has_lane_error,
            duration_ms: m.duration_ms(),
            level_milli: m.level_milli(),
            unchanged,
        })
    }

    pub(super) fn build_microphone_session(
        &self,
        spec: MicSessionRequest,
    ) -> Result<MicrophoneSession, String> {
        if spec.include_system && !spec.supports_system_audio {
            return Err("当前平台不支持录制系统音频".into());
        }
        if self.active.microphone().is_some() {
            return Err("请先结束当前录音并完成保存".into());
        }
        if spec.bean_recording {
            return Err("录音豆正在录音中，请先结束当前录音".into());
        }
        if !self.active.is_idle() {
            return Err("请先结束当前录音并完成保存".into());
        }
        if spec.requires_reopen {
            return Err("工作区保存结果未知，请重新打开后录音".into());
        }
        if spec.input_id.len() > 256 {
            return Err("输入设备标识过长".into());
        }
        let dji_input = self.matches_dji_input(&spec.input_id);
        let dji_stereo_split =
            spec.allow_stereo_split && dji_input && spec.dji_stereo_split_ready;
        let id = format!("mic-{}-{}", spec.now, spec.nonce);
        let mut lanes = BTreeMap::new();
        let mut insert_lane = |lane: &str, asset_id: String| {
            lanes.insert(
                lane.to_owned(),
                Lane {
                    timeline: Vec::new(),
                    paused: false,
                    asset_id,
                    next_sequence: 0,
                    callback: None,
                    asset: None,
                    sample_rate: None,
                    producer_stopped: false,
                    interruption: None,
                    save_error: None,
                },
            );
        };
        if dji_stereo_split {
            insert_lane("dji_tx1", id.clone());
            insert_lane("dji_tx2", format!("{id}-dji-tx2"));
        } else {
            insert_lane("microphone", id.clone());
        }
        if spec.include_system {
            insert_lane("system", format!("{id}-system"));
        }
        Ok(MicrophoneSession {
            record_id: id.clone(),
            current_record_id: id.clone(),
            segment_offset_ns: 0,
            session_id: format!("{id}-session"),
            input_id: spec.input_id,
            dji_input,
            dji_stereo_split,
            dji_tx_slot: None,
            created_at: spec.now,
            segment_started_at: Some(spec.now),
            clock_ns: spec.clock_ns,
            epoch: 0,
            epoch_offset_ns: 0,
            phase: Phase::Starting,
            lanes,
            level: 0.0,
            save_error: None,
        })
    }

    fn start_microphone_session(
        &mut self,
        input_id: String,
        include_system: bool,
        clock_ns: Option<u64>,
        dev: &crate::device::DeviceView<'_>,
        platform: &HostPlatformProfile,
        meta: (bool, u64, u64),
    ) -> Result<(), String> {
        let (requires_reopen, now, nonce) = meta;
        let bean_recording = dev.ble_recording_active
            || dev.ble_awaiting_stop
            || matches!(dev.ble_transfer_phase, TransferPhaseTag::StreamingRealtime);
        let session = self.build_microphone_session(MicSessionRequest {
            input_id,
            include_system,
            clock_ns,
            now,
            allow_stereo_split: true,
            dji_stereo_split_ready: dev.dji_stereo_split_ready,
            supports_system_audio: platform.supports_system_audio,
            requires_reopen,
            bean_recording,
            nonce,
        })?;
        self.active = ActiveCaptureSession::SingleShotMic {
            session: Box::new(session),
            mode: None,
        };
        Ok(())
    }

    pub(crate) fn start_dji_quicknote(
        &mut self,
        slot: usize,
        now: u64,
        dev: &crate::device::DeviceView<'_>,
        platform: &HostPlatformProfile,
        requires_reopen: bool,
        nonce: u64,
    ) -> Option<String> {
        let input_id = self.dji_audio_input()?.id.clone();
        let bean_recording = dev.ble_recording_active
            || dev.ble_awaiting_stop
            || matches!(dev.ble_transfer_phase, TransferPhaseTag::StreamingRealtime);
        let mut session = self
            .build_microphone_session(MicSessionRequest {
                input_id,
                include_system: platform.supports_system_audio && self.studio.include_system_audio,
                clock_ns: None,
                now,
                allow_stereo_split: true,
                dji_stereo_split_ready: dev.dji_stereo_split_ready,
                supports_system_audio: platform.supports_system_audio,
                requires_reopen,
                bean_recording,
                nonce,
            })
            .ok()?;
        session.set_dji_tx_slot(slot);
        let record_id = session.current_record_id().to_owned();
        self.active = ActiveCaptureSession::SingleShotMic {
            session: Box::new(session),
            mode: Some(SingleShotMode::QuickNote),
        };
        Some(record_id)
    }

    pub(crate) fn microphone_prepared(
        &mut self,
        record: &str,
        session: &str,
        epoch: u64,
        clock_ns: u64,
    ) -> Result<(), String> {
        let Some(m) = self.active.microphone_mut() else {
            return Ok(());
        };
        if m.record_id != record || m.session_id != session || m.epoch != epoch {
            return Ok(());
        }
        if m.phase != Phase::Starting || m.lanes.values().any(|l| l.sample_rate.is_some()) {
            return Ok(());
        }
        match m.clock_ns {
            Some(previous) if previous != clock_ns => Err("采集时钟已经确认，不能覆盖".into()),
            _ => {
                m.clock_ns = Some(clock_ns);
                Ok(())
            }
        }
    }

    pub(crate) fn pause_microphone(&mut self) -> Result<(), String> {
        let m = self.active.microphone_mut().ok_or("没有活动录音")?;
        if !m.can_pause() {
            return Err("当前录音尚不能暂停".into());
        }
        for lane in m.lanes.values_mut() {
            if let Some(asset) = lane.asset.as_mut() {
                asset.flush_durable()?;
            }
        }
        m.phase = Phase::Pausing;
        m.level = 0.0;
        if let Some(vad) = &mut self.captures.all_day_vad {
            vad.on_pause_resume();
        }
        Ok(())
    }

    pub(crate) fn microphone_paused(
        &mut self,
        record: &str,
        session: &str,
        lane: &str,
        sequence: u64,
        epoch: u64,
    ) -> Result<(), String> {
        let Some(m) = self.active.microphone_mut() else {
            return Ok(());
        };
        if !m.matches(record, session, lane) || epoch != m.epoch {
            return Ok(());
        }
        if m.phase != Phase::Pausing {
            return Err("当前未请求暂停".into());
        }
        let Some(l) = m.lanes.get_mut(lane) else {
            return Ok(());
        };
        if sequence != l.next_sequence {
            return Err("仍有音频等待保存".into());
        }
        if let Some(asset) = l.asset.as_mut() {
            asset.flush_durable()?;
        }
        l.paused = true;
        m.level = 0.0;
        if m.lanes_paused() {
            m.phase = Phase::Paused;
        }
        Ok(())
    }

    pub(crate) fn resume_microphone(&mut self, clock_ns: u64) -> Result<(), String> {
        let m = self.active.microphone_mut().ok_or("没有活动录音")?;
        if m.phase != Phase::Paused {
            return Err("等待所有音源暂停并排空后才能继续".into());
        }
        let offset = m
            .lanes
            .values()
            .filter_map(|l| l.timeline.last()?.end_ns(l.sample_rate?))
            .max()
            .map(|offset| offset.saturating_add(m.segment_offset_ns))
            .unwrap_or(m.segment_offset_ns.max(m.epoch_offset_ns));
        let previous_end = m
            .clock_ns
            .and_then(|n| n.checked_add(offset - m.epoch_offset_ns))
            .ok_or("采样时钟无效")?;
        if clock_ns < previous_end {
            return Err("恢复时钟早于已接收音频".into());
        }
        m.epoch = m.epoch.checked_add(1).ok_or("采集代次耗尽")?;
        m.clock_ns = Some(clock_ns);
        m.epoch_offset_ns = offset;
        m.phase = Phase::Recording;
        for l in m.lanes.values_mut().filter(|l| !l.producer_stopped) {
            l.paused = false;
        }
        if let Some(vad) = &mut self.captures.all_day_vad {
            vad.on_pause_resume();
        }
        Ok(())
    }

    pub(super) fn begin_stop_microphone(&mut self, cancel: bool) -> Result<Option<String>, String> {
        let Some(m) = self.active.microphone_mut() else {
            return Ok(None);
        };
        if m.phase == Phase::Saving {
            return Err("正在保存录音，请完成保存后继续".into());
        }
        m.level = 0.0;
        if cancel {
            m.phase = Phase::Cancelling;
        } else if !matches!(m.phase, Phase::Cancelling | Phase::CapacityReached) {
            m.phase = Phase::Stopping;
        }
        Ok(Some(m.current_record_id.clone()))
    }

    pub(crate) fn microphone_started(
        &mut self,
        root: &Path,
        record: &str,
        session: &str,
        lane: &str,
        rate: u32,
    ) -> Result<(), String> {
        let Some(m) = self.active.microphone_mut() else {
            return Ok(());
        };
        if !m.matches(record, session, lane) {
            return Ok(());
        }
        if !matches!(m.phase, Phase::Starting | Phase::Recording) {
            return Ok(());
        }
        let Some(l) = m.lanes.get_mut(lane) else {
            return Ok(());
        };
        if l.sample_rate.is_some() || l.producer_stopped {
            return Ok(());
        }
        if !(8000..=96000).contains(&rate) {
            l.interruption = Some("音频格式不受支持，未保存该路录音".into());
            if m.all_lanes_failed_or_stopped() {
                m.phase = Phase::Stopping;
            }
            return Err("音频采样率不受支持".into());
        }
        l.sample_rate = Some(rate);
        match CaptureAsset::create(root, &l.asset_id, rate) {
            Ok(asset) => {
                l.asset = Some(asset);
                if m.phase == Phase::Starting && m.lanes_ready() {
                    m.phase = Phase::Recording;
                }
                Ok(())
            }
            Err(error) => {
                l.save_error = Some(error.clone());
                m.refresh_error();
                m.phase = Phase::Stopping;
                Err(error)
            }
        }
    }

    fn begin_mic_chunk(
        &self,
        identity: (&str, &str, &str),
        sequence: u64,
        samples_len: usize,
        timing: Option<CaptureTiming>,
    ) -> Result<Option<MicChunkDriver>, String> {
        let (record, session, lane) = identity;
        let Some(m) = self.active.microphone() else {
            return Ok(None);
        };
        if !m.matches(record, session, lane) {
            return Ok(None);
        }
        let l = m.lanes.get(lane).ok_or("缺少音源")?;
        if l.paused || timing.is_some_and(|t| t.epoch != m.epoch) {
            return Err("采集代次已结束".into());
        }
        if l.producer_stopped {
            return Err("采集会话已经结束".into());
        }
        if sequence != l.next_sequence {
            return Err("音频块顺序不连续".into());
        }
        if samples_len == 0 || samples_len > 8192 {
            return Err("音频块无效或过大".into());
        }
        let rate = l.sample_rate.unwrap_or(koe_engine::wav::ASR_SAMPLE_RATE);
        let clock = timing.map(|t| (t.epoch, t.captured_start_ns));
        let progress = l.callback.unwrap_or(CallbackProgress {
            written_samples: 0,
            delivered_samples: 0,
            pending_rollover: false,
            detect_rollover: lane == "microphone"
                && self.active.is_active_all_day_microphone()
                && matches!(m.phase, Phase::Recording | Phase::Pausing),
            expected_len: samples_len,
            clock,
        });
        if progress.expected_len != samples_len || progress.clock != clock {
            return Err("重试的音频块长度或采样时钟已改变".into());
        }
        let next_sequence = sequence.checked_add(1).ok_or("采集序号耗尽")?;
        Ok(Some(MicChunkDriver {
            progress,
            rate,
            next_sequence,
            pending_ack: None,
        }))
    }

    fn step_mic_chunk(
        &mut self,
        driver: &mut MicChunkDriver,
        lane: &str,
        samples: &[i16],
        timing: Option<CaptureTiming>,
        store: &ProductStore,
        last_now_sec: u64,
    ) -> Result<MicChunkStep, String> {
        if let Some(ack) = driver.pending_ack.take() {
            match ack {
                MicChunkAck::Delivered => {
                    driver.progress.delivered_samples = driver.progress.written_samples;
                }
                MicChunkAck::Rotated => {
                    driver.progress.pending_rollover = false;
                }
            }
            self.active
                .microphone_mut()
                .and_then(|m| m.lanes.get_mut(lane))
                .ok_or("缺少音源")?
                .callback = Some(driver.progress);
        }

        loop {
            let m = self.active.microphone().ok_or("没有活动录音")?;
            if matches!(m.phase, Phase::Cancelling | Phase::CapacityReached) {
                break;
            }
            if driver.progress.delivered_samples < driver.progress.written_samples {
                if lane == "microphone" || store.record(m.current_record_id()).is_none() {
                    let start = driver.progress.delivered_samples;
                    let end = driver.progress.written_samples;
                    let m_mut = self.active.microphone_mut().ok_or("没有活动录音")?;
                    let record_id = m_mut.current_record_id.clone();
                    let created = *m_mut.segment_started_at.get_or_insert(last_now_sec);
                    let dual = m_mut.lanes.len() > 1;
                    let dji_stereo_split = m_mut.dji_stereo_split;
                    let dji_tx_slot = m_mut.dji_tx_slot;
                    let uses_dji_input = m_mut.uses_dji_input();
                    let mic_mode = self
                        .active
                        .single_shot_mic_mode()
                        .map(SingleShotMode::to_record_mode);
                    driver.pending_ack = Some(MicChunkAck::Delivered);
                    return Ok(MicChunkStep::Deliver(MicDelivery {
                        record_id,
                        mic_mode,
                        created,
                        dual,
                        dji_stereo_split,
                        dji_tx_slot,
                        uses_dji_input,
                        start,
                        end,
                        rate: driver.rate,
                    }));
                }
                driver.progress.delivered_samples = driver.progress.written_samples;
                self.active
                    .microphone_mut()
                    .and_then(|m| m.lanes.get_mut(lane))
                    .ok_or("缺少音源")?
                    .callback = Some(driver.progress);
            }
            if driver.progress.pending_rollover {
                driver.pending_ack = Some(MicChunkAck::Rotated);
                return Ok(MicChunkStep::Rotate);
            }
            if driver.progress.written_samples == samples.len() {
                break;
            }
            let part_timing = timing
                .map(|mut timing| {
                    let offset_ns = driver.progress.written_samples as u64 * 1_000_000_000
                        / u64::from(driver.rate);
                    timing.captured_start_ns = timing
                        .captured_start_ns
                        .checked_add(offset_ns)
                        .ok_or("采样时钟无效")?;
                    Ok::<_, &str>(timing)
                })
                .transpose()?;
            let result = self.append_microphone_pcm(
                lane,
                driver.rate,
                &samples[driver.progress.written_samples..],
                part_timing,
                driver.progress.detect_rollover,
            );
            let l = self
                .active
                .microphone_mut()
                .ok_or("没有活动录音")?
                .lanes
                .get_mut(lane)
                .ok_or("缺少音源")?;
            let (count, rotate) = match result {
                Ok(write) => write,
                Err(error) => {
                    if l.save_error.is_some() {
                        l.callback = Some(driver.progress);
                    }
                    return Err(error);
                }
            };
            driver.progress.written_samples += count;
            driver.progress.pending_rollover = rotate;
            l.callback = Some(driver.progress);
        }

        let m = self.active.microphone_mut().ok_or("没有活动录音")?;
        let l = m.lanes.get_mut(lane).ok_or("缺少音源")?;
        l.next_sequence = driver.next_sequence;
        l.callback = None;
        l.save_error = None;
        m.refresh_error();
        Ok(MicChunkStep::Done)
    }

    fn fail_mic_chunk_delivery(&mut self, lane: &str, error: String) -> Result<(), String> {
        let m = self.active.microphone_mut().ok_or("没有活动录音")?;
        m.lanes.get_mut(lane).ok_or("缺少音源")?.save_error = Some(error.clone());
        m.refresh_error();
        m.phase = Phase::Stopping;
        Err(error)
    }

    fn append_microphone_pcm(
        &mut self,
        lane: &str,
        rate: u32,
        samples: &[i16],
        timing: Option<CaptureTiming>,
        detect_rollover: bool,
    ) -> Result<(usize, bool), String> {
        let mut vad = if detect_rollover {
            Some(self.all_day_vad(rate)?.clone())
        } else {
            None
        };
        let (count, decision) = vad
            .as_mut()
            .map_or((samples.len(), SegmentDecision::Continue), |vad| {
                vad.feed_until_rotation(samples)
            });
        let rotate = decision != SegmentDecision::Continue;
        if count == 0 {
            return Ok((0, rotate));
        }
        let samples = &samples[..count];
        let m = self.active.microphone_mut().ok_or("没有活动录音")?;
        let l = m.lanes.get_mut(lane).ok_or("缺少音源")?;
        let placement = match (m.clock_ns, timing.map(|t| t.captured_start_ns)) {
            (Some(base), Some(at)) => {
                let start = at
                    .checked_sub(base)
                    .and_then(|n| n.checked_add(m.epoch_offset_ns))
                    .ok_or("采样时钟无效")?;
                let tolerance_ns = 1_000_000_000u64.div_ceil(u64::from(rate));
                if start.saturating_add(tolerance_ns) < m.segment_offset_ns {
                    return Err("采样时钟无效".into());
                }
                let start = start.saturating_sub(m.segment_offset_ns);
                Some(
                    place_capture_span(
                        &l.timeline,
                        l.sample_rate.ok_or("音频尚未就绪")?,
                        m.epoch,
                        start,
                        samples.len(),
                    )
                    .map_err(|_| "采样时间重叠、间隔过大或时间轴已满")?,
                )
            }
            (None, None) => None,
            _ => return Err("采样时钟缺失或未初始化".into()),
        };
        let result = l.asset.as_mut().ok_or("音频尚未就绪")?.append(samples);
        match result {
            Ok(AppendOutcome::Written) => {
                if let Some((span, merge)) = placement {
                    if merge {
                        if let Some(last) = l.timeline.last_mut() {
                            *last = span;
                        } else {
                            l.timeline.push(span);
                        }
                    } else {
                        l.timeline.push(span);
                    }
                }
                if matches!(lane, "microphone" | "dji_tx1" | "dji_tx2") {
                    let sum_sq: f64 = samples
                        .iter()
                        .map(|&s| {
                            let v = f64::from(s) / 32768.0;
                            v * v
                        })
                        .sum();
                    let rms = if samples.is_empty() {
                        0.0
                    } else {
                        (sum_sq / samples.len() as f64).sqrt()
                    };
                    let level_milli = ((rms * 4.0).clamp(0.0, 1.0) * 1000.0).round() as u32;
                    let level = f64::from(level_milli) / 1000.0;
                    m.level = if lane == "dji_tx2" {
                        m.level.max(level)
                    } else {
                        level
                    };
                }
            }
            Ok(AppendOutcome::CapacityReached) => {
                m.level = 0.0;
                l.interruption =
                    Some("录音达到 WAV 长度上限，已保留此前收到的音频。请新建录音继续。".into());
                m.phase = Phase::CapacityReached;
                for other in m.lanes.values_mut() {
                    other
                        .interruption
                        .get_or_insert_with(|| "另一路达到 WAV 长度上限，会话已中断".into());
                }
                return Ok((0, false));
            }
            Err(error) => {
                m.level = 0.0;
                l.interruption
                    .get_or_insert_with(|| error.chars().take(500).collect());
                l.save_error = Some(error.clone());
                m.refresh_error();
                m.phase = Phase::Stopping;
                return Err(error);
            }
        }
        let duration_ms = l.asset.as_ref().map_or(0, CaptureAsset::duration_ms);
        if let Some(mut vad) = vad {
            let decision = vad.feed_pcm16(&[], duration_ms);
            self.captures.all_day_vad = Some(vad);
            return Ok((count, decision != SegmentDecision::Continue));
        }
        Ok((count, false))
    }

    pub(crate) fn microphone_failed(
        &mut self,
        record: &str,
        session: &str,
        lane: &str,
        message: String,
        epoch: Option<u64>,
    ) {
        let Some(m) = self.active.microphone_mut() else {
            return;
        };
        if !m.matches(record, session, lane) || (m.clock_ns.is_some() && epoch != Some(m.epoch)) {
            return;
        }
        let Some(l) = m.lanes.get_mut(lane) else {
            return;
        };
        if l.producer_stopped {
            return;
        }
        m.level = 0.0;
        l.interruption.get_or_insert_with(|| {
            let text: String = message.trim().chars().take(500).collect();
            if text.is_empty() {
                "音源中断".into()
            } else {
                text
            }
        });
        if !matches!(
            m.phase,
            Phase::Cancelling | Phase::Saving | Phase::CapacityReached
        ) && m.all_lanes_failed_or_stopped()
        {
            m.phase = Phase::Stopping;
        }
    }

    fn mark_mic_lane_stopped(
        &mut self,
        record: &str,
        session: &str,
        lane: &str,
        sequence: u64,
        epoch: Option<u64>,
    ) -> Result<bool, String> {
        let Some(m) = self.active.microphone_mut() else {
            return Ok(false);
        };
        if !m.matches(record, session, lane) || (m.clock_ns.is_some() && epoch != Some(m.epoch)) {
            return Ok(false);
        }
        let Some(l) = m.lanes.get_mut(lane) else {
            return Ok(false);
        };
        if sequence != l.next_sequence {
            return Err("仍有音频等待保存".into());
        }
        m.level = 0.0;
        if !matches!(
            m.phase,
            Phase::Stopping | Phase::CapacityReached | Phase::Cancelling | Phase::Saving
        ) {
            l.interruption.get_or_insert_with(|| "音源意外停止".into());
        }
        l.producer_stopped = true;
        if matches!(m.phase, Phase::Stopping | Phase::CapacityReached)
            || (m.phase != Phase::Cancelling && m.all_lanes_failed_or_stopped())
        {
            m.phase = Phase::Stopping;
        } else if m.phase == Phase::Starting && m.lanes_ready() {
            m.phase = Phase::Recording;
        } else if m.phase == Phase::Pausing && m.lanes_paused() {
            m.phase = Phase::Paused;
            return Ok(false);
        }
        if !m.lanes.values().all(|l| l.producer_stopped) {
            return Ok(false);
        }
        if m.phase != Phase::Cancelling {
            m.phase = Phase::Saving;
        }
        Ok(true)
    }

    fn prepare_mic_save(
        &mut self,
        root: &Path,
        store: &ProductStore,
    ) -> Result<MicSavePrep, String> {
        let Some((mut m, slot)) = self.active.take_microphone() else {
            return Ok(MicSavePrep::Done);
        };
        if !m.lanes.values().all(|l| l.producer_stopped) {
            let mut recreated = false;
            let result: Result<(), String> = (|| {
                for l in m
                    .lanes
                    .values_mut()
                    .filter(|l| !l.producer_stopped && l.asset.is_none())
                {
                    if let Some(rate) = l.sample_rate {
                        l.asset = Some(CaptureAsset::create(root, &l.asset_id, rate)?);
                        l.save_error = None;
                        recreated = true;
                    }
                }
                Ok(())
            })();
            m.refresh_error();
            if let Err(error) = &result {
                m.save_error = Some(error.clone());
            }
            self.active.restore_microphone(m, slot);
            result?;
            return if recreated {
                Ok(MicSavePrep::Done)
            } else {
                Err("正在等待音源停止并排空音频".into())
            };
        }
        let is_empty = m
            .lanes
            .values()
            .all(|l| l.asset.as_ref().is_none_or(|a| a.is_empty()));
        if m.phase == Phase::Cancelling && is_empty {
            if store.requires_reopen() {
                let error = "无法确认录音保存结果，请重新打开工作区".to_owned();
                m.save_error = Some(error.clone());
                self.active.restore_microphone(m, slot);
                return Err(error);
            }
            let id = m.current_record_id.clone();
            let committed = store.record(&id).is_some_and(|record| {
                record.capture_lanes.iter().any(|lane| lane.asset_id.is_some())
            });
            self.active.restore_microphone(m, slot);
            if !committed {
                return Ok(MicSavePrep::CancelUncommitted(id));
            }
            return Ok(MicSavePrep::Continue);
        }
        self.active.restore_microphone(m, slot);
        Ok(MicSavePrep::Continue)
    }

    fn complete_mic_save(
        &mut self,
        root: &Path,
        store: &mut ProductStore,
        processing: &mut ProcessingHub,
        device: &mut DeviceHub,
        selection: &mut WorkspaceSelection,
        platform: &HostPlatformProfile,
    ) -> (bool, Result<MicSaveOutcome, String>) {
        let Some((mut m, slot)) = self.active.take_microphone() else {
            return (
                false,
                Ok(MicSaveOutcome {
                    finish_speech_id: None,
                    dji_stereo_split: false,
                    open_record_id: None,
                    notice: None,
                }),
            );
        };
        let mic_mode = match slot {
            TakenMicSlot::SingleShot(mode) => mode,
            TakenMicSlot::AllDay => None,
        };
        let mut audio_storage_changed = false;
        let result: Result<MicSaveOutcome, String> = (|| {
            if m.phase == Phase::Cancelling
                || m.lanes
                    .values()
                    .all(|l| l.asset.as_ref().is_none_or(|a| a.is_empty()))
            {
                let cancelling = m.phase == Phase::Cancelling;
                let mut committed = false;
                let mut finish_speech_id = None;
                if cancelling {
                    if store.requires_reopen() {
                        return Err("无法确认录音保存结果，请重新打开工作区".into());
                    }
                    let id = &m.current_record_id;
                    // Rollover may have committed the old segment before opening the next spool.
                    committed = store.record(id).is_some_and(|record| {
                        record.capture_lanes.iter().any(|lane| lane.asset_id.is_some())
                    });
                    if committed {
                        finish_speech_id = Some(id.clone());
                    } else if store.record(id).is_some() {
                        super::transact_capture_store(store, processing, |w| {
                            w.trash_record(id, 1)?;
                            w.purge_record(id).map(|_| ())
                        })?;
                    }
                }
                for asset in m.lanes.values_mut().filter_map(|lane| lane.asset.as_mut()) {
                    if committed {
                        asset.release_staging();
                    } else if cancelling {
                        audio_storage_changed = true;
                        asset.discard_uncommitted()?;
                    } else {
                        asset.discard()?;
                    }
                }
                let reasons: Vec<_> = m
                    .lanes
                    .iter()
                    .filter_map(|(name, l)| {
                        l.interruption
                            .as_ref()
                            .map(|reason| format!("{name}: {reason}"))
                    })
                    .collect();
                let notice = if m.phase == Phase::Cancelling || reasons.is_empty() {
                    "未保存空录音或已取消的录音".into()
                } else {
                    format!("未保存录音：{}", reasons.join("；"))
                };
                return Ok(MicSaveOutcome {
                    finish_speech_id,
                    dji_stereo_split: false,
                    open_record_id: None,
                    notice: Some(notice),
                });
            }

            let mut outcomes = Vec::new();
            for (name, l) in &mut m.lanes {
                let nonempty = l.asset.as_ref().is_some_and(|a| !a.is_empty());
                if let Some(asset) = &mut l.asset {
                    if nonempty {
                        asset.publish()?;
                        audio_storage_changed = true;
                    } else {
                        asset.discard()?;
                    }
                }
                outcomes.push(CaptureLaneRecord {
                    lane: name.clone(),
                    timeline: l.timeline.clone(),
                    asset_id: nonempty.then(|| l.asset_id.clone()),
                    sample_rate: l.sample_rate,
                    duration_ms: l.asset.as_ref().map_or(0, |a| a.duration_ms()),
                    interruption: l
                        .interruption
                        .clone()
                        .or_else(|| (!nonempty).then(|| "该路没有收到音频".into())),
                });
            }
            let duration = outcomes
                .iter()
                .map(|l| {
                    l.timeline
                        .last()
                        .and_then(|s| s.end_ns(l.sample_rate?))
                        .map_or(l.duration_ms, |n| n / 1_000_000)
                })
                .max()
                .unwrap_or(0);
            let partial = outcomes.iter().any(|l| l.interruption.is_some());
            let group = self.all_day_group(store, CaptureOrigin::Microphone);
            let record_title = if m.dji_stereo_split {
                "DJI 双人分轨录音".to_owned()
            } else if m.lanes.len() > 1 {
                platform.dual_recording_label()
            } else if let Some(slot) = m.dji_tx_slot {
                format!("DJI TX{} 闪记", slot + 1)
            } else {
                platform.mic_recording_label()
            };
            if m.uses_dji_input() {
                let _ = device.remember_dji_live_record(root, &m.current_record_id);
            }
            super::transact_capture_store(store, processing, |w| {
                w.insert_record(
                    m.current_record_id.clone(),
                    record_title,
                    RecordOrigin::Microphone,
                    0,
                    m.segment_started_at.unwrap_or(m.created_at),
                    duration,
                )?;
                w.finish_capture(&m.current_record_id, duration, &[])?;
                if let Some(group) = group {
                    if w.record(&m.current_record_id)
                        .is_some_and(|r| r.all_day.is_none())
                    {
                        w.group_all_day(&m.current_record_id, group)?;
                    }
                } else if let Some(cm) = mic_mode {
                    w.set_record_mode(&m.current_record_id, cm.to_record_mode())?;
                }
                w.set_capture_lanes(&m.current_record_id, outcomes)
            })?;
            if mic_mode == Some(SingleShotMode::QuickNote) {
                selection.selected_quick_note_record = Some(m.current_record_id.clone());
            } else if mic_mode == Some(SingleShotMode::Meeting) {
                selection.selected_live_minutes_record = Some(m.current_record_id.clone());
            }
            for l in m.lanes.values() {
                if let Some(asset) = &l.asset {
                    asset.release_staging();
                }
            }
            let open_record_id = (matches!(slot, TakenMicSlot::SingleShot(None))
                && selection.location.page != Page::LiveMinutes)
                .then(|| m.current_record_id.clone());
            let notice = if partial {
                "采集中断，已保存收到的分路音频".into()
            } else {
                "录音已保存到本机".into()
            };
            Ok(MicSaveOutcome {
                finish_speech_id: Some(m.current_record_id.clone()),
                dji_stereo_split: m.dji_stereo_split,
                open_record_id,
                notice: Some(notice),
            })
        })();

        if result.is_err() || !m.lanes.values().all(|l| l.producer_stopped) {
            if let Err(error) = &result {
                m.save_error = Some(error.clone());
            }
            self.active.restore_microphone(m, slot);
        }
        (audio_storage_changed, result)
    }

    fn rotate_mic_segment(
        &mut self,
        root: &Path,
        store: &mut ProductStore,
        processing: &mut ProcessingHub,
    ) -> (bool, bool, Result<String, String>) {
        let Some((mut m, slot)) = self.active.take_microphone() else {
            return (false, false, Ok(String::new()));
        };
        let mut published_audio = false;
        let dji_stereo_split = m.dji_stereo_split;
        let result: Result<String, String> = (|| {
            let lane = m.lanes.get_mut("microphone").ok_or("缺少麦克风音源")?;
            let asset = lane.asset.as_mut().ok_or("音频尚未就绪")?;
            asset.publish()?;
            published_audio = true;
            let timeline_end = lane
                .timeline
                .last()
                .and_then(|span| span.end_ns(lane.sample_rate?))
                .unwrap_or(asset.duration_ms() * 1_000_000);
            let duration = timeline_end / 1_000_000;
            let outcome = CaptureLaneRecord {
                lane: "microphone".into(),
                timeline: lane.timeline.clone(),
                asset_id: Some(lane.asset_id.clone()),
                sample_rate: lane.sample_rate,
                duration_ms: asset.duration_ms(),
                interruption: None,
            };
            super::transact_capture_store(store, processing, |w| {
                w.finish_capture(&m.current_record_id, duration, &[])?;
                w.set_capture_lanes(&m.current_record_id, vec![outcome])
            })?;
            let group = self
                .all_day_group(store, CaptureOrigin::Microphone)
                .ok_or("全天听记已停止")?;
            let next = format!("{}-{}", group.run_id, group.ordinal);
            let next_asset =
                CaptureAsset::create(root, &next, lane.sample_rate.ok_or("音频尚未就绪")?)?;
            asset.release_staging();
            let old_id = m.current_record_id.clone();
            m.segment_offset_ns = m.segment_offset_ns.saturating_add(timeline_end);
            if let Some(vad) = &mut self.captures.all_day_vad {
                vad.reset_segment();
            }
            lane.asset = Some(next_asset);
            lane.asset_id = next.clone();
            lane.timeline.clear();
            m.current_record_id = next;
            m.segment_started_at = None;
            Ok(old_id)
        })();
        if let Some(lane) = m.lanes.get_mut("microphone") {
            // A save error keeps the callback queued while the producer fences and drains.
            lane.save_error = result.as_ref().err().cloned();
        }
        if result.is_err() && matches!(m.phase, Phase::Recording | Phase::Pausing) {
            m.phase = Phase::Stopping;
        }
        m.refresh_error();
        self.active.restore_microphone(m, slot);
        (published_audio, dji_stereo_split, result)
    }

    pub(crate) fn microphone_status(
        &self,
        dji_display_name: &str,
        platform: &HostPlatformProfile,
    ) -> Option<MicrophoneStatus<'_>> {
        let m = self.active.microphone()?;
        let duration_ms = m.duration_ms();
        let (input_label, input_badge) = if m.uses_dji_input() {
            (dji_display_name.to_owned(), "DJI 专属".to_string())
        } else {
            let selection = self.system_default_selection_for_label(m.input_id(), platform);
            selection
        };
        Some(MicrophoneStatus {
            phase: match m.phase {
                Phase::Starting => "starting",
                Phase::Recording => "recording",
                Phase::Pausing => "pausing",
                Phase::Paused => "paused",
                Phase::Stopping | Phase::CapacityReached => "stopping",
                Phase::Cancelling => "cancelling",
                Phase::Saving => "saving",
            },
            duration_ms,
            input_label,
            input_badge,
            interruption: m.lanes.values().find_map(|l| l.interruption.as_deref()),
        })
    }

    fn system_default_selection_for_label(
        &self,
        input_id: &str,
        platform: &HostPlatformProfile,
    ) -> (String, String) {
        self.studio_input_badge_and_name(input_id, platform)
    }

    fn active_mic_mark_target(&self) -> Result<Option<(String, u64)>, String> {
        let Some(m) = self.active.microphone() else {
            return Ok(None);
        };
        if m.phase != Phase::Recording {
            return Err("当前没有进行中的录音".into());
        }
        let duration_ms = m.duration_ms();
        Ok(Some((
            m.current_record_id.clone(),
            duration_ms.saturating_sub(m.segment_offset_ns / 1_000_000),
        )))
    }

    pub(crate) fn microphone_json(&self, status: Option<&MicrophoneStatus<'_>>) -> Value {
        let Some((m, status)) = self.active.microphone().zip(status) else {
            return Value::Null;
        };
        let lanes: BTreeMap<_, _> = m
            .lanes
            .iter()
            .map(|(name, l)| {
                (
                    name,
                    json!({
                        "nextSequence": l.next_sequence,
                        "sampleRate": l.sample_rate,
                        "durationMs": l.asset.as_ref().map_or(0, |a| a.duration_ms()),
                        "stopped": l.producer_stopped,
                        "error": l.save_error,
                        "interruption": l.interruption,
                        "started": l.sample_rate.is_some(),
                    }),
                )
            })
            .collect();
        let primary_lane = if m.dji_stereo_split {
            "dji_tx1"
        } else {
            "microphone"
        };
        let next_sequence = m.lanes.get(primary_lane).map_or(0, |mic| mic.next_sequence);
        json!({
            "recordId": m.record_id,
            "sessionId": m.session_id,
            "epoch": m.epoch,
            "clockNs": m.clock_ns,
            "lane": primary_lane,
            "inputId": m.input_id,
            "inputLabel": status.input_label,
            "inputBadge": status.input_badge,
            "phase": status.phase,
            "nextSequence": next_sequence,
            "durationMs": status.duration_ms,
            "level": m.level,
            "error": m.save_error,
            "interruption": status.interruption,
            "includeSystem": m.lanes.contains_key("system"),
            "stereoSplit": m.dji_stereo_split,
            "lanes": lanes,
        })
    }
}

impl KoeRuntime {
    pub(crate) fn start_microphone(
        &mut self,
        input_id: String,
        include_system: bool,
        clock_ns: Option<u64>,
        now: u64,
    ) -> Result<(), String> {
        let dev = self.device.view();
        self.capture.start_microphone_session(
            input_id,
            include_system,
            clock_ns,
            &dev,
            &self.platform,
            (self.store.requires_reopen(), now, self.env.next_nonce()),
        )
    }

    pub(crate) fn stop_microphone(&mut self, cancel: bool) -> Result<(), String> {
        if let Some(current_id) = self.capture.begin_stop_microphone(cancel)? {
            self.device.clear_dji_quicknote_if_matches(&current_id);
        }
        Ok(())
    }

    pub(crate) fn microphone_chunk(
        &mut self,
        identity: (&str, &str, &str),
        sequence: u64,
        samples: &[i16],
        timing: Option<CaptureTiming>,
    ) -> Result<(), String> {
        let Some(mut driver) =
            self.capture
                .begin_mic_chunk(identity, sequence, samples.len(), timing)?
        else {
            return Ok(());
        };
        let (_, _, lane) = identity;
        loop {
            match self.capture.step_mic_chunk(
                &mut driver,
                lane,
                samples,
                timing,
                &self.store,
                self.last_now_sec,
            )? {
                MicChunkStep::Done => return Ok(()),
                MicChunkStep::Deliver(delivery) => {
                    let pending = &samples[delivery.start..delivery.end];
                    if let Err(error) = self.deliver_microphone_pcm(lane, delivery, pending) {
                        return self.capture.fail_mic_chunk_delivery(lane, error);
                    }
                }
                MicChunkStep::Rotate => {
                    self.rotate_microphone_segment()?;
                }
            }
        }
    }

    fn deliver_microphone_pcm(
        &mut self,
        lane: &str,
        delivery: MicDelivery,
        samples: &[i16],
    ) -> Result<(), String> {
        let id = delivery.record_id;
        if self.store.record(&id).is_none() {
            let group = self
                .capture
                .all_day_group(&self.store, CaptureOrigin::Microphone);
            let mic_mode = delivery.mic_mode;
            let record_title = if delivery.dji_stereo_split {
                "DJI 双人分轨录音".to_owned()
            } else if delivery.dual {
                self.platform.dual_recording_label()
            } else if let Some(slot) = delivery.dji_tx_slot {
                format!("DJI TX{} 闪记", slot + 1)
            } else {
                self.platform.mic_recording_label()
            };
            if delivery.uses_dji_input {
                let _ = self.device.remember_dji_live_record(&self.root, &id);
            }
            self.commit(|w| {
                w.insert_record(
                    id.clone(),
                    record_title,
                    RecordOrigin::Microphone,
                    0,
                    delivery.created,
                    0,
                )?;
                if let Some(group) = group {
                    if w.record(&id).is_some_and(|r| r.all_day.is_none()) {
                        w.group_all_day(&id, group)?;
                    }
                } else if let Some(cm) = mic_mode {
                    w.set_record_mode(&id, cm)?;
                }
                Ok(())
            })?;
        }
        if delivery.dji_stereo_split || lane != "microphone" {
            return Ok(());
        }
        let pcm: Vec<u8> = if delivery.rate == koe_engine::wav::ASR_SAMPLE_RATE {
            samples.iter().flat_map(|s| s.to_le_bytes()).collect()
        } else {
            koe_engine::wav::resample_mono_to_16khz(samples, delivery.rate)
                .into_iter()
                .flat_map(i16::to_le_bytes)
                .collect()
        };
        self.feed_speech(&id, &pcm, Some(CaptureOrigin::Microphone))?;
        Ok(())
    }

    pub(crate) fn microphone_stopped(
        &mut self,
        record: &str,
        session: &str,
        lane: &str,
        sequence: u64,
        epoch: Option<u64>,
    ) -> Result<(), String> {
        if self
            .capture
            .mark_mic_lane_stopped(record, session, lane, sequence, epoch)?
        {
            self.save_microphone()?;
        }
        Ok(())
    }

    pub(crate) fn save_microphone(&mut self) -> Result<(), String> {
        match self.capture.prepare_mic_save(&self.root, &self.store)? {
            MicSavePrep::Done => return Ok(()),
            MicSavePrep::CancelUncommitted(id) => {
                self.cancel_capture_speech(&id);
                self.detach_records_from_session(&BTreeSet::from([id]));
            }
            MicSavePrep::Continue => {}
        }
        let (storage_changed, result) = self.capture.complete_mic_save(
            &self.root,
            &mut self.store,
            &mut self.processing,
            &mut self.device,
            &mut self.selection,
            &self.platform,
        );
        if storage_changed {
            self.refresh_audio_storage_summary();
        }
        let outcome = result?;
        if let Some(id) = outcome.finish_speech_id {
            self.finish_speech(&id);
            self.capture_saved(&id);
            self.poll_captures();
            if outcome.dji_stereo_split {
                let engine = self.record_speech_engine(&id);
                let cloud_allowed =
                    engine != SpeechEngine::Cloud || self.ensure_meeting_audio_upload().is_ok();
                if self.speech_ready(&engine) && cloud_allowed {
                    self.processing.enqueue_auto_transcribe([id]);
                }
            }
        }
        if let Some(notice) = outcome.notice {
            self.notice = Some(notice);
        }
        if let Some(record_id) = outcome.open_record_id {
            self.open_record(&record_id, None)?;
        }
        Ok(())
    }

    fn rotate_microphone_segment(&mut self) -> Result<(), String> {
        let (published_audio, dji_stereo_split, result) =
            self.capture
                .rotate_mic_segment(&self.root, &mut self.store, &mut self.processing);
        if published_audio {
            self.refresh_audio_storage_summary();
        }
        let old_id = result?;
        if !old_id.is_empty() {
            self.finish_speech(&old_id);
            self.capture_saved(&old_id);
            self.poll_captures();
            if dji_stereo_split {
                let engine = self.record_speech_engine(&old_id);
                let cloud_allowed =
                    engine != SpeechEngine::Cloud || self.ensure_meeting_audio_upload().is_ok();
                if self.speech_ready(&engine) && cloud_allowed {
                    self.processing.enqueue_auto_transcribe([old_id]);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn mark_active_capture(&mut self) -> Result<(), String> {
        let dev = self.device.view();
        let (id, position) = if let Some(target) = self.capture.active_mic_mark_target()? {
            target
        } else {
            if !self.is_bean_meeting_recording()
                || dev.ble_awaiting_stop
                || dev.ble_quiet_draining
                || dev.ble_realtime_paused
            {
                return Err("当前没有进行中的录音".into());
            }
            let (id, position) = self.live_bean_capture_progress();
            (id.ok_or("当前录音尚未就绪")?.to_owned(), position)
        };
        self.commit(|w| w.finish_capture(&id, position, &[position]))?;
        self.notice = Some("已标记重点".into());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microphone_json_does_not_panic_when_microphone_lane_is_missing() {
        let dir = std::env::temp_dir().join(format!(
            "koe-mic-missing-lane-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut runtime = KoeRuntime::open(&dir).unwrap();
        let now = 1_800_000_000;
        let _ = runtime.dispatch_json(r#"{"type":"start_microphone","inputId":""}"#, now);
        runtime
            .capture
            .active
            .microphone_mut()
            .expect("active microphone session")
            .lanes
            .remove("microphone");
        let status = runtime
            .capture
            .microphone_status(&runtime.device.view().dji_display_name, &runtime.platform);
        let projected = runtime.capture.microphone_json(status.as_ref());
        assert_eq!(projected["nextSequence"], 0);
        drop(runtime);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
