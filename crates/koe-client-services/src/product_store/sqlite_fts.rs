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

const EXACT_BM25_PROBE_CAP: usize = 2_048;
const EXACT_BM25_GROUPED_PROBE_CAP: usize = 2_048;
const EXACT_BM25_TITLE_CAP: usize = 4_096;
const FILTERED_DIRECT_RECORD_CAP: usize = 256;
const FILTERED_DIRECT_SEGMENT_CAP: usize = 4_096;
const BROAD_RERANK_CAP: usize = 320;
const STRATA_BUCKETS: usize = 16;
const STRATA_TITLE_BUCKETS: usize = 16;
const STRATA_PER_BUCKET: usize = 16;
const STRATA_TAIL_CAP: usize = 32;
const TITLE_BODY_SCAN_CAP: usize = 512;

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
    grouped_by_record: bool,
    on_healed: impl FnOnce(),
) -> Result<Vec<WorkspaceSearchHit>, StoreError> {
    if limit == 0 || filter.is_unsatisfiable() {
        return Ok(Vec::new());
    }
    let Some(sql_filter) = SqlFilter::from_search_filter(filter) else {
        return Ok(Vec::new());
    };
    let Some(plan) = build_two_stage_fts_queries(query) else {
        return Ok(Vec::new());
    };
    match execute_two_stage_search(conn, &plan, &sql_filter, limit, grouped_by_record) {
        Ok(hits) => Ok(hits),
        Err(err) if is_fts_corrupt_error(&err) => {
            rebuild_fts_indexes_from_authoritative_db(conn)?;
            on_healed();
            execute_two_stage_search(conn, &plan, &sql_filter, limit, grouped_by_record)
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
    date_from: Option<i64>,
    date_to: Option<i64>,
    speaker: Option<&'a str>,
    speaker_fts: Option<String>,
    mode: Option<&'a str>,
}

impl<'a> SqlFilter<'a> {
    fn from_search_filter(filter: &'a SearchFilter) -> Option<Self> {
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
        let speaker = filter.normalized_speaker();
        let speaker_fts = speaker
            .and_then(build_two_stage_fts_queries)
            .map(|plan| plan.stage1_and);
        let mode = filter.normalized_mode();
        Some(Self {
            date_from,
            date_to,
            speaker,
            speaker_fts,
            mode,
        })
    }

    fn has_record_filter(&self) -> bool {
        self.date_from.is_some() || self.date_to.is_some() || self.mode.is_some()
    }

    fn speaker(&self) -> Option<&str> {
        self.speaker
    }

    fn has_speaker(&self) -> bool {
        self.speaker.is_some()
    }

    fn has_speaker_fts(&self) -> bool {
        self.speaker_fts.is_some()
    }

    fn push_record_predicates(&self, alias: &str, sql: &mut String, args: &mut Vec<SqlValue>) {
        if let Some(mode) = self.mode {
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
        if let Some(speaker) = self.speaker {
            sql.push_str(&format!(" AND LOWER({alias}.speaker) = LOWER(?)"));
            args.push(SqlValue::Text(speaker.to_owned()));
        }
    }

    fn conjoin_speaker_fts<'b>(&self, expr: &'b str) -> Cow<'b, str> {
        match self.speaker_fts.as_deref() {
            Some(spk) => Cow::Owned(format!("({expr}) AND ({spk})")),
            None => Cow::Borrowed(expr),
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

struct FilteredRecordRow {
    id: String,
    title: String,
    segment_count: usize,
}

fn probe_filtered_records(
    conn: &Connection,
    filter: &SqlFilter<'_>,
) -> rusqlite::Result<Option<Vec<FilteredRecordRow>>> {
    let mut sql = String::from("SELECT r.id, r.title, r.segment_count FROM records r WHERE 1=1");
    let mut args = Vec::new();
    filter.push_record_predicates("r", &mut sql, &mut args);
    sql.push_str(" AND r.segment_count > 0 LIMIT ?");
    args.push(SqlValue::Integer(
        i64::try_from(FILTERED_DIRECT_RECORD_CAP + 1).unwrap_or(i64::MAX),
    ));
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |row| {
        Ok(FilteredRecordRow {
            id: row.get(0)?,
            title: row.get(1)?,
            segment_count: usize::try_from(row.get::<_, i64>(2)?.max(0)).unwrap_or(0),
        })
    })?;
    let mut out = Vec::new();
    let mut total_segments = 0usize;
    for row in rows {
        let rec = row?;
        total_segments = total_segments.saturating_add(rec.segment_count);
        out.push(rec);
        if out.len() > FILTERED_DIRECT_RECORD_CAP || total_segments > FILTERED_DIRECT_SEGMENT_CAP {
            return Ok(None);
        }
    }
    Ok(Some(out))
}

fn matches_all_clause_groups(tokens: &HashSet<&str>, groups: &[Vec<String>]) -> bool {
    groups
        .iter()
        .all(|group| group.iter().any(|tok| tokens.contains(tok.as_str())))
}

fn execute_direct_filtered_search(
    conn: &Connection,
    plan: &TwoStageQuery,
    filter: &SqlFilter<'_>,
    records: &[FilteredRecordRow],
    limit: usize,
    grouped_by_record: bool,
) -> rusqlite::Result<Vec<WorkspaceSearchHit>> {
    let mut seg_sql = String::from(
        "SELECT segment_id, speaker, text FROM record_segments WHERE record_id = ?",
    );
    if filter.has_speaker() {
        seg_sql.push_str(" AND LOWER(speaker) = LOWER(?)");
    }
    seg_sql.push_str(" ORDER BY segment_id ASC");
    let mut seg_stmt = conn.prepare_cached(&seg_sql)?;

    let mut stage1_scores = BTreeMap::<(String, SegmentId), f64>::new();
    let mut stage2_scores = BTreeMap::<(String, SegmentId), f64>::new();
    let allow_stage2 = plan.stage2_or.is_some();

    for rec in records {
        let mut args = vec![SqlValue::Text(rec.id.clone())];
        if let Some(speaker) = filter.speaker() {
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
        if segments.is_empty() {
            continue;
        }
        let first_seg = segments[0].0;

        let mut best_s1: Option<(SegmentId, f64)> = None;
        let mut best_s2: Option<(SegmentId, f64)> = None;
        let mut rec_s1_hits: Vec<(SegmentId, f64)> = Vec::new();
        let mut rec_s2_hits: Vec<(SegmentId, f64)> = Vec::new();

        for (seg_id, speaker, text) in &segments {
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

        let title_end = rec
            .title
            .char_indices()
            .nth(MAX_INDEXED_TITLE_CHARS)
            .map_or(rec.title.len(), |(offset, _)| offset);
        let title_indexed = tokenize_for_index(&rec.title[..title_end]);
        let title_tokens: HashSet<&str> = title_indexed.split_ascii_whitespace().collect();
        let title_score = score_tokenized_text(&title_indexed, &plan.terms);
        let title_is_s1 = title_score.is_some()
            && matches_all_clause_groups(&title_tokens, &plan.clause_groups);

        if grouped_by_record {
            if let Some((seg, sc)) = best_s1 {
                let boost = if title_is_s1 {
                    title_score.unwrap_or(0.0)
                } else {
                    0.0
                };
                stage1_scores.insert((rec.id.clone(), seg), sc + boost);
            } else if title_is_s1 {
                let (seg, body_sc) = best_s2.unwrap_or((first_seg, 0.0));
                stage1_scores.insert(
                    (rec.id.clone(), seg),
                    body_sc + title_score.unwrap_or(0.0),
                );
            } else if allow_stage2 {
                if let Some((seg, sc)) = best_s2 {
                    stage2_scores.insert(
                        (rec.id.clone(), seg),
                        sc + title_score.unwrap_or(0.0),
                    );
                } else if let Some(tsc) = title_score {
                    stage2_scores.insert((rec.id.clone(), first_seg), tsc);
                }
            }
        } else {
            for (seg, sc) in rec_s1_hits {
                stage1_scores.insert((rec.id.clone(), seg), sc);
            }
            if title_is_s1 {
                let tsc = title_score.unwrap_or(0.0);
                if let Some((seg, _)) = best_s1 {
                    *stage1_scores.entry((rec.id.clone(), seg)).or_default() += tsc;
                } else {
                    let (seg, body_sc) = best_s2.unwrap_or((first_seg, 0.0));
                    *stage1_scores.entry((rec.id.clone(), seg)).or_default() += body_sc + tsc;
                }
            }
            if allow_stage2 {
                for (seg, sc) in rec_s2_hits {
                    stage2_scores.insert((rec.id.clone(), seg), sc);
                }
                if !title_is_s1 {
                    if let Some(tsc) = title_score {
                        let target = best_s2.map_or(first_seg, |(s, _)| s);
                        *stage2_scores.entry((rec.id.clone(), target)).or_default() += tsc;
                    }
                }
            }
        }
    }

    Ok(finalize_ranked_hits(
        stage1_scores,
        stage2_scores,
        limit,
        grouped_by_record,
    ))
}

fn execute_two_stage_search(
    conn: &Connection,
    plan: &TwoStageQuery,
    filter: &SqlFilter<'_>,
    limit: usize,
    grouped_by_record: bool,
) -> rusqlite::Result<Vec<WorkspaceSearchHit>> {
    if filter.has_record_filter() {
        if let Some(direct_records) = probe_filtered_records(conn, filter)? {
            if direct_records.is_empty() {
                return Ok(Vec::new());
            }
            return execute_direct_filtered_search(
                conn,
                plan,
                filter,
                &direct_records,
                limit,
                grouped_by_record,
            );
        }
    }

    let fetch_limit = limit.saturating_mul(4).max(256);
    let mut stage1_scores = BTreeMap::<(String, SegmentId), f64>::new();
    run_search_stage(
        conn,
        &plan.stage1_and,
        plan.stage2_or.as_deref(),
        &plan.terms,
        filter,
        limit,
        fetch_limit,
        grouped_by_record,
        &mut stage1_scores,
    )?;

    let stage1_count = if grouped_by_record {
        stage1_scores
            .keys()
            .map(|(record_id, _)| record_id.as_str())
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
                &plan.terms,
                filter,
                limit,
                fetch_limit,
                grouped_by_record,
                &mut stage2_scores,
            )?;
        }
    }

    Ok(finalize_ranked_hits(
        stage1_scores,
        stage2_scores,
        limit,
        grouped_by_record,
    ))
}

fn finalize_ranked_hits(
    stage1_scores: BTreeMap<(String, SegmentId), f64>,
    stage2_scores: BTreeMap<(String, SegmentId), f64>,
    limit: usize,
    grouped_by_record: bool,
) -> Vec<WorkspaceSearchHit> {
    let stage1_records: HashSet<&str> = if grouped_by_record {
        stage1_scores
            .keys()
            .map(|(record_id, _)| record_id.as_str())
            .collect()
    } else {
        HashSet::new()
    };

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
        if grouped_by_record {
            if stage1_records.contains(record_id.as_str()) {
                continue;
            }
        } else if stage1_scores.contains_key(&(record_id.clone(), segment_id)) {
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

    ranked.into_iter().take(limit).map(|(_, hit)| hit).collect()
}

#[allow(clippy::too_many_arguments)]
fn run_search_stage(
    conn: &Connection,
    match_expr: &str,
    title_body_fallback_expr: Option<&str>,
    terms: &[String],
    filter: &SqlFilter<'_>,
    limit: usize,
    fetch_limit: usize,
    grouped_by_record: bool,
    scores: &mut BTreeMap<(String, SegmentId), f64>,
) -> rusqlite::Result<()> {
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

    let title_hits = query_title_stage(conn, match_expr, terms, filter, fetch_limit)?;
    for (record_id, title_score) in title_hits {
        if !title_score.is_finite() || title_score <= 0.0 {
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
                filter.speaker(),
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
    filter: &SqlFilter<'_>,
    limit: usize,
    fetch_limit: usize,
    grouped_by_record: bool,
) -> rusqlite::Result<BodyStageOutput> {
    let probe_cap = if grouped_by_record {
        fetch_limit.max(EXACT_BM25_GROUPED_PROBE_CAP)
    } else {
        fetch_limit.max(EXACT_BM25_PROBE_CAP)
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
            query_exact_body_bm25(conn, match_expr, filter, fetch_limit, grouped_by_record)?,
            false,
        ));
    }

    if filter.has_speaker_fts() {
        let combined = filter.conjoin_speaker_fts(match_expr);
        let spk_count = probe_fts_count(conn, "record_search_fts", &combined, probe_cap + 1)?;
        if spk_count == 0 {
            return Ok((Vec::new(), false));
        }
        if spk_count <= probe_cap {
            let rows = query_prefiltered_speaker_candidates(
                conn,
                &combined,
                terms,
                filter,
                grouped_by_record,
            )?;
            return Ok((rows, false));
        }
    }

    let rows =
        query_broad_body_stratified(conn, match_expr, terms, filter, limit, grouped_by_record)?;
    Ok((rows, true))
}

fn query_single_body_hit(
    conn: &Connection,
    match_expr: &str,
    terms: &[String],
    filter: &SqlFilter<'_>,
) -> rusqlite::Result<Vec<(String, SegmentId, f64)>> {
    let mut sql = String::from(
        "SELECT f.record_id, f.segment_id, s.speaker, s.text \
         FROM record_search_fts f \
         JOIN record_segments s ON s.rowid = f.rowid",
    );
    let mut args = vec![SqlValue::Text(match_expr.to_owned())];
    if filter.has_record_filter() {
        sql.push_str(" JOIN records r ON r.id = f.record_id");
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

fn query_exact_body_bm25(
    conn: &Connection,
    match_expr: &str,
    filter: &SqlFilter<'_>,
    fetch_limit: usize,
    grouped_by_record: bool,
) -> rusqlite::Result<Vec<(String, SegmentId, f64)>> {
    let sql_limit = i64::try_from(fetch_limit).unwrap_or(i64::MAX);
    let mut sql = if grouped_by_record {
        String::from("SELECT f.record_id, f.segment_id, -MIN(f.rank) FROM record_search_fts f")
    } else {
        String::from("SELECT f.record_id, f.segment_id, -f.rank FROM record_search_fts f")
    };
    let mut args = Vec::new();
    if filter.has_speaker() {
        sql.push_str(" JOIN record_segments s ON s.rowid = f.rowid");
    }
    if filter.has_record_filter() {
        sql.push_str(" JOIN records r ON r.id = f.record_id");
    }
    sql.push_str(" WHERE f.record_search_fts MATCH ?");
    args.push(SqlValue::Text(match_expr.to_owned()));
    if filter.has_record_filter() {
        filter.push_record_predicates("r", &mut sql, &mut args);
    }
    filter.push_speaker_predicate("s", &mut sql, &mut args);
    if grouped_by_record {
        sql.push_str(" GROUP BY f.record_id ORDER BY MIN(f.rank), f.record_id ASC, f.segment_id ASC LIMIT ?");
    } else {
        sql.push_str(" ORDER BY f.rank, f.record_id ASC, f.segment_id ASC LIMIT ?");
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

fn query_prefiltered_speaker_candidates(
    conn: &Connection,
    combined_expr: &str,
    terms: &[String],
    filter: &SqlFilter<'_>,
    grouped_by_record: bool,
) -> rusqlite::Result<Vec<(String, SegmentId, f64)>> {
    let mut sql = String::from(
        "SELECT f.record_id, f.segment_id, s.speaker, s.text \
         FROM record_search_fts f \
         JOIN record_segments s ON s.rowid = f.rowid",
    );
    let mut args = vec![SqlValue::Text(combined_expr.to_owned())];
    if filter.has_record_filter() {
        sql.push_str(" JOIN records r ON r.id = f.record_id");
    }
    sql.push_str(" WHERE f.record_search_fts MATCH ?");
    if filter.has_record_filter() {
        filter.push_record_predicates("r", &mut sql, &mut args);
    }
    filter.push_speaker_predicate("s", &mut sql, &mut args);

    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    score_candidate_rows(rows, terms, grouped_by_record)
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

    fn len(&self) -> usize {
        self.rows.len()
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

fn collect_bounded_fts_slice(
    conn: &Connection,
    match_expr: &str,
    range: Option<(i64, i64)>,
    ascending: bool,
    slice_limit: usize,
    filter: &SqlFilter<'_>,
    buf: &mut BodyCandidateBuffer,
) -> rusqlite::Result<()> {
    let order = if ascending { "ASC" } else { "DESC" };
    let mut sql = String::from(
        "SELECT cand.rowid, cand.record_id, cand.segment_id, s.speaker, s.text \
         FROM ( \
             SELECT rowid, record_id, segment_id \
             FROM record_search_fts \
             WHERE record_search_fts MATCH ?",
    );
    let mut args = vec![SqlValue::Text(match_expr.to_owned())];
    if let Some((lo, hi)) = range {
        sql.push_str(" AND rowid BETWEEN ? AND ?");
        args.push(SqlValue::Integer(lo));
        args.push(SqlValue::Integer(hi));
    }
    sql.push_str(&format!(
        " ORDER BY rowid {order} LIMIT ? \
         ) cand \
         JOIN record_segments s ON s.rowid = cand.rowid"
    ));
    args.push(SqlValue::Integer(
        i64::try_from(slice_limit).unwrap_or(i64::MAX),
    ));
    if filter.has_record_filter() {
        sql.push_str(" JOIN records r ON r.id = cand.record_id");
    }
    sql.push_str(" WHERE 1=1");
    if filter.has_record_filter() {
        filter.push_record_predicates("r", &mut sql, &mut args);
    }
    filter.push_speaker_predicate("s", &mut sql, &mut args);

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
    for row in rows {
        let (rowid, record_id, raw_seg, speaker, text) = row?;
        if buf.contains(rowid) {
            continue;
        }
        if let Some(seg_id) = u32::try_from(raw_seg).ok().and_then(SegmentId::new) {
            buf.push_unique(rowid, record_id, seg_id, speaker, text);
        }
    }
    Ok(())
}

fn query_broad_body_stratified(
    conn: &Connection,
    match_expr: &str,
    terms: &[String],
    filter: &SqlFilter<'_>,
    limit: usize,
    grouped_by_record: bool,
) -> rusqlite::Result<Vec<ScoredBodyRow>> {
    let active_expr = filter.conjoin_speaker_fts(match_expr);
    let Some((min_rowid, max_rowid)) = fts_rowid_bounds(conn, "record_search_fts", &active_expr)?
    else {
        return Ok(Vec::new());
    };

    let mut candidates = BodyCandidateBuffer::with_capacity(BROAD_RERANK_CAP);

    let buckets = if grouped_by_record {
        limit.clamp(STRATA_BUCKETS, 24)
    } else {
        STRATA_BUCKETS
    };
    let per_bucket = if filter.has_record_filter() {
        (BROAD_RERANK_CAP / buckets).clamp(12, 24)
    } else {
        (BROAD_RERANK_CAP / buckets).clamp(8, STRATA_PER_BUCKET)
    };
    let span = u128::try_from(max_rowid.saturating_sub(min_rowid)).unwrap_or(0) + 1;
    let bucket_count = buckets as u128;

    for b in 0..buckets {
        let b_u = b as u128;
        let lo_offset = i64::try_from((span * b_u) / bucket_count).unwrap_or(0);
        let hi_offset = if b + 1 == buckets {
            max_rowid.saturating_sub(min_rowid)
        } else {
            i64::try_from(((span * (b_u + 1)) / bucket_count).saturating_sub(1)).unwrap_or(0)
        };
        let lo = min_rowid.saturating_add(lo_offset);
        let hi = min_rowid.saturating_add(hi_offset).min(max_rowid);
        if lo > hi {
            continue;
        }
        collect_bounded_fts_slice(
            conn,
            &active_expr,
            Some((lo, hi)),
            true,
            per_bucket,
            filter,
            &mut candidates,
        )?;
    }

    collect_bounded_fts_slice(
        conn,
        &active_expr,
        None,
        false,
        STRATA_TAIL_CAP,
        filter,
        &mut candidates,
    )?;

    if filter.has_record_filter() && candidates.len() < limit {
        supplement_filtered_records(conn, terms, filter, limit, &mut candidates)?;
    }

    let scored_iter = candidates
        .into_rows()
        .into_iter()
        .map(|(_, record_id, seg_id, speaker, text)| {
            Ok((record_id, i64::from(seg_id.ordinal()), speaker, text))
        });
    score_candidate_rows(scored_iter, terms, grouped_by_record)
}

fn supplement_filtered_records(
    conn: &Connection,
    terms: &[String],
    filter: &SqlFilter<'_>,
    limit: usize,
    buf: &mut BodyCandidateBuffer,
) -> rusqlite::Result<()> {
    let mut rec_sql = String::from("SELECT r.id FROM records r WHERE 1=1");
    let mut rec_args = Vec::new();
    filter.push_record_predicates("r", &mut rec_sql, &mut rec_args);
    rec_sql.push_str(" AND r.segment_count > 0 ORDER BY r.created_at DESC LIMIT 64");
    let mut rec_stmt = conn.prepare_cached(&rec_sql)?;
    let rec_ids: Vec<String> = rec_stmt
        .query_map(params_from_iter(rec_args), |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut seg_sql = String::from(
        "SELECT rowid, segment_id, speaker, text FROM record_segments WHERE record_id = ?",
    );
    if filter.has_speaker() {
        seg_sql.push_str(" AND LOWER(speaker) = LOWER(?)");
    }
    seg_sql.push_str(" ORDER BY segment_id ASC LIMIT 64");
    let mut seg_stmt = conn.prepare_cached(&seg_sql)?;

    for rec_id in rec_ids {
        let mut args = vec![SqlValue::Text(rec_id.clone())];
        if let Some(speaker) = filter.speaker() {
            args.push(SqlValue::Text(speaker.to_owned()));
        }
        let rows = seg_stmt.query_map(params_from_iter(args), |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (rowid, raw_seg, speaker, text) = row?;
            if buf.contains(rowid) {
                continue;
            }
            let combined = searchable_speaker_text(&speaker, &text);
            if score_candidate_text_opt(&combined, terms).is_none() {
                continue;
            }
            if let Some(seg_id) = u32::try_from(raw_seg).ok().and_then(SegmentId::new) {
                buf.push_unique(rowid, rec_id.clone(), seg_id, speaker, text);
                if buf.len() >= limit.saturating_mul(4).max(64) {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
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
    terms: &[String],
    filter: &SqlFilter<'_>,
    fetch_limit: usize,
) -> rusqlite::Result<Vec<(String, f64)>> {
    let probe_cap = fetch_limit.max(EXACT_BM25_TITLE_CAP);
    let count = probe_fts_count(conn, "record_title_fts", match_expr, probe_cap + 1)?;
    if count == 0 {
        return Ok(Vec::new());
    }

    if count == 1 {
        let mut sql = String::from(
            "SELECT t.record_id, r.title \
             FROM record_title_fts t \
             JOIN records r ON r.rowid = t.rowid \
             WHERE t.record_title_fts MATCH ?",
        );
        let mut args = vec![SqlValue::Text(match_expr.to_owned())];
        if filter.has_record_filter() {
            filter.push_record_predicates("r", &mut sql, &mut args);
        }
        sql.push_str(" LIMIT 1");
        let hit: Option<(String, String)> = conn
            .prepare_cached(&sql)?
            .query_row(params_from_iter(args), |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        return Ok(hit
            .map(|(record_id, title)| vec![(record_id, score_candidate_text(&title, terms))])
            .unwrap_or_default());
    }

    if count <= probe_cap {
        let sql_limit = i64::try_from(fetch_limit).unwrap_or(i64::MAX);
        let mut sql = String::from("SELECT t.record_id, -t.rank FROM record_title_fts t");
        let mut args = vec![SqlValue::Text(match_expr.to_owned())];
        if filter.has_record_filter() {
            sql.push_str(" JOIN records r ON r.rowid = t.rowid");
        }
        sql.push_str(" WHERE t.record_title_fts MATCH ?");
        if filter.has_record_filter() {
            filter.push_record_predicates("r", &mut sql, &mut args);
        }
        sql.push_str(" ORDER BY t.rank, t.record_id ASC LIMIT ?");
        args.push(SqlValue::Integer(sql_limit));
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
        })?;
        return rows.collect();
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

    let mut collect_titles = |range: Option<(i64, i64)>, asc: bool, cap: usize| -> rusqlite::Result<()> {
        let order = if asc { "ASC" } else { "DESC" };
        let mut sql = String::from(
            "SELECT cand.rowid, cand.record_id, r.title \
             FROM ( \
                 SELECT rowid, record_id FROM record_title_fts \
                 WHERE record_title_fts MATCH ?",
        );
        let mut args = vec![SqlValue::Text(match_expr.to_owned())];
        if let Some((lo, hi)) = range {
            sql.push_str(" AND rowid BETWEEN ? AND ?");
            args.push(SqlValue::Integer(lo));
            args.push(SqlValue::Integer(hi));
        }
        sql.push_str(&format!(
            " ORDER BY rowid {order} LIMIT ? \
             ) cand \
             JOIN records r ON r.rowid = cand.rowid WHERE 1=1"
        ));
        args.push(SqlValue::Integer(i64::try_from(cap).unwrap_or(i64::MAX)));
        if filter.has_record_filter() {
            filter.push_record_predicates("r", &mut sql, &mut args);
        }
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
        })?;
        for row in rows {
            let (rowid, record_id, title) = row?;
            if seen.insert(rowid) {
                out.push((record_id, score_candidate_text(&title, terms)));
            }
        }
        Ok(())
    };

    for b in 0..buckets {
        let b_u = b as u128;
        let lo = min_rowid
            .saturating_add(i64::try_from((span * b_u) / buckets as u128).unwrap_or(0));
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

fn resolve_title_hit_segment(
    conn: &Connection,
    record_id: &str,
    match_expr: &str,
    fallback_expr: Option<&str>,
    terms: &[String],
    speaker: Option<&str>,
    body_is_broad: bool,
) -> rusqlite::Result<Option<(SegmentId, f64)>> {
    if !body_is_broad && speaker.is_none() {
        let best_body = find_best_body_segment_fts(conn, match_expr, record_id)?.or(
            match fallback_expr {
                Some(fallback) => find_best_body_segment_fts(conn, fallback, record_id)?,
                None => None,
            },
        );
        if let Some(found) = best_body {
            return Ok(Some(found));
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

    let mut sql = String::from(
        "SELECT segment_id, speaker, text FROM record_segments WHERE record_id = ?",
    );
    let mut args = vec![SqlValue::Text(record_id.to_owned())];
    if let Some(spk) = speaker {
        sql.push_str(" AND LOWER(speaker) = LOWER(?)");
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
        if let Some(sc) = score_candidate_text_opt(&searchable_speaker_text(&seg_speaker, &text), terms) {
            if best_body.is_none_or(|(bs, bsc)| sc > bsc || (sc == bsc && seg_id < bs)) {
                best_body = Some((seg_id, sc));
            }
        }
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
