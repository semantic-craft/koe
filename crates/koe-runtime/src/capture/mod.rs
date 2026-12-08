mod all_day;
mod audio_policy;
mod flow;
mod live_minutes;
mod microphone;
mod playback;
mod studio;

pub(crate) use all_day::SEGMENT_MS as ALL_DAY_SEGMENT_MS;
pub(crate) use flow::CaptureFlowDeps;
pub(crate) use live_minutes::{SourceView, SummarySection, TranscriptLine};
pub(crate) use microphone::MicrophoneStatus;
pub(crate) use studio::{AudioInputDescriptor, CaptureSelection};

use self::microphone::MicrophoneSession;
use crate::command::CaptureMode;
use crate::device::{BeanCaptureStepInfo, DeviceHub, DjiRecordingSource};
use crate::observability::flight_recorder::FlightRecorder;
use crate::processing::ProcessingHub;
use crate::speech::{CaptureOrigin, SpeechSession};
use crate::workspace::selection::WorkspaceSelection;
use crate::*;
use koe_client_services::capture_asset::CaptureAsset;
use koe_client_services::product_store::ProductStore;
use koe_engine::frame::DecodedPacket;
use koe_engine::product::{ProductError, ProductWorkspace};
use koe_engine::session::CaptureEvent;
use koe_engine::slice_marks::SliceMark;
use koe_engine::wav::ASR_SAMPLE_RATE;
use koe_engine::{AllDayVadSegmenter, SegmentDecision};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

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
    caption_revision: u64,
    active: BTreeMap<u32, String>,
    sessions: BTreeMap<String, SpeechSession>,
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
    fn clear_unsaved_bean_cleanup(&mut self, id: &str) {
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
    pub session_count: usize,
    pub has_sessions: bool,
    pub active_captures_empty: bool,
    pub caption_revision: u64,
    pub state_fingerprint: CaptureStateFingerprint,
    pub first_active_bean_record_id: Option<&'a str>,
}

pub(crate) struct ProjectionCaptureKey<'a> {
    pub active_mic: Option<(&'a str, bool, &'a str, u64, &'a str)>,
    pub drafts: Vec<(&'a String, Option<u8>, bool, Vec<&'a str>)>,
    pub active_captures: Vec<(&'a u32, &'a String)>,
}

#[derive(Default)]
pub(crate) struct CaptureHub {
    active: ActiveCaptureSession,
    studio: studio::CaptureStudioState,
    captures: Captures,
    minutes_schedules: BTreeMap<String, live_minutes::LiveMinutesSchedule>,
}

fn transact_capture_store<T>(
    store: &mut ProductStore,
    processing: &mut ProcessingHub,
    change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
) -> Result<T, String> {
    store.transact(change).map_err(|e| {
        if matches!(
            e,
            koe_client_services::product_store::StoreError::CommitUncertain(_)
                | koe_client_services::product_store::StoreError::Unavailable
        ) {
            processing.mark_reopen_required();
        }
        e.to_string()
    })
}

enum BeanCaptureAction {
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

enum UnsavedBeanAction {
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
            session_count: self.captures.sessions.len(),
            has_sessions: !self.captures.sessions.is_empty(),
            active_captures_empty: self.captures.active.is_empty(),
            caption_revision: self.captures.caption_revision,
            state_fingerprint: self.active.state_fingerprint(),
            first_active_bean_record_id: self.captures.active.values().next().map(String::as_str),
        }
    }

    pub(crate) fn is_active_mic_record(&self, id: &str) -> bool {
        self.active.microphone().is_some_and(|m| m.owns_id(id))
    }

    pub(crate) fn active_audio_filenames(&self) -> BTreeSet<String> {
        let mut files = BTreeSet::new();
        if let Some(m) = self.active.microphone() {
            files.extend(m.audio_filenames());
        }
        for id in self
            .captures
            .active
            .values()
            .chain(self.captures.sessions.keys())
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
    ) -> Option<&'static str> {
        if self.active.microphone().is_some_and(|m| m.owns_id(id)) {
            return Some("录音仍在进行或等待保存，完成后才能");
        }
        let in_captures = self.captures.active.values().any(|rid| rid == id)
            || self.captures.sessions.contains_key(id)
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

    pub(crate) fn session_draft(&self, id: &str) -> Option<&str> {
        self.captures
            .sessions
            .get(id)
            .and_then(|s| s.drafts().next())
    }

    pub(crate) fn is_session_active(&self, id: &str) -> bool {
        self.captures
            .sessions
            .get(id)
            .is_some_and(|s| !s.is_terminal())
    }

    pub(crate) fn is_active_capture_session(&self, id: &str) -> bool {
        self.captures
            .sessions
            .get(id)
            .is_some_and(|s| !s.is_terminal() && s.capture_source().is_some())
    }

    pub(crate) fn speech_projection_fingerprint(&self) -> Vec<crate::SpeechSessionFingerprint> {
        self.captures
            .sessions
            .iter()
            .map(|(id, s)| crate::SpeechSessionFingerprint {
                id: id.clone(),
                source: s.capture_source().map(|source| source as u8),
                terminal: s.is_terminal(),
                deferred_batch: s.is_deferred_batch(),
                draining: s.is_draining(),
                drafts: s.drafts().map(str::to_owned).collect(),
            })
            .collect()
    }

    pub(crate) fn projection_key_fragments<'a>(
        &'a self,
        mic: Option<&'a MicrophoneStatus<'a>>,
    ) -> ProjectionCaptureKey<'a> {
        let active_mic = self.active.microphone().zip(mic).map(|(m, status)| {
            (
                m.current_record_id(),
                m.can_pause(),
                status.phase,
                status.duration_ms,
                status.input_label.as_str(),
            )
        });
        let drafts = self
            .captures
            .sessions
            .iter()
            .map(|(id, s)| {
                (
                    id,
                    s.capture_source().map(|source| source as u8),
                    s.is_terminal(),
                    s.drafts().collect(),
                )
            })
            .collect();
        let active_captures = self.captures.active.iter().collect();
        ProjectionCaptureKey {
            active_mic,
            drafts,
            active_captures,
        }
    }

    pub(crate) fn live_bean_progress<'a>(&'a self, device: &DeviceHub) -> (Option<&'a str>, u64) {
        let live_record_id = device.live_bean_record_id(&self.captures.active);
        let pcm_ms = live_record_id
            .and_then(|id| self.captures.sessions.get(id))
            .map_or(0, |c| c.captured_pcm_bytes / 32);
        (live_record_id, pcm_ms)
    }

    pub(crate) fn with_speech_sessions<R>(
        &self,
        f: impl FnOnce(&BTreeMap<String, SpeechSession>) -> R,
    ) -> R {
        f(&self.captures.sessions)
    }

    pub(crate) fn with_speech_sessions_mut<R>(
        &mut self,
        f: impl FnOnce(&mut BTreeMap<String, SpeechSession>) -> R,
    ) -> R {
        let res = f(&mut self.captures.sessions);
        self.minutes_schedules
            .retain(|id, _| self.captures.sessions.contains_key(id));
        res
    }

    pub(crate) fn take_speech_sessions(&mut self) -> BTreeMap<String, SpeechSession> {
        std::mem::take(&mut self.captures.sessions)
    }

    pub(crate) fn restore_speech_sessions(
        &mut self,
        sessions: BTreeMap<String, SpeechSession>,
        changed: bool,
    ) {
        self.captures.sessions = sessions;
        self.minutes_schedules
            .retain(|id, _| self.captures.sessions.contains_key(id));
        if changed {
            self.captures.caption_revision = self.captures.caption_revision.wrapping_add(1);
        }
    }

    pub(crate) fn capture_saved(&mut self, id: &str) -> bool {
        self.captures.clear_unsaved_bean_cleanup(id);
        if let Some(s) = self.captures.sessions.get_mut(id) {
            s.saved = true;
            true
        } else {
            false
        }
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
                .record(id)
                .is_some_and(|r| r.is_live() && r.all_day.is_none())
    }

    pub(crate) fn has_pending_bean_salvage(&self, device: &DeviceHub, store: &ProductStore) -> bool {
        self.captures
            .unsaved_cleanup
            .keys()
            .any(|id| self.can_salvage_bean(device, store, id))
    }

    fn checkpoint_deferred_bean(&mut self, device: &mut DeviceHub, now: u64) {
        self.captures.bean_sealed_events = device.checkpoint_deferred_bean(
            BEAN_HARD_CAP_SLICES,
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
        if let Some(cut) = flight_recorder.replay_bean_cut(
            file_id,
            info.total_slice_offset,
            slices,
            (pcm16.len() / (2 * SAMPLES_PER_SLICE as usize)) as u32,
        ) {
            // The recorded prefix is authoritative for replay's synthetic audio.
            // A stream without a recorded silence cut still uses the wire hard cap.
            let cut =
                cut.or_else(|| (slices >= BEAN_HARD_CAP_SLICES).then_some(BEAN_HARD_CAP_SLICES));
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
        let hard_cap = slices >= BEAN_HARD_CAP_SLICES;
        if boundary != 0
            && boundary.is_multiple_of(SAMPLES_PER_SLICE)
            && boundary + (samples.len() - used) as u64 + info.queued_samples
                == u64::from(slices) * SAMPLES_PER_SLICE
        {
            let boundary_slices = (boundary / SAMPLES_PER_SLICE) as u32;
            if decision == SegmentDecision::RotateOnSilence
                || (hard_cap && boundary_slices == BEAN_HARD_CAP_SLICES)
            {
                return Ok(Some((boundary_slices, used * 2)));
            }
        }
        // Decoding gaps can invalidate PCM alignment. The raw slice clock still seals the prefix.
        if info.is_last_audio_for_file && hard_cap {
            let overflow_slices = slices - BEAN_HARD_CAP_SLICES;
            let tail_bytes = device
                .bean_realtime_suffix_pcm_bytes(overflow_slices)
                .min(overflow_slices as usize * SAMPLES_PER_SLICE as usize * 2)
                .min(pcm16.len());
            return Ok(Some((BEAN_HARD_CAP_SLICES, pcm16.len() - tail_bytes)));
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
        processing: &mut ProcessingHub,
        selection: &mut WorkspaceSelection,
    ) -> Result<String, String> {
        if let Some(id) = self.captures.active.get(&file_id) {
            return Ok(id.clone());
        }
        let id = format!("live-{file_id}-{now}-{}", store.state().revision + 1);
        let group = self.all_day_group(store, CaptureOrigin::Bean);
        let bean_mode = self.active.bean_single_shot_mode();
        transact_capture_store(store, processing, |w| {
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

    fn step_bean_capture_event(
        &mut self,
        device: &mut DeviceHub,
        store: &mut ProductStore,
        processing: &mut ProcessingHub,
        selection: &mut WorkspaceSelection,
        flight_recorder: &mut FlightRecorder,
        now: u64,
    ) -> Result<BeanCaptureAction, String> {
        if let Some((event, info)) = device.peek_bean_capture() {
            match event {
                CaptureEvent::Started { file_id } => {
                    self.ensure_capture(file_id, now, store, processing, selection)?;
                    device.pop_bean_capture();
                    self.captures.bean_sealed_events =
                        self.captures.bean_sealed_events.saturating_sub(1);
                    return Ok(BeanCaptureAction::Continue);
                }
                CaptureEvent::Audio { file_id, mut pcm16 } => {
                    let id = self.ensure_capture(file_id, now, store, processing, selection)?;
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
                            if slices < BEAN_HARD_CAP_SLICES {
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
                        self.ensure_capture(file_id, now, store, processing, selection)?;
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
            let dev = device.view();
            if dev.ble_received_slices >= BEAN_HARD_CAP_SLICES {
                if let Some(file_id) = dev.ble_realtime_file_id {
                    let id = self.ensure_capture(file_id, now, store, processing, selection)?;
                    device.checkpoint_hard_cap_bean(BEAN_HARD_CAP_SLICES, now)?;
                    self.stage_bean_checkpoint_state(file_id, id.clone());
                    return Ok(BeanCaptureAction::Finish { id });
                }
            }
        }
        Ok(BeanCaptureAction::Done)
    }

    fn unsaved_cleanup_candidates(&self) -> Vec<(String, u32)> {
        self.captures
            .unsaved_cleanup
            .iter()
            .map(|(k, &v)| (k.clone(), v))
            .collect()
    }

    fn step_unsaved_bean_cleanup(
        &mut self,
        root: &Path,
        store: &mut ProductStore,
        processing: &mut ProcessingHub,
        device: &DeviceHub,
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
            if let Some(session) = self.captures.sessions.get_mut(id) {
                if !session.saved {
                    session.saved = true;
                    return Ok(UnsavedBeanAction::PollSpeech);
                }
            }
            *cursor += 1;
            if self.captures.sessions.contains_key(id) {
                continue;
            }
            let mut purged = false;
            if !has_recording_asset(root, id).unwrap_or(true)
                && store.record(id).is_some_and(|r| {
                    r.is_live() && r.aggregate.duration_ms == 0 && r.aggregate.spine.is_empty()
                })
            {
                let now_ms = now.max(1).saturating_mul(1000);
                let fid = *file_id;
                transact_capture_store(store, processing, |w| {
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

const BEAN_HARD_CAP_SLICES: u32 = (all_day::SEGMENT_MS / SliceMark::SLICE_DURATION_MS) as u32;

fn has_recording_asset(root: &Path, id: &str) -> Result<bool, String> {
    Ok(recording_assets::audio_path(root, id)?.exists()
        || recording_assets::opus_path(root, id)?.exists())
}

fn is_free_local_speech_engine(engine: &SpeechEngine) -> bool {
    matches!(
        engine,
        SpeechEngine::AppleSpeech | SpeechEngine::Downloaded(_)
    )
}

fn should_recover_local_transcription(
    record: &ProductRecord,
    configured_engine: &SpeechEngine,
    has_wav_audio: bool,
) -> bool {
    if !record.is_live() || !has_wav_audio {
        return false;
    }
    match &record.analysis {
        AnalysisState::Interrupted { key, stage } => {
            let is_transcription = match stage {
                Some(AnalysisStage::Transcribing) => true,
                Some(AnalysisStage::Summarizing) => false,
                None => {
                    record.aggregate.spine.is_empty()
                        || (record.completed_request().is_none()
                            && key.input_revision < record.content_revision)
                }
            };
            is_transcription
                && is_free_local_speech_engine(crate::speech::record_effective_speech_engine(
                    record,
                    configured_engine,
                ))
        }
        AnalysisState::Idle => {
            is_free_local_speech_engine(configured_engine)
                && record.origin == RecordOrigin::Bean
                && record.aggregate.spine.is_empty()
                && record
                    .speech_engine
                    .as_ref()
                    .is_none_or(is_free_local_speech_engine)
        }
        AnalysisState::Pending { .. }
        | AnalysisState::Ready { .. }
        | AnalysisState::Failed { .. } => false,
    }
}

impl KoeRuntime {
    pub(crate) fn recover_local_captures(&mut self) -> Result<(), String> {
        let ids: Vec<_> = self
            .store
            .query_records(RecordQuery::Live)
            .into_iter()
            .map(|r| {
                (
                    r.aggregate.recording_id.clone(),
                    r.origin == RecordOrigin::Microphone,
                    !r.capture_lanes.is_empty(),
                )
            })
            .collect();
        for (id, microphone, committed) in ids {
            let system_id = format!("{id}-system");
            let assets = [("microphone", &id), ("system", &system_id)]
                .into_iter()
                .take(if microphone { 2 } else { 1 });
            let mut outcomes = Vec::new();
            for (lane, asset_id) in assets.clone().filter(|_| !committed) {
                let staging =
                    recording_assets::audio_path(&self.root, asset_id)?.with_extension("capture");
                if microphone && staging.metadata().is_ok_and(|m| m.len() == 0) {
                    continue;
                }
                let Some(duration_ms) = CaptureAsset::recover(&self.root, asset_id)? else {
                    continue;
                };
                // CaptureAsset writes a canonical PCM WAV header; no runtime clock survives.
                let mut header = [0; 28];
                std::fs::File::open(recording_assets::audio_path(&self.root, asset_id)?)
                    .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut header))
                    .map_err(|e| e.to_string())?;
                outcomes.push(CaptureLaneRecord {
                    lane: lane.into(),
                    asset_id: Some(asset_id.clone()),
                    sample_rate: Some(u32::from_le_bytes([
                        header[24], header[25], header[26], header[27],
                    ])),
                    duration_ms,
                    interruption: Some("录音意外中断，已恢复本机音频".into()),
                    timeline: Vec::new(),
                });
            }
            let duration = outcomes.iter().map(|l| l.duration_ms).max();
            if let Some(duration) = duration {
                self.commit(|w| {
                    w.finish_capture(&id, duration, &[])?;
                    if microphone {
                        w.set_capture_lanes(&id, outcomes)?;
                    }
                    Ok(())
                })?;
            }
            if committed || duration.is_some() {
                for (_, asset_id) in assets {
                    CaptureAsset::release_recovered(&self.root, asset_id)?;
                }
            }
        }
        if !self.env.is_replay_mode() {
            let configured_engine = self.store.state().provider.speech_engine.clone();
            let recoverable: Vec<String> = self
                .store
                .query_records(RecordQuery::Live)
                .into_iter()
                .filter(|record| {
                    let has_audio =
                        recording_assets::audio_path(&self.root, &record.aggregate.recording_id)
                            .is_ok_and(|path| path.is_file())
                            || recording_assets::opus_path(
                                &self.root,
                                &record.aggregate.recording_id,
                            )
                            .is_ok_and(|path| path.is_file());
                    should_recover_local_transcription(record, &configured_engine, has_audio)
                        || (self
                            .device
                            .dji_recording_source(&record.aggregate.recording_id)
                            == Some(DjiRecordingSource::LocalImport)
                            && record.is_live()
                            && has_audio
                            && matches!(record.analysis, AnalysisState::Idle)
                            && record.aggregate.spine.is_empty()
                            && is_free_local_speech_engine(&configured_engine))
                })
                .map(|record| record.aggregate.recording_id.clone())
                .collect();
            self.processing.enqueue_auto_transcribe(recoverable);
        }
        Ok(())
    }

    pub(crate) fn process_capture_events(&mut self, now: u64) -> Result<(), String> {
        loop {
            match self.capture.step_bean_capture_event(
                &mut self.device,
                &mut self.store,
                &mut self.processing,
                &mut self.selection,
                &mut self.flight_recorder,
                now,
            )? {
                BeanCaptureAction::Done => break,
                BeanCaptureAction::Continue => {}
                BeanCaptureAction::Feed {
                    id,
                    prefix,
                    tail,
                    checkpoint_finish,
                } => {
                    self.feed_speech(&id, &prefix, Some(CaptureOrigin::Bean))?;
                    if checkpoint_finish {
                        self.finish_speech(&id);
                        self.save_device_recordings(now)?;
                    } else if !tail.is_empty() {
                        self.feed_speech(&id, &tail, Some(CaptureOrigin::Bean))?;
                    }
                }
                BeanCaptureAction::Finish { id } => {
                    self.finish_speech(&id);
                }
            }
        }
        self.clean_unsaved_bean_records(now)
    }

    fn clean_unsaved_bean_records(&mut self, now: u64) -> Result<(), String> {
        let candidates = self.capture.unsaved_cleanup_candidates();
        let mut cursor = 0;
        loop {
            match self.capture.step_unsaved_bean_cleanup(
                &self.root,
                &mut self.store,
                &mut self.processing,
                &self.device,
                (&candidates, &mut cursor, now),
            )? {
                UnsavedBeanAction::Done => return Ok(()),
                UnsavedBeanAction::PollSpeech => {
                    self.poll_captures();
                }
                UnsavedBeanAction::DetachedPurged(id) => {
                    self.detach_records_from_session(&BTreeSet::from([id]));
                }
            }
        }
    }
}

#[cfg(test)]
impl CaptureHub {
    pub(crate) fn test_sessions(&self) -> &BTreeMap<String, SpeechSession> {
        &self.captures.sessions
    }

    pub(crate) fn test_sessions_mut(&mut self) -> &mut BTreeMap<String, SpeechSession> {
        &mut self.captures.sessions
    }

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
