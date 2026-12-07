use crate::{
    capture::{live_minutes::TranscriptLine, microphone::Phase, SingleShotMode},
    projection::{MinutesSections, Shared, WorkspaceItemDto, WorkspaceProjection},
    *,
};

use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LiveMinutesWorkspaceDto<'a> {
    is_active: bool,
    can_start: bool,
    phase: &'static str,
    configured: bool,
    source_label: String,
    active_record_id: Option<&'a str>,
    pub(super) selected_record_id: Option<&'a str>,
    selected_title: Option<&'a str>,
    minutes_stale: bool,
    can_summarize: bool,
    error: Option<&'a str>,
    coverage: Option<CoverageDto>,
    segments: Vec<TranscriptLine<'a>>,
    drafts: Vec<&'a str>,
    pub(super) live_sections: MinutesSections<'a>,
    final_sections: MinutesSections<'a>,
    action_items: Vec<WorkspaceItemDto<'a>>,
    pub(super) past_meetings: Vec<PastMeetingDto<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CoverageDto {
    audio_duration_ms: u64,
    transcribed_duration_ms: u64,
    transcript_percent: u8,
    total_segments: usize,
    grounded_segments: usize,
    minutes_percent: u8,
    consolidation_stage: &'static str,
    consolidation_label: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PastMeetingDto<'a> {
    id: &'a str,
    title: &'a str,
    created_at_epoch_sec: u64,
    duration_ms: u64,
    source: String,
    status: &'static str,
    segment_count: usize,
    decision_count: usize,
}

impl KoeRuntime {
    pub(super) fn live_minutes_workspace_dto<'a>(
        &'a self,
        context: &WorkspaceProjection<'a, '_>,
    ) -> LiveMinutesWorkspaceDto<'a> {
        let WorkspaceProjection {
            records,
            items,
            live_record_id,
            live_duration_ms,
            microphone,
            capture_selection,
        } = *context;
        let meeting_mic = (self.active_capture.single_shot_mic_mode()
            == Some(SingleShotMode::Meeting))
        .then(|| self.active_capture.microphone())
        .flatten();
        let meeting_bean_active = self.active_capture.bean_single_shot_mode()
            == Some(SingleShotMode::Meeting)
            && self.bean_capture_pending();
        let is_active = meeting_mic.is_some() || meeting_bean_active;

        let active_record_id = if let Some(m) = meeting_mic {
            Some(m.current_record_id())
        } else if meeting_bean_active {
            live_record_id.or_else(|| self.captures.active.values().next().map(String::as_str))
        } else {
            None
        };

        let meeting_records: Vec<&ProductRecord> = records
            .iter()
            .copied()
            .filter(|r| r.is_live() && r.mode == RecordMode::Meeting)
            .collect();

        let past_meetings: Vec<_> = meeting_records
            .iter()
            .filter(|r| Some(r.aggregate.recording_id.as_str()) != active_record_id)
            .map(|r| {
                let rec_id = r.aggregate.recording_id.as_str();
                let duration_ms = if Some(rec_id) == live_record_id {
                    r.aggregate.duration_ms.max(live_duration_ms)
                } else {
                    r.aggregate.duration_ms
                };
                PastMeetingDto {
                    id: rec_id,
                    title: &r.title,
                    created_at_epoch_sec: r.aggregate.created_at_epoch_sec,
                    duration_ms,
                    source: self.record_source_label(r),
                    status: self.record_status(r),
                    segment_count: r.aggregate.spine.len(),
                    decision_count: r
                        .aggregate
                        .minutes
                        .as_ref()
                        .map_or(0, |m| m.decisions.len()),
                }
            })
            .collect();

        let selected_record_id = if is_active {
            active_record_id
        } else {
            self.selection
                .selected_live_minutes_record
                .as_deref()
                .filter(|id| {
                    self.workspace()
                        .record(id)
                        .is_some_and(|r| r.is_live() && r.mode == RecordMode::Meeting)
                })
                .or_else(|| {
                    meeting_records
                        .first()
                        .map(|r| r.aggregate.recording_id.as_str())
                })
        };

        let selected_record = selected_record_id
            .and_then(|id| self.workspace().record(id))
            .filter(|r| r.is_live() && r.mode == RecordMode::Meeting);

        let phase = if let Some(m) = meeting_mic {
            match m.phase {
                Phase::Starting => "starting",
                Phase::Recording | Phase::Pausing => "recording",
                Phase::Paused => "paused",
                Phase::Stopping | Phase::CapacityReached | Phase::Cancelling | Phase::Saving => {
                    "finishing"
                }
            }
        } else if meeting_bean_active {
            if self.device.awaiting_stop || self.device.session.transfer.quiet_draining {
                "finishing"
            } else if self.captures.active.is_empty() {
                "starting"
            } else {
                "recording"
            }
        } else if selected_record.is_some_and(|r| {
            self.capture_speech(r)
                .is_some_and(|session| !session.is_terminal())
        }) {
            "finishing"
        } else if selected_record.is_some() {
            "ended"
        } else {
            "idle"
        };

        let configured = self.text_provider_configured();
        let source_label = if is_active {
            if meeting_mic.is_some() {
                microphone.map_or_else(
                    || capture_selection.label.clone(),
                    |m| m.input_label.clone(),
                )
            } else {
                self.device
                    .device_name
                    .clone()
                    .unwrap_or_else(|| "Soundcore Work".into())
            }
        } else if let Some(r) = selected_record {
            self.record_source_label(r)
        } else {
            capture_selection.label.clone()
        };

        let error = selected_record.and_then(|r| match &r.live_summary {
            AnalysisState::Failed { message, .. } => Some(message.as_str()),
            _ => match &r.analysis {
                AnalysisState::Failed { message, .. } => Some(message.as_str()),
                _ => None,
            },
        });

        let cov_data = selected_record.map(|r| {
            let rec_id = r.aggregate.recording_id.as_str();
            let eff_live_ms = if Some(rec_id) == live_record_id {
                live_duration_ms
            } else if meeting_mic.is_some_and(|m| m.current_record_id() == rec_id) {
                microphone.map_or(0, |m| m.duration_ms)
            } else {
                0
            };
            let rec_active =
                is_active && active_record_id == Some(r.aggregate.recording_id.as_str());
            compute_meeting_coverage(r, eff_live_ms, rec_active)
        });
        let coverage = cov_data.as_ref().map(|cov| CoverageDto {
            audio_duration_ms: cov.audio_duration_ms,
            transcribed_duration_ms: cov.transcribed_duration_ms,
            transcript_percent: cov.transcript_percent,
            total_segments: cov.total_segments,
            grounded_segments: cov.grounded_segments,
            minutes_percent: cov.minutes_percent,
            consolidation_stage: cov.consolidation.as_str(),
            consolidation_label: cov.consolidation.label_zh(),
        });

        let segments: Vec<_> = selected_record
            .map(|r| {
                r.aggregate
                    .spine
                    .segments()
                    .iter()
                    .map(TranscriptLine::from)
                    .collect()
            })
            .unwrap_or_default();
        let drafts: Vec<&str> = selected_record
            .and_then(|r| self.capture_speech(r))
            .map_or_else(Vec::new, |s| s.drafts().collect());
        let live_sections =
            Shared::new(selected_record.map_or_else(Vec::new, |r| self.minutes_sections(r)));
        let final_sections = if !is_active
            && cov_data
                .as_ref()
                .is_some_and(|cov| cov.consolidation == ConsolidationStage::Ready)
        {
            live_sections.clone()
        } else {
            Shared::new(Vec::new())
        };
        let action_items = selected_record_id
            .map(|id| items.for_record(id))
            .unwrap_or_default();
        let can_summarize = selected_record.is_some_and(|r| {
            !r.aggregate.spine.is_empty()
                && configured
                && !matches!(r.analysis, AnalysisState::Pending { .. })
        });
        let can_start = self.can_start_capture_mode(capture_selection);

        LiveMinutesWorkspaceDto {
            is_active,
            can_start,
            phase,
            configured,
            source_label,
            active_record_id,
            selected_record_id,
            selected_title: selected_record.map(|r| r.title.as_str()),
            minutes_stale: selected_record.is_some_and(ProductRecord::is_minutes_stale),
            can_summarize,
            error,
            coverage,
            segments,
            drafts,
            live_sections,
            final_sections,
            action_items,
            past_meetings,
        }
    }
}
