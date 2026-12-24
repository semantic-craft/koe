use super::voice_note::{Grant, Plan, Step};
use super::*;
use koe_client_services::product_store::VoiceNoteRead;

pub(super) struct NoteRequest {
    version: u64,
    progress: Value,
    grant: Grant,
}

fn stale() -> StoreError {
    StoreError::Domain(ProductError::StaleRequest)
}

fn plan<'a>(
    read: &'a VoiceNoteRead,
    version: u64,
    store: &ProductStore,
    system: &str,
) -> Result<Plan<'a>, StoreError> {
    let config = store.state().provider;
    let identity = format!(
        "{:?}",
        (
            &config.chat_endpoint,
            &config.model,
            config.llm_provider,
            config.enable_thinking
        )
    );
    Plan::new(read, version, true, &identity, system).ok_or_else(stale)
}

impl ProcessingHub {
    // Only a fresh completion event for each member permits an automatic note.
    // Waiting for another event must neither wake the worker nor block other notes.
    pub(super) fn auto_summary_ready(
        &self,
        store: &ProductStore,
        device: Option<&DeviceHub>,
        id: &str,
    ) -> bool {
        let ready = |part: &str| {
            !self.local_opus_windows.contains_key(part)
                && !device.is_some_and(|d| d.awaiting_bean_original(store, part))
                && store.record_header(part).is_none_or(|r| !r.is_analysis_pending())
        };
        let Some(note) = store.voice_note_for_record(id) else {
            return ready(id);
        };
        note.note_id == id
            && note.members.iter().all(|part| {
                self.auto_summarize.contains(&part.record_id)
                    && !self.is_transcription_pending(&part.record_id)
                    && ready(&part.record_id)
            })
    }

    pub(super) fn clear_auto_note(&mut self, store: &ProductStore, id: &str) {
        if let Some(note) = store.voice_note_for_record(id) {
            for member in &note.members {
                self.auto_summarize.remove(&member.record_id);
            }
        }
    }

    fn auto_note_valid(store: &ProductStore, id: &str) -> Result<bool, StoreError> {
        let note = store.voice_note_for_record(id).ok_or_else(stale)?;
        if note.gaps().next().is_some()
            || store.voice_note_progress(id)?.is_some()
            || store.voice_note_edition(id)?.is_some()
        {
            return Ok(false);
        }
        for member in &note.members {
            if !store.try_record(&member.record_id)?.is_some_and(|r| {
                r.ensure_live().is_ok()
                    && r.mode == RecordMode::QuickNote
                    && matches!(
                        r.origin,
                        RecordOrigin::Microphone | RecordOrigin::Bean | RecordOrigin::ImportedAudio
                    )
                    && r.has_completed_transcription()
            }) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn start_voice_note(
        &mut self,
        store: &mut ProductStore,
        job_seq: &mut JobSequence,
        id: &str,
        system: String,
        explicit: bool,
    ) -> Result<(), StartError> {
        if !explicit && !Self::auto_note_valid(store, id)? {
            return Ok(());
        }
        let read = store.voice_note_read(id)?.ok_or_else(stale)?;
        let id = &read.aggregate.recording_id;
        let version = store.voice_note_input_version(id)?.ok_or_else(stale)?;
        let config = self.chat_config(store);
        let grant = Grant::Note;
        let saved = store.voice_note_progress(id)?;
        let Step::Request { user, progress } = plan(&read, version, store, &system)?
            .start(saved.as_ref(), grant, explicit)
            .map_err(|_| stale())?
        else {
            return Err(stale().into());
        };
        let key = store.transact_voice_note_progress(id, version, Some(&progress), |w| {
            w.begin_analysis(id, AnalysisStage::Summarizing)
        })?;
        if explicit {
            self.clear_auto_note(store, id);
        }
        self.submit_note(
            job_seq,
            key,
            NoteRequest {
                version,
                progress,
                grant,
            },
            config,
            ProviderTask::Chat { system, user },
        )
        .map_err(StartError::Other)
    }

    fn submit_note(
        &mut self,
        job_seq: &mut JobSequence,
        key: RequestKey,
        note: NoteRequest,
        config: ProviderConfig,
        task: ProviderTask,
    ) -> Result<(), String> {
        let id = key.record_id.clone();
        let pending = PendingWork::Summary(key, Some(Arc::new(note)));
        let result = self.submit(
            job_seq,
            false,
            ProviderJobSpec {
                id: &id,
                config,
                task,
                timeout: Duration::from_secs(180),
                pending: pending.clone(),
            },
        );
        if let Err(error) = &result {
            self.defer_failure(job_seq, &id, pending, error);
        }
        result
    }

    pub(super) fn accept_voice_note(
        &mut self,
        ctx: &mut PollContext<'_>,
        key: &RequestKey,
        note: &NoteRequest,
        text: &str,
    ) -> Result<(), CompletionError> {
        let id = &key.record_id;
        let store = &mut *ctx.store;
        if !store
            .record_header(id)
            .is_some_and(|r| r.is_live() && r.is_pending_summary_for(key))
            || store.voice_note_entry_id(id) != Some(id.as_str())
            || store.voice_note_input_version(id)? != Some(note.version)
            || store.voice_note_progress(id)?.as_ref() != Some(&note.progress)
        {
            return Err(stale().into());
        }
        let read = store.voice_note_read(id)?.ok_or_else(stale)?;
        let system = Self::minutes_system_prompt(store, RecordMode::QuickNote);
        let config = self.chat_config(store);
        let step = plan(&read, note.version, store, &system)?
            .accept(&note.progress, note.grant, text)
            .map_err(|err| match err {
                voice_note::Error::Invalid(e) => invalid_minutes(e),
                _ => CompletionError::Save(stale()),
            })?;
        match step {
            Step::Request { user, progress } => {
                if ctx.quitting
                    || note.grant != Grant::Note
                    || !self.text_provider_configured_for(store)
                {
                    return Err(CompletionError::Invalid(
                        "录音整理已暂停，请重新整理".into(),
                    ));
                }
                store.transact_voice_note_progress(
                    id,
                    note.version,
                    Some(&progress),
                    |_| Ok(()),
                )?;
                // Submission errors are deferred to the same pending-work failure path.
                let _ = self.submit_note(
                    ctx.job_seq,
                    key.clone(),
                    NoteRequest {
                        version: note.version,
                        progress,
                        grant: note.grant,
                    },
                    config,
                    ProviderTask::Chat { system, user },
                );
            }
            Step::Complete(minutes) => {
                let sources = read
                    .aggregate
                    .spine
                    .iter()
                    .map(|s| {
                        read.source(s.id)
                            .map(|r| r.source.clone())
                            .ok_or_else(stale)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                store.publish_voice_note(id, note.version, &minutes, |w| {
                    w.complete_voice_note(key, &read.aggregate, &sources, &minutes)
                })?;
                *ctx.notice = Some("整理完成，待办与记忆等待你的确认".into());
            }
            Step::Paused(progress) => {
                store.transact_voice_note_progress(id, note.version, Some(&progress), |w| {
                    w.fail_analysis(key, "请确认后继续整理")
                })?;
            }
        }
        Ok(())
    }
}
