use super::local_asr::{LocalPhase, MAX_MESSAGE_BYTES};
use super::{LocalAsrInput, SpeechBackend, SpeechHost, SpeechPhase, SpeechSession, SpeechState};
use crate::command::{JobSequence, Readiness};
use koe_client_providers::{LiveEvent, TranscriptSegment};

impl SpeechState {
    pub(super) fn cancel_session_operations(
        &mut self,
        session: &mut SpeechSession,
        cancel_downloaded_worker: bool,
    ) {
        match &mut session.backend {
            SpeechBackend::AppleLocal {
                operations,
                active_operation,
                ..
            } => {
                for &op in operations.keys() {
                    if self.apple_owner == Some(op) {
                        self.apple_owner = None;
                    }
                    self.local_asr.cancel(op);
                }
                operations.clear();
                *active_operation = None;
            }
            SpeechBackend::DownloadedLocal { operations, .. } => {
                let had_operations = !operations.is_empty();
                operations.clear();
                if had_operations && cancel_downloaded_worker {
                    if let Some(worker) = &self.worker {
                        worker.cancel();
                    }
                }
            }
            SpeechBackend::CloudLive { .. } | SpeechBackend::CloudDeferredBatch => {}
        }
    }

    fn reset_active_local_asr_timers(&mut self) {
        for s in self.sessions.values_mut() {
            if let Some(ops) = s.local_operations_mut() {
                for op in ops.values_mut() {
                    if matches!(op.phase, LocalPhase::Active) {
                        op.elapsed_ms = 0;
                    }
                }
            }
        }
    }

    pub(crate) fn drain_local_asr_effects(&mut self) -> Vec<super::local_asr::LocalAsrEffect> {
        self.reset_active_local_asr_timers();
        self.local_asr.drain_effects()
    }

    pub(crate) fn drain_local_asr_binary(&mut self) -> Vec<u8> {
        self.reset_active_local_asr_timers();
        self.local_asr.drain_binary()
    }

    pub(crate) fn cancel_capture_speech(&mut self, id: &str) {
        if let Some(mut session) = self.sessions.remove(id) {
            let cancel_worker =
                self.preparation.is_none() && self.tracked_downloaded_operation_count() == 0;
            self.cancel_session_operations(&mut session, cancel_worker);
        }
    }

    pub(crate) fn apply_local_asr_event(
        &mut self,
        host: &mut SpeechHost<'_>,
        event: LocalAsrInput,
    ) -> Result<(), String> {
        match event {
            LocalAsrInput::Readiness { state, message } => {
                self.local_asr_readiness(state, message)?;
            }
            LocalAsrInput::Result {
                operation_id,
                text,
                start_ms,
                end_ms,
                is_final,
            } => {
                self.local_asr_result(operation_id, text, start_ms, end_ms, is_final)?;
            }
            LocalAsrInput::Finished { operation_id } => {
                self.local_asr_finished(host, operation_id);
            }
            LocalAsrInput::Failed {
                operation_id,
                message,
            } => {
                self.local_asr_failed(operation_id, message);
            }
        }
        Ok(())
    }

    fn local_asr_readiness(&mut self, state: Readiness, message: String) -> Result<(), String> {
        if message.len() > MAX_MESSAGE_BYTES {
            return Err("本机识别状态内容过大".into());
        }
        self.local_asr_state = state;
        self.local_asr_message = message;
        if state == Readiness::Unavailable {
            let ops: Vec<_> = self
                .sessions
                .values()
                .filter_map(|s| match &s.backend {
                    SpeechBackend::AppleLocal { operations, .. } => {
                        Some(operations.keys().copied())
                    }
                    _ => None,
                })
                .flatten()
                .collect();
            let err_msg = format!("本机语音识别不可用：{}", self.local_asr_message);
            for op in ops {
                self.local_asr_failed(op, err_msg.clone());
            }
        }
        Ok(())
    }

    pub(super) fn local_asr_result(
        &mut self,
        operation_id: u64,
        text: String,
        start_ms: u64,
        end_ms: u64,
        is_final: bool,
    ) -> Result<(), String> {
        let out_of_range = (|| {
            let Some(s) = self.sessions.values_mut().find(|s| {
                s.local_operations()
                    .is_some_and(|ops| ops.contains_key(&operation_id))
            }) else {
                return false;
            };
            let queued_bytes: usize = s
                .results
                .iter()
                .map(|e| match e {
                    LiveEvent::Interim { segment, .. } | LiveEvent::Final { segment, .. } => {
                        segment.text.len()
                    }
                    LiveEvent::Failed(error) => error.len(),
                    LiveEvent::Finished => 0,
                })
                .sum();
            if text.len().saturating_add(queued_bytes) > MAX_MESSAGE_BYTES
                || start_ms > end_ms
                || s.results.len() >= 1024
            {
                return true;
            }
            if text.trim().is_empty() {
                return false;
            }
            let final_meta = {
                let Some(op) = s
                    .local_operations_mut()
                    .and_then(|ops| ops.get_mut(&operation_id))
                else {
                    return false;
                };
                op.elapsed_ms = 0;
                if is_final {
                    op.draft.clear();
                    Some((op.offset_ms, op.speaker.clone()))
                } else {
                    op.draft = text.clone();
                    None
                }
            };
            if let Some((offset_ms, op_speaker)) = final_meta {
                let base = s.track_base_offset_ms.saturating_add(offset_ms);
                s.results.push_back(LiveEvent::Final {
                    sequence: operation_id
                        .saturating_mul(1_000_000_000)
                        .saturating_add(start_ms),
                    segment: TranscriptSegment {
                        start_ms: base.saturating_add(start_ms),
                        end_ms: base.saturating_add(end_ms),
                        text,
                        speaker: op_speaker.or_else(|| s.active_speaker.clone()),
                    },
                });
            }
            false
        })();
        if out_of_range {
            self.local_asr_failed(operation_id, "本机识别结果超出范围，原始录音已保留".into());
        }
        Ok(())
    }

    pub(super) fn local_asr_finished(&mut self, host: &mut SpeechHost<'_>, operation_id: u64) {
        if self.apple_owner == Some(operation_id) {
            self.apple_owner = None;
        }
        let local_asr = &mut self.local_asr;
        let started_next_track = (|| {
            let Some(s) = self.sessions.values_mut().find(|s| {
                s.local_operations()
                    .is_some_and(|ops| ops.contains_key(&operation_id))
            }) else {
                return false;
            };
            match &mut s.backend {
                SpeechBackend::AppleLocal {
                    operations,
                    active_operation,
                    ..
                } => {
                    operations.remove(&operation_id);
                    if *active_operation == Some(operation_id) {
                        *active_operation = None;
                    }
                }
                SpeechBackend::DownloadedLocal { operations, .. } => {
                    operations.remove(&operation_id);
                }
                SpeechBackend::CloudLive { .. } | SpeechBackend::CloudDeferredBatch => {}
            }
            local_asr.complete(operation_id);
            let mut next = false;
            if s.phase == SpeechPhase::Draining && !s.has_inflight_work() {
                if Self::advance_queued_file_track(s) {
                    next = true;
                } else {
                    s.results.push_back(LiveEvent::Finished);
                }
            }
            next
        })();
        if started_next_track {
            self.drive_speech_files(host);
        }
        self.drive_apple_speech(host.job_seq);
        self.drive_downloaded_speech(host.job_seq);
    }

    pub(super) fn local_asr_failed(&mut self, operation_id: u64, message: String) {
        if self.apple_owner == Some(operation_id) {
            self.apple_owner = None;
        }
        let local_asr = &mut self.local_asr;
        let apple_unavailable = self.local_asr_state == Readiness::Unavailable;
        if let Some(s) = self.sessions.values_mut().find(|s| {
            s.local_operations()
                .is_some_and(|ops| ops.contains_key(&operation_id))
        }) {
            let is_downloaded = s.is_downloaded();
            let removed = match &mut s.backend {
                SpeechBackend::AppleLocal {
                    operations,
                    active_operation,
                    ..
                } => {
                    let op = operations.remove(&operation_id);
                    if *active_operation == Some(operation_id) {
                        *active_operation = None;
                    }
                    local_asr.cancel(operation_id);
                    op
                }
                SpeechBackend::DownloadedLocal { operations, .. } => operations.remove(&operation_id),
                SpeechBackend::CloudLive { .. } | SpeechBackend::CloudDeferredBatch => None,
            };
            let is_live_peer = s.live_dual.is_some()
                && removed
                    .as_ref()
                    .is_some_and(|op| op.speaker.as_deref() == Some(super::SYSTEM_SPEAKER_LABEL));
            if is_live_peer && (is_downloaded || !apple_unavailable) {
                match &mut s.backend {
                    SpeechBackend::AppleLocal {
                        peer_pcm,
                        peer_disabled,
                        ..
                    }
                    | SpeechBackend::DownloadedLocal {
                        peer_pcm,
                        peer_disabled,
                        ..
                    } => {
                        *peer_disabled = true;
                        peer_pcm.clear();
                    }
                    SpeechBackend::CloudLive { .. } | SpeechBackend::CloudDeferredBatch => {}
                }
                if s.phase == SpeechPhase::Draining
                    && !s.has_inflight_work()
                    && !s
                        .results
                        .iter()
                        .any(|e| matches!(e, LiveEvent::Finished | LiveEvent::Failed(_)))
                {
                    s.results.push_back(LiveEvent::Finished);
                }
                return;
            }
            s.results.push_back(LiveEvent::Failed(
                message.chars().take(MAX_MESSAGE_BYTES).collect(),
            ));
        }
    }

    pub(super) fn drive_apple_speech(&mut self, job_seq: &mut JobSequence) -> bool {
        if self.apple_owner.is_some() {
            return false;
        }
        let Some((id, mut s)) = (|| {
            let id = self
                .sessions
                .iter()
                .filter(|(_, s)| {
                    !s.is_terminal()
                        && matches!(&s.backend, SpeechBackend::AppleLocal { pcm, peer_pcm, .. }
                            if !pcm.is_empty() || !peer_pcm.is_empty())
                })
                .min_by_key(|(_, s)| s.key.attempt)
                .map(|(id, _)| id.clone())?;
            self.sessions.remove_entry(&id)
        })() else {
            return false;
        };
        let finish = s.phase == SpeechPhase::Draining;
        if let Err(error) = self.flush_speech_window(job_seq, &mut s, finish) {
            s.results.push_back(LiveEvent::Failed(error));
        }
        self.sessions.insert(id, s);
        true
    }

    pub(super) fn tick_local_asr(&mut self, elapsed_ms: u64) {
        let mut timeout = Vec::new();
        for s in self.sessions.values_mut() {
            if let SpeechBackend::AppleLocal { operations, .. } = &mut s.backend {
                for op in operations.values_mut() {
                    op.elapsed_ms = op.elapsed_ms.saturating_add(elapsed_ms);
                    if op.elapsed_ms >= super::LOCAL_SESSION_TIMEOUT_MS {
                        timeout.push(op.operation_id);
                    }
                }
            }
        }
        for op in timeout {
            self.local_asr_failed(op, "本机识别响应超时，原始录音和已识别文字仍会保留".into());
        }
    }
}
