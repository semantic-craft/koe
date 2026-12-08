use crate::speech::CaptureOrigin;
use crate::*;
use koe_client_providers::ProviderLane;
use koe_engine::domain::UtteranceSegment;
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TranscriptLine<'a> {
    id: String,
    text: &'a str,
    original_text: Option<&'a str>,
    is_edited: bool,
    start_ms: u64,
    end_ms: u64,
    timed: bool,
    speaker: Option<&'a str>,
}

impl<'a> From<&'a UtteranceSegment> for TranscriptLine<'a> {
    fn from(line: &'a UtteranceSegment) -> Self {
        Self {
            id: line.id.to_string(),
            text: &line.text,
            original_text: line.original_text.as_deref(),
            is_edited: line.is_edited(),
            start_ms: line.start_ms,
            end_ms: line.end_ms,
            timed: line.end_ms > line.start_ms,
            speaker: line.speaker.as_deref(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourceView<'a> {
    record_id: &'a str,
    segment_id: String,
    title: String,
    quote: String,
    start_ms: u64,
}

#[derive(Serialize)]
pub(crate) struct SummarySection<'a> {
    pub title: &'a str,
    pub text: &'a str,
    pub sources: Vec<SourceView<'a>>,
}

impl KoeRuntime {
    pub(crate) fn source_view<'a>(
        &self,
        record_id: &'a str,
        segment_id: SegmentId,
    ) -> Option<SourceView<'a>> {
        let evidence = self
            .store
            .resolve_live_source(&SourceRef {
                record_id: record_id.into(),
                segment_id,
            })
            .ok()?;
        Some(SourceView {
            record_id,
            segment_id: segment_id.to_string(),
            title: evidence.title,
            quote: evidence.quote,
            start_ms: evidence.start_ms,
        })
    }

    pub(crate) fn minutes_sections<'a>(
        &self,
        record: &'a ProductRecord,
    ) -> Vec<SummarySection<'a>> {
        let aggregate = &record.aggregate;
        let Some(minutes) = &aggregate.minutes else {
            return Vec::new();
        };
        let sources = |ids: &[SegmentId]| {
            ids.iter()
                .filter_map(|id| self.source_view(&aggregate.recording_id, *id))
                .collect()
        };
        let mut sections = Vec::new();
        if !minutes.overview.is_empty() {
            sections.push(SummarySection {
                title: "摘要",
                text: &minutes.overview,
                sources: vec![],
            });
        }
        sections.extend(minutes.topics.iter().map(|topic| SummarySection {
            title: &topic.title,
            text: &topic.summary,
            sources: sources(&topic.citations),
        }));
        sections.extend(minutes.decisions.iter().map(|decision| SummarySection {
            title: "决定",
            text: &decision.claim,
            sources: sources(&decision.citations),
        }));
        sections
    }

    pub(crate) fn capture_speech(&self, record: &ProductRecord) -> Option<&speech::SpeechSession> {
        let source = match record.origin {
            RecordOrigin::Microphone => CaptureOrigin::Microphone,
            RecordOrigin::Bean => CaptureOrigin::Bean,
            _ => return None,
        };
        self.captures
            .sessions
            .get(&record.aggregate.recording_id)
            .filter(|s| s.capture_source() == Some(source))
    }
}

#[derive(Default)]
pub(crate) struct LiveMinutesSchedule {
    elapsed_ms: u64,
    first_final_at: Option<u64>,
    last_request_at: Option<u64>,
    requested_revision: u64,
}

impl LiveMinutesSchedule {
    pub(crate) fn observe_final(&mut self) {
        self.first_final_at.get_or_insert(self.elapsed_ms);
    }

    fn ready(&self, revision: u64, segments: usize) -> bool {
        if revision <= self.requested_revision || segments == 0 {
            return false;
        }
        match self.last_request_at {
            Some(last) => self.elapsed_ms.saturating_sub(last) >= 45_000,
            None => {
                segments >= 3
                    || self
                        .first_final_at
                        .is_some_and(|first| self.elapsed_ms.saturating_sub(first) >= 20_000)
            }
        }
    }

    pub(crate) fn advance_and_check_due(
        &mut self,
        elapsed_ms: u64,
        candidate: Option<(u64, usize)>,
    ) -> bool {
        self.elapsed_ms = self.elapsed_ms.saturating_add(elapsed_ms);
        let Some((revision, segments)) = candidate else {
            return false;
        };
        self.ready(revision, segments)
    }

    pub(crate) fn record_summary_dispatched(&mut self, key: &RequestKey) -> bool {
        let advanced = key.input_revision > self.requested_revision;
        self.last_request_at = Some(self.elapsed_ms);
        if advanced {
            self.requested_revision = key.input_revision;
        }
        advanced
    }
}

impl KoeRuntime {
    pub(crate) fn drive_live_minutes(&mut self, elapsed_ms: u64) {
        let can_dispatch = !self.is_quitting()
            && self.text_provider_configured()
            && !self.has_pending_in_lane(ProviderLane::Summary);
        let active_all_day_run = self
            .active_capture
            .all_day_run()
            .map(|run| run.id.as_str());
        let mut candidate = None;
        for (id, session) in &mut self.captures.sessions {
            let target = (can_dispatch && candidate.is_none())
                .then(|| {
                    if session.is_terminal()
                        || !matches!(
                            session.capture_source(),
                            Some(CaptureOrigin::Microphone | CaptureOrigin::Bean)
                        )
                    {
                        return None;
                    }
                    let record = self.store.record(id)?;
                    let included = record.is_live()
                        && (record.mode == RecordMode::Meeting
                            || record.all_day.as_ref().is_some_and(|group| {
                                active_all_day_run == Some(group.run_id.as_str())
                            }));
                    included.then_some((record.content_revision, record.aggregate.spine.len()))
                })
                .flatten();
            if session.minutes_schedule.advance_and_check_due(elapsed_ms, target) {
                candidate = Some(id.clone());
            }
        }
        let Some(id) = candidate else {
            return;
        };
        if let Err(error) = self.try_start_live_summary(&id) {
            self.set_error(error.message());
        }
    }
}
