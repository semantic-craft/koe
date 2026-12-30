//! Batch recognition owns the provider route, progress checkpoints and final commit.
mod checkpoint;
mod route;

use super::{
    CompletionError, DualTranscriptionPlan, JobSequence, MultiStepTranscriptionMode, PendingWork,
    PollContext, ProcessingHub, ProviderJobSpec, StartError,
};
pub(super) use checkpoint::attach;
pub(crate) use checkpoint::{clear, completed_chunks};
use koe_client_providers::{ProviderConfig, ProviderTask};
use koe_client_services::product_store::ProductStore;
use koe_engine::product::{AnalysisStage, RequestKey, SpeechEngine, TranscriptFinal};
pub(super) use route::resolve_batch_asr_route;
#[cfg(test)]
pub(super) use route::BatchAsrRoute;
use std::{path::Path, sync::Arc, time::Duration};

impl ProcessingHub {
    pub(super) fn batch_asr_config(&self, store: &ProductStore) -> ProviderConfig {
        let cfg = store.state().provider;
        let route = resolve_batch_asr_route(cfg);
        ProviderConfig::new(
            route.endpoint,
            route.model,
            self.active_asr_key_for(store).to_owned(),
        )
        .with_asr_mode(route.mode)
        .with_vocabulary(&cfg.minutes_vocabulary)
    }

    pub(super) fn submit_cloud_transcription(
        &mut self,
        root: &Path,
        store: &mut ProductStore,
        job_seq: &mut JobSequence,
        replay_mode: bool,
        id: &str,
        (pcm16, multi_step): (Vec<u8>, Option<MultiStepTranscriptionMode>),
    ) -> Result<(), StartError> {
        let timeout = Duration::from_secs((pcm16.len() as u64 / 32_000 + 120).min(1800));
        let key = self.commit_provider_record(store, id, |w| {
            w.bind_speech_engine(id, SpeechEngine::Cloud)?;
            w.begin_analysis(id, AnalysisStage::Transcribing)
        })?;
        if let Some(mode) = multi_step {
            self.dual_transcriptions.insert(
                (key.record_id.clone(), key.attempt),
                DualTranscriptionPlan::new(mode, &pcm16),
            );
        }
        let frozen = Arc::new(self.batch_asr_config(store));
        let config = attach(
            root,
            id,
            (*frozen).clone(),
            self.dual_transcriptions
                .get(&(key.record_id.clone(), key.attempt)),
        );
        let result = self.submit(
            job_seq,
            replay_mode,
            ProviderJobSpec {
                id,
                config,
                task: ProviderTask::TranscribePcm16 { pcm16 },
                timeout,
                pending: PendingWork::Transcription(key.clone(), frozen.clone()),
            },
        );
        if let Err(error) = &result {
            self.dual_transcriptions
                .remove(&(key.record_id.clone(), key.attempt));
            self.defer_failure(job_seq, id, PendingWork::Transcription(key, frozen), error);
        } else {
            self.auto_transcribe.remove(id);
        }
        result.map_err(StartError::Other)
    }

    pub(super) fn persist_cloud_transcript(
        ctx: &mut PollContext<'_>,
        key: &RequestKey,
        provider_tag: &str,
        segments: &[koe_client_providers::TranscriptSegment],
        notice: Option<String>,
    ) -> Result<(), CompletionError> {
        if segments.is_empty() {
            ctx.store
                .transact_record(&key.record_id, |w| w.finish_transcription_no_speech(key))?;
            clear(ctx.root, &key.record_id);
            *ctx.notice = Some(notice.unwrap_or_else(|| "未识别到语音，原始录音已保留".into()));
            return Ok(());
        }
        // A failed save must leave neither half a transcript nor an advanced cursor.
        ctx.store.transact_record(&key.record_id, |w| {
            for (index, segment) in segments.iter().enumerate() {
                w.accept_transcript_with_speaker(
                    key,
                    TranscriptFinal {
                        final_id: &index.to_string(),
                        text: &segment.text,
                        start_ms: segment.start_ms,
                        end_ms: segment.end_ms,
                        provider: provider_tag,
                        speaker: segment.speaker.as_deref(),
                    },
                )?;
            }
            w.finish_transcription(key)
        })?;
        clear(ctx.root, &key.record_id);
        *ctx.notice = Some(notice.unwrap_or_else(|| "转写完成".into()));
        Ok(())
    }
}
