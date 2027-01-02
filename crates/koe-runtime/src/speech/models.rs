use super::{ModelPreparation, ModelState, SpeechHost, SpeechModelCommand, SpeechState};
use crate::command::Readiness;
#[cfg(feature = "offline-speech")]
use koe_client_providers::OfflineSpeechWorker;
use koe_client_providers::{offline_speech_models, OfflineSpeechEvent};
use koe_client_services::product_store::ProductStore;
use koe_engine::product::SpeechEngine;
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SpeechModelDto<'a> {
    id: &'static str,
    name: &'static str,
    size_bytes: u64,
    languages: &'static [&'static str],
    state: &'a str,
    downloaded_bytes: u64,
    message: Option<&'a str>,
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SpeechSnapshotDto<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) blocker: Option<&'static str>,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub(crate) prepare_request_seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pending_retry_record_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) supports_downloaded_models: Option<bool>,
    engine: &'static str,
    model_id: Option<&'a str>,
    models: Vec<SpeechModelDto<'a>>,
    apple_state: Readiness,
    apple_message: &'a str,
}

impl SpeechState {
    pub(crate) fn apply_model_command(
        &mut self,
        store: &mut ProductStore,
        command: SpeechModelCommand<'_>,
        notice: &mut Option<String>,
    ) -> Result<(), String> {
        match command {
            SpeechModelCommand::Configure {
                engine,
                model_id,
                replay_mode,
            } => self.configure_speech(store, engine, model_id, replay_mode),
            SpeechModelCommand::Prepare {
                model_id,
                replay_mode,
            } => self.prepare_speech_model(model_id, replay_mode),
            SpeechModelCommand::Cancel => {
                self.cancel_speech_model(notice);
                Ok(())
            }
        }
    }

    fn configure_speech(
        &mut self,
        store: &mut ProductStore,
        engine: &str,
        model_id: Option<String>,
        replay_mode: bool,
    ) -> Result<(), String> {
        let engine = match engine {
            "apple_speech" => SpeechEngine::AppleSpeech,
            "cloud" => SpeechEngine::Cloud,
            "downloaded" => {
                let id = model_id.unwrap_or_else(|| "sensevoice-small".into());
                if !offline_speech_models().iter().any(|m| m.id == id) {
                    return Err("未找到此语音模型".into());
                }
                SpeechEngine::Downloaded(id)
            }
            _ => return Err("无法识别语音引擎".into()),
        };
        #[cfg(feature = "offline-speech")]
        let leaving_offline = matches!(
            store.state().provider.speech_engine,
            SpeechEngine::Downloaded(_)
        ) && !matches!(engine, SpeechEngine::Downloaded(_));
        store
            .transact_meta_and_items(|w| {
                let mut c = w.provider_configuration().clone();
                c.speech_engine = engine.clone();
                w.configure_provider(c)
            })
            .map_err(|e| e.to_string())?;
        #[cfg(feature = "offline-speech")]
        if leaving_offline
            && !self.has_active_downloaded_session()
            && self
                .worker
                .as_ref()
                .is_some_and(OfflineSpeechWorker::unload)
        {
            // A switch back can arrive before the worker acknowledges the unload.
            if let Some(id) = self.loaded_model_id.clone() {
                self.update_residency(id, false);
            }
        }
        if let SpeechEngine::Downloaded(id) = engine {
            if !self.model_available(&id) && self.models.get(&id).is_some_and(|s| s.bytes > 0) {
                self.prepare_speech_model(&id, replay_mode)?;
            }
        }
        Ok(())
    }

    fn has_active_downloaded_session(&self) -> bool {
        self.sessions
            .values()
            .any(|s| s.is_downloaded() && !s.is_terminal())
    }

    fn prepare_speech_model(&mut self, id: &str, replay_mode: bool) -> Result<(), String> {
        if replay_mode {
            return Ok(());
        }
        if !offline_speech_models().iter().any(|m| m.id == id) {
            return Err("未找到此语音模型".into());
        }
        if self.preparation.is_some() {
            return Err("请等待当前模型准备结束；取消后也需等待后台确认".into());
        }
        if self.has_active_downloaded_session() {
            return Err("请等待当前本机转写结束后切换模型".into());
        }
        let worker = self.ensure_worker()?;
        worker.prepare(id)?;
        self.preparation = Some(ModelPreparation {
            id: id.into(),
            cancelled: false,
        });
        self.loaded_model_id = None;
        self.unloaded_model_id = None;
        for state in self.models.values_mut().filter(|s| s.state == "ready") {
            state.state = "downloaded".into();
        }
        self.models.insert(
            id.into(),
            ModelState {
                state: "preparing".into(),
                bytes: 0,
                message: None,
            },
        );
        Ok(())
    }

    fn cancel_speech_model(&mut self, notice: &mut Option<String>) {
        if self.has_active_downloaded_session() {
            *notice = Some("请先结束当前本机转写".into());
            return;
        }
        if let Some(preparation) = &mut self.preparation {
            preparation.cancelled = true;
        }
        self.loaded_model_id = None;
        self.unloaded_model_id = None;
        for state in self.models.values_mut().filter(|s| s.state == "ready") {
            state.state = "downloaded".into();
        }
        if let Some(worker) = &self.worker {
            worker.cancel();
        }
        for state in self
            .models
            .values_mut()
            .filter(|s| s.state == "preparing")
        {
            state.state = "missing".into();
            state.message = Some("已取消准备".into());
        }
    }

    pub(crate) fn apple_state(&self) -> Readiness {
        self.local_asr_state
    }

    pub(crate) fn speech_dto<'a>(&'a self, store: &'a ProductStore) -> SpeechSnapshotDto<'a> {
        let engine = &store.state().provider.speech_engine;
        SpeechSnapshotDto {
            blocker: None,
            prepare_request_seq: 0,
            pending_retry_record_id: None,
            supports_downloaded_models: None,
            engine: engine.as_str(),
            model_id: match engine {
                SpeechEngine::Downloaded(id) => Some(id.as_str()),
                _ => None,
            },
            models: offline_speech_models()
                .iter()
                .map(|m| {
                    let s = self.models.get(m.id);
                    SpeechModelDto {
                        id: m.id,
                        name: m.name,
                        size_bytes: m.size_bytes,
                        languages: m.languages,
                        state: s.map_or("missing", |s| s.state.as_str()),
                        downloaded_bytes: s.map_or(0, |s| s.bytes),
                        message: s.and_then(|s| s.message.as_deref()),
                    }
                })
                .collect(),
            apple_state: self.local_asr_state,
            apple_message: &self.local_asr_message,
        }
    }

    #[cfg(feature = "offline-speech")]
    pub(super) fn update_residency(&mut self, id: String, resident: bool) {
        if !self.model_available(&id) {
            return;
        }
        if let Some(model) = self.models.get_mut(&id) {
            model.state = if resident { "ready" } else { "downloaded" }.into();
        }
        if resident {
            self.loaded_model_id = Some(id);
            self.unloaded_model_id = None;
        } else {
            self.loaded_model_id = None;
            self.unloaded_model_id = Some(id);
        }
    }

    pub(super) fn poll_offline_speech(&mut self, host: &mut SpeechHost<'_>) -> bool {
        let Some(worker) = &self.worker else {
            return false;
        };
        #[cfg(feature = "offline-speech")]
        let (events, change) = worker.poll_with_residency();
        #[cfg(not(feature = "offline-speech"))]
        let events = worker.poll();
        let changed = !events.is_empty();
        for event in events {
            self.accept_offline_speech_event(host, event);
        }
        #[cfg(feature = "offline-speech")]
        if let Some((model_id, resident)) = change {
            self.update_residency(model_id, resident);
            return true;
        }
        changed
    }

    #[cfg(all(test, feature = "offline-speech"))]
    pub(crate) fn test_poll_offline_speech(&mut self, host: &mut SpeechHost<'_>) -> bool {
        self.poll_offline_speech(host)
    }

    pub(crate) fn accept_offline_speech_event(
        &mut self,
        host: &mut SpeechHost<'_>,
        event: OfflineSpeechEvent,
    ) {
        match event {
            OfflineSpeechEvent::Preparing {
                model_id,
                downloaded_bytes,
                ..
            } => {
                if !self
                    .preparation
                    .as_ref()
                    .is_some_and(|p| p.id == model_id && !p.cancelled)
                {
                    return;
                }
                self.models.insert(
                    model_id,
                    ModelState {
                        state: "preparing".into(),
                        bytes: downloaded_bytes,
                        message: None,
                    },
                );
            }
            OfflineSpeechEvent::Ready { model_id } => {
                if !self.complete_model_preparation(&model_id) {
                    return;
                }
                self.loaded_model_id = Some(model_id.clone());
                for state in self.models.values_mut().filter(|s| s.state == "ready") {
                    state.state = "downloaded".into();
                }
                let bytes = offline_speech_models()
                    .iter()
                    .find(|m| m.id == model_id)
                    .map_or(0, |m| m.size_bytes);
                self.models.insert(
                    model_id,
                    ModelState {
                        state: "ready".into(),
                        bytes,
                        message: None,
                    },
                );
            }
            OfflineSpeechEvent::PreparationFailed { model_id, error } => {
                if !self.complete_model_preparation(&model_id) {
                    return;
                }
                self.loaded_model_id = None;
                self.unloaded_model_id = None;
                self.models.insert(
                    model_id,
                    ModelState {
                        state: "failed".into(),
                        bytes: 0,
                        message: Some(error),
                    },
                );
            }
            OfflineSpeechEvent::TranscriptionFailed {
                operation_id,
                error,
            } => self.local_asr_failed(operation_id, error),
            OfflineSpeechEvent::Transcribed {
                operation_id,
                text,
                segments,
            } => {
                if segments.is_empty() && !text.trim().is_empty() {
                    let duration_ms = self
                        .sessions
                        .values()
                        .find_map(|s| {
                            s.local_operations()
                                .and_then(|ops| ops.get(&operation_id))
                                .map(|o| o.duration_ms)
                        })
                        .unwrap_or(0);
                    let _ = self.local_asr_result(operation_id, text, 0, duration_ms, true);
                } else {
                    for segment in segments {
                        let _ = self.local_asr_result(
                            operation_id,
                            segment.text,
                            segment.start_ms,
                            segment.end_ms,
                            true,
                        );
                    }
                }
                self.local_asr_finished(host, operation_id);
            }
        }
    }

    fn complete_model_preparation(&mut self, id: &str) -> bool {
        if self.preparation.as_ref().is_some_and(|p| p.id == id) {
            return self.preparation.take().is_some_and(|p| !p.cancelled);
        }
        false
    }
}
