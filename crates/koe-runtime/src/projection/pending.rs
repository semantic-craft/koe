use crate::command::{Location, Page};
use crate::{KoeRuntime, RecordHeader};
use koe_engine::product::RecordOrigin;
use serde::Serialize;

const PREVIEW_LIMIT: usize = 20;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingItem<'a> {
    record_id: &'a str,
    title: &'a str,
    reason: &'static str,
    action: &'static str,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PendingQueue<'a> {
    total_count: usize,
    items: Vec<PendingItem<'a>>,
    current_id: Option<&'a str>,
    next_id: Option<&'a str>,
}

impl KoeRuntime {
    pub(super) fn has_transcription_audio(&self, record: &RecordHeader) -> bool {
        record.owned_audio_filenames().iter().any(|name| {
            self.root
                .join("audio")
                .join(name)
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() > 0)
        })
    }

    pub(crate) fn needs_transcription(&self, part: &RecordHeader) -> bool {
        Self::transcription_incomplete(part) && self.has_transcription_audio(part)
    }

    pub(crate) fn transcription_incomplete(part: &RecordHeader) -> bool {
        !part.is_analysis_no_speech()
            && !part.is_archived()
            && (part.segment_count() == 0
                || part.is_transcription_interrupted_or_failed()
                || part.next_track_window_ms().is_some())
    }

    // Prefer an unfinished physical recording to a summary of the incomplete note.
    // Read only headers; never hydrate the entire library to build the Today view.
    fn pending_item<'a>(&'a self, entry: &'a RecordHeader) -> Option<PendingItem<'a>> {
        if entry.is_archived()
            || matches!(
                entry.origin(),
                RecordOrigin::Note | RecordOrigin::ImportedText
            )
        {
            return None;
        }
        let note = self.store.voice_note_for_record(entry.id());
        let mut transcribe = None;
        let mut has_text = false;
        let parts = note
            .into_iter()
            .flat_map(|n| n.members.iter())
            .filter_map(|m| self.store.record_header(&m.record_id));
        for part in parts
            .chain(note.is_none().then_some(entry))
            .filter(|r| r.is_live())
        {
            let id = part.id();
            if part.is_analysis_pending()
                || self.has_active_local_opus_window(part)
                || self.processing.is_transcription_pending(id)
                || self.processing.has_pending_summary(id)
                || self.speech.record_status(id).is_active_capture
                || self.device.awaiting_bean_original(&self.store, id)
            {
                return None;
            }
            has_text |= part.segment_count() != 0;
            if transcribe.is_none() && self.needs_transcription(part) {
                transcribe = Some(part);
            }
        }
        let (record, action, reason) = if let Some(part) = transcribe {
            let reason = if part.is_analysis_failed() {
                "转写失败"
            } else if part.is_analysis_interrupted() || part.next_track_window_ms().is_some() {
                "转写已中断"
            } else {
                "待转写"
            };
            (part, "transcribe", reason)
        } else if self.has_summary_review(entry) {
            (entry, "review", "新稿待复核")
        } else {
            if !has_text || !self.voice_note_members_ready(entry.id()) {
                return None;
            }
            let reason =
                if entry.is_analysis_failed() && !entry.is_transcription_interrupted_or_failed() {
                    "整理失败"
                } else if entry.is_analysis_interrupted()
                    && !entry.is_transcription_interrupted_or_failed()
                {
                    "整理已中断"
                } else if self.current_minutes_summary(entry).is_some() {
                    return None;
                } else if entry.is_minutes_stale() {
                    "原文已变更，待重新整理"
                } else {
                    "待整理"
                };
            (entry, "summarize", reason)
        };
        Some(PendingItem {
            record_id: record.id(),
            title: entry.title(),
            reason,
            action,
        })
    }

    pub(super) fn pending_queue<'a>(&'a self, entries: &[&'a RecordHeader]) -> PendingQueue<'a> {
        let current_id = self.selection.pending_id.as_deref().filter(|id| {
            self.selection.location.page == Page::Detail
                && self.selection.location.record.as_deref() == Some(*id)
        });
        let current_entry = current_id.map(|id| self.entry_id(id));
        let mut queue = PendingQueue {
            current_id,
            ..PendingQueue::default()
        };
        let mut after_current = false;
        for entry in entries {
            if let Some(item) = self.pending_item(entry) {
                queue.total_count += 1;
                if after_current && queue.next_id.is_none() {
                    queue.next_id = Some(item.record_id);
                }
                if queue.items.len() < PREVIEW_LIMIT || Some(item.record_id) == current_id {
                    queue.items.push(item);
                }
            }
            after_current |= Some(entry.id()) == current_entry;
        }
        queue
    }

    pub(crate) fn open_pending(&mut self, id: &str) -> Result<(), String> {
        let entry = self
            .store
            .record_header(self.entry_id(id))
            .filter(|r| r.is_live());
        if entry
            .and_then(|r| self.pending_item(r))
            .is_none_or(|item| item.record_id != id)
        {
            return Err("待处理录音已变化，请刷新后重试".into());
        }
        self.open_record(id, None)?;
        self.selection.pending_id = Some(id.to_owned());
        Ok(())
    }

    pub(crate) fn next_pending(&mut self, id: &str) -> Result<(), String> {
        let mut entries: Vec<_> = self.live_entries().collect();
        entries.sort_by_cached_key(|r| std::cmp::Reverse((self.entry_created_at(r), r.id())));
        let queue = self.pending_queue(&entries);
        if queue.current_id != Some(id) {
            return Err("已离开这条录音".into());
        }
        let next = queue.next_id.ok_or("已经是最后一条待处理录音")?.to_owned();
        self.selection.set_location(Location {
            page: Page::Detail,
            record: Some(next.clone()),
            segment: None,
        });
        let _ = self.ensure_opus_preview(&next);
        self.selection.pending_id = Some(next);
        Ok(())
    }
}
