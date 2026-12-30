mod overview;
use crate::{
    command::CaptureMode,
    projection::{MinutesSections, Shared, WorkspaceItemDto, WorkspaceProjection},
    KoeRuntime,
};
use koe_client_services::product_store::RecordHeader;
use koe_client_services::product_store::VoiceNoteRead;
use koe_engine::domain::{
    MeetingMinutes, MinutePoint, MinuteTerm, MinuteTermAdoption, MinuteTopic, SegmentId,
    SummaryChapter, UtteranceSegment, UtteranceSpine,
};
use koe_engine::product::{
    compute_meeting_coverage, ConsolidationStage, ProductRecord, RecordMode, RecordOrigin,
    SourceRef,
};
use overview::overview_points;
use serde::Serialize;
use std::collections::{BTreeSet, HashSet};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SummaryChapterDto {
    title: String,
    start_ms: u64,
    segment_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StructuredPointDto {
    text: String,
    owner: Option<String>,
    due: Option<String>,
    citations: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StructuredTopicDto {
    title: String,
    summary: String,
    citations: Vec<String>,
    points: Vec<StructuredPointDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StructuredTermDto {
    term: String,
    definition: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    heard: Vec<String>,
    adoption: &'static str,
    citations: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StructuredMinutesDto {
    title: String,
    overview: String,
    overview_points: Vec<StructuredPointDto>,
    chapters: Vec<SummaryChapterDto>,
    topics: Vec<StructuredTopicDto>,
    decisions: Vec<StructuredPointDto>,
    actions: Vec<StructuredPointDto>,
    questions: Vec<StructuredPointDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    terms: Vec<StructuredTermDto>,
}

fn overview_label(sentence: &str, pending: bool) -> String {
    if pending {
        format!("待核 · {sentence}")
    } else {
        sentence.to_owned()
    }
}

fn citation_ids(ids: &[SegmentId]) -> Vec<String> {
    ids.iter().map(ToString::to_string).collect()
}

fn structured_terms(terms: &[MinuteTerm]) -> Vec<StructuredTermDto> {
    terms
        .iter()
        .filter(|term| term.adoption != MinuteTermAdoption::Dismissed)
        .map(|term| StructuredTermDto {
            term: term.term.clone(),
            definition: term.definition.clone(),
            heard: term.heard.clone(),
            adoption: match term.adoption {
                MinuteTermAdoption::Suggested => "suggested",
                MinuteTermAdoption::Adopted => "adopted",
                MinuteTermAdoption::Dismissed => "dismissed",
            },
            citations: citation_ids(&term.citations),
        })
        .collect()
}

fn structured_points(points: &[MinutePoint]) -> Vec<StructuredPointDto> {
    points
        .iter()
        .map(|point| StructuredPointDto {
            text: point.claim.clone(),
            owner: point.owner.clone(),
            due: point.due.clone(),
            citations: citation_ids(&point.citations),
        })
        .collect()
}

impl TryFrom<&ProductRecord> for StructuredMinutesDto {
    type Error = ();

    fn try_from(record: &ProductRecord) -> Result<Self, Self::Error> {
        if record.is_minutes_stale() {
            return Err(());
        }
        Self::from_current(record, false)
    }
}

impl StructuredMinutesDto {
    pub(super) fn from_current(record: &ProductRecord, whole_voice_note: bool) -> Result<Self, ()> {
        let minutes = record.aggregate.minutes.as_ref().ok_or(())?;
        let spine = &record.aggregate.spine;
        koe_engine::minutes::validate_minutes_grounding(minutes, spine).map_err(|_| ())?;
        let voice_note = whole_voice_note
            || (record.mode == RecordMode::QuickNote
                && matches!(
                    record.origin,
                    RecordOrigin::Microphone | RecordOrigin::Bean | RecordOrigin::ImportedAudio
                ));
        let meeting_overview = !whole_voice_note && record.mode == RecordMode::Meeting;
        Ok(Self::from_grounded(
            minutes,
            spine,
            voice_note,
            meeting_overview,
        ))
    }

    fn from_grounded(
        minutes: &MeetingMinutes,
        spine: &UtteranceSpine,
        voice_note: bool,
        meeting_overview: bool,
    ) -> Self {
        let chapters = if !minutes.chapters.is_empty() {
            minutes.chapters.clone()
        } else if voice_note {
            spine.transcript_chapters()
        } else {
            minutes.derive_chapters(spine)
        };
        let overview_points = if meeting_overview {
            overview_points(minutes, spine)
                .into_iter()
                .map(|(sentence, ids)| StructuredPointDto {
                    text: overview_label(sentence, ids.is_empty()),
                    owner: None,
                    due: None,
                    citations: citation_ids(&ids),
                })
                .collect()
        } else {
            Vec::new()
        };
        Self {
            title: minutes.title.clone(),
            overview: minutes.overview.clone(),
            overview_points,
            chapters: chapters.into_iter().map(Into::into).collect(),
            topics: minutes.topics.iter().map(Into::into).collect(),
            decisions: structured_points(&minutes.decisions),
            actions: structured_points(&minutes.actions),
            questions: structured_points(&minutes.questions),
            terms: structured_terms(&minutes.terms),
        }
    }
}

impl From<SummaryChapter> for SummaryChapterDto {
    fn from(chapter: SummaryChapter) -> Self {
        Self {
            title: chapter.title,
            start_ms: chapter.start_ms,
            segment_id: chapter.segment_id.to_string(),
        }
    }
}

impl From<&MinuteTopic> for StructuredTopicDto {
    fn from(topic: &MinuteTopic) -> Self {
        Self {
            title: topic.title.clone(),
            summary: topic.summary.clone(),
            citations: citation_ids(&topic.citations),
            points: structured_points(&topic.points),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TranscriptLine {
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    origin: Option<SentenceOrigin>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) marks_ms: Vec<u64>,
    id: String,
    text: String,
    original_text: Option<String>,
    is_edited: bool,
    start_ms: u64,
    end_ms: u64,
    timed: bool,
    speaker: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SentenceOrigin {
    #[serde(skip_serializing_if = "Option::is_none")]
    record_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    segment_id: Option<String>,
    content_revision: u64,
    revision: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_start_ms: Option<u64>,
    audio_available: bool,
}

impl TranscriptLine {
    pub(super) fn from_reading(
        line: &UtteranceSegment,
        read: Option<&VoiceNoteRead>,
        record: &ProductRecord,
        playable: &BTreeSet<&str>,
    ) -> Self {
        let mut result = Self::from(line);
        if let Some(source) = read.and_then(|r| r.source(line.id)) {
            result.origin = Some(SentenceOrigin {
                record_id: Some(source.source.record_id.clone()),
                segment_id: Some(source.source.segment_id.to_string()),
                content_revision: source.content_revision,
                revision: source.revision,
                audio_available: playable.contains(source.source.record_id.as_str()),
                file_start_ms: read
                    .and_then(|r| r.file_position(line.start_ms))
                    .filter(|(id, _)| *id == source.source.record_id && line.duration_ms() > 0)
                    .map(|(_, ms)| ms),
            });
        } else if read.is_none() {
            result.origin = Some(SentenceOrigin {
                record_id: None,
                segment_id: None,
                content_revision: record.content_revision,
                revision: line.revision,
                file_start_ms: None,
                audio_available: playable.contains(record.aggregate.recording_id.as_str()),
            });
        }
        result
    }
}

impl From<&UtteranceSegment> for TranscriptLine {
    fn from(line: &UtteranceSegment) -> Self {
        Self {
            origin: None,
            marks_ms: Vec::new(),
            id: line.id.to_string(),
            text: line.text.clone(),
            original_text: line.original_text.clone(),
            is_edited: line.is_edited(),
            start_ms: line.start_ms,
            end_ms: line.end_ms,
            timed: line.end_ms > line.start_ms,
            speaker: line.speaker.clone(),
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourceView {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) marks_ms: Vec<u64>,
    record_id: String,
    segment_id: String,
    title: String,
    quote: String,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    provenance: Option<SourceProvenance>,
    start_ms: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SourceProvenance {
    speaker: Option<String>,
    original_text: Option<String>,
    revision: u32,
    content_revision: u64,
    recording_start_ms: u64,
    recording_end_ms: u64,
}

#[derive(Serialize)]
pub(crate) struct SummarySection {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub imported: bool,
    pub title: String,
    pub text: String,
    pub sources: Vec<SourceView>,
}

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
    segments: Vec<TranscriptLine>,
    drafts: Vec<&'a str>,
    pub(super) live_sections: MinutesSections,
    final_sections: MinutesSections,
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
    ) -> (LiveMinutesWorkspaceDto<'a>, usize) {
        let WorkspaceProjection {
            records,
            window,
            items,
            live_record_id,
            live_duration_ms,
            microphone,
            capture_selection,
        } = *context;
        let cap = self.capture.view();
        let meeting_mic_id = (cap.single_shot_mic_mode == Some(CaptureMode::Meeting))
            .then_some(cap.active_mic_record_id)
            .flatten();
        let meeting_bean_active = cap.bean_single_shot_mode == Some(CaptureMode::Meeting)
            && self
                .capture
                .bean_capture_pending(&self.root, &self.store, &self.device);
        let is_active = meeting_mic_id.is_some() || meeting_bean_active;

        let active_record_id = if meeting_mic_id.is_some() {
            meeting_mic_id
        } else if meeting_bean_active {
            live_record_id.or(cap.first_active_bean_record_id)
        } else {
            None
        };

        let meeting_records: Vec<&RecordHeader> = records
            .iter()
            .copied()
            .filter(|r| r.is_live() && r.mode() == RecordMode::Meeting)
            .collect();

        let selected_record_id = if is_active {
            active_record_id
        } else {
            self.selection
                .selected_live_minutes_record
                .as_deref()
                .filter(|id| {
                    self.store
                        .record_header(id)
                        .is_some_and(|r| r.is_live() && r.mode() == RecordMode::Meeting)
                })
                .or_else(|| meeting_records.first().map(|r| r.id()))
        };

        let all_past_meetings: Vec<&RecordHeader> = meeting_records
            .iter()
            .copied()
            .filter(|r| Some(r.id()) != active_record_id)
            .collect();
        let total_past_meeting_count = all_past_meetings.len();
        let extra_pinned: HashSet<&str> = selected_record_id.into_iter().collect();
        let visible_past_meetings = window.filter_records(&all_past_meetings, Some(&extra_pinned));

        let past_meetings: Vec<_> = visible_past_meetings
            .iter()
            .map(|r| {
                let rec_id = r.id();
                let duration_ms = if Some(rec_id) == live_record_id {
                    r.duration_ms().max(live_duration_ms)
                } else {
                    r.duration_ms()
                };
                let decision_count = if r.has_minutes() {
                    self.store
                        .minutes_summary(rec_id)
                        .map_or(0, |summary| summary.decision_count())
                } else {
                    0
                };
                PastMeetingDto {
                    id: rec_id,
                    title: r.title(),
                    created_at_epoch_sec: r.created_at_epoch_sec(),
                    duration_ms,
                    source: self.record_source_label(r),
                    status: self.record_status(r),
                    segment_count: r.segment_count(),
                    decision_count,
                }
            })
            .collect();

        let selected_header = selected_record_id
            .and_then(|id| self.store.record_header(id))
            .filter(|r| r.is_live() && r.mode() == RecordMode::Meeting);
        let selected_record = selected_header.and_then(|h| self.store.record(h.id()));

        let (speech_active, speech_drafts) = selected_header.map_or((false, Vec::new()), |r| {
            let source = match r.origin() {
                RecordOrigin::Microphone => crate::command::CaptureOrigin::Microphone,
                RecordOrigin::Bean => crate::command::CaptureOrigin::Bean,
                _ => return (false, Vec::new()),
            };
            self.speech
                .session_summaries()
                .into_iter()
                .find(|s| s.id == r.id() && s.source == Some(source))
                .map_or((false, Vec::new()), |s| (!s.is_terminal, s.drafts))
        });

        let phase = if meeting_mic_id.is_some() {
            cap.mic_live_phase.unwrap_or("idle")
        } else if meeting_bean_active {
            let dev = self.device.view();
            if dev.ble_awaiting_stop || dev.ble_quiet_draining {
                "finishing"
            } else if dev.ble_realtime_paused {
                "paused"
            } else if cap.active_captures_empty {
                "starting"
            } else {
                "recording"
            }
        } else if speech_active {
            "finishing"
        } else if selected_header.is_some() {
            "ended"
        } else {
            "idle"
        };

        let configured = self.text_provider_configured();
        let source_label = if is_active {
            if meeting_mic_id.is_some() {
                microphone.map_or_else(
                    || capture_selection.label.clone(),
                    |m| m.input_label.clone(),
                )
            } else {
                self.device
                    .view()
                    .ble_device_name
                    .unwrap_or("Soundcore Work")
                    .to_owned()
            }
        } else if let Some(r) = selected_header {
            self.record_source_label(r)
        } else {
            capture_selection.label.clone()
        };

        let error = selected_header.and_then(RecordHeader::latest_failure_message);

        let cov_data = selected_record.as_deref().map(|r| {
            let rec_id = r.aggregate.recording_id.as_str();
            let eff_live_ms = if Some(rec_id) == live_record_id {
                live_duration_ms
            } else if meeting_mic_id == Some(rec_id) {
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
            .as_deref()
            .map(|r| r.aggregate.spine.iter().map(TranscriptLine::from).collect())
            .unwrap_or_default();
        let drafts: Vec<&str> = speech_drafts;
        let live_sections = Shared::new(
            selected_record
                .as_deref()
                .map_or_else(Vec::new, |r| self.minutes_sections(r)),
        );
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
        let can_summarize = selected_header.is_some_and(|r| {
            r.segment_count() > 0
                && configured
                && !r.is_analysis_pending()
                && !self.has_summary_review(r)
        });
        let can_start = capture_selection.can_start && cap.is_idle;

        (
            LiveMinutesWorkspaceDto {
                is_active,
                can_start,
                phase,
                configured,
                source_label,
                active_record_id,
                selected_record_id,
                selected_title: selected_header.map(RecordHeader::title),
                minutes_stale: selected_header.is_some_and(RecordHeader::is_minutes_stale),
                can_summarize,
                error,
                coverage,
                segments,
                drafts,
                live_sections,
                final_sections,
                action_items,
                past_meetings,
            },
            total_past_meeting_count,
        )
    }
}

impl KoeRuntime {
    pub(crate) fn source_view(&self, record_id: &str, segment_id: SegmentId) -> Option<SourceView> {
        let evidence = self
            .store
            .resolve_live_source(&SourceRef {
                record_id: record_id.into(),
                segment_id,
            })
            .ok()?;
        Some(SourceView {
            provenance: None,
            marks_ms: Vec::new(),
            record_id: record_id.to_owned(),
            segment_id: segment_id.to_string(),
            title: evidence.title,
            quote: evidence.quote,
            start_ms: evidence.start_ms,
        })
    }

    pub(super) fn reading_source(
        &self,
        id: &str,
        segment: SegmentId,
        read: Option<&VoiceNoteRead>,
    ) -> Option<SourceView> {
        if let Some(read) = read {
            let source = &read.source(segment)?.source;
            // Keep the physical link, but display the same clock as the transcript and marks.
            return Some(SourceView {
                start_ms: read.aggregate.spine.get(segment)?.start_ms,
                ..self.source_view(&source.record_id, source.segment_id)?
            });
        }
        self.source_view(id, segment)
    }

    pub(crate) fn minutes_sections(&self, record: &ProductRecord) -> Vec<SummarySection> {
        self.reading_sections(record, None)
    }

    pub(super) fn reading_sections(
        &self,
        record: &ProductRecord,
        read: Option<&VoiceNoteRead>,
    ) -> Vec<SummarySection> {
        let aggregate = &record.aggregate;
        let Some(minutes) = &aggregate.minutes else {
            return Vec::new();
        };
        let sources = |ids: &[SegmentId]| -> Vec<SourceView> {
            ids.iter()
                .filter_map(|id| {
                    // The reading already owns the transcript. Generic task and
                    // search links must not hydrate a full record per citation.
                    let line = aggregate.spine.get(*id)?;
                    let origin = read.and_then(|r| r.source(*id));
                    let mut link = match origin {
                        Some(s) => self.source_view(&s.source.record_id, s.source.segment_id)?,
                        None if read.is_none() => self.source_view(&aggregate.recording_id, *id)?,
                        None => return None,
                    };
                    let start = link.start_ms;
                    link.start_ms = line.start_ms;
                    link.provenance = Some(SourceProvenance {
                        speaker: line.speaker.clone(),
                        original_text: line.original_text.clone(),
                        revision: origin.map_or(line.revision, |s| s.revision),
                        content_revision: origin
                            .map_or(record.content_revision, |s| s.content_revision),
                        recording_start_ms: start,
                        recording_end_ms: start.saturating_add(line.duration_ms()),
                    });
                    Some(link)
                })
                .collect()
        };
        let mut sections = Vec::new();
        if read.is_none() && record.mode == RecordMode::Meeting {
            for (sentence, ids) in overview_points(minutes, &aggregate.spine) {
                let mut links = sources(&ids);
                // A live prefix can lag new appends. Only show evidence matched
                // again on the current transcript, never a cached prefix link.
                if links.len() != ids.len() {
                    links.clear();
                }
                sections.push(SummarySection {
                    imported: false,
                    title: "摘要".to_owned(),
                    text: overview_label(sentence, links.is_empty()),
                    sources: links,
                });
            }
        } else if !minutes.overview.is_empty() {
            sections.push(SummarySection {
                imported: false,
                title: "摘要".to_owned(),
                text: minutes.overview.clone(),
                sources: Vec::new(),
            });
        }
        sections.extend(minutes.topics.iter().map(|topic| SummarySection {
            imported: false,
            title: topic.title.clone(),
            text: topic.summary.clone(),
            sources: sources(&topic.citations),
        }));
        sections.extend(minutes.decisions.iter().map(|decision| SummarySection {
            imported: false,
            title: "决定".to_owned(),
            text: decision.claim.clone(),
            sources: sources(&decision.citations),
        }));
        if record.mode == RecordMode::Meeting && !record.is_minutes_stale() {
            for (title, points) in [("行动", &minutes.actions), ("问题", &minutes.questions)] {
                sections.extend(points.iter().map(|point| {
                    SummarySection {
                        imported: false,
                        title: title.into(),
                        text: [
                            Some(point.claim.as_str()),
                            point.owner.as_deref(),
                            point.due.as_deref(),
                        ]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" · "),
                        sources: sources(&point.citations),
                    }
                }));
            }
        }
        sections
    }
}

#[cfg(test)]
#[path = "chapter_tests.rs"]
mod chapter_tests;
