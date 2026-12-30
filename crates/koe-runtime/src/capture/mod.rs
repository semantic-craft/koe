mod all_day;
mod flow;
mod live_minutes;
mod microphone;
mod playback;
mod studio;

pub(crate) use flow::{ActiveCapture, CaptureFlowDeps};
pub(crate) use microphone::{
    MicChunkStep, MicDelivery, MicSavePrep, MicrophoneSnapshotDto, MicrophoneStatus,
};
pub(crate) use playback::{ListeningState, PlaybackSnapshotDto, ResumeListening};
pub(crate) use studio::{CaptureSelection, CaptureStudioDto};

use self::microphone::MicrophoneSession;
use crate::command::{CaptureMode, CaptureOrigin};
use crate::device::{BeanCaptureStepInfo, DeviceHub};
use crate::host::selection::WorkspaceSelection;
use crate::observability::flight_recorder::FlightRecorder;
use crate::speech::SpeechState;
use koe_client_services::product_store::{ProductStore, StoreError};
use koe_client_services::recording_assets;
use koe_engine::frame::DecodedPacket;
use koe_engine::product::{ProductError, ProductWorkspace, RecordMode, RecordOrigin};
use koe_engine::session::CaptureEvent;
use koe_engine::slice_marks::SliceMark;
use koe_engine::wav::ASR_SAMPLE_RATE;
use koe_engine::{AllDayVadSegmenter, SegmentDecision};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SingleShotMode {
    QuickNote,
    Meeting,
}

impl SingleShotMode {
    const fn to_capture_mode(self) -> CaptureMode {
        match self {
            Self::QuickNote => CaptureMode::QuickNote,
            Self::Meeting => CaptureMode::Meeting,
        }
    }

    const fn to_record_mode(self) -> RecordMode {
        self.to_capture_mode().to_record_mode()
    }
}

struct AllDayRun {
    id: String,
    stopping: bool,
}

enum AllDayActiveSource {
    Bean,
    Microphone(Box<MicrophoneSession>),
    DrainingMicrophone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TakenMicSlot {
    SingleShot(Option<SingleShotMode>),
    AllDay,
}

#[derive(Default)]
enum ActiveCaptureSession {
    #[default]
    Idle,
    SingleShotMic {
        session: Box<MicrophoneSession>,
        mode: Option<SingleShotMode>,
    },
    AllDay {
        run: AllDayRun,
        source: AllDayActiveSource,
    },
    BeanSingleShot {
        mode: SingleShotMode,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CaptureStateFingerprint(u8, bool, u8);

impl ActiveCaptureSession {
    const fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    fn has_microphone(&self) -> bool {
        self.microphone().is_some()
    }

    fn active_mic_source(&self) -> Option<(&str, bool)> {
        self.microphone()
            .map(|m| (m.input_id(), m.uses_dji_input()))
    }

    fn microphone(&self) -> Option<&MicrophoneSession> {
        match self {
            Self::SingleShotMic { session, .. }
            | Self::AllDay {
                source: AllDayActiveSource::Microphone(session),
                ..
            } => Some(session),
            Self::Idle
            | Self::BeanSingleShot { .. }
            | Self::AllDay {
                source: AllDayActiveSource::Bean | AllDayActiveSource::DrainingMicrophone,
                ..
            } => None,
        }
    }

    fn microphone_mut(&mut self) -> Option<&mut MicrophoneSession> {
        match self {
            Self::SingleShotMic { session, .. }
            | Self::AllDay {
                source: AllDayActiveSource::Microphone(session),
                ..
            } => Some(session),
            Self::Idle
            | Self::BeanSingleShot { .. }
            | Self::AllDay {
                source: AllDayActiveSource::Bean | AllDayActiveSource::DrainingMicrophone,
                ..
            } => None,
        }
    }

    fn take_microphone(&mut self) -> Option<(MicrophoneSession, TakenMicSlot)> {
        match std::mem::replace(self, Self::Idle) {
            Self::SingleShotMic { session, mode } => {
                Some((*session, TakenMicSlot::SingleShot(mode)))
            }
            Self::AllDay {
                run,
                source: AllDayActiveSource::Microphone(session),
            } => {
                *self = Self::AllDay {
                    run,
                    source: AllDayActiveSource::DrainingMicrophone,
                };
                Some((*session, TakenMicSlot::AllDay))
            }
            other => {
                *self = other;
                None
            }
        }
    }

    fn restore_microphone(&mut self, session: MicrophoneSession, slot: TakenMicSlot) {
        match slot {
            TakenMicSlot::SingleShot(mode) => {
                *self = Self::SingleShotMic {
                    session: Box::new(session),
                    mode,
                };
            }
            TakenMicSlot::AllDay => {
                if let Self::AllDay { source, .. } = self {
                    *source = AllDayActiveSource::Microphone(Box::new(session));
                }
            }
        }
    }

    fn all_day_run(&self) -> Option<&AllDayRun> {
        match self {
            Self::AllDay { run, .. } => Some(run),
            _ => None,
        }
    }

    fn all_day_run_for(&self, origin: CaptureOrigin) -> Option<&AllDayRun> {
        match (self, origin) {
            (
                Self::AllDay {
                    run,
                    source: AllDayActiveSource::Bean,
                },
                CaptureOrigin::Bean,
            )
            | (
                Self::AllDay {
                    run,
                    source:
                        AllDayActiveSource::Microphone(_) | AllDayActiveSource::DrainingMicrophone,
                },
                CaptureOrigin::Microphone,
            ) => Some(run),
            _ => None,
        }
    }

    const fn all_day_is_bean(&self) -> bool {
        matches!(
            self,
            Self::AllDay {
                source: AllDayActiveSource::Bean,
                ..
            }
        )
    }

    const fn all_day_is_microphone(&self) -> bool {
        matches!(
            self,
            Self::AllDay {
                source: AllDayActiveSource::Microphone(_) | AllDayActiveSource::DrainingMicrophone,
                ..
            }
        )
    }

    const fn is_active_all_day_microphone(&self) -> bool {
        matches!(
            self,
            Self::AllDay {
                run,
                source: AllDayActiveSource::Microphone(_),
            } if !run.stopping
        )
    }

    const fn single_shot_mic_mode(&self) -> Option<SingleShotMode> {
        match self {
            Self::SingleShotMic { mode, .. } => *mode,
            _ => None,
        }
    }

    const fn bean_single_shot_mode(&self) -> Option<SingleShotMode> {
        match self {
            Self::BeanSingleShot { mode } => Some(*mode),
            _ => None,
        }
    }

    const fn active_capture_mode_tag(&self, bean_recording: bool) -> Option<CaptureMode> {
        match self {
            Self::AllDay { .. } => Some(CaptureMode::AllDay),
            Self::SingleShotMic { mode, .. } => Some(match mode {
                Some(m) => m.to_capture_mode(),
                None => CaptureMode::QuickNote,
            }),
            Self::BeanSingleShot { mode } => Some(mode.to_capture_mode()),
            Self::Idle if bean_recording => Some(CaptureMode::QuickNote),
            Self::Idle => None,
        }
    }

    const fn tag(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::SingleShotMic { .. } => "single_shot_mic",
            Self::AllDay {
                source: AllDayActiveSource::Bean,
                ..
            } => "all_day_bean",
            Self::AllDay {
                source: AllDayActiveSource::Microphone(_),
                ..
            } => "all_day_mic",
            Self::AllDay {
                source: AllDayActiveSource::DrainingMicrophone,
                ..
            } => "all_day_draining_mic",
            Self::BeanSingleShot { .. } => "bean_single_shot",
        }
    }

    const fn state_fingerprint(&self) -> CaptureStateFingerprint {
        const fn mode_code(m: Option<SingleShotMode>) -> u8 {
            match m {
                None => 0,
                Some(SingleShotMode::QuickNote) => 1,
                Some(SingleShotMode::Meeting) => 2,
            }
        }
        match self {
            Self::Idle => CaptureStateFingerprint(0, false, 0),
            Self::SingleShotMic { mode, .. } => CaptureStateFingerprint(1, false, mode_code(*mode)),
            Self::AllDay { run, source } => CaptureStateFingerprint(
                match source {
                    AllDayActiveSource::Bean => 2,
                    AllDayActiveSource::Microphone(_) => 3,
                    AllDayActiveSource::DrainingMicrophone => 4,
                },
                run.stopping,
                0,
            ),
            Self::BeanSingleShot { mode } => {
                CaptureStateFingerprint(5, false, mode_code(Some(*mode)))
            }
        }
    }
}

#[derive(Default)]
struct Captures {
    active: BTreeMap<u32, String>,
    targets: VecDeque<(u32, String)>,
    // Unsaved Bean records whose speech or possible catalog recovery is still draining.
    unsaved_cleanup: BTreeMap<String, u32>,
    all_day_vad: Option<AllDayVadSegmenter>,
    bean_frames: VecDeque<DecodedPacket>,
    bean_backpressured: bool,
    // The prefix of capture events whose wire boundaries were sealed without storage.
    bean_sealed_events: usize,
}

impl Captures {
    pub(super) fn clear_unsaved_bean_cleanup(&mut self, id: &str) {
        self.unsaved_cleanup.remove(id);
    }
}

pub(crate) struct CaptureView<'a> {
    pub is_idle: bool,
    pub has_microphone: bool,
    pub active_tag: &'static str,
    pub active_mode_non_bean: Option<CaptureMode>,
    pub all_day_active: bool,
    pub all_day_is_bean: bool,
    pub all_day_is_mic: bool,
    pub single_shot_mic_mode: Option<CaptureMode>,
    pub bean_single_shot_mode: Option<CaptureMode>,
    pub active_mic_record_id: Option<&'a str>,
    pub dji_quicknote_record_id: Option<&'a str>,
    pub mic_is_paused: bool,
    pub mic_can_pause: bool,
    pub mic_recording_for_dji: bool,
    pub mic_lane_count: usize,
    pub mic_save_error: Option<&'a str>,
    pub mic_live_phase: Option<&'static str>,
    pub dji_audio_input_id: Option<&'a str>,
    pub active_captures_empty: bool,
    pub state_fingerprint: CaptureStateFingerprint,
    pub first_active_bean_record_id: Option<&'a str>,
}

impl crate::KoeRuntime {
    pub(crate) fn live_bean_capture_progress(&self) -> (Option<&str>, u64) {
        let dev = self.device.view();
        let (live_record_id, pcm_ms) = self.capture.live_bean_progress(&self.device, &self.speech);
        let live_duration_ms = if dev.ble_recording_active
            || matches!(
                dev.ble_transfer_phase,
                koe_engine::session::TransferPhaseTag::StreamingRealtime
            ) {
            let opus_ms = u64::from(dev.ble_received_slices) * 20;
            let record_ms = live_record_id
                .and_then(|id| self.store.record_header(id))
                .map_or(0, koe_client_services::product_store::RecordHeader::duration_ms);
            opus_ms.max(pcm_ms).max(record_ms)
        } else {
            0
        };
        (live_record_id, live_duration_ms)
    }
}

#[derive(Default)]
pub(crate) struct CaptureHub {
    active: ActiveCaptureSession,
    studio: studio::CaptureStudioState,
    captures: Captures,
    minutes_schedules: BTreeMap<String, live_minutes::LiveMinutesSchedule>,
    #[cfg(any(test, feature = "test-support"))]
    all_day_vad_config_override: Option<koe_engine::VadSegmenterConfig>,
}

pub(super) fn transact_capture_purge<T>(
    store: &mut ProductStore,
    record_id: &str,
    reopen_required: &mut bool,
    change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
) -> Result<T, String> {
    store.transact_purge(&[record_id], change).map_err(|e| {
        if matches!(e, StoreError::CommitUncertain(_) | StoreError::Unavailable) {
            *reopen_required = true;
        }
        e.to_string()
    })
}

pub(super) fn transact_capture_record<T>(
    store: &mut ProductStore,
    record_id: &str,
    reopen_required: &mut bool,
    change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
) -> Result<T, String> {
    store.transact_record(record_id, change).map_err(|e| {
        if matches!(e, StoreError::CommitUncertain(_) | StoreError::Unavailable) {
            *reopen_required = true;
        }
        e.to_string()
    })
}

pub(crate) enum BeanCaptureAction {
    Done,
    Continue,
    Feed {
        id: String,
        prefix: Vec<u8>,
        tail: Vec<u8>,
        checkpoint_finish: bool,
    },
    Finish {
        id: String,
    },
}

pub(crate) enum UnsavedBeanAction {
    Done,
    PollSpeech,
    DetachedPurged(String),
}

impl CaptureHub {
    pub(crate) fn view(&self) -> CaptureView<'_> {
        let mic = self.active.microphone();
        let single_shot_mic_mode = self
            .active
            .single_shot_mic_mode()
            .map(SingleShotMode::to_capture_mode);
        let bean_single_shot_mode = self
            .active
            .bean_single_shot_mode()
            .map(SingleShotMode::to_capture_mode);
        let dji_quicknote_record_id = (self.active.single_shot_mic_mode()
            == Some(SingleShotMode::QuickNote))
        .then(|| {
            mic.filter(|m| m.uses_dji_input())
                .map(|m| m.current_record_id())
        })
        .flatten();

        CaptureView {
            is_idle: self.active.is_idle(),
            has_microphone: mic.is_some(),
            active_tag: self.active.tag(),
            active_mode_non_bean: self.active.active_capture_mode_tag(false),
            all_day_active: self.active.all_day_run().is_some(),
            all_day_is_bean: self.active.all_day_is_bean(),
            all_day_is_mic: self.active.all_day_is_microphone(),
            single_shot_mic_mode,
            bean_single_shot_mode,
            active_mic_record_id: mic.map(|m| m.current_record_id()),
            dji_quicknote_record_id,
            mic_is_paused: mic.is_some_and(|m| m.is_paused()),
            mic_can_pause: mic.is_some_and(|m| m.can_pause()),
            mic_recording_for_dji: mic
                .is_some_and(|m| m.is_recording_or_starting() && m.uses_dji_input()),
            mic_lane_count: mic.map_or(0, |m| m.lane_count()),
            mic_save_error: mic.and_then(|m| m.save_error()),
            mic_live_phase: mic.map(|m| m.live_minutes_phase()),
            dji_audio_input_id: self.dji_audio_input().map(|i| i.id.as_str()),
            active_captures_empty: self.captures.active.is_empty(),
            state_fingerprint: self.active.state_fingerprint(),
            first_active_bean_record_id: self.captures.active.values().next().map(String::as_str),
        }
    }

    pub(crate) fn is_active_mic_record(&self, id: &str) -> bool {
        self.active.microphone().is_some_and(|m| m.owns_id(id))
    }

    pub(crate) fn active_audio_filenames(&self, speech: &SpeechState) -> BTreeSet<String> {
        let mut files = BTreeSet::new();
        if let Some(m) = self.active.microphone() {
            files.extend(m.audio_filenames());
        }
        for s in speech.session_summaries() {
            files.insert(format!("{}.wav", s.id));
            files.insert(format!("{}.opus", s.id));
        }
        for id in self
            .captures
            .active
            .values()
            .chain(self.captures.targets.iter().map(|(_, rid)| rid))
        {
            files.insert(format!("{id}.wav"));
            files.insert(format!("{id}.opus"));
        }
        files
    }

    pub(crate) fn custody_busy_reason(
        &self,
        id: &str,
        bean_file_id: Option<u32>,
        speech: &SpeechState,
    ) -> Option<&'static str> {
        if self.active.microphone().is_some_and(|m| m.owns_id(id)) {
            return Some("录音仍在进行或等待保存，完成后才能");
        }
        let in_captures = self.captures.active.values().any(|rid| rid == id)
            || speech.record_status(id).has_session
            || self.captures.targets.iter().any(|(_, rid)| rid == id);
        if in_captures {
            return Some("这条录音正在同步或保存中，请等待完成后再");
        }
        let capture_busy = bean_file_id.is_some_and(|fid| {
            self.captures.active.contains_key(&fid)
                || self.captures.targets.iter().any(|(f, _)| *f == fid)
        });
        capture_busy.then_some("这条录音正在同步或保存中，请等待完成后再")
    }

    pub(crate) fn active_capture_record_ids(&self) -> impl Iterator<Item = &str> {
        self.captures.active.values().map(String::as_str)
    }

    pub(crate) fn hash_active_capture_ids(&self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.captures.active.len().hash(h);
        for id in self.captures.active.values() {
            id.len().hash(h);
            h.write(id.as_bytes());
        }
    }

    pub(crate) fn hash_projection_key(
        &self,
        mic: Option<&MicrophoneStatus<'_>>,
        h: &mut impl std::hash::Hasher,
    ) {
        use std::hash::Hash;
        match self.active.microphone().zip(mic) {
            Some((m, status)) => {
                1u8.hash(h);
                let id = m.current_record_id();
                id.len().hash(h);
                h.write(id.as_bytes());
                m.can_pause().hash(h);
                status.phase.len().hash(h);
                h.write(status.phase.as_bytes());
                status.duration_ms.hash(h);
                status.input_label.len().hash(h);
                h.write(status.input_label.as_bytes());
            }
            None => 0u8.hash(h),
        }
        match self.active.microphone() {
            Some(m) => {
                1u8.hash(h);
                m.hash_lane_asset_ids(h);
            }
            None => 0u8.hash(h),
        }
        self.captures.active.len().hash(h);
        for (&fid, id) in &self.captures.active {
            fid.hash(h);
            id.len().hash(h);
            h.write(id.as_bytes());
        }
        self.captures.targets.len().hash(h);
        for (fid, id) in &self.captures.targets {
            fid.hash(h);
            id.len().hash(h);
            h.write(id.as_bytes());
        }
    }

    pub(crate) fn live_bean_progress<'a>(
        &'a self,
        device: &DeviceHub,
        speech: &SpeechState,
    ) -> (Option<&'a str>, u64) {
        let live_record_id = device.live_bean_record_id(&self.captures.active);
        let pcm_ms = live_record_id.map_or(0, |id| speech.record_status(id).captured_pcm_ms);
        (live_record_id, pcm_ms)
    }

    pub(crate) fn clear_unsaved_bean_cleanup(&mut self, id: &str) {
        self.captures.clear_unsaved_bean_cleanup(id);
    }

    pub(crate) fn with_bean_queues_mut<R>(
        &mut self,
        f: impl FnOnce(&BTreeMap<u32, String>, &mut VecDeque<(u32, String)>) -> R,
    ) -> R {
        f(&self.captures.active, &mut self.captures.targets)
    }

    fn can_salvage_bean(&self, device: &DeviceHub, store: &ProductStore, id: &str) -> bool {
        device.view().ble_connected
            && store
                .record_header(id)
                .is_some_and(|r| r.is_live() && !r.is_all_day_grouped())
    }

    pub(crate) fn has_pending_bean_salvage(&self, device: &DeviceHub, store: &ProductStore) -> bool {
        self.captures
            .unsaved_cleanup
            .keys()
            .any(|id| self.can_salvage_bean(device, store, id))
    }

    fn checkpoint_deferred_bean(&mut self, device: &mut DeviceHub, now: u64) {
        let hard_cap_slices = self.effective_bean_hard_cap_slices();
        self.captures.bean_sealed_events = device.checkpoint_deferred_bean(
            hard_cap_slices,
            now,
            self.captures.bean_sealed_events,
        );
    }

    fn stage_bean_checkpoint_state(&mut self, file_id: u32, id: String) {
        if let Some(vad) = &mut self.captures.all_day_vad {
            vad.reset_segment();
        }
        self.captures.active.remove(&file_id);
        self.captures.targets.push_back((file_id, id));
    }

    fn bean_rollover(
        &mut self,
        file_id: u32,
        pcm16: &[u8],
        info: &BeanCaptureStepInfo,
        device: &DeviceHub,
        flight_recorder: &mut FlightRecorder,
    ) -> Result<Option<(u32, usize)>, String> {
        if !self.active.all_day_is_bean() || !info.realtime_file_matches {
            return Ok(None);
        }
        const SAMPLES_PER_SLICE: u64 = ASR_SAMPLE_RATE as u64 * SliceMark::SLICE_DURATION_MS / 1000;
        let slices = info.received_slices;
        let hard_cap_slices = self.effective_bean_hard_cap_slices();
        if let Some(cut) = flight_recorder.replay_bean_cut(
            file_id,
            info.total_slice_offset,
            slices,
            (pcm16.len() / (2 * SAMPLES_PER_SLICE as usize)) as u32,
        ) {
            // The recorded prefix is authoritative for replay's synthetic audio.
            // A stream without a recorded silence cut still uses the wire hard cap.
            let cut =
                cut.or_else(|| (slices >= hard_cap_slices).then_some(hard_cap_slices));
            return Ok(cut.map(|prefix| {
                let tail_bytes = device.bean_realtime_suffix_pcm_bytes(slices - prefix);
                (prefix, pcm16.len().saturating_sub(tail_bytes))
            }));
        }
        let samples: Vec<_> = pcm16
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&bytes| i16::from_le_bytes(bytes))
            .collect();

        let vad = self.all_day_vad(ASR_SAMPLE_RATE)?;
        let (used, decision) = vad.feed_until_rotation(&samples);
        let boundary = vad.segment_samples();
        let hard_cap = slices >= hard_cap_slices;
        if boundary != 0
            && boundary.is_multiple_of(SAMPLES_PER_SLICE)
            && boundary + (samples.len() - used) as u64 + info.queued_samples
                == u64::from(slices) * SAMPLES_PER_SLICE
        {
            let boundary_slices = (boundary / SAMPLES_PER_SLICE) as u32;
            if decision == SegmentDecision::RotateOnSilence
                || (hard_cap && boundary_slices == hard_cap_slices)
            {
                return Ok(Some((boundary_slices, used * 2)));
            }
        }
        // Decoding gaps can invalidate PCM alignment. The raw slice clock still seals the prefix.
        if info.is_last_audio_for_file && hard_cap {
            let overflow_slices = slices - hard_cap_slices;
            let tail_bytes = device
                .bean_realtime_suffix_pcm_bytes(overflow_slices)
                .min(overflow_slices as usize * SAMPLES_PER_SLICE as usize * 2)
                .min(pcm16.len());
            return Ok(Some((hard_cap_slices, pcm16.len() - tail_bytes)));
        }
        self.all_day_vad(ASR_SAMPLE_RATE)?
            .feed_pcm16(&samples[used..], SliceMark::position_ms(slices));
        Ok(None)
    }

    fn ensure_capture(
        &mut self,
        file_id: u32,
        now: u64,
        store: &mut ProductStore,
        reopen_required: &mut bool,
        selection: &mut WorkspaceSelection,
    ) -> Result<String, String> {
        if let Some(id) = self.captures.active.get(&file_id) {
            return Ok(id.clone());
        }
        let id = format!("live-{file_id}-{now}-{}", store.state().revision + 1);
        let group = self.all_day_group(store, CaptureOrigin::Bean);
        let bean_mode = self.active.bean_single_shot_mode();
        transact_capture_record(store, &id, reopen_required, |w| {
            w.insert_record(
                id.clone(),
                format!("录音 {file_id}"),
                RecordOrigin::Bean,
                file_id,
                now,
                0,
            )?;
            if let Some(group) = &group {
                w.group_all_day(&id, group.clone())?;
            } else if let Some(cm) = bean_mode {
                w.set_record_mode(&id, cm.to_record_mode())?;
            }
            Ok(())
        })?;
        if group.is_none() && bean_mode == Some(SingleShotMode::QuickNote) {
            selection.selected_quick_note_record = Some(id.clone());
        } else if group.is_none() && bean_mode == Some(SingleShotMode::Meeting) {
            selection.selected_live_minutes_record = Some(id.clone());
        }
        self.captures.active.insert(file_id, id.clone());
        Ok(id)
    }

    pub(crate) fn step_bean_capture_event(
        &mut self,
        device: &mut DeviceHub,
        store: &mut ProductStore,
        reopen_required: &mut bool,
        selection: &mut WorkspaceSelection,
        flight_recorder: &mut FlightRecorder,
        now: u64,
    ) -> Result<BeanCaptureAction, String> {
        if let Some((event, info)) = device.peek_bean_capture() {
            match event {
                CaptureEvent::Started { file_id } => {
                    self.ensure_capture(file_id, now, store, reopen_required, selection)?;
                    device.pop_bean_capture();
                    self.captures.bean_sealed_events =
                        self.captures.bean_sealed_events.saturating_sub(1);
                    return Ok(BeanCaptureAction::Continue);
                }
                CaptureEvent::Audio { file_id, mut pcm16 } => {
                    let id = self.ensure_capture(file_id, now, store, reopen_required, selection)?;
                    let rollover = if self.captures.bean_sealed_events == 0 {
                        self.bean_rollover(file_id, &pcm16, &info, device, flight_recorder)?
                    } else {
                        None
                    };
                    let tail = rollover
                        .map(|(_, prefix_bytes)| pcm16.split_off(prefix_bytes))
                        .unwrap_or_default();
                    if let Some((slices, _)) = rollover {
                        if let Some(wire_end) =
                            device.checkpoint_bean_rollover(file_id, slices, tail.clone(), now)
                        {
                            self.stage_bean_checkpoint_state(file_id, id.clone());
                            if slices < self.effective_bean_hard_cap_slices() {
                                flight_recorder.record_bean_checkpoint(file_id, wire_end, slices);
                            }
                            return Ok(BeanCaptureAction::Feed {
                                id,
                                prefix: pcm16,
                                tail: Vec::new(),
                                checkpoint_finish: true,
                            });
                        }
                    }
                    device.pop_bean_capture();
                    self.captures.bean_sealed_events =
                        self.captures.bean_sealed_events.saturating_sub(1);
                    return Ok(BeanCaptureAction::Feed {
                        id,
                        prefix: pcm16,
                        tail,
                        checkpoint_finish: false,
                    });
                }
                CaptureEvent::Finished { file_id, saved } => {
                    if saved
                        && self.active.all_day_is_bean()
                        && !self.captures.active.contains_key(&file_id)
                        && info.has_realtime_finalized_for_file
                    {
                        // Zero-only segments may have neither a Started nor an Audio event.
                        self.ensure_capture(file_id, now, store, reopen_required, selection)?;
                    }
                    let id = self.captures.active.remove(&file_id);
                    if id.is_some() && self.active.all_day_is_bean() {
                        if let Some(vad) = &mut self.captures.all_day_vad {
                            vad.reset_segment();
                            vad.on_pause_resume();
                        }
                    }
                    if saved {
                        if let Some(id) = &id {
                            self.captures.targets.push_back((file_id, id.clone()));
                        }
                    } else if let Some(id) = &id {
                        // The quiet-drain timer can queue a catalog query without entering the
                        // catalog load phase. Adopt it for this unresolved recording, not twice on wire.
                        if self.can_salvage_bean(device, store, id) {
                            device.adopt_pending_catalog_for_salvage(file_id);
                        }
                        self.captures.unsaved_cleanup.insert(id.clone(), file_id);
                    }
                    device.pop_bean_capture();
                    self.captures.bean_sealed_events =
                        self.captures.bean_sealed_events.saturating_sub(1);
                    if let Some(id) = id {
                        return Ok(BeanCaptureAction::Finish { id });
                    }
                    return Ok(BeanCaptureAction::Continue);
                }
            }
        }
        // Raw Opus may advance without emitting a decoded audio event.
        if self.active.all_day_is_bean() {
            let hard_cap_slices = self.effective_bean_hard_cap_slices();
            let dev = device.view();
            if dev.ble_received_slices >= hard_cap_slices {
                if let Some(file_id) = dev.ble_realtime_file_id {
                    let id = self.ensure_capture(file_id, now, store, reopen_required, selection)?;
                    device.checkpoint_hard_cap_bean(hard_cap_slices, now)?;
                    self.stage_bean_checkpoint_state(file_id, id.clone());
                    return Ok(BeanCaptureAction::Finish { id });
                }
            }
        }
        Ok(BeanCaptureAction::Done)
    }

    pub(crate) fn unsaved_cleanup_candidates(&self) -> Vec<(String, u32)> {
        self.captures
            .unsaved_cleanup
            .iter()
            .map(|(k, &v)| (k.clone(), v))
            .collect()
    }

    pub(crate) fn step_unsaved_bean_cleanup(
        &mut self,
        root: &Path,
        store: &mut ProductStore,
        reopen_required: &mut bool,
        device: &DeviceHub,
        speech: &mut SpeechState,
        cursor: (&[(String, u32)], &mut usize, u64),
    ) -> Result<UnsavedBeanAction, String> {
        let (candidates, cursor, now) = cursor;
        while *cursor < candidates.len() {
            let (id, file_id) = &candidates[*cursor];
            let can_salvage = self.can_salvage_bean(device, store, id);
            if device.is_bean_record_pending_or_salvageable(*file_id, can_salvage) {
                // Do not use a stale catalog during refresh. Actual disk custody clears the marker.
                *cursor += 1;
                continue;
            }
            if speech.mark_saved(id, true) {
                return Ok(UnsavedBeanAction::PollSpeech);
            }
            *cursor += 1;
            if speech.record_status(id).has_session {
                continue;
            }
            let mut purged = false;
            if !has_recording_asset(root, id).unwrap_or(true)
                && store.record_header(id).is_some_and(|r| {
                    r.is_live() && r.duration_ms() == 0 && r.segment_count() == 0
                })
            {
                let now_ms = now.max(1).saturating_mul(1000);
                let fid = *file_id;
                transact_capture_purge(store, id, reopen_required, |w| {
                    let was_purged = w.is_bean_file_purged(fid);
                    w.trash_record(id, now_ms)?;
                    let _ = w.purge_record(id)?;
                    if !was_purged {
                        w.clear_purged_bean_file_id(fid);
                    }
                    Ok(())
                })?;
                purged = true;
            }
            self.captures.unsaved_cleanup.remove(id);
            if purged {
                return Ok(UnsavedBeanAction::DetachedPurged(id.clone()));
            }
        }
        Ok(UnsavedBeanAction::Done)
    }
}

pub(crate) const BEAN_HARD_CAP_SLICES: u32 =
    (crate::command::ALL_DAY_SEGMENT_MS / SliceMark::SLICE_DURATION_MS) as u32;

impl CaptureHub {
    pub(super) fn effective_all_day_vad_config(&self) -> koe_engine::VadSegmenterConfig {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(cfg) = self.all_day_vad_config_override {
            return cfg;
        }
        koe_engine::VadSegmenterConfig {
            hard_max_ms: crate::command::ALL_DAY_SEGMENT_MS,
            ..koe_engine::VadSegmenterConfig::default()
        }
    }

    pub(super) fn effective_bean_hard_cap_slices(&self) -> u32 {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(cfg) = self.all_day_vad_config_override {
            return (cfg.hard_max_ms / SliceMark::SLICE_DURATION_MS).max(1) as u32;
        }
        BEAN_HARD_CAP_SLICES
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_all_day_vad_config(&mut self, cfg: koe_engine::VadSegmenterConfig) {
        self.all_day_vad_config_override = Some(cfg);
        self.captures.all_day_vad = None;
    }
}

fn has_recording_asset(root: &Path, id: &str) -> Result<bool, String> {
    Ok(recording_assets::audio_path(root, id)?.exists()
        || recording_assets::opus_path(root, id)?.exists())
}

#[cfg(test)]
impl CaptureHub {
    pub(crate) fn test_active_captures(&self) -> &BTreeMap<u32, String> {
        &self.captures.active
    }

    pub(crate) fn test_targets(&self) -> &VecDeque<(u32, String)> {
        &self.captures.targets
    }

    pub(crate) fn test_push_target(&mut self, file_id: u32, id: String) {
        self.captures.targets.push_back((file_id, id));
    }

    pub(crate) fn test_set_all_day_bean(&mut self, run_id: &str) {
        self.active = ActiveCaptureSession::AllDay {
            run: AllDayRun {
                id: run_id.to_owned(),
                stopping: false,
            },
            source: AllDayActiveSource::Bean,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KoeRuntime;

    #[test]
    fn active_capture_session_enforces_single_source_exclusivity_and_slot_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "koe-active-capture-exclusivity-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut runtime = KoeRuntime::open(&dir).unwrap();
        let now = 1_800_000_000;

        let deps = CaptureFlowDeps {
            device: &mut runtime.device,
            store: &runtime.store,
            selection: &mut runtime.selection,
            platform: &runtime.platform,
            env: &runtime.env,
            quitting: false,
            now,
        };
        runtime
            .capture
            .start_all_day("microphone", String::new(), deps)
            .unwrap();
        assert!(runtime.capture.active.all_day_is_microphone());
        assert!(!runtime.capture.active.all_day_is_bean());
        assert!(runtime.capture.active.microphone().is_some());
        assert!(runtime
            .capture
            .start_device_recording(&mut runtime.device, &runtime.env, false, false, now)
            .is_err());

        let (session, slot) = runtime
            .capture
            .active
            .take_microphone()
            .expect("all-day microphone session");
        assert_eq!(slot, TakenMicSlot::AllDay);
        assert!(runtime.capture.active.microphone().is_none());
        assert!(runtime.capture.active.all_day_is_microphone());
        assert!(runtime
            .capture
            .active
            .all_day_run_for(CaptureOrigin::Microphone)
            .is_some());

        runtime.capture.active.restore_microphone(session, slot);
        assert!(runtime.capture.active.microphone().is_some());
        assert!(runtime.capture.active.is_active_all_day_microphone());

        drop(runtime);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
