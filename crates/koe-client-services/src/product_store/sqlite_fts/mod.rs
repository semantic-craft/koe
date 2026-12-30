pub(super) mod edition_search;
mod search;

use std::borrow::Cow;

use koe_engine::context::tokenize_for_index;
use rusqlite::{params, Connection, ErrorCode, OptionalExtension, Transaction};

use super::error::{invalid, map_open_error, map_write_error, StoreError};

pub(super) use edition_search::title_tokens;
pub(super) use search::{
    build_two_stage_fts_queries, search_hits_two_stage, FieldStrength, FtsSearchOptions,
    TwoStageQuery,
};

pub(super) const MAX_INDEXED_TITLE_CHARS: usize = 4_096;

/// Accumulated FTS5 write mutations required before idle `FTS5('optimize')` becomes due.
pub const FTS_OPTIMIZE_WRITE_THRESHOLD: u64 = 128;

/// Minimum cooldown interval in seconds between idle `FTS5('optimize')` passes (6 hours).
pub const FTS_OPTIMIZE_COOLDOWN_SEC: u64 = 6 * 3_600;

const CREATE_SPEAKER_INDEX_SQL: &str = "
CREATE INDEX IF NOT EXISTS idx_record_segments_speaker
    ON record_segments(LOWER(RTRIM(TRIM(speaker), ':： ')), record_id, segment_id)
    WHERE speaker != '';
";

const AUTHORITATIVE_TABLES: [&str; 5] = [
    "workspace_meta",
    "records",
    "record_segments",
    "record_minutes",
    "sourced_items",
];

pub(super) const CREATE_FTS_MAINTENANCE_TABLE_SQL: &str = "
CREATE TABLE IF NOT EXISTS fts_maintenance_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    pending_fts_writes INTEGER NOT NULL,
    last_optimized_at_sec INTEGER NOT NULL,
    optimize_count INTEGER NOT NULL
);
";

const CREATE_FTS_TABLES_SQL: &str = "
CREATE VIRTUAL TABLE IF NOT EXISTS record_search_fts USING fts5(
    record_id UNINDEXED,
    segment_id UNINDEXED,
    body,
    tokenize='unicode61',
    content='',
    contentless_delete=1,
    contentless_unindexed=1
);

CREATE VIRTUAL TABLE IF NOT EXISTS record_title_fts USING fts5(
    record_id UNINDEXED,
    title,
    tokenize='unicode61',
    content='',
    contentless_delete=1,
    contentless_unindexed=1
);
";

const DROP_FTS_TABLES_SQL: &str = "
DROP TABLE IF EXISTS record_search_fts;
DROP TABLE IF EXISTS record_search_fts_data;
DROP TABLE IF EXISTS record_search_fts_idx;
DROP TABLE IF EXISTS record_search_fts_content;
DROP TABLE IF EXISTS record_search_fts_docsize;
DROP TABLE IF EXISTS record_search_fts_config;
DROP TABLE IF EXISTS record_title_fts;
DROP TABLE IF EXISTS record_title_fts_data;
DROP TABLE IF EXISTS record_title_fts_idx;
DROP TABLE IF EXISTS record_title_fts_content;
DROP TABLE IF EXISTS record_title_fts_docsize;
DROP TABLE IF EXISTS record_title_fts_config;
";

/// Receipt returned by idle FTS5 index maintenance checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FtsOptimizeReceipt {
    /// Whether `FTS5('optimize')` ran during this call.
    pub optimized: bool,
    /// Accumulated FTS write mutations observed before checking thresholds.
    pub pending_writes_before: u64,
    /// Cumulative number of completed `FTS5('optimize')` passes recorded in SQLite.
    pub optimize_count: u64,
}

pub(super) fn searchable_speaker_text<'a>(speaker: &str, text: &'a str) -> Cow<'a, str> {
    if speaker.is_empty() {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(format!("{speaker} {text}"))
    }
}

pub(super) fn replace_title_fts(
    tx: &Connection,
    id: &str,
    title: &str,
    edition: Option<&str>,
) -> Result<(), StoreError> {
    tx.prepare_cached(
        "UPDATE record_title_fts SET record_id=?1, title=?2
         WHERE rowid=(SELECT rowid FROM records WHERE id=?1)",
    )
    .map_err(map_write_error)?
    .execute(params![id, title_tokens(title, edition)])
    .map_err(map_write_error)?;
    Ok(())
}

pub(super) fn record_fts_writes(tx: &Transaction<'_>, delta: u64) -> Result<(), StoreError> {
    if delta == 0 {
        return Ok(());
    }
    let delta_sql = i64::try_from(delta).unwrap_or(i64::MAX);
    tx.prepare_cached(
        "INSERT INTO fts_maintenance_meta (id, pending_fts_writes, last_optimized_at_sec, optimize_count) \
         VALUES (1, ?1, 0, 0) \
         ON CONFLICT(id) DO UPDATE SET pending_fts_writes = pending_fts_writes + excluded.pending_fts_writes",
    )
    .map_err(map_write_error)?
    .execute([delta_sql])
    .map_err(map_write_error)?;
    Ok(())
}

pub(super) fn ensure_fts_maintenance_table_tx(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute_batch(CREATE_FTS_MAINTENANCE_TABLE_SQL)
        .map_err(map_write_error)
}

fn read_maintenance_row(conn: &Connection) -> Result<Option<(u64, u64, u64)>, StoreError> {
    let exists: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'fts_maintenance_meta')",
            [],
            |row| row.get(0),
        )
        .map_err(map_open_error)?;
    if exists == 0 {
        return Ok(None);
    }
    let row: Option<(i64, i64, i64)> = conn
        .query_row(
            "SELECT pending_fts_writes, last_optimized_at_sec, optimize_count \
             FROM fts_maintenance_meta WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(map_open_error)?;
    Ok(row.map(|(pending, last_at, count)| {
        (
            pending.max(0) as u64,
            last_at.max(0) as u64,
            count.max(0) as u64,
        )
    }))
}

pub(super) fn read_fts_optimize_count(conn: &Connection) -> Result<u64, StoreError> {
    Ok(read_maintenance_row(conn)?.map_or(0, |(_, _, count)| count))
}

pub(super) fn maybe_optimize_fts_idle(
    conn: &Connection,
    now_epoch_sec: u64,
    write_threshold: u64,
    cooldown_sec: u64,
    on_healed: impl FnOnce(),
) -> Result<FtsOptimizeReceipt, StoreError> {
    let Some((pending, last_at, count)) = read_maintenance_row(conn)? else {
        return Ok(FtsOptimizeReceipt::default());
    };
    let cooldown_met = last_at == 0 || now_epoch_sec >= last_at.saturating_add(cooldown_sec);
    if now_epoch_sec == 0 || pending < write_threshold || !cooldown_met {
        return Ok(FtsOptimizeReceipt {
            optimized: false,
            pending_writes_before: pending,
            optimize_count: count,
        });
    }

    let next_count = count.saturating_add(1);
    let run_opt = || -> rusqlite::Result<()> {
        conn.execute_batch("SAVEPOINT fts_idle_optimize;")?;
        let step = (|| -> rusqlite::Result<()> {
            conn.execute_batch(CREATE_SPEAKER_INDEX_SQL)?;
            conn.execute_batch(
                "INSERT INTO record_search_fts(record_search_fts) VALUES('optimize');
                 INSERT INTO record_title_fts(record_title_fts) VALUES('optimize');",
            )?;
            conn.execute(
                "INSERT INTO fts_maintenance_meta (id, pending_fts_writes, last_optimized_at_sec, optimize_count) \
                 VALUES (1, 0, ?1, ?2) \
                 ON CONFLICT(id) DO UPDATE SET \
                    pending_fts_writes = 0, \
                    last_optimized_at_sec = excluded.last_optimized_at_sec, \
                    optimize_count = excluded.optimize_count",
                params![now_epoch_sec as i64, next_count as i64],
            )?;
            Ok(())
        })();
        match step {
            Ok(()) => conn.execute_batch("RELEASE SAVEPOINT fts_idle_optimize;"),
            Err(err) => {
                let _ = conn.execute_batch(
                    "ROLLBACK TO SAVEPOINT fts_idle_optimize; RELEASE SAVEPOINT fts_idle_optimize;",
                );
                Err(err)
            }
        }
    };

    match run_opt() {
        Ok(()) => Ok(FtsOptimizeReceipt {
            optimized: true,
            pending_writes_before: pending,
            optimize_count: next_count,
        }),
        Err(err) if is_fts_corrupt_error(&err) => {
            rebuild_fts_indexes_from_authoritative_db(conn)?;
            on_healed();
            conn.execute(
                "INSERT INTO fts_maintenance_meta (id, pending_fts_writes, last_optimized_at_sec, optimize_count) \
                 VALUES (1, 0, ?1, ?2) \
                 ON CONFLICT(id) DO UPDATE SET \
                    pending_fts_writes = 0, \
                    last_optimized_at_sec = excluded.last_optimized_at_sec, \
                    optimize_count = excluded.optimize_count",
                params![now_epoch_sec as i64, next_count as i64],
            )
            .map_err(map_write_error)?;
            Ok(FtsOptimizeReceipt {
                optimized: true,
                pending_writes_before: pending,
                optimize_count: next_count,
            })
        }
        Err(err) => Err(map_write_error(err)),
    }
}

pub(super) fn check_fts_health(
    conn: &Connection,
    expected_titles: usize,
    expected_segments: usize,
) -> Result<bool, StoreError> {
    let (title_count, seg_count): (i64, i64) = match conn.query_row(
        "SELECT (SELECT COUNT(*) FROM record_title_fts), (SELECT COUNT(*) FROM record_search_fts)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ) {
        Ok(counts) => counts,
        Err(err) if is_fts_corrupt_error(&err) => return Ok(false),
        Err(err) => return Err(map_open_error(err)),
    };
    if usize::try_from(title_count).ok() != Some(expected_titles)
        || usize::try_from(seg_count).ok() != Some(expected_segments)
    {
        return Ok(false);
    }
    if expected_segments > 0 {
        match conn
            .query_row(
                "SELECT rowid FROM record_search_fts WHERE record_search_fts MATCH '\"a\"' LIMIT 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()
        {
            Ok(_) => {}
            Err(err) if is_fts_corrupt_error(&err) => return Ok(false),
            Err(err) => return Err(map_open_error(err)),
        }
    }
    if expected_titles > 0 {
        match conn
            .query_row(
                "SELECT rowid FROM record_title_fts WHERE record_title_fts MATCH '\"a\"' LIMIT 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()
        {
            Ok(_) => {}
            Err(err) if is_fts_corrupt_error(&err) => return Ok(false),
            Err(err) => return Err(map_open_error(err)),
        }
    }
    Ok(true)
}

pub(super) fn verify_fts_counts(
    conn: &Connection,
    expected_titles: usize,
    expected_segments: usize,
) -> Result<(), StoreError> {
    let title_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM record_title_fts", [], |row| row.get(0))
        .map_err(map_open_error)?;
    if usize::try_from(title_count).ok() != Some(expected_titles) {
        return Err(invalid("FTS5 title index out of sync with live records"));
    }
    let seg_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM record_search_fts", [], |row| row.get(0))
        .map_err(map_open_error)?;
    if usize::try_from(seg_count).ok() != Some(expected_segments) {
        return Err(invalid("FTS5 segment index out of sync with live records"));
    }
    Ok(())
}

pub(super) fn rebuild_fts_indexes_savepoint(
    conn: &Connection,
    expected_titles: usize,
    expected_segments: usize,
) -> Result<(), StoreError> {
    verify_authoritative_quick_check(conn)?;
    conn.execute_batch("SAVEPOINT fts_self_heal;")
        .map_err(map_write_error)?;
    let rebuild_result = (|| -> Result<(), StoreError> {
        conn.execute_batch(DROP_FTS_TABLES_SQL)
            .map_err(map_write_error)?;
        conn.execute_batch(CREATE_FTS_TABLES_SQL)
            .map_err(map_write_error)?;

        {
            let mut select_titles = conn
                .prepare(
                    "SELECT rowid, id, title FROM records \
                     WHERE retention_kind != 'trashed' AND segment_count > 0 \
                     ORDER BY id ASC",
                )
                .map_err(map_open_error)?;
            let mut insert_title = conn
                .prepare("INSERT INTO record_title_fts (rowid, record_id, title) VALUES (?1, ?2, ?3)")
                .map_err(map_write_error)?;
            let mut rows = select_titles.query([]).map_err(map_open_error)?;
            while let Some(row) = rows.next().map_err(map_open_error)? {
                let rowid: i64 = row.get(0).map_err(map_open_error)?;
                let record_id: String = row.get(1).map_err(map_open_error)?;
                let title: String = row.get(2).map_err(map_open_error)?;
                let end = title
                    .char_indices()
                    .nth(MAX_INDEXED_TITLE_CHARS)
                    .map_or(title.len(), |(offset, _)| offset);
                let tokens = tokenize_for_index(&title[..end]);
                insert_title
                    .execute(params![rowid, record_id, tokens])
                    .map_err(map_write_error)?;
            }
        }

        edition_search::rebuild(conn)?;
        {
            let mut select_segments = conn
                .prepare(
                    "SELECT s.rowid, s.record_id, s.segment_id, s.speaker, s.text \
                     FROM record_segments s \
                     JOIN records r ON r.id = s.record_id \
                     WHERE r.retention_kind != 'trashed' \
                     ORDER BY s.record_id ASC, s.segment_id ASC",
                )
                .map_err(map_open_error)?;
            let mut insert_seg = conn
                .prepare(
                    "INSERT INTO record_search_fts (rowid, record_id, segment_id, body) \
                     VALUES (?1, ?2, ?3, ?4)",
                )
                .map_err(map_write_error)?;
            let mut rows = select_segments.query([]).map_err(map_open_error)?;
            while let Some(row) = rows.next().map_err(map_open_error)? {
                let rowid: i64 = row.get(0).map_err(map_open_error)?;
                let record_id: String = row.get(1).map_err(map_open_error)?;
                let segment_id: i64 = row.get(2).map_err(map_open_error)?;
                let speaker: String = row.get(3).map_err(map_open_error)?;
                let text: String = row.get(4).map_err(map_open_error)?;
                let combined = searchable_speaker_text(&speaker, &text);
                let body = tokenize_for_index(&combined);
                insert_seg
                    .execute(params![rowid, record_id, segment_id, body])
                    .map_err(map_write_error)?;
            }
        }

        verify_fts_counts(conn, expected_titles, expected_segments)?;
        conn.execute_batch(
            "INSERT INTO record_search_fts(record_search_fts) VALUES('integrity-check');
             INSERT INTO record_title_fts(record_title_fts) VALUES('integrity-check');",
        )
        .map_err(map_open_error)?;
        Ok(())
    })();

    match rebuild_result {
        Ok(()) => {
            conn.execute_batch("RELEASE SAVEPOINT fts_self_heal;")
                .map_err(map_write_error)?;
            conn.flush_prepared_statement_cache();
            Ok(())
        }
        Err(err) => {
            let _ = conn.execute_batch(
                "ROLLBACK TO SAVEPOINT fts_self_heal; RELEASE SAVEPOINT fts_self_heal;",
            );
            Err(err)
        }
    }
}

pub(super) fn rebuild_fts_indexes_from_authoritative_db(
    conn: &Connection,
) -> Result<(), StoreError> {
    let expected_titles: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM records WHERE retention_kind != 'trashed' AND segment_count > 0",
            [],
            |row| row.get(0),
        )
        .map_err(map_open_error)?;
    let expected_segments: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM record_segments s \
             JOIN records r ON r.id = s.record_id \
             WHERE r.retention_kind != 'trashed'",
            [],
            |row| row.get(0),
        )
        .map_err(map_open_error)?;
    let expected_titles =
        usize::try_from(expected_titles).map_err(|_| invalid("negative live record count"))?;
    let expected_segments =
        usize::try_from(expected_segments).map_err(|_| invalid("negative live segment count"))?;
    rebuild_fts_indexes_savepoint(conn, expected_titles, expected_segments)
}

fn verify_authoritative_quick_check(conn: &Connection) -> Result<(), StoreError> {
    for table in AUTHORITATIVE_TABLES {
        let mut stmt = conn
            .prepare(&format!("PRAGMA quick_check({table})"))
            .map_err(map_open_error)?;
        let results: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .map_err(map_open_error)?
            .collect::<Result<_, _>>()
            .map_err(map_open_error)?;
        if results.len() != 1 || results[0] != "ok" {
            return Err(invalid(format!(
                "SQLite authoritative quick_check({table}) failed: {}",
                results.join("; ")
            )));
        }
    }
    Ok(())
}

pub(super) fn is_fts_corrupt_error(err: &rusqlite::Error) -> bool {
    if let rusqlite::Error::SqliteFailure(ffi_err, msg) = err {
        if ffi_err.extended_code == rusqlite::ffi::SQLITE_CORRUPT_VTAB
            || ffi_err.code == ErrorCode::DatabaseCorrupt
        {
            return true;
        }
        if let Some(detail) = msg {
            let lower = detail.to_ascii_lowercase();
            if lower.contains("fts5")
                || lower.contains("record_search_fts")
                || lower.contains("record_title_fts")
            {
                return true;
            }
        }
    }
    false
}
