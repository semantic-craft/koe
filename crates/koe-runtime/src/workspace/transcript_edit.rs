use crate::command::source_ref;
use crate::KoeRuntime;
use koe_engine::product::{
    ProductError, RecordOrigin, SpeakerName, TermAdoptionReceipt, TranscriptEditReceipt,
};

impl KoeRuntime {
    pub(crate) fn record_custody_busy_reason(&self, id: &str) -> Option<&'static str> {
        let bean_file_id = self
            .store
            .record_header(id)
            .filter(|r| r.origin() == RecordOrigin::Bean && r.file_id() > 0)
            .map(|r| r.file_id());
        if let Some(reason) = self.capture.custody_busy_reason(id, bean_file_id, &self.speech) {
            return Some(reason);
        }
        if self.device.is_record_in_flight(id, bean_file_id) {
            return Some("这条录音正在同步或保存中，请等待完成后再");
        }
        None
    }

    pub(crate) fn ensure_record_editable(&self, id: &str) -> Result<(), String> {
        if self.is_quitting() {
            return Err("应用正在保存并退出，暂不接受编辑".into());
        }
        if self.store.requires_reopen() {
            return Err("保存结果尚未确认，请重新打开工作区".into());
        }
        if let Some(prefix) = self.record_custody_busy_reason(id) {
            return Err(format!("{prefix}编辑原文"));
        }
        let record = self
            .store
            .record_header(id)
            .ok_or_else(|| ProductError::UnknownRecord.to_string())?;
        record
            .ensure_transcript_editable()
            .map_err(|e| e.to_string())?;
        if self.processing.is_transcription_pending(id) {
            return Err("这条录音正在转写中，请等待完成后再编辑原文".into());
        }
        Ok(())
    }

    pub(crate) fn can_edit_record(&self, id: &str) -> bool {
        self.ensure_record_editable(id).is_ok()
    }

    pub(crate) fn edit_segment_text(
        &mut self,
        record_id: &str,
        segment_id: &str,
        text: &str,
    ) -> Result<(), String> {
        self.ensure_record_editable(record_id)?;
        let source = source_ref(record_id, segment_id)?;
        let receipt = self.commit_record(record_id, |w| w.edit_segment_text(&source, text))?;
        self.clear_error();
        if receipt.updated_segments > 0 {
            let _ = self.reclaim_stale_summaries();
            self.drive_analysis_queue();
            self.notice = Some("已更新原文片段".into());
        }
        Ok(())
    }

    pub(crate) fn set_segment_speaker(
        &mut self,
        record_id: &str,
        segment_id: &str,
        speaker: Option<&str>,
    ) -> Result<(), String> {
        self.ensure_record_editable(record_id)?;
        let source = source_ref(record_id, segment_id)?;
        let receipt =
            self.commit_record(record_id, |w| w.set_segment_speaker(&source, speaker))?;
        self.clear_error();
        if receipt.updated_segments > 0 {
            let _ = self.reclaim_stale_summaries();
            self.drive_analysis_queue();
            self.notice = Some("已更新说话人".into());
        }
        Ok(())
    }

    pub(crate) fn rename_speaker(
        &mut self,
        record_id: &str,
        from_speaker: &str,
        to_speaker: &str,
    ) -> Result<TranscriptEditReceipt, String> {
        self.ensure_record_editable(record_id)?;
        let target = SpeakerName::parse(to_speaker).map_err(|e| e.to_string())?;
        let receipt = self.commit_record(record_id, |w| {
            w.rename_speaker(record_id, from_speaker, target.as_str())
        })?;
        self.clear_error();
        if receipt.updated_segments > 0 {
            let _ = self.reclaim_stale_summaries();
            self.drive_analysis_queue();
            self.notice = Some(format!(
                "已将 {} 段说话人更新为 {}",
                receipt.updated_segments,
                target.as_str()
            ));
        }
        Ok(receipt)
    }

    pub(crate) fn adopt_minute_term(
        &mut self,
        record_id: &str,
        term: &str,
    ) -> Result<TermAdoptionReceipt, String> {
        self.ensure_record_editable(record_id)?;
        let receipt = self.commit_record(record_id, |w| w.adopt_minute_term(record_id, term))?;
        self.clear_error();
        if receipt.updated_segments > 0 {
            let _ = self.reclaim_stale_summaries();
            self.drive_analysis_queue();
        }
        self.notice = Some(match (receipt.updated_segments, receipt.vocabulary_added) {
            (n, true) if n > 0 => format!("已修正 {n} 处原文并将「{}」加入热词", receipt.canonical_term),
            (n, false) if n > 0 => {
                format!("已修正 {n} 处原文（「{}」已在热词中）", receipt.canonical_term)
            }
            (0, true) => format!("已将「{}」加入热词", receipt.canonical_term),
            _ => format!("「{}」已在热词中", receipt.canonical_term),
        });
        Ok(receipt)
    }
}
