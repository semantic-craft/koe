//! Resolve what matched for the recording list. FTS returns an evidence row
//! even for title discovery. Such a row alone is never proof of a citation.
use std::collections::HashMap;

use koe_engine::context::SearchFilter;
use koe_engine::domain::SegmentId;
use koe_engine::product::{Evidence, ReviewState, SourceRef};
use serde::Serialize;

use super::sqlite_fts::{
    build_two_stage_fts_queries, edition_search, FieldStrength, TwoStageQuery,
};
use crate::product_store::{ProductStore, RecordHeader};

/// Field to show next to a recording search result.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordSearchCategory {
    /// Recording name.
    Title,
    /// User-assigned project.
    Project,
    /// Published minutes.
    Summary,
    /// Action or decision.
    Item,
    /// Utterance or speaker.
    Transcript,
    /// Capture mode only.
    Mode,
}

/// A ranked field and, only when supported, its physical source.
pub struct RecordSearchMatch {
    /// Physical recording hosting the field.
    pub record_id: String,
    /// Kind of the matched text.
    pub category: RecordSearchCategory,
    /// Original display text, before snippet truncation.
    pub text: String,
    /// Local sentence and its local start if the timing is known.
    pub segment: Option<(SegmentId, Option<u64>)>,
}

struct FieldQuery<'a> {
    lower: String,
    plan: Option<TwoStageQuery>,
    filter: &'a SearchFilter,
}

impl FieldQuery<'_> {
    fn strength(&self, text: &str) -> FieldStrength {
        self.plan.as_ref().map_or(FieldStrength::Missing, |p| {
            p.field_strength(text, &self.lower)
        })
    }
}

impl ProductStore {
    /// Preserves grouped FTS ranking and supplements it with the user's current
    /// review items, which may have been edited independently of their citations.
    pub fn search_record_fields_filtered(
        &self,
        query: &str,
        filter: &SearchFilter,
        limit: usize,
    ) -> Vec<RecordSearchMatch> {
        if limit == 0 || (query.is_empty() && filter.normalized_speaker().is_none()) {
            return Vec::new();
        }
        let fields = FieldQuery {
            lower: query.to_lowercase(),
            plan: build_two_stage_fts_queries(query),
            filter,
        };
        let mut hits: Vec<_> = self
            .search_records_grouped_filtered(query, filter, limit)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|evidence| self.matched_field(&fields, evidence))
            .collect();
        if query.is_empty() {
            return hits;
        }
        let mut positions: HashMap<_, _> = hits
            .iter()
            .enumerate()
            .filter_map(|(index, hit)| {
                let header = self.record_header(&hit.record_id)?;
                let entry = self.voice_note_entry_id(header.id()).unwrap_or(header.id());
                Some((entry, index))
            })
            .collect();
        for item in self.state().items.values() {
            if item.review == ReviewState::Dismissed {
                continue;
            }
            let Some(text) = [Some(item.text.as_str()), item.due.as_deref()]
                .into_iter()
                .flatten()
                .find(|t| t.to_lowercase().contains(&fields.lower))
            else {
                continue;
            };
            for source in &item.sources {
                let Some(header) = self
                    .record_header(&source.record_id)
                    .filter(|h| h.is_live())
                else {
                    continue;
                };
                let entry = self.voice_note_entry_id(header.id()).unwrap_or(header.id());
                let index = positions.get(entry).copied().unwrap_or(hits.len());
                if index >= limit
                    || !filter
                        .matches_record(header.created_at_epoch_sec(), Some(header.mode().as_str()))
                    || hits.get(index).is_some_and(|hit| match hit.category {
                        RecordSearchCategory::Transcript => {
                            fields.strength(&hit.text) >= FieldStrength::All
                        }
                        RecordSearchCategory::Item => hit.segment.is_some(),
                        _ => false,
                    })
                    || (header.is_minutes_stale()
                        && self
                            .record(header.id())
                            .is_some_and(|r| r.is_stale_note_candidate(item)))
                {
                    continue;
                }
                let Some((_, start)) = self.search_source(source, filter) else {
                    continue;
                };
                let hit = RecordSearchMatch {
                    record_id: source.record_id.clone(),
                    category: RecordSearchCategory::Item,
                    text: text.to_owned(),
                    segment: (item.sources.len() == 1).then_some((source.segment_id, start)),
                };
                if let Some(existing) = hits.get_mut(index) {
                    *existing = hit;
                } else {
                    positions.insert(entry, index);
                    hits.push(hit);
                }
            }
        }
        hits
    }

    /// Resolve single-file publication metadata from the light summary cache.
    /// Never use the first sentence as a stand-in for uncited text.
    pub fn search_local_summary(
        &self,
        header: &RecordHeader,
        lower: &str,
        filter: &SearchFilter,
    ) -> Option<RecordSearchMatch> {
        if header.is_minutes_stale() || !header.is_live() || lower.is_empty() {
            return None;
        }
        let summary = self.minutes_summary(header.id())?;
        let (text, source) = summary.matching_field(lower, header.edited_writing)?;
        let segment = match source {
            Some(segment_id) => {
                let target = SourceRef {
                    record_id: header.id().to_owned(),
                    segment_id,
                };
                let (_, start) = self.search_source(&target, filter)?;
                Some((segment_id, start))
            }
            None if filter.normalized_speaker().is_some() => return None,
            None => None,
        };
        Some(RecordSearchMatch {
            record_id: header.id().to_owned(),
            category: RecordSearchCategory::Summary,
            text: text.to_owned(),
            segment,
        })
    }

    fn search_source(
        &self,
        source: &SourceRef,
        filter: &SearchFilter,
    ) -> Option<(String, Option<u64>)> {
        let id = &source.record_id;
        let cached = if self.uncertain {
            self.record(id)
        } else {
            self.cache.borrow().peek(id)
        };
        let (speaker, start, end) = if let Some(record) = cached {
            let segment = record.aggregate.spine.get(source.segment_id)?;
            (
                segment.speaker.clone().unwrap_or_default(),
                segment.start_ms,
                segment.end_ms,
            )
        } else {
            self.backend
                .load_search_segment_info(id, source.segment_id)
                .ok()??
        };
        filter
            .matches_speaker(Some(&speaker))
            .then_some((speaker, (start < end).then_some(start)))
    }

    fn matched_field(
        &self,
        query: &FieldQuery<'_>,
        evidence: Evidence,
    ) -> Option<RecordSearchMatch> {
        use RecordSearchCategory::{Title, Transcript};
        let Evidence {
            source,
            quote,
            title,
            ..
        } = evidence;
        let header = self
            .record_header(&source.record_id)
            .filter(|h| h.is_live())?;
        let (speaker, start) = self.search_source(&source, query.filter)?;
        let segment = Some((source.segment_id, start));
        let body = query.strength(&quote);
        let by_speaker = query.strength(&speaker);
        let mut hit = RecordSearchMatch {
            record_id: source.record_id,
            category: Transcript,
            text: if by_speaker > FieldStrength::Missing && body < FieldStrength::Literal {
                format!("{speaker}：{quote}")
            } else {
                quote
            },
            segment,
        };
        if query.lower.is_empty()
            || body == FieldStrength::Literal
            || by_speaker == FieldStrength::Literal
        {
            return Some(hit);
        }

        let mut strength = body.max(by_speaker);
        let title_match = query.strength(&title);
        if title_match > strength {
            strength = title_match;
            hit.category = Title;
            hit.text = title;
            hit.segment = None;
        }
        if let Some((score, text, category, citation)) = self.matched_edition_field(header, query) {
            if score > strength
                || (score == strength && hit.category == Title && citation.is_some())
            {
                strength = score;
                hit.category = category;
                hit.text = text;
                hit.segment = match citation {
                    Some(id) if id == source.segment_id => segment,
                    Some(id) => {
                        let target = SourceRef {
                            record_id: hit.record_id.clone(),
                            segment_id: id,
                        };
                        let (_, start) = self.search_source(&target, query.filter)?;
                        Some((id, start))
                    }
                    None => None,
                };
            }
        }
        if strength < FieldStrength::Literal && query.filter.normalized_speaker().is_none() {
            if let Some(project) = header
                .project()
                .filter(|p| p.to_lowercase().contains(&query.lower))
            {
                hit.category = RecordSearchCategory::Project;
                hit.text = project.to_owned();
                hit.segment = None;
                return Some(hit);
            }
        }
        (strength > FieldStrength::Missing).then_some(hit)
    }

    fn matched_edition_field(
        &self,
        header: &RecordHeader,
        query: &FieldQuery<'_>,
    ) -> Option<(
        FieldStrength,
        String,
        RecordSearchCategory,
        Option<SegmentId>,
    )> {
        if self.uncertain {
            return None;
        }
        let note = self.voice_note_for_record(header.id())?;
        let raw = self
            .backend
            .read_voice_note_edition_json(&note.note_id)
            .ok()??;
        let mut edition = edition_search::decode(&raw).ok()?;
        // The visible entry owns the edited prose even if the matched sentence
        // belongs to a later member. Preserve independent headings and topics.
        if self
            .voice_note_entry_id(header.id())
            .and_then(|id| self.record_header(id))
            .is_some_and(|entry| entry.edited_writing)
        {
            edition["minutes"].as_object_mut()?.remove("organized");
        }
        let sources = edition["sources"].as_array()?;
        // Map S1..Sn back through the live membership without hydrating every
        // transcript. A persisted citation must agree with that mapping too.
        let preceding: usize = note
            .members
            .iter()
            .take_while(|m| m.record_id != header.id())
            .filter_map(|m| self.record_header(&m.record_id))
            .filter(|r| r.is_live())
            .map(RecordHeader::segment_count)
            .sum();
        let mut best = None;
        let mut rank = (FieldStrength::Missing, false, false);
        edition_search::visit_fields(
            &edition["minutes"],
            Default::default(),
            false,
            &mut |text, citation, item| {
                let Some(source) = sources
                    .get(citation.first)
                    .filter(|s| s["record_id"] == header.id())
                else {
                    return Ok(());
                };
                let score = query.strength(text);
                if score == FieldStrength::Missing || (score, citation.unique, item) <= rank {
                    return Ok(());
                }
                let segment = if citation.unique {
                    let Some(local) = citation
                        .first
                        .checked_sub(preceding)
                        .filter(|&i| i < header.segment_count())
                        .and_then(SegmentId::from_zero_based)
                        .filter(|id| {
                            source["segment_id"] == id.ordinal()
                                && source["content_revision"] == header.content_revision()
                        })
                    else {
                        return Ok(());
                    };
                    Some(local)
                } else {
                    None
                };
                rank = (score, citation.unique, item);
                let category = if item {
                    RecordSearchCategory::Item
                } else {
                    RecordSearchCategory::Summary
                };
                best = Some((score, text.to_owned(), category, segment));
                Ok(())
            },
        )
        .ok()?;
        best
    }
}
