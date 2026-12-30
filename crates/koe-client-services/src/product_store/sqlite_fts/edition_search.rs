//! Keep one FTS title row per physical recording. The first line contains
//! the user's title, subsequent lines the edition text by local segment
//! ordinal. Whitespace separates tokens without adding searchable metadata.
use std::collections::BTreeMap;

use koe_engine::context::tokenize_for_index;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use super::super::error::{invalid, map_write_error, StoreError};
use super::super::voice_notes::VoiceNotes;
use super::{replace_title_fts, MAX_INDEXED_TITLE_CHARS};

fn malformed() -> StoreError {
    invalid("invalid voice note publication")
}

pub(in crate::product_store) fn decode(raw: &str) -> Result<Value, StoreError> {
    let value: Value = serde_json::from_str(raw).map_err(|_| malformed())?;
    if value["version"] != 1 {
        return Err(malformed());
    }
    Ok(value)
}

pub(in crate::product_store) fn title_tokens(title: &str, edition: Option<&str>) -> String {
    let end = title
        .char_indices()
        .nth(MAX_INDEXED_TITLE_CHARS)
        .map_or(title.len(), |(offset, _)| offset);
    let mut tokens = tokenize_for_index(&title[..end]);
    if let Some(edition) = edition {
        tokens.push('\n');
        tokens.push_str(edition);
    }
    tokens
}

pub(in crate::product_store) fn withdraw(tx: &Connection, note_id: &str) -> Result<(), StoreError> {
    let mut stmt = tx
        .prepare_cached(
            "SELECT DISTINCT r.id, r.title FROM voice_notes n, json_each(n.edition_json,'$.sources') s
             JOIN records r ON r.id=json_extract(s.value,'$.record_id')
             WHERE n.note_id=?1",
        )
        .map_err(map_write_error)?;
    let mut rows = stmt.query([note_id]).map_err(map_write_error)?;
    while let Some(row) = rows.next().map_err(map_write_error)? {
        let id: String = row.get(0).map_err(map_write_error)?;
        let title: String = row.get(1).map_err(map_write_error)?;
        replace_title_fts(tx, &id, &title, None)?;
    }
    Ok(())
}

pub(in crate::product_store) fn rebuild(conn: &Connection) -> Result<(), StoreError> {
    if !conn
        .table_exists(None, "voice_notes")
        .map_err(map_write_error)?
    {
        return Ok(());
    }
    let mut stmt = conn
        .prepare("SELECT edition_json FROM voice_notes WHERE edition_json IS NOT NULL AND json_type(edition_json,'$.sources')='array'")
        .map_err(map_write_error)?;
    let mut rows = stmt.query([]).map_err(map_write_error)?;
    while let Some(row) = rows.next().map_err(map_write_error)? {
        let raw: String = row.get(0).map_err(map_write_error)?;
        index(conn, &decode(&raw)?)?;
    }
    Ok(())
}

pub(in crate::product_store) fn index(tx: &Connection, edition: &Value) -> Result<(), StoreError> {
    for (id, text) in tokens(edition, true)? {
        let title: String = tx
            .query_row("SELECT title FROM records WHERE id=?1", params![id], |r| {
                r.get(0)
            })
            .map_err(map_write_error)?;
        replace_title_fts(tx, id, &title, Some(&text))?;
    }
    Ok(())
}

pub(in crate::product_store) fn reindex_after_rename(
    conn: &Connection,
    id: &str,
) -> Result<(), StoreError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT edition_json FROM voice_notes n, json_each(n.members_json, '$.members') m
        WHERE n.edition_json IS NOT NULL AND json_type(n.edition_json,'$.sources')='array' AND json_extract(m.value, '$.record_id')=?1",
            [id],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_write_error)?;
    if let Some(raw) = raw {
        index(conn, &decode(&raw)?)?;
    }
    Ok(())
}

pub(in crate::product_store) fn for_record(
    conn: &Connection,
    notes: &VoiceNotes,
    grouped: bool,
    id: &str,
) -> rusqlite::Result<Option<String>> {
    let Some(note) = notes.for_record(id) else {
        return Ok(None);
    };
    let raw: Option<String> = conn
        .prepare_cached("SELECT CASE WHEN json_type(edition_json,'$.sources')='array' THEN edition_json END FROM voice_notes WHERE note_id=?1")?
        .query_row([&note.note_id], |row| row.get(0))?;
    let Some(raw) = raw else { return Ok(None) };
    decode(&raw)
        .and_then(|body| Ok(tokens(&body, grouped)?.remove(id)))
        .map_err(|_| rusqlite::Error::InvalidQuery)
}

fn tokens(edition: &Value, grouped: bool) -> Result<BTreeMap<&str, String>, StoreError> {
    let sources = edition["sources"].as_array().ok_or_else(malformed)?;
    let mut lines = vec![String::new(); sources.len()];
    // The first record hosts note-wide text for discovery only. Evidence
    // must have a unique citation or come from the transcript itself.
    visit_fields(
        &edition["minutes"],
        Citation::default(),
        false,
        &mut |text, citation, _| {
            if grouped || citation.unique {
                let line = lines.get_mut(citation.first).ok_or_else(malformed)?;
                line.push(' ');
                line.push_str(&tokenize_for_index(text));
            }
            Ok(())
        },
    )?;
    let mut by_record = BTreeMap::<&str, Vec<&str>>::new();
    for (source, line) in sources.iter().zip(&lines) {
        if line.is_empty() {
            continue;
        }
        let id = source["record_id"].as_str().ok_or_else(malformed)?;
        let ordinal = source["segment_id"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| (1..=sources.len()).contains(n))
            .ok_or_else(malformed)?;
        let record = by_record.entry(id).or_default();
        if record.len() < ordinal {
            record.resize(ordinal, "");
        }
        record[ordinal - 1] = line;
    }
    Ok(by_record
        .into_iter()
        .map(|(id, text)| (id, text.join("\n")))
        .collect())
}

// Discovery may use the first source as an index location, even for note-wide
// text. Navigation requires a single actual citation on this field or its parent.
#[derive(Clone, Copy, Default)]
pub(in crate::product_store) struct Citation {
    pub(in crate::product_store) first: usize,
    pub(in crate::product_store) unique: bool,
}

pub(in crate::product_store) fn visit_fields<'a>(
    value: &'a Value,
    inherited: Citation,
    is_item: bool,
    visit: &mut impl FnMut(&'a str, Citation, bool) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    let citation = match value["sources"].as_array().filter(|s| !s.is_empty()) {
        Some(sources) => Citation {
            first: sources[0]
                .as_str()
                .and_then(|s| s.strip_prefix('S'))
                .and_then(|s| s.parse::<usize>().ok())
                .and_then(|s| s.checked_sub(1))
                .ok_or_else(malformed)?,
            unique: sources.len() == 1,
        },
        None => match value["start"]
            .as_str()
            .and_then(koe_engine::domain::SegmentId::parse_citation)
        {
            Some(id) => Citation {
                first: id.zero_based_index(),
                unique: true,
            },
            None => inherited,
        },
    };
    let Some(fields) = value.as_object() else {
        return Ok(());
    };
    for (name, field) in fields {
        match field {
            Value::String(text)
                if matches!(
                    name.as_str(),
                    "title"
                        | "overview"
                        | "text"
                        | "summary"
                        | "owner"
                        | "due"
                        | "speaker"
                        | "question"
                        | "detail"
                ) =>
            {
                visit(text, citation, is_item)?;
            }
            Value::Object(_) => visit_fields(field, citation, is_item, visit)?,
            Value::Array(items) if name != "sources" => {
                let is_item = is_item || matches!(name.as_str(), "actions" | "decisions");
                for item in items {
                    visit_fields(item, citation, is_item, visit)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}
