mod apple;
mod dji_bleed;
mod live;
pub(crate) mod local_asr;
mod models;
#[cfg(test)]
mod tests;

pub(crate) use dji_bleed::{
    merge_segments, LiveDualLaneBleed, SpeakerEnergy, MIC_SPEAKER_LABEL, SYSTEM_SPEAKER_LABEL,
};
pub(crate) use live::LiveCaptionDto;
pub(crate) use models::SpeechSnapshotDto;
use crate::command::{CaptureOrigin, JobSequence, Readiness};
use koe_client_providers::{
    LiveEvent, LiveTranscription, OfflineSpeechWorker, ProviderConfig, WakeupSignal,
};
use koe_client_services::product_store::{ProductStore, RecordHeader};
use koe_engine::product::{AnalysisStage, RequestKey, SpeechEngine, DEFAULT_ASR_MODEL};
use local_asr::{LocalPhase, LocalSession};
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

const WINDOW_SAMPLES: usize = 16_000 * 15;
const MAX_PENDING_WINDOWS: usize = 4;
const LOCAL_SESSION_TIMEOUT_MS: u64 = 15_000;
const LOCAL_PCM_BACKLOG_FULL: &str = "本机识别队列已满，音频已保留，可稍后补转写";

/// Read-only view of an active on-device speech transcription session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSpeechJobView {
    /// Active local operation identifier, or the request attempt while queued to flush.
    pub operation_id: u64,
    /// Recording identifier owned by this local speech session.
    pub record_id: String,
    /// Stable speech engine identifier (`"apple_speech"` or `"downloaded"`).
    pub engine: String,
}

#[derive(PartialEq, Eq)]
pub(crate) struct SpeechSessionFingerprint {
    pub id: String,
    pub source: Option<u8>,
    pub terminal: bool,
    pub deferred_batch: bool,
    pub draining: bool,
    pub drafts: Vec<String>,
}

pub(crate) struct SpeechHost<'a> {
    pub store: &'a mut ProductStore,
    pub job_seq: &'a mut JobSequence,
    pub replay_mode: bool,
    pub cloud_configured: bool,
    pub upload_blocked: Option<&'a str>,
    pub asr_key: &'a str,
    pub notice: &'a mut Option<String>,
    pub error_out: &'a mut Option<String>,
}

pub(crate) enum LocalAsrInput {
    Readiness {
        state: Readiness,
        message: String,
    },
    Result {
        operation_id: u64,
        text: String,
        start_ms: u64,
        end_ms: u64,
        is_final: bool,
    },
    Finished {
        operation_id: u64,
    },
    Failed {
        operation_id: u64,
        message: String,
    },
}

pub(crate) enum SpeechModelCommand<'a> {
    Configure {
        engine: &'a str,
        model_id: Option<String>,
        replay_mode: bool,
    },
    Prepare {
        model_id: &'a str,
        replay_mode: bool,
    },
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::speech) enum SpeechPhase {
    Accepting,
    Draining,
    Completed { succeeded: bool },
    DeferredReady,
    Cancelled,
}

impl SpeechPhase {
    pub(crate) const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed { .. } | Self::DeferredReady | Self::Cancelled
        )
    }
}

pub(in crate::speech) enum SpeechBackend {
    CloudLive {
        stream: Option<LiveTranscription>,
        live_draft: String,
        peer_stream: Option<LiveTranscription>,
        peer_draft: String,
        peer_started: bool,
        primary_finished: bool,
        peer_finished: bool,
        primary_base_offset_ms: Option<u64>,
        peer_base_offset_ms: Option<u64>,
    },
    CloudDeferredBatch,
    AppleLocal {
        operations: BTreeMap<u64, LocalSession>,
        active_operation: Option<u64>,
        active_is_peer: bool,
        pcm: Vec<i16>,
        consumed_samples: u64,
        peer_pcm: Vec<i16>,
        peer_consumed_samples: u64,
        primary_offset_initialized: bool,
        peer_offset_initialized: bool,
        peer_disabled: bool,
    },
    DownloadedLocal {
        operations: BTreeMap<u64, LocalSession>,
        pcm: Vec<i16>,
        consumed_samples: u64,
        peer_pcm: Vec<i16>,
        peer_consumed_samples: u64,
        primary_offset_initialized: bool,
        peer_offset_initialized: bool,
        peer_disabled: bool,
    },
}

pub(crate) struct FileSpeechTrack {
    pub pcm: Vec<u8>,
    pub offset_ms: u64,
    pub speaker: Option<String>,
}

pub(crate) struct SpeechSession {
    pub(in crate::speech) key: RequestKey,
    pub(in crate::speech) backend: SpeechBackend,
    pub(in crate::speech) phase: SpeechPhase,
    pub(in crate::speech) source: Option<CaptureOrigin>,
    pub(in crate::speech) file_audio: Option<VecDeque<u8>>,
    pub(in crate::speech) active_speaker: Option<String>,
    pub(in crate::speech) track_base_offset_ms: u64,
    pub(in crate::speech) queued_file_tracks: VecDeque<FileSpeechTrack>,
    pub(in crate::speech) track_energy: Vec<SpeakerEnergy>,
    pub(in crate::speech) live_dual: Option<LiveDualLaneBleed>,
    pub(in crate::speech) collected_finals: Vec<koe_client_providers::TranscriptSegment>,
    pub(in crate::speech) results: VecDeque<LiveEvent>,
    pub saved: bool,
    pub captured_pcm_bytes: u64,
}

impl SpeechSession {
    fn is_terminal(&self) -> bool {
        self.phase.is_terminal()
    }

    fn is_draining(&self) -> bool {
        matches!(self.phase, SpeechPhase::Draining)
    }

    fn capture_source(&self) -> Option<CaptureOrigin> {
        self.source
    }

    fn is_cloud(&self) -> bool {
        matches!(
            self.backend,
            SpeechBackend::CloudLive { .. } | SpeechBackend::CloudDeferredBatch
        )
    }

    fn is_apple(&self) -> bool {
        matches!(self.backend, SpeechBackend::AppleLocal { .. })
    }

    fn is_downloaded(&self) -> bool {
        matches!(self.backend, SpeechBackend::DownloadedLocal { .. })
    }

    fn is_local(&self) -> bool {
        matches!(
            self.backend,
            SpeechBackend::AppleLocal { .. } | SpeechBackend::DownloadedLocal { .. }
        )
    }

    fn is_file_backed(&self) -> bool {
        self.source.is_none()
    }

    fn local_job_view(&self, record_id: &str) -> Option<LocalSpeechJobView> {
        if self.is_terminal() {
            return None;
        }
        let (operation_id, engine) = match &self.backend {
            SpeechBackend::AppleLocal {
                operations,
                active_operation,
                ..
            } => (
                active_operation
                    .or_else(|| operations.keys().next().copied())
                    .unwrap_or(self.key.attempt),
                SpeechEngine::AppleSpeech.as_str(),
            ),
            SpeechBackend::DownloadedLocal { operations, .. } => (
                operations.keys().next().copied().unwrap_or(self.key.attempt),
                "downloaded",
            ),
            SpeechBackend::CloudLive { .. } | SpeechBackend::CloudDeferredBatch => return None,
        };
        Some(LocalSpeechJobView {
            operation_id,
            record_id: record_id.to_owned(),
            engine: engine.to_owned(),
        })
    }

    fn is_deferred_batch(&self) -> bool {
        matches!(self.backend, SpeechBackend::CloudDeferredBatch)
    }

    fn provider_label(&self) -> &'static str {
        match self.backend {
            SpeechBackend::AppleLocal { .. } => "apple-speech",
            SpeechBackend::DownloadedLocal { .. } => "downloaded-speech",
            SpeechBackend::CloudLive { .. } | SpeechBackend::CloudDeferredBatch => "dashscope",
        }
    }

    fn local_operations(&self) -> Option<&BTreeMap<u64, LocalSession>> {
        match &self.backend {
            SpeechBackend::AppleLocal { operations, .. }
            | SpeechBackend::DownloadedLocal { operations, .. } => Some(operations),
            SpeechBackend::CloudLive { .. } | SpeechBackend::CloudDeferredBatch => None,
        }
    }

    fn local_operations_mut(
        &mut self,
    ) -> Option<&mut BTreeMap<u64, LocalSession>> {
        match &mut self.backend {
            SpeechBackend::AppleLocal { operations, .. }
            | SpeechBackend::DownloadedLocal { operations, .. } => Some(operations),
            SpeechBackend::CloudLive { .. } | SpeechBackend::CloudDeferredBatch => None,
        }
    }

    fn reset_live_buffers(&mut self, drop_stream: bool, clear_local_pcm: bool) {
        if let SpeechBackend::CloudLive {
            stream,
            live_draft,
            peer_stream,
            peer_draft,
            ..
        } = &mut self.backend
        {
            if drop_stream {
                *stream = None;
                *peer_stream = None;
            }
            live_draft.clear();
            peer_draft.clear();
        }
        if clear_local_pcm {
            match &mut self.backend {
                SpeechBackend::AppleLocal { pcm, peer_pcm, .. } => {
                    pcm.clear();
                    peer_pcm.clear();
                }
                SpeechBackend::DownloadedLocal { pcm, peer_pcm, .. } => {
                    *pcm = Vec::new();
                    *peer_pcm = Vec::new();
                }
                SpeechBackend::CloudLive { .. } | SpeechBackend::CloudDeferredBatch => {}
            }
        }
    }

    fn set_consumed_samples(&mut self, samples: u64) {
        match &mut self.backend {
            SpeechBackend::AppleLocal {
                consumed_samples, ..
            }
            | SpeechBackend::DownloadedLocal {
                consumed_samples, ..
            } => *consumed_samples = samples,
            SpeechBackend::CloudLive { .. } | SpeechBackend::CloudDeferredBatch => {}
        }
    }

    pub(super) fn has_inflight_work(&self) -> bool {
        match &self.backend {
            SpeechBackend::CloudLive {
                stream,
                peer_stream,
                ..
            } => stream.is_some() || peer_stream.is_some(),
            SpeechBackend::CloudDeferredBatch => false,
            SpeechBackend::AppleLocal {
                operations,
                pcm,
                peer_pcm,
                ..
            }
            | SpeechBackend::DownloadedLocal {
                operations,
                pcm,
                peer_pcm,
                ..
            } => !operations.is_empty() || !pcm.is_empty() || !peer_pcm.is_empty(),
        }
    }

    fn drafts(&self) -> impl Iterator<Item = &str> {
        let (live, peer, ops): (
            Option<&str>,
            Option<&str>,
            Option<&BTreeMap<u64, LocalSession>>,
        ) = match &self.backend {
            SpeechBackend::CloudLive {
                live_draft,
                peer_draft,
                ..
            } => (
                (!live_draft.is_empty()).then_some(live_draft.as_str()),
                (!peer_draft.is_empty()).then_some(peer_draft.as_str()),
                None,
            ),
            SpeechBackend::CloudDeferredBatch => (None, None, None),
            SpeechBackend::AppleLocal { operations, .. }
            | SpeechBackend::DownloadedLocal { operations, .. } => (None, None, Some(operations)),
        };
        live.into_iter().chain(peer).chain(
            ops.into_iter()
                .flat_map(|ops| ops.values())
                .map(|op| op.draft.as_str())
                .filter(|text| !text.is_empty()),
        )
    }
}

#[derive(Default)]
pub(in crate::speech) struct ModelState {
    pub(in crate::speech) state: String,
    pub(in crate::speech) bytes: u64,
    pub(in crate::speech) message: Option<String>,
}
pub(in crate::speech) struct ModelPreparation {
    pub(in crate::speech) id: String,
    pub(in crate::speech) cancelled: bool,
}

pub(crate) struct SpeechView {
    pub session_count: usize,
    pub has_sessions: bool,
    pub caption_revision: u64,
    pub local_asr_unavailable: bool,
}

pub(crate) struct SpeechRecordStatus<'a> {
    pub has_session: bool,
    pub is_active: bool,
    pub is_active_capture: bool,
    pub draft: Option<&'a str>,
    pub captured_pcm_ms: u64,
}

pub(crate) struct SpeechSessionSummary<'a> {
    pub id: &'a String,
    pub source: Option<CaptureOrigin>,
    pub is_terminal: bool,
    pub is_cloud: bool,
    pub drafts: Vec<&'a str>,
}

pub(crate) struct SpeechState {
    wakeup: WakeupSignal,
    models_root: std::path::PathBuf,
    worker: Option<OfflineSpeechWorker>,
    worker_error: Option<String>,
    worker_started: bool,
    loaded_model_id: Option<String>,
    unloaded_model_id: Option<String>,
    preparation: Option<ModelPreparation>,
    apple_owner: Option<u64>,
    models: BTreeMap<String, ModelState>,
    sessions: BTreeMap<String, SpeechSession>,
    local_asr: local_asr::LocalAsr,
    local_asr_state: Readiness,
    local_asr_message: String,
    caption_revision: u64,
    active_vocabulary: Vec<String>,
}

impl SpeechState {
    pub fn new(root: &Path, wakeup: WakeupSignal) -> Self {
        Self {
            wakeup,
            models_root: root.join("speech-models"),
            worker: None,
            worker_error: None,
            worker_started: false,
            loaded_model_id: None,
            unloaded_model_id: None,
            preparation: None,
            apple_owner: None,
            models: BTreeMap::new(),
            sessions: BTreeMap::new(),
            local_asr: local_asr::LocalAsr::default(),
            local_asr_state: Readiness::Unavailable,
            local_asr_message: "当前宿主未提供本机语音识别".into(),
            caption_revision: 0,
            active_vocabulary: Vec::new(),
        }
    }

    pub(super) fn ensure_worker(&mut self) -> Result<&OfflineSpeechWorker, String> {
        if self.worker.is_none() && !self.worker_started {
            self.worker_started = true;
            #[cfg(feature = "offline-speech")]
            let worker = OfflineSpeechWorker::with_unload_policy(
                self.models_root.clone(),
                self.wakeup.clone(),
                || std::env::var("KOE_NO_OFFLINE_ASR_IDLE_UNLOAD").as_deref() != Ok("1"),
            );
            #[cfg(not(feature = "offline-speech"))]
            let worker = OfflineSpeechWorker::new(self.models_root.clone(), self.wakeup.clone());
            match worker {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => self.worker_error = Some(error),
            }
        }
        self.worker.as_ref().ok_or_else(|| {
            self.worker_error
                .clone()
                .unwrap_or_else(|| "本机识别不可用".into())
        })
    }

    fn sync_vocabulary(&mut self, host: &SpeechHost<'_>) {
        let terms = &host.store.state().provider.minutes_vocabulary;
        if self.active_vocabulary != *terms {
            self.active_vocabulary = terms.clone();
        }
    }

    pub(crate) fn next_timer_delay_ms(&self) -> Option<u64> {
        #[cfg(feature = "offline-speech")]
        if self
            .worker
            .as_ref()
            .is_some_and(OfflineSpeechWorker::has_pending_events)
        {
            return Some(0);
        }
        let worker_missing = self.worker.is_none();
        #[cfg(feature = "offline-speech")]
        let worker_missing = worker_missing
            || self
                .worker
                .as_ref()
                .is_some_and(|worker| !worker.is_alive());
        let needs_reap = worker_missing
            && (self.worker.is_some()
                || self.preparation.is_some()
                || self
                    .sessions
                    .values()
                    .any(|s| s.is_downloaded() && !s.is_terminal()));
        if needs_reap {
            return Some(0);
        }
        let downloaded_slots_free = self.active_downloaded_operation_count() < MAX_PENDING_WINDOWS;
        let mut best: Option<u64> = None;
        for s in self.sessions.values() {
            if !s.results.is_empty()
                || (s.saved && s.phase.is_terminal() && s.results.is_empty())
            {
                return Some(0);
            }
            if !s.is_terminal()
                && s.file_audio.is_some()
                && s.local_operations().map_or(0, BTreeMap::len) < MAX_PENDING_WINDOWS
                && !(s.is_apple() && self.apple_owner.is_some())
                && !(s.is_downloaded() && (self.preparation.is_some() || !downloaded_slots_free))
            {
                return Some(0);
            }
            match &s.backend {
                SpeechBackend::CloudLive {
                    stream,
                    peer_stream,
                    ..
                } => {
                    if stream.as_ref().is_some_and(LiveTranscription::has_pending_events)
                        || peer_stream
                            .as_ref()
                            .is_some_and(LiveTranscription::has_pending_events)
                    {
                        return Some(0);
                    }
                }
                SpeechBackend::AppleLocal {
                    operations,
                    pcm,
                    peer_pcm,
                    ..
                } => {
                    if !s.is_terminal()
                        && self.apple_owner.is_none()
                        && (!pcm.is_empty() || !peer_pcm.is_empty())
                    {
                        return Some(0);
                    }
                    for op in operations.values() {
                        let rem = LOCAL_SESSION_TIMEOUT_MS.saturating_sub(op.elapsed_ms);
                        best = Some(best.map_or(rem, |cur| cur.min(rem)));
                    }
                }
                SpeechBackend::DownloadedLocal { pcm, peer_pcm, .. } => {
                    if !s.is_terminal()
                        && downloaded_slots_free
                        && (pcm.len() >= WINDOW_SAMPLES
                            || peer_pcm.len() >= WINDOW_SAMPLES
                            || (s.phase == SpeechPhase::Draining
                                && (!pcm.is_empty() || !peer_pcm.is_empty())))
                        && !s.results.iter().any(|e| matches!(e, LiveEvent::Failed(_)))
                    {
                        return Some(0);
                    }
                }
                SpeechBackend::CloudDeferredBatch => {}
            }
        }
        best
    }

    pub(crate) fn view(&self) -> SpeechView {
        SpeechView {
            session_count: self.sessions.len(),
            has_sessions: !self.sessions.is_empty(),
            caption_revision: self.caption_revision,
            local_asr_unavailable: self.local_asr_state == Readiness::Unavailable,
        }
    }

    pub(crate) fn record_status(&self, id: &str) -> SpeechRecordStatus<'_> {
        let session = self.sessions.get(id);
        SpeechRecordStatus {
            has_session: session.is_some(),
            is_active: session.is_some_and(|s| !s.is_terminal()),
            is_active_capture: session
                .is_some_and(|s| !s.is_terminal() && s.capture_source().is_some()),
            draft: session.and_then(|s| s.drafts().next()),
            captured_pcm_ms: session.map_or(0, |s| s.captured_pcm_bytes / 32),
        }
    }

    pub(crate) fn mark_saved(&mut self, id: &str, only_if_unsaved: bool) -> bool {
        if let Some(session) = self.sessions.get_mut(id) {
            if !only_if_unsaved || !session.saved {
                session.saved = true;
                return true;
            }
        }
        false
    }

    pub(crate) fn session_ids(&self) -> impl Iterator<Item = &str> {
        self.sessions.keys().map(String::as_str)
    }

    pub(crate) fn hash_session_ids(&self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.sessions.len().hash(h);
        for id in self.sessions.keys() {
            id.len().hash(h);
            h.write(id.as_bytes());
        }
    }

    pub(crate) fn hash_session_summaries(&self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.sessions.len().hash(h);
        for (id, s) in &self.sessions {
            id.len().hash(h);
            h.write(id.as_bytes());
            s.capture_source().map(|src| src as u8).hash(h);
            s.is_terminal().hash(h);
            let mut count = 0usize;
            for draft in s.drafts() {
                count += 1;
                draft.len().hash(h);
                h.write(draft.as_bytes());
            }
            count.hash(h);
        }
    }

    pub(crate) fn session_summaries(&self) -> Vec<SpeechSessionSummary<'_>> {
        self.sessions
            .iter()
            .map(|(id, s)| SpeechSessionSummary {
                id,
                source: s.capture_source(),
                is_terminal: s.is_terminal(),
                is_cloud: s.is_cloud(),
                drafts: s.drafts().collect(),
            })
            .collect()
    }

    pub(crate) fn projection_fingerprint(&self) -> Vec<SpeechSessionFingerprint> {
        self.sessions
            .iter()
            .map(|(id, s)| SpeechSessionFingerprint {
                id: id.clone(),
                source: s.capture_source().map(|source| source as u8),
                terminal: s.is_terminal(),
                deferred_batch: s.is_deferred_batch(),
                draining: s.is_draining(),
                drafts: s.drafts().map(str::to_owned).collect(),
            })
            .collect()
    }

    pub(crate) fn active_local_speech_jobs(&self) -> Vec<LocalSpeechJobView> {
        self.sessions
            .iter()
            .filter_map(|(record_id, session)| session.local_job_view(record_id))
            .collect()
    }

    fn model_available(&self, id: &str) -> bool {
        self.loaded_model_id.as_deref() == Some(id) || self.unloaded_model_id.as_deref() == Some(id)
    }

    pub(crate) fn speech_ready(
        &self,
        engine: &SpeechEngine,
        cloud_configured: bool,
        for_file: bool,
    ) -> bool {
        let ready = match engine {
            SpeechEngine::AppleSpeech => self.local_asr_state == Readiness::Ready,
            SpeechEngine::Downloaded(id) => self.model_available(id),
            SpeechEngine::Cloud => cloud_configured,
        };
        if !for_file {
            return ready;
        }
        if !ready || self.has_active_file_speech_session() {
            return false;
        }
        match engine {
            SpeechEngine::AppleSpeech => {
                self.apple_owner.is_none()
                    && !self
                        .sessions
                        .values()
                        .any(|s| !s.is_terminal() && s.is_apple())
            }
            SpeechEngine::Downloaded(_) => !self.is_downloaded_speech_busy(),
            SpeechEngine::Cloud => false,
        }
    }

    pub(crate) fn start_file_speech_tracks(
        &mut self,
        host: &mut SpeechHost<'_>,
        id: &str,
        mut tracks: Vec<FileSpeechTrack>,
    ) -> Result<(), String> {
        self.sync_vocabulary(host);
        if tracks.is_empty() {
            return Err("没有可转写的音频轨".into());
        }
        if !self.sessions.contains_key(id) {
            let engine = record_speech_engine(host.store, id);
            if !self.speech_ready(&engine, host.cloud_configured, true) {
                return Err(self.local_file_speech_rejection(&engine));
            }
        }
        let multi_track = tracks.len() > 1;
        let track_energy = tracks
            .iter()
            .filter_map(|track| {
                Some(SpeakerEnergy::new(
                    track.speaker.as_deref()?,
                    track.offset_ms,
                    &track.pcm,
                ))
            })
            .collect();
        let first = tracks.remove(0);
        let offset = if multi_track || first.speaker.is_some() || first.offset_ms > 0 {
            0
        } else if host
            .store
            .record_header(id)
            .is_some_and(|h| h.segment_count() > 0)
        {
            host.store
                .try_record(id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "记录不存在".to_string())?
                .aggregate
                .spine
                .max_end_ms()
        } else {
            0
        };
        self.ensure_speech_session(host, id, None)?;
        if let Some(s) = self.sessions.get_mut(id) {
            s.saved = true;
            let skip = (offset as usize).saturating_mul(32).min(first.pcm.len());
            s.file_audio = Some(first.pcm[skip..].to_vec().into());
            s.active_speaker = first.speaker;
            s.track_base_offset_ms = first.offset_ms;
            s.queued_file_tracks = tracks.into();
            s.track_energy = track_energy;
            s.collected_finals.clear();
            s.set_consumed_samples(offset.saturating_mul(16));
            s.captured_pcm_bytes = offset.saturating_mul(32);
        }
        self.drive_speech_files(host);
        Ok(())
    }

    pub(crate) fn feed_speech(
        &mut self,
        host: &mut SpeechHost<'_>,
        id: &str,
        pcm16: &[u8],
        source: Option<CaptureOrigin>,
    ) -> Result<(), String> {
        self.feed_speech_lane(host, id, None, 0, pcm16, source)
    }

    pub(crate) fn feed_dual_lane_speech(
        &mut self,
        host: &mut SpeechHost<'_>,
        id: &str,
        lane: &str,
        offset_ms: u64,
        pcm16: &[u8],
        source: Option<CaptureOrigin>,
    ) -> Result<(), String> {
        self.feed_speech_lane(host, id, Some(lane), offset_ms, pcm16, source)
    }

    fn feed_speech_lane(
        &mut self,
        host: &mut SpeechHost<'_>,
        id: &str,
        dual_lane: Option<&str>,
        lane_offset_ms: u64,
        pcm16: &[u8],
        source: Option<CaptureOrigin>,
    ) -> Result<(), String> {
        self.sync_vocabulary(host);
        if let Err(error) = self.ensure_speech_session(host, id, source) {
            *host.notice = Some(error);
            return Ok(());
        }
        let Some(mut session) = self.sessions.remove(id) else {
            return Ok(());
        };
        if let Some(lane) = dual_lane {
            session
                .live_dual
                .get_or_insert_with(LiveDualLaneBleed::new)
                .append_lane_pcm(lane, lane_offset_ms, pcm16);
            session
                .active_speaker
                .get_or_insert_with(|| MIC_SPEAKER_LABEL.to_owned());
        }
        let is_system_lane = dual_lane == Some("system");
        if !is_system_lane {
            session.captured_pcm_bytes = session
                .captured_pcm_bytes
                .saturating_add(pcm16.len() as u64);
        }
        if session.phase == SpeechPhase::Accepting {
            let downloaded = session.is_downloaded();
            let is_dual = session.live_dual.is_some();
            match &mut session.backend {
                SpeechBackend::CloudLive {
                    stream,
                    live_draft,
                    peer_stream,
                    peer_draft,
                    peer_started,
                    primary_finished,
                    peer_finished,
                    primary_base_offset_ms,
                    peer_base_offset_ms,
                } => {
                    if is_system_lane {
                        if peer_stream.is_none()
                            && !*peer_started
                            && !host.replay_mode
                            && host.cloud_configured
                            && host.upload_blocked.is_none()
                        {
                            *peer_started = true;
                            *peer_base_offset_ms = Some(lane_offset_ms);
                            *peer_finished = false;
                            match self.start_cloud_live_stream(host) {
                                Ok(live) => *peer_stream = Some(live),
                                Err(_) => {
                                    peer_draft.clear();
                                    *peer_finished = true;
                                }
                            }
                        }
                        if let Some(active) = peer_stream.as_mut() {
                            let peer_offset = peer_base_offset_ms.unwrap_or(0);
                            for chunk in pcm16.chunks(64 * 1024) {
                                if active.push_audio(chunk.to_vec()).is_err() {
                                    for ev in active.poll() {
                                        let _ = live::push_cloud_live_event(
                                            ev,
                                            true,
                                            is_dual,
                                            peer_offset,
                                            peer_draft,
                                            peer_finished,
                                            *primary_finished,
                                            *peer_started,
                                            &mut session.results,
                                        );
                                    }
                                    peer_draft.clear();
                                    *peer_stream = None;
                                    *peer_finished = true;
                                    if *primary_finished
                                        && !session.results.iter().any(|e| {
                                            matches!(e, LiveEvent::Finished | LiveEvent::Failed(_))
                                        })
                                    {
                                        session.results.push_back(LiveEvent::Finished);
                                    }
                                    break;
                                }
                            }
                        }
                    } else if let Some(active) = stream.as_mut() {
                        if dual_lane.is_some() {
                            primary_base_offset_ms.get_or_insert(lane_offset_ms);
                        }
                        let primary_offset = primary_base_offset_ms.unwrap_or(0);
                        for chunk in pcm16.chunks(64 * 1024) {
                            if let Err(error) = active.push_audio(chunk.to_vec()) {
                                for ev in active.poll() {
                                    let _ = live::push_cloud_live_event(
                                        ev,
                                        false,
                                        is_dual,
                                        primary_offset,
                                        live_draft,
                                        primary_finished,
                                        *peer_finished,
                                        *peer_started,
                                        &mut session.results,
                                    );
                                }
                                session.results.push_back(LiveEvent::Failed(error));
                                *stream = None;
                                *primary_finished = true;
                                break;
                            }
                        }
                    }
                }
                SpeechBackend::CloudDeferredBatch => {}
                SpeechBackend::AppleLocal {
                    pcm,
                    consumed_samples,
                    peer_pcm,
                    peer_consumed_samples,
                    primary_offset_initialized,
                    peer_offset_initialized,
                    peer_disabled,
                    ..
                }
                | SpeechBackend::DownloadedLocal {
                    pcm,
                    consumed_samples,
                    peer_pcm,
                    peer_consumed_samples,
                    primary_offset_initialized,
                    peer_offset_initialized,
                    peer_disabled,
                    ..
                } => {
                    if !(is_system_lane && *peer_disabled)
                        && !session
                            .results
                            .iter()
                            .any(|e| matches!(e, LiveEvent::Failed(_)))
                    {
                        let queued_other = self.queued_downloaded_samples();
                        let session_samples = pcm.len().saturating_add(peer_pcm.len());
                        if downloaded
                            && queued_other
                                .saturating_add(session_samples)
                                .saturating_add(pcm16.len() / 2)
                                > MAX_PENDING_WINDOWS * WINDOW_SAMPLES
                        {
                            if is_system_lane {
                                *peer_disabled = true;
                                peer_pcm.clear();
                            } else {
                                session
                                    .results
                                    .push_back(LiveEvent::Failed(LOCAL_PCM_BACKLOG_FULL.into()));
                            }
                        } else {
                            if dual_lane.is_some() {
                                if is_system_lane && !*peer_offset_initialized {
                                    *peer_consumed_samples = lane_offset_ms.saturating_mul(16);
                                    *peer_offset_initialized = true;
                                } else if !is_system_lane && !*primary_offset_initialized {
                                    *consumed_samples = lane_offset_ms.saturating_mul(16);
                                    *primary_offset_initialized = true;
                                }
                            }
                            let target = if is_system_lane { peer_pcm } else { pcm };
                            target.extend(
                                pcm16
                                    .as_chunks::<2>()
                                    .0
                                    .iter()
                                    .copied()
                                    .map(i16::from_le_bytes),
                            );
                            if let Err(error) =
                                self.flush_speech_window(host.job_seq, &mut session, false)
                            {
                                session.results.push_back(LiveEvent::Failed(error));
                            }
                        }
                    }
                }
            }
        }
        self.sessions.insert(id.into(), session);
        Ok(())
    }

    fn start_cloud_live_stream(&self, host: &SpeechHost<'_>) -> Result<LiveTranscription, String> {
        let cfg = host.store.state().provider;
        let asr_model = if cfg.asr_model.trim().is_empty() {
            DEFAULT_ASR_MODEL.to_string()
        } else {
            cfg.asr_model.clone()
        };
        LiveTranscription::start_with_wakeup(
            ProviderConfig::new(
                cfg.asr_endpoint.clone(),
                asr_model,
                host.asr_key.to_owned(),
            )
            .with_vocabulary(&cfg.minutes_vocabulary),
            self.wakeup.clone(),
        )
    }

    pub(crate) fn finish_speech(&mut self, host: &mut SpeechHost<'_>, id: &str) {
        self.sync_vocabulary(host);
        if let Some(mut s) = self.sessions.remove(id) {
            if !s.phase.is_terminal() {
                if s.is_deferred_batch() {
                    s.phase = SpeechPhase::DeferredReady;
                } else {
                    s.phase = SpeechPhase::Draining;
                    let is_dual = s.live_dual.is_some();
                    match &mut s.backend {
                        SpeechBackend::CloudLive {
                            stream,
                            live_draft,
                            peer_stream,
                            peer_draft,
                            peer_started,
                            primary_finished,
                            peer_finished,
                            primary_base_offset_ms,
                            peer_base_offset_ms,
                        } => {
                            let primary_offset = primary_base_offset_ms.unwrap_or(0);
                            let peer_offset = peer_base_offset_ms.unwrap_or(0);
                            if let Some(active) = stream.as_mut() {
                                if !*primary_finished {
                                    for ev in active.poll() {
                                        let _ = live::push_cloud_live_event(
                                            ev,
                                            false,
                                            is_dual,
                                            primary_offset,
                                            live_draft,
                                            primary_finished,
                                            *peer_finished,
                                            *peer_started,
                                            &mut s.results,
                                        );
                                    }
                                }
                                if *primary_finished {
                                    *stream = None;
                                } else if let Err(error) = active.finish() {
                                    for ev in active.poll() {
                                        let _ = live::push_cloud_live_event(
                                            ev,
                                            false,
                                            is_dual,
                                            primary_offset,
                                            live_draft,
                                            primary_finished,
                                            *peer_finished,
                                            *peer_started,
                                            &mut s.results,
                                        );
                                    }
                                    if !s.results.iter().any(|event| {
                                        matches!(event, LiveEvent::Finished | LiveEvent::Failed(_))
                                    }) {
                                        s.results.push_back(LiveEvent::Failed(error));
                                    }
                                }
                            } else {
                                *primary_finished = true;
                            }
                            if let Some(peer) = peer_stream.as_mut() {
                                let mut drop_peer = false;
                                for ev in peer.poll() {
                                    let (_, peer_failed) = live::push_cloud_live_event(
                                        ev,
                                        true,
                                        is_dual,
                                        peer_offset,
                                        peer_draft,
                                        peer_finished,
                                        *primary_finished,
                                        *peer_started,
                                        &mut s.results,
                                    );
                                    if peer_failed {
                                        drop_peer = true;
                                        break;
                                    }
                                }
                                if drop_peer || *peer_finished {
                                    *peer_stream = None;
                                } else if peer.finish().is_err() {
                                    for ev in peer.poll() {
                                        let _ = live::push_cloud_live_event(
                                            ev,
                                            true,
                                            is_dual,
                                            peer_offset,
                                            peer_draft,
                                            peer_finished,
                                            *primary_finished,
                                            *peer_started,
                                            &mut s.results,
                                        );
                                    }
                                    peer_draft.clear();
                                    *peer_stream = None;
                                    *peer_finished = true;
                                }
                            } else {
                                *peer_finished = true;
                            }
                            if *primary_finished && *peer_finished {
                                *stream = None;
                                *peer_stream = None;
                                if !s.results.iter().any(|event| {
                                    matches!(event, LiveEvent::Finished | LiveEvent::Failed(_))
                                }) {
                                    s.results.push_back(LiveEvent::Finished);
                                }
                            }
                        }
                        _ => {
                            if let Err(error) =
                                self.flush_speech_window(host.job_seq, &mut s, true)
                            {
                                s.results.push_back(LiveEvent::Failed(error));
                            }
                        }
                    }
                    if !s.has_inflight_work()
                        && !s.phase.is_terminal()
                        && !s
                            .results
                            .iter()
                            .any(|e| matches!(e, LiveEvent::Finished | LiveEvent::Failed(_)))
                    {
                        if Self::advance_queued_file_track(&mut s) {
                            self.sessions.insert(id.into(), s);
                            self.drive_speech_files(host);
                            return;
                        }
                        s.results.push_back(LiveEvent::Finished);
                    }
                }
            }
            self.sessions.insert(id.into(), s);
        }
    }

    pub(crate) fn poll_timers(&mut self, host: &mut SpeechHost<'_>, elapsed_ms: u64) -> bool {
        self.sync_vocabulary(host);
        self.tick_local_asr(elapsed_ms);
        self.poll_offline_speech(host)
            | self.reap_stopped_downloaded_worker()
            | self.drive_downloaded_speech(host.job_seq)
            | self.drive_speech_files(host)
            | self.drive_apple_speech(host.job_seq)
    }

    #[cfg(all(test, feature = "offline-speech"))]
    pub(crate) fn test_drive_speech_files(&mut self, host: &mut SpeechHost<'_>) -> bool {
        self.drive_speech_files(host)
    }

    fn has_active_file_speech_session(&self) -> bool {
        self.sessions
            .values()
            .any(|s| !s.is_terminal() && s.is_local() && s.is_file_backed())
    }

    fn downloaded_worker_outstanding(&self) -> usize {
        self.worker
            .as_ref()
            .map_or(0, OfflineSpeechWorker::outstanding)
    }

    pub(super) fn tracked_downloaded_operation_count(&self) -> usize {
        self.sessions
            .values()
            .filter(|s| s.is_downloaded())
            .map(|s| s.local_operations().map_or(0, BTreeMap::len))
            .sum()
    }

    fn active_downloaded_operation_count(&self) -> usize {
        self.tracked_downloaded_operation_count()
            .max(self.downloaded_worker_outstanding())
    }

    fn is_downloaded_speech_busy(&self) -> bool {
        self.preparation.is_some()
            || self.active_downloaded_operation_count() > 0
            || self
                .sessions
                .values()
                .any(|s| !s.is_terminal() && s.is_downloaded())
    }

    fn local_file_speech_rejection(&self, engine: &SpeechEngine) -> String {
        match engine {
            SpeechEngine::AppleSpeech if self.local_asr_state == Readiness::Unavailable => format!(
                "本机语音识别不可用：{}；原始录音已保留",
                self.local_asr_message
            ),
            SpeechEngine::AppleSpeech if self.local_asr_state == Readiness::Preparing => {
                "本机语音识别正在准备中，请稍后重试".into()
            }
            SpeechEngine::Downloaded(id) if !self.model_available(id) => {
                "请先准备选中的本机语音模型；原始录音已保留".into()
            }
            _ => "已有本机转写正在处理，请稍后重试".into(),
        }
    }

    #[cfg(all(test, feature = "offline-speech"))]
    pub(crate) fn mark_downloaded_model_ready_for_test(&mut self, model_id: &str) {
        self.loaded_model_id = Some(model_id.to_owned());
        self.preparation = None;
        self.models.insert(
            model_id.to_owned(),
            ModelState {
                state: "ready".into(),
                bytes: 1,
                message: None,
            },
        );
    }

    #[cfg(all(test, feature = "offline-speech"))]
    pub(crate) fn drain_offline_worker_slots_for_test(&mut self) -> usize {
        self.worker
            .as_ref()
            .map_or(0, |worker| worker.poll().len())
    }

    fn ensure_speech_session(
        &mut self,
        host: &mut SpeechHost<'_>,
        id: &str,
        source: Option<CaptureOrigin>,
    ) -> Result<(), String> {
        if self.sessions.contains_key(id) {
            return Ok(());
        }
        if host.store.requires_reopen() {
            return Err("工作区保存结果尚未确认，请重新打开 Koe".into());
        }
        let engine = record_speech_engine(host.store, id);
        if engine == SpeechEngine::AppleSpeech && self.local_asr_state == Readiness::Unavailable {
            return Err(format!(
                "本机语音识别不可用：{}；原始录音已保留",
                self.local_asr_message
            ));
        }
        if matches!(&engine, SpeechEngine::Downloaded(id) if !self.model_available(id)) {
            return Err("请先准备选中的本机语音模型；原始录音已保留".into());
        }
        let cloud_configured = host.cloud_configured;
        let blocked = (engine == SpeechEngine::Cloud)
            .then_some(host.upload_blocked)
            .flatten();
        let is_non_realtime_cloud = engine == SpeechEngine::Cloud
            && blocked.is_none()
            && cloud_configured
            && !host.store.state().provider.is_realtime_cloud_asr();
        if is_non_realtime_cloud {
            host.store
                .transact_record(id, |w| w.bind_speech_engine(id, engine))
                .map_err(|e| e.to_string())?;
            let session = SpeechSession {
                key: RequestKey {
                    record_id: id.into(),
                    attempt: 0,
                    input_revision: 0,
                },
                backend: SpeechBackend::CloudDeferredBatch,
                phase: SpeechPhase::Accepting,
                source,
                file_audio: None,
                active_speaker: None,
                track_base_offset_ms: 0,
                queued_file_tracks: VecDeque::new(),
                track_energy: Vec::new(),
                live_dual: None,
                collected_finals: Vec::new(),
                results: VecDeque::new(),
                saved: false,
                captured_pcm_bytes: 0,
            };
            self.sessions.insert(id.into(), session);
            return Ok(());
        }
        let key = host
            .store
            .transact_record(id, |w| {
                w.bind_speech_engine(id, engine.clone())?;
                w.begin_analysis(id, AnalysisStage::Transcribing)
            })
            .map_err(|e| e.to_string())?;
        let mut results = VecDeque::new();
        let backend = match engine {
            SpeechEngine::Cloud => {
                let mut stream = None;
                if let Some(error) = blocked {
                    results.push_back(LiveEvent::Failed(error.to_owned()));
                } else if !cloud_configured {
                    results.push_back(LiveEvent::Failed(
                        "请先配置云端语音凭据；原始录音已保留".into(),
                    ));
                } else if !host.replay_mode {
                    match self.start_cloud_live_stream(host) {
                        Ok(live) => stream = Some(live),
                        Err(e) => results.push_back(LiveEvent::Failed(e)),
                    }
                }
                SpeechBackend::CloudLive {
                    stream,
                    live_draft: String::new(),
                    peer_stream: None,
                    peer_draft: String::new(),
                    peer_started: false,
                    primary_finished: false,
                    peer_finished: true,
                    primary_base_offset_ms: None,
                    peer_base_offset_ms: None,
                }
            }
            SpeechEngine::AppleSpeech => SpeechBackend::AppleLocal {
                operations: BTreeMap::new(),
                active_operation: None,
                active_is_peer: false,
                pcm: Vec::new(),
                consumed_samples: 0,
                peer_pcm: Vec::new(),
                peer_consumed_samples: 0,
                primary_offset_initialized: false,
                peer_offset_initialized: false,
                peer_disabled: false,
            },
            SpeechEngine::Downloaded(_) => SpeechBackend::DownloadedLocal {
                operations: BTreeMap::new(),
                pcm: Vec::new(),
                consumed_samples: 0,
                peer_pcm: Vec::new(),
                peer_consumed_samples: 0,
                primary_offset_initialized: false,
                peer_offset_initialized: false,
                peer_disabled: false,
            },
        };
        let session = SpeechSession {
            key,
            backend,
            phase: SpeechPhase::Accepting,
            source,
            file_audio: None,
            active_speaker: None,
            track_base_offset_ms: 0,
            queued_file_tracks: VecDeque::new(),
            track_energy: Vec::new(),
            live_dual: None,
            collected_finals: Vec::new(),
            results,
            saved: false,
            captured_pcm_bytes: 0,
        };
        self.sessions.insert(id.into(), session);
        Ok(())
    }

    fn advance_queued_file_track(session: &mut SpeechSession) -> bool {
        let Some(next) = session.queued_file_tracks.pop_front() else {
            return false;
        };
        session.active_speaker = next.speaker;
        session.track_base_offset_ms = next.offset_ms;
        session.file_audio = Some(next.pcm.into());
        session.set_consumed_samples(0);
        session.phase = SpeechPhase::Accepting;
        true
    }

    pub(super) fn drive_speech_files(&mut self, host: &mut SpeechHost<'_>) -> bool {
        let ids: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, s)| {
                !s.is_terminal()
                    && s.file_audio.is_some()
                    && s.local_operations().map_or(0, BTreeMap::len) < MAX_PENDING_WINDOWS
            })
            .map(|(id, _)| id.clone())
            .collect();
        let mut changed = false;
        for id in ids {
            let Some((is_apple, is_downloaded)) = self
                .sessions
                .get(&id)
                .map(|s| (s.is_apple(), s.is_downloaded()))
            else {
                continue;
            };
            if is_apple && self.apple_owner.is_some() {
                continue;
            }
            if is_downloaded
                && (self.preparation.is_some()
                    || self.active_downloaded_operation_count() >= MAX_PENDING_WINDOWS)
            {
                continue;
            }
            let Some((chunk, finished)) = (|| {
                let s = self.sessions.get_mut(&id)?;
                let audio = s.file_audio.as_mut()?;
                let n = audio.len().min(WINDOW_SAMPLES * 2);
                let chunk: Vec<u8> = audio.drain(..n).collect();
                let finished = audio.is_empty();
                if finished {
                    s.file_audio = None;
                }
                Some((chunk, finished))
            })() else {
                continue;
            };
            changed = true;
            if let Err(error) = self.feed_speech(host, &id, &chunk, None) {
                *host.error_out = Some(error);
            }
            if finished {
                self.finish_speech(host, &id);
            }
        }
        changed
    }

    fn queued_downloaded_samples(&self) -> usize {
        self.sessions
            .values()
            .filter_map(|session| match &session.backend {
                SpeechBackend::DownloadedLocal { pcm, peer_pcm, .. } => {
                    Some(pcm.len().saturating_add(peer_pcm.len()))
                }
                _ => None,
            })
            .sum()
    }

    pub(super) fn flush_speech_window(
        &mut self,
        job_seq: &mut JobSequence,
        s: &mut SpeechSession,
        finish: bool,
    ) -> Result<(), String> {
        if matches!(s.backend, SpeechBackend::DownloadedLocal { .. }) {
            let _ = self.ensure_worker()?;
        }
        let primary_speaker = s.active_speaker.clone();
        match &mut s.backend {
            SpeechBackend::AppleLocal {
                operations,
                active_operation,
                active_is_peer,
                pcm,
                consumed_samples,
                peer_pcm,
                peer_consumed_samples,
                peer_disabled,
                ..
            } => {
                if *peer_disabled {
                    peer_pcm.clear();
                }
                if pcm.len().saturating_add(peer_pcm.len()) > WINDOW_SAMPLES * MAX_PENDING_WINDOWS {
                    return Err(LOCAL_PCM_BACKLOG_FULL.into());
                }
                if active_operation.is_none() && self.apple_owner.is_some() {
                    return Ok(());
                }
                if active_operation.is_none() && (!pcm.is_empty() || !peer_pcm.is_empty()) {
                    let use_peer = !*peer_disabled
                        && (pcm.is_empty()
                            || (!peer_pcm.is_empty() && *peer_consumed_samples < *consumed_samples));
                    let consumed = if use_peer {
                        *peer_consumed_samples
                    } else {
                        *consumed_samples
                    };
                    let speaker = if use_peer {
                        Some(SYSTEM_SPEAKER_LABEL.to_owned())
                    } else {
                        primary_speaker
                    };
                    let op = job_seq.alloc();
                    self.local_asr.start(op);
                    self.apple_owner = Some(op);
                    operations.insert(
                        op,
                        LocalSession {
                            operation_id: op,
                            phase: LocalPhase::Active,
                            draft: String::new(),
                            elapsed_ms: 0,
                            offset_ms: consumed / 16,
                            duration_ms: 0,
                            speaker,
                        },
                    );
                    *active_operation = Some(op);
                    *active_is_peer = use_peer;
                }
                if let Some(op) = *active_operation {
                    let Some(offset) = operations.get(&op).map(|o| o.offset_ms) else {
                        *active_operation = None;
                        return Ok(());
                    };
                    let (buf, consumed) = if *active_is_peer {
                        (peer_pcm, peer_consumed_samples)
                    } else {
                        (pcm, consumed_samples)
                    };
                    let current = (*consumed / 16 - offset) as usize * 16;
                    let n = buf.len().min(WINDOW_SAMPLES.saturating_sub(current));
                    let bytes: Vec<u8> = buf.drain(..n).flat_map(i16::to_le_bytes).collect();
                    if let Err(error) = self.local_asr.audio(op, &bytes) {
                        if *active_is_peer {
                            operations.remove(&op);
                            if self.apple_owner == Some(op) {
                                self.apple_owner = None;
                            }
                            self.local_asr.cancel(op);
                            *active_operation = None;
                            *peer_disabled = true;
                            buf.clear();
                            return Ok(());
                        }
                        return Err(error);
                    }
                    *consumed += bytes.len() as u64 / 2;
                    if let Some(entry) = operations.get_mut(&op) {
                        entry.duration_ms = *consumed / 16 - offset;
                    }
                    if finish || current + n == WINDOW_SAMPLES {
                        self.local_asr.finish(op);
                        *active_operation = None;
                        if let Some(entry) = operations.get_mut(&op) {
                            entry.phase = LocalPhase::Finishing;
                        }
                    }
                }
            }
            SpeechBackend::DownloadedLocal {
                operations,
                pcm,
                consumed_samples,
                peer_pcm,
                peer_consumed_samples,
                peer_disabled,
                ..
            } => {
                if *peer_disabled {
                    peer_pcm.clear();
                }
                let other_tracked_ops = self.tracked_downloaded_operation_count();
                let worker = self.worker.as_ref().ok_or("本机识别不可用")?;
                let vocab = &self.active_vocabulary;
                let mut flush_lane = |buf: &mut Vec<i16>,
                                      consumed: &mut u64,
                                      speaker: Option<String>|
                 -> Result<(), String> {
                    while buf.len() >= WINDOW_SAMPLES || (finish && !buf.is_empty()) {
                        let occupied = (other_tracked_ops + operations.len())
                            .max(worker.outstanding());
                        if occupied >= MAX_PENDING_WINDOWS {
                            break;
                        }
                        let n = buf.len().min(WINDOW_SAMPLES);
                        let window = if n == buf.len() {
                            std::mem::take(buf)
                        } else {
                            buf.drain(..n).collect()
                        };
                        let op = job_seq.alloc();
                        worker.transcribe_with_vocabulary(op, window, vocab.clone())?;
                        operations.insert(
                            op,
                            LocalSession {
                                operation_id: op,
                                phase: LocalPhase::Finishing,
                                draft: String::new(),
                                elapsed_ms: 0,
                                offset_ms: *consumed / 16,
                                duration_ms: n as u64 / 16,
                                speaker: speaker.clone(),
                            },
                        );
                        *consumed += n as u64;
                    }
                    if buf.capacity() > buf.len().saturating_mul(2) {
                        buf.shrink_to_fit();
                    }
                    Ok(())
                };
                flush_lane(pcm, consumed_samples, primary_speaker)?;
                if !*peer_disabled
                    && flush_lane(
                        peer_pcm,
                        peer_consumed_samples,
                        Some(SYSTEM_SPEAKER_LABEL.to_owned()),
                    )
                    .is_err()
                {
                    *peer_disabled = true;
                    peer_pcm.clear();
                }
            }
            SpeechBackend::CloudLive { .. } | SpeechBackend::CloudDeferredBatch => {}
        }
        Ok(())
    }

    fn reap_stopped_downloaded_worker(&mut self) -> bool {
        let worker_missing = self.worker.is_none();
        #[cfg(feature = "offline-speech")]
        let worker_missing = worker_missing
            || self
                .worker
                .as_ref()
                .is_some_and(|worker| !worker.is_alive());
        // A live CPU worker only reports completion, not per-window progress.
        if !worker_missing {
            return false;
        }
        let preparing = self.preparation.is_some();
        if self.worker.is_none()
            && !preparing
            && !self
                .sessions
                .values()
                .any(|s| s.is_downloaded() && !s.is_terminal())
        {
            return false;
        }

        let error = "本机识别工作线程已停止，请重新打开 Koe，音频已保留";
        let mut changed = self.worker.take().is_some() || preparing;
        self.worker_error = Some(error.into());
        self.loaded_model_id = None;
        self.unloaded_model_id = None;
        self.preparation = None;
        for model in self
            .models
            .values_mut()
            .filter(|m| matches!(m.state.as_str(), "ready" | "preparing"))
        {
            model.state = "failed".into();
            model.message = Some(error.into());
        }
        for s in self
            .sessions
            .values_mut()
            .filter(|s| s.is_downloaded() && !s.is_terminal())
        {
            if let Some(ops) = s.local_operations_mut() {
                ops.clear();
            }
            s.reset_live_buffers(true, true);
            if !s
                .results
                .iter()
                .any(|e| matches!(e, LiveEvent::Finished | LiveEvent::Failed(_)))
            {
                s.results.push_back(LiveEvent::Failed(error.into()));
                changed = true;
            }
        }
        changed
    }

    pub(super) fn drive_downloaded_speech(&mut self, job_seq: &mut JobSequence) -> bool {
        let mut changed = false;
        while self.active_downloaded_operation_count() < MAX_PENDING_WINDOWS {
            let Some((id, mut s)) = (|| {
                let id = self
                    .sessions
                    .iter()
                    .filter(|(_, s)| {
                        !s.is_terminal()
                            && matches!(&s.backend, SpeechBackend::DownloadedLocal { pcm, peer_pcm, .. }
                                if pcm.len() >= WINDOW_SAMPLES
                                    || peer_pcm.len() >= WINDOW_SAMPLES
                                    || (s.phase == SpeechPhase::Draining && (!pcm.is_empty() || !peer_pcm.is_empty())))
                            && !s.results.iter().any(|e| matches!(e, LiveEvent::Failed(_)))
                    })
                    .min_by_key(|(_, s)| s.key.attempt)
                    .map(|(id, _)| id.clone())?;
                self.sessions.remove_entry(&id)
            })() else {
                break;
            };
            let finish = s.phase == SpeechPhase::Draining;
            if let Err(error) = self.flush_speech_window(job_seq, &mut s, finish) {
                s.results.push_back(LiveEvent::Failed(error));
            }
            self.sessions.insert(id, s);
            changed = true;
        }
        changed
    }

    #[cfg(test)]
    pub(crate) fn test_sessions(&self) -> &BTreeMap<String, SpeechSession> {
        &self.sessions
    }

    #[cfg(test)]
    pub(crate) fn test_sessions_mut(&mut self) -> &mut BTreeMap<String, SpeechSession> {
        &mut self.sessions
    }
}

pub(crate) fn record_speech_engine(store: &ProductStore, id: &str) -> SpeechEngine {
    let configured = &store.state().provider.speech_engine;
    store.record_header(id).map_or_else(
        || configured.clone(),
        |header| record_effective_speech_engine(header, configured).clone(),
    )
}

pub(crate) fn record_effective_speech_engine<'a>(
    header: &'a RecordHeader,
    configured_engine: &'a SpeechEngine,
) -> &'a SpeechEngine {
    if header.is_transcription_interrupted() || header.next_track_window_ms().is_some() {
        header.effective_speech_engine(configured_engine)
    } else {
        configured_engine
    }
}
