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
                    let record = store.record(id)?;
                    let included = record.is_live()
                        && (record.mode == RecordMode::Meeting
                            || record.all_day.as_ref().is_some_and(|group| {
                                active_all_day_run == Some(group.run_id.as_str())
                            }));
                    included.then_some((record.content_revision, record.aggregate.spine.len()))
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
}
