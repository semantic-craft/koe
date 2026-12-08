use crate::device::dji_case::DjiRecordingSource;
pub(crate) mod all_day;
pub(crate) mod audio_policy;
pub(crate) mod flow;
pub(crate) mod live_minutes;
pub(crate) mod microphone;
pub(crate) mod playback;
pub(crate) mod studio;

use crate::command::CaptureMode;
use crate::speech::CaptureOrigin;
use crate::*;
use koe_client_providers::ProviderLane;
use koe_client_services::capture_asset::CaptureAsset;
use koe_engine::commands::DeviceCommands;
use koe_engine::frame::DecodedPacket;
use koe_engine::session::{CaptureEvent, FinalizedRecording};
use koe_engine::slice_marks::SliceMark;
use koe_engine::wav::ASR_SAMPLE_RATE;
use koe_engine::{AllDayVadSegmenter, SegmentDecision};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use self::microphone::MicrophoneSession;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SingleShotMode {
    QuickNote,
    Meeting,
}

impl SingleShotMode {
    pub(crate) const fn to_capture_mode(self) -> CaptureMode {
        match self {
            Self::QuickNote => CaptureMode::QuickNote,
            Self::Meeting => CaptureMode::Meeting,
        }
    }

    pub(crate) const fn to_record_mode(self) -> RecordMode {
        self.to_capture_mode().to_record_mode()
    }
}

pub(crate) struct AllDayRun {
    pub id: String,
    pub stopping: bool,
}

pub(crate) enum AllDayActiveSource {
    Bean,
    Microphone(Box<MicrophoneSession>),
    DrainingMicrophone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TakenMicSlot {
    SingleShot(Option<SingleShotMode>),
    AllDay,
}

#[derive(Default)]
pub(crate) enum ActiveCaptureSession {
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

impl ActiveCaptureSession {
    pub(crate) const fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    pub(crate) fn has_microphone(&self) -> bool {
        self.microphone().is_some()
    }

    pub(crate) fn active_mic_source(&self) -> Option<(&str, bool)> {
        self.microphone()
            .map(|m| (m.input_id.as_str(), m.uses_dji_input()))
    }

    pub(crate) fn microphone(&self) -> Option<&MicrophoneSession> {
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

    pub(crate) fn microphone_mut(&mut self) -> Option<&mut MicrophoneSession> {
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

    pub(crate) fn take_microphone(&mut self) -> Option<(MicrophoneSession, TakenMicSlot)> {
        match std::mem::replace(self, Self::Idle) {
            Self::SingleShotMic { session, mode } => Some((*session, TakenMicSlot::SingleShot(mode))),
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

    pub(crate) fn restore_microphone(&mut self, session: MicrophoneSession, slot: TakenMicSlot) {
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

    pub(crate) fn all_day_run(&self) -> Option<&AllDayRun> {
        match self {
            Self::AllDay { run, .. } => Some(run),
            _ => None,
        }
    }

    pub(crate) fn all_day_run_for(&self, origin: CaptureOrigin) -> Option<&AllDayRun> {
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

    pub(crate) const fn all_day_is_bean(&self) -> bool {
        matches!(
            self,
            Self::AllDay {
                source: AllDayActiveSource::Bean,
                ..
            }
        )
    }

    pub(crate) const fn all_day_is_microphone(&self) -> bool {
        matches!(
            self,
            Self::AllDay {
                source: AllDayActiveSource::Microphone(_) | AllDayActiveSource::DrainingMicrophone,
                ..
            }
        )
    }

    pub(crate) const fn is_active_all_day_microphone(&self) -> bool {
        matches!(
            self,
            Self::AllDay {
                run,
                source: AllDayActiveSource::Microphone(_),
            } if !run.stopping
        )
    }

    pub(crate) const fn single_shot_mic_mode(&self) -> Option<SingleShotMode> {
        match self {
            Self::SingleShotMic { mode, .. } => *mode,
            _ => None,
        }
    }

    pub(crate) const fn bean_single_shot_mode(&self) -> Option<SingleShotMode> {
        match self {
            Self::BeanSingleShot { mode } => Some(*mode),
            _ => None,
        }
    }

    pub(crate) const fn active_capture_mode_tag(
        &self,
        bean_recording: bool,
    ) -> Option<CaptureMode> {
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

    pub(crate) const fn tag(&self) -> &'static str {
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

    pub(crate) const fn state_fingerprint(&self) -> (u8, bool, Option<SingleShotMode>) {
        match self {
            Self::Idle => (0, false, None),
            Self::SingleShotMic { mode, .. } => (1, false, *mode),
            Self::AllDay { run, source } => (
                match source {
                    AllDayActiveSource::Bean => 2,
                    AllDayActiveSource::Microphone(_) => 3,
                    AllDayActiveSource::DrainingMicrophone => 4,
                },
                run.stopping,
                None,
            ),
            Self::BeanSingleShot { mode } => (5, false, Some(*mode)),
        }
    }
}

#[derive(Default)]
pub(crate) struct Captures {
    pub(crate) caption_revision: u64,
    pub(crate) active: BTreeMap<u32, String>,
    pub(crate) sessions: BTreeMap<String, crate::speech::SpeechSession>,
    pub(crate) targets: VecDeque<(u32, String)>,
    // Unsaved Bean records whose speech or possible catalog recovery is still draining.
    unsaved_cleanup: BTreeMap<String, u32>,
    pub(super) all_day_vad: Option<AllDayVadSegmenter>,
    pub(super) bean_frames: VecDeque<DecodedPacket>,
    bean_backpressured: bool,
    // The prefix of capture events whose wire boundaries were sealed without storage.
    bean_sealed_events: usize,
}

impl Captures {
    pub(crate) fn clear_unsaved_bean_cleanup(&mut self, id: &str) {
        self.unsaved_cleanup.remove(id);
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
                (r.aggregate.recording_id.clone(), r.origin == RecordOrigin::Microphone, !r.capture_lanes.is_empty())
            })
            .collect();
        for (id, microphone, committed) in ids {
            let system_id = format!("{id}-system");
            let assets = [("microphone", &id), ("system", &system_id)]
                .into_iter().take(if microphone { 2 } else { 1 });
            let mut outcomes = Vec::new();
            for (lane, asset_id) in assets.clone().filter(|_| !committed) {
                let staging = recording_assets::audio_path(&self.root, asset_id)?.with_extension("capture");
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
                    sample_rate: Some(u32::from_le_bytes([header[24], header[25], header[26], header[27]])),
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
            let configured_engine = self
                .store
                .state()
                .provider
                .speech_engine
                .clone();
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
                        || (self.dji_case.recording_source(&record.aggregate.recording_id) == Some(DjiRecordingSource::LocalImport)
                            && record.is_live() && has_audio
                            && matches!(record.analysis, AnalysisState::Idle)
                            && record.aggregate.spine.is_empty()
                            && is_free_local_speech_engine(&configured_engine))
                })
                .map(|record| record.aggregate.recording_id.clone())
                .collect();
            self.auto_transcribe.extend(recoverable);
        }
        Ok(())
    }

    pub(crate) fn process_capture_events(&mut self, now: u64) -> Result<(), String> {
        while let Some(event) = self.device.captures.front().cloned() {
            match event {
                CaptureEvent::Started { file_id } => {
                    self.ensure_capture(file_id, now)?;
                }
                CaptureEvent::Audio { file_id, mut pcm16 } => {
                    let id = self.ensure_capture(file_id, now)?;
                    let rollover = if self.captures.bean_sealed_events == 0 {
                        self.bean_rollover(file_id, &pcm16)?
                    } else {
                        None
                    };
                    let tail = rollover
                        .map(|(_, prefix_bytes)| pcm16.split_off(prefix_bytes))
                        .unwrap_or_default();
                    self.feed_speech(&id, &pcm16, Some(CaptureOrigin::Bean))?;
                    if let Some((slices, _)) = rollover {
                        if let Some(recording) =
                            self.device.session.checkpoint_realtime_prefix(slices, now)
                        {
                            let wire_end = self.device.session.total_slice_offset();
                            self.stage_bean_checkpoint(file_id, id, recording);
                            // A failed disk write retries the finalized recording, never its PCM.
                            self.device.captures.pop_front();
                            if !tail.is_empty() {
                                self.device.captures.push_front(CaptureEvent::Audio {
                                    file_id,
                                    pcm16: tail,
                                });
                            }
                            if slices < BEAN_HARD_CAP_SLICES {
                                self.flight_recorder
                                    .record_bean_checkpoint(file_id, wire_end, slices);
                            }
                            self.save_device_recordings(now)?;
                            continue;
                        }
                        self.feed_speech(&id, &tail, Some(CaptureOrigin::Bean))?;
                    }
                }
                CaptureEvent::Finished { file_id, saved } => {
                    if saved
                        && self.active_capture.all_day_is_bean()
                        && !self.captures.active.contains_key(&file_id)
                        && self.device.finalized.iter().any(|recording| {
                            recording.is_realtime && recording.entry.id == file_id
                        })
                    {
                        // Zero-only segments may have neither a Started nor an Audio event.
                        self.ensure_capture(file_id, now)?;
                    }
                    let id = self.captures.active.remove(&file_id);
                    if let Some(id) = &id {
                        self.finish_speech(id);
                        if self.active_capture.all_day_is_bean() {
                            if let Some(vad) = &mut self.captures.all_day_vad {
                                vad.reset_segment();
                                vad.on_pause_resume();
                            }
                        }
                    }
                    if saved {
                        if let Some(id) = id {
                            self.captures.targets.push_back((file_id, id));
                        }
                    } else if let Some(id) = id {
                        // The quiet-drain timer can queue a catalog query without entering the
                        // catalog load phase. Adopt it for this unresolved recording, not twice on wire.
                        if self.can_salvage_bean(&id)
                            && !self.device.session.is_catalog_loading()
                            && !self.catalog_can_salvage_bean(file_id)
                            && self
                                .device
                                .outbound
                                .contains(&DeviceCommands::list_files_with_end_time(0))
                        {
                            self.device.session.request_full_catalog();
                        }
                        self.captures.unsaved_cleanup.insert(id, file_id);
                    }
                }
            }
            self.device.captures.pop_front();
            self.captures.bean_sealed_events = self.captures.bean_sealed_events.saturating_sub(1);
        }
        // Raw Opus may advance without emitting a decoded audio event.
        while self.active_capture.all_day_is_bean()
            && self.device.session.received_slice_count() >= BEAN_HARD_CAP_SLICES
        {
            let Some(file_id) = self.device.session.status().realtime_file_id else {
                break;
            };
            let id = self.ensure_capture(file_id, now)?;
            let recording = self
                .device
                .session
                .checkpoint_realtime_prefix(BEAN_HARD_CAP_SLICES, now)
                .ok_or("录音豆封段失败")?;
            self.stage_bean_checkpoint(file_id, id, recording);
        }
        self.clean_unsaved_bean_records(now)
    }

    fn can_salvage_bean(&self, id: &str) -> bool {
        self.device.is_connected()
            && self
                .store
                .record(id)
                .is_some_and(|r| r.is_live() && r.all_day.is_none())
    }

    fn catalog_can_salvage_bean(&self, file_id: u32) -> bool {
        self.device.session.iter_catalog().any(|entry| {
            entry.file_id == file_id && entry.has_duration() && entry.end_time != Some(0)
        })
    }

    pub(crate) fn has_pending_bean_salvage(&self) -> bool {
        self.captures
            .unsaved_cleanup
            .keys()
            .any(|id| self.can_salvage_bean(id))
    }

    fn clean_unsaved_bean_records(&mut self, now: u64) -> Result<(), String> {
        for (id, file_id) in self.captures.unsaved_cleanup.clone() {
            if self.device.session.is_file_in_flight(file_id)
                || self
                    .device
                    .finalized
                    .iter()
                    .any(|recording| recording.entry.id == file_id)
                || (self.can_salvage_bean(&id)
                    && (self.device.session.is_catalog_loading()
                        || self.catalog_can_salvage_bean(file_id)))
            {
                // Do not use a stale catalog during refresh. Actual disk custody clears the marker.
                continue;
            }
            if let Some(session) = self.captures.sessions.get_mut(&id) {
                if !session.saved {
                    session.saved = true;
                    self.poll_captures();
                }
            }
            if self.captures.sessions.contains_key(&id) {
                continue;
            }
            if !has_recording_asset(&self.root, &id).unwrap_or(true)
                && self.store.record(&id).is_some_and(|r| {
                    r.is_live() && r.aggregate.duration_ms == 0 && r.aggregate.spine.is_empty()
                })
            {
                let now_ms = now.max(1).saturating_mul(1000);
                self.commit(|w| {
                    let was_purged = w.is_bean_file_purged(file_id);
                    w.trash_record(&id, now_ms)?;
                    let _ = w.purge_record(&id)?;
                    if !was_purged {
                        w.clear_purged_bean_file_id(file_id);
                    }
                    Ok(())
                })?;
                self.detach_records_from_session(&BTreeSet::from([id.clone()]));
            }
            self.captures.unsaved_cleanup.remove(&id);
        }
        Ok(())
    }

    fn checkpoint_deferred_bean(&mut self, now: u64) {
        let session = &mut self.device.session;
        let slices = session.received_slice_count();
        if let Some(file_id) = session.status().realtime_file_id {
            if slices >= BEAN_HARD_CAP_SLICES {
                let suffix_bytes = session.realtime_suffix_pcm_bytes(slices - BEAN_HARD_CAP_SLICES);
                if let Some(recording) = session.checkpoint_realtime_prefix(BEAN_HARD_CAP_SLICES, now)
                {
                    // One protocol frame emits at most one PCM event. Keep its suffix in
                    // the same event queue, after the boundary that will bind the saved prefix.
                    let tail = if self.device.captures.len() > self.captures.bean_sealed_events {
                        match self.device.captures.back_mut() {
                            Some(CaptureEvent::Audio { file_id: queued, pcm16 })
                                if *queued == file_id =>
                            {
                                pcm16.split_off(pcm16.len().saturating_sub(suffix_bytes))
                            }
                            _ => Vec::new(),
                        }
                    } else {
                        Vec::new()
                    };
                    self.device.finalized.push(recording);
                    self.device.captures.push_back(CaptureEvent::Finished { file_id, saved: true });
                    if !tail.is_empty() {
                        self.device.captures.push_back(CaptureEvent::Audio { file_id, pcm16: tail });
                    }
                }
            }
        }
        self.captures.bean_sealed_events = self.device.captures.len();
    }

    fn stage_bean_checkpoint(&mut self, file_id: u32, id: String, recording: FinalizedRecording) {
        if let Some(vad) = &mut self.captures.all_day_vad {
            vad.reset_segment();
        }
        self.finish_speech(&id);
        self.captures.active.remove(&file_id);
        self.captures.targets.push_back((file_id, id));
        self.device.finalized.push(recording);
    }

    fn bean_rollover(
        &mut self,
        file_id: u32,
        pcm16: &[u8],
    ) -> Result<Option<(u32, usize)>, String> {
        if !self.active_capture.all_day_is_bean()
            || self.device.session.status().realtime_file_id != Some(file_id)
        {
            return Ok(None);
        }
        const SAMPLES_PER_SLICE: u64 = ASR_SAMPLE_RATE as u64 * SliceMark::SLICE_DURATION_MS / 1000;
        let slices = self.device.session.received_slice_count();
        if let Some(cut) = self.flight_recorder.replay_bean_cut(
            file_id,
            self.device.session.total_slice_offset(),
            slices,
            (pcm16.len() / (2 * SAMPLES_PER_SLICE as usize)) as u32,
        ) {
            // The recorded prefix is authoritative for replay's synthetic audio.
            // A stream without a recorded silence cut still uses the wire hard cap.
            let cut =
                cut.or_else(|| (slices >= BEAN_HARD_CAP_SLICES).then_some(BEAN_HARD_CAP_SLICES));
            return Ok(cut.map(|prefix| {
                let tail_bytes = self.device.session.realtime_suffix_pcm_bytes(slices - prefix);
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
        let is_last = !matches!(self.device.captures.get(1),
            Some(CaptureEvent::Audio { file_id: queued, .. }) if *queued == file_id
        );
        let queued_samples = self
            .device
            .captures
            .iter()
            .skip(1)
            .map_while(|event| match event {
                CaptureEvent::Audio {
                    file_id: queued,
                    pcm16,
                } if *queued == file_id => Some(pcm16.len() as u64 / 2),
                _ => None,
            });
        let hard_cap = slices >= BEAN_HARD_CAP_SLICES;
        if boundary != 0
            && boundary.is_multiple_of(SAMPLES_PER_SLICE)
            && boundary + (samples.len() - used) as u64 + queued_samples.sum::<u64>()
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
        if is_last && hard_cap {
            let overflow_slices = slices - BEAN_HARD_CAP_SLICES;
            let tail_bytes = self
                .device
                .session
                .realtime_suffix_pcm_bytes(overflow_slices)
                .min(overflow_slices as usize * SAMPLES_PER_SLICE as usize * 2)
                .min(pcm16.len());
            return Ok(Some((BEAN_HARD_CAP_SLICES, pcm16.len() - tail_bytes)));
        }
        self.all_day_vad(ASR_SAMPLE_RATE)?
            .feed_pcm16(&samples[used..], SliceMark::position_ms(slices));
        Ok(None)
    }

    fn ensure_capture(&mut self, file_id: u32, now: u64) -> Result<String, String> {
        if let Some(id) = self.captures.active.get(&file_id) {
            return Ok(id.clone());
        }
        let id = format!("live-{file_id}-{now}-{}", self.store.state().revision + 1);
        let group = self.all_day_group(CaptureOrigin::Bean);
        let bean_mode = self.active_capture.bean_single_shot_mode();
        self.commit(|w| {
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
            self.selection.selected_quick_note_record = Some(id.clone());
        } else if group.is_none() && bean_mode == Some(SingleShotMode::Meeting) {
            self.selection.selected_live_minutes_record = Some(id.clone());
        }
        self.captures.active.insert(file_id, id.clone());
        Ok(id)
    }
    pub(crate) fn drive_analysis_queue(&mut self) {
        if self.is_quitting() || self.env.is_replay_mode() {
            return;
        }
        let _ = self.reclaim_stale_summaries();
        if self.text_provider_configured() && !self.has_pending_in_lane(ProviderLane::Summary) {
            if let Some(id) = self.auto_summarize.first().cloned() {
                self.drive_next_auto_item(&id, true);
            }
        }
        if !self.auto_transcribe.is_empty() {
            // A later engine switch must not turn a local import into paid work.
            let blocked_imports: Vec<_> = self
                .auto_transcribe
                .iter()
                .filter(|id| self.record_speech_engine(id) == SpeechEngine::Cloud
                    && self.dji_case.recording_source(id).is_some_and(|source|
                        source == DjiRecordingSource::LocalImport
                            || (source == DjiRecordingSource::CaseImport && (self.active_asr_key().is_empty()
                                || self.ensure_meeting_audio_upload().is_err()))))
                .cloned()
                .collect();
            for id in blocked_imports {
                self.auto_transcribe.remove(&id);
            }
            let next_id = self
                .auto_transcribe
                .iter()
                .find(|id| {
                    if self.dji_case.importing() && self.dji_case.recording_source(id).is_some() {
                        // The other TX may still be joining this record.
                        return false;
                    }
                    let engine = self.record_speech_engine(id);
                    if engine == SpeechEngine::Cloud {
                        !self.has_pending_in_lane(ProviderLane::Audio)
                    } else {
                        self.can_admit_local_file_speech(&engine)
                    }
                })
                .cloned();
            if let Some(id) = next_id {
                self.drive_next_auto_item(&id, false);
            }
        }
    }

    fn drive_next_auto_item(&mut self, id: &str, summary: bool) {
        let needed = self.store.record(id).is_some_and(|record| {
            record.is_live()
                && if summary {
                    !record.aggregate.spine.is_empty()
                        && (!matches!(record.analysis, AnalysisState::Ready { input_revision } if input_revision == record.content_revision)
                            || record.is_minutes_stale())
                } else {
                    record.aggregate.spine.is_empty()
                        || matches!(
                            record.analysis,
                            AnalysisState::Interrupted {
                                stage: None | Some(AnalysisStage::Transcribing),
                                ..
                            }
                        )
                }
        });
        let result = if !needed {
            Ok(())
        } else if summary {
            self.try_start_summary(id)
        } else {
            self.try_start_transcription(id)
        };
        let started = self.pending.values().any(|work| match work {
            PendingWork::Transcription(key)
            | PendingWork::Summary(key)
            | PendingWork::LiveSummary { key, .. } => key.record_id == id,
            PendingWork::Ask(_) => false,
        });
        if result.is_ok() || result.as_ref().is_err_and(|e| !e.retryable()) || started {
            if summary {
                self.auto_summarize.remove(id);
            } else {
                self.auto_transcribe.remove(id);
            }
        }
        if let Err(error) = result {
            self.set_error(error.message());
        }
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

        runtime.start_all_day("microphone", String::new(), now).unwrap();
        assert!(runtime.active_capture.all_day_is_microphone());
        assert!(!runtime.active_capture.all_day_is_bean());
        assert!(runtime.active_capture.microphone().is_some());
        assert!(runtime.start_device_recording(now).is_err());

        let (session, slot) = runtime
            .active_capture
            .take_microphone()
            .expect("all-day microphone session");
        assert_eq!(slot, TakenMicSlot::AllDay);
        assert!(runtime.active_capture.microphone().is_none());
        assert!(runtime.active_capture.all_day_is_microphone());
        assert!(runtime
            .active_capture
            .all_day_run_for(CaptureOrigin::Microphone)
            .is_some());

        runtime.active_capture.restore_microphone(session, slot);
        assert!(runtime.active_capture.microphone().is_some());
        assert!(runtime.active_capture.is_active_all_day_microphone());

        drop(runtime);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
