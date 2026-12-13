use crate::{
    projection::{live_minutes::SourceView, WorkspaceItemDto, WorkspaceProjection},
    KoeRuntime,
};
use chrono::NaiveDate;
use koe_client_services::product_store::RecordHeader;
use koe_engine::product::{build_day_timeline, DayTimelineSpan, ProductRecord, RecordMode};
use serde::Serialize;
use std::collections::BTreeSet;
use std::sync::Arc;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AllDayWorkspaceDto<'a> {
    is_active: bool,
    can_start: bool,
    is_paused: bool,
    can_pause: bool,
    can_resume: bool,
    source_label: String,
    selected_date: String,
    available_dates: Vec<String>,
    pub(super) total_recorded_ms: u64,
    pub(super) event_count: usize,
    pause_count: usize,
    gap_count: usize,
    spans: Vec<DaySpanDto>,
    review_tasks: Vec<WorkspaceItemDto<'a>>,
    review_memories: Vec<WorkspaceItemDto<'a>>,
    review_decisions: Vec<DayDecisionDto>,
    daily_review: Option<DailyReviewDto>,
}

#[derive(Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum DaySpanDto {
    Event(Box<DayEventDto>),
    Pause {
        id: String,
        record_id: String,
        start_epoch_sec: u64,
        end_epoch_sec: u64,
        duration_ms: u64,
    },
    UnrecordedGap {
        id: String,
        start_epoch_sec: u64,
        end_epoch_sec: u64,
        duration_ms: u64,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DayEventDto {
    id: String,
    title: String,
    start_epoch_sec: u64,
    end_epoch_sec: u64,
    duration_ms: u64,
    record_ids: Vec<String>,
    primary_record_id: Option<String>,
    first_segment: Option<SourceView>,
    preview: String,
    summary_points: Vec<String>,
    speakers: Vec<String>,
    segment_count: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DayDecisionDto {
    id: String,
    record_id: String,
    text: String,
    sources: Vec<SourceView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DailyReviewDto {
    overview: String,
    highlights: Vec<String>,
    sources: Vec<SourceView>,
}

impl KoeRuntime {
    pub(super) fn all_day_dates_and_selection(
        &self,
        now: u64,
        records: &[&RecordHeader],
    ) -> (String, Vec<String>, Option<NaiveDate>) {
        let today = (now > 0).then(|| self.local_date(now)).flatten();
        let mut date_set: BTreeSet<NaiveDate> = BTreeSet::new();
        if let Some(t) = today {
            date_set.insert(t);
        }
        for rec in records {
            if rec.is_live() && rec.mode() == RecordMode::AllDay {
                if let Some(d) = self.local_date(rec.created_at_epoch_sec()) {
                    date_set.insert(d);
                }
            }
        }
        if let Some(sel) = &self.selection.selected_all_day_date {
            if let Ok(parsed) = NaiveDate::parse_from_str(sel, "%Y-%m-%d") {
                date_set.insert(parsed);
            }
        }
        let available_dates: Vec<String> = date_set
            .iter()
            .rev()
            .map(|d| d.format("%Y-%m-%d").to_string())
            .collect();
        let selected_date = self
            .selection
            .selected_all_day_date
            .clone()
            .or_else(|| today.map(|d| d.format("%Y-%m-%d").to_string()))
            .or_else(|| available_dates.first().cloned())
            .unwrap_or_else(|| "1970-01-01".to_string());
        let parsed_selected = NaiveDate::parse_from_str(&selected_date, "%Y-%m-%d").ok();
        (selected_date, available_dates, parsed_selected)
    }

    pub(super) fn all_day_workspace_dto<'a>(
        &'a self,
        now: u64,
        context: &WorkspaceProjection<'a, '_>,
    ) -> (AllDayWorkspaceDto<'a>, Option<NaiveDate>) {
        let WorkspaceProjection {
            records,
            items,
            microphone,
            capture_selection,
            ..
        } = *context;
        let can_control = !self.is_quitting() && !self.store.requires_reopen();
        let cap = self.capture.view();
        let dev = self.device.view();
        let bean_can_toggle_pause = cap.all_day_is_bean
            && self.is_bean_meeting_recording()
            && !dev.ble_awaiting_stop
            && !dev.ble_quiet_draining
            && !cap.active_captures_empty;
        let is_active = cap.all_day_active;
        let is_paused =
            is_active && (cap.mic_is_paused || (cap.all_day_is_bean && dev.ble_realtime_paused));
        let can_pause = can_control
            && is_active
            && (cap.mic_can_pause || (bean_can_toggle_pause && !dev.ble_realtime_paused));
        let can_resume = can_control
            && is_active
            && ((cap.all_day_is_mic && cap.mic_is_paused)
                || (bean_can_toggle_pause && dev.ble_realtime_paused));
        let source_label = if is_active {
            if cap.all_day_is_mic {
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
        } else {
            capture_selection.label.clone()
        };

        let (selected_date, available_dates, parsed_selected) =
            self.all_day_dates_and_selection(now, records);

        let mut day_headers: Vec<&RecordHeader> = records
            .iter()
            .copied()
            .filter(|r| {
                r.is_live()
                    && r.mode() == RecordMode::AllDay
                    && parsed_selected.is_some()
                    && self.local_date(r.created_at_epoch_sec()) == parsed_selected
            })
            .collect();
        day_headers.sort_by_key(|r| {
            (
                r.created_at_epoch_sec(),
                r.all_day_ordinal().unwrap_or(0),
                r.id(),
            )
        });
        let day_hydrated: Vec<Arc<ProductRecord>> = day_headers
            .iter()
            .filter_map(|h| self.store.record(h.id()))
            .collect();
        let day_records: Vec<&ProductRecord> = day_hydrated.iter().map(Arc::as_ref).collect();

        let timeline = build_day_timeline(&day_records);
        let spans = timeline
            .spans
            .into_iter()
            .enumerate()
            .map(|(idx, span)| match span {
                DayTimelineSpan::Event(ev) => DaySpanDto::Event(Box::new(DayEventDto {
                    id: ev.id,
                    title: ev.title,
                    start_epoch_sec: ev.start_epoch_sec,
                    end_epoch_sec: ev.end_epoch_sec,
                    duration_ms: ev.duration_ms,
                    primary_record_id: ev.record_ids.first().cloned(),
                    record_ids: ev.record_ids,
                    first_segment: ev
                        .first_segment
                        .and_then(|source| self.source_view(&source.record_id, source.segment_id)),
                    preview: ev.preview,
                    summary_points: ev.summary_points,
                    speakers: ev.speakers,
                    segment_count: ev.segment_count,
                })),
                DayTimelineSpan::Pause(p) => DaySpanDto::Pause {
                    id: format!("pause-{}-{}-{}", p.record_id, p.start_epoch_sec, idx),
                    record_id: p.record_id,
                    start_epoch_sec: p.start_epoch_sec,
                    end_epoch_sec: p.end_epoch_sec,
                    duration_ms: p.duration_ms,
                },
                DayTimelineSpan::UnrecordedGap(g) => DaySpanDto::UnrecordedGap {
                    id: format!("gap-{}-{}-{}", g.start_epoch_sec, g.end_epoch_sec, idx),
                    start_epoch_sec: g.start_epoch_sec,
                    end_epoch_sec: g.end_epoch_sec,
                    duration_ms: g.duration_ms,
                },
            })
            .collect();

        let (review_tasks, review_memories) = items
            .for_day(&day_headers)
            .partition(|item| item.kind == "task");
        let (review_decisions, daily_review) = self.build_daily_review_and_decisions(&day_records);

        (
            AllDayWorkspaceDto {
                is_active,
                can_start: can_control && capture_selection.can_start && cap.is_idle,
                is_paused,
                can_pause,
                can_resume,
                source_label,
                selected_date,
                available_dates,
                total_recorded_ms: timeline.total_recorded_ms,
                event_count: timeline.event_count,
                pause_count: timeline.pause_count,
                gap_count: timeline.gap_count,
                spans,
                review_tasks,
                review_memories,
                review_decisions,
                daily_review,
            },
            parsed_selected,
        )
    }

    fn build_daily_review_and_decisions(
        &self,
        day_records: &[&ProductRecord],
    ) -> (Vec<DayDecisionDto>, Option<DailyReviewDto>) {
        let mut review_decisions = Vec::new();
        let mut overviews = Vec::new();
        let mut highlights = Vec::new();
        let mut seen_sources = BTreeSet::new();
        let mut review_sources = Vec::new();

        for rec in day_records {
            if rec.is_minutes_stale() {
                continue;
            }
            let Some(minutes) = &rec.aggregate.minutes else {
                continue;
            };
            let rec_id = rec.aggregate.recording_id.as_str();
            let ov = minutes.overview.trim();
            if !ov.is_empty() && !overviews.iter().any(|existing: &String| existing == ov) {
                overviews.push(ov.to_owned());
            }
            for topic in &minutes.topics {
                let bullet = if topic.summary.trim().is_empty() {
                    topic.title.trim().to_owned()
                } else {
                    format!("{}：{}", topic.title.trim(), topic.summary.trim())
                };
                if !bullet.is_empty() && !highlights.contains(&bullet) {
                    highlights.push(bullet);
                }
                for &sid in &topic.citations {
                    if seen_sources.insert((rec_id, sid)) {
                        if let Some(sv) = self.source_view(rec_id, sid) {
                            review_sources.push(sv);
                        }
                    }
                }
            }
            for (dec_idx, dec) in minutes.decisions.iter().enumerate() {
                let claim = dec.claim.trim();
                if !claim.is_empty() {
                    let dec_sources: Vec<SourceView> = dec
                        .citations
                        .iter()
                        .filter_map(|sid| self.source_view(rec_id, *sid))
                        .collect();
                    review_decisions.push(DayDecisionDto {
                        id: format!("decision-{rec_id}-{dec_idx}"),
                        record_id: rec_id.to_owned(),
                        text: claim.to_owned(),
                        sources: dec_sources,
                    });
                    if !highlights.iter().any(|h| h == claim) {
                        highlights.push(claim.to_owned());
                    }
                }
                for &sid in &dec.citations {
                    if seen_sources.insert((rec_id, sid)) {
                        if let Some(sv) = self.source_view(rec_id, sid) {
                            review_sources.push(sv);
                        }
                    }
                }
            }
        }

        let daily_review = if overviews.is_empty() && highlights.is_empty() {
            None
        } else {
            let overview = if !overviews.is_empty() {
                overviews.join("；")
            } else {
                highlights[0].clone()
            };
            Some(DailyReviewDto {
                overview,
                highlights,
                sources: review_sources,
            })
        };

        (review_decisions, daily_review)
    }
}
