use super::{KoeRuntime, ProcessingHub, SpeechEngine};
use crate::command::Readiness;
use koe_engine::product::MeetingAudioPolicy;

impl ProcessingHub {
    pub(crate) fn prepare_request_seq(&self) -> u64 {
        self.prepare_request_seq
    }
}

impl KoeRuntime {
    pub(crate) fn speech_blocker(&self, id: Option<&str>) -> Option<&'static str> {
        if !self.is_ios() {
            return None;
        }
        let config = self.store.state().provider;
        let engine = id
            .and_then(|id| self.store.record_header(id))
            .map_or(&config.speech_engine, |record| {
                crate::speech::record_effective_speech_engine(record, &config.speech_engine)
            });
        let state = self.speech.apple_state();
        match engine {
            SpeechEngine::AppleSpeech => match state {
                Readiness::Preparing => Some("apple_preparing"),
                Readiness::Unavailable => Some("apple_unavailable"),
                Readiness::Ready => None,
            },
            _ if config.meeting_audio_policy == MeetingAudioPolicy::LocalOnly => {
                Some(if state == Readiness::Unavailable {
                    "apple_unavailable"
                } else {
                    "cloud_selected_local_only"
                })
            }
            SpeechEngine::Cloud if !self.cloud_asr_configured() => Some("cloud_unconfigured"),
            _ => None,
        }
    }

    pub(crate) fn pending_speech_retry(&self) -> Option<&str> {
        let queue = &self.processing.auto_transcribe;
        self.processing
            .pending_retry_record_id
            .as_deref()
            .into_iter()
            .chain(queue.iter().map(String::as_str))
            .find(|id| {
                queue.contains(*id)
                    && self.store.record_header(id).is_some_and(|r| {
                        r.is_live() && !r.is_analysis_pending() && Self::transcription_incomplete(r)
                    })
                    && self.speech_blocker(Some(id)).is_some()
            })
    }

    fn speech_members<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a crate::RecordHeader> {
        let note = self.store.voice_note_for_record(id);
        note.into_iter()
            .flat_map(|n| n.members.iter().map(|m| m.record_id.as_str()))
            .chain(note.is_none().then_some(id))
            .filter_map(|id| self.store.record_header(id))
            .filter(|r| r.is_live() && !r.is_analysis_pending())
    }

    // A restored note may have no queue entry, and its entry segment may be complete.
    pub(crate) fn selected_speech_member(&self) -> Option<&str> {
        self.speech_members(self.selection.location.record.as_deref()?)
            .find(|r| Self::transcription_incomplete(r))
            .map(|r| r.id())
    }

    pub(crate) fn pending_members(&self, id: &str) -> Vec<String> {
        self.speech_members(id)
            .filter(|r| {
                self.needs_transcription(r)
                    && !self.processing.has_pending_transcription(r.id())
                    && !self.speech.record_status(r.id()).is_active_capture
            })
            .map(|r| r.id().to_owned())
            .collect()
    }

    pub(crate) fn enqueue_speech_members(&mut self, members: Vec<String>) {
        if let Some(id) = members
            .iter()
            .find(|id| self.speech_blocker(Some(id)).is_some())
        {
            self.processing.pending_retry_record_id = Some(id.clone());
        }
        self.processing.enqueue_auto_transcribe(members);
    }

    pub(crate) fn resolve_speech(
        &mut self,
        engine: &str,
        id: Option<&str>,
        allow_cloud_audio: bool,
        prepare: bool,
    ) -> Result<(), String> {
        let engine = match engine {
            "cloud" if allow_cloud_audio => SpeechEngine::Cloud,
            "cloud" => return Err("请先明确允许将录音音频上传到云端".into()),
            "apple_speech" => SpeechEngine::AppleSpeech,
            _ => return Err("无法识别语音引擎".into()),
        };
        if let Some(id) = id {
            self.store
                .record_header(id)
                .ok_or("记录不存在")?
                .ensure_live()
                .map_err(|e| e.to_string())?;
        }
        let members = id.map(|id| self.pending_members(id)).unwrap_or_default();
        let rebind: Vec<_> = members
            .iter()
            .filter(|id| {
                self.store.record_header(id).is_some_and(|r| {
                    (r.is_transcription_interrupted() || r.next_track_window_ms().is_some())
                        && r.effective_speech_engine(&engine) != &engine
                })
            })
            .cloned()
            .collect();
        let cloud = engine == SpeechEngine::Cloud;
        let was_cloud_allowed =
            self.store.state().provider.meeting_audio_policy == MeetingAudioPolicy::CloudAllowed;
        if cloud && !was_cloud_allowed {
            // Persist exclusions before a restart can observe the new cloud policy.
            self.device.defer_in_flight_auto_transcribe(&self.root)?;
        }
        let apply = |w: &mut koe_engine::product::ProductWorkspace| {
            let mut config = w.provider_configuration().clone();
            config.speech_engine = engine.clone();
            if cloud {
                config.meeting_audio_policy = MeetingAudioPolicy::CloudAllowed;
            }
            w.configure_provider(config)?;
            for id in &rebind {
                w.bind_speech_engine(id, engine.clone())?;
            }
            Ok(())
        };
        if rebind.is_empty() {
            self.commit_meta_and_items(apply)?;
        } else {
            self.commit_records(&rebind, apply)?;
        }
        if cloud {
            // Consent covers the selected members below and future audio only.
            if !was_cloud_allowed {
                self.processing.auto_transcribe.clear();
                self.processing.pending_retry_record_id = None;
            }
            self.processing.clear_audio_policy_error();
        } else if prepare || self.speech.apple_state() != Readiness::Ready {
            // A fresh check must not admit work on the previous readiness report.
            if prepare && self.speech.apple_state() == Readiness::Ready {
                self.local_asr_readiness(Readiness::Preparing, String::new())?;
            }
            self.processing.prepare_request_seq =
                self.processing.prepare_request_seq.saturating_add(1);
        }
        // A confirmed manual retry must take the explicit path, never an automatic cloud replay.
        let mut queued = Vec::new();
        for id in members {
            if cloud
                && self.cloud_asr_configured()
                && self
                    .store
                    .record_header(&id)
                    .is_some_and(|r| r.is_transcription_interrupted_or_failed())
            {
                self.start_member_transcription(&id)?;
                self.processing.dequeue_auto_transcribe(&id);
            } else {
                queued.push(id);
            }
        }
        self.enqueue_speech_members(queued);
        self.drive_analysis_queue();
        Ok(())
    }
}
