use super::CaptureHub;
use crate::command::CaptureOrigin;
use koe_client_services::product_store::{ProductStore, RecordQuery};
use koe_engine::product::AllDaySegment;
use koe_engine::AllDayVadSegmenter;

impl CaptureHub {
    pub(super) fn all_day_vad(
        &mut self,
        sample_rate: u32,
    ) -> Result<&mut AllDayVadSegmenter, String> {
        let config = self.effective_all_day_vad_config();
        let vad = &mut self.captures.all_day_vad;
        match vad {
            Some(segmenter) => Ok(segmenter),
            None => Ok(vad.insert(AllDayVadSegmenter::new(sample_rate, config)?)),
        }
    }

    pub(crate) fn all_day_group(
        &self,
        store: &ProductStore,
        origin: CaptureOrigin,
    ) -> Option<AllDaySegment> {
        let run = self.active.all_day_run_for(origin)?;
        let ordinal = store
            .query_headers(RecordQuery::All)
            .into_iter()
            .filter_map(|r| r.all_day_ordinal_in_run(&run.id))
            .max()
            .unwrap_or(0)
            + 1;
        Some(AllDaySegment {
            run_id: run.id.clone(),
            ordinal,
        })
    }
}
