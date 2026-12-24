//! Version-gated note publications share the workspace's SQLite transaction.

use koe_engine::domain::MeetingMinutes;
use koe_engine::minutes::{
    encode_meeting_minutes_json, parse_persisted_meeting_minutes_json, validate_minutes_citations,
};
use koe_engine::product::{
    ItemKind, ProductError, ProductWorkspace, ReviewState, SourceRef, SourcedItem,
};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::{json, Value};

use super::{invalid, map_write_error};
use crate::product_store::codec::{ItemDto, ItemRef};
use crate::product_store::{ProductStore, StoreError, VoiceNoteRead};

/// List preview extracted without loading any transcripts or decoding the edition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceNoteSummary {
    /// Suggested title. A manual title takes precedence in the reader.
    pub title: String,
    /// Current overview.
    pub overview: String,
}

enum Output {
    Progress(Option<String>),
    Edition {
        body: Value,
        claims: Vec<(ItemKind, String, Vec<SourceRef>)>,
    },
}

pub(in crate::product_store) struct Publication {
    note_id: String,
    expected_version: u64,
    output: Output,
}

// Read only the evidence for this edition. Older editions have no ownership
// information, so never infer it from a matching text or a shared source.
pub(super) fn proposals(tx: &Connection, id: &str) -> Result<Vec<SourcedItem>, StoreError> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT json_extract(edition_json, '$.proposals') FROM voice_notes WHERE note_id=?1",
            [id],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_write_error)?
        .flatten();
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    serde_json::from_str::<Vec<ItemDto>>(&raw)
        .map_err(|_| malformed())?
        .into_iter()
        .map(ItemDto::into_item)
        .collect()
}

impl Publication {
    pub(super) fn update_proposals(
        &mut self,
        tx: &Connection,
        previous: &ProductWorkspace,
        current: &mut ProductWorkspace,
    ) -> Result<(), StoreError> {
        let Output::Edition { body, claims } = &mut self.output else {
            return Ok(());
        };
        let supported = |item: &SourcedItem| {
            claims.iter().any(|(kind, text, sources)| {
                item.kind == *kind && item.text == *text && item.sources == *sources
            })
        };
        let (retained, expired): (Vec<_>, Vec<_>) = proposals(tx, &self.note_id)?
            .into_iter()
            .partition(supported);
        current.withdraw_voice_note_proposals(&expired);
        let owned: Vec<_> = current
            .items()
            .values()
            .filter(|item| {
                item.review == ReviewState::Proposed
                    && (retained.contains(item)
                        || (!previous.items().contains_key(&item.id) && supported(item)))
            })
            .map(ItemRef::from)
            .collect();
        body["proposals"] = serde_json::to_value(owned).map_err(|_| malformed())?;
        Ok(())
    }

    // Run after membership invalidation and before COMMIT. If this same
    // transaction edited an input, its new version must reject the output.
    pub(super) fn write(self, tx: &Connection) -> Result<(), StoreError> {
        if let Output::Edition { body, .. } = &self.output {
            search::withdraw(tx, &self.note_id)?;
            search::index(tx, body)?;
        }
        let (sql, payload) = match self.output {
            Output::Progress(raw) => (
                "UPDATE voice_notes SET progress_json=?1 WHERE note_id=?2 AND input_version=?3",
                raw,
            ),
            Output::Edition { body, .. } => (
                "UPDATE voice_notes SET edition_json=?1, progress_json=NULL
                 WHERE note_id=?2 AND input_version=?3",
                Some(body.to_string()),
            ),
        };
        let version = i64::try_from(self.expected_version).map_err(|_| stale())?;
        if tx
            .execute(sql, params![payload, self.note_id, version])
            .map_err(map_write_error)?
            != 1
        {
            return Err(stale());
        }
        Ok(())
    }
}

fn stale() -> StoreError {
    StoreError::Domain(ProductError::StaleRequest)
}

fn malformed() -> StoreError {
    invalid("invalid voice note publication")
}

// Position i is S(i+1) in the existing minutes codec. Keep one reversible
// anchor per sentence, including those shared by several claims.
fn sources(read: &VoiceNoteRead) -> Result<Vec<Value>, StoreError> {
    read.aggregate
        .spine
        .iter()
        .enumerate()
        .map(|(index, segment)| {
            let origin = read.source(segment.id).ok_or_else(malformed)?;
            if segment.id.zero_based_index() != index {
                return Err(malformed());
            }
            Ok(json!({
                "record_id": origin.source.record_id,
                "segment_id": origin.source.segment_id.ordinal(),
                "content_revision": origin.content_revision,
                "revision": origin.revision,
                "start_char": 0,
                "end_char": segment.text.chars().count(),
            }))
        })
        .collect()
}

fn decode(raw: &str) -> Result<Value, StoreError> {
    let value: Value = serde_json::from_str(raw).map_err(|_| malformed())?;
    if value["version"] != 1 {
        return Err(malformed());
    }
    Ok(value)
}

impl ProductStore {
    fn read_publication<T>(
        &self,
        id: &str,
        query: &str,
        row: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Option<T>, StoreError> {
        if self.uncertain {
            return Err(StoreError::Unavailable);
        }
        let Some(note) = self
            .voice_note_for_record(id)
            .filter(|_| self.voice_note_entry_id(id).is_some())
        else {
            return Ok(None);
        };
        self.backend
            .conn
            .prepare_cached(query)
            .map_err(map_write_error)?
            .query_row([&note.note_id], row)
            .map(Some)
            .map_err(map_write_error)
    }

    /// Version covering membership, marks, retention and every member's content.
    pub fn voice_note_input_version(&self, id: &str) -> Result<Option<u64>, StoreError> {
        self.read_publication(
            id,
            "SELECT input_version FROM voice_notes WHERE note_id=?1",
            |r| r.get::<_, i64>(0),
        )?
        .map(|v| u64::try_from(v).map_err(|_| malformed()))
        .transpose()
    }

    /// Reads the runtime's checkpoint only for a visible explicit member.
    pub fn voice_note_progress(&self, id: &str) -> Result<Option<Value>, StoreError> {
        let raw = self
            .read_publication(
                id,
                "SELECT progress_json FROM voice_notes WHERE note_id=?1",
                |r| r.get::<_, Option<String>>(0),
            )?
            .flatten();
        raw.map(|s| {
            decode(&s)?
                .get_mut("progress")
                .map(Value::take)
                .ok_or_else(malformed)
        })
        .transpose()
    }

    /// Returns a preview without hydrating any member records.
    pub fn voice_note_summary(&self, id: &str) -> Result<Option<VoiceNoteSummary>, StoreError> {
        self.read_publication(
            id,
            "SELECT json_extract(edition_json,'$.version'),
                    json_extract(edition_json,'$.minutes.title'),
                    json_extract(edition_json,'$.minutes.overview')
             FROM voice_notes WHERE note_id=?1",
            |r| {
                if r.get::<_, Option<i64>>(0)? != Some(1) {
                    return Ok(None);
                }
                Ok(Some(VoiceNoteSummary {
                    title: r.get(1)?,
                    overview: r.get(2)?,
                }))
            },
        )
        .map(Option::flatten)
    }

    /// Revalidates all stored source identities and ranges against the current reading.
    pub fn voice_note_edition(&self, id: &str) -> Result<Option<MeetingMinutes>, StoreError> {
        let Some(raw) = self.voice_edition_json(id)? else {
            return Ok(None);
        };
        let read = self.voice_note_read(id)?.ok_or_else(malformed)?;
        Self::validate_voice_edition(&raw, &read).map(Some)
    }

    /// Reads the transcript and its current publication against the same source mapping.
    pub fn voice_note_read_with_edition(
        &self,
        id: &str,
    ) -> Result<Option<(VoiceNoteRead, Option<MeetingMinutes>)>, StoreError> {
        let Some(read) = self.voice_note_read(id)? else {
            return Ok(None);
        };
        let minutes = self
            .voice_edition_json(id)?
            .map(|raw| Self::validate_voice_edition(&raw, &read))
            .transpose()?;
        Ok(Some((read, minutes)))
    }

    fn voice_edition_json(&self, id: &str) -> Result<Option<String>, StoreError> {
        self.read_publication(
            id,
            "SELECT edition_json FROM voice_notes WHERE note_id=?1",
            |r| r.get::<_, Option<String>>(0),
        )
        .map(Option::flatten)
    }

    fn validate_voice_edition(
        raw: &str,
        read: &VoiceNoteRead,
    ) -> Result<MeetingMinutes, StoreError> {
        let edition = decode(raw)?;
        if edition["sources"].as_array() != Some(&sources(read)?) {
            return Err(malformed());
        }
        parse_persisted_meeting_minutes_json(
            &edition["minutes"].to_string(),
            &read.aggregate.spine,
            false,
        )
        .map_err(|_| malformed())
    }

    /// Atomically stores or clears a checkpoint with the members' request state.
    pub fn transact_voice_note_progress<T>(
        &mut self,
        id: &str,
        expected_version: u64,
        progress: Option<&Value>,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        self.commit_publication(
            id,
            expected_version,
            |_| {
                Ok(Output::Progress(
                    progress.map(|p| json!({"version": 1, "progress": p}).to_string()),
                ))
            },
            change,
        )
    }

    /// Publishes the complete edition, clears the checkpoint and commits sourced items together.
    pub fn publish_voice_note<T>(
        &mut self,
        id: &str,
        expected_version: u64,
        minutes: &MeetingMinutes,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        self.commit_publication(
            id,
            expected_version,
            |store| {
                let read = store.voice_note_read(id)?.ok_or_else(stale)?;
                let spine = &read.aggregate.spine;
                if minutes.spine_revision != spine.revision() {
                    return Err(stale());
                }
                validate_minutes_citations(minutes, spine).map_err(|_| malformed())?;
                let raw = encode_meeting_minutes_json(minutes);
                let body: Value = serde_json::from_str(&raw).map_err(|_| malformed())?;
                let actions = minutes.actions.iter().map(|p| (ItemKind::Task, p));
                let decisions = minutes.decisions.iter().map(|p| (ItemKind::Memory, p));
                let mut claims = Vec::new();
                for (kind, point) in actions.chain(decisions) {
                    let mut origins = Vec::new();
                    for id in &point.citations {
                        let source = &read.source(*id).ok_or_else(malformed)?.source;
                        if !origins.contains(source) {
                            origins.push(source.clone());
                        }
                    }
                    origins.sort();
                    claims.push((kind, point.claim.trim().to_owned(), origins));
                }
                Ok(Output::Edition {
                    body: json!({"version":1, "minutes":body, "sources":sources(&read)?}),
                    claims,
                })
            },
            change,
        )
    }

    fn commit_publication<T>(
        &mut self,
        id: &str,
        expected_version: u64,
        prepare: impl FnOnce(&Self) -> Result<Output, StoreError>,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        if self.voice_note_input_version(id)? != Some(expected_version) {
            return Err(stale());
        }
        let note = self.voice_note_for_record(id).ok_or_else(stale)?;
        let members: Vec<_> = note.members.iter().map(|m| m.record_id.clone()).collect();
        let publication = Publication {
            note_id: note.note_id.clone(),
            expected_version,
            output: prepare(self)?,
        };
        self.transact_records_inner(&members, None, Some(publication), change)
    }
}

pub(in crate::product_store) mod search;
