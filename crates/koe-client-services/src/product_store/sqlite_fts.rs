use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;

use koe_engine::context::{tokenize_for_index, tokenize_for_query, SearchFilter, WorkspaceSearchHit};
use koe_engine::domain::SegmentId;
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, ErrorCode, OptionalExtension, Transaction};

use super::StoreError;

pub(super) const MAX_INDEXED_TITLE_CHARS: usize = 4_096;

/// Accumulated FTS5 write mutations required before idle `FTS5('optimize')` becomes due.
pub const FTS_OPTIMIZE_WRITE_THRESHOLD: u64 = 128;

/// Minimum cooldown interval in seconds between idle `FTS5('optimize')` passes (6 hours).
pub const FTS_OPTIMIZE_COOLDOWN_SEC: u64 = 6 * 3_600;

const EXACT_BM25_PROBE_CAP: usize = 4_096;
const EXACT_BM25_FILTERED_PROBE_CAP: usize = 4_096;
const EXACT_BM25_TITLE_CAP: usize = 4_096;
const FILTERED_DIRECT_RECORD_CAP: usize = 512;
const FILTERED_DIRECT_SEGMENT_CAP: usize = 4_096;
const BROAD_RERANK_CAP: usize = 320;
const STRATA_UNFILTERED_BUCKETS: usize = 32;
const STRATA_UNFILTERED_PER_BUCKET: usize = 8;
const STRATA_REDISTRIBUTE_LIMIT: usize = 4;
const STRATA_FILTERED_BUCKETS: usize = 16;
const STRATA_TITLE_BUCKETS: usize = 16;
const STRATA_PER_BUCKET: usize = 16;
const STRATA_TAIL_CAP: usize = 32;
const STRATA_CROWD_MAX_SKIPS: usize = 2;
const STRATA_CROWD_STEP_LIMIT: usize = 4;
const TITLE_BODY_SCAN_CAP: usize = 512;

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
    Ok(row.map(|(pending, last_at, count)| (pending.max(0) as u64, last_at.max(0) as u64, count.max(0) as u64)))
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
    let title_count: i64 =
        match conn.query_row("SELECT COUNT(*) FROM record_title_fts", [], |row| row.get(0)) {
            Ok(count) => count,
            Err(err) if is_fts_corrupt_error(&err) => return Ok(false),
            Err(err) => return Err(map_open_error(err)),
        };
    if usize::try_from(title_count).ok() != Some(expected_titles) {
        return Ok(false);
    }
    let seg_count: i64 =
        match conn.query_row("SELECT COUNT(*) FROM record_search_fts", [], |row| row.get(0)) {
            Ok(count) => count,
            Err(err) if is_fts_corrupt_error(&err) => return Ok(false),
            Err(err) => return Err(map_open_error(err)),
        };
    if usize::try_from(seg_count).ok() != Some(expected_segments) {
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

        super::sqlite::voice_edition::search::rebuild(conn)?;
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

pub(super) fn search_hits_two_stage(
    conn: &Connection,
    query: &str,
    filter: &SearchFilter,
    limit: usize,
    notes: &super::VoiceNotes,
    grouped: bool,
    on_healed: impl FnOnce(),
) -> Result<Vec<WorkspaceSearchHit>, StoreError> {
    if limit == 0 || filter.is_unsatisfiable() {
        return Ok(Vec::new());
    }
    let Some(sql_filter) = SqlFilter::from_search_filter(filter, notes, grouped) else {
        return Ok(Vec::new());
    };
    let notes = grouped.then_some(notes);
    let Some(plan) = build_two_stage_fts_queries(query) else {
        if let Some(notes) = notes.filter(|_| sql_filter.has_speaker()) {
            let mut sql = String::from(
                "SELECT s.record_id, MIN(s.segment_id) FROM record_segments s \
                 JOIN records r ON r.id = s.record_id WHERE 1=1",
            );
            let mut args = Vec::new();
            sql_filter.push_speaker_predicate("s", &mut sql, &mut args);
            sql_filter.push_record_predicates("r", &mut sql, &mut args);
            sql.push_str(" GROUP BY s.record_id ORDER BY r.created_at DESC, s.record_id ASC LIMIT ?");
            args.push(SqlValue::Integer(i64::try_from(limit.saturating_add(notes.extra_members())).unwrap_or(i64::MAX)));
            let mut stmt = conn.prepare_cached(&sql).map_err(map_open_error)?;
            let rows = stmt
                .query_map(params_from_iter(args), |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))
                .map_err(map_open_error)?;
            let mut hits = Vec::new();
            let mut seen = HashSet::new();
            for row in rows {
                let (record_id, raw_seg) = row.map_err(map_open_error)?;
                if let Some(segment_id) = u32::try_from(raw_seg).ok().and_then(SegmentId::new) {
                    if let Some(note) = notes.for_record(&record_id) {
                        if !seen.insert(&note.note_id) {
                            continue;
                        }
                    }
                    hits.push(WorkspaceSearchHit { record_id, segment_id, score: 1.0 });
                    if hits.len() == limit {
                        break;
                    }
                }
            }
            return Ok(hits);
        }
        return Ok(Vec::new());
    };
    match execute_two_stage_search(conn, &plan, &sql_filter, limit, notes) {
        Ok(hits) => Ok(hits),
        Err(err) if is_fts_corrupt_error(&err) => {
            rebuild_fts_indexes_from_authoritative_db(conn)?;
            on_healed();
            execute_two_stage_search(conn, &plan, &sql_filter, limit, notes)
                .map_err(map_open_error)
        }
        Err(err) => Err(map_open_error(err)),
    }
}

fn rebuild_fts_indexes_from_authoritative_db(conn: &Connection) -> Result<(), StoreError> {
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

fn is_fts_corrupt_error(err: &rusqlite::Error) -> bool {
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

struct SqlFilter<'a> {
    notes: &'a super::VoiceNotes,
    grouped: bool,
    date_from: Option<i64>,
    date_to: Option<i64>,
    speaker_lower: Option<String>,
    mode_lower: Option<String>,
}

impl<'a> SqlFilter<'a> {
    fn from_search_filter(
        filter: &SearchFilter,
        notes: &'a super::VoiceNotes,
        grouped: bool,
    ) -> Option<Self> {
        let date_from = match filter.date_from {
            None => None,
            Some(v) => Some(i64::try_from(v).ok()?),
        };
        let date_to = filter
            .date_to
            .map(|v| i64::try_from(v).unwrap_or(i64::MAX));
        if matches!((date_from, date_to), (Some(from), Some(to)) if from > to) {
            return None;
        }
        let speaker_lower = filter.normalized_speaker().map(str::to_ascii_lowercase);
        let mode_lower = filter.normalized_mode().map(str::to_ascii_lowercase);
        Some(Self {
            notes,
            grouped,
            date_from,
            date_to,
            speaker_lower,
            mode_lower,
        })
    }

    fn is_empty(&self) -> bool {
        !self.has_record_filter() && !self.has_speaker()
    }

    fn has_record_filter(&self) -> bool {
        self.date_from.is_some() || self.date_to.is_some() || self.mode_lower.is_some()
    }

    fn speaker_lower(&self) -> Option<&str> {
        self.speaker_lower.as_deref()
    }

    fn has_speaker(&self) -> bool {
        self.speaker_lower.is_some()
    }

    fn push_record_predicates(&self, alias: &str, sql: &mut String, args: &mut Vec<SqlValue>) {
        if let Some(mode) = self.mode_lower.as_deref() {
            sql.push_str(&format!(" AND {alias}.mode = ?"));
            args.push(SqlValue::Text(mode.to_owned()));
        }
        sql.push_str(&format!(
            " AND {alias}.retention_kind IN ('active', 'archived')"
        ));
        if let Some(from) = self.date_from {
            sql.push_str(&format!(" AND {alias}.created_at >= ?"));
            args.push(SqlValue::Integer(from));
        }
        if let Some(to) = self.date_to {
            sql.push_str(&format!(" AND {alias}.created_at <= ?"));
            args.push(SqlValue::Integer(to));
        }
    }

    fn push_speaker_predicate(&self, alias: &str, sql: &mut String, args: &mut Vec<SqlValue>) {
        if let Some(speaker) = self.speaker_lower.as_deref() {
            sql.push_str(&format!(
                " AND {alias}.speaker != '' AND LOWER(RTRIM(TRIM({alias}.speaker), ':： ')) = ?"
            ));
            args.push(SqlValue::Text(speaker.to_owned()));
        }
    }

    fn push_title_speaker_exists(
        &self,
        title_alias: &str,
        sql: &mut String,
        args: &mut Vec<SqlValue>,
    ) {
        if let Some(speaker) = self.speaker_lower.as_deref() {
            sql.push_str(&format!(
                " AND EXISTS (SELECT 1 FROM record_segments s \
                  WHERE s.record_id = {title_alias}.record_id \
                    AND s.speaker != '' \
                    AND LOWER(RTRIM(TRIM(s.speaker), ':： ')) = ?)"
            ));
            args.push(SqlValue::Text(speaker.to_owned()));
        }
    }
}

struct TwoStageQuery {
    terms: Vec<String>,
    clause_groups: Vec<Vec<String>>,
    stage1_and: String,
    stage2_or: Option<String>,
}

fn is_cjk_char(ch: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&ch)
}

fn join_quoted_or(terms: &[String]) -> String {
    let mut out = String::with_capacity(terms.len() * 12);
    for (i, term) in terms.iter().enumerate() {
        if i != 0 {
            out.push_str(" OR ");
        }
        out.push('"');
        out.push_str(term);
        out.push('"');
    }
    out
}

fn build_two_stage_fts_queries(query: &str) -> Option<TwoStageQuery> {
    let raw_terms = tokenize_for_query(query);
    if raw_terms.is_empty() {
        return None;
    }
    let has_multi_char = raw_terms.iter().any(|term| term.chars().count() >= 2);
    let primary: Vec<String> = if has_multi_char {
        raw_terms
            .into_iter()
            .filter(|term| term.chars().count() >= 2)
            .collect()
    } else {
        raw_terms
    };
    if primary.is_empty() {
        return None;
    }

    let allowed: HashSet<&str> = primary.iter().map(String::as_str).collect();
    let mut covered: HashSet<String> = HashSet::with_capacity(primary.len());
    let mut clauses: Vec<String> = Vec::with_capacity(primary.len());
    let mut clause_groups: Vec<Vec<String>> = Vec::with_capacity(primary.len());

    for word in query
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|part| !part.is_empty())
    {
        let word_terms = tokenize_for_query(word);
        let mut latin_group: Vec<String> = Vec::new();
        for term in word_terms {
            if !allowed.contains(term.as_str()) {
                continue;
            }
            if term.chars().any(is_cjk_char) {
                if covered.insert(term.clone()) {
                    clauses.push(format!("\"{term}\""));
                    clause_groups.push(vec![term]);
                }
            } else if covered.insert(term.clone()) {
                latin_group.push(term);
            }
        }
        if latin_group.len() == 1 {
            if let Some(only) = latin_group.pop() {
                clauses.push(format!("\"{only}\""));
                clause_groups.push(vec![only]);
            }
        } else if latin_group.len() > 1 {
            clauses.push(format!("({})", join_quoted_or(&latin_group)));
            clause_groups.push(latin_group);
        }
    }

    for term in &primary {
        if covered.insert(term.clone()) {
            clauses.push(format!("\"{term}\""));
            clause_groups.push(vec![term.clone()]);
        }
    }

    let stage1_and = clauses.join(" AND ");
    let stage2_or = (clauses.len() > 1).then(|| join_quoted_or(&primary));

    Some(TwoStageQuery {
        terms: primary,
        clause_groups,
        stage1_and,
        stage2_or,
    })
}

type DirectRecordGroup = (String, String, Vec<(SegmentId, String, String)>);

fn has_speaker_index(conn: &Connection) -> rusqlite::Result<bool> {
    let exists: i64 = conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = 'idx_record_segments_speaker')",
        )?
        .query_row([], |row| row.get(0))?;
    Ok(exists != 0)
}

pub(super) fn title_tokens(title: &str, edition: Option<&str>) -> String {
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

fn indexed_title(conn: &Connection, filter: &SqlFilter, row: &rusqlite::Row<'_>, col: usize) -> rusqlite::Result<String> {
    let title: String = row.get(col)?;
    let id: String = row.get(col - 1)?;
    let edition = super::sqlite::voice_edition::search::for_record(conn, filter.notes, filter.grouped, &id)?;
    Ok(title_tokens(&title, edition.as_deref()))
}

fn probe_filtered_speaker_groups(
    conn: &Connection,
    filter: &SqlFilter,
) -> rusqlite::Result<Option<Vec<DirectRecordGroup>>> {
    let mut sql = String::from(
        "SELECT s.record_id, r.title, s.segment_id, s.speaker, s.text \
         FROM record_segments s \
         JOIN records r ON r.id = s.record_id \
         WHERE 1=1",
    );
    let mut args = Vec::new();
    filter.push_speaker_predicate("s", &mut sql, &mut args);
    filter.push_record_predicates("r", &mut sql, &mut args);
    sql.push_str(" ORDER BY s.record_id ASC, s.segment_id ASC LIMIT ?");
    args.push(SqlValue::Integer(
        i64::try_from(FILTERED_DIRECT_SEGMENT_CAP + 1).unwrap_or(i64::MAX),
    ));

    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |row| {
        Ok((
            row.get::<_, String>(0)?,
            indexed_title(conn, filter, row, 1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    })?;

    let mut groups: Vec<DirectRecordGroup> = Vec::new();
    let mut total_segments = 0usize;
    for row in rows {
        let (rec_id, title, raw_seg, speaker, text) = row?;
        total_segments += 1;
        if total_segments > FILTERED_DIRECT_SEGMENT_CAP {
            return Ok(None);
        }
        let Some(seg_id) = u32::try_from(raw_seg).ok().and_then(SegmentId::new) else {
            continue;
        };
        if let Some(last) = groups.last_mut().filter(|(id, _, _)| id == &rec_id) {
            last.2.push((seg_id, speaker, text));
        } else {
            groups.push((rec_id, title, vec![(seg_id, speaker, text)]));
        }
    }
    Ok(Some(groups))
}

fn probe_filtered_records(
    conn: &Connection,
    filter: &SqlFilter,
) -> rusqlite::Result<Option<Vec<(String, String)>>> {
    let mut sql = String::from("SELECT r.id, r.title, r.segment_count FROM records r WHERE 1=1");
    let mut args = Vec::new();
    filter.push_record_predicates("r", &mut sql, &mut args);
    sql.push_str(" AND r.segment_count > 0 LIMIT ?");
    args.push(SqlValue::Integer(
        i64::try_from(FILTERED_DIRECT_RECORD_CAP + 1).unwrap_or(i64::MAX),
    ));
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |row| {
        Ok((
            row.get::<_, String>(0)?,
            indexed_title(conn, filter, row, 1)?,
            usize::try_from(row.get::<_, i64>(2)?.max(0)).unwrap_or(0),
        ))
    })?;
    let mut out = Vec::new();
    let mut total_segments = 0usize;
    for row in rows {
        let (id, title, seg_count) = row?;
        total_segments = total_segments.saturating_add(seg_count);
        out.push((id, title));
        if out.len() > FILTERED_DIRECT_RECORD_CAP || total_segments > FILTERED_DIRECT_SEGMENT_CAP {
            return Ok(None);
        }
    }
    Ok(Some(out))
}

fn load_filtered_record_groups(
    conn: &Connection,
    records: &[(String, String)],
    filter: &SqlFilter,
) -> rusqlite::Result<Vec<DirectRecordGroup>> {
    let mut seg_sql = String::from(
        "SELECT s.segment_id, s.speaker, s.text FROM record_segments s WHERE s.record_id = ?",
    );
    let mut dummy_args = Vec::new();
    filter.push_speaker_predicate("s", &mut seg_sql, &mut dummy_args);
    seg_sql.push_str(" ORDER BY s.segment_id ASC");
    let mut seg_stmt = conn.prepare_cached(&seg_sql)?;

    let mut groups = Vec::with_capacity(records.len());
    for (rec_id, title) in records {
        let mut args = vec![SqlValue::Text(rec_id.clone())];
        if let Some(speaker) = filter.speaker_lower() {
            args.push(SqlValue::Text(speaker.to_owned()));
        }
        let segments: Vec<(SegmentId, String, String)> = seg_stmt
            .query_map(params_from_iter(args), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .filter_map(|res| match res {
                Ok((raw_seg, speaker, text)) => {
                    let seg_id = u32::try_from(raw_seg).ok().and_then(SegmentId::new)?;
                    Some(Ok((seg_id, speaker, text)))
                }
                Err(err) => Some(Err(err)),
            })
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !segments.is_empty() {
            groups.push((rec_id.clone(), title.clone(), segments));
        }
    }
    Ok(groups)
}

fn matches_all_clause_groups(tokens: &HashSet<&str>, groups: &[Vec<String>]) -> bool {
    groups
        .iter()
        .all(|group| group.iter().any(|tok| tokens.contains(tok.as_str())))
}

fn score_direct_filtered_groups(
    plan: &TwoStageQuery,
    groups: &[DirectRecordGroup],
    limit: usize,
    notes: Option<&super::VoiceNotes>,
) -> Vec<WorkspaceSearchHit> {
    let mut stage1_scores = BTreeMap::<(String, SegmentId), f64>::new();
    let mut stage2_scores = BTreeMap::<(String, SegmentId), f64>::new();
    let allow_stage2 = plan.stage2_or.is_some();
    let mut exact_body = HashSet::new();
    let mut partial_body = HashSet::new();

    for (rec_id, title, segments) in groups {
        if segments.is_empty() {
            continue;
        }
        let first_seg = segments[0].0;

        let mut best_s1: Option<(SegmentId, f64)> = None;
        let mut best_s2: Option<(SegmentId, f64)> = None;
        let mut rec_s1_hits: Vec<(SegmentId, f64)> = Vec::new();
        let mut rec_s2_hits: Vec<(SegmentId, f64)> = Vec::new();

        for (seg_id, speaker, text) in segments {
            let combined = searchable_speaker_text(speaker, text);
            let indexed = tokenize_for_index(&combined);
            let token_set: HashSet<&str> = indexed.split_ascii_whitespace().collect();
            let Some(score) = score_tokenized_text(&indexed, &plan.terms) else {
                continue;
            };
            if matches_all_clause_groups(&token_set, &plan.clause_groups) {
                rec_s1_hits.push((*seg_id, score));
                if best_s1.is_none_or(|(bs, bsc)| {
                    score > bsc || (score == bsc && *seg_id < bs)
                }) {
                    best_s1 = Some((*seg_id, score));
                }
            } else if allow_stage2 {
                rec_s2_hits.push((*seg_id, score));
                if best_s2.is_none_or(|(bs, bsc)| {
                    score > bsc || (score == bsc && *seg_id < bs)
                }) {
                    best_s2 = Some((*seg_id, score));
                }
            }
        }

        let title_indexed = title.as_str();
        let first_seg = title_indexed
            .split_once('\n')
            .and_then(|(_, edition)| edition_hit_segment(edition, &plan.terms))
            .filter(|id| segments.iter().any(|(seg, _, _)| seg == id))
            .unwrap_or(first_seg);
        let title_tokens: HashSet<&str> = title_indexed.split_ascii_whitespace().collect();
        let title_score = score_tokenized_text(title_indexed, &plan.terms);
        let title_is_s1 = title_score.is_some()
            && matches_all_clause_groups(&title_tokens, &plan.clause_groups);

        if notes.is_some() {
            if let Some((seg, sc)) = best_s1 {
                exact_body.insert(rec_id.as_str());
                let boost = if title_is_s1 {
                    title_score.unwrap_or(0.0)
                } else {
                    0.0
                };
                stage1_scores.insert((rec_id.clone(), seg), sc + boost);
            } else if title_is_s1 {
                let (seg, body_sc) = best_s2.unwrap_or((first_seg, 0.0));
                stage1_scores.insert(
                    (rec_id.clone(), seg),
                    body_sc + title_score.unwrap_or(0.0),
                );
            } else if allow_stage2 {
                if let Some((seg, sc)) = best_s2 {
                    partial_body.insert(rec_id.as_str());
                    stage2_scores.insert(
                        (rec_id.clone(), seg),
                        sc + title_score.unwrap_or(0.0),
                    );
                } else if let Some(tsc) = title_score {
                    stage2_scores.insert((rec_id.clone(), first_seg), tsc);
                }
            }
        } else {
            for (seg, sc) in rec_s1_hits {
                stage1_scores.insert((rec_id.clone(), seg), sc);
            }
            if title_is_s1 {
                let tsc = title_score.unwrap_or(0.0);
                if let Some((seg, _)) = best_s1 {
                    *stage1_scores.entry((rec_id.clone(), seg)).or_default() += tsc;
                } else {
                    let (seg, body_sc) = best_s2.unwrap_or((first_seg, 0.0));
                    *stage1_scores.entry((rec_id.clone(), seg)).or_default() += body_sc + tsc;
                }
            }
            if allow_stage2 {
                for (seg, sc) in rec_s2_hits {
                    stage2_scores.insert((rec_id.clone(), seg), sc);
                }
                if !title_is_s1 {
                    if let Some(tsc) = title_score {
                        let target = best_s2.map_or(first_seg, |(s, _)| s);
                        *stage2_scores.entry((rec_id.clone(), target)).or_default() += tsc;
                    }
                }
            }
        }
    }

    if let Some(notes) = notes {
        for (scores, body) in [
            (&mut stage1_scores, exact_body),
            (&mut stage2_scores, partial_body),
        ] {
            let groups: HashSet<_> = body.iter().map(|id| notes.group_key(id)).collect();
            scores.retain(|(id, _), _| {
                !groups.contains(&notes.group_key(id)) || body.contains(id.as_str())
            });
        }
    }
    finalize_ranked_hits(stage1_scores, stage2_scores, limit, notes)
}

fn execute_two_stage_search(
    conn: &Connection,
    plan: &TwoStageQuery,
    filter: &SqlFilter,
    limit: usize,
    notes: Option<&super::VoiceNotes>,
) -> rusqlite::Result<Vec<WorkspaceSearchHit>> {
    if filter.has_speaker() && has_speaker_index(conn)? {
        if let Some(groups) = probe_filtered_speaker_groups(conn, filter)? {
            if groups.is_empty() {
                return Ok(Vec::new());
            }
            return Ok(score_direct_filtered_groups(
                plan,
                &groups,
                limit,
                notes,
            ));
        }
    }
    if filter.has_record_filter() {
        if let Some(direct_records) = probe_filtered_records(conn, filter)? {
            if direct_records.is_empty() {
                return Ok(Vec::new());
            }
            let groups = load_filtered_record_groups(conn, &direct_records, filter)?;
            return Ok(score_direct_filtered_groups(
                plan,
                &groups,
                limit,
                notes,
            ));
        }
    }

    // Allow for physical duplicates before the exact BM25 cut. Preserve the
    // existing bounded stratified search for queries beyond the exact cap.
    let physical_limit = notes.map_or(limit, |n| {
        limit
            .saturating_add(n.extra_members())
            .min(EXACT_BM25_PROBE_CAP)
            .max(limit)
    });
    let fetch_limit = limit.saturating_mul(4).max(256).max(physical_limit);
    let mut stage1_scores = BTreeMap::<(String, SegmentId), f64>::new();
    run_search_stage(
        conn,
        &plan.stage1_and,
        plan.stage2_or.as_deref(),
        plan,
        filter,
        physical_limit,
        fetch_limit,
        notes.is_some(),
        &mut stage1_scores,
    )?;

    let stage1_count = if let Some(notes) = notes {
        stage1_scores
            .keys()
            .map(|(record_id, _)| notes.group_key(record_id))
            .collect::<HashSet<_>>()
            .len()
    } else {
        stage1_scores.len()
    };

    let mut stage2_scores = BTreeMap::<(String, SegmentId), f64>::new();
    if stage1_count < limit {
        if let Some(or_expr) = plan.stage2_or.as_deref() {
            run_search_stage(
                conn,
                or_expr,
                None,
                plan,
                filter,
                physical_limit,
                fetch_limit,
                notes.is_some(),
                &mut stage2_scores,
            )?;
        }
    }

    Ok(finalize_ranked_hits(
        stage1_scores,
        stage2_scores,
        limit,
        notes,
    ))
}

fn finalize_ranked_hits(
    stage1_scores: BTreeMap<(String, SegmentId), f64>,
    stage2_scores: BTreeMap<(String, SegmentId), f64>,
    limit: usize,
    notes: Option<&super::VoiceNotes>,
) -> Vec<WorkspaceSearchHit> {
    let mut ranked: Vec<(bool, WorkspaceSearchHit)> =
        Vec::with_capacity(stage1_scores.len() + stage2_scores.len());
    for ((record_id, segment_id), score) in &stage1_scores {
        if score.is_finite() && *score > 0.0 {
            ranked.push((
                true,
                WorkspaceSearchHit {
                    record_id: record_id.clone(),
                    segment_id: *segment_id,
                    score: *score,
                },
            ));
        }
    }
    for ((record_id, segment_id), score) in stage2_scores {
        if !score.is_finite() || score <= 0.0 {
            continue;
        }
        if stage1_scores.contains_key(&(record_id.clone(), segment_id)) {
            continue;
        }
        ranked.push((
            false,
            WorkspaceSearchHit {
                record_id,
                segment_id,
                score,
            },
        ));
    }

    ranked.sort_unstable_by(|(a_s1, a), (b_s1, b)| {
        b_s1.cmp(a_s1)
            .then_with(|| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal))
            .then_with(|| a.record_id.cmp(&b.record_id))
            .then_with(|| a.segment_id.cmp(&b.segment_id))
    });

    // Keep the winning physical source intact for navigation. Stage-one
    // matches sort before partial matches, including across note members.
    let mut seen = HashSet::new();
    ranked
        .into_iter()
        .filter(|(_, hit)| {
            notes.is_none_or(|notes| {
                let (is_note, id) = notes.group_key(&hit.record_id);
                seen.insert((is_note, id.to_owned()))
            })
        })
        .take(limit)
        .map(|(_, hit)| hit)
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn run_search_stage(
    conn: &Connection,
    match_expr: &str,
    title_body_fallback_expr: Option<&str>,
    plan: &TwoStageQuery,
    filter: &SqlFilter,
    limit: usize,
    fetch_limit: usize,
    grouped_by_record: bool,
    scores: &mut BTreeMap<(String, SegmentId), f64>,
) -> rusqlite::Result<()> {
    let terms = &plan.terms;
    let mut best_per_record = HashMap::<String, (SegmentId, f64)>::new();
    let (body_rows, body_is_broad) = query_body_stage(
        conn,
        match_expr,
        terms,
        filter,
        limit,
        fetch_limit,
        grouped_by_record,
    )?;
    collect_scored_body_rows(body_rows, scores, &mut best_per_record);

    // A note-wide description must never displace a matching quote from
    // another physical member of the same recording.
    let body_notes: HashSet<_> = best_per_record
        .keys()
        .filter_map(|id| filter.notes.for_record(id).map(|n| &n.note_id))
        .collect();
    let title_hits = query_title_stage(conn, match_expr, plan, filter, fetch_limit)?;
    for (record_id, title_score) in title_hits {
        if !title_score.is_finite() || title_score <= 0.0 {
            continue;
        }
        if grouped_by_record && !best_per_record.contains_key(&record_id)
            && filter.notes.for_record(&record_id).is_some_and(|n| body_notes.contains(&n.note_id))
        {
            continue;
        }
        if let Some(&(best_seg, _)) = best_per_record.get(&record_id) {
            *scores.entry((record_id, best_seg)).or_default() += title_score;
        } else {
            let resolved = resolve_title_hit_segment(
                conn,
                &record_id,
                match_expr,
                title_body_fallback_expr,
                terms,
                filter,
                body_is_broad,
            )?;
            if let Some((seg_id, body_score)) = resolved {
                let total = body_score + title_score;
                best_per_record.insert(record_id.clone(), (seg_id, total));
                *scores.entry((record_id, seg_id)).or_default() += total;
            }
        }
    }
    Ok(())
}

fn probe_fts_count(
    conn: &Connection,
    table: &str,
    match_expr: &str,
    cap_plus_one: usize,
) -> rusqlite::Result<usize> {
    let sql = format!(
        "SELECT COUNT(*) FROM (SELECT rowid FROM {table} WHERE {table} MATCH ?1 LIMIT ?2)"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let count: i64 = stmt.query_row(
        params![match_expr, i64::try_from(cap_plus_one).unwrap_or(i64::MAX)],
        |row| row.get(0),
    )?;
    Ok(usize::try_from(count.max(0)).unwrap_or(0))
}

fn fts_rowid_bounds(
    conn: &Connection,
    table: &str,
    match_expr: &str,
) -> rusqlite::Result<Option<(i64, i64)>> {
    let min_sql = format!(
        "SELECT rowid FROM {table} WHERE {table} MATCH ?1 ORDER BY rowid ASC LIMIT 1"
    );
    let max_sql = format!(
        "SELECT rowid FROM {table} WHERE {table} MATCH ?1 ORDER BY rowid DESC LIMIT 1"
    );
    let min_id: Option<i64> = conn
        .prepare_cached(&min_sql)?
        .query_row([match_expr], |row| row.get(0))
        .optional()?;
    let Some(min_id) = min_id else {
        return Ok(None);
    };
    let max_id: Option<i64> = conn
        .prepare_cached(&max_sql)?
        .query_row([match_expr], |row| row.get(0))
        .optional()?;
    Ok(Some((min_id, max_id.unwrap_or(min_id))))
}

type ScoredBodyRow = (String, SegmentId, f64);
type BodyStageOutput = (Vec<ScoredBodyRow>, bool);

fn query_body_stage(
    conn: &Connection,
    match_expr: &str,
    terms: &[String],
    filter: &SqlFilter,
    limit: usize,
    fetch_limit: usize,
    grouped_by_record: bool,
) -> rusqlite::Result<BodyStageOutput> {
    let probe_cap = if filter.is_empty() {
        fetch_limit.max(EXACT_BM25_PROBE_CAP)
    } else {
        fetch_limit.max(EXACT_BM25_FILTERED_PROBE_CAP)
    };
    let raw_count = probe_fts_count(conn, "record_search_fts", match_expr, probe_cap + 1)?;
    if raw_count == 0 {
        return Ok((Vec::new(), false));
    }

    if raw_count == 1 {
        return Ok((
            query_single_body_hit(conn, match_expr, terms, filter)?,
            false,
        ));
    }

    if raw_count <= probe_cap {
        return Ok((
            query_exact_body_bm25(
                conn,
                match_expr,
                filter,
                limit,
                fetch_limit,
                grouped_by_record,
            )?,
            false,
        ));
    }

    let rows =
        query_broad_body_stratified(conn, match_expr, terms, filter, limit, grouped_by_record)?;
    Ok((rows, true))
}

fn query_single_body_hit(
    conn: &Connection,
    match_expr: &str,
    terms: &[String],
    filter: &SqlFilter,
) -> rusqlite::Result<Vec<ScoredBodyRow>> {
    let mut sql = String::from(
        "SELECT s.record_id, s.segment_id, s.speaker, s.text \
         FROM record_search_fts f \
         CROSS JOIN record_segments s ON s.rowid = f.rowid",
    );
    let mut args = vec![SqlValue::Text(match_expr.to_owned())];
    if filter.has_record_filter() {
        sql.push_str(" CROSS JOIN records r ON r.id = s.record_id");
    }
    sql.push_str(" WHERE f.record_search_fts MATCH ?");
    if filter.has_record_filter() {
        filter.push_record_predicates("r", &mut sql, &mut args);
    }
    filter.push_speaker_predicate("s", &mut sql, &mut args);
    sql.push_str(" LIMIT 1");
    let mut stmt = conn.prepare_cached(&sql)?;
    let hit: Option<(String, i64, String, String)> = stmt
        .query_row(params_from_iter(args), |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .optional()?;
    let Some((record_id, raw_seg, speaker, text)) = hit else {
        return Ok(Vec::new());
    };
    let Some(seg_id) = u32::try_from(raw_seg).ok().and_then(SegmentId::new) else {
        return Ok(Vec::new());
    };
    let score = score_candidate_text(&searchable_speaker_text(&speaker, &text), terms);
    Ok(vec![(record_id, seg_id, score)])
}

fn query_exact_body_bm25_deferred(
    conn: &Connection,
    match_expr: &str,
    row_limit: usize,
) -> rusqlite::Result<Vec<ScoredBodyRow>> {
    let sql_limit = i64::try_from(row_limit).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare_cached(
        "SELECT s.record_id, s.segment_id, cand.score \
         FROM ( \
             SELECT rowid, -rank AS score \
             FROM record_search_fts \
             WHERE record_search_fts MATCH ?1 \
             ORDER BY rank \
             LIMIT ?2 \
         ) cand \
         JOIN record_segments s ON s.rowid = cand.rowid",
    )?;
    let rows = stmt.query_map(params![match_expr, sql_limit], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, f64>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (record_id, raw_seg, score) = row?;
        if let Some(seg_id) = u32::try_from(raw_seg).ok().and_then(SegmentId::new) {
            if score.is_finite() && score > 0.0 {
                out.push((record_id, seg_id, score));
            }
        }
    }
    Ok(out)
}

fn query_exact_body_bm25(
    conn: &Connection,
    match_expr: &str,
    filter: &SqlFilter,
    limit: usize,
    fetch_limit: usize,
    grouped_by_record: bool,
) -> rusqlite::Result<Vec<ScoredBodyRow>> {
    if filter.is_empty() {
        if !grouped_by_record {
            return query_exact_body_bm25_deferred(conn, match_expr, fetch_limit);
        }
        let deferred_limit = fetch_limit.max(limit.saturating_mul(8));
        let raw = query_exact_body_bm25_deferred(conn, match_expr, deferred_limit)?;
        let raw_len = raw.len();
        let mut best = HashMap::<String, (SegmentId, f64)>::new();
        for (record_id, seg_id, score) in raw {
            match best.get_mut(&record_id) {
                Some((best_seg, best_score)) => {
                    if score > *best_score || (score == *best_score && seg_id < *best_seg) {
                        *best_seg = seg_id;
                        *best_score = score;
                    }
                }
                None => {
                    best.insert(record_id, (seg_id, score));
                }
            }
        }
        if best.len() >= limit || raw_len < deferred_limit {
            return Ok(best
                .into_iter()
                .map(|(record_id, (seg_id, score))| (record_id, seg_id, score))
                .collect());
        }
    }

    let sql_limit = i64::try_from(fetch_limit).unwrap_or(i64::MAX);
    let mut sql = if grouped_by_record {
        String::from(
            "SELECT s.record_id, s.segment_id, -MIN(f.rank) \
             FROM record_search_fts f \
             CROSS JOIN record_segments s ON s.rowid = f.rowid",
        )
    } else {
        String::from(
            "SELECT s.record_id, s.segment_id, -f.rank \
             FROM record_search_fts f \
             CROSS JOIN record_segments s ON s.rowid = f.rowid",
        )
    };
    let mut args = Vec::new();
    if filter.has_record_filter() {
        sql.push_str(" CROSS JOIN records r ON r.id = s.record_id");
    }
    sql.push_str(" WHERE f.record_search_fts MATCH ?");
    args.push(SqlValue::Text(match_expr.to_owned()));
    if filter.has_record_filter() {
        filter.push_record_predicates("r", &mut sql, &mut args);
    }
    filter.push_speaker_predicate("s", &mut sql, &mut args);
    if grouped_by_record {
        sql.push_str(" GROUP BY s.record_id ORDER BY MIN(f.rank), s.record_id ASC, s.segment_id ASC LIMIT ?");
    } else {
        sql.push_str(" ORDER BY f.rank, s.record_id ASC, s.segment_id ASC LIMIT ?");
    }
    args.push(SqlValue::Integer(sql_limit));

    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, f64>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (record_id, raw_seg, score) = row?;
        if let Some(seg_id) = u32::try_from(raw_seg).ok().and_then(SegmentId::new) {
            if score.is_finite() && score > 0.0 {
                out.push((record_id, seg_id, score));
            }
        }
    }
    Ok(out)
}

type BodyCandidateRow = (i64, String, SegmentId, String, String);

struct BodyCandidateBuffer {
    seen: HashSet<i64>,
    rows: Vec<BodyCandidateRow>,
}

impl BodyCandidateBuffer {
    fn with_capacity(cap: usize) -> Self {
        Self {
            seen: HashSet::with_capacity(cap),
            rows: Vec::with_capacity(cap),
        }
    }

    fn contains(&self, rowid: i64) -> bool {
        self.seen.contains(&rowid)
    }

    fn push_unique(
        &mut self,
        rowid: i64,
        record_id: String,
        seg_id: SegmentId,
        speaker: String,
        text: String,
    ) {
        if self.seen.insert(rowid) {
            self.rows.push((rowid, record_id, seg_id, speaker, text));
        }
    }

    fn into_rows(self) -> Vec<BodyCandidateRow> {
        self.rows
    }
}

type SliceSummary = (usize, usize, Option<String>, Option<i64>);

fn collect_bounded_fts_slice(
    conn: &Connection,
    match_expr: &str,
    range: Option<(i64, i64)>,
    ascending: bool,
    slice_limit: usize,
    filter: &SqlFilter,
    buf: &mut BodyCandidateBuffer,
) -> rusqlite::Result<SliceSummary> {
    let order = if ascending { "ASC" } else { "DESC" };
    let mut sql = String::from(
        "SELECT f.rowid, s.record_id, s.segment_id, s.speaker, s.text \
         FROM record_search_fts f \
         CROSS JOIN record_segments s ON s.rowid = f.rowid",
    );
    let mut args = vec![SqlValue::Text(match_expr.to_owned())];
    if filter.has_record_filter() {
        sql.push_str(" CROSS JOIN records r ON r.id = s.record_id");
    }
    sql.push_str(" WHERE f.record_search_fts MATCH ?");
    if let Some((lo, hi)) = range {
        sql.push_str(" AND f.rowid BETWEEN ? AND ?");
        args.push(SqlValue::Integer(lo));
        args.push(SqlValue::Integer(hi));
    }
    if filter.has_record_filter() {
        filter.push_record_predicates("r", &mut sql, &mut args);
    }
    filter.push_speaker_predicate("s", &mut sql, &mut args);
    sql.push_str(&format!(" ORDER BY f.rowid {order} LIMIT ?"));
    args.push(SqlValue::Integer(
        i64::try_from(slice_limit).unwrap_or(i64::MAX),
    ));

    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    })?;
    let mut fetched = 0usize;
    let mut slice_records = HashSet::<String>::new();
    let mut last_record_id = None;
    let mut last_rowid = None;
    for row in rows {
        let (rowid, record_id, raw_seg, speaker, text) = row?;
        fetched += 1;
        slice_records.insert(record_id.clone());
        last_record_id = Some(record_id.clone());
        last_rowid = Some(rowid);
        if buf.contains(rowid) {
            continue;
        }
        if let Some(seg_id) = u32::try_from(raw_seg).ok().and_then(SegmentId::new) {
            buf.push_unique(rowid, record_id, seg_id, speaker, text);
        }
    }
    Ok((fetched, slice_records.len(), last_record_id, last_rowid))
}

fn max_rowid_for_record(conn: &Connection, record_id: &str) -> rusqlite::Result<Option<i64>> {
    conn.prepare_cached("SELECT MAX(rowid) FROM record_segments WHERE record_id = ?1")?
        .query_row([record_id], |row| row.get(0))
        .optional()
        .map(Option::flatten)
}

fn query_broad_body_stratified(
    conn: &Connection,
    match_expr: &str,
    terms: &[String],
    filter: &SqlFilter,
    limit: usize,
    grouped_by_record: bool,
) -> rusqlite::Result<Vec<ScoredBodyRow>> {
    let Some((min_rowid, max_rowid)) = fts_rowid_bounds(conn, "record_search_fts", match_expr)?
    else {
        return Ok(Vec::new());
    };

    let mut candidates = BodyCandidateBuffer::with_capacity(BROAD_RERANK_CAP);

    let buckets = if filter.is_empty() {
        STRATA_UNFILTERED_BUCKETS
    } else {
        STRATA_FILTERED_BUCKETS
    };
    let per_bucket = if filter.is_empty() {
        STRATA_UNFILTERED_PER_BUCKET
    } else {
        limit.clamp(STRATA_PER_BUCKET, 64)
    };
    let span = u128::try_from(max_rowid.saturating_sub(min_rowid)).unwrap_or(0) + 1;
    let bucket_count = buckets as u128;
    let mut seen_records = HashSet::<String>::with_capacity(buckets);
    let mut empty_buckets = 0usize;
    let mut overflow_ranges: Vec<(i64, i64)> = Vec::new();

    for b in 0..buckets {
        let b_u = b as u128;
        let lo_offset = i64::try_from((span * b_u) / bucket_count).unwrap_or(0);
        let hi_offset = if b + 1 == buckets {
            max_rowid.saturating_sub(min_rowid)
        } else {
            i64::try_from(((span * (b_u + 1)) / bucket_count).saturating_sub(1)).unwrap_or(0)
        };
        let mut cursor = min_rowid.saturating_add(lo_offset);
        let hi = min_rowid.saturating_add(hi_offset).min(max_rowid);
        let mut skips = 0usize;
        let mut bucket_fetched = 0usize;
        let mut bucket_last_rowid = None;
        while cursor <= hi {
            let step_limit = if skips == 0 {
                per_bucket
            } else {
                STRATA_CROWD_STEP_LIMIT
            };
            let (fetched, distinct_recs, last_rec, last_rowid) = collect_bounded_fts_slice(
                conn,
                match_expr,
                Some((cursor, hi)),
                true,
                step_limit,
                filter,
                &mut candidates,
            )?;
            bucket_fetched += fetched;
            if last_rowid.is_some() {
                bucket_last_rowid = last_rowid;
            }
            let is_new_record = last_rec
                .as_ref()
                .is_some_and(|rec_id| seen_records.insert(rec_id.clone()));
            let should_skip_crowding = grouped_by_record
                && fetched >= step_limit
                && distinct_recs == 1
                && (b == 0 || !is_new_record)
                && skips < STRATA_CROWD_MAX_SKIPS;
            if !should_skip_crowding {
                break;
            }
            let Some(crowding_rec) = last_rec else {
                break;
            };
            let Some(max_rec_rowid) = max_rowid_for_record(conn, &crowding_rec)? else {
                break;
            };
            let next_cursor = max_rec_rowid.saturating_add(1);
            if next_cursor <= cursor {
                break;
            }
            cursor = next_cursor;
            skips += 1;
        }
        if bucket_fetched == 0 {
            empty_buckets += 1;
        } else if bucket_fetched >= per_bucket {
            if let Some(last_id) = bucket_last_rowid {
                let rem_lo = last_id.saturating_add(1);
                if rem_lo <= hi {
                    overflow_ranges.push((rem_lo, hi));
                }
            }
        }
    }

    if filter.is_empty() && empty_buckets > 0 && !overflow_ranges.is_empty() {
        let mut extra_budget = empty_buckets.min(16);
        'redistribute: for quarter in 1u128..=3 {
            for &(rem_lo, rem_hi) in &overflow_ranges {
                if extra_budget == 0 {
                    break 'redistribute;
                }
                let rem_span = u128::try_from(rem_hi.saturating_sub(rem_lo)).unwrap_or(0) + 1;
                let offset = i64::try_from((rem_span * quarter) / 4).unwrap_or(0);
                let probe_lo = rem_lo.saturating_add(offset).min(rem_hi);
                collect_bounded_fts_slice(
                    conn,
                    match_expr,
                    Some((probe_lo, rem_hi)),
                    true,
                    STRATA_REDISTRIBUTE_LIMIT,
                    filter,
                    &mut candidates,
                )?;
                extra_budget -= 1;
            }
        }
    }

    collect_bounded_fts_slice(
        conn,
        match_expr,
        None,
        false,
        STRATA_TAIL_CAP,
        filter,
        &mut candidates,
    )?;

    let scored_iter = candidates
        .into_rows()
        .into_iter()
        .map(|(_, record_id, seg_id, speaker, text)| {
            Ok((record_id, i64::from(seg_id.ordinal()), speaker, text))
        });
    score_candidate_rows(scored_iter, terms, grouped_by_record)
}

fn score_candidate_rows(
    rows: impl IntoIterator<Item = rusqlite::Result<(String, i64, String, String)>>,
    terms: &[String],
    grouped_by_record: bool,
) -> rusqlite::Result<Vec<(String, SegmentId, f64)>> {
    if grouped_by_record {
        let mut best = HashMap::<String, (SegmentId, f64)>::new();
        for row in rows {
            let (record_id, raw_seg, speaker, text) = row?;
            let Some(seg_id) = u32::try_from(raw_seg).ok().and_then(SegmentId::new) else {
                continue;
            };
            let score = score_candidate_text(&searchable_speaker_text(&speaker, &text), terms);
            match best.get_mut(&record_id) {
                Some((best_seg, best_score)) => {
                    if score > *best_score || (score == *best_score && seg_id < *best_seg) {
                        *best_seg = seg_id;
                        *best_score = score;
                    }
                }
                None => {
                    best.insert(record_id, (seg_id, score));
                }
            }
        }
        Ok(best
            .into_iter()
            .map(|(record_id, (seg_id, score))| (record_id, seg_id, score))
            .collect())
    } else {
        let mut out = Vec::new();
        for row in rows {
            let (record_id, raw_seg, speaker, text) = row?;
            let Some(seg_id) = u32::try_from(raw_seg).ok().and_then(SegmentId::new) else {
                continue;
            };
            let score = score_candidate_text(&searchable_speaker_text(&speaker, &text), terms);
            out.push((record_id, seg_id, score));
        }
        Ok(out)
    }
}

fn query_title_stage(
    conn: &Connection,
    match_expr: &str,
    plan: &TwoStageQuery,
    filter: &SqlFilter,
    fetch_limit: usize,
) -> rusqlite::Result<Vec<(String, f64)>> {
    let terms = &plan.terms;
    // The shared FTS row includes navigation text. For evidence, recheck
    // the actual user title and uniquely cited lines before truncation.
    let needs_check = |id: &str| !filter.grouped && filter.notes.for_record(id).is_some();
    let matches = |title: &str| {
        if match_expr == plan.stage1_and {
            matches_all_clause_groups(&title.split_ascii_whitespace().collect(), &plan.clause_groups)
        } else {
            score_tokenized_text(title, terms).is_some()
        }
    };
    let probe_cap = fetch_limit.max(EXACT_BM25_TITLE_CAP);
    let count = probe_fts_count(conn, "record_title_fts", match_expr, probe_cap + 1)?;
    if count == 0 {
        return Ok(Vec::new());
    }

    if count == 1 {
        let mut sql = String::from(
            "SELECT t.record_id, r.title \
             FROM record_title_fts t \
             CROSS JOIN records r ON r.rowid = t.rowid \
             WHERE t.record_title_fts MATCH ?",
        );
        let mut args = vec![SqlValue::Text(match_expr.to_owned())];
        if filter.has_record_filter() {
            filter.push_record_predicates("r", &mut sql, &mut args);
        }
        filter.push_title_speaker_exists("t", &mut sql, &mut args);
        sql.push_str(" LIMIT 1");
        let hit: Option<(String, String)> = conn
            .prepare_cached(&sql)?
            .query_row(params_from_iter(args), |row| {
                Ok((row.get(0)?, indexed_title(conn, filter, row, 1)?))
            })
            .optional()?;
        return Ok(hit
            .filter(|(id, title)| !needs_check(id) || matches(title))
            .map(|(record_id, title)| {
                vec![(
                    record_id,
                    score_tokenized_text(&title, terms).unwrap_or(0.001),
                )]
            })
            .unwrap_or_default());
    }

    if count <= probe_cap {
        let sql_limit = i64::try_from(count).unwrap_or(i64::MAX);
        let mut sql = String::from("SELECT t.record_id, -t.rank FROM record_title_fts t");
        let mut args = vec![SqlValue::Text(match_expr.to_owned())];
        if filter.has_record_filter() {
            sql.push_str(" CROSS JOIN records r ON r.rowid = t.rowid");
        }
        sql.push_str(" WHERE t.record_title_fts MATCH ?");
        if filter.has_record_filter() {
            filter.push_record_predicates("r", &mut sql, &mut args);
        }
        filter.push_title_speaker_exists("t", &mut sql, &mut args);
        sql.push_str(" ORDER BY t.rank, t.record_id ASC LIMIT ?");
        args.push(SqlValue::Integer(sql_limit));
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
        })?;
        let mut hits = Vec::new();
        for row in rows {
            let (id, score) = row?;
            if needs_check(&id) {
                let title = conn
                    .prepare_cached("SELECT id, title FROM records WHERE id=?1")?
                    .query_row([&id], |row| indexed_title(conn, filter, row, 1))?;
                if !matches(&title) {
                    continue;
                }
            }
            hits.push((id, score));
            if hits.len() == fetch_limit {
                break;
            }
        }
        return Ok(hits);
    }

    let Some((min_rowid, max_rowid)) = fts_rowid_bounds(conn, "record_title_fts", match_expr)?
    else {
        return Ok(Vec::new());
    };
    let span = u128::try_from(max_rowid.saturating_sub(min_rowid)).unwrap_or(0) + 1;
    let buckets = STRATA_TITLE_BUCKETS;
    let per_bucket = (BROAD_RERANK_CAP / buckets).clamp(8, 32);
    let mut seen = HashSet::<i64>::new();
    let mut out = Vec::new();

    let mut collect_titles =
        |range: Option<(i64, i64)>, asc: bool, cap: usize| -> rusqlite::Result<()> {
            let order = if asc { "ASC" } else { "DESC" };
            let mut sql = String::from(
                "SELECT t.rowid, t.record_id, r.title \
             FROM record_title_fts t \
             CROSS JOIN records r ON r.rowid = t.rowid \
             WHERE t.record_title_fts MATCH ?",
            );
            let mut args = vec![SqlValue::Text(match_expr.to_owned())];
            if let Some((lo, hi)) = range {
                sql.push_str(" AND t.rowid BETWEEN ? AND ?");
                args.push(SqlValue::Integer(lo));
                args.push(SqlValue::Integer(hi));
            }
            if filter.has_record_filter() {
                filter.push_record_predicates("r", &mut sql, &mut args);
            }
            filter.push_title_speaker_exists("t", &mut sql, &mut args);
            sql.push_str(&format!(" ORDER BY t.rowid {order} LIMIT ?"));
            args.push(SqlValue::Integer(i64::try_from(cap).unwrap_or(i64::MAX)));
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(params_from_iter(args), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    indexed_title(conn, filter, row, 2)?,
                ))
            })?;
            for row in rows {
                let (rowid, record_id, title) = row?;
                if seen.insert(rowid) && (!needs_check(&record_id) || matches(&title)) {
                    out.push((
                        record_id,
                        score_tokenized_text(&title, terms).unwrap_or(0.001),
                    ));
                }
            }
            Ok(())
        };

    for b in 0..buckets {
        let b_u = b as u128;
        let lo =
            min_rowid.saturating_add(i64::try_from((span * b_u) / buckets as u128).unwrap_or(0));
        let hi = if b + 1 == buckets {
            max_rowid
        } else {
            min_rowid
                .saturating_add(
                    i64::try_from(((span * (b_u + 1)) / buckets as u128).saturating_sub(1))
                        .unwrap_or(0),
                )
                .min(max_rowid)
        };
        if lo <= hi {
            collect_titles(Some((lo, hi)), true, per_bucket)?;
        }
    }
    collect_titles(None, false, STRATA_TAIL_CAP)?;
    Ok(out)
}

fn edition_hit_segment(title: &str, terms: &[String]) -> Option<SegmentId> {
    title
        .split('\n')
        .enumerate()
        .filter_map(|(ordinal, line)| {
            let id = SegmentId::new(u32::try_from(ordinal + 1).ok()?)?;
            Some((id, score_tokenized_text(line, terms)?))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map(|(id, _)| id)
}

fn resolve_title_hit_segment(
    conn: &Connection,
    record_id: &str,
    match_expr: &str,
    fallback_expr: Option<&str>,
    terms: &[String],
    filter: &SqlFilter,
    body_is_broad: bool,
) -> rusqlite::Result<Option<(SegmentId, f64)>> {
    let speaker_lower = filter.speaker_lower();
    let edition_segment = || -> rusqlite::Result<Option<SegmentId>> {
        let tokens = super::sqlite::voice_edition::search::for_record(conn, filter.notes, filter.grouped, record_id)?;
        Ok(tokens.as_deref().and_then(|t| edition_hit_segment(t, terms)))
    };
    if !body_is_broad && speaker_lower.is_none() {
        let best_body =
            find_best_body_segment_fts(conn, match_expr, record_id)?.or(match fallback_expr {
                Some(fallback) => find_best_body_segment_fts(conn, fallback, record_id)?,
                None => None,
            });
        if let Some(found) = best_body {
            return Ok(Some(found));
        }
        if let Some(seg) = edition_segment()? {
            return Ok(Some((seg, 0.0)));
        }
        let first_seg: Option<i64> = conn
            .prepare_cached("SELECT MIN(segment_id) FROM record_segments WHERE record_id = ?1")?
            .query_row([record_id], |row| row.get(0))
            .optional()?
            .flatten();
        return Ok(first_seg
            .and_then(|v| u32::try_from(v).ok())
            .and_then(SegmentId::new)
            .map(|seg| (seg, 0.0)));
    }

    let mut sql =
        String::from("SELECT segment_id, speaker, text FROM record_segments WHERE record_id = ?");
    let mut args = vec![SqlValue::Text(record_id.to_owned())];
    if let Some(spk) = speaker_lower {
        sql.push_str(" AND speaker != '' AND LOWER(RTRIM(TRIM(speaker), ':： ')) = ?");
        args.push(SqlValue::Text(spk.to_owned()));
    }
    sql.push_str(" ORDER BY segment_id ASC LIMIT ?");
    args.push(SqlValue::Integer(TITLE_BODY_SCAN_CAP as i64));

    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt.query(params_from_iter(args))?;
    let mut first_eligible: Option<SegmentId> = None;
    let mut best_body: Option<(SegmentId, f64)> = None;
    while let Some(row) = rows.next()? {
        let raw_seg: i64 = row.get(0)?;
        let Some(seg_id) = u32::try_from(raw_seg).ok().and_then(SegmentId::new) else {
            continue;
        };
        if first_eligible.is_none() {
            first_eligible = Some(seg_id);
        }
        let seg_speaker: String = row.get(1)?;
        let text: String = row.get(2)?;
        if let Some(sc) =
            score_candidate_text_opt(&searchable_speaker_text(&seg_speaker, &text), terms)
        {
            if best_body.is_none_or(|(bs, bsc)| sc > bsc || (sc == bsc && seg_id < bs)) {
                best_body = Some((seg_id, sc));
            }
        }
    }
    if best_body.is_none() && speaker_lower.is_none() {
        first_eligible = edition_segment()?.or(first_eligible);
    }
    Ok(best_body.or_else(|| first_eligible.map(|seg| (seg, 0.0))))
}

fn find_best_body_segment_fts(
    conn: &Connection,
    match_expr: &str,
    record_id: &str,
) -> rusqlite::Result<Option<(SegmentId, f64)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT segment_id, -rank \
         FROM record_search_fts \
         WHERE record_search_fts MATCH ?1 \
           AND rowid IN (SELECT rowid FROM record_segments WHERE record_id = ?2) \
         ORDER BY rank, segment_id ASC \
         LIMIT 1",
    )?;
    let best_body: Option<(i64, f64)> = stmt
        .query_row(params![match_expr, record_id], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    Ok(best_body.and_then(|(raw_seg, body_score)| {
        let seg_id = u32::try_from(raw_seg).ok().and_then(SegmentId::new)?;
        (body_score.is_finite() && body_score > 0.0).then_some((seg_id, body_score))
    }))
}

fn score_tokenized_text(tokens: &str, terms: &[String]) -> Option<f64> {
    let mut doc_len = 0usize;
    let mut tf = 0usize;
    let mut distinct_hits = 0usize;
    let mut seen = vec![false; terms.len()];
    for token in tokens.split_ascii_whitespace() {
        doc_len += 1;
        for (idx, term) in terms.iter().enumerate() {
            if token == term {
                tf += 1;
                if !seen[idx] {
                    seen[idx] = true;
                    distinct_hits += 1;
                }
            }
        }
    }
    if tf == 0 {
        return None;
    }
    let len_norm = 1.0 + (doc_len as f64 / 32.0);
    Some(((distinct_hits as f64 * 2.0) + (tf as f64 / len_norm)).max(0.001))
}

fn score_candidate_text_opt(text: &str, terms: &[String]) -> Option<f64> {
    let tokens = tokenize_for_index(text);
    score_tokenized_text(&tokens, terms)
}

fn score_candidate_text(text: &str, terms: &[String]) -> f64 {
    score_candidate_text_opt(text, terms).unwrap_or(0.001)
}

fn collect_scored_body_rows(
    rows: impl IntoIterator<Item = (String, SegmentId, f64)>,
    scores: &mut BTreeMap<(String, SegmentId), f64>,
    best_per_record: &mut HashMap<String, (SegmentId, f64)>,
) {
    for (record_id, seg_id, score) in rows {
        if !score.is_finite() || score <= 0.0 {
            continue;
        }
        match best_per_record.get_mut(&record_id) {
            Some((best_seg, best_score)) => {
                if score > *best_score || (score == *best_score && seg_id < *best_seg) {
                    *best_seg = seg_id;
                    *best_score = score;
                }
            }
            None => {
                best_per_record.insert(record_id.clone(), (seg_id, score));
            }
        }
        scores.insert((record_id, seg_id), score);
    }
}

fn map_open_error(err: rusqlite::Error) -> StoreError {
    if let rusqlite::Error::SqliteFailure(ffi_err, _) = &err {
        if matches!(
            ffi_err.code,
            ErrorCode::CannotOpen
                | ErrorCode::PermissionDenied
                | ErrorCode::SystemIoFailure
                | ErrorCode::DiskFull
                | ErrorCode::DatabaseBusy
                | ErrorCode::DatabaseLocked
        ) {
            return StoreError::Io(io::Error::other(err));
        }
    }
    StoreError::InvalidData(err.to_string())
}

fn map_write_error(err: rusqlite::Error) -> StoreError {
    StoreError::Io(io::Error::other(err))
}

fn invalid(message: impl Into<String>) -> StoreError {
    StoreError::InvalidData(message.into())
}
