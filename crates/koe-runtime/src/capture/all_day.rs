use super::CaptureHub;
use crate::command::{CaptureOrigin, ALL_DAY_SEGMENT_MS};
use koe_client_services::product_store::{ProductStore, RecordQuery};
use koe_engine::product::AllDaySegment;
use koe_engine::{AllDayVadSegmenter, VadSegmenterConfig};

impl CaptureHub {
    pub(super) fn all_day_vad(
        &mut self,
        sample_rate: u32,
    ) -> Result<&mut AllDayVadSegmenter, String> {
        let vad = &mut self.captures.all_day_vad;
        match vad {
            Some(segmenter) => Ok(segmenter),
            None => {
                let config = VadSegmenterConfig {
                    hard_max_ms: ALL_DAY_SEGMENT_MS,
                    ..VadSegmenterConfig::default()
                };
                Ok(vad.insert(AllDayVadSegmenter::new(sample_rate, config)?))
            }
        }
    }

    pub(crate) fn all_day_group(
        &self,
        store: &ProductStore,
        origin: CaptureOrigin,
    ) -> Option<AllDaySegment> {
        let run = self.active.all_day_run_for(origin)?;
        let ordinal = store
            .query_records(RecordQuery::All)
            .into_iter()
            .filter_map(|r| r.all_day.as_ref())
            .filter(|s| s.run_id == run.id)
            .map(|s| s.ordinal)
            .max()
            .unwrap_or(0)
            + 1;
        Some(AllDaySegment {
            run_id: run.id.clone(),
            ordinal,
        })
    }
}
