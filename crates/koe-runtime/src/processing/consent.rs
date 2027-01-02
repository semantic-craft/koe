use super::{KoeRuntime, ProcessingHub};
use crate::host::platform::HostPlatformKind;
use koe_engine::product::TextSummaryConsent;

impl ProcessingHub {
    pub(super) fn permits_summary(&self, automatic: bool, id: &str) -> bool {
        automatic || self.one_time_text_summary_allowed.contains(id)
    }
}

impl KoeRuntime {
    pub(crate) fn effective_text_summary_consent(&self) -> TextSummaryConsent {
        use TextSummaryConsent::*;
        match self.store.state().provider.text_summary_consent {
            Unset if self.platform.kind == HostPlatformKind::Ios => Ask,
            Unset => Allowed,
            policy => policy,
        }
    }

    pub(crate) fn allows_auto_text_summary(&self) -> bool {
        self.effective_text_summary_consent() == TextSummaryConsent::Allowed
    }

    pub(crate) fn allows_text_summary_for_record(&self, id: &str) -> bool {
        self.processing
            .permits_summary(self.allows_auto_text_summary(), self.entry_id(id))
    }

    pub(crate) fn needs_text_summary_consent(&self, id: &str) -> bool {
        let id = self.entry_id(id);
        self.effective_text_summary_consent() == TextSummaryConsent::Ask
            && !self.allows_text_summary_for_record(id)
            && !self.processing.dismissed_text_summary_prompt.contains(id)
    }

    pub(crate) fn set_text_summary_consent(
        &mut self,
        consent: &str,
        record_id: Option<&str>,
        remember: Option<bool>,
    ) -> Result<(), String> {
        use TextSummaryConsent::*;
        let entry = record_id.map(|id| self.entry_id(id).to_owned());
        if let Some(id) = &entry {
            self.store
                .record_header(id)
                .ok_or("记录不存在")?
                .ensure_live()
                .map_err(|e| e.to_string())?;
        }
        let policy = match consent {
            "dismiss_once" => {
                let id = entry.ok_or("请选择一条录音")?;
                self.processing.dismissed_text_summary_prompt.insert(id);
                return Ok(());
            }
            "allowed" if remember == Some(false) => {
                let id = entry.as_ref().ok_or("请选择一条录音")?;
                self.processing
                    .one_time_text_summary_allowed
                    .insert(id.clone());
                None
            }
            "allowed" => Some(Allowed),
            "ask" => Some(Ask),
            "local_only" => Some(LocalOnly),
            _ => return Err("无法识别文字整理许可".into()),
        };
        if let Some(policy) = policy {
            let was_allowed = self.allows_auto_text_summary();
            self.commit_meta_and_items(|w| {
                let mut config = w.provider_configuration().clone();
                config.text_summary_consent = policy;
                w.configure_provider(config)
            })?;
            // A preference change never grants permission to replay earlier completion events.
            if policy == Allowed && !was_allowed {
                self.processing.auto_summarize.retain(|id| {
                    self.processing
                        .one_time_text_summary_allowed
                        .contains(self.store.voice_note_entry_id(id).unwrap_or(id))
                });
            }
            self.processing.one_time_text_summary_allowed.clear();
            if policy != Allowed {
                self.processing.dismissed_text_summary_prompt.clear();
                return Ok(());
            }
        }
        if let Some(id) = entry {
            self.processing.dismissed_text_summary_prompt.remove(&id);
            if !self.processing.has_pending_summary(&id) {
                if let Some(note) = self.store.voice_note_for_record(&id) {
                    for member in &note.members {
                        self.processing
                            .queue_auto_summarize(member.record_id.clone());
                    }
                } else {
                    self.processing.queue_auto_summarize(id);
                }
                self.drive_analysis_queue();
            }
        }
        Ok(())
    }
}
