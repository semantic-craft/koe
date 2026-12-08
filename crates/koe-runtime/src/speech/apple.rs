use super::local_asr::{LocalPhase, Readiness};
use super::*;
use koe_client_providers::{LiveEvent, TranscriptSegment};

impl KoeRuntime {
    fn reset_active_local_asr_timers(&mut self) {
        self.capture.with_speech_sessions_mut(|sessions| {
            for s in sessions.values_mut() {
                if let Some(ops) = s.local_operations_mut() {
                    for op in ops.values_mut() {
                        if matches!(op.phase, LocalPhase::Active) {
                            op.elapsed_ms = 0;
                        }
                    }
                }
            }
        });
    }
    /// Transfers a bounded FIFO batch of typed Apple recognition effects to its native adapter.
    pub fn drain_local_asr_effects(&mut self) -> Vec<super::local_asr::LocalAsrEffect> {
        self.reset_active_local_asr_timers();
        self.local_asr.drain_effects()
    }
    /// Transfers a bounded FIFO batch of Apple recognition effects as binary C ABI frames.
    pub fn drain_local_asr_binary(&mut self) -> Vec<u8> {
        self.reset_active_local_asr_timers();
        self.local_asr.drain_binary()
    }
    pub(crate) fn cancel_capture_speech(&mut self, id: &str) {
        if let Some(mut session) = self
            .capture
            .with_speech_sessions_mut(|sessions| sessions.remove(id))
        {
            let cancel_worker =
                self.speech.preparation.is_none() && self.tracked_downloaded_operation_count() == 0;
            self.cancel_speech_operations(&mut session, cancel_worker);
        }
    }
    pub(super) fn cancel_speech_operations(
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
                    if self.speech.apple_owner == Some(op) {
                        self.speech.apple_owner = None;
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
                    if let Some(worker) = &self.speech.worker {
                        worker.cancel();
                    }
                }
            }
            SpeechBackend::CloudLive { .. } | SpeechBackend::CloudDeferredBatch => {}
        }
    }
    pub(crate) fn local_asr_readiness(
        &mut self,
        state: Readiness,
        message: String,
    ) -> Result<(), String> {
        if message.len() > MAX_MESSAGE_BYTES {
            return Err("本机识别状态内容过大".into());
        }
        self.local_asr.state = state;
        self.local_asr.message = message;
        if state == Readiness::Unavailable {
            let ops: Vec<_> = self.capture.with_speech_sessions(|sessions| {
                sessions
                    .values()
                    .filter_map(|s| match &s.backend {
                        SpeechBackend::AppleLocal { operations, .. } => {
                            Some(operations.keys().copied())
                        }
                        _ => None,
                    })
                    .flatten()
                    .collect()
            });
            for op in ops {
                self.local_asr_failed(
                    op,
                    format!("本机语音识别不可用：{}", self.local_asr.message),
                );
            }
        }
        Ok(())
    }
    pub(crate) fn local_asr_result(
        &mut self,
        operation_id: u64,
        text: String,
        start_ms: u64,
        end_ms: u64,
        is_final: bool,
    ) -> Result<(), String> {
        enum Action {
            None,
            OutOfRange,
            PollCaptures,
        }
        let action = self.capture.with_speech_sessions_mut(|sessions| {
            let Some(s) = sessions.values_mut().find(|s| {
                s.local_operations()
                    .is_some_and(|ops| ops.contains_key(&operation_id))
            }) else {
                return Action::None;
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
                return Action::OutOfRange;
            }
            if text.trim().is_empty() {
                return Action::None;
            }
            let offset_ms = {
                let Some(op) = s
                    .local_operations_mut()
                    .and_then(|ops| ops.get_mut(&operation_id))
                else {
                    return Action::None;
                };
                op.elapsed_ms = 0;
                if is_final {
                    op.draft.clear();
                    Some(op.offset_ms)
                } else {
                    op.draft = text.clone();
                    None
                }
            };
            if let Some(offset_ms) = offset_ms {
                let base = s.track_base_offset_ms.saturating_add(offset_ms);
                s.results.push_back(LiveEvent::Final {
                    sequence: operation_id
                        .saturating_mul(1_000_000_000)
                        .saturating_add(start_ms),
                    segment: TranscriptSegment {
                        start_ms: base.saturating_add(start_ms),
                        end_ms: base.saturating_add(end_ms),
                        text,
                        speaker: s.active_speaker.clone(),
                    },
                });
                return Action::PollCaptures;
            }
            Action::None
        });
        match action {
            Action::OutOfRange => {
                self.local_asr_failed(operation_id, "本机识别结果超出范围，原始录音已保留".into());
            }
            Action::PollCaptures => {
                self.poll_captures();
            }
            Action::None => {}
        }
        Ok(())
    }
    pub(crate) fn local_asr_finished(&mut self, operation_id: u64) {
        if self.speech.apple_owner == Some(operation_id) {
            self.speech.apple_owner = None;
        }
        let local_asr = &mut self.local_asr;
        let started_next_track = self.capture.with_speech_sessions_mut(|sessions| {
            let Some(s) = sessions.values_mut().find(|s| {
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
        });
        if started_next_track {
            self.drive_speech_files();
        }
        self.poll_captures();
        self.drive_apple_speech();
        self.drive_downloaded_speech();
    }
    pub(crate) fn local_asr_failed(&mut self, operation_id: u64, message: String) {
        if self.speech.apple_owner == Some(operation_id) {
            self.speech.apple_owner = None;
        }
        let local_asr = &mut self.local_asr;
        self.capture.with_speech_sessions_mut(|sessions| {
            if let Some(s) = sessions.values_mut().find(|s| {
                s.local_operations()
                    .is_some_and(|ops| ops.contains_key(&operation_id))
            }) {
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
                        local_asr.cancel(operation_id);
                    }
                    SpeechBackend::DownloadedLocal { operations, .. } => {
                        operations.remove(&operation_id);
                    }
                    SpeechBackend::CloudLive { .. } | SpeechBackend::CloudDeferredBatch => {}
                }
                s.results.push_back(LiveEvent::Failed(
                    message.chars().take(MAX_MESSAGE_BYTES).collect(),
                ));
            }
        });
        self.poll_captures();
    }
    pub(crate) fn drive_apple_speech(&mut self) -> bool {
        if self.speech.apple_owner.is_some() {
            return false;
        }
        let Some((id, mut s)) = self.capture.with_speech_sessions_mut(|sessions| {
            let id = sessions
                .iter()
                .filter(|(_, s)| {
                    !s.is_terminal()
                        && matches!(&s.backend, SpeechBackend::AppleLocal { pcm, .. } if !pcm.is_empty())
                })
                .min_by_key(|(_, s)| s.key.attempt)
                .map(|(id, _)| id.clone())?;
            sessions.remove_entry(&id)
        }) else {
            return false;
        };
        let finish = s.phase == SpeechPhase::Draining;
        if let Err(error) = self.flush_speech_window(&mut s, finish) {
            s.results.push_back(LiveEvent::Failed(error));
        }
        self.capture
            .with_speech_sessions_mut(|sessions| sessions.insert(id, s));
        true
    }
    pub(crate) fn tick_local_asr(&mut self, elapsed_ms: u64) {
        let timeout = self.capture.with_speech_sessions_mut(|sessions| {
            let mut timeout = Vec::new();
            for s in sessions.values_mut() {
                if let SpeechBackend::AppleLocal { operations, .. } = &mut s.backend {
                    for op in operations.values_mut() {
                        op.elapsed_ms = op.elapsed_ms.saturating_add(elapsed_ms);
                        if op.elapsed_ms >= LOCAL_SESSION_TIMEOUT_MS {
                            timeout.push(op.operation_id);
                        }
                    }
                }
            }
            timeout
        });
        for op in timeout {
            self.local_asr_failed(op, "本机识别响应超时，原始录音和已识别文字仍会保留".into());
        }
    }
}
