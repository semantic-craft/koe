use std::collections::{BTreeSet, HashSet};

use crate::host::selection::MIN_RECORD_WINDOW_FLOOR;
use crate::projection::LiveRecordRowDto;
use crate::{KoeRuntime, RecordHeader, RecordQuery};
use koe_client_services::product_store::{
    ProductStore, RecordSearchCategory, RecordSearchMatch, VoiceNoteSummary,
};
use koe_engine::context::{tokenize_for_query, SearchFilter};
use koe_engine::product::{RecordMode, SearchScope};
use serde::Serialize;

const SECONDS_PER_DAY: u64 = 86_400;
const MAX_SEARCH_SNIPPET_CHARS: usize = 160;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RecordWindowDto<'a> {
    window_days: Option<u32>,
    loaded_count: usize,
    total_live_count: usize,
    has_more: bool,
    oldest_loaded_epoch_sec: Option<u64>,
    distinct_projects: Vec<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RecordSearchDto<'a> {
    query: &'a str,
    total_hits: usize,
    hits: Vec<RecordSearchHitDto<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RecordSearchHitDto<'a> {
    record: LiveRecordRowDto<'a>,
    category: RecordSearchCategory,
    matched_segment_id: Option<String>,
    snippet: String,
    start_ms: Option<u64>,
}

pub(super) struct RecordWindowFilter<'a> {
    store: &'a ProductStore,
    window_days: Option<u32>,
    cutoff_epoch_sec: Option<u64>,
    pinned_ids: BTreeSet<&'a str>,
}

impl<'a> RecordWindowFilter<'a> {
    pub(super) fn filter_records<'r>(
        &self,
        sorted_live: &[&'r RecordHeader],
        extra_pinned: Option<&HashSet<&str>>,
    ) -> Vec<&'r RecordHeader> {
        let Some(cutoff) = self.cutoff_epoch_sec else {
            return sorted_live.to_vec();
        };
        if sorted_live.len() <= MIN_RECORD_WINDOW_FLOOR {
            return sorted_live.to_vec();
        }
        sorted_live
            .iter()
            .copied()
            .enumerate()
            .filter(|(index, record)| {
                *index < MIN_RECORD_WINDOW_FLOOR
                    || entry_created_at_in_store(self.store, record) >= cutoff
                    || self.pinned_ids.contains(record.id())
                    || extra_pinned.is_some_and(|extra| extra.contains(record.id()))
            })
            .map(|(_, record)| record)
            .collect()
    }
}

fn entry_created_at_in_store(store: &ProductStore, record: &RecordHeader) -> u64 {
    let created = record.created_at_epoch_sec();
    if record.mode() != RecordMode::AllDay {
        return created;
    }
    // Offline Bean timestamps each slice. Its source clock survives a change of entry.
    store
        .voice_note_for_record(record.id())
        .and_then(|note| note.members.iter().find(|m| m.record_id == record.id()))
        .map_or(created, |m| created.saturating_sub(m.start_ms / 1_000))
}

// Only remove a repeated heading at a word or punctuation boundary. A shared
// prefix can be part of a distinct topic, especially in Chinese.
fn without_heading<'a>(text: &'a str, heading: &str) -> &'a str {
    let Some(rest) = text.strip_prefix(heading).filter(|_| !heading.is_empty()) else {
        return text;
    };
    // A period or hyphen can belong to a number, version or compound word.
    // Only consume it as a delimiter when it stands alone.
    let separator = |c: char| c.is_whitespace() || "：:，,。—·、；;".contains(c);
    let body = rest.trim_start_matches(separator);
    if let Some(tail) = body.strip_prefix(['.', '-']) {
        if tail.is_empty() || tail.starts_with(char::is_whitespace) {
            return tail.trim_start_matches(separator);
        }
    }
    if body.is_empty() || body.len() < rest.len() {
        body
    } else {
        text
    }
}

fn preview_part(text: &str) -> &str {
    let body = text.trim_end_matches(['。', '.', '…', '：', ':', ' ']);
    let lead = body.strip_prefix("本次").unwrap_or(body);
    let lead = lead
        .strip_prefix("讨论")
        .or_else(|| lead.strip_prefix("会议"))
        .unwrap_or(lead);
    if body.is_empty()
        || matches!(
            lead,
            "主要围绕" | "围绕" | "主要讨论了" | "讨论了" | "主要内容"
        )
    {
        ""
    } else {
        text
    }
}

pub(super) fn summary_preview(name: &str, minutes: &VoiceNoteSummary) -> Option<String> {
    let topic = preview_part(without_heading(&minutes.title, name));
    let overview = preview_part(without_heading(&minutes.overview, name));
    let preview = if overview.contains(topic) {
        overview.to_owned()
    } else if topic.contains(overview.trim_end_matches(['。', '.'])) {
        topic.to_owned()
    } else {
        format!("{topic} · {overview}")
    };
    let line = preview.split_whitespace().collect::<Vec<_>>().join(" ");
    (!line.is_empty()).then(|| truncate_snippet(&line, MAX_SEARCH_SNIPPET_CHARS))
}

fn truncate_snippet(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let mut out: String = head.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        head
    }
}

// Leave enough context on both sides of a matching term, including near
// the end of a long utterance. Stems are useful when "planning" found "planned".
fn search_snippet(text: &str, lower_query: &str) -> String {
    let text = text.trim();
    let len = text.chars().count();
    if len <= MAX_SEARCH_SNIPPET_CHARS {
        return text.to_owned();
    }
    let folded = text.to_lowercase();
    let found = folded
        .find(lower_query)
        .map(|pos| (pos, lower_query.chars().count()))
        .or_else(|| {
            tokenize_for_query(lower_query)
                .into_iter()
                .filter_map(|term| folded.find(&term).map(|pos| (pos, term.chars().count())))
                .max_by_key(|&(_, width)| width)
        });
    let Some((pos, width)) = found else {
        return truncate_snippet(text, MAX_SEARCH_SNIPPET_CHARS);
    };
    let mut bytes = 0;
    let at = text
        .chars()
        .take_while(|c| {
            bytes += c.to_lowercase().map(char::len_utf8).sum::<usize>();
            bytes <= pos
        })
        .count();
    let available = MAX_SEARCH_SNIPPET_CHARS - 2;
    let start = at
        .saturating_sub(available.saturating_sub(width) / 2)
        .min(len - available);
    if start == 0 {
        return truncate_snippet(text, MAX_SEARCH_SNIPPET_CHARS);
    }
    let mut snippet = String::from("…");
    snippet.extend(text.chars().skip(start).take(available));
    if start + available < len {
        snippet.push('…');
    }
    snippet
}

impl KoeRuntime {
    pub(crate) fn live_entries(&self) -> impl Iterator<Item = &RecordHeader> {
        let mut seen = HashSet::new();
        self.store
            .query_headers(RecordQuery::Live)
            .into_iter()
            .filter_map(move |record| {
                let Some(note) = self.store.voice_note_for_record(record.id()) else {
                    return Some(record);
                };
                // Resolve the first visible fallback once, even when the original entry is in trash.
                if !seen.insert(note.note_id.as_str()) {
                    return None;
                }
                self.store
                    .record_header(self.store.voice_note_entry_id(record.id())?)
            })
    }

    pub(super) fn is_all_day_event(&self, record: &RecordHeader) -> bool {
        crate::processing::daily_rollup::is_all_day_event(&self.store, record)
    }

    pub(crate) fn entry_created_at(&self, record: &RecordHeader) -> u64 {
        entry_created_at_in_store(&self.store, record)
    }

    pub(crate) fn entry_duration_ms(
        &self,
        record: &RecordHeader,
        live_record_id: Option<&str>,
        live_duration_ms: u64,
    ) -> u64 {
        if let Some(note) = self.store.voice_note_for_record(record.id()) {
            return note.source_duration_ms;
        }
        if Some(record.id()) == live_record_id {
            record.duration_ms().max(live_duration_ms)
        } else {
            record.duration_ms()
        }
    }

    pub(super) fn current_minutes_summary(
        &self,
        record: &RecordHeader,
    ) -> Option<VoiceNoteSummary> {
        let edition = self.edition_preview(record);
        if edition.is_some() || self.requires_whole_note(record) {
            return edition;
        }
        if record.is_minutes_stale() {
            return None;
        }
        self.store.minutes_summary(record.id()).map(|summary| VoiceNoteSummary {
            title: summary.title().to_owned(),
            overview: summary.overview().to_owned(),
        })
    }

    pub(super) fn window_cutoff_epoch_sec(&self, now: u64) -> Option<u64> {
        let days = self.selection.record_window_days()?;
        (now > 0).then(|| now.saturating_sub(u64::from(days).saturating_mul(SECONDS_PER_DAY)))
    }

    pub(super) fn window_in_range_count(&self, now: u64) -> Option<usize> {
        let cutoff = self.window_cutoff_epoch_sec(now)?;
        Some(
            self.live_entries()
                .filter(|r| self.entry_created_at(r) >= cutoff)
                .count(),
        )
    }

    fn pinned_record_ids<'a>(&'a self, live_record_id: Option<&'a str>) -> BTreeSet<&'a str> {
        let mut pinned = BTreeSet::new();
        for id in [
            self.selection.location.record.as_deref(),
            self.selection.playback.record.as_deref(),
            self.selection.selected_quick_note_record.as_deref(),
            self.selection.selected_live_minutes_record.as_deref(),
            live_record_id,
        ]
        .into_iter()
        .flatten()
        {
            pinned.insert(id);
        }
        if let SearchScope::Record(id) = self.store.state().ask_scope {
            pinned.insert(id.as_str());
        }
        let cap = self.capture.view();
        for id in [
            cap.active_mic_record_id,
            cap.dji_quicknote_record_id,
            cap.first_active_bean_record_id,
        ]
        .into_iter()
        .flatten()
        {
            pinned.insert(id);
        }
        pinned.extend(self.capture.active_capture_record_ids());
        pinned.extend(self.speech.session_ids());
        pinned
    }

    pub(super) fn build_record_window_filter<'a>(
        &'a self,
        now: u64,
        live_record_id: Option<&'a str>,
    ) -> RecordWindowFilter<'a> {
        RecordWindowFilter {
            store: &self.store,
            window_days: self.selection.record_window_days(),
            cutoff_epoch_sec: self.window_cutoff_epoch_sec(now),
            pinned_ids: self
                .pinned_record_ids(live_record_id)
                .into_iter()
                .map(|id| self.entry_id(id))
                .collect(),
        }
    }

    pub(crate) fn entry_segment_count(&self, record: &RecordHeader) -> usize {
        self.store
            .voice_note_for_record(record.id())
            .map_or_else(|| record.segment_count(), |note| {
                note.members
                    .iter()
                    .filter_map(|m| self.store.record_header(&m.record_id))
                    .filter(|h| h.is_live())
                    .map(RecordHeader::segment_count)
                    .sum()
            })
    }

    pub(crate) fn entry_minutes_preview(&self, record: &RecordHeader) -> (bool, Option<String>) {
        let summary = self.current_minutes_summary(record);
        let preview = summary.as_ref().and_then(|s| summary_preview(record.title(), s));
        (summary.is_some(), preview)
    }

    fn entry_row_dto<'a>(
        &'a self,
        record: &'a RecordHeader,
        live_record_id: Option<&str>,
        live_duration_ms: u64,
    ) -> LiveRecordRowDto<'a> {
        let mut row = self.live_record_row_dto(record, live_record_id, live_duration_ms);
        if let Some(note) = self.store.voice_note_for_record(record.id()) {
            row.created_at_epoch_sec = self.entry_created_at(record);
            row.duration_ms = note.source_duration_ms;
            row.mode = RecordMode::QuickNote.as_str();
            row.run_id = None;
            row.ordinal = None;
            row.segment_count = self.entry_segment_count(record);
        }
        row
    }

    pub(super) fn project_records_and_search<'a>(
        &'a self,
        entries: &[&'a RecordHeader],
        window: &RecordWindowFilter<'a>,
        live_record_id: Option<&str>,
        live_duration_ms: u64,
    ) -> (
        Vec<LiveRecordRowDto<'a>>,
        RecordWindowDto<'a>,
        RecordSearchDto<'a>,
    ) {
        let total_live_count = entries.len();
        let distinct_projects: Vec<&'a str> = entries
            .iter()
            .filter_map(|record| record.project().filter(|name| !name.is_empty()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let projected = window.filter_records(entries, None);
        let oldest_loaded_epoch_sec = projected
            .iter()
            .map(|record| self.entry_created_at(record))
            .min();
        let rows: Vec<LiveRecordRowDto<'a>> = projected
            .iter()
            .map(|record| self.entry_row_dto(record, live_record_id, live_duration_ms))
            .collect();
        let loaded_count = rows.len();
        let record_window = RecordWindowDto {
            window_days: window.window_days,
            loaded_count,
            total_live_count,
            has_more: loaded_count < total_live_count,
            oldest_loaded_epoch_sec,
            distinct_projects,
        };
        let record_search = self.project_record_search(live_record_id, live_duration_ms);
        (rows, record_window, record_search)
    }

    // These fields are intentionally outside the sentence index. Match them
    // once per logical recording, without attributing a hand edit to a source.
    fn matched_writing(
        &self,
        entry: &RecordHeader,
        lower: &str,
        filter: &SearchFilter,
    ) -> Option<RecordSearchMatch> {
        if lower.is_empty() || filter.normalized_speaker().is_some() {
            return None;
        }
        if let Some(text) = self
            .store
            .edited_writing(entry.id())
            .filter(|text| text.to_lowercase().contains(lower))
        {
            return Some(RecordSearchMatch {
                record_id: entry.id().to_owned(),
                category: RecordSearchCategory::Summary,
                text,
                segment: None,
            });
        }
        if !entry.has_minutes() || entry.is_minutes_stale() || self.requires_whole_note(entry) {
            return None;
        }
        self.store
            .search_local_summary(entry, lower, filter)
            .filter(|_| self.edition_preview(entry).is_none())
    }

    fn project_record_search<'a>(
        &'a self,
        live_record_id: Option<&str>,
        live_duration_ms: u64,
    ) -> RecordSearchDto<'a> {
        let query = self.selection.record_search_query();
        if query.is_empty() {
            return RecordSearchDto {
                query,
                total_hits: 0,
                hits: Vec::new(),
            };
        }
        let limit = self.selection.record_search_limit();
        let mut parsed_filter = SearchFilter::default();
        let mut terms = Vec::new();
        for token in query.split_whitespace() {
            if let Some(speaker) = token.strip_prefix("speaker:").filter(|v| {
                !v.is_empty()
                    && !v.contains(':')
                    && !v.trim_end_matches([':', '：', ' ']).is_empty()
            }) {
                parsed_filter.speaker = Some(speaker.to_owned());
            } else if let Some(mode) = token
                .strip_prefix("mode:")
                .filter(|v| matches!(*v, "quick_note" | "all_day" | "meeting"))
            {
                parsed_filter.mode = Some(mode.to_owned());
            } else {
                terms.push(token);
            }
        }
        if terms.is_empty() && parsed_filter.is_empty() {
            return RecordSearchDto {
                query,
                total_hits: 0,
                hits: Vec::new(),
            };
        }
        let clean_query = terms.join(" ");
        let filter = parsed_filter;
        let query_lower = clean_query.to_lowercase();
        let matches = self
            .store
            .search_record_fields_filtered(&clean_query, &filter, limit);

        let mut seen: HashSet<&'a str> = HashSet::with_capacity(limit);
        let mut hits: Vec<RecordSearchHitDto<'a>> = Vec::with_capacity(limit);
        let mut total_hits = 0usize;

        for item in matches {
            let Some(header) = self
                .store
                .record_header(&item.record_id)
                .filter(|record| record.is_live())
            else {
                continue;
            };
            let Some(entry) = self.store.record_header(self.entry_id(header.id())) else {
                continue;
            };
            if !seen.insert(entry.id()) {
                continue;
            }
            total_hits += 1;
            if hits.len() < limit {
                // A token from an utterance can match a much longer query.
                // Prefer a verbatim match in visible prose to this partial hit.
                let item = if item.text.to_lowercase().contains(&query_lower) {
                    item
                } else {
                    self.matched_writing(entry, &query_lower, &filter)
                        .unwrap_or(item)
                };
                let mut record = self.entry_row_dto(entry, live_record_id, live_duration_ms);
                // Hosts open local segment IDs with the physical file. A field
                // without a unique citation opens the logical recording instead.
                if item.segment.is_some() {
                    record.id = header.id();
                }
                let start_ms = item.segment.and_then(|(_, start)| start).and_then(|ms| {
                    let Some(note) = self.store.voice_note_for_record(header.id()) else {
                        return Some(ms);
                    };
                    let member = note.members.iter().find(|m| m.record_id == header.id())?;
                    member
                        .start_ms
                        .checked_add(ms)
                        .filter(|t| *t < member.end_ms)
                });
                hits.push(RecordSearchHitDto {
                    record,
                    category: item.category,
                    matched_segment_id: item.segment.map(|(id, _)| id.to_string()),
                    snippet: search_snippet(&item.text, &query_lower),
                    start_ms,
                });
            }
        }

        let mode_only_filter =
            terms.is_empty() && filter.normalized_speaker().is_none() && filter.mode.is_some();
        let allow_metadata_fallback =
            filter.normalized_speaker().is_none() && (!query_lower.is_empty() || mode_only_filter);
        for header in self.sorted_records().into_iter().filter(|h| h.is_live()) {
            if !allow_metadata_fallback {
                continue;
            }
            if let Some(mode) = filter.mode.as_deref() {
                if header.mode().as_str() != mode {
                    continue;
                }
            }
            let Some(entry) = self.store.record_header(self.entry_id(header.id())) else {
                continue;
            };
            if seen.contains(entry.id()) {
                continue;
            }
            let mut segment = None;
            let (category, text) = if mode_only_filter {
                (
                    RecordSearchCategory::Mode,
                    header.mode().label_zh().to_owned(),
                )
            } else if header.title().to_lowercase().contains(&query_lower) {
                (RecordSearchCategory::Title, header.title().to_owned())
            } else if let Some(project) = header
                .project()
                .filter(|p| p.to_lowercase().contains(&query_lower))
            {
                (RecordSearchCategory::Project, project.to_owned())
            } else if let Some(hit) = self.matched_writing(entry, &query_lower, &filter) {
                segment = hit.segment;
                (hit.category, hit.text)
            } else {
                continue;
            };
            seen.insert(entry.id());
            total_hits += 1;
            if hits.len() < limit {
                hits.push(RecordSearchHitDto {
                    record: self.entry_row_dto(entry, live_record_id, live_duration_ms),
                    category,
                    matched_segment_id: segment.map(|(id, _)| id.to_string()),
                    snippet: search_snippet(&text, &query_lower),
                    start_ms: segment.and_then(|(_, ms)| ms),
                });
            }
        }

        RecordSearchDto {
            query,
            total_hits,
            hits,
        }
    }
}
