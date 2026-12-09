use super::CaptureHub;
use crate::command::CaptureOrigin;
use crate::speech::SpeechState;
use koe_client_services::product_store::ProductStore;
use koe_engine::product::{RecordMode, RequestKey};

#[derive(Default)]
pub(super) struct LiveMinutesSchedule {
    elapsed_ms: u64,
    first_final_at: Option<u64>,
    last_request_at: Option<u64>,
    requested_revision: u64,
}

impl LiveMinutesSchedule {
    fn observe_final(&mut self) {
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

    fn advance_and_check_due(&mut self, elapsed_ms: u64, candidate: Option<(u64, usize)>) -> bool {
        self.elapsed_ms = self.elapsed_ms.saturating_add(elapsed_ms);
        let Some((revision, segments)) = candidate else {
            return false;
        };
        self.ready(revision, segments)
    }

    fn next_delay_ms(&self, revision: u64, segments: usize) -> Option<u64> {
        if revision <= self.requested_revision || segments == 0 {
            return None;
        }
        match self.last_request_at {
            Some(last) => Some(45_000u64.saturating_sub(self.elapsed_ms.saturating_sub(last))),
            None if segments >= 3 => Some(0),
            None => self
                .first_final_at
                .map(|first| 20_000u64.saturating_sub(self.elapsed_ms.saturating_sub(first))),
        }
    }

    fn record_summary_dispatched(&mut self, key: &RequestKey) {
        self.last_request_at = Some(self.elapsed_ms);
        if key.input_revision > self.requested_revision {
            self.requested_revision = key.input_revision;
        }
    }
}

impl CaptureHub {
    pub(crate) fn observe_live_minutes_final(&mut self, id: &str) {
        self.minutes_schedules
            .entry(id.to_owned())
            .or_default()
            .observe_final();
    }

    pub(crate) fn prune_live_minutes_schedules(&mut self, speech: &SpeechState) {
        self.minutes_schedules
            .retain(|id, _| speech.record_status(id).has_session);
    }

    pub(crate) fn record_live_summary_dispatched(
        &mut self,
        id: &str,
        key: &RequestKey,
        speech: &SpeechState,
    ) {
        if speech.record_status(id).has_session {
            self.minutes_schedules
                .entry(id.to_owned())
                .or_default()
                .record_summary_dispatched(key);
        }
    }

    pub(crate) fn advance_live_minutes(
        &mut self,
        store: &ProductStore,
        speech: &SpeechState,
        elapsed_ms: u64,
        can_dispatch: bool,
    ) -> Option<String> {
        let active_all_day_run = self.active.all_day_run().map(|run| run.id.as_str());
        let mut candidate = None;
        for summary in speech.session_summaries() {
            let id = summary.id;
            let is_terminal = summary.is_terminal;
            let capture_source = summary.source;
            let target = (can_dispatch && candidate.is_none())
                .then(|| {
                    if is_terminal
                        || !matches!(
                            capture_source,
                            Some(CaptureOrigin::Microphone | CaptureOrigin::Bean)
                        )
                    {
                        return None;
                    }
                    let record = store.record_header(id)?;
                    let included = record.is_live()
                        && (record.mode() == RecordMode::Meeting
                            || (active_all_day_run.is_some()
                                && record.all_day_run_id() == active_all_day_run));
                    included.then_some((record.content_revision(), record.segment_count()))
                })
                .flatten();
            let due = self
                .minutes_schedules
                .entry(id.clone())
                .or_default()
                .advance_and_check_due(elapsed_ms, target);
            if due {
                candidate = Some(id.clone());
            }
        }
        candidate
    }

    pub(crate) fn next_timer_delay_ms(
        &self,
        store: &ProductStore,
        speech: &SpeechState,
        can_dispatch_live_minutes: bool,
    ) -> Option<u64> {
        if !self.captures.bean_frames.is_empty() {
            return Some(0);
        }
        if !can_dispatch_live_minutes {
            return None;
        }
        let active_all_day_run = self.active.all_day_run().map(|run| run.id.as_str());
        let default_schedule = LiveMinutesSchedule::default();
        let mut best: Option<u64> = None;
        for summary in speech.session_summaries() {
            if summary.is_terminal
                || !matches!(
                    summary.source,
                    Some(CaptureOrigin::Microphone | CaptureOrigin::Bean)
                )
            {
                continue;
            }
            let Some(record) = store.record_header(summary.id) else {
                continue;
            };
            let included = record.is_live()
                && (record.mode() == RecordMode::Meeting
                    || (active_all_day_run.is_some()
                        && record.all_day_run_id() == active_all_day_run));
            if !included {
                continue;
            }
            let schedule = self
                .minutes_schedules
                .get(summary.id)
                .unwrap_or(&default_schedule);
            if let Some(delay) =
                schedule.next_delay_ms(record.content_revision(), record.segment_count())
            {
                best = Some(best.map_or(delay, |cur| cur.min(delay)));
            }
        }
        best
    }
}
