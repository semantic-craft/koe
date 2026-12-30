use std::collections::BTreeSet;

use crate::command::{Location, Page, Playback};

pub(crate) const DEFAULT_RECORD_WINDOW_DAYS: u32 = 7;
pub(crate) const MAX_RECORD_WINDOW_DAYS: u32 = 3650;
pub(crate) const MIN_RECORD_WINDOW_FLOOR: usize = 20;
pub(crate) const DEFAULT_RECORD_SEARCH_LIMIT: usize = 40;
pub(crate) const MAX_RECORD_SEARCH_LIMIT: usize = 100;
pub(crate) const MAX_RECORD_SEARCH_QUERY_CHARS: usize = 256;

pub(crate) struct WorkspaceSelection {
    pub location: Location,
    pub back: Vec<Location>,
    pub playback: Playback,
    pub pending_id: Option<String>,
    pub selected_quick_note_record: Option<String>,
    pub selected_all_day_date: Option<String>,
    pub selected_live_minutes_record: Option<String>,
    record_window_days: Option<u32>,
    record_search_query: String,
    record_search_limit: usize,
}

impl Default for WorkspaceSelection {
    fn default() -> Self {
        Self {
            location: Location::default(),
            back: Vec::new(),
            playback: Playback::default(),
            pending_id: None,
            selected_quick_note_record: None,
            selected_all_day_date: None,
            selected_live_minutes_record: None,
            record_window_days: Some(DEFAULT_RECORD_WINDOW_DAYS),
            record_search_query: String::new(),
            record_search_limit: DEFAULT_RECORD_SEARCH_LIMIT,
        }
    }
}

impl WorkspaceSelection {
    pub(crate) const fn record_window_days(&self) -> Option<u32> {
        self.record_window_days
    }

    pub(crate) fn record_search_query(&self) -> &str {
        &self.record_search_query
    }

    pub(crate) const fn record_search_limit(&self) -> usize {
        self.record_search_limit
    }

    pub(crate) fn set_record_window(&mut self, window_days: Option<u32>) -> Result<(), String> {
        if let Some(days) = window_days {
            if days == 0 || days > MAX_RECORD_WINDOW_DAYS {
                return Err("日期窗口范围无效".into());
            }
        }
        self.record_window_days = window_days;
        Ok(())
    }

    pub(crate) fn set_record_search(&mut self, query: &str, limit: Option<u32>) {
        let trimmed = query.trim();
        self.record_search_limit = limit.map_or(DEFAULT_RECORD_SEARCH_LIMIT, |value| {
            (value as usize).clamp(1, MAX_RECORD_SEARCH_LIMIT)
        });
        if trimmed.is_empty() {
            self.record_search_query.clear();
        } else {
            self.record_search_query = trimmed.chars().take(MAX_RECORD_SEARCH_QUERY_CHARS).collect();
        }
    }
    pub(crate) fn go(&mut self, location: Location) {
        self.back.push(self.location.clone());
        if self.back.len() > 32 {
            self.back.remove(0);
        }
        self.set_location(location);
    }

    pub(crate) fn set_location(&mut self, location: Location) {
        if self.playback.record != location.record
            || (self.location.segment.is_some() && self.location.segment != location.segment)
        {
            self.playback.missing_source_time = false;
            self.playback.record = location.record.clone();
            self.playback.lane = None;
            self.playback.request_id = self.playback.request_id.saturating_add(1);
            self.playback.position_ms = 0;
            self.playback.playing = false;
        }
        if location.page != Page::Detail || location.record != self.location.record {
            self.pending_id = None;
        }
        self.location = location;
    }

    pub(crate) fn pop_back(&mut self) {
        if let Some(location) = self.back.pop() {
            self.set_location(location);
        }
    }

    pub(crate) fn active_record_ids(&self) -> [Option<&str>; 2] {
        [
            self.location.record.as_deref(),
            self.playback.record.as_deref(),
        ]
    }

    pub(crate) fn detach_records(
        &mut self,
        removed_ids: &BTreeSet<String>,
        is_record_live: impl Fn(&str) -> bool,
    ) {
        if self
            .selected_quick_note_record
            .as_ref()
            .is_some_and(|id| removed_ids.contains(id))
        {
            self.selected_quick_note_record = None;
        }
        if self
            .selected_live_minutes_record
            .as_ref()
            .is_some_and(|id| removed_ids.contains(id))
        {
            self.selected_live_minutes_record = None;
        }
        if self
            .playback
            .record
            .as_ref()
            .is_some_and(|id| removed_ids.contains(id))
        {
            self.playback.record = None;
            self.playback.lane = None;
            self.playback.position_ms = 0;
            self.playback.playing = false;
            self.playback.request_id = self.playback.request_id.saturating_add(1);
        }
        let mut cleaned_back = Vec::with_capacity(self.back.len());
        for mut loc in std::mem::take(&mut self.back) {
            let dead_record = loc.record.as_ref().is_some_and(|id| {
                removed_ids.contains(id) || !is_record_live(id)
            });
            if dead_record {
                if loc.page == Page::Detail {
                    continue;
                }
                loc.record = None;
                loc.segment = None;
            }
            if cleaned_back.last() != Some(&loc) {
                cleaned_back.push(loc);
            }
        }
        self.back = cleaned_back;

        if self
            .location
            .record
            .as_ref()
            .is_some_and(|id| removed_ids.contains(id))
        {
            if self.location.page == Page::Detail {
                let fallback = self.back.pop().unwrap_or(Location {
                    page: Page::Records,
                    record: None,
                    segment: None,
                });
                self.set_location(fallback);
            } else {
                self.location.record = None;
                self.location.segment = None;
            }
        }
        while self.back.last() == Some(&self.location) {
            self.back.pop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_RECORD_SEARCH_LIMIT, MAX_RECORD_SEARCH_LIMIT, MAX_RECORD_SEARCH_QUERY_CHARS,
        WorkspaceSelection,
    };

    #[test]
    fn set_record_search_trims_truncates_unicode_and_clamps_limit() {
        assert_eq!(MAX_RECORD_SEARCH_QUERY_CHARS, 256);

        let mut selection = WorkspaceSelection::default();
        let long_cjk = format!("  {}  ", "音".repeat(300));
        selection.set_record_search(&long_cjk, None);
        assert_eq!(selection.record_search_query().chars().count(), 256);
        assert_eq!(selection.record_search_query(), "音".repeat(256));
        assert_eq!(selection.record_search_limit(), DEFAULT_RECORD_SEARCH_LIMIT);
        assert_eq!(selection.record_search_limit(), 40);

        selection.set_record_search(" \t\n  ", Some(0));
        assert!(selection.record_search_query().is_empty());
        assert_eq!(selection.record_search_limit(), 1);

        selection.set_record_search("  hello  ", Some(999));
        assert_eq!(selection.record_search_query(), "hello");
        assert_eq!(selection.record_search_limit(), MAX_RECORD_SEARCH_LIMIT);
        assert_eq!(selection.record_search_limit(), 100);
    }
}
