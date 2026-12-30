use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};

use koe_client_base::atomic_fs::reject_symlink_path;
use koe_client_base::fault_injection::{check, FsFaultPoint};
use koe_engine::context::{tokenize_for_index, SearchFilter, WorkspaceSearchHit};
use koe_engine::domain::{
    MeetingMinutes, RecordingAggregate, SegmentId, UtteranceSegment, UtteranceSpine,
};
use koe_engine::minutes::encode_meeting_minutes_json;
use koe_engine::product::{
    AllDaySegment, AnalysisState, ItemKind, PersistedProductRecord, ProductRecord,
    ProductWorkspace, RecordMode, RecordOrigin, RecordRetention, ReviewState, SourceRef,
    SourcedItem, sanitize_speaker_lossy,
};
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior,
};
use serde::{Deserialize, Serialize};

use super::codec;
use super::error::{invalid, map_open_error, map_write_error, StoreError};
use super::header::{
    preview_text, PersistedRecordHeader, RecordHeader, RecordMinutesSummary, SummaryField,
};
use super::sqlite_fts;
use super::voice_notes::RecordChange;
use super::{VoiceNoteMembers, VoiceNotes};

mod backup;
pub(super) mod voice_edition;
pub(super) mod voice_history;

pub(super) const SCHEMA_VERSION: i64 = 2;
pub(super) const MIGRATION_COMPLETE: &str = "complete";

// Each non-NULL note payload carries its own JSON format version. Neither
// that version nor input_version is the SQLite workspace schema version.
const CREATE_VOICE_NOTES: &str = "
CREATE TABLE voice_notes (
    note_id TEXT PRIMARY KEY NOT NULL,
    input_version INTEGER NOT NULL,
    members_json TEXT NOT NULL,
    manual_json TEXT,
    edition_json TEXT,
    progress_json TEXT
);";

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS workspace_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    schema_version INTEGER NOT NULL,
    migration_state TEXT NOT NULL,
    revision INTEGER NOT NULL,
    next_operation INTEGER NOT NULL,
    ble_auto_connect INTEGER NOT NULL,
    provider_json TEXT NOT NULL,
    ask_scope_json TEXT NOT NULL,
    ask_session_json TEXT NOT NULL,
    pending_ask_json TEXT,
    last_ask_operation INTEGER,
    purged_bean_file_ids_json TEXT NOT NULL,
    migrations_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS records (
    id TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    origin TEXT NOT NULL,
    mode TEXT NOT NULL,
    project TEXT,
    all_day_run_id TEXT,
    all_day_ordinal INTEGER,
    retention_kind TEXT NOT NULL,
    trashed_at_ms INTEGER,
    file_id INTEGER NOT NULL,
    title TEXT NOT NULL,
    segment_count INTEGER NOT NULL,
    first_segment_preview TEXT NOT NULL,
    last_segment_preview TEXT NOT NULL,
    analysis_kind TEXT NOT NULL,
    content_revision INTEGER NOT NULL,
    minutes_revision INTEGER,
    record_version INTEGER NOT NULL,
    metadata_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_records_live_created
    ON records(retention_kind, created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_records_mode_created
    ON records(mode, retention_kind, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_records_trashed
    ON records(trashed_at_ms) WHERE retention_kind = 'trashed';
CREATE INDEX IF NOT EXISTS idx_records_file_id
    ON records(file_id) WHERE file_id != 0;
CREATE INDEX IF NOT EXISTS idx_records_all_day_run
    ON records(all_day_run_id, all_day_ordinal) WHERE all_day_run_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS record_segments (
    record_id TEXT NOT NULL REFERENCES records(id) ON DELETE CASCADE,
    segment_id INTEGER NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    speaker TEXT NOT NULL,
    text TEXT NOT NULL,
    original_text TEXT,
    language TEXT,
    provider TEXT,
    translation TEXT,
    target_language TEXT,
    segment_revision INTEGER,
    PRIMARY KEY (record_id, segment_id)
);

CREATE INDEX IF NOT EXISTS idx_record_segments_speaker
    ON record_segments(LOWER(RTRIM(TRIM(speaker), ':： ')), record_id, segment_id)
    WHERE speaker != '';

CREATE TABLE IF NOT EXISTS record_minutes (
    record_id TEXT PRIMARY KEY REFERENCES records(id) ON DELETE CASCADE,
    minutes_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sourced_items (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    text TEXT NOT NULL,
    review TEXT NOT NULL,
    completed INTEGER NOT NULL,
    due TEXT,
    sources_json TEXT NOT NULL,
    user_edited INTEGER NOT NULL DEFAULT 0
);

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

CREATE TABLE IF NOT EXISTS fts_maintenance_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    pending_fts_writes INTEGER NOT NULL,
    last_optimized_at_sec INTEGER NOT NULL,
    optimize_count INTEGER NOT NULL
);
";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceRefJson {
    record_id: String,
    segment_id: u32,
}

#[derive(Deserialize)]
struct MinutesSummaryJson {
    #[serde(default)]
    title: String,
    overview: String,
    #[serde(default)]
    decisions: Option<Vec<serde::de::IgnoredAny>>,
    #[serde(default)]
    chapters: Vec<ChapterJson>,
    #[serde(default)]
    organized: Vec<ParagraphJson>,
    #[serde(default)]
    topics: Vec<TopicJson>,
}

#[derive(Deserialize)]
struct ChapterJson {
    title: String,
    start: String,
}

#[derive(Deserialize)]
struct ParagraphJson {
    text: String,
    sources: Vec<String>,
}

#[derive(Deserialize)]
struct TopicJson {
    #[serde(flatten)]
    heading: ParagraphJson,
    summary: Option<String>,
    points: Option<Vec<ParagraphJson>>,
}

impl From<MinutesSummaryJson> for RecordMinutesSummary {
    fn from(value: MinutesSummaryJson) -> Self {
        let chapters = value.chapters.into_iter().map(|c| SummaryField {
            text: c.title,
            source: SegmentId::parse_citation(&c.start),
            prose: false,
        });
        let paragraph = |p: ParagraphJson| SummaryField {
            text: p.text,
            source: match p.sources.as_slice() {
                [id] => SegmentId::parse_citation(id),
                _ => None,
            },
            prose: true,
        };
        let mut prose: Vec<_> = value.organized.into_iter().map(paragraph).collect();
        if prose.is_empty() {
            for topic in value.topics {
                SummaryField::append_topic(
                    &mut prose,
                    paragraph(topic.heading),
                    topic.summary.as_deref().unwrap_or_default(),
                    topic.points.unwrap_or_default().into_iter().map(paragraph),
                );
            }
        }
        Self::new(
            value.title.trim().to_owned(),
            value.overview.trim().to_owned(),
            value.decisions.map_or(0, |d| d.len()),
            chapters.chain(prose),
        )
    }
}

#[derive(Debug)]
pub(super) struct SqliteBackend {
    conn: Connection,
    segment_revisions: bool,
    fts_self_heal_count: AtomicU64,
    fts_maintenance_ready: AtomicBool,
}

impl SqliteBackend {
    pub(super) fn create_fresh(
        path: &Path,
        workspace: &ProductWorkspace,
    ) -> Result<Self, StoreError> {
        let open_path = canonical_parent_path(path)?;
        precreate_private_file(&open_path)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let mut conn = Connection::open_with_flags(&open_path, flags).map_err(map_write_error)?;
        apply_rw_pragmas(&conn).map_err(map_write_error)?;
        repair_db_family_permissions(&open_path)?;
        {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_write_error)?;
            tx.execute_batch(SCHEMA_SQL).map_err(map_write_error)?;
            tx.execute_batch(CREATE_VOICE_NOTES)
                .map_err(map_write_error)?;
            write_workspace_meta(&tx, workspace, true)?;
            for (id, record) in workspace.records() {
                let version = workspace.record_version(id).unwrap_or(0);
                upsert_record_row(&tx, id, record, version)?;
                insert_all_segments_and_fts(&tx, id, record)?;
                if let Some(minutes) = record.aggregate.minutes.as_ref() {
                    upsert_record_minutes(&tx, id, minutes)?;
                }
            }
            for item in workspace.items().values() {
                upsert_item(&tx, item)?;
            }
            check(FsFaultPoint::AtomicWrite)?;
            tx.commit().map_err(map_write_error)?;
        }
        Ok(Self {
            segment_revisions: Self::has_segment_revisions(&conn)?,
            conn,
            fts_self_heal_count: AtomicU64::new(0),
            fts_maintenance_ready: AtomicBool::new(true),
        })
    }

    pub(super) fn open_existing(path: &Path) -> Result<Self, StoreError> {
        let open_path = canonical_parent_path(path)?;
        let meta = fs::metadata(&open_path)?;
        if !meta.is_file() || meta.len() < 100 {
            return Err(invalid("SQLite workspace database is empty or truncated"));
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let conn = Connection::open_with_flags(&open_path, flags).map_err(map_open_error)?;
        repair_db_family_permissions(&open_path)?;
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON; PRAGMA temp_store = MEMORY; PRAGMA cache_size = -4096;",
        )
        .map_err(map_open_error)?;
        Ok(Self {
            segment_revisions: Self::has_segment_revisions(&conn)?,
            conn,
            fts_self_heal_count: AtomicU64::new(0),
            fts_maintenance_ready: AtomicBool::new(false),
        })
    }

    pub(super) fn enable_wal(&self, path: &Path) -> Result<(), StoreError> {
        self.conn
            .execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
            .map_err(map_write_error)?;
        repair_db_family_permissions(path)?;
        Ok(())
    }

    pub(super) fn open_readonly(path: &Path) -> Result<Self, StoreError> {
        let open_path = canonical_parent_path(path)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let conn = Connection::open_with_flags(&open_path, flags).map_err(map_open_error)?;
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON; PRAGMA temp_store = MEMORY; PRAGMA cache_size = -4096;",
        )
        .map_err(map_open_error)?;
        Ok(Self {
            segment_revisions: Self::has_segment_revisions(&conn)?,
            conn,
            fts_self_heal_count: AtomicU64::new(0),
            fts_maintenance_ready: AtomicBool::new(false),
        })
    }

    pub(super) fn create_in_memory_readonly(
        workspace: &ProductWorkspace,
    ) -> Result<Self, StoreError> {
        let mut conn = Connection::open_in_memory().map_err(map_open_error)?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON; PRAGMA temp_store = MEMORY; PRAGMA cache_size = -4096;",
        )
        .map_err(map_open_error)?;
        {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_open_error)?;
            tx.execute_batch(SCHEMA_SQL).map_err(map_open_error)?;
            tx.execute_batch(CREATE_VOICE_NOTES).map_err(map_open_error)?;
            write_workspace_meta(&tx, workspace, true)?;
            for (id, record) in workspace.records() {
                let version = workspace.record_version(id).unwrap_or(0);
                upsert_record_row(&tx, id, record, version)?;
                insert_all_segments_and_fts(&tx, id, record)?;
                if let Some(minutes) = record.aggregate.minutes.as_ref() {
                    upsert_record_minutes(&tx, id, minutes)?;
                }
            }
            for item in workspace.items().values() {
                upsert_item(&tx, item)?;
            }
            tx.commit().map_err(map_open_error)?;
        }
        conn.execute_batch("PRAGMA query_only = ON;")
            .map_err(map_open_error)?;
        Ok(Self {
            segment_revisions: Self::has_segment_revisions(&conn)?,
            conn,
            fts_self_heal_count: AtomicU64::new(0),
            fts_maintenance_ready: AtomicBool::new(true),
        })
    }

    pub(super) fn fts_self_heal_count(&self) -> u64 {
        self.fts_self_heal_count.load(AtomicOrdering::Relaxed)
    }

    pub(super) fn fts_optimize_count(&self) -> u64 {
        sqlite_fts::read_fts_optimize_count(&self.conn).unwrap_or(0)
    }

    pub(super) fn maybe_optimize_fts_idle(
        &self,
        now_epoch_sec: u64,
    ) -> Result<sqlite_fts::FtsOptimizeReceipt, StoreError> {
        sqlite_fts::maybe_optimize_fts_idle(
            &self.conn,
            now_epoch_sec,
            sqlite_fts::FTS_OPTIMIZE_WRITE_THRESHOLD,
            sqlite_fts::FTS_OPTIMIZE_COOLDOWN_SEC,
            || {
                self.fts_self_heal_count
                    .fetch_add(1, AtomicOrdering::Relaxed);
            },
        )
    }

    fn has_segment_revisions(conn: &Connection) -> Result<bool, StoreError> {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('record_segments') WHERE name='segment_revision')",
            [],
            |row| row.get(0),
        )
        .map_err(map_open_error)
    }

    // Additive v2 extensions. Old rows retain the original reconstruction
    // rules. Read-only callers never need to alter the file.
    pub(super) fn ensure_additive_columns(&mut self) -> Result<(), StoreError> {
        if !self.segment_revisions {
            self.conn
                .execute_batch("ALTER TABLE record_segments ADD COLUMN segment_revision INTEGER")
                .map_err(map_write_error)?;
            self.segment_revisions = true;
        }
        if !has_item_edit_marker(&self.conn)? {
            self.conn
                .execute_batch(
                    "ALTER TABLE sourced_items ADD COLUMN user_edited INTEGER NOT NULL DEFAULT 0",
                )
                .map_err(map_write_error)?;
        }
        Ok(())
    }

    fn segment_rows(
        &self,
        clause: &'static str,
    ) -> Result<rusqlite::CachedStatement<'_>, StoreError> {
        let revision = if self.segment_revisions {
            "segment_revision"
        } else {
            "NULL"
        };
        self.conn
            .prepare_cached(&format!(
                "SELECT record_id, segment_id, start_ms, end_ms, speaker, text, \
             original_text, language, provider, translation, target_language, {revision} \
             FROM record_segments {clause}"
            ))
            .map_err(map_open_error)
    }

    pub(super) fn read_migration_header(&self) -> Result<(i64, String), StoreError> {
        self.conn
            .query_row(
                "SELECT schema_version, migration_state FROM workspace_meta WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(map_open_error)
    }

    pub(super) fn upgrade_v1(&mut self) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_write_error)?;
        tx.execute_batch(CREATE_VOICE_NOTES)
            .map_err(map_write_error)?;
        // Never mark an existing workspace incomplete. A v1 binary would
        // treat leftover legacy JSON as authoritative and replace the DB.
        let updated = tx
            .execute(
                "UPDATE workspace_meta SET schema_version = ?1 \
                 WHERE id = 1 AND schema_version = 1 AND migration_state = ?2",
                params![SCHEMA_VERSION, MIGRATION_COMPLETE],
            )
            .map_err(map_write_error)?;
        if updated != 1 {
            return Err(invalid("SQLite workspace changed during v1 upgrade"));
        }
        check(FsFaultPoint::AtomicWrite)?;
        tx.commit().map_err(map_write_error)
    }

    pub(super) fn checkpoint(&self) -> Result<(), StoreError> {
        let (busy, _, _): (i64, i64, i64) = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(map_write_error)?;
        if busy != 0 {
            return Err(StoreError::InvalidData(
                "SQLite WAL checkpoint blocked during migration".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn checkpoint_and_verify_integrity(&self) -> Result<(), StoreError> {
        self.checkpoint()?;
        let mut stmt = self
            .conn
            .prepare("PRAGMA integrity_check")
            .map_err(map_open_error)?;
        let results: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .map_err(map_open_error)?
            .collect::<Result<_, _>>()
            .map_err(map_open_error)?;
        if results.len() != 1 || results[0] != "ok" {
            return Err(StoreError::InvalidData(format!(
                "SQLite integrity check failed: {}",
                results.join("; ")
            )));
        }
        Ok(())
    }

    pub(super) fn fts_counts(&self) -> Result<(usize, usize), StoreError> {
        let title_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM record_title_fts", [], |row| row.get(0))
            .map_err(map_open_error)?;
        let seg_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM record_search_fts", [], |row| row.get(0))
            .map_err(map_open_error)?;
        Ok((
            usize::try_from(title_count).map_err(|_| invalid("negative title FTS count"))?,
            usize::try_from(seg_count).map_err(|_| invalid("negative segment FTS count"))?,
        ))
    }

    pub(super) fn load_workspace(&self) -> Result<ProductWorkspace, StoreError> {
        let meta = read_meta_row(&self.conn)?;
        let (mut records, expected_seg_counts, index_by_id) = load_records(&self.conn)?;
        load_segments(self, &mut records, &index_by_id)?;
        for (record, expected_count) in records.iter().zip(expected_seg_counts) {
            if record.aggregate.spine.len() != expected_count {
                return Err(invalid("record segment_count mismatch"));
            }
        }
        load_minutes(&self.conn, &mut records, &index_by_id)?;
        let items = load_items(&self.conn)?;

        let workspace = codec::decode_meta_blobs(
            (
                &meta.provider_json,
                &meta.ask_scope_json,
                &meta.ask_session_json,
                meta.pending_ask_json.as_deref(),
                &meta.purged_json,
                &meta.migrations_json,
            ),
            (
                meta.revision,
                meta.next_operation,
                meta.ble_auto_connect,
                meta.last_ask_operation,
            ),
            records,
            items,
        )?;
        let expected_titles = workspace
            .records()
            .values()
            .filter(|r| r.is_live() && !r.aggregate.spine.is_empty())
            .count();
        let expected_segments: usize = workspace
            .records()
            .values()
            .filter(|r| r.is_live())
            .map(|r| r.aggregate.spine.len())
            .sum();
        sqlite_fts::verify_fts_counts(&self.conn, expected_titles, expected_segments)?;
        Ok(workspace)
    }

    pub(super) fn load_headers_and_meta(
        &self,
    ) -> Result<(ProductWorkspace, BTreeMap<String, RecordHeader>), StoreError> {
        self.load_headers_and_meta_inner(true)
    }

    pub(super) fn load_headers_and_meta_fast(
        &self,
    ) -> Result<(ProductWorkspace, BTreeMap<String, RecordHeader>), StoreError> {
        self.load_headers_and_meta_inner(false)
    }

    fn load_headers_and_meta_inner(
        &self,
        verify_strict: bool,
    ) -> Result<(ProductWorkspace, BTreeMap<String, RecordHeader>), StoreError> {
        let meta_row = read_meta_row(&self.conn)?;
        let (headers, max_record_attempt) = load_headers(&self.conn)?;
        let items = load_items(&self.conn)?;
        let meta = codec::decode_meta_only(
            (
                &meta_row.provider_json,
                &meta_row.ask_scope_json,
                &meta_row.ask_session_json,
                meta_row.pending_ask_json.as_deref(),
                &meta_row.purged_json,
                &meta_row.migrations_json,
            ),
            (
                meta_row.revision,
                meta_row.next_operation,
                meta_row.ble_auto_connect,
                meta_row.last_ask_operation,
            ),
            items,
            |id| headers.get(id).map(|h| (h.is_live(), h.segment_count())),
            max_record_attempt,
        )?;
        if verify_strict {
            verify_structural_counts(&self.conn, &headers)?;
            let expected_titles = headers
                .values()
                .filter(|h| h.is_live() && h.segment_count() > 0)
                .count();
            let expected_segments: usize = headers
                .values()
                .filter(|h| h.is_live())
                .map(RecordHeader::segment_count)
                .sum();
            if !sqlite_fts::check_fts_health(&self.conn, expected_titles, expected_segments)? {
                sqlite_fts::rebuild_fts_indexes_savepoint(
                    &self.conn,
                    expected_titles,
                    expected_segments,
                )?;
                self.fts_self_heal_count
                    .fetch_add(1, AtomicOrdering::Relaxed);
            }
        }
        Ok((meta, headers))
    }

    pub(super) fn load_single_record(&self, id: &str) -> Result<Option<ProductRecord>, StoreError> {
        check(FsFaultPoint::StoreRecordRead)?;
        let row_opt = {
            let mut stmt = self
                .conn
                .prepare_cached(
                    "SELECT id, created_at, duration_ms, origin, mode, project, \
                            all_day_run_id, all_day_ordinal, retention_kind, trashed_at_ms, \
                            file_id, title, segment_count, analysis_kind, content_revision, \
                            minutes_revision, metadata_json \
                     FROM records WHERE id = ?1",
                )
                .map_err(map_open_error)?;
            let mut rows = stmt.query([id]).map_err(map_open_error)?;
            match rows.next().map_err(map_open_error)? {
                Some(row) => Some(decode_persisted_record_row(row)?),
                None => None,
            }
        };
        let Some((mut persisted, expected_seg_count)) = row_opt else {
            return Ok(None);
        };
        {
            let mut seg_stmt = self.segment_rows("WHERE record_id = ?1 ORDER BY segment_id ASC")?;
            let mut seg_rows = seg_stmt.query([id]).map_err(map_open_error)?;
            while let Some(row) = seg_rows.next().map_err(map_open_error)? {
                append_segment_from_row(&mut persisted.aggregate, row)?;
            }
        }
        if persisted.aggregate.spine.len() != expected_seg_count {
            return Err(invalid("record segment_count mismatch"));
        }
        persisted.minutes_json = self
            .conn
            .prepare_cached("SELECT minutes_json FROM record_minutes WHERE record_id = ?1")
            .map_err(map_open_error)?
            .query_row([id], |row| row.get(0))
            .optional()
            .map_err(map_open_error)?;
        let record =
            ProductRecord::restore_persisted(persisted).map_err(|e| invalid(e.to_string()))?;
        Ok(Some(record))
    }

    pub(super) fn load_all_records(&self) -> Result<Vec<ProductRecord>, StoreError> {
        let (mut records, expected_seg_counts, index_by_id) = load_records(&self.conn)?;
        load_segments(self, &mut records, &index_by_id)?;
        for (record, expected_count) in records.iter().zip(expected_seg_counts) {
            if record.aggregate.spine.len() != expected_count {
                return Err(invalid("record segment_count mismatch"));
            }
        }
        load_minutes(&self.conn, &mut records, &index_by_id)?;
        records
            .into_iter()
            .map(|persisted| {
                ProductRecord::restore_persisted(persisted).map_err(|e| invalid(e.to_string()))
            })
            .collect()
    }

    pub(super) fn load_segment_evidence(
        &self,
        record_id: &str,
        segment_id: SegmentId,
    ) -> Result<Option<(String, u64)>, StoreError> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT text, start_ms FROM record_segments \
                 WHERE record_id = ?1 AND segment_id = ?2",
            )
            .map_err(map_open_error)?;
        let row: Option<(String, i64)> = stmt
            .query_row(params![record_id, i64::from(segment_id.ordinal())], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()
            .map_err(map_open_error)?;
        Ok(row.map(|(text, start_ms)| (text, sql_to_u64(start_ms))))
    }

    pub(super) fn load_search_segment_info(
        &self,
        record_id: &str,
        segment_id: SegmentId,
    ) -> Result<Option<(String, u64, u64)>, StoreError> {
        self.conn
            .prepare_cached(
                "SELECT speaker, start_ms, end_ms FROM record_segments \
                 WHERE record_id = ?1 AND segment_id = ?2",
            )
            .map_err(map_open_error)?
            .query_row(params![record_id, segment_id.ordinal()], |row| {
                Ok((
                    row.get(0)?,
                    sql_to_u64(row.get(1)?),
                    sql_to_u64(row.get(2)?),
                ))
            })
            .optional()
            .map_err(map_open_error)
    }

    pub(super) fn load_segment_evidence_batch(
        &self,
        refs: &[(&str, SegmentId)],
    ) -> Result<Vec<Option<(String, u64)>>, StoreError> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT text, start_ms FROM record_segments \
                 WHERE record_id = ?1 AND segment_id = ?2",
            )
            .map_err(map_open_error)?;
        let mut out = Vec::with_capacity(refs.len());
        for &(record_id, segment_id) in refs {
            let row: Option<(String, i64)> = stmt
                .query_row(params![record_id, i64::from(segment_id.ordinal())], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()
                .map_err(map_open_error)?;
            out.push(row.map(|(text, start_ms)| (text, sql_to_u64(start_ms))));
        }
        Ok(out)
    }

    pub(super) fn load_first_segment(
        &self,
        record_id: &str,
        max_duration_ms: u64,
    ) -> Result<Option<UtteranceSegment>, StoreError> {
        let mut stmt = self.segment_rows("WHERE record_id = ?1 AND segment_id = 1")?;
        let mut rows = stmt.query([record_id]).map_err(map_open_error)?;
        let Some(row) = rows.next().map_err(map_open_error)? else {
            return Ok(None);
        };
        let mut spine = UtteranceSpine::new(record_id.to_owned());
        append_segment_to_spine(&mut spine, Some(max_duration_ms), row)?;
        Ok(spine.first().cloned())
    }

    pub(super) fn edited_writing(&self, id: &str) -> Result<Option<String>, StoreError> {
        self.conn
            .prepare_cached("SELECT json_extract(metadata_json, '$.writing.edited.text') FROM records WHERE id=?1")
            .map_err(map_open_error)?
            .query_row([id], |row| row.get(0))
            .map_err(map_open_error)
    }

    pub(super) fn load_minutes_summary(
        &self,
        record_id: &str,
    ) -> Result<Option<RecordMinutesSummary>, StoreError> {
        let raw: Option<String> = self
            .conn
            .prepare_cached("SELECT minutes_json FROM record_minutes WHERE record_id = ?1")
            .map_err(map_open_error)?
            .query_row([record_id], |row| row.get(0))
            .optional()
            .map_err(map_open_error)?;
        let Some(json) = raw else {
            return Ok(None);
        };
        let parsed: MinutesSummaryJson =
            serde_json::from_str(&json).map_err(|e| invalid(e.to_string()))?;
        Ok(Some(parsed.into()))
    }

    pub(super) fn load_all_minutes_summaries(
        &self,
    ) -> Result<HashMap<String, RecordMinutesSummary>, StoreError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT record_id, minutes_json FROM record_minutes")
            .map_err(map_open_error)?;
        let mut rows = stmt.query([]).map_err(map_open_error)?;
        let mut out = HashMap::new();
        while let Some(row) = rows.next().map_err(map_open_error)? {
            let id: String = row.get(0).map_err(map_open_error)?;
            let json: String = row.get(1).map_err(map_open_error)?;
            let parsed: MinutesSummaryJson =
                serde_json::from_str(&json).map_err(|e| invalid(e.to_string()))?;
            out.insert(id, parsed.into());
        }
        Ok(out)
    }

    pub(super) fn load_all_minutes_summaries_lenient(
        &self,
    ) -> Result<HashMap<String, Option<RecordMinutesSummary>>, StoreError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT record_id, minutes_json FROM record_minutes")
            .map_err(map_open_error)?;
        let mut rows = stmt.query([]).map_err(map_open_error)?;
        let mut out = HashMap::new();
        while let Some(row) = rows.next().map_err(map_open_error)? {
            let id: String = row.get(0).map_err(map_open_error)?;
            let json: String = row.get(1).map_err(map_open_error)?;
            let parsed = serde_json::from_str::<MinutesSummaryJson>(&json)
                .ok()
                .map(Into::into);
            out.insert(id, parsed);
        }
        Ok(out)
    }

    pub(super) fn read_voice_note_input_version(&self, note_id: &str) -> Result<u64, StoreError> {
        let raw: i64 = self
            .conn
            .prepare_cached("SELECT input_version FROM voice_notes WHERE note_id=?1")
            .map_err(map_write_error)?
            .query_row([note_id], |r| r.get(0))
            .map_err(map_write_error)?;
        u64::try_from(raw).map_err(|_| invalid("invalid voice note publication"))
    }

    pub(super) fn read_voice_note_progress_json(
        &self,
        note_id: &str,
    ) -> Result<Option<String>, StoreError> {
        self.conn
            .prepare_cached("SELECT progress_json FROM voice_notes WHERE note_id=?1")
            .map_err(map_write_error)?
            .query_row([note_id], |r| r.get(0))
            .map_err(map_write_error)
    }

    pub(super) fn read_voice_note_summary(
        &self,
        note_id: &str,
    ) -> Result<Option<voice_edition::VoiceNoteSummary>, StoreError> {
        self.conn
            .prepare_cached(
                "SELECT json_extract(edition_json,'$.version'),
                        json_extract(edition_json,'$.minutes.title'),
                        json_extract(edition_json,'$.minutes.overview')
                 FROM voice_notes WHERE note_id=?1",
            )
            .map_err(map_write_error)?
            .query_row([note_id], |r| {
                if r.get::<_, Option<i64>>(0)? != Some(1) {
                    return Ok(None);
                }
                Ok(Some(voice_edition::VoiceNoteSummary {
                    title: r.get(1)?,
                    overview: r.get(2)?,
                }))
            })
            .map_err(map_write_error)
    }

    pub(super) fn read_voice_note_edition_json(
        &self,
        note_id: &str,
    ) -> Result<Option<String>, StoreError> {
        self.conn
            .prepare_cached("SELECT edition_json FROM voice_notes WHERE note_id=?1")
            .map_err(map_write_error)?
            .query_row([note_id], |r| r.get(0))
            .map_err(map_write_error)
    }

    pub(super) fn read_voice_note_manual_json(
        &self,
        note_id: &str,
    ) -> Result<Option<String>, StoreError> {
        voice_history::read_manual_json(&self.conn, note_id)
    }

    pub(super) fn load_voice_notes(
        &self,
        headers: &BTreeMap<String, RecordHeader>,
    ) -> Result<VoiceNotes, StoreError> {
        let mut notes = VoiceNotes::default();
        let mut stmt = self
            .conn
            .prepare("SELECT note_id, members_json FROM voice_notes")
            .map_err(map_open_error)?;
        let mut rows = stmt.query([]).map_err(map_open_error)?;
        while let Some(row) = rows.next().map_err(map_open_error)? {
            let id: String = row.get(0).map_err(map_open_error)?;
            let raw: String = row.get(1).map_err(map_open_error)?;
            let note =
                serde_json::from_str(&raw).map_err(|_| invalid("invalid voice note payload"))?;
            notes.restore(&id, note, headers)?;
        }
        Ok(notes)
    }

    pub(super) fn commit_changes(
        &mut self,
        previous_meta: &ProductWorkspace,
        candidate_meta: &mut ProductWorkspace,
        changes: &[RecordChange<'_>],
        notes: &[VoiceNoteMembers],
    ) -> Result<usize, StoreError> {
        self.commit_with_publication(previous_meta, candidate_meta, changes, notes, None)
    }

    pub(super) fn commit_with_publication(
        &mut self,
        previous_meta: &ProductWorkspace,
        candidate_meta: &mut ProductWorkspace,
        changes: &[RecordChange<'_>],
        notes: &[VoiceNoteMembers],
        publication: Option<voice_edition::Publication>,
    ) -> Result<usize, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_write_error)?;
        for note in notes {
            let proposals = voice_edition::proposals(&tx, &note.note_id)?;
            candidate_meta.withdraw_voice_note_proposals(&proposals);
        }
        let mut publication = publication;
        if let Some(edition) = &mut publication {
            edition.update_proposals(&tx, previous_meta, candidate_meta)?;
        }
        let mut written_records = 0usize;
        let mut fts_writes = 0u64;

        for change in changes {
            match change.new {
                None => {
                    fts_writes = fts_writes.saturating_add(delete_record_fts(&tx, change.id)?);
                    tx.prepare_cached("DELETE FROM records WHERE id = ?1")
                        .map_err(map_write_error)?
                        .execute([change.id])
                        .map_err(map_write_error)?;
                    written_records += 1;
                }
                Some((new_rec, version)) => {
                    fts_writes = fts_writes.saturating_add(sync_changed_record(
                        &tx,
                        change.id,
                        change.old,
                        new_rec,
                        version,
                    )?);
                    written_records += 1;
                }
            }
        }

        let ensured_maintenance = if fts_writes > 0 {
            let needs_table = !self.fts_maintenance_ready.load(AtomicOrdering::Relaxed);
            if needs_table {
                sqlite_fts::ensure_fts_maintenance_table_tx(&tx)?;
            }
            sqlite_fts::record_fts_writes(&tx, fts_writes)?;
            needs_table
        } else {
            false
        };

        if previous_meta.items() != candidate_meta.items() {
            for id in previous_meta.items().keys() {
                if !candidate_meta.items().contains_key(id) {
                    tx.prepare_cached("DELETE FROM sourced_items WHERE id = ?1")
                        .map_err(map_write_error)?
                        .execute([id.as_str()])
                        .map_err(map_write_error)?;
                }
            }
            for (id, item) in candidate_meta.items() {
                if previous_meta.items().get(id) != Some(item) {
                    upsert_item(&tx, item)?;
                }
            }
        }

        for note in notes {
            sqlite_fts::edition_search::withdraw(&tx, &note.note_id)?;
            if note.members.is_empty() {
                tx.execute(
                    "DELETE FROM voice_notes WHERE note_id = ?1",
                    [&note.note_id],
                )
                .map_err(map_write_error)?;
            } else {
                let raw = serde_json::to_string(note)
                    .map_err(|_| invalid("invalid voice note payload"))?;
                tx.execute(
                    "INSERT INTO voice_notes(note_id,input_version,members_json) VALUES (?1,1,?2)
                     ON CONFLICT(note_id) DO UPDATE SET members_json=excluded.members_json,
                       input_version=input_version+1, edition_json=NULL, progress_json=NULL",
                    params![note.note_id, raw],
                )
                .map_err(map_write_error)?;
                voice_history::sync(&tx, note, changes)?;
            }
        }
        if let Some(publication) = publication {
            publication.write(&tx)?;
        }
        write_workspace_meta(&tx, candidate_meta, false)?;

        check(FsFaultPoint::AtomicWrite)?;
        check(FsFaultPoint::AtomicSync)?;
        check(FsFaultPoint::AtomicRename)?;

        tx.commit().map_err(map_write_error)?;
        if ensured_maintenance {
            self.fts_maintenance_ready
                .store(true, AtomicOrdering::Relaxed);
        }
        Ok(written_records)
    }

    pub(super) fn search_hits_filtered(
        &self,
        query: &str,
        filter: &SearchFilter,
        limit: usize,
        notes: &super::VoiceNotes,
        readonly: bool,
    ) -> Result<Vec<WorkspaceSearchHit>, StoreError> {
        self.search_hits_inner(query, filter, limit, notes, false, readonly)
    }

    pub(super) fn search_hits_grouped_filtered(
        &self,
        query: &str,
        filter: &SearchFilter,
        limit: usize,
        notes: &super::VoiceNotes,
        readonly: bool,
    ) -> Result<Vec<WorkspaceSearchHit>, StoreError> {
        self.search_hits_inner(query, filter, limit, notes, true, readonly)
    }

    fn search_hits_inner(
        &self,
        query: &str,
        filter: &SearchFilter,
        limit: usize,
        notes: &super::VoiceNotes,
        grouped: bool,
        readonly: bool,
    ) -> Result<Vec<WorkspaceSearchHit>, StoreError> {
        sqlite_fts::search_hits_two_stage(
            &self.conn,
            query,
            filter,
            notes,
            sqlite_fts::FtsSearchOptions {
                limit,
                grouped,
                readonly,
            },
            || {
                self.fts_self_heal_count
                    .fetch_add(1, AtomicOrdering::Relaxed);
            },
        )
    }
}

fn apply_rw_pragmas(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -4096;",
    )
}

fn write_workspace_meta(
    tx: &Transaction<'_>,
    workspace: &ProductWorkspace,
    insert: bool,
) -> Result<(), StoreError> {
    let (provider_json, ask_scope_json, ask_session_json, pending_ask_json, purged_json, mig_json) =
        codec::encode_meta_blobs(workspace)?;
    let sql = if insert {
        "INSERT INTO workspace_meta ( \
            id, schema_version, migration_state, revision, next_operation, \
            ble_auto_connect, provider_json, ask_scope_json, ask_session_json, \
            pending_ask_json, last_ask_operation, purged_bean_file_ids_json, migrations_json \
        ) VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)"
    } else {
        "UPDATE workspace_meta SET \
            schema_version = ?1, migration_state = ?2, revision = ?3, next_operation = ?4, \
            ble_auto_connect = ?5, provider_json = ?6, ask_scope_json = ?7, ask_session_json = ?8, \
            pending_ask_json = ?9, last_ask_operation = ?10, purged_bean_file_ids_json = ?11, \
            migrations_json = ?12 \
        WHERE id = 1"
    };
    tx.prepare_cached(sql)
        .map_err(map_write_error)?
        .execute(params![
            SCHEMA_VERSION,
            MIGRATION_COMPLETE,
            u64_to_sql(workspace.revision()),
            u64_to_sql(workspace.next_operation()),
            i64::from(workspace.ble_auto_connect()),
            provider_json,
            ask_scope_json,
            ask_session_json,
            pending_ask_json,
            workspace.last_ask_operation().map(u64_to_sql),
            purged_json,
            mig_json,
        ])
        .map_err(map_write_error)?;
    Ok(())
}

fn sync_changed_record(
    tx: &Transaction<'_>,
    id: &str,
    old_rec: Option<&ProductRecord>,
    new_rec: &ProductRecord,
    version: u64,
) -> Result<u64, StoreError> {
    if let Some(old) = old_rec {
        if old.is_live() == new_rec.is_live()
            && old.title == new_rec.title
            && new_rec.aggregate.spine.starts_with_spine(&old.aggregate.spine)
        {
            let old_len = old.aggregate.spine.len();
            let new_len = new_rec.aggregate.spine.len();
            let mut fts_writes = 0u64;
            upsert_record_row(tx, id, new_rec, version)?;
            if new_len > old_len {
                for segment in new_rec.aggregate.spine.iter().skip(old_len) {
                    let rowid = insert_segment_row(tx, id, segment)?;
                    if new_rec.is_live() {
                        insert_segment_fts(tx, rowid, id, segment)?;
                        fts_writes += 1;
                    }
                }
                if old_len == 0 && new_rec.is_live() {
                    insert_title_fts(tx, id, &new_rec.title)?;
                    fts_writes += 1;
                }
            }
            if old.aggregate.minutes != new_rec.aggregate.minutes {
                sync_record_minutes(tx, id, new_rec.aggregate.minutes.as_ref())?;
            }
            return Ok(fts_writes);
        }

        if old.is_live() == new_rec.is_live()
            && old.aggregate.spine == new_rec.aggregate.spine
            && old.title != new_rec.title
        {
            let mut fts_writes = 0u64;
            upsert_record_row(tx, id, new_rec, version)?;
            if new_rec.is_live() && !new_rec.aggregate.spine.is_empty() {
                update_title_fts(tx, id, &new_rec.title)?;
                fts_writes += 2;
            }
            if old.aggregate.minutes != new_rec.aggregate.minutes {
                sync_record_minutes(tx, id, new_rec.aggregate.minutes.as_ref())?;
            }
            return Ok(fts_writes);
        }

        if old.is_live() != new_rec.is_live() && old.aggregate.spine == new_rec.aggregate.spine {
            let mut fts_writes = 0u64;
            upsert_record_row(tx, id, new_rec, version)?;
            if new_rec.is_trashed() {
                fts_writes = fts_writes.saturating_add(delete_record_fts(tx, id)?);
            } else if !new_rec.aggregate.spine.is_empty() {
                insert_title_fts(tx, id, &new_rec.title)?;
                fts_writes += 1;
                fts_writes =
                    fts_writes.saturating_add(reindex_existing_segments_fts(tx, id, new_rec)?);
            }
            if old.aggregate.minutes != new_rec.aggregate.minutes {
                sync_record_minutes(tx, id, new_rec.aggregate.minutes.as_ref())?;
            }
            return Ok(fts_writes);
        }

        let mut fts_writes = delete_record_fts(tx, id)?;
        tx.prepare_cached("DELETE FROM record_segments WHERE record_id = ?1")
            .map_err(map_write_error)?
            .execute([id])
            .map_err(map_write_error)?;
        upsert_record_row(tx, id, new_rec, version)?;
        fts_writes = fts_writes.saturating_add(insert_all_segments_and_fts(tx, id, new_rec)?);
        if old.aggregate.minutes != new_rec.aggregate.minutes {
            sync_record_minutes(tx, id, new_rec.aggregate.minutes.as_ref())?;
        }
        return Ok(fts_writes);
    }

    upsert_record_row(tx, id, new_rec, version)?;
    let fts_writes = insert_all_segments_and_fts(tx, id, new_rec)?;
    if new_rec.aggregate.minutes.is_some() {
        sync_record_minutes(tx, id, new_rec.aggregate.minutes.as_ref())?;
    }
    Ok(fts_writes)
}

fn upsert_record_row(
    tx: &Transaction<'_>,
    id: &str,
    record: &ProductRecord,
    version: u64,
) -> Result<(), StoreError> {
    let a = &record.aggregate;
    let metadata_json = codec::encode_record_metadata(record)?;
    let first_preview = a.spine.first().map_or("", |s| preview_text(&s.text));
    let last_preview = a.spine.last().map_or("", |s| preview_text(&s.text));
    tx.prepare_cached(
        "INSERT INTO records ( \
            id, created_at, duration_ms, origin, mode, project, \
            all_day_run_id, all_day_ordinal, retention_kind, trashed_at_ms, \
            file_id, title, segment_count, first_segment_preview, last_segment_preview, \
            analysis_kind, content_revision, minutes_revision, record_version, metadata_json \
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20) \
        ON CONFLICT(id) DO UPDATE SET \
            created_at = excluded.created_at, \
            duration_ms = excluded.duration_ms, \
            origin = excluded.origin, \
            mode = excluded.mode, \
            project = excluded.project, \
            all_day_run_id = excluded.all_day_run_id, \
            all_day_ordinal = excluded.all_day_ordinal, \
            retention_kind = excluded.retention_kind, \
            trashed_at_ms = excluded.trashed_at_ms, \
            file_id = excluded.file_id, \
            title = excluded.title, \
            segment_count = excluded.segment_count, \
            first_segment_preview = excluded.first_segment_preview, \
            last_segment_preview = excluded.last_segment_preview, \
            analysis_kind = excluded.analysis_kind, \
            content_revision = excluded.content_revision, \
            minutes_revision = excluded.minutes_revision, \
            record_version = excluded.record_version, \
            metadata_json = excluded.metadata_json",
    )
    .map_err(map_write_error)?
    .execute(params![
        id,
        u64_to_sql(a.created_at_epoch_sec),
        u64_to_sql(a.duration_ms),
        origin_str(record.origin),
        record.mode.as_str(),
        record.project.as_deref(),
        record.all_day.as_ref().map(|s| s.run_id.as_str()),
        record.all_day.as_ref().map(|s| u64_to_sql(s.ordinal)),
        retention_kind_str(record.retention()),
        record.retention().trashed_at_ms().map(u64_to_sql),
        i64::from(a.file_id),
        record.title.as_str(),
        i64::try_from(a.spine.len()).map_err(|_| invalid("segment count overflow"))?,
        first_preview,
        last_preview,
        analysis_kind_str(&record.analysis),
        u64_to_sql(record.content_revision),
        record.minutes_revision().map(u64_to_sql),
        u64_to_sql(version),
        metadata_json,
    ])
    .map_err(map_write_error)?;
    Ok(())
}

fn insert_segment_row(
    tx: &Transaction<'_>,
    record_id: &str,
    segment: &UtteranceSegment,
) -> Result<i64, StoreError> {
    tx.prepare_cached(
        "INSERT INTO record_segments ( \
            record_id, segment_id, start_ms, end_ms, speaker, text, \
            original_text, language, provider, translation, target_language, segment_revision \
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )
    .map_err(map_write_error)?
    .execute(params![
        record_id,
        i64::from(segment.id.ordinal()),
        u64_to_sql(segment.start_ms),
        u64_to_sql(segment.end_ms),
        segment.speaker.as_deref().unwrap_or(""),
        segment.text.as_str(),
        segment.original_text.as_deref(),
        segment.source_language.as_str(),
        segment.provider.as_str(),
        segment.translation.as_deref(),
        segment.target_language.as_deref(),
        segment.revision,
    ])
    .map_err(map_write_error)?;
    Ok(tx.last_insert_rowid())
}

fn insert_segment_fts(
    tx: &Transaction<'_>,
    rowid: i64,
    record_id: &str,
    segment: &UtteranceSegment,
) -> Result<(), StoreError> {
    let body = tokenize_for_index(&segment_searchable_text(segment));
    tx.prepare_cached(
        "INSERT INTO record_search_fts (rowid, record_id, segment_id, body) \
         VALUES (?1, ?2, ?3, ?4)",
    )
    .map_err(map_write_error)?
    .execute(params![
        rowid,
        record_id,
        i64::from(segment.id.ordinal()),
        body,
    ])
    .map_err(map_write_error)?;
    Ok(())
}

fn insert_title_fts(tx: &Transaction<'_>, record_id: &str, title: &str) -> Result<(), StoreError> {
    let end = title
        .char_indices()
        .nth(sqlite_fts::MAX_INDEXED_TITLE_CHARS)
        .map_or(title.len(), |(offset, _)| offset);
    let tokens = tokenize_for_index(&title[..end]);
    let rec_rowid: i64 = tx
        .prepare_cached("SELECT rowid FROM records WHERE id = ?1")
        .map_err(map_write_error)?
        .query_row([record_id], |row| row.get(0))
        .map_err(map_write_error)?;
    tx.prepare_cached(
        "INSERT INTO record_title_fts (rowid, record_id, title) VALUES (?1, ?2, ?3)",
    )
    .map_err(map_write_error)?
    .execute(params![rec_rowid, record_id, tokens])
    .map_err(map_write_error)?;
    Ok(())
}

fn update_title_fts(tx: &Connection, id: &str, title: &str) -> Result<(), StoreError> {
    // Renaming is independent of publication and must retain an existing edition.
    sqlite_fts::replace_title_fts(tx, id, title, None)?;
    if tx.table_exists(None, "voice_notes").map_err(map_write_error)? {
        sqlite_fts::edition_search::reindex_after_rename(tx, id)?;
    }
    Ok(())
}

fn delete_record_fts(tx: &Transaction<'_>, record_id: &str) -> Result<u64, StoreError> {
    let seg_deleted = tx
        .prepare_cached(
            "DELETE FROM record_search_fts \
             WHERE rowid IN (SELECT rowid FROM record_segments WHERE record_id = ?1)",
        )
        .map_err(map_write_error)?
        .execute([record_id])
        .map_err(map_write_error)?;
    let title_deleted = tx
        .prepare_cached(
            "DELETE FROM record_title_fts WHERE rowid = (SELECT rowid FROM records WHERE id = ?1)",
        )
        .map_err(map_write_error)?
        .execute([record_id])
        .map_err(map_write_error)?;
    Ok((seg_deleted + title_deleted) as u64)
}

fn insert_all_segments_and_fts(
    tx: &Transaction<'_>,
    id: &str,
    record: &ProductRecord,
) -> Result<u64, StoreError> {
    let index_live = record.is_live() && !record.aggregate.spine.is_empty();
    let mut fts_writes = 0u64;
    for segment in &record.aggregate.spine {
        let rowid = insert_segment_row(tx, id, segment)?;
        if index_live {
            insert_segment_fts(tx, rowid, id, segment)?;
            fts_writes += 1;
        }
    }
    if index_live {
        insert_title_fts(tx, id, &record.title)?;
        fts_writes += 1;
    }
    Ok(fts_writes)
}

fn reindex_existing_segments_fts(
    tx: &Transaction<'_>,
    id: &str,
    record: &ProductRecord,
) -> Result<u64, StoreError> {
    let rowids: Vec<(i64, i64)> = {
        let mut stmt = tx
            .prepare_cached(
                "SELECT rowid, segment_id FROM record_segments WHERE record_id = ?1 ORDER BY segment_id ASC",
            )
            .map_err(map_write_error)?;
        let rows = stmt
            .query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(map_write_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_write_error)?;
        rows
    };
    let mut fts_writes = 0u64;
    for (rowid, raw_seg_id) in rowids {
        let seg_id = u32::try_from(raw_seg_id)
            .ok()
            .and_then(SegmentId::new)
            .ok_or_else(|| invalid("invalid segment id during FTS reindex"))?;
        let segment = record
            .aggregate
            .spine
            .get(seg_id)
            .ok_or_else(|| invalid("missing segment during FTS reindex"))?;
        insert_segment_fts(tx, rowid, id, segment)?;
        fts_writes += 1;
    }
    Ok(fts_writes)
}

fn sync_record_minutes(
    tx: &Transaction<'_>,
    record_id: &str,
    minutes: Option<&MeetingMinutes>,
) -> Result<(), StoreError> {
    match minutes {
        Some(minutes) => upsert_record_minutes(tx, record_id, minutes),
        None => {
            tx.prepare_cached("DELETE FROM record_minutes WHERE record_id = ?1")
                .map_err(map_write_error)?
                .execute([record_id])
                .map_err(map_write_error)?;
            Ok(())
        }
    }
}

fn upsert_record_minutes(
    tx: &Transaction<'_>,
    record_id: &str,
    minutes: &MeetingMinutes,
) -> Result<(), StoreError> {
    let json = encode_meeting_minutes_json(minutes);
    tx.prepare_cached(
        "INSERT INTO record_minutes (record_id, minutes_json) VALUES (?1, ?2) \
         ON CONFLICT(record_id) DO UPDATE SET minutes_json = excluded.minutes_json",
    )
    .map_err(map_write_error)?
    .execute(params![record_id, json])
    .map_err(map_write_error)?;
    Ok(())
}

fn upsert_item(tx: &Transaction<'_>, item: &SourcedItem) -> Result<(), StoreError> {
    let sources: Vec<SourceRefJson> = item
        .sources
        .iter()
        .map(|s| SourceRefJson {
            record_id: s.record_id.clone(),
            segment_id: s.segment_id.ordinal(),
        })
        .collect();
    let sources_json = serde_json::to_string(&sources).map_err(|e| invalid(e.to_string()))?;
    tx.prepare_cached(
        "INSERT INTO sourced_items (id, kind, text, review, completed, due, sources_json, user_edited) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
         ON CONFLICT(id) DO UPDATE SET \
            kind = excluded.kind, \
            text = excluded.text, \
            review = excluded.review, \
            completed = excluded.completed, \
            due = excluded.due, \
            sources_json = excluded.sources_json, \
            user_edited = excluded.user_edited",
    )
    .map_err(map_write_error)?
    .execute(params![
        item.id.as_str(),
        match item.kind {
            ItemKind::Task => "task",
            ItemKind::Memory => "memory",
        },
        item.text.as_str(),
        match item.review {
            ReviewState::Proposed => "proposed",
            ReviewState::Accepted => "accepted",
            ReviewState::Dismissed => "dismissed",
        },
        i64::from(item.completed),
        item.due.as_deref(),
        sources_json,
        i64::from(item.user_edited),
    ])
    .map_err(map_write_error)?;
    Ok(())
}

struct MetaRow {
    revision: u64,
    next_operation: u64,
    ble_auto_connect: bool,
    provider_json: String,
    ask_scope_json: String,
    ask_session_json: String,
    pending_ask_json: Option<String>,
    last_ask_operation: Option<u64>,
    purged_json: String,
    migrations_json: String,
}

fn read_meta_row(conn: &Connection) -> Result<MetaRow, StoreError> {
    let raw = conn
        .query_row(
            "SELECT schema_version, migration_state, revision, next_operation, \
             ble_auto_connect, provider_json, ask_scope_json, ask_session_json, \
             pending_ask_json, last_ask_operation, purged_bean_file_ids_json, \
             migrations_json FROM workspace_meta WHERE id = 1",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, Option<i64>>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, String>(11)?,
                ))
            },
        )
        .map_err(map_open_error)?;
    let (
        schema_version,
        migration_state,
        revision,
        next_operation,
        ble_auto_connect,
        provider_json,
        ask_scope_json,
        ask_session_json,
        pending_ask_json,
        last_ask_operation,
        purged_json,
        migrations_json,
    ) = raw;
    if schema_version != SCHEMA_VERSION || migration_state != MIGRATION_COMPLETE {
        return Err(invalid("unsupported SQLite workspace schema or migration state"));
    }
    let ble_auto_connect = match ble_auto_connect {
        0 => false,
        1 => true,
        _ => return Err(invalid("invalid ble_auto_connect flag")),
    };
    Ok(MetaRow {
        revision: sql_to_u64(revision),
        next_operation: sql_to_u64(next_operation),
        ble_auto_connect,
        provider_json,
        ask_scope_json,
        ask_session_json,
        pending_ask_json,
        last_ask_operation: last_ask_operation.map(sql_to_u64),
        purged_json,
        migrations_json,
    })
}

fn load_headers(conn: &Connection) -> Result<(BTreeMap<String, RecordHeader>, u64), StoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, created_at, duration_ms, origin, mode, project, \
                    all_day_run_id, all_day_ordinal, retention_kind, trashed_at_ms, \
                    file_id, title, segment_count, first_segment_preview, last_segment_preview, \
                    analysis_kind, content_revision, minutes_revision, metadata_json \
             FROM records ORDER BY id ASC",
        )
        .map_err(map_open_error)?;
    let mut rows = stmt.query([]).map_err(map_open_error)?;
    let mut headers = BTreeMap::new();
    let mut max_attempt = 0u64;

    while let Some(row) = rows.next().map_err(map_open_error)? {
        let id: String = row.get(0).map_err(map_open_error)?;
        let created_at = sql_to_u64(row.get::<_, i64>(1).map_err(map_open_error)?);
        let duration_ms = sql_to_u64(row.get::<_, i64>(2).map_err(map_open_error)?);
        let origin_raw: String = row.get(3).map_err(map_open_error)?;
        let mode_raw: String = row.get(4).map_err(map_open_error)?;
        let project: Option<String> = row.get(5).map_err(map_open_error)?;
        let all_day_run_id: Option<String> = row.get(6).map_err(map_open_error)?;
        let all_day_ordinal: Option<i64> = row.get(7).map_err(map_open_error)?;
        let retention_kind: String = row.get(8).map_err(map_open_error)?;
        let trashed_at_ms: Option<i64> = row.get(9).map_err(map_open_error)?;
        let file_id_raw: i64 = row.get(10).map_err(map_open_error)?;
        let title: String = row.get(11).map_err(map_open_error)?;
        let seg_count_raw: i64 = row.get(12).map_err(map_open_error)?;
        let first_segment_preview: String = row.get(13).map_err(map_open_error)?;
        let last_segment_preview: String = row.get(14).map_err(map_open_error)?;
        let analysis_kind: String = row.get(15).map_err(map_open_error)?;
        let content_revision = sql_to_u64(row.get::<_, i64>(16).map_err(map_open_error)?);
        let minutes_revision: Option<i64> = row.get(17).map_err(map_open_error)?;
        let metadata_json: String = row.get(18).map_err(map_open_error)?;

        let file_id = u32::try_from(file_id_raw).map_err(|_| invalid("invalid file_id"))?;
        let segment_count =
            usize::try_from(seg_count_raw).map_err(|_| invalid("invalid segment_count"))?;
        let origin = parse_origin(&origin_raw)?;
        let retention = parse_retention(&retention_kind, trashed_at_ms.map(sql_to_u64))?;
        let all_day = match (all_day_run_id, all_day_ordinal.map(sql_to_u64)) {
            (Some(run_id), Some(ordinal)) if !run_id.is_empty() && ordinal > 0 => {
                Some(AllDaySegment { run_id, ordinal })
            }
            (None, None) => None,
            _ => return Err(invalid("invalid all-day grouping")),
        };
        let parsed_mode =
            RecordMode::parse(&mode_raw).ok_or_else(|| invalid("invalid recording mode"))?;
        let mode = if all_day.is_some() {
            RecordMode::AllDay
        } else {
            parsed_mode
        };
        let project = project
            .map(|p| p.trim().to_owned())
            .filter(|trimmed| !trimmed.is_empty());
        let (
            analysis,
            live_summary,
            speech_engine,
            capture_lanes,
            completed_request,
            next_track_window_ms,
            has_highlights,
            draft_version,
            edited_writing,
        ) = codec::decode_record_header_metadata(&metadata_json, &analysis_kind)?;
        let (header, record_max_attempt) = RecordHeader::from_persisted(PersistedRecordHeader {
            id: id.clone(),
            file_id,
            created_at_epoch_sec: created_at,
            duration_ms,
            title,
            origin,
            mode,
            project,
            all_day,
            retention,
            analysis,
            live_summary,
            speech_engine,
            content_revision,
            minutes_revision: minutes_revision.map(sql_to_u64),
            segment_count,
            first_segment_preview,
            last_segment_preview,
            capture_lanes,
            completed_request,
            next_track_window_ms,
            has_highlights,
            draft_version,
            edited_writing,
            record_version: ProductWorkspace::alloc_record_version(),
        })
        .map_err(|e| invalid(e.to_string()))?;
        max_attempt = max_attempt.max(record_max_attempt);
        if headers.insert(id, header).is_some() {
            return Err(invalid("duplicate record id"));
        }
    }
    Ok((headers, max_attempt))
}

type LoadedRecords = (
    Vec<PersistedProductRecord>,
    Vec<usize>,
    HashMap<String, usize>,
);

fn decode_persisted_record_row(row: &Row<'_>) -> Result<(PersistedProductRecord, usize), StoreError> {
    let id: String = row.get(0).map_err(map_open_error)?;
    let created_at = sql_to_u64(row.get::<_, i64>(1).map_err(map_open_error)?);
    let duration_ms = sql_to_u64(row.get::<_, i64>(2).map_err(map_open_error)?);
    let origin_raw: String = row.get(3).map_err(map_open_error)?;
    let mode_raw: String = row.get(4).map_err(map_open_error)?;
    let project: Option<String> = row.get(5).map_err(map_open_error)?;
    let all_day_run_id: Option<String> = row.get(6).map_err(map_open_error)?;
    let all_day_ordinal: Option<i64> = row.get(7).map_err(map_open_error)?;
    let retention_kind: String = row.get(8).map_err(map_open_error)?;
    let trashed_at_ms: Option<i64> = row.get(9).map_err(map_open_error)?;
    let file_id_raw: i64 = row.get(10).map_err(map_open_error)?;
    let title: String = row.get(11).map_err(map_open_error)?;
    let seg_count_raw: i64 = row.get(12).map_err(map_open_error)?;
    let analysis_kind: String = row.get(13).map_err(map_open_error)?;
    let content_revision = sql_to_u64(row.get::<_, i64>(14).map_err(map_open_error)?);
    let minutes_revision: Option<i64> = row.get(15).map_err(map_open_error)?;
    let metadata_json: String = row.get(16).map_err(map_open_error)?;

    let file_id = u32::try_from(file_id_raw).map_err(|_| invalid("invalid file_id"))?;
    let seg_count =
        usize::try_from(seg_count_raw).map_err(|_| invalid("invalid segment_count"))?;
    let origin = parse_origin(&origin_raw)?;
    let retention = parse_retention(&retention_kind, trashed_at_ms.map(sql_to_u64))?;
    let all_day = match (all_day_run_id, all_day_ordinal.map(sql_to_u64)) {
        (Some(run_id), Some(ordinal)) if !run_id.is_empty() && ordinal > 0 => {
            Some(AllDaySegment { run_id, ordinal })
        }
        (None, None) => None,
        _ => return Err(invalid("invalid all-day grouping")),
    };
    let parsed_mode =
        RecordMode::parse(&mode_raw).ok_or_else(|| invalid("invalid recording mode"))?;
    let mode = if all_day.is_some() {
        RecordMode::AllDay
    } else {
        parsed_mode
    };
    let project = project
        .map(|p| p.trim().to_owned())
        .filter(|trimmed| !trimmed.is_empty());

    let mut persisted = PersistedProductRecord {
        aggregate: RecordingAggregate::new(id, file_id, created_at, duration_ms),
        minutes_json: None,
        writing: Default::default(),
        title,
        origin,
        mode,
        project,
        analysis: AnalysisState::Idle,
        live_summary: AnalysisState::Idle,
        content_revision,
        minutes_revision: minutes_revision.map(sql_to_u64),
        highlighted_segments: Default::default(),
        capture_lanes: Vec::new(),
        all_day,
        speech_engine: None,
        retention,
        final_keys: BTreeMap::new(),
        completed_request: None,
        next_track_window_ms: None,
    };
    codec::apply_record_metadata(&metadata_json, &analysis_kind, &mut persisted)?;
    Ok((persisted, seg_count))
}

fn load_records(conn: &Connection) -> Result<LoadedRecords, StoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, created_at, duration_ms, origin, mode, project, \
                    all_day_run_id, all_day_ordinal, retention_kind, trashed_at_ms, \
                    file_id, title, segment_count, analysis_kind, content_revision, \
                    minutes_revision, metadata_json \
             FROM records ORDER BY id ASC",
        )
        .map_err(map_open_error)?;
    let mut rows = stmt.query([]).map_err(map_open_error)?;
    let mut records = Vec::new();
    let mut expected_counts = Vec::new();
    let mut index_by_id = HashMap::new();

    while let Some(row) = rows.next().map_err(map_open_error)? {
        let (persisted, seg_count) = decode_persisted_record_row(row)?;
        let idx = records.len();
        index_by_id.insert(persisted.aggregate.recording_id.clone(), idx);
        records.push(persisted);
        expected_counts.push(seg_count);
    }

    Ok((records, expected_counts, index_by_id))
}

fn append_segment_from_row(
    agg: &mut RecordingAggregate,
    row: &Row<'_>,
) -> Result<(), StoreError> {
    append_segment_to_spine(&mut agg.spine, Some(agg.duration_ms), row)
}

fn append_segment_to_spine(
    spine: &mut UtteranceSpine,
    max_duration_ms: Option<u64>,
    row: &Row<'_>,
) -> Result<(), StoreError> {
    let seg_id_raw: i64 = row.get(1).map_err(map_open_error)?;
    let start_ms = sql_to_u64(row.get::<_, i64>(2).map_err(map_open_error)?);
    let end_ms = sql_to_u64(row.get::<_, i64>(3).map_err(map_open_error)?);
    let speaker: String = row.get(4).map_err(map_open_error)?;
    let text: String = row.get(5).map_err(map_open_error)?;
    let original_text: Option<String> = row.get(6).map_err(map_open_error)?;
    let language: Option<String> = row.get(7).map_err(map_open_error)?;
    let provider: Option<String> = row.get(8).map_err(map_open_error)?;
    let translation: Option<String> = row.get(9).map_err(map_open_error)?;
    let target_language: Option<String> = row.get(10).map_err(map_open_error)?;

    let expected_ordinal = spine.len() + 1;
    let seg_ordinal =
        u32::try_from(seg_id_raw).map_err(|_| invalid("invalid transcript segment id"))?;
    if seg_ordinal as usize != expected_ordinal
        || end_ms < start_ms
        || max_duration_ms.is_some_and(|dur| end_ms > dur)
    {
        return Err(invalid("invalid transcript sequence or duration"));
    }
    let id = spine
        .append_segment(
            text,
            start_ms,
            end_ms,
            language.unwrap_or_default(),
            provider.unwrap_or_default(),
        )
        .ok_or_else(|| invalid("empty transcript segment"))?;
    if let Some(orig) = original_text {
        if !spine.restore_original_text(id, orig) {
            return Err(invalid("invalid segment original_text"));
        }
    }
    if !speaker.is_empty() {
        if let Some(clean_speaker) = sanitize_speaker_lossy(&speaker) {
            spine.set_speaker(id, Some(clean_speaker));
        }
    }
    if let Some(tr) = translation {
        spine.set_translation(id, tr, target_language.unwrap_or_default());
    }
    if let Some(revision) = row.get::<_, Option<u32>>(11).map_err(map_open_error)? {
        if !spine.restore_segment_revision(id, revision) {
            return Err(invalid("invalid transcript revision"));
        }
    }
    Ok(())
}

fn load_segments(
    backend: &SqliteBackend,
    records: &mut [PersistedProductRecord],
    index_by_id: &HashMap<String, usize>,
) -> Result<(), StoreError> {
    let mut stmt = backend.segment_rows("ORDER BY record_id ASC, segment_id ASC")?;
    let mut rows = stmt.query([]).map_err(map_open_error)?;
    while let Some(row) = rows.next().map_err(map_open_error)? {
        let record_id: String = row.get(0).map_err(map_open_error)?;
        let &rec_idx = index_by_id
            .get(&record_id)
            .ok_or_else(|| invalid("orphan segment row"))?;
        append_segment_from_row(&mut records[rec_idx].aggregate, row)?;
    }
    Ok(())
}

fn load_minutes(
    conn: &Connection,
    records: &mut [PersistedProductRecord],
    index_by_id: &HashMap<String, usize>,
) -> Result<(), StoreError> {
    let mut stmt = conn
        .prepare("SELECT record_id, minutes_json FROM record_minutes")
        .map_err(map_open_error)?;
    let mut rows = stmt.query([]).map_err(map_open_error)?;
    while let Some(row) = rows.next().map_err(map_open_error)? {
        let record_id: String = row.get(0).map_err(map_open_error)?;
        let minutes_json: String = row.get(1).map_err(map_open_error)?;
        let &rec_idx = index_by_id
            .get(&record_id)
            .ok_or_else(|| invalid("orphan minutes row"))?;
        records[rec_idx].minutes_json = Some(minutes_json);
    }
    Ok(())
}

fn has_item_edit_marker(conn: &Connection) -> Result<bool, StoreError> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('sourced_items') WHERE name='user_edited')",
        [],
        |row| row.get(0),
    )
    .map_err(map_open_error)
}

fn load_items(conn: &Connection) -> Result<Vec<SourcedItem>, StoreError> {
    let marker = if has_item_edit_marker(conn)? {
        "user_edited"
    } else {
        "0"
    };
    let mut stmt = conn
        .prepare(&format!(
            "SELECT id, kind, text, review, completed, due, sources_json, {marker} \
             FROM sourced_items ORDER BY id ASC"
        ))
        .map_err(map_open_error)?;
    let mut rows = stmt.query([]).map_err(map_open_error)?;
    let mut items = Vec::new();
    while let Some(row) = rows.next().map_err(map_open_error)? {
        let id: String = row.get(0).map_err(map_open_error)?;
        let kind_raw: String = row.get(1).map_err(map_open_error)?;
        let text: String = row.get(2).map_err(map_open_error)?;
        let review_raw: String = row.get(3).map_err(map_open_error)?;
        let completed_raw: i64 = row.get(4).map_err(map_open_error)?;
        let due: Option<String> = row.get(5).map_err(map_open_error)?;
        let sources_json: String = row.get(6).map_err(map_open_error)?;
        let user_edited = match row.get::<_, i64>(7).map_err(map_open_error)? {
            0 => false,
            1 => true,
            _ => return Err(invalid("invalid item edit flag")),
        };

        let kind = match kind_raw.as_str() {
            "task" => ItemKind::Task,
            "memory" => ItemKind::Memory,
            _ => return Err(invalid("invalid item kind")),
        };
        let review = match review_raw.as_str() {
            "proposed" => ReviewState::Proposed,
            "accepted" => ReviewState::Accepted,
            "dismissed" => ReviewState::Dismissed,
            _ => return Err(invalid("invalid review state")),
        };
        let completed = match completed_raw {
            0 => false,
            1 => true,
            _ => return Err(invalid("invalid item completed flag")),
        };
        let raw_sources: Vec<SourceRefJson> =
            serde_json::from_str(&sources_json).map_err(|e| invalid(e.to_string()))?;
        let sources = raw_sources
            .into_iter()
            .map(|s| {
                Ok(SourceRef {
                    record_id: s.record_id,
                    segment_id: SegmentId::new(s.segment_id)
                        .ok_or_else(|| invalid("invalid source segment id"))?,
                })
            })
            .collect::<Result<_, StoreError>>()?;
        items.push(SourcedItem {
            id,
            kind,
            text,
            sources,
            review,
            completed,
            due,
            user_edited,
        });
    }
    Ok(items)
}

fn verify_structural_counts(
    conn: &Connection,
    headers: &BTreeMap<String, RecordHeader>,
) -> Result<(), StoreError> {
    let (minutes_mismatch, actual_minutes, actual_segments): (i64, i64, i64) = conn
        .query_row(
            "SELECT \
                EXISTS(SELECT 1 FROM records r LEFT JOIN record_minutes m ON m.record_id = r.id WHERE (r.minutes_revision IS NOT NULL) != (m.record_id IS NOT NULL)), \
                (SELECT COUNT(*) FROM record_minutes), \
                (SELECT COUNT(*) FROM record_segments NOT INDEXED)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(map_open_error)?;
    if minutes_mismatch != 0 {
        return Err(invalid("record_minutes presence mismatch"));
    }
    let expected_minutes = headers.values().filter(|h| h.has_minutes()).count();
    if usize::try_from(actual_minutes).ok() != Some(expected_minutes) {
        return Err(invalid("record_minutes presence mismatch"));
    }
    let expected_segments = headers
        .values()
        .try_fold(0usize, |acc, h| acc.checked_add(h.segment_count()))
        .ok_or_else(|| invalid("record_segments count mismatch"))?;
    if usize::try_from(actual_segments).ok() != Some(expected_segments) {
        return Err(invalid("record_segments count mismatch"));
    }
    Ok(())
}

fn segment_searchable_text(segment: &UtteranceSegment) -> Cow<'_, str> {
    let speaker = segment.speaker.as_deref().unwrap_or_default();
    sqlite_fts::searchable_speaker_text(speaker, segment.text.as_str())
}

const fn origin_str(origin: RecordOrigin) -> &'static str {
    match origin {
        RecordOrigin::Microphone => "microphone",
        RecordOrigin::Bean => "bean",
        RecordOrigin::ImportedAudio => "audio",
        RecordOrigin::ImportedText => "text",
        RecordOrigin::Note => "note",
    }
}

fn parse_origin(raw: &str) -> Result<RecordOrigin, StoreError> {
    match raw {
        "microphone" => Ok(RecordOrigin::Microphone),
        "bean" => Ok(RecordOrigin::Bean),
        "audio" => Ok(RecordOrigin::ImportedAudio),
        "text" => Ok(RecordOrigin::ImportedText),
        "note" => Ok(RecordOrigin::Note),
        _ => Err(invalid("invalid recording origin")),
    }
}

const fn retention_kind_str(retention: RecordRetention) -> &'static str {
    match retention {
        RecordRetention::Active => "active",
        RecordRetention::Archived => "archived",
        RecordRetention::Trashed { .. } => "trashed",
    }
}

fn parse_retention(kind: &str, trashed_at_ms: Option<u64>) -> Result<RecordRetention, StoreError> {
    match (kind, trashed_at_ms) {
        ("active", None) => Ok(RecordRetention::Active),
        ("archived", None) => Ok(RecordRetention::Archived),
        ("trashed", Some(ms)) => {
            RecordRetention::from_persisted(false, Some(ms)).map_err(|e| invalid(e.to_string()))
        }
        _ => Err(invalid("invalid record retention state")),
    }
}

const fn analysis_kind_str(state: &AnalysisState) -> &'static str {
    match state {
        AnalysisState::Idle => "idle",
        AnalysisState::Pending { .. } => "pending",
        AnalysisState::Ready { .. } => "ready",
        AnalysisState::Failed { .. } => "failed",
        AnalysisState::Interrupted { .. } => "interrupted",
        AnalysisState::NoSpeech { .. } => "no_speech",
    }
}

const fn u64_to_sql(value: u64) -> i64 {
    value as i64
}

const fn sql_to_u64(value: i64) -> u64 {
    value as u64
}

pub(super) fn reject_db_family_symlinks(path: &Path) -> io::Result<()> {
    reject_symlink_path(path)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        reject_symlink_path(&with_suffix(path, suffix))?;
    }
    Ok(())
}

fn canonical_parent_path(path: &Path) -> io::Result<PathBuf> {
    reject_db_family_symlinks(path)?;
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(path.to_path_buf());
    };
    let Some(file_name) = path.file_name() else {
        return Ok(path.to_path_buf());
    };
    Ok(fs::canonicalize(parent)?.join(file_name))
}

fn precreate_private_file(path: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

pub(super) fn repair_private_permissions(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing to follow symlink at {}", path.display()),
            ));
        }
        if meta.is_file() {
            let mode = meta.permissions().mode() & 0o777;
            let target = mode & 0o600;
            if mode != target {
                fs::set_permissions(path, fs::Permissions::from_mode(target))?;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(super) fn repair_private_permissions_if_present(path: &Path) -> io::Result<()> {
    match repair_private_permissions(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn repair_db_family_permissions(path: &Path) -> io::Result<()> {
    repair_private_permissions_if_present(path)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        repair_private_permissions_if_present(&with_suffix(path, suffix))?;
    }
    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    os.into()
}
