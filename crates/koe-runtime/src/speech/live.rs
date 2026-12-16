use super::dji_bleed::{merge_segments, MIC_SPEAKER_LABEL, SYSTEM_SPEAKER_LABEL};
use super::{SpeechBackend, SpeechPhase, SpeechState};
use koe_client_providers::{LiveEvent, TranscriptSegment};
use koe_client_services::{
    product_store::{ProductStore, StoreError},
    recording_assets,
};
use koe_engine::domain::SegmentId;
use koe_engine::product::{ProductError, RequestKey, TranscriptFinal};
use serde::Serialize;
use std::collections::VecDeque;
use std::path::Path;

const MAX_PENDING_CLOUD_RESULTS: usize = 64;

#[allow(clippy::too_many_arguments)]
pub(in crate::speech) fn push_cloud_live_event(
    event: LiveEvent,
    is_peer: bool,
    is_dual: bool,
    base_offset_ms: u64,
    draft: &mut String,
    own_finished: &mut bool,
    other_finished: bool,
    peer_started: bool,
    results: &mut VecDeque<LiveEvent>,
) -> (bool, bool) {
    match event {
        LiveEvent::Interim { segment, .. } => {
            if *draft != segment.text {
                draft.clone_from(&segment.text);
                return (true, false);
            }
            (false, false)
        }
        LiveEvent::Final {
            sequence,
            mut segment,
        } => {
            segment.start_ms = segment.start_ms.saturating_add(base_offset_ms);
            segment.end_ms = segment.end_ms.saturating_add(base_offset_ms);
            let seq = if is_peer {
                segment.speaker = Some(SYSTEM_SPEAKER_LABEL.to_owned());
                sequence.saturating_mul(2).saturating_add(1)
            } else if is_dual {
                segment.speaker = Some(MIC_SPEAKER_LABEL.to_owned());
                sequence.saturating_mul(2)
            } else {
                sequence
            };
            results.push_back(LiveEvent::Final {
                sequence: seq,
                segment,
            });
            (false, false)
        }
        LiveEvent::Finished => {
            *own_finished = true;
            if (!peer_started || other_finished)
                && !results
                    .iter()
                    .any(|e| matches!(e, LiveEvent::Finished | LiveEvent::Failed(_)))
            {
                results.push_back(LiveEvent::Finished);
            }
            (false, false)
        }
        LiveEvent::Failed(error) => {
            if is_peer {
                let had_draft = !draft.is_empty();
                draft.clear();
                *own_finished = true;
                if other_finished
                    && !results
                        .iter()
                        .any(|e| matches!(e, LiveEvent::Finished | LiveEvent::Failed(_)))
                {
                    results.push_back(LiveEvent::Finished);
                }
                return (had_draft, true);
            }
            results.push_back(LiveEvent::Failed(error));
            (false, false)
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LiveCaptionDto<'a> {
    record_id: &'a str,
    text: String,
    status: &'static str,
}

pub(crate) struct SpeechPollOutcome {
    pub changed: bool,
    pub final_record_ids: Vec<String>,
    pub deferred_ready_ids: Vec<String>,
    pub completed_ids: Vec<String>,
    pub drain_error: Option<String>,
    pub error_action: Option<Option<String>>,
}

fn accept_speech_final(
    store: &mut ProductStore,
    key: &RequestKey,
    delivery: &str,
    segment: &TranscriptSegment,
    provider: &str,
) -> Result<SegmentId, StoreError> {
    store.transact_record(&key.record_id, |w| {
        w.accept_transcript_with_speaker(
            key,
            TranscriptFinal {
                final_id: delivery,
                text: &segment.text,
                start_ms: segment.start_ms,
                end_ms: segment.end_ms,
                provider,
                speaker: segment.speaker.as_deref(),
            },
        )
    })
}

impl SpeechState {
    pub(crate) fn poll_sessions(
        &mut self,
        store: &mut ProductStore,
        root: &Path,
        has_pending_local_window: impl Fn(&str) -> bool,
    ) -> SpeechPollOutcome {
        let mut sessions = std::mem::take(&mut self.sessions);
        let active_downloaded_sessions = sessions
            .values()
            .filter(|s| !s.is_terminal() && s.is_downloaded())
            .count();
        let mut changed = false;
        let mut final_record_ids = Vec::new();
        let mut deferred_ready_ids = Vec::new();
        let mut completed_ids = Vec::new();
        let mut drain_error = None;
        let mut error_action = None;

        for (id, s) in &mut sessions {
            let is_dual = s.live_dual.is_some();
            if let SpeechBackend::CloudLive {
                stream,
                live_draft,
                peer_stream,
                peer_draft,
                peer_started,
                primary_finished,
                peer_finished,
                primary_base_offset_ms,
                peer_base_offset_ms,
            } = &mut s.backend
            {
                if let Some(active) = stream.as_mut() {
                    let backed_up = !s.results.is_empty();
                    let available = MAX_PENDING_CLOUD_RESULTS.saturating_sub(s.results.len());
                    for ev in active
                        .poll_up_to(available)
                        .into_iter()
                        .filter(|event| !backed_up || !matches!(event, LiveEvent::Interim { .. }))
                    {
                        let (ev_changed, _) = push_cloud_live_event(
                            ev,
                            false,
                            is_dual,
                            primary_base_offset_ms.unwrap_or(0),
                            live_draft,
                            primary_finished,
                            *peer_finished,
                            *peer_started,
                            &mut s.results,
                        );
                        changed |= ev_changed;
                    }
                }
                if let Some(peer) = peer_stream.as_mut() {
                    let backed_up = !s.results.is_empty();
                    let available = MAX_PENDING_CLOUD_RESULTS.saturating_sub(s.results.len());
                    let mut drop_peer = false;
                    for ev in peer
                        .poll_up_to(available)
                        .into_iter()
                        .filter(|event| !backed_up || !matches!(event, LiveEvent::Interim { .. }))
                    {
                        let (ev_changed, peer_failed) = push_cloud_live_event(
                            ev,
                            true,
                            is_dual,
                            peer_base_offset_ms.unwrap_or(0),
                            peer_draft,
                            peer_finished,
                            *primary_finished,
                            *peer_started,
                            &mut s.results,
                        );
                        changed |= ev_changed;
                        if peer_failed {
                            drop_peer = true;
                            break;
                        }
                    }
                    if drop_peer || *peer_finished {
                        *peer_stream = None;
                    }
                }
            }
            while let Some(event) = s.results.front() {
                let result = match event {
                    LiveEvent::Interim { segment, .. } => {
                        if let SpeechBackend::CloudLive { live_draft, .. } = &mut s.backend {
                            if *live_draft != segment.text {
                                live_draft.clone_from(&segment.text);
                                changed = true;
                            }
                        }
                        s.results.pop_front();
                        continue;
                    }
                    LiveEvent::Final { sequence, segment } => {
                        if !s.track_energy.is_empty() {
                            s.collected_finals.push(segment.clone());
                            Ok(())
                        } else if s
                            .live_dual
                            .as_mut()
                            .is_some_and(|dual| dual.should_suppress(segment))
                        {
                            Ok(())
                        } else {
                            accept_speech_final(
                                store,
                                &s.key,
                                &sequence.to_string(),
                                segment,
                                s.provider_label(),
                            )
                            .map(|_| ())
                        }
                    }
                    LiveEvent::Finished => {
                        if !s.track_energy.is_empty() && !s.collected_finals.is_empty() {
                            let mut ordered = std::mem::take(&mut s.collected_finals);
                            merge_segments(&s.track_energy, &mut ordered);
                            let provider = s.provider_label();
                            let mut commit_res = Ok(());
                            for (index, segment) in ordered.iter().enumerate() {
                                if let Err(err) = accept_speech_final(
                                    store,
                                    &s.key,
                                    &index.to_string(),
                                    segment,
                                    provider,
                                ) {
                                    commit_res = Err(err);
                                    break;
                                }
                            }
                            match commit_res {
                                Ok(()) => store
                                    .transact_record(id, |w| {
                                        if w.record(id)
                                            .is_some_and(|r| !r.aggregate.spine.is_empty())
                                            || has_pending_local_window(id)
                                        {
                                            w.finish_transcription(&s.key)
                                        } else {
                                            w.finish_transcription_no_speech(&s.key)
                                        }
                                    })
                                    .map(|_| ()),
                                Err(err) => {
                                    s.collected_finals = ordered;
                                    Err(err)
                                }
                            }
                        } else {
                            store
                                .transact_record(id, |w| {
                                    if w.record(id).is_some_and(|r| !r.aggregate.spine.is_empty())
                                        || has_pending_local_window(id)
                                    {
                                        w.finish_transcription(&s.key)
                                    } else {
                                        w.finish_transcription_no_speech(&s.key)
                                    }
                                })
                                .map(|_| ())
                        }
                    }
                    LiveEvent::Failed(error) => store
                        .transact_record(id, |w| w.fail_analysis(&s.key, error))
                        .map(|_| ()),
                };
                match result {
                    Ok(()) => {
                        changed = true;
                        error_action = Some(None);
                        match event {
                            LiveEvent::Interim { .. } => {}
                            LiveEvent::Final { .. } => {
                                s.reset_live_buffers(false, false);
                                final_record_ids.push(id.clone());
                            }
                            LiveEvent::Finished => {
                                s.reset_live_buffers(true, false);
                                let succeeded = store
                                    .record_header(id)
                                    .is_some_and(|h| h.segment_count() > 0);
                                s.phase = SpeechPhase::Completed { succeeded };
                            }
                            LiveEvent::Failed(error) => {
                                error_action = Some(Some(error.clone()));
                                s.phase = SpeechPhase::Completed { succeeded: false };
                                let cancel_worker = self.preparation.is_none()
                                    && active_downloaded_sessions == 1;
                                self.cancel_session_operations(s, cancel_worker);
                                s.reset_live_buffers(true, true);
                            }
                        }
                        s.results.pop_front();
                    }
                    Err(StoreError::Domain(
                        ProductError::StaleRequest
                        | ProductError::UnknownRecord
                        | ProductError::RecordTrashed,
                    )) => {
                        changed = true;
                        s.phase = SpeechPhase::Cancelled;
                        s.reset_live_buffers(true, false);
                        s.results.clear();
                        let cancel_worker =
                            self.preparation.is_none() && active_downloaded_sessions == 1;
                        self.cancel_session_operations(s, cancel_worker);
                        break;
                    }
                    Err(error) => {
                        let message = format!("实时文字等待保存：{error}");
                        drain_error = Some(message.clone());
                        error_action = Some(Some(message));
                        break;
                    }
                }
            }
            if s.saved && s.phase == SpeechPhase::DeferredReady {
                if recording_assets::audio_path(root, id).is_ok_and(|p| p.exists())
                    || recording_assets::opus_path(root, id).is_ok_and(|p| p.is_file())
                {
                    deferred_ready_ids.push(id.clone());
                }
            } else if s.saved && s.phase == (SpeechPhase::Completed { succeeded: true }) {
                completed_ids.push(id.clone());
            }
        }
        sessions.retain(|_, s| !(s.saved && s.phase.is_terminal() && s.results.is_empty()));
        self.sessions = sessions;
        if changed {
            self.caption_revision = self.caption_revision.wrapping_add(1);
        }
        SpeechPollOutcome {
            changed,
            final_record_ids,
            deferred_ready_ids,
            completed_ids,
            drain_error,
            error_action,
        }
    }

    pub(crate) fn bump_caption_revision(&mut self) {
        self.caption_revision = self.caption_revision.wrapping_add(1);
    }

    pub(crate) fn live_caption_dto(&self, store: &ProductStore) -> Option<LiveCaptionDto<'_>> {
        let (id, s) = self.sessions.iter().find(|(_, s)| !s.is_terminal())?;
        let cached_record = (s.drafts().next().is_none()).then(|| store.record(id)).flatten();
        let text = s
            .drafts()
            .next()
            .or_else(|| {
                cached_record
                    .as_ref()?
                    .aggregate
                    .spine
                    .last()
                    .map(|s| s.text.as_str())
            })
            .unwrap_or("");
        let status = if s.is_deferred_batch() {
            "录音结束后自动转写（非实时模型）"
        } else if s.phase == SpeechPhase::Draining {
            "正在保存最后的字幕"
        } else {
            "正在转写"
        };
        Some(LiveCaptionDto {
            record_id: id,
            text: text
                .chars()
                .rev()
                .take(120)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect(),
            status,
        })
    }

    pub(crate) fn cancel_cloud_captures(&mut self) {
        for session in self.sessions.values_mut().filter(|s| s.is_cloud()) {
            session.reset_live_buffers(true, false);
            session.results.clear();
            session.phase = SpeechPhase::Cancelled;
        }
    }
}
