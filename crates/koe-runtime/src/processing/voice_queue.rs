use super::voice_note::{Grant, Plan, Step};
use super::*;
use koe_client_services::product_store::VoiceNoteRead;

pub(super) struct NoteRequest {
    version: u64,
    progress: Value,
    grant: Grant,
    revision: u64,
    provider: String,
    system: String,
}

impl NoteRequest {
    pub(super) fn outdated(&self, store: &ProductStore, key: &RequestKey) -> bool {
        store.state().revision != self.revision
            && (provider_identity(store) != self.provider
                || minutes_system_prompt(store, RecordMode::QuickNote) != self.system
                || store.voice_note_input_version(&key.record_id).is_ok_and(|v| v != Some(self.version)))
    }

    // Only release our own attempt. The next block can share this RequestKey.
    pub(super) fn release(&self, store: &mut ProductStore, key: &RequestKey) -> Result<(), StoreError> {
        let id = &key.record_id;
        if store.record_header(id).is_some_and(|h| h.is_pending_summary_for(key))
            && (store.voice_note_input_version(id)? != Some(self.version)
                || store.voice_note_progress(id)?.as_ref() == Some(&self.progress))
        {
            store.transact_record(id, |w| w.fail_analysis(key, "整理依据已更改，请重新整理"))?;
        }
        Ok(())
    }
}

// ProviderEvent currently carries strings. Unrecognized failures, interrupted reads,
// timeouts and cancellations must not be treated as a completed final edit.
fn known_failure(error: &str) -> bool {
    error.starts_with("问答服务返回 HTTP ")
        || matches!(error,
            "无法连接问答服务" | "问答响应超过 4 MiB 限制" | "问答服务返回无效 JSON"
            | "问答服务未返回回答" | "问答响应因长度限制被截断"
            | "问答服务未完整生成回答" | "问答服务返回空回答")
}


pub(super) fn minutes_system_prompt(store: &ProductStore, mode: RecordMode) -> String {
    build_meeting_minutes_system_prompt(
        "zh",
        &[],
        Some(MINUTES_INSTRUCTIONS),
        &store.state().provider.minutes_vocabulary,
        match mode {
            RecordMode::QuickNote => MinutesStyle::ReadingNote,
            RecordMode::Meeting => MinutesStyle::Meeting,
            RecordMode::AllDay => MinutesStyle::AllDayOutline,
        },
    )
}

fn stale() -> StoreError {
    StoreError::Domain(ProductError::StaleRequest)
}

fn provider_identity(store: &ProductStore) -> String {
    let config = store.state().provider;
    format!(
        "{:?}",
        (
            &config.chat_endpoint,
            &config.model,
            config.llm_provider,
            config.enable_thinking
        )
    )
}

fn plan<'a>(
    read: &'a VoiceNoteRead,
    version: u64,
    store: &ProductStore,
    system: &str,
) -> Result<Plan<'a>, StoreError> {
    let identity = provider_identity(store);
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

    pub(super) fn is_voice_note_source(
        store: &ProductStore,
        record: &koe_engine::product::ProductRecord,
    ) -> bool {
        match (record.mode, &record.origin) {
            (
                RecordMode::QuickNote,
                RecordOrigin::Microphone | RecordOrigin::Bean | RecordOrigin::ImportedAudio,
            ) => true,
            // Offline Bean slices share the all-day storage index. Only the
            // note created by their own transfer authorizes ordinary note processing.
            (RecordMode::AllDay, RecordOrigin::Bean) => {
                let id = &record.aggregate.recording_id;
                store.voice_note_for_record(id).is_some_and(|note| {
                    store.record_header(id).is_some_and(|h| {
                        h.is_all_day_grouped()
                            && DeviceHub::is_offline_bean_batch(&note.batch_id, h.file_id())
                    })
                })
            }
            _ => false,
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
                    && Self::is_voice_note_source(store, &r)
                    && r.has_completed_transcription()
            }) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn voice_note_members_ready_inner(
        &self,
        store: &ProductStore,
        device: &DeviceHub,
        id: &str,
    ) -> bool {
        store.voice_note_for_record(id).is_none_or(|note| {
            note.gaps().next().is_none()
                && note.members.iter().all(|member| {
                    let part = &member.record_id;
                    store.record_header(part).is_some_and(|header| {
                        !header.is_trashed()
                            && header.segment_count() > 0
                            && !header.is_analysis_pending()
                    }) && !self.is_transcription_pending(part)
                        && !self.local_opus_windows.contains_key(part)
                        && !device.awaiting_bean_original(store, part)
                })
        })
    }

    pub(super) fn start_voice_note(
        &mut self,
        store: &mut ProductStore,
        job_seq: &mut JobSequence,
        id: &str,
        explicit: bool,
    ) -> Result<(), StartError> {
        if !explicit && !Self::auto_note_valid(store, id)? {
            return Ok(());
        }
        let system = minutes_system_prompt(store, RecordMode::QuickNote);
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
                revision: store.state().revision,
                provider: provider_identity(store),
                system: system.clone(),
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
        result: Result<&str, &str>,
    ) -> Result<(), CompletionError> {
        let id = &key.record_id;
        let store = &mut *ctx.store;
        if !store
            .record_header(id)
            .is_some_and(|r| r.is_live() && r.is_pending_summary_for(key))
            || note.outdated(store, key)
            || store.voice_note_entry_id(id) != Some(id.as_str())
            || store.voice_note_input_version(id)? != Some(note.version)
            || store.voice_note_progress(id)?.as_ref() != Some(&note.progress)
        {
            return Err(stale().into());
        }
        let read = store.voice_note_read(id)?.ok_or_else(stale)?;
        let system = minutes_system_prompt(store, RecordMode::QuickNote);
        let config = self.chat_config(store);
        let plan = plan(&read, note.version, store, &system)?;
        let retry_key = (id.clone(), key.input_revision);
        let mut retry = false;
        let step = match result {
            Ok(text) => match plan.accept(&note.progress, note.grant, text) {
                Ok(step) => step,
                Err(voice_note::Error::Invalid(ref error))
                    if retryable_minutes_format(error)
                        && note.grant == Grant::Note
                        && !self.summary_validation_retried.contains(&retry_key) =>
                {
                    retry = true;
                    plan.retry_invalid(&note.progress).map_err(|_| stale())?
                }
                Err(voice_note::Error::Invalid(e)) => return Err(invalid_minutes(e)),
                Err(_) => return Err(stale().into()),
            },
            Err(error) => {
                let Some(minutes) = known_failure(error)
                    .then(|| plan.fallback(&note.progress))
                    .flatten()
                else {
                    return Err(CompletionError::Invalid(error.to_owned()));
                };
                Step::Complete(Box::new(minutes))
            }
        };
        match step {
            Step::Request { user, progress } => {
                if !self.permits_summary(ctx.allow_auto_summary, id)
                    || ctx.quitting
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
                if retry {
                    self.summary_validation_retried.insert(retry_key);
                    *ctx.notice = Some("分节格式异常，正在重试一次…".into());
                }
                // Submission errors are deferred to the same pending-work failure path.
                let _ = self.submit_note(
                    ctx.job_seq,
                    key.clone(),
                    NoteRequest {
                        version: note.version,
                        progress,
                        grant: note.grant,
                        revision: store.state().revision,
                        provider: note.provider.clone(),
                        system: system.clone(),
                    },
                    config,
                    // Only the outgoing request gets the correction. The checkpoint
                    // signature and subsequent blocks share the original instructions.
                    ProviderTask::Chat {
                        system: if retry { minutes_retry_prompt(system) } else { system },
                        user,
                    },
                );
            }
            Step::Complete(minutes) => {
                let review = store.voice_note_summary(id)?.is_some()
                    || store.try_record(id)?.is_some_and(|record| {
                        record.published_minutes().is_some() || record.writing.edited.is_some()
                    });
                if review {
                    store.transact_voice_note_progress(id, note.version, None, |w| {
                        w.stage_summary_review(key, Some((&read.aggregate, note.version)), *minutes)
                    })?;
                } else {
                    let sources = writing::global_sources(&read)?;
                    store.publish_voice_note(id, note.version, &minutes, |w| {
                        w.complete_voice_note(key, &read.aggregate, &sources, &minutes)
                    })?;
                }
                self.summary_validation_retried.remove(&retry_key);
                *ctx.notice = Some(if review {
                    "新稿已生成，请对照原稿复核".into()
                } else if result.is_err() {
                    "整篇整理未完成，已保留有原话出处的分节".into()
                } else {
                    "整理完成，待办与记忆等待你的确认".into()
                });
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

#[cfg(test)]
impl ProcessingHub {
    pub(crate) fn test_auto_note_ready(
        &self,
        store: &ProductStore,
        device: &DeviceHub,
        id: &str,
    ) -> bool {
        self.auto_summary_ready(store, Some(device), id)
            && Self::auto_note_valid(store, id).unwrap()
    }
}
