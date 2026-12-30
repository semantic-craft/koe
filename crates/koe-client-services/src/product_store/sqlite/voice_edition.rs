//! Version-gated note publications share the workspace's SQLite transaction.

use koe_engine::product::{ItemKind, ProductWorkspace, SourceRef, SourcedItem};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use super::{invalid, map_write_error};
use crate::product_store::codec::{ItemDto, ItemRef};
use crate::product_store::sqlite_fts::edition_search;
use crate::product_store::StoreError;

/// List preview extracted without loading any transcripts or decoding the edition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceNoteSummary {
    /// Suggested title. A manual title takes precedence in the reader.
    pub title: String,
    /// Current overview.
    pub overview: String,
}

pub(in crate::product_store) struct EditionClaim {
    pub kind: ItemKind,
    pub text: String,
    pub sources: Vec<SourceRef>,
    pub due: Option<String>,
}

impl EditionClaim {
    fn matches(&self, item: &SourcedItem) -> bool {
        item.kind == self.kind && item.text == self.text && item.sources == self.sources
    }
}

enum Output {
    Progress(Option<String>),
    Edition {
        body: Value,
        claims: Vec<EditionClaim>,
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
    pub(in crate::product_store) fn progress(
        note_id: String,
        expected_version: u64,
        raw: Option<String>,
    ) -> Self {
        Self {
            note_id,
            expected_version,
            output: Output::Progress(raw),
        }
    }

    pub(in crate::product_store) fn edition(
        note_id: String,
        expected_version: u64,
        body: Value,
        claims: Vec<EditionClaim>,
    ) -> Self {
        Self {
            note_id,
            expected_version,
            output: Output::Edition { body, claims },
        }
    }

    pub(super) fn update_proposals(
        &mut self,
        tx: &Connection,
        previous: &ProductWorkspace,
        current: &mut ProductWorkspace,
    ) -> Result<(), StoreError> {
        let Output::Edition { body, claims } = &mut self.output else {
            return Ok(());
        };
        let mut retained = Vec::new();
        let mut expired = Vec::new();
        for mut item in proposals(tx, &self.note_id)? {
            if let Some(claim) = claims.iter().find(|claim| claim.matches(&item)) {
                current.refresh_proposal_deadline(&mut item, &claim.due);
                retained.push(item);
            } else {
                expired.push(item);
            }
        }
        current.withdraw_voice_note_proposals(&expired);
        let owned: Vec<_> = current
            .items()
            .values()
            .filter(|item| {
                item.is_unedited_proposal()
                    && (retained.contains(item)
                        || (!previous.items().contains_key(&item.id)
                            && claims.iter().any(|claim| claim.matches(item))))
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
            edition_search::withdraw(tx, &self.note_id)?;
            edition_search::index(tx, body)?;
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
    StoreError::Domain(koe_engine::product::ProductError::StaleRequest)
}

fn malformed() -> StoreError {
    invalid("invalid voice note publication")
}
