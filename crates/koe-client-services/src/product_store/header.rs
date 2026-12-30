use std::collections::BTreeSet;

use koe_engine::dji::import::LiveRecordingWindow;
use koe_engine::domain::{MeetingMinutes, SegmentId};
use koe_engine::product::{
    AllDaySegment, AnalysisStage, AnalysisState, CaptureLaneRecord, ProductError, ProductRecord,
    RecordMode, RecordOrigin, RecordRetention, RequestKey, SpeechEngine, MAX_PROJECT_NAME_CHARS,
};

pub(super) const MAX_PREVIEW_CHARS: usize = 200;

pub(super) fn preview_text(text: &str) -> &str {
    match text.char_indices().nth(MAX_PREVIEW_CHARS) {
        Some((idx, _)) => &text[..idx],
        None => text,
    }
}

pub(super) struct PersistedRecordHeader {
    pub(super) id: String,
    pub(super) file_id: u32,
    pub(super) created_at_epoch_sec: u64,
    pub(super) duration_ms: u64,
    pub(super) title: String,
    pub(super) origin: RecordOrigin,
    pub(super) mode: RecordMode,
    pub(super) project: Option<String>,
    pub(super) all_day: Option<AllDaySegment>,
    pub(super) retention: RecordRetention,
    pub(super) analysis: AnalysisState,
    pub(super) live_summary: AnalysisState,
    pub(super) speech_engine: Option<SpeechEngine>,
    pub(super) content_revision: u64,
    pub(super) minutes_revision: Option<u64>,
    pub(super) segment_count: usize,
    pub(super) first_segment_preview: String,
    pub(super) last_segment_preview: String,
    pub(super) capture_lanes: Vec<CaptureLaneRecord>,
    pub(super) completed_request: Option<RequestKey>,
    pub(super) next_track_window_ms: Option<u64>,
    pub(super) has_highlights: bool,
    pub(super) draft_version: Option<(bool, u64)>,
    pub(super) edited_writing: bool,
    pub(super) record_version: u64,
}

/// Lightweight metadata header for a committed recording loaded without hydrating
/// transcript segments or structured meeting minutes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordHeader {
    id: String,
    file_id: u32,
    created_at_epoch_sec: u64,
    duration_ms: u64,
    title: String,
    origin: RecordOrigin,
    mode: RecordMode,
    project: Option<String>,
    all_day: Option<AllDaySegment>,
    retention: RecordRetention,
    analysis: AnalysisState,
    live_summary: AnalysisState,
    speech_engine: Option<SpeechEngine>,
    content_revision: u64,
    minutes_revision: Option<u64>,
    segment_count: usize,
    first_segment_preview: String,
    last_segment_preview: String,
    capture_lanes: Vec<CaptureLaneRecord>,
    has_minutes: bool,
    has_highlights: bool,
    draft_version: Option<(bool, u64)>,
    pub(super) edited_writing: bool,
    has_completed_request: bool,
    next_track_window_ms: Option<u64>,
    record_version: u64,
}

impl RecordHeader {
    pub(super) fn from_record(record: &ProductRecord, record_version: u64) -> Self {
        let a = &record.aggregate;
        let first_segment_preview = a
            .spine
            .first()
            .map_or_else(String::new, |s| preview_text(&s.text).to_owned());
        let last_segment_preview = a
            .spine
            .last()
            .map_or_else(String::new, |s| preview_text(&s.text).to_owned());
        Self {
            id: a.recording_id.clone(),
            file_id: a.file_id,
            created_at_epoch_sec: a.created_at_epoch_sec,
            duration_ms: a.duration_ms,
            title: record.title.clone(),
            origin: record.origin,
            mode: record.mode,
            project: record.project.clone(),
            all_day: record.all_day.clone(),
            retention: record.retention(),
            analysis: record.analysis.clone(),
            live_summary: record.live_summary.clone(),
            speech_engine: record.speech_engine.clone(),
            content_revision: record.content_revision,
            minutes_revision: record.minutes_revision(),
            segment_count: a.spine.len(),
            first_segment_preview,
            last_segment_preview,
            capture_lanes: record.capture_lanes.clone(),
            has_minutes: a.minutes.is_some(),
            has_highlights: record.has_highlights(),
            edited_writing: record.writing.edited.is_some(),
            draft_version: record
                .writing
                .draft
                .as_ref()
                .map(|d| (d.whole, d.input_version)),
            has_completed_request: record.completed_request().is_some(),
            next_track_window_ms: record.next_track_window_ms,
            record_version,
        }
    }

    pub(super) fn from_persisted(input: PersistedRecordHeader) -> Result<(Self, u64), ProductError> {
        let id = nonempty(&input.id)?;
        let title = nonempty(&input.title)?;
        if input.content_revision < input.segment_count as u64 {
            return Err(ProductError::InvalidPersistedState);
        }
        let has_minutes = input.minutes_revision.is_some();
        if let Some(min_rev) = input.minutes_revision {
            if min_rev == 0 || min_rev > input.content_revision || input.segment_count == 0 {
                return Err(ProductError::InvalidPersistedState);
            }
        }
        let mut max_attempt = 0u64;
        let analysis_key = match &input.analysis {
            AnalysisState::Pending { key, .. }
            | AnalysisState::Failed { key, .. }
            | AnalysisState::Interrupted { key, .. }
            | AnalysisState::NoSpeech { key } => Some(key),
            AnalysisState::Idle | AnalysisState::Ready { .. } => None,
        };
        for key in analysis_key.into_iter().chain(input.completed_request.as_ref()) {
            if key.record_id != id || key.attempt == 0 || key.input_revision > input.content_revision
            {
                return Err(ProductError::InvalidPersistedState);
            }
            max_attempt = max_attempt.max(key.attempt);
        }
        if let AnalysisState::Ready { input_revision } = input.analysis {
            if input.minutes_revision != Some(input_revision)
                || input_revision > input.content_revision
            {
                return Err(ProductError::InvalidPersistedState);
            }
        }
        let live_key = match &input.live_summary {
            AnalysisState::Pending {
                key,
                stage: AnalysisStage::Summarizing,
            }
            | AnalysisState::Failed {
                key,
                stage: None | Some(AnalysisStage::Summarizing),
                ..
            }
            | AnalysisState::Interrupted {
                key,
                stage: None | Some(AnalysisStage::Summarizing),
            } => Some(key),
            AnalysisState::Pending { .. }
            | AnalysisState::Failed { .. }
            | AnalysisState::Interrupted { .. }
            | AnalysisState::NoSpeech { .. } => {
                return Err(ProductError::InvalidPersistedState);
            }
            AnalysisState::Ready { input_revision }
                if input.minutes_revision != Some(*input_revision) =>
            {
                return Err(ProductError::InvalidPersistedState);
            }
            AnalysisState::Idle | AnalysisState::Ready { .. } => None,
        };
        if let Some(key) = live_key {
            if key.record_id != id
                || key.attempt == 0
                || key.input_revision == 0
                || key.input_revision > input.content_revision
            {
                return Err(ProductError::InvalidPersistedState);
            }
            max_attempt = max_attempt.max(key.attempt);
        }
        let project = validate_persisted_project(input.project)?;
        CaptureLaneRecord::validate_lanes(&id, &input.capture_lanes)?;
        let mode = if input.all_day.is_some() {
            RecordMode::AllDay
        } else {
            input.mode
        };
        Ok((
            Self {
                id,
                file_id: input.file_id,
                created_at_epoch_sec: input.created_at_epoch_sec,
                duration_ms: input.duration_ms,
                title,
                origin: input.origin,
                mode,
                project,
                all_day: input.all_day,
                retention: input.retention,
                analysis: input.analysis,
                live_summary: input.live_summary,
                speech_engine: input.speech_engine,
                content_revision: input.content_revision,
                minutes_revision: input.minutes_revision,
                segment_count: input.segment_count,
                first_segment_preview: input.first_segment_preview,
                last_segment_preview: input.last_segment_preview,
                capture_lanes: input.capture_lanes,
                has_minutes,
                has_highlights: input.has_highlights,
                draft_version: input.draft_version,
                edited_writing: input.edited_writing,
                has_completed_request: input.completed_request.is_some(),
                next_track_window_ms: input.next_track_window_ms,
                record_version: input.record_version,
            },
            max_attempt,
        ))
    }

    /// First uncommitted local file window, relative to each physical track.
    #[must_use]
    pub const fn next_track_window_ms(&self) -> Option<u64> {
        self.next_track_window_ms
    }

    /// Stable recording identifier.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Hardware Bean file identifier (`0` for non-Bean recordings).
    #[must_use]
    pub const fn file_id(&self) -> u32 {
        self.file_id
    }

    /// Recording creation timestamp in Unix epoch seconds.
    #[must_use]
    pub const fn created_at_epoch_sec(&self) -> u64 {
        self.created_at_epoch_sec
    }

    /// Recording duration in milliseconds.
    #[must_use]
    pub const fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    /// User-facing recording title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Capture or import source origin.
    #[must_use]
    pub const fn origin(&self) -> RecordOrigin {
        self.origin
    }

    /// Workspace mode attributed to this recording.
    #[must_use]
    pub const fn mode(&self) -> RecordMode {
        self.mode
    }

    /// Optional normalized QuickNote project attribution.
    #[must_use]
    pub fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }

    /// Returns `true` when this recording belongs to an all-day capture run.
    #[must_use]
    pub const fn is_all_day_grouped(&self) -> bool {
        self.all_day.is_some()
    }

    /// Run identifier of the all-day capture run this recording belongs to, if any.
    #[must_use]
    pub fn all_day_run_id(&self) -> Option<&str> {
        self.all_day.as_ref().map(|seg| seg.run_id.as_str())
    }

    /// One-based ordinal inside an all-day capture run, if any.
    #[must_use]
    pub fn all_day_ordinal(&self) -> Option<u64> {
        self.all_day.as_ref().map(|seg| seg.ordinal)
    }

    /// Returns this recording's all-day ordinal if it belongs to `run_id`.
    #[must_use]
    pub fn all_day_ordinal_in_run(&self, run_id: &str) -> Option<u64> {
        self.all_day
            .as_ref()
            .filter(|seg| seg.run_id == run_id)
            .map(|seg| seg.ordinal)
    }

    /// Current archive/trash retention state.
    #[must_use]
    pub const fn retention(&self) -> RecordRetention {
        self.retention
    }

    /// Returns `true` when this recording is not in the 30-day trash.
    #[must_use]
    pub const fn is_live(&self) -> bool {
        self.retention.is_live()
    }

    /// Returns `true` when this recording is in the 30-day trash.
    #[must_use]
    pub const fn is_trashed(&self) -> bool {
        self.retention.is_trashed()
    }

    /// Returns `true` when this recording is locked by archive protection.
    #[must_use]
    pub const fn is_archived(&self) -> bool {
        self.retention.is_archived()
    }

    /// Rejects live operations when this recording is in the trash.
    pub fn ensure_live(&self) -> Result<(), ProductError> {
        if self.is_trashed() {
            Err(ProductError::RecordTrashed)
        } else {
            Ok(())
        }
    }

    /// Rejects transcript or speaker edits on trashed, archived, or transcribing records.
    pub fn ensure_transcript_editable(&self) -> Result<(), ProductError> {
        self.ensure_live()?;
        if self.is_archived() {
            return Err(ProductError::RecordArchived);
        }
        if matches!(
            self.analysis,
            AnalysisState::Pending {
                stage: AnalysisStage::Transcribing,
                ..
            }
        ) {
            return Err(ProductError::Busy);
        }
        Ok(())
    }

    /// Returns `true` when primary analysis is currently in flight.
    #[must_use]
    pub const fn is_analysis_pending(&self) -> bool {
        matches!(self.analysis, AnalysisState::Pending { .. })
    }

    /// Returns `true` when primary analysis is idle.
    #[must_use]
    pub const fn is_analysis_idle(&self) -> bool {
        matches!(self.analysis, AnalysisState::Idle)
    }

    /// Returns `true` when primary analysis is currently transcribing audio.
    #[must_use]
    pub const fn is_transcribing_pending(&self) -> bool {
        matches!(
            self.analysis,
            AnalysisState::Pending {
                stage: AnalysisStage::Transcribing,
                ..
            }
        )
    }

    /// Returns `true` when primary analysis is currently summarizing text.
    #[must_use]
    pub const fn is_summarizing_pending(&self) -> bool {
        matches!(
            self.analysis,
            AnalysisState::Pending {
                stage: AnalysisStage::Summarizing,
                ..
            }
        )
    }

    /// Returns `true` when the active pending summary matches `key` and current content revision.
    #[must_use]
    pub fn is_pending_summary_for(&self, key: &RequestKey) -> bool {
        self.is_live()
            && self.content_revision == key.input_revision
            && matches!(
                &self.analysis,
                AnalysisState::Pending {
                    key: cur,
                    stage: AnalysisStage::Summarizing,
                } if cur == key
            )
    }

    /// Returns `true` when primary analysis ended in failure.
    #[must_use]
    pub const fn is_analysis_failed(&self) -> bool {
        matches!(self.analysis, AnalysisState::Failed { .. })
    }

    /// Returns `true` when primary analysis was interrupted across a restart.
    #[must_use]
    pub const fn is_analysis_interrupted(&self) -> bool {
        matches!(self.analysis, AnalysisState::Interrupted { .. })
    }

    /// Returns `true` when transcription finished cleanly without recognizing any speech.
    #[must_use]
    pub const fn is_analysis_no_speech(&self) -> bool {
        matches!(self.analysis, AnalysisState::NoSpeech { .. })
    }

    /// Returns `true` when primary analysis is ready for the current `content_revision`.
    #[must_use]
    pub const fn is_analysis_ready_for_current(&self) -> bool {
        matches!(
            self.analysis,
            AnalysisState::Ready { input_revision } if input_revision == self.content_revision
        )
    }

    /// Returns `true` when transcription was interrupted (including legacy unstaged records).
    #[must_use]
    pub const fn is_transcription_interrupted(&self) -> bool {
        matches!(
            self.analysis,
            AnalysisState::Interrupted {
                stage: None | Some(AnalysisStage::Transcribing),
                ..
            }
        )
    }

    /// Returns `true` when transcription was interrupted or failed (allowing local retry).
    #[must_use]
    pub const fn is_transcription_interrupted_or_failed(&self) -> bool {
        matches!(
            self.analysis,
            AnalysisState::Interrupted {
                stage: None | Some(AnalysisStage::Transcribing),
                ..
            } | AnalysisState::Failed {
                stage: None | Some(AnalysisStage::Transcribing),
                ..
            }
        )
    }

    /// Returns `true` when an interrupted or failed transcription still has partial segments
    /// eligible for recovery without overwriting a completed record.
    #[must_use]
    pub const fn has_recoverable_partial_transcription(&self) -> bool {
        match &self.analysis {
            AnalysisState::Interrupted {
                stage: Some(AnalysisStage::Transcribing),
                ..
            }
            | AnalysisState::Failed {
                stage: Some(AnalysisStage::Transcribing),
                ..
            } => true,
            AnalysisState::Interrupted {
                key, stage: None, ..
            }
            | AnalysisState::Failed {
                key, stage: None, ..
            } => !self.has_completed_request && key.input_revision < self.content_revision,
            _ => false,
        }
    }

    /// Returns `true` when an interrupted record requires local transcription recovery on startup.
    #[must_use]
    pub const fn needs_local_transcription_recovery(&self) -> bool {
        match &self.analysis {
            AnalysisState::Interrupted { key, stage } => match stage {
                Some(AnalysisStage::Transcribing) => true,
                Some(AnalysisStage::Summarizing) => false,
                None => {
                    self.segment_count == 0
                        || (!self.has_completed_request
                            && key.input_revision < self.content_revision)
                }
            },
            _ => false,
        }
    }

    /// Returns the most relevant user-facing failure message from live summary or primary analysis.
    #[must_use]
    pub fn latest_failure_message(&self) -> Option<&str> {
        match &self.live_summary {
            AnalysisState::Failed { message, .. } => Some(message.as_str()),
            _ => match &self.analysis {
                AnalysisState::Failed { message, .. } => Some(message.as_str()),
                _ => None,
            },
        }
    }

    /// Returns `true` when either primary analysis or live summary has an in-flight request.
    #[must_use]
    pub const fn has_pending_analysis(&self) -> bool {
        matches!(self.analysis, AnalysisState::Pending { .. })
            || matches!(self.live_summary, AnalysisState::Pending { .. })
    }

    /// Returns `true` when the recording is actively transcribing or awaiting initial transcription.
    #[must_use]
    pub fn is_transcribing(&self) -> bool {
        self.is_transcribing_pending()
            || (self.segment_count == 0
                && !matches!(
                    self.analysis,
                    AnalysisState::Pending { .. }
                        | AnalysisState::Failed { .. }
                        | AnalysisState::Interrupted { .. }
                        | AnalysisState::NoSpeech { .. }
                )
                && !self.has_interrupted_capture_lane())
    }

    /// Returns the bound speech engine if set, otherwise falls back to `configured`.
    #[must_use]
    pub fn effective_speech_engine<'a>(&'a self, configured: &'a SpeechEngine) -> &'a SpeechEngine {
        self.speech_engine.as_ref().unwrap_or(configured)
    }

    /// Returns `true` when this recording is explicitly bound to cloud speech.
    #[must_use]
    pub fn is_bound_to_cloud_speech(&self) -> bool {
        self.speech_engine == Some(SpeechEngine::Cloud)
    }

    /// Monotonic transcript and content revision.
    #[must_use]
    pub const fn content_revision(&self) -> u64 {
        self.content_revision
    }

    /// Returns `true` when structured meeting minutes exist for this recording.
    #[must_use]
    pub const fn has_minutes(&self) -> bool {
        self.has_minutes
    }

    /// Returns `true` when this recording has at least one highlighted segment or bookmark.
    #[must_use]
    pub const fn has_highlights(&self) -> bool {
        self.has_highlights
    }

    /// Whether the unpublished draft belongs to a whole note, and its input version.
    #[must_use]
    pub const fn draft_version(&self) -> Option<(bool, u64)> {
        self.draft_version
    }

    /// Returns `true` when retained structured minutes lag behind `content_revision`.
    #[must_use]
    pub const fn is_minutes_stale(&self) -> bool {
        match self.minutes_revision {
            Some(rev) => rev < self.content_revision,
            None => false,
        }
    }

    /// Number of utterance segments in this recording's transcript spine.
    #[must_use]
    pub const fn segment_count(&self) -> usize {
        self.segment_count
    }

    /// Truncated preview of the first utterance segment (empty when no segments exist).
    #[must_use]
    pub fn first_segment_preview(&self) -> &str {
        &self.first_segment_preview
    }

    /// Truncated preview of the last utterance segment (empty when no segments exist).
    #[must_use]
    pub fn last_segment_preview(&self) -> &str {
        &self.last_segment_preview
    }

    /// Returns `true` when this recording has at least one persisted capture lane.
    #[must_use]
    pub fn has_capture_lanes(&self) -> bool {
        !self.capture_lanes.is_empty()
    }

    /// Identifies a recorded channel without cloning its capture timeline.
    #[must_use]
    pub fn has_audio_lane(&self, lane: &str) -> bool {
        self.capture_lanes
            .iter()
            .any(|l| l.lane == lane && l.asset_id.is_some())
    }

    /// Returns clones of microphone and system lanes when macOS dual-lane system audio is present.
    #[must_use]
    pub fn system_audio_lanes(&self) -> Vec<CaptureLaneRecord> {
        if self.has_dji_tx_lanes() || !self.has_audio_lane("system") {
            return Vec::new();
        }
        self.capture_lanes
            .iter()
            .filter(|l| matches!(l.lane.as_str(), "microphone" | "system"))
            .cloned()
            .collect()
    }

    /// Returns `true` when at least one capture lane references a committed audio asset.
    #[must_use]
    pub fn has_committed_capture_lane(&self) -> bool {
        self.capture_lanes.iter().any(|l| l.asset_id.is_some())
    }

    /// Returns `true` when any capture lane recorded a capture interruption.
    #[must_use]
    pub fn has_interrupted_capture_lane(&self) -> bool {
        self.capture_lanes.iter().any(|l| l.interruption.is_some())
    }

    /// Returns `(lane_name, asset_id)` for each DJI backup lane attached to this recording.
    #[must_use]
    pub fn dji_backup_lanes(&self) -> Vec<(&str, Option<&str>)> {
        self.capture_lanes
            .iter()
            .filter(|l| l.is_dji_backup())
            .map(|l| (l.lane.as_str(), l.asset_id.as_deref()))
            .collect()
    }

    /// Returns `true` when any capture lane references `asset_id` as a DJI audio asset.
    #[must_use]
    pub fn references_dji_asset(&self, asset_id: &str) -> bool {
        self.capture_lanes
            .iter()
            .any(|l| l.references_dji_asset(asset_id))
    }

    /// Returns clones of dedicated DJI transmitter lanes (`dji_tx1` / `dji_tx2`).
    #[must_use]
    pub fn dji_tx_lanes(&self) -> Vec<CaptureLaneRecord> {
        self.capture_lanes
            .iter()
            .filter(|l| matches!(l.lane.as_str(), "dji_tx1" | "dji_tx2"))
            .cloned()
            .collect()
    }

    /// Builds a time-window descriptor for matching overlapping DJI onboard recordings.
    #[must_use]
    pub fn live_recording_window(&self, marked_dji: bool) -> LiveRecordingWindow {
        LiveRecordingWindow::from_fields(
            self.id.clone(),
            self.created_at_epoch_sec,
            self.duration_ms,
            &self.capture_lanes,
            marked_dji,
        )
    }

    /// Returns `true` when this recording includes dedicated DJI transmitter lanes.
    #[must_use]
    pub fn has_dji_tx_lanes(&self) -> bool {
        self.capture_lanes
            .iter()
            .any(|l| matches!(l.lane.as_str(), "dji_tx1" | "dji_tx2"))
    }

    /// Returns `true` when this recording is a live, non-archived QuickNote in the inbox.
    #[must_use]
    pub const fn is_quick_note_inbox(&self) -> bool {
        matches!(self.mode, RecordMode::QuickNote)
            && self.project.is_none()
            && self.is_live()
            && !self.is_archived()
    }

    /// Returns all candidate audio basenames owned by this recording.
    #[must_use]
    pub fn owned_audio_filenames(&self) -> BTreeSet<String> {
        CaptureLaneRecord::owned_audio_filenames(&self.id, &self.capture_lanes)
    }

    /// Process-local monotonic mutation version assigned to this committed recording.
    #[must_use]
    pub const fn record_version(&self) -> u64 {
        self.record_version
    }
}

/// Lightweight summary metadata parsed from `record_minutes` without hydrating transcript segments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordMinutesSummary {
    title: String,
    overview: String,
    decision_count: usize,
    // Summary snapshots are cloned by list projections. Share the optional
    // extra fields rather than cloning every paragraph per projection.
    fields: std::sync::Arc<[SummaryField]>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct SummaryField {
    pub(super) text: String,
    pub(super) source: Option<SegmentId>,
    pub(super) prose: bool,
}

impl SummaryField {
    // Older minutes display a topic summary, its points, or just the heading.
    // Only index the visible fallback and keep each point's own citations.
    pub(super) fn append_topic(
        fields: &mut Vec<Self>,
        heading: Self,
        summary: &str,
        points: impl ExactSizeIterator<Item = Self>,
    ) {
        if !summary.is_empty() {
            fields.push(Self {
                text: summary.to_owned(),
                ..heading
            });
        } else if points.len() == 0 {
            fields.push(heading);
        } else {
            fields.extend(points);
        }
    }
}

impl RecordMinutesSummary {
    pub(super) fn new(
        title: String,
        overview: String,
        decision_count: usize,
        fields: impl Iterator<Item = SummaryField>,
    ) -> Self {
        Self {
            title,
            overview,
            decision_count,
            fields: fields.collect(),
        }
    }

    pub(super) fn from_minutes(minutes: &MeetingMinutes) -> Self {
        let chapters = minutes.chapters.iter().map(|c| SummaryField {
            text: c.title.clone(),
            source: Some(c.segment_id),
            prose: false,
        });
        let paragraph = |text: &str, citations: &[SegmentId]| SummaryField {
            text: text.to_owned(),
            source: match citations {
                [id] => Some(*id),
                _ => None,
            },
            prose: true,
        };
        let point = |p: &koe_engine::domain::MinutePoint| paragraph(&p.claim, &p.citations);
        let mut prose: Vec<_> = minutes.organized.iter().map(point).collect();
        if prose.is_empty() {
            for topic in &minutes.topics {
                SummaryField::append_topic(
                    &mut prose,
                    paragraph(&topic.title, &topic.citations),
                    &topic.summary,
                    topic.points.iter().map(point),
                );
            }
        }
        Self::new(
            minutes.title.trim().to_owned(),
            minutes.overview.trim().to_owned(),
            minutes.decisions.len(),
            chapters.chain(prose),
        )
    }

    pub(super) fn matching_field(
        &self,
        lower: &str,
        edited: bool,
    ) -> Option<(&str, Option<SegmentId>)> {
        self.fields
            .iter()
            .filter(|f| !(edited && f.prose))
            .map(|f| (f.text.as_str(), f.source))
            .chain([(self.title(), None), (self.overview(), None)])
            .find(|(text, _)| text.to_lowercase().contains(lower))
    }

    /// Generated subject, independent of the editable recording name.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Trimmed high-level summary overview text.
    #[must_use]
    pub fn overview(&self) -> &str {
        &self.overview
    }

    /// Number of recorded decisions in the structured meeting minutes.
    #[must_use]
    pub const fn decision_count(&self) -> usize {
        self.decision_count
    }
}

fn nonempty(value: &str) -> Result<String, ProductError> {
    let clean = value.trim();
    if clean.is_empty() {
        Err(ProductError::InvalidInput("内容不能为空".to_string()))
    } else {
        Ok(clean.to_string())
    }
}

fn validate_persisted_project(project: Option<String>) -> Result<Option<String>, ProductError> {
    match project {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed != raw
                || raw.chars().any(char::is_control)
                || trimmed.chars().count() > MAX_PROJECT_NAME_CHARS
            {
                return Err(ProductError::InvalidPersistedState);
            }
            Ok(Some(raw))
        }
    }
}
