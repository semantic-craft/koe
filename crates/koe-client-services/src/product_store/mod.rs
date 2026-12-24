//! Single-writer SQLite WAL + FTS5 persistence for the product workspace.

mod codec;
mod header;
mod migrate;
mod sqlite;
mod sqlite_fts;
mod voice_note_read;
mod voice_notes;

pub use voice_note_read::{VoiceNoteRead, VoiceNoteSource};
use voice_notes::VoiceNotes;
pub use sqlite::voice_edition::VoiceNoteSummary;
pub use sqlite::voice_history::{VoiceNoteQuote, VoiceNoteRevision};
pub use voice_notes::{VoiceNoteMember, VoiceNoteMembers};

pub use header::{RecordHeader, RecordMinutesSummary};
pub use koe_engine::context::{SearchFilter, SearchQuery};
pub use sqlite_fts::{
    FtsOptimizeReceipt, FTS_OPTIMIZE_COOLDOWN_SEC, FTS_OPTIMIZE_WRITE_THRESHOLD,
};

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use koe_client_base::atomic_fs::WorkspaceLockGuard;
use koe_client_base::fault_injection::{check, FsFaultPoint};
use koe_engine::context::{
    AskScope, AskSession, ScoringMode, WorkspaceSearchIndex, ASK_TOP_K_LIMIT,
};
use koe_engine::domain::UtteranceSegment;
use koe_engine::product::{
    AskRequest, Evidence, MigrationReceipt, ProductError, ProductRecord, ProductWorkspace,
    ProviderConfiguration, RecordOrigin, SearchScope, SourceRef, SourcedItem,
};

use sqlite::RecordChange;

/// Legacy JSON workspace snapshot filename (migrated automatically on open).
pub const PRODUCT_WORKSPACE_FILE: &str = "product-workspace.json";

/// SQLite WAL + FTS5 workspace database filename.
pub const WORKSPACE_DB_FILE: &str = "workspace.db";

/// Permanent backup created before migrating a legacy JSON workspace snapshot.
pub const LEGACY_WORKSPACE_BACKUP_FILE: &str = "product-workspace.json.bak";

const HYDRATED_RECORD_LRU_CAPACITY: usize = 64;

/// Storage failures remain distinct from rejected domain operations.
#[derive(Debug)]
pub enum StoreError {
    /// Filesystem, SQLite, or exclusive-lock failure before a confirmed commit.
    Io(io::Error),
    /// Existing data does not satisfy the supported schema or domain invariants.
    InvalidData(String),
    /// The requested product operation was rejected.
    Domain(ProductError),
    /// Commit succeeded but the durability barrier failed; this store stops writing.
    CommitUncertain(io::Error),
    /// A prior uncertain commit requires closing and reopening the store.
    Unavailable,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "无法保存或读取工作区：{error}"),
            Self::InvalidData(error) => write!(f, "工作区数据无效：{error}"),
            Self::Domain(error) => error.fmt(f),
            Self::CommitUncertain(error) => {
                write!(f, "无法确认保存结果，请重新打开工作区：{error}")
            }
            Self::Unavailable => f.write_str("保存结果尚未确认，请重新打开工作区"),
        }
    }
}

impl std::error::Error for StoreError {}
impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
impl From<ProductError> for StoreError {
    fn from(error: ProductError) -> Self {
        Self::Domain(error)
    }
}

/// Filter selecting a committed slice of workspace recordings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordQuery {
    /// All committed recordings, including trashed entries.
    All,
    /// Non-trashed (`Active` and `Archived`) recordings.
    Live,
    /// Recordings currently held in the 30-day trash.
    Trashed,
    /// Trashed recordings whose retention expired at or before `now_ms`.
    ExpiredTrash(u64),
}

/// Zero-copy read view of non-record committed workspace state.
#[derive(Debug, Clone, Copy)]
pub struct StoreState<'a> {
    /// Committed workspace mutation revision.
    pub revision: u64,
    /// Whether BLE auto-connect to paired D3200 devices is enabled.
    pub ble_auto_connect: bool,
    /// Active non-sensitive provider configuration.
    pub provider: &'a ProviderConfiguration,
    /// Currently selected Ask corpus scope.
    pub ask_scope: &'a SearchScope,
    /// Committed Ask conversation session.
    pub ask_session: &'a AskSession,
    /// Pending immutable Ask request, if an answer is in flight.
    pub pending_ask: Option<&'a AskRequest>,
    /// Whether at least one recording is currently in the 30-day trash.
    pub has_trashed_records: bool,
    /// Earliest expiration timestamp in Unix milliseconds among trashed recordings.
    pub next_trashed_expiry_ms: Option<u64>,
    /// Durable hardware Bean `file_id` tombstones.
    pub purged_bean_file_ids: &'a BTreeSet<u32>,
    /// Durable sourced tasks and memories keyed by item identifier.
    pub items: &'a BTreeMap<String, SourcedItem>,
    /// Completed imports and their preserved legacy summaries.
    pub migrations: &'a [MigrationReceipt],
}

impl StoreState<'_> {
    /// Returns `true` when `file_id` has been permanently purged and should not auto-pull.
    #[must_use]
    pub fn is_bean_file_purged(&self, file_id: u32) -> bool {
        file_id != 0 && self.purged_bean_file_ids.contains(&file_id)
    }

    /// Returns `true` when an in-flight Ask request (optionally matching `op`) references `record_id`.
    #[must_use]
    pub fn pending_ask_references(&self, record_id: &str, op: Option<u64>) -> bool {
        self.pending_ask.is_some_and(|req| {
            op.is_none_or(|wanted| req.operation == wanted)
                && (matches!(&req.scope, SearchScope::Record(rid) if rid == record_id)
                    || req
                        .evidence
                        .iter()
                        .any(|evidence| evidence.source.record_id == record_id))
        })
    }
}

#[derive(Debug, Default)]
struct RecordLru {
    entries: HashMap<String, (Arc<ProductRecord>, u64)>,
    tick: u64,
}

impl RecordLru {
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn get(&mut self, id: &str) -> Option<Arc<ProductRecord>> {
        let tick = self.next_tick();
        let entry = self.entries.get_mut(id)?;
        entry.1 = tick;
        Some(Arc::clone(&entry.0))
    }

    fn peek(&self, id: &str) -> Option<Arc<ProductRecord>> {
        self.entries.get(id).map(|(rec, _)| Arc::clone(rec))
    }

    fn insert(&mut self, id: String, record: Arc<ProductRecord>) {
        let tick = self.next_tick();
        if let Some(slot) = self.entries.get_mut(&id) {
            slot.0 = record;
            slot.1 = tick;
            return;
        }
        if self.entries.len() >= HYDRATED_RECORD_LRU_CAPACITY {
            if let Some(evict_id) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, last_used))| *last_used)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&evict_id);
            }
        }
        self.entries.insert(id, (record, tick));
    }

    fn remove(&mut self, id: &str) {
        self.entries.remove(id);
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Exclusive single-writer SQLite WAL (`synchronous = NORMAL`) store whose
/// committed transactions are application-crash durable and power-loss
/// crash-consistent before becoming visible.
#[derive(Debug)]
pub struct ProductStore {
    directory: PathBuf,
    meta: ProductWorkspace,
    headers: BTreeMap<String, RecordHeader>,
    cache: RefCell<RecordLru>,
    minutes_summary_cache: RefCell<HashMap<String, Option<RecordMinutesSummary>>>,
    uncertain_pinned: HashMap<String, Option<Arc<ProductRecord>>>,
    last_record_write_count: usize,
    full_hydration_count: AtomicU64,
    has_trashed_records: bool,
    next_trashed_expiry_ms: Option<u64>,
    wal_dir_synced: bool,
    uncertain: bool,
    // Drop order: SQLite connection must close completely before `.koe-workspace.lock` unlocks.
    voice_notes: VoiceNotes,
    backend: sqlite::SqliteBackend,
    _lock: WorkspaceLockGuard,
}

fn compute_trash_summary(headers: &BTreeMap<String, RecordHeader>) -> (bool, Option<u64>) {
    let mut has_trashed = false;
    let mut next_expiry: Option<u64> = None;
    for header in headers.values() {
        if let Some(expires_at) = header.retention().expires_at_ms() {
            has_trashed = true;
            next_expiry = Some(next_expiry.map_or(expires_at, |cur| cur.min(expires_at)));
        }
    }
    (has_trashed, next_expiry)
}

fn matches_query(header: &RecordHeader, query: RecordQuery) -> bool {
    match query {
        RecordQuery::All => true,
        RecordQuery::Live => header.is_live(),
        RecordQuery::Trashed => header.is_trashed(),
        RecordQuery::ExpiredTrash(now_ms) => header.retention().is_expired_at(now_ms),
    }
}

fn merge_ask_hits(
    direct: &mut Vec<koe_engine::context::WorkspaceSearchHit>,
    expanded: Vec<koe_engine::context::WorkspaceSearchHit>,
) -> Vec<koe_engine::context::WorkspaceSearchHit> {
    let mut merged = Vec::with_capacity(direct.len() + expanded.len());
    let mut iter = direct.drain(..);
    if let Some(best_direct) = iter.next() {
        merged.push(best_direct);
    }
    merged.extend(expanded);
    merged.extend(iter);
    merged
}

fn search_workspace_in_memory(
    workspace: &ProductWorkspace,
    scope: &SearchScope,
    query: &str,
    filter: &SearchFilter,
    limit: usize,
    grouped_by_record: bool,
) -> Result<Vec<Evidence>, ProductError> {
    workspace.validate_scope(scope)?;
    if limit == 0 || filter.is_unsatisfiable() {
        return Ok(Vec::new());
    }
    if grouped_by_record && query.trim().is_empty() && filter.normalized_speaker().is_some() {
        let mut matched: Vec<_> = workspace
            .records()
            .values()
            .filter(|r| {
                r.is_live()
                    && filter.matches_record(r.aggregate.created_at_epoch_sec, Some(r.mode.as_str()))
            })
            .filter_map(|r| {
                let seg = r.aggregate.spine.iter().find(|s| filter.matches_speaker(s.speaker.as_deref()))?;
                Some((r.aggregate.created_at_epoch_sec, r.aggregate.recording_id.clone(), seg.id))
            })
            .collect();
        matched.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        return matched
            .into_iter()
            .take(limit)
            .map(|(_, record_id, segment_id)| workspace.resolve_live_source(&SourceRef { record_id, segment_id }))
            .collect();
    }
    let scope_id = match scope {
        SearchScope::All => None,
        SearchScope::Record(id) => Some(id.as_str()),
    };
    let mut index = WorkspaceSearchIndex::default();
    if let Some(id) = scope_id {
        if let Some(record) = workspace.record(id).filter(|r| r.is_live()) {
            index.upsert_spine_with_metadata(
                id,
                &record.title,
                &record.aggregate.spine,
                record.aggregate.created_at_epoch_sec,
                record.mode.as_str(),
            );
        }
    } else {
        for (id, record) in workspace.records() {
            if record.is_live() {
                index.upsert_spine_with_metadata(
                    id,
                    &record.title,
                    &record.aggregate.spine,
                    record.aggregate.created_at_epoch_sec,
                    record.mode.as_str(),
                );
            }
        }
    }
    let fetch_limit = if grouped_by_record { usize::MAX } else { limit };
    let hits = index.search_scoped_filtered(
        scope_id,
        query,
        filter,
        fetch_limit,
        ScoringMode::default(),
    );
    let mut out = Vec::with_capacity(limit.min(hits.len()));
    let mut seen_records = BTreeSet::new();
    for hit in hits {
        if grouped_by_record && !seen_records.insert(hit.record_id.clone()) {
            continue;
        }
        out.push(workspace.resolve_live_source(&SourceRef {
            record_id: hit.record_id,
            segment_id: hit.segment_id,
        })?);
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

impl ProductStore {
    /// Opens an existing SQLite workspace, auto-migrating legacy `product-workspace.json`
    /// with crash-safe backup and parity verification. Corrupt data is never replaced.
    pub fn open(directory: impl AsRef<Path>) -> Result<Self, StoreError> {
        let directory = directory.as_ref();
        let lock = WorkspaceLockGuard::acquire(directory)?;
        let (backend, meta, headers) = migrate::open_or_migrate(directory)?;
        let (has_trashed_records, next_trashed_expiry_ms) = compute_trash_summary(&headers);
        let mut store = Self {
            directory: directory.to_path_buf(),
            voice_notes: backend.load_voice_notes(&headers)?,
            meta,
            headers,
            cache: RefCell::new(RecordLru::default()),
            minutes_summary_cache: RefCell::new(HashMap::new()),
            uncertain_pinned: HashMap::new(),
            last_record_write_count: 0,
            full_hydration_count: AtomicU64::new(0),
            has_trashed_records,
            next_trashed_expiry_ms,
            wal_dir_synced: false,
            uncertain: false,
            backend,
            _lock: lock,
        };
        let pending_ids: Vec<String> = store
            .headers
            .values()
            .filter(|h| h.has_pending_analysis())
            .map(|h| h.id().to_owned())
            .collect();
        if !pending_ids.is_empty() || store.meta.pending_ask().is_some() {
            store.recover_pending_on_open(&pending_ids)?;
        }
        Ok(store)
    }

    fn recover_pending_on_open(&mut self, pending_ids: &[String]) -> Result<(), StoreError> {
        let mut old_records = BTreeMap::new();
        let mut subset = Vec::with_capacity(pending_ids.len());
        for id in pending_ids {
            if let Some(header) = self.headers.get(id) {
                if let Some(arc) = self.load_record_arc(id)? {
                    old_records.insert(id.clone(), Arc::clone(&arc));
                    subset.push((id.clone(), arc, header.record_version()));
                }
            }
        }
        let mut candidate = self.meta.fork_with_records(subset);
        if !candidate.interrupt_pending() {
            return Ok(());
        }
        let (mut candidate_meta, candidate_entries) = candidate.split_records();
        struct UpdatedRecord {
            id: String,
            old: Option<Arc<ProductRecord>>,
            new: Arc<ProductRecord>,
            version: u64,
        }
        let mut updated: Vec<UpdatedRecord> = Vec::new();
        for (id, (new_arc, new_ver)) in candidate_entries {
            let old_ver = self.headers.get(&id).map(RecordHeader::record_version);
            let old_arc = old_records.get(&id).cloned();
            if old_ver == Some(new_ver) {
                continue;
            }
            if old_arc
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &new_arc) || **old == *new_arc)
            {
                continue;
            }
            updated.push(UpdatedRecord {
                id,
                old: old_arc,
                new: new_arc,
                version: new_ver,
            });
        }
        let changes: Vec<RecordChange<'_>> = updated
            .iter()
            .map(|entry| RecordChange {
                id: entry.id.as_str(),
                old: entry.old.as_deref(),
                new: Some((entry.new.as_ref(), entry.version)),
            })
            .collect();
        let notes = self.voice_notes.stage(&changes, None, &self.headers)?;
        let written = self
            .backend
            .commit_changes(&self.meta, &mut candidate_meta, &changes, &notes)?;
        if let Err(error) = self.durability_barrier() {
            self.uncertain = true;
            for entry in updated {
                self.uncertain_pinned.insert(entry.id, entry.old);
            }
            return Err(StoreError::CommitUncertain(error));
        }
        self.voice_notes.apply(notes);
        self.last_record_write_count = written;
        self.meta = candidate_meta;
        let mut minutes_cache = self.minutes_summary_cache.borrow_mut();
        for entry in updated {
            let new_header = RecordHeader::from_record(&entry.new, entry.version);
            self.headers.insert(entry.id.clone(), new_header);
            minutes_cache.remove(&entry.id);
            self.cache.borrow_mut().insert(entry.id, entry.new);
        }
        Ok(())
    }

    /// An uncertain durability barrier requires reopening before further operations.
    #[must_use]
    pub fn requires_reopen(&self) -> bool {
        self.uncertain
    }

    /// Returns the number of full records currently hydrated in the bounded LRU cache.
    #[must_use]
    pub fn hydrated_cache_len(&self) -> usize {
        self.cache.borrow().len()
    }

    /// Returns how many times this store hydrated the full recording corpus from SQLite.
    #[must_use]
    pub fn full_hydration_count(&self) -> u64 {
        self.full_hydration_count.load(Ordering::Relaxed)
    }

    /// Returns how many times derived FTS5 virtual tables were self-healed from authoritative data.
    #[must_use]
    pub fn fts_self_heal_count(&self) -> u64 {
        self.backend.fts_self_heal_count()
    }

    /// Returns how many times idle `FTS5('optimize')` maintenance has completed on this workspace.
    #[must_use]
    pub fn fts_optimize_count(&self) -> u64 {
        self.backend.fts_optimize_count()
    }

    /// Executes low-frequency `FTS5('optimize')` maintenance when accumulated FTS write activity
    /// and cooldown thresholds are met. Safe to call repeatedly from idle retention hooks.
    pub fn maybe_optimize_fts_idle(
        &self,
        now_epoch_sec: u64,
    ) -> Result<FtsOptimizeReceipt, StoreError> {
        if self.uncertain {
            return Err(StoreError::Unavailable);
        }
        self.backend.maybe_optimize_fts_idle(now_epoch_sec)
    }

    /// Returns a zero-copy view of committed scalar, configuration, item, and Ask state.
    #[must_use]
    pub fn state(&self) -> StoreState<'_> {
        StoreState {
            revision: self.meta.revision(),
            ble_auto_connect: self.meta.ble_auto_connect(),
            provider: self.meta.provider_configuration(),
            ask_scope: self.meta.ask_scope(),
            ask_session: self.meta.ask_session(),
            pending_ask: self.meta.pending_ask(),
            has_trashed_records: self.has_trashed_records,
            next_trashed_expiry_ms: self.next_trashed_expiry_ms,
            purged_bean_file_ids: self.meta.purged_bean_file_ids(),
            items: self.meta.items(),
            migrations: self.meta.migrations(),
        }
    }

    /// Returns lightweight committed metadata for one recording without hydrating segments or minutes.
    #[must_use]
    pub fn record_header(&self, id: &str) -> Option<&RecordHeader> {
        self.headers.get(id)
    }

    /// Queries lightweight committed recording headers matching `query` in deterministic identifier order.
    #[must_use]
    pub fn query_headers(&self, query: RecordQuery) -> Vec<&RecordHeader> {
        self.headers
            .values()
            .filter(|header| matches_query(header, query))
            .collect()
    }

    /// Returns one committed recording by identifier, hydrating lazily into the bounded LRU cache.
    #[must_use]
    pub fn record(&self, id: &str) -> Option<Arc<ProductRecord>> {
        self.load_record_arc(id).ok().flatten()
    }

    /// Returns one committed recording by identifier, hydrating lazily into the bounded LRU cache
    /// and surfacing storage or integrity errors instead of collapsing them to `None`.
    pub fn try_record(&self, id: &str) -> Result<Option<Arc<ProductRecord>>, StoreError> {
        self.load_record_arc(id)
    }

    /// Queries committed full recordings matching `query` in deterministic identifier order.
    #[must_use]
    pub fn query_records(&self, query: RecordQuery) -> Vec<Arc<ProductRecord>> {
        let matching_ids: Vec<&str> = self
            .headers
            .values()
            .filter(|h| matches_query(h, query))
            .map(RecordHeader::id)
            .collect();
        if matching_ids.is_empty() {
            return Vec::new();
        }
        if matching_ids.len() <= HYDRATED_RECORD_LRU_CAPACITY {
            return matching_ids
                .into_iter()
                .filter_map(|id| self.record(id))
                .collect();
        }
        let Ok(all_records) = self.load_all_records_counted() else {
            return Vec::new();
        };
        let mut by_id: HashMap<String, Arc<ProductRecord>> = all_records
            .into_iter()
            .map(|r| (r.aggregate.recording_id.clone(), Arc::new(r)))
            .collect();
        if self.uncertain {
            for (id, pinned) in &self.uncertain_pinned {
                match pinned {
                    Some(rec) => {
                        by_id.insert(id.clone(), Arc::clone(rec));
                    }
                    None => {
                        by_id.remove(id);
                    }
                }
            }
        }
        matching_ids
            .into_iter()
            .filter_map(|id| by_id.remove(id))
            .collect()
    }

    /// Returns the first transcript segment of a recording via a single indexed lookup
    /// without hydrating the full record into the LRU cache.
    #[must_use]
    pub fn first_segment(&self, id: &str) -> Option<UtteranceSegment> {
        let header = self.headers.get(id)?;
        if header.segment_count() == 0 {
            return None;
        }
        if self.uncertain {
            if let Some(pinned) = self.uncertain_pinned.get(id) {
                return pinned.as_ref().and_then(|r| r.aggregate.spine.first().cloned());
            }
        }
        if let Some(hit) = self.cache.borrow().peek(id) {
            return hit.aggregate.spine.first().cloned();
        }
        self.backend
            .load_first_segment(id, header.duration_ms())
            .ok()
            .flatten()
    }

    /// Returns lightweight overview and decision count from `record_minutes` without hydrating
    /// transcript segments or evicting entries from the bounded full-record LRU cache.
    #[must_use]
    pub fn minutes_summary(&self, id: &str) -> Option<RecordMinutesSummary> {
        let header = self.headers.get(id)?;
        if !header.has_minutes() {
            return None;
        }
        if self.uncertain {
            if let Some(pinned) = self.uncertain_pinned.get(id) {
                return pinned
                    .as_ref()
                    .and_then(|r| r.aggregate.minutes.as_ref())
                    .map(RecordMinutesSummary::from_minutes);
            }
        }
        if let Some(cached) = self.minutes_summary_cache.borrow().get(id) {
            return cached.clone();
        }
        if let Some(hit) = self.cache.borrow().peek(id) {
            let summary = hit
                .aggregate
                .minutes
                .as_ref()
                .map(RecordMinutesSummary::from_minutes);
            self.minutes_summary_cache
                .borrow_mut()
                .insert(id.to_owned(), summary.clone());
            return summary;
        }
        let Ok(summary) = self.backend.load_minutes_summary(id) else {
            return None;
        };
        self.minutes_summary_cache
            .borrow_mut()
            .insert(id.to_owned(), summary.clone());
        summary
    }

    /// Resolves a live recording utterance source into displayable evidence without hydrating full records.
    pub fn resolve_live_source(&self, source: &SourceRef) -> Result<Evidence, ProductError> {
        let header = self
            .headers
            .get(&source.record_id)
            .ok_or(ProductError::InvalidSource)?;
        header.ensure_live()?;
        if self.uncertain {
            if let Some(pinned) = self.uncertain_pinned.get(&source.record_id) {
                let record = pinned.as_ref().ok_or(ProductError::InvalidSource)?;
                record.ensure_live()?;
                let segment = record
                    .aggregate
                    .spine
                    .get(source.segment_id)
                    .ok_or(ProductError::InvalidSource)?;
                return Ok(Evidence {
                    source: source.clone(),
                    title: record.title.clone(),
                    quote: segment.text.clone(),
                    start_ms: segment.start_ms,
                });
            }
        }
        if let Some(record) = self.cache.borrow().peek(&source.record_id) {
            let segment = record
                .aggregate
                .spine
                .get(source.segment_id)
                .ok_or(ProductError::InvalidSource)?;
            return Ok(Evidence {
                source: source.clone(),
                title: record.title.clone(),
                quote: segment.text.clone(),
                start_ms: segment.start_ms,
            });
        }
        let (quote, start_ms) = self
            .backend
            .load_segment_evidence(&source.record_id, source.segment_id)
            .map_err(|_| ProductError::InvalidPersistedState)?
            .ok_or(ProductError::InvalidSource)?;
        Ok(Evidence {
            source: source.clone(),
            title: header.title().to_owned(),
            quote,
            start_ms,
        })
    }

    /// Number of record rows inserted, updated, or deleted by the last confirmed commit.
    #[must_use]
    pub const fn last_record_write_count(&self) -> usize {
        self.last_record_write_count
    }

    /// Encodes the committed workspace state into the canonical v1 JSON snapshot format.
    pub fn export_json(&self) -> Result<String, StoreError> {
        let workspace = self.materialize_workspace()?;
        let bytes = codec::encode_canonical(&workspace)?;
        String::from_utf8(bytes).map_err(|err| StoreError::InvalidData(err.to_string()))
    }

    /// Searches live recording evidence using the committed SQLite FTS5 index.
    pub fn search(
        &self,
        scope: &SearchScope,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Evidence>, ProductError> {
        self.search_filtered(scope, query, &SearchFilter::default(), limit)
    }

    /// Searches live recording evidence with optional structured metadata filters (`date_from`,
    /// `date_to`, `speaker`, `mode`) pushed down into SQLite or applied identically in memory.
    pub fn search_filtered(
        &self,
        scope: &SearchScope,
        query: &str,
        filter: &SearchFilter,
        limit: usize,
    ) -> Result<Vec<Evidence>, ProductError> {
        self.validate_scope_headers(scope)?;
        if limit == 0 || filter.is_unsatisfiable() {
            return Ok(Vec::new());
        }
        if self.uncertain {
            let workspace = self
                .materialize_workspace()
                .map_err(|_| ProductError::InvalidPersistedState)?;
            return search_workspace_in_memory(&workspace, scope, query, filter, limit, false);
        }
        if let SearchScope::Record(id) = scope {
            let header = self.headers.get(id).ok_or(ProductError::UnknownRecord)?;
            if !filter.matches_record(header.created_at_epoch_sec(), Some(header.mode().as_str())) {
                return Ok(Vec::new());
            }
            let record = self
                .load_record_arc(id)
                .map_err(|_| ProductError::InvalidPersistedState)?
                .ok_or(ProductError::UnknownRecord)?;
            let mut index = WorkspaceSearchIndex::default();
            index.upsert_spine_with_metadata(
                id,
                &record.title,
                &record.aggregate.spine,
                record.aggregate.created_at_epoch_sec,
                record.mode.as_str(),
            );
            return index
                .search_scoped_filtered(Some(id), query, filter, limit, ScoringMode::default())
                .into_iter()
                .map(|hit| {
                    self.resolve_live_source(&SourceRef {
                        record_id: hit.record_id,
                        segment_id: hit.segment_id,
                    })
                })
                .collect();
        }
        let hits = self
            .backend
            .search_hits_filtered(query, filter, limit, &self.voice_notes)
            .map_err(|_| ProductError::InvalidPersistedState)?;
        hits.into_iter()
            .map(|hit| {
                self.resolve_live_source(&SourceRef {
                    record_id: hit.record_id,
                    segment_id: hit.segment_id,
                })
            })
            .collect()
    }

    /// Searches live recordings using the committed SQLite FTS5 index, returning at most one
    /// highest-ranked segment per recording so multi-segment matches cannot crowd out other records.
    pub fn search_records_grouped(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Evidence>, ProductError> {
        self.search_records_grouped_filtered(query, &SearchFilter::default(), limit)
    }

    /// Searches live recordings with optional structured filters, returning at most one highest-ranked
    /// physical segment per voice note or standalone recording.
    pub fn search_records_grouped_filtered(
        &self,
        query: &str,
        filter: &SearchFilter,
        limit: usize,
    ) -> Result<Vec<Evidence>, ProductError> {
        if limit == 0 || filter.is_unsatisfiable() {
            return Ok(Vec::new());
        }
        if self.uncertain {
            let workspace = self
                .materialize_workspace()
                .map_err(|_| ProductError::InvalidPersistedState)?;
            return search_workspace_in_memory(
                &workspace,
                &SearchScope::All,
                query,
                filter,
                limit,
                true,
            );
        }
        let hits = self
            .backend
            .search_hits_grouped_filtered(query, filter, limit, &self.voice_notes)
            .map_err(|_| ProductError::InvalidPersistedState)?;
        hits.into_iter()
            .map(|hit| {
                self.resolve_live_source(&SourceRef {
                    record_id: hit.record_id,
                    segment_id: hit.segment_id,
                })
            })
            .collect()
    }

    /// Starts a durable Ask using the SQLite FTS5 index without hydrating the full corpus.
    /// Local retrieval is completed in the same transaction and returns no provider request.
    pub fn begin_ask(
        &mut self,
        scope: SearchScope,
        question: &str,
        now: u64,
        local: bool,
    ) -> Result<Option<AskRequest>, StoreError> {
        self.begin_ask_filtered(scope, question, &SearchFilter::default(), now, local)
    }

    /// Starts a durable Ask narrowed by optional structured filters (`date_from`, `date_to`,
    /// `speaker`, `mode`) pushed down into SQLite or applied identically to single-record scope.
    pub fn begin_ask_filtered(
        &mut self,
        scope: SearchScope,
        question: &str,
        filter: &SearchFilter,
        now: u64,
        local: bool,
    ) -> Result<Option<AskRequest>, StoreError> {
        if self.uncertain {
            return Err(StoreError::Unavailable);
        }
        self.validate_scope_headers(&scope)?;
        let (mut candidate, request) = match &scope {
            SearchScope::Record(id) => {
                let header = self
                    .headers
                    .get(id)
                    .ok_or(StoreError::Domain(ProductError::UnknownRecord))?;
                let ver = header.record_version();
                let arc = self
                    .load_record_arc(id)?
                    .ok_or(StoreError::Domain(ProductError::UnknownRecord))?;
                if filter.is_empty() {
                    let mut candidate = self.meta.fork_with_records([(id.clone(), arc, ver)]);
                    let request = candidate.begin_ask(scope, question, now)?;
                    (candidate, request)
                } else {
                    let record_matches = !filter.is_unsatisfiable()
                        && filter.matches_record(
                            header.created_at_epoch_sec(),
                            Some(header.mode().as_str()),
                        );
                    let stats = self.ask_scope_stats_filtered(Some(id), filter);
                    let hits = if record_matches {
                        let mut index = WorkspaceSearchIndex::default();
                        index.upsert_spine_with_metadata(
                            id,
                            &arc.title,
                            &arc.aggregate.spine,
                            arc.aggregate.created_at_epoch_sec,
                            arc.mode.as_str(),
                        );
                        let mut direct = index.search_scoped_filtered(
                            Some(id),
                            question,
                            filter,
                            ASK_TOP_K_LIMIT,
                            ScoringMode::default(),
                        );
                        if let Some(expanded_q) = self.meta.followup_query(&scope, question) {
                            let expanded = index.search_scoped_filtered(
                                Some(id),
                                &expanded_q,
                                filter,
                                ASK_TOP_K_LIMIT,
                                ScoringMode::default(),
                            );
                            merge_ask_hits(&mut direct, expanded)
                        } else {
                            direct
                        }
                    } else {
                        Vec::new()
                    };
                    let mut candidate = self.meta.fork_with_records([(id.clone(), arc, ver)]);
                    let filtered_query = SearchQuery::with_filter(question, filter.clone());
                    let request = candidate.begin_ask_with_hits_filtered(
                        scope,
                        &filtered_query,
                        now,
                        stats,
                        |rid| {
                            self.headers.get(rid).is_some_and(|h| {
                                h.is_live()
                                    && filter.matches_record(
                                        h.created_at_epoch_sec(),
                                        Some(h.mode().as_str()),
                                    )
                            })
                        },
                        hits,
                    )?;
                    (candidate, request)
                }
            }
            SearchScope::All => {
                let stats = self.ask_scope_stats_filtered(None, filter);
                let mut direct = self
                    .backend
                    .search_hits_filtered(question, filter, ASK_TOP_K_LIMIT, &self.voice_notes)?;
                let hits = if let Some(expanded_q) = self.meta.followup_query(&scope, question) {
                    let expanded = self.backend.search_hits_filtered(
                        &expanded_q,
                        filter,
                        ASK_TOP_K_LIMIT,
                        &self.voice_notes,
                    )?;
                    merge_ask_hits(&mut direct, expanded)
                } else {
                    direct
                };
                let hit_ids: BTreeSet<String> =
                    hits.iter().map(|hit| hit.record_id.clone()).collect();
                let mut subset = Vec::with_capacity(hit_ids.len());
                for id in hit_ids {
                    if let Some(header) = self.headers.get(&id).filter(|h| h.is_live()) {
                        let ver = header.record_version();
                        if let Some(arc) = self.load_record_arc(&id)? {
                            subset.push((id, arc, ver));
                        }
                    }
                }
                let mut candidate = self.meta.fork_with_records(subset);
                let filtered_query = SearchQuery::with_filter(question, filter.clone());
                let request = candidate.begin_ask_with_hits_filtered(
                    scope,
                    &filtered_query,
                    now,
                    stats,
                    |id| {
                        self.headers.get(id).is_some_and(|h| {
                            h.is_live()
                                && filter.matches_record(
                                    h.created_at_epoch_sec(),
                                    Some(h.mode().as_str()),
                                )
                        })
                    },
                    hits,
                )?;
                (candidate, request)
            }
        };
        let output = if local {
            if let Some(request) = request {
                candidate.complete_retrieval(request.operation)?;
            }
            None
        } else {
            request
        };
        let (mut candidate_meta, _) = candidate.split_records();
        if candidate_meta.revision() != self.meta.revision() || candidate_meta != self.meta {
            let written = self
                .backend
                .commit_changes(&self.meta, &mut candidate_meta, &[], &[])?;
            if let Err(error) = self.durability_barrier() {
                self.uncertain = true;
                return Err(StoreError::CommitUncertain(error));
            }
            self.last_record_write_count = written;
            self.meta = candidate_meta;
        }
        Ok(output)
    }

    /// Executes a single-record domain transaction without cloning or hydrating untouched records.
    pub fn transact_record<T>(
        &mut self,
        record_id: &str,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        if self.uncertain {
            return Err(StoreError::Unavailable);
        }
        let old_header = self.headers.get(record_id);
        let old_ver = old_header.map(RecordHeader::record_version);
        let old_was_trashed = old_header.is_some_and(RecordHeader::is_trashed);
        let old_rec = if old_header.is_some() {
            self.load_record_arc(record_id)?
        } else {
            None
        };
        let mut candidate = if let (Some(arc), Some(ver)) = (&old_rec, old_ver) {
            self.meta
                .fork_with_records([(record_id.to_owned(), Arc::clone(arc), ver)])
        } else {
            self.meta.fork_with_records([])
        };
        let output = change(&mut candidate)?;
        let (mut candidate_meta, mut candidate_entries) = candidate.split_records();
        let new_entry = candidate_entries.remove(record_id);
        if !candidate_entries.is_empty() {
            return Err(StoreError::InvalidData(
                "transact_record may only insert or update the targeted record".into(),
            ));
        }

        let changed_record = match (&old_rec, &new_entry) {
            (None, None) => None,
            (None, Some((new_arc, new_ver))) => Some((new_arc.as_ref(), *new_ver)),
            (Some(old_arc), Some((new_arc, new_ver)))
                if old_ver != Some(*new_ver)
                    && !Arc::ptr_eq(old_arc, new_arc)
                    && **old_arc != **new_arc =>
            {
                Some((new_arc.as_ref(), *new_ver))
            }
            (Some(_), Some(_)) => None,
            (Some(_), None) => {
                return Err(StoreError::InvalidData(
                    "transact_record may only insert or update the targeted record".into(),
                ));
            }
        };
        let record_changed = changed_record.is_some();
        let meta_changed =
            candidate_meta.revision() != self.meta.revision() || candidate_meta != self.meta;
        if !meta_changed && !record_changed {
            return Ok(output);
        }

        let changes_storage = changed_record.map(|(new_rec, new_ver)| RecordChange {
            id: record_id,
            old: old_rec.as_deref(),
            new: Some((new_rec, new_ver)),
        });
        let changes = changes_storage.as_slice();
        let notes = self.voice_notes.stage(changes, None, &self.headers)?;
        let written = self
            .backend
            .commit_changes(&self.meta, &mut candidate_meta, changes, &notes)?;
        if let Err(error) = self.durability_barrier() {
            self.uncertain = true;
            if record_changed {
                self.uncertain_pinned
                    .insert(record_id.to_owned(), old_rec);
            }
            return Err(StoreError::CommitUncertain(error));
        }
        self.voice_notes.apply(notes);

        self.last_record_write_count = written;
        self.meta = candidate_meta;
        if record_changed {
            if let Some((new_arc, new_ver)) = new_entry {
                let new_header = RecordHeader::from_record(&new_arc, new_ver);
                let new_is_trashed = new_header.is_trashed();
                self.headers.insert(record_id.to_owned(), new_header);
                self.minutes_summary_cache.borrow_mut().remove(record_id);
                self.cache
                    .borrow_mut()
                    .insert(record_id.to_owned(), new_arc);
                if old_was_trashed || new_is_trashed {
                    (self.has_trashed_records, self.next_trashed_expiry_ms) =
                        compute_trash_summary(&self.headers);
                }
            }
        }
        Ok(output)
    }

    /// Executes a metadata- or item-only domain transaction in O(1) without hydrating any records.
    pub fn transact_meta_and_items<T>(
        &mut self,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        if self.uncertain {
            return Err(StoreError::Unavailable);
        }
        let mut candidate = self.meta.fork_with_records([]);
        let output = change(&mut candidate)?;
        let (mut candidate_meta, candidate_entries) = candidate.split_records();
        if !candidate_entries.is_empty() {
            return Err(StoreError::InvalidData(
                "transact_meta_and_items may not insert or mutate records".into(),
            ));
        }
        if candidate_meta.revision() == self.meta.revision() && candidate_meta == self.meta {
            return Ok(output);
        }
        let written = self
            .backend
            .commit_changes(&self.meta, &mut candidate_meta, &[], &[])?;
        if let Err(error) = self.durability_barrier() {
            self.uncertain = true;
            return Err(StoreError::CommitUncertain(error));
        }
        self.last_record_write_count = written;
        self.meta = candidate_meta;
        Ok(output)
    }

    /// Executes an item transaction while hydrating at most one live source record for validation.
    pub fn transact_item<T>(
        &mut self,
        item_id: &str,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        let live_record_id = self.meta.items().get(item_id).and_then(|item| {
            item.sources.iter().find_map(|source| {
                self.headers
                    .get(&source.record_id)
                    .filter(|header| header.is_live())
                    .map(|_| source.record_id.clone())
            })
        });
        match live_record_id {
            Some(record_id) => self.transact_record(&record_id, change),
            None => self.transact_meta_and_items(change),
        }
    }

    /// Completes a pending Ask by hydrating only the records cited by its scope and evidence.
    pub fn complete_ask(&mut self, operation: u64, answer: &str) -> Result<(), StoreError> {
        let mut target_ids = Vec::new();
        if let Some(request) = self
            .meta
            .pending_ask()
            .filter(|req| req.operation == operation)
        {
            if let SearchScope::Record(id) = &request.scope {
                target_ids.push(id.clone());
            }
            for evidence in &request.evidence {
                target_ids.push(evidence.source.record_id.clone());
            }
        }
        if target_ids.is_empty() {
            self.transact_meta_and_items(|w| w.complete_ask(operation, answer))
        } else {
            self.transact_records(&target_ids, |w| w.complete_ask(operation, answer))
        }
    }

    /// Executes a targeted multi-record domain transaction in O(K) without hydrating untouched records.
    pub fn transact_records<T, S: AsRef<str>>(
        &mut self,
        record_ids: &[S],
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        self.transact_records_inner(record_ids, None, None, change)
    }

    /// Commits a complete ordered membership and its targeted records in one transaction.
    pub fn transact_voice_note<T, S: AsRef<str>>(
        &mut self,
        record_ids: &[S],
        note: VoiceNoteMembers,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        self.transact_records_inner(record_ids, Some(note), None, change)
    }

    /// Explicit membership only. Legacy and ordinary standalone records return none.
    #[must_use]
    pub fn voice_note_for_record(&self, record_id: &str) -> Option<&VoiceNoteMembers> {
        self.voice_notes.for_record(record_id)
    }

    /// Finds a persisted source batch without loading transcripts or editions.
    #[must_use]
    pub fn voice_note_for_batch(&self, batch_id: &str) -> Option<&VoiceNoteMembers> {
        self.voice_notes.for_batch(batch_id)
    }

    fn transact_records_inner<T, S: AsRef<str>>(
        &mut self,
        record_ids: &[S],
        note: Option<VoiceNoteMembers>,
        publication: Option<sqlite::voice_edition::Publication>,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        if self.uncertain {
            return Err(StoreError::Unavailable);
        }
        let target_ids: BTreeSet<String> = record_ids
            .iter()
            .map(|id| id.as_ref().to_owned())
            .collect();
        let mut old_records = BTreeMap::new();
        let mut subset = Vec::with_capacity(target_ids.len());
        for id in &target_ids {
            if let Some(header) = self.headers.get(id) {
                let ver = header.record_version();
                if let Some(arc) = self.load_record_arc(id)? {
                    old_records.insert(id.clone(), (Arc::clone(&arc), ver));
                    subset.push((id.clone(), arc, ver));
                }
            }
        }
        let mut candidate = self.meta.fork_with_records(subset);
        let output = change(&mut candidate)?;
        let (mut candidate_meta, candidate_entries) = candidate.split_records();
        if candidate_entries
            .keys()
            .any(|id| !target_ids.contains(id))
        {
            return Err(StoreError::InvalidData(
                "transact_records may only mutate targeted records".into(),
            ));
        }

        let mut deleted: Vec<(String, Arc<ProductRecord>)> = Vec::new();
        for (id, (old_arc, _)) in &old_records {
            if !candidate_entries.contains_key(id) {
                deleted.push((id.clone(), Arc::clone(old_arc)));
            }
        }
        struct UpsertedRecord {
            id: String,
            old: Option<Arc<ProductRecord>>,
            new: Arc<ProductRecord>,
            version: u64,
        }
        let mut upserted: Vec<UpsertedRecord> = Vec::new();
        for (id, (new_arc, new_ver)) in candidate_entries {
            match old_records.get(&id) {
                None => upserted.push(UpsertedRecord {
                    id,
                    old: None,
                    new: new_arc,
                    version: new_ver,
                }),
                Some((old_arc, old_ver))
                    if *old_ver != new_ver
                        && !Arc::ptr_eq(old_arc, &new_arc)
                        && **old_arc != *new_arc =>
                {
                    upserted.push(UpsertedRecord {
                        id,
                        old: Some(Arc::clone(old_arc)),
                        new: new_arc,
                        version: new_ver,
                    });
                }
                Some(_) => {}
            }
        }

        let meta_changed =
            candidate_meta.revision() != self.meta.revision() || candidate_meta != self.meta;
        if !meta_changed
            && deleted.is_empty()
            && upserted.is_empty()
            && note.is_none()
            && publication.is_none()
        {
            return Ok(output);
        }

        let mut changes = Vec::with_capacity(deleted.len() + upserted.len());
        for (id, old_arc) in &deleted {
            changes.push(RecordChange {
                id: id.as_str(),
                old: Some(old_arc.as_ref()),
                new: None,
            });
        }
        for entry in &upserted {
            changes.push(RecordChange {
                id: entry.id.as_str(),
                old: entry.old.as_deref(),
                new: Some((entry.new.as_ref(), entry.version)),
            });
        }
        let notes = self.voice_notes.stage(&changes, note, &self.headers)?;
        let written = self.backend.commit_with_publication(
            &self.meta,
            &mut candidate_meta,
            &changes,
            &notes,
            publication,
        )?;
        if let Err(error) = self.durability_barrier() {
            self.uncertain = true;
            for (id, old_arc) in deleted {
                self.uncertain_pinned.insert(id, Some(old_arc));
            }
            for entry in upserted {
                self.uncertain_pinned.insert(entry.id, entry.old);
            }
            return Err(StoreError::CommitUncertain(error));
        }
        self.voice_notes.apply(notes);

        self.last_record_write_count = written;
        self.meta = candidate_meta;
        let mut trash_summary_dirty = false;
        if !deleted.is_empty() || !upserted.is_empty() {
            let mut cache = self.cache.borrow_mut();
            let mut minutes_cache = self.minutes_summary_cache.borrow_mut();
            for (id, _) in deleted {
                if self.headers.remove(&id).is_some_and(|h| h.is_trashed()) {
                    trash_summary_dirty = true;
                }
                cache.remove(&id);
                minutes_cache.remove(&id);
            }
            for entry in upserted {
                let old_was_trashed = self
                    .headers
                    .get(&entry.id)
                    .is_some_and(RecordHeader::is_trashed);
                let new_header = RecordHeader::from_record(&entry.new, entry.version);
                let new_is_trashed = new_header.is_trashed();
                if old_was_trashed || new_is_trashed {
                    trash_summary_dirty = true;
                }
                self.headers.insert(entry.id.clone(), new_header);
                minutes_cache.remove(&entry.id);
                cache.insert(entry.id, entry.new);
            }
        }
        if trash_summary_dirty {
            (self.has_trashed_records, self.next_trashed_expiry_ms) =
                compute_trash_summary(&self.headers);
        }
        Ok(output)
    }

    /// Executes a purge transaction over `target_ids`, automatically hydrating one surviving
    /// sibling per affected Bean `file_id` so hardware tombstones match full-workspace semantics.
    pub fn transact_purge<T, S: AsRef<str>>(
        &mut self,
        target_ids: &[S],
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        let purging_set: BTreeSet<&str> = target_ids.iter().map(AsRef::as_ref).collect();
        if purging_set.is_empty() {
            return self.transact_meta_and_items(change);
        }
        let mut needed_bean_file_ids = BTreeSet::new();
        for id in &purging_set {
            if let Some(header) = self.headers.get(*id) {
                if header.origin() == RecordOrigin::Bean && header.file_id() > 0 {
                    needed_bean_file_ids.insert(header.file_id());
                }
            }
        }
        let mut scope_ids: Vec<String> = purging_set.iter().map(|id| (*id).to_owned()).collect();
        if !needed_bean_file_ids.is_empty() {
            for (id, header) in &self.headers {
                if !purging_set.contains(id.as_str())
                    && header.origin() == RecordOrigin::Bean
                    && needed_bean_file_ids.remove(&header.file_id())
                {
                    scope_ids.push(id.clone());
                    if needed_bean_file_ids.is_empty() {
                        break;
                    }
                }
            }
        }
        self.transact_records(&scope_ids, change)
    }

    /// Validates a workspace-wide candidate, commits it atomically, then exposes the new state and result.
    #[cfg(any(test, feature = "test-support"))]
    pub fn transact<T>(
        &mut self,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        if self.uncertain {
            return Err(StoreError::Unavailable);
        }
        let previous = self.materialize_workspace()?;
        let mut candidate = previous.clone();
        let output = change(&mut candidate)?;
        if candidate.revision() == previous.revision() && candidate == previous {
            return Ok(output);
        }
        self.commit_full(&previous, candidate)?;
        Ok(output)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn commit_full(
        &mut self,
        previous: &ProductWorkspace,
        candidate: ProductWorkspace,
    ) -> Result<(), StoreError> {
        let mut deleted_ids = Vec::new();
        for id in previous.records().keys() {
            if candidate.record_version(id).is_none() {
                deleted_ids.push(id.clone());
            }
        }
        let mut upserted_ids = Vec::new();
        for (id, new_rec) in candidate.records() {
            if previous.record_version(id) == candidate.record_version(id) {
                continue;
            }
            if previous.record(id).is_some_and(|old| old == new_rec) {
                continue;
            }
            upserted_ids.push(id.clone());
        }

        let (mut candidate_meta, mut candidate_entries) = candidate.split_records();
        let mut changes = Vec::with_capacity(deleted_ids.len() + upserted_ids.len());
        for id in &deleted_ids {
            changes.push(RecordChange {
                id: id.as_str(),
                old: previous.record(id),
                new: None,
            });
        }
        for id in &upserted_ids {
            let (new_rec, version) = candidate_entries
                .get(id)
                .ok_or_else(|| StoreError::InvalidData("missing candidate record".into()))?;
            changes.push(RecordChange {
                id: id.as_str(),
                old: previous.record(id),
                new: Some((new_rec, *version)),
            });
        }

        let notes = self.voice_notes.stage(&changes, None, &self.headers)?;
        let written = self
            .backend
            .commit_changes(previous, &mut candidate_meta, &changes, &notes)?;
        if let Err(error) = self.durability_barrier() {
            self.uncertain = true;
            for id in deleted_ids.into_iter().chain(upserted_ids) {
                self.uncertain_pinned
                    .insert(id.clone(), previous.records().get_arc(&id));
            }
            return Err(StoreError::CommitUncertain(error));
        }
        self.voice_notes.apply(notes);

        self.last_record_write_count = written;
        self.meta = candidate_meta;
        {
            let mut cache = self.cache.borrow_mut();
            let mut minutes_cache = self.minutes_summary_cache.borrow_mut();
            for id in deleted_ids {
                self.headers.remove(&id);
                cache.remove(&id);
                minutes_cache.remove(&id);
            }
            for id in upserted_ids {
                if let Some((new_arc, new_ver)) = candidate_entries.remove(&id) {
                    let header = RecordHeader::from_record(&new_arc, new_ver);
                    self.headers.insert(id.clone(), header);
                    minutes_cache.remove(&id);
                    cache.insert(id, new_arc);
                }
            }
        }
        (self.has_trashed_records, self.next_trashed_expiry_ms) =
            compute_trash_summary(&self.headers);
        Ok(())
    }

    fn durability_barrier(&mut self) -> io::Result<()> {
        if !self.wal_dir_synced {
            fs::File::open(&self.directory)
                .and_then(|directory| directory.sync_all())
                .and_then(|()| {
                    self.wal_dir_synced = true;
                    check(FsFaultPoint::StoreDirSync)
                })
        } else {
            check(FsFaultPoint::StoreDirSync)
        }
    }

    fn validate_scope_headers(&self, scope: &SearchScope) -> Result<(), ProductError> {
        if let SearchScope::Record(id) = scope {
            let header = self.headers.get(id).ok_or(ProductError::UnknownRecord)?;
            header.ensure_live()?;
        }
        Ok(())
    }

    fn ask_scope_stats_filtered(&self, record_id: Option<&str>, filter: &SearchFilter) -> AskScope {
        let mut with_text = 0usize;
        let mut without_text = 0usize;
        let mut processing = 0usize;
        for header in self.headers.values().filter(|h| {
            h.is_live()
                && record_id.is_none_or(|wanted| h.id() == wanted)
                && filter.matches_record(h.created_at_epoch_sec(), Some(h.mode().as_str()))
        }) {
            if header.segment_count() > 0 {
                with_text += 1;
            } else {
                without_text += 1;
                if header.is_analysis_pending() {
                    processing += 1;
                }
            }
        }
        AskScope {
            with_text,
            without_text,
            processing,
        }
    }

    fn load_record_arc(&self, id: &str) -> Result<Option<Arc<ProductRecord>>, StoreError> {
        if self.uncertain {
            if let Some(pinned) = self.uncertain_pinned.get(id) {
                return Ok(pinned.clone());
            }
        }
        if !self.headers.contains_key(id) {
            return Ok(None);
        }
        if let Some(hit) = self.cache.borrow_mut().get(id) {
            return Ok(Some(hit));
        }
        let Some(record) = self.backend.load_single_record(id)? else {
            return Ok(None);
        };
        let arc = Arc::new(record);
        self.cache.borrow_mut().insert(id.to_owned(), Arc::clone(&arc));
        Ok(Some(arc))
    }

    fn load_all_records_counted(&self) -> Result<Vec<ProductRecord>, StoreError> {
        self.full_hydration_count.fetch_add(1, Ordering::Relaxed);
        self.backend.load_all_records()
    }

    fn materialize_workspace(&self) -> Result<ProductWorkspace, StoreError> {
        if self.headers.is_empty() {
            return Ok(self.meta.clone());
        }
        let mut subset = Vec::with_capacity(self.headers.len());
        let mut missing = Vec::new();
        {
            let cache = self.cache.borrow();
            for (id, header) in &self.headers {
                if self.uncertain {
                    if let Some(pinned) = self.uncertain_pinned.get(id) {
                        if let Some(arc) = pinned {
                            subset.push((id.clone(), Arc::clone(arc), header.record_version()));
                        }
                        continue;
                    }
                }
                if let Some(hit) = cache.peek(id) {
                    subset.push((id.clone(), hit, header.record_version()));
                } else {
                    missing.push(id.as_str());
                }
            }
        }
        if !missing.is_empty() {
            if missing.len() <= 8 {
                for id in missing {
                    if let Some(header) = self.headers.get(id) {
                        if let Some(rec) = self.backend.load_single_record(id)? {
                            subset.push((id.to_owned(), Arc::new(rec), header.record_version()));
                        }
                    }
                }
            } else {
                let mut loaded: HashMap<String, Arc<ProductRecord>> = self
                    .load_all_records_counted()?
                    .into_iter()
                    .map(|r| (r.aggregate.recording_id.clone(), Arc::new(r)))
                    .collect();
                for id in missing {
                    if let (Some(header), Some(arc)) = (self.headers.get(id), loaded.remove(id)) {
                        subset.push((id.to_owned(), arc, header.record_version()));
                    }
                }
            }
        }
        Ok(self.meta.fork_with_records(subset))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use koe_engine::product::RecordOrigin;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let path = std::env::temp_dir().join(format!(
                "koe-store-unit-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn seed_pair(store: &mut ProductStore) {
        store
            .transact(|w| {
                for (id, text) in [("a", "alpha decision"), ("b", "beta report")] {
                    w.insert_record(
                        id.into(),
                        id.into(),
                        RecordOrigin::Note,
                        0,
                        1_800_000_000,
                        0,
                    )?;
                    w.append_transcript(id, text, 0, 1000, "manual")?;
                }
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn workspace_transaction_shares_untouched_records_and_preserves_snapshots() {
        let dir = TempDir::new();
        let mut store = ProductStore::open(&dir.0).unwrap();
        seed_pair(&mut store);
        let before_a = store.record("a").unwrap();
        let before_b = store.record("b").unwrap();
        let a_version = store.record_header("a").unwrap().record_version();
        let b_version = store.record_header("b").unwrap().record_version();

        store.transact(|_| Ok(())).unwrap();
        assert!(Arc::ptr_eq(&before_a, &store.record("a").unwrap()));
        store.transact_record("a", |w| w.rename_record("a", "a")).unwrap();
        assert_eq!(
            store.record_header("a").unwrap().record_version(),
            a_version
        );
        assert!(Arc::ptr_eq(&before_a, &store.record("a").unwrap()));

        store
            .transact_record("a", |w| w.rename_record("a", "renamed"))
            .unwrap();
        let after_a = store.record("a").unwrap();
        let after_b = store.record("b").unwrap();
        assert!(Arc::ptr_eq(&before_b, &after_b));
        assert!(!Arc::ptr_eq(&before_a, &after_a));
        assert_eq!(before_a.title, "a");
        assert_eq!(after_a.title, "renamed");
        assert_ne!(
            store.record_header("a").unwrap().record_version(),
            a_version
        );
        assert_eq!(
            store.record_header("b").unwrap().record_version(),
            b_version
        );

        drop(store);
        let reopened = ProductStore::open(&dir.0).unwrap();
        assert_eq!(reopened.hydrated_cache_len(), 0);
        assert_eq!(reopened.record_header("a").unwrap().title(), "renamed");
        assert_eq!(reopened.hydrated_cache_len(), 0);
        assert_eq!(reopened.record("a").unwrap().title, "renamed");
        assert_eq!(reopened.hydrated_cache_len(), 1);
    }

    #[test]
    #[ignore = "release benchmark: 3000 records x 100 segments, writes a large disposable workspace"]
    fn wave_b1_workspace_benchmark() {
        use std::hint::black_box;
        use std::time::Instant;

        let dir = TempDir::new();
        let mut store = ProductStore::open(&dir.0).unwrap();
        store
            .transact(|w| {
                for i in 0..3000 {
                    let id = format!("record-{i:04}");
                    w.insert_record(
                        id.clone(),
                        id.clone(),
                        RecordOrigin::Note,
                        0,
                        1_800_000_000,
                        100_000,
                    )?;
                    for j in 0..100 {
                        w.append_transcript(
                            &id,
                            &format!(
                                "Record {i} segment {j}: meeting transcript and decision evidence"
                            ),
                            j * 1000,
                            (j + 1) * 1000,
                            "manual",
                        )?;
                    }
                }
                Ok(())
            })
            .unwrap();
        let all = store.query_headers(RecordQuery::All);
        assert_eq!(all.len(), 3000);
        assert_eq!(
            all.iter().map(|r| r.segment_count()).sum::<usize>(),
            300_000
        );

        fn measure(case: &str, iterations: usize, mut action: impl FnMut(usize)) {
            let mut samples = Vec::with_capacity(iterations);
            for i in 0..iterations {
                let start = Instant::now();
                action(i);
                samples.push(start.elapsed().as_secs_f64() * 1000.0);
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "{case} n={iterations} p50_ms={:.3} p95_ms={:.3} samples_ms={samples:?}",
                samples[(iterations * 50).div_ceil(100) - 1],
                samples[(iterations * 95).div_ceil(100) - 1]
            );
        }

        measure("store_rename_single_record", 30, |i| {
            store
                .transact_record("record-1500", |w| {
                    w.rename_record("record-1500", &format!("disk {i}"))
                })
                .unwrap();
        });
        let revision = store.state().revision;
        measure("store_noop_single_record", 30, |_| {
            black_box(&mut store)
                .transact_record("record-1500", |_| Ok(()))
                .unwrap();
        });
        assert_eq!(store.state().revision, revision);
    }

    #[test]
    fn structured_filter_pushdown_covers_date_speaker_mode_ask_title_and_uncertain_fallback() {
        use koe_client_base::fault_injection::arm_fs_fault;
        use koe_engine::domain::SegmentId;
        use koe_engine::product::RecordMode;

        let dir = TempDir::new();
        let mut store = ProductStore::open(&dir.0).unwrap();
        store
            .transact(|w| {
                w.insert_record("r-meet-early".into(), "星辰架构评审".into(), RecordOrigin::Microphone, 0, 1_700_000_000, 20_000)?;
                w.set_record_mode("r-meet-early", RecordMode::Meeting)?;
                let m1 = w.append_transcript("r-meet-early", "量子网关预算确认通过", 0, 3_000, "qwen")?;
                w.set_segment_speaker(&SourceRef { record_id: "r-meet-early".into(), segment_id: m1 }, Some("Alice"))?;
                let m2 = w.append_transcript("r-meet-early", "普通跟进说明无关键词", 3_000, 6_000, "qwen")?;
                w.set_segment_speaker(&SourceRef { record_id: "r-meet-early".into(), segment_id: m2 }, Some("Bob"))?;

                w.insert_record("r-quick-mid".into(), "日常随记".into(), RecordOrigin::Note, 0, 1_710_000_000, 20_000)?;
                w.set_record_mode("r-quick-mid", RecordMode::QuickNote)?;
                let q1 = w.append_transcript("r-quick-mid", "量子网关预算二次核对", 0, 3_000, "qwen")?;
                w.set_segment_speaker(&SourceRef { record_id: "r-quick-mid".into(), segment_id: q1 }, Some("Alice"))?;

                w.insert_record("r-allday-late".into(), "全天记录".into(), RecordOrigin::Bean, 0, 1_720_000_000, 20_000)?;
                w.set_record_mode("r-allday-late", RecordMode::AllDay)?;
                let a1 = w.append_transcript("r-allday-late", "Alice之前说量子网关预算需要复查", 0, 3_000, "qwen")?;
                w.set_segment_speaker(&SourceRef { record_id: "r-allday-late".into(), segment_id: a1 }, Some("Carol"))?;

                for i in 0..300u64 {
                    let id = format!("r-bulk-{i:03}");
                    w.insert_record(id.clone(), format!("批量会议 {i}"), RecordOrigin::Microphone, 0, 1_730_000_000 + i * 60, 10_000)?;
                    w.set_record_mode(&id, RecordMode::Meeting)?;
                    let seg = w.append_transcript(&id, "常规例会量子网关同步", 0, 2_000, "qwen")?;
                    w.set_segment_speaker(&SourceRef { record_id: id, segment_id: seg }, Some("Dave"))?;
                }
                Ok(())
            })
            .unwrap();

        let mode_and_speaker = SearchFilter { mode: Some("meeting".into()), speaker: Some("alice".into()), ..SearchFilter::default() };
        let hits = store.search_filtered(&SearchScope::All, "量子网关", &mode_and_speaker, 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source.record_id, "r-meet-early");
        assert_eq!(hits[0].source.segment_id, SegmentId::new(1).unwrap());

        let spk_ids: BTreeSet<String> = store
            .search_filtered(&SearchScope::All, "量子网关", &SearchFilter { speaker: Some("Alice".into()), ..SearchFilter::default() }, 10)
            .unwrap()
            .into_iter()
            .map(|h| h.source.record_id)
            .collect();
        assert_eq!(spk_ids, BTreeSet::from(["r-meet-early".to_string(), "r-quick-mid".to_string()]));

        let date_hits = store
            .search_records_grouped_filtered("量子网关", &SearchFilter { date_from: Some(1_705_000_000), date_to: Some(1_715_000_000), ..SearchFilter::default() }, 10)
            .unwrap();
        assert_eq!(date_hits.len(), 1);
        assert_eq!(date_hits[0].source.record_id, "r-quick-mid");

        let title_hits = store
            .search_filtered(&SearchScope::All, "星辰架构评审", &SearchFilter { speaker: Some("Bob".into()), ..SearchFilter::default() }, 10)
            .unwrap();
        assert_eq!(title_hits.len(), 1);
        assert_eq!(title_hits[0].source.record_id, "r-meet-early");
        assert_eq!(title_hits[0].source.segment_id, SegmentId::new(2).unwrap());
        assert!(store.search_filtered(&SearchScope::All, "星辰架构评审", &SearchFilter { speaker: Some("Carol".into()), ..SearchFilter::default() }, 10).unwrap().is_empty());

        let broad_hits = store
            .search_filtered(&SearchScope::All, "量子网关", &SearchFilter { mode: Some("meeting".into()), speaker: Some("Dave".into()), date_from: Some(1_730_000_000), date_to: Some(1_740_000_000) }, 10)
            .unwrap();
        assert_eq!(broad_hits.len(), 10);
        assert!(broad_hits.iter().all(|h| h.source.record_id.starts_with("r-bulk-")));
        assert!(store.search_filtered(&SearchScope::Record("r-meet-early".into()), "量子网关", &SearchFilter { mode: Some("quick_note".into()), ..SearchFilter::default() }, 10).unwrap().is_empty());

        let ask_req = store
            .begin_ask_filtered(
                SearchScope::All,
                "量子网关预算怎么样了？",
                &SearchFilter { date_from: Some(1_705_000_000), date_to: Some(1_715_000_000), speaker: Some("Alice".into()), mode: Some("quick_note".into()) },
                1_750_000_000,
                false,
            )
            .unwrap()
            .unwrap();
        assert!(ask_req.source_text.contains("量子网关预算二次核对"));
        assert!(!ask_req.source_text.contains("预算确认通过"));
        store.complete_ask(ask_req.operation, "已完成二次核对 [S1]。").unwrap();
        assert!(store.begin_ask_filtered(SearchScope::Record("r-meet-early".into()), "量子网关预算", &SearchFilter { mode: Some("all_day".into()), ..SearchFilter::default() }, 1_750_000_010, false).unwrap().is_none());

        let _fault = arm_fs_fault(FsFaultPoint::StoreDirSync, 0, "uncertain filtered search");
        assert!(matches!(store.transact_record("r-quick-mid", |w| w.rename_record("r-quick-mid", "未确认标题")), Err(StoreError::CommitUncertain(_))));
        drop(_fault);
        let uncertain_hits = store.search_filtered(&SearchScope::All, "量子网关", &mode_and_speaker, 10).unwrap();
        assert_eq!(uncertain_hits.len(), 1);
        assert_eq!(uncertain_hits[0].source.record_id, "r-meet-early");
    }

    #[test]
    fn idle_fts_optimize_respects_threshold_cooldown_idempotency_and_integrity() {
        let dir = TempDir::new();
        let mut store = ProductStore::open(&dir.0).unwrap();
        let t0 = 1_800_000_000u64;
        assert_eq!(store.fts_optimize_count(), 0);
        assert!(!store.maybe_optimize_fts_idle(t0).unwrap().optimized);

        store
            .transact(|w| {
                w.insert_record("opt-seed".into(), "opt-seed".into(), RecordOrigin::Note, 0, t0, 100_000)?;
                for i in 0..10u64 {
                    w.append_transcript("opt-seed", &format!("小批量写入 {i}"), i * 100, i * 100 + 50, "manual")?;
                }
                Ok(())
            })
            .unwrap();
        let below = store.maybe_optimize_fts_idle(t0).unwrap();
        assert!(!below.optimized && below.pending_writes_before < FTS_OPTIMIZE_WRITE_THRESHOLD);

        store
            .transact(|w| {
                for i in 10..150u64 {
                    w.append_transcript("opt-seed", &format!("增量写入第{i}段 量子检索优化验证"), i * 100, i * 100 + 50, "manual")?;
                }
                Ok(())
            })
            .unwrap();
        assert!(!store.maybe_optimize_fts_idle(0).unwrap().optimized);
        let first_opt = store.maybe_optimize_fts_idle(t0).unwrap();
        assert!(first_opt.optimized && first_opt.pending_writes_before >= FTS_OPTIMIZE_WRITE_THRESHOLD && first_opt.optimize_count == 1);
        let repeat = store.maybe_optimize_fts_idle(t0 + 60).unwrap();
        assert!(!repeat.optimized && repeat.pending_writes_before == 0 && repeat.optimize_count == 1);

        store
            .transact(|w| {
                for i in 150..300u64 {
                    w.append_transcript("opt-seed", &format!("冷却期内写入第{i}段 量子检索"), i * 100, i * 100 + 50, "manual")?;
                }
                Ok(())
            })
            .unwrap();
        assert!(!store.maybe_optimize_fts_idle(t0 + FTS_OPTIMIZE_COOLDOWN_SEC - 1).unwrap().optimized);
        let second_opt = store.maybe_optimize_fts_idle(t0 + FTS_OPTIMIZE_COOLDOWN_SEC).unwrap();
        assert!(second_opt.optimized && second_opt.optimize_count == 2);
        drop(store);

        let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute_batch(
            "INSERT INTO record_search_fts(record_search_fts) VALUES('integrity-check');
             INSERT INTO record_title_fts(record_title_fts) VALUES('integrity-check');",
        )
        .unwrap();
        drop(conn);

        let reopened = ProductStore::open(&dir.0).unwrap();
        assert_eq!(reopened.fts_optimize_count(), 2);
        assert!(!reopened.search(&SearchScope::All, "量子检索优化验证", 10).unwrap().is_empty());
        drop(reopened);

        let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute("DROP TABLE fts_maintenance_meta", []).unwrap();
        drop(conn);
        let mut legacy = ProductStore::open(&dir.0).unwrap();
        assert_eq!(legacy.fts_optimize_count(), 0);
        assert!(!legacy.maybe_optimize_fts_idle(t0 + 100_000).unwrap().optimized);
        legacy
            .transact(|w| {
                for i in 300..440u64 {
                    w.append_transcript("opt-seed", &format!("遗留升级第{i}段"), i * 100, i * 100 + 50, "manual")?;
                }
                Ok(())
            })
            .unwrap();
        let upgraded = legacy.maybe_optimize_fts_idle(t0 + 100_000).unwrap();
        assert!(upgraded.optimized && upgraded.optimize_count == 1);
    }

    #[test]
    fn begin_ask_filtered_blocks_neighbor_speaker_leak_and_matches_colon_and_mode_case_parity() {
        let dir = TempDir::new();
        let mut store = ProductStore::open(&dir.0).unwrap();
        let t0 = 1_760_000_000u64;
        store
            .transact(|w| {
                w.insert_record("rec-ask".into(), "评审会".into(), RecordOrigin::Microphone, 0, t0, 30_000)?;
                w.set_record_mode("rec-ask", koe_engine::product::RecordMode::Meeting)?;
                let s1 = w.append_transcript("rec-ask", "星河预算最终评审通过", 0, 2_000, "qwen")?;
                let s2 = w.append_transcript("rec-ask", "私密报价细节不要外传给客户", 2_000, 4_000, "qwen")?;
                let s3 = w.append_transcript("rec-ask", "星河预算执行节奏下周一启动", 4_000, 6_000, "qwen")?;
                w.set_segment_speaker(&SourceRef { record_id: "rec-ask".into(), segment_id: s1 }, Some("Alice"))?;
                w.set_segment_speaker(&SourceRef { record_id: "rec-ask".into(), segment_id: s2 }, Some("Bob"))?;
                w.set_segment_speaker(&SourceRef { record_id: "rec-ask".into(), segment_id: s3 }, Some("Alice"))?;
                Ok(())
            })
            .unwrap();

        let alice_filter = SearchFilter {
            speaker: Some("Alice".into()),
            ..SearchFilter::default()
        };
        for scope in [SearchScope::All, SearchScope::Record("rec-ask".into())] {
            let req = store
                .begin_ask_filtered(scope, "星河预算怎么安排", &alice_filter, t0 + 100, false)
                .unwrap()
                .expect("Alice ask should produce request");
            assert!(
                !req.source_text.contains("Bob") && !req.source_text.contains("私密报价"),
                "repro 5: neighbor expansion leaked Bob segment: {}",
                req.source_text
            );
            assert!(
                req.evidence.iter().all(|e| e.source.segment_id != koe_engine::domain::SegmentId::new(2).unwrap()),
                "repro 5: Bob S2 leaked into ask evidence: {:?}",
                req.evidence
            );
            store
                .transact(|w| w.fail_ask(req.operation, "reset for next scope"))
                .unwrap();
        }
        drop(store);

        let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute(
            "UPDATE record_segments SET speaker = 'Alice：' WHERE record_id = 'rec-ask' AND segment_id = 1",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE record_segments SET speaker = 'Alice:' WHERE record_id = 'rec-ask' AND segment_id = 3",
            [],
        )
        .unwrap();
        drop(conn);

        let store = ProductStore::open(&dir.0).unwrap();
        let colon_all = store
            .search_filtered(&SearchScope::All, "星河预算", &alice_filter, 10)
            .unwrap();
        let colon_rec = store
            .search_filtered(&SearchScope::Record("rec-ask".into()), "星河预算", &alice_filter, 10)
            .unwrap();
        assert_eq!(
            colon_all.iter().map(|e| e.source.segment_id).collect::<Vec<_>>(),
            colon_rec.iter().map(|e| e.source.segment_id).collect::<Vec<_>>(),
            "repro 6: SQLite SearchScope::All must strip trailing speaker colons identically to SearchScope::Record"
        );
        assert_eq!(colon_all.len(), 2, "repro 6: expected both colon-suffixed Alice segments");

        let mixed_mode_filter = SearchFilter {
            mode: Some("Meeting".into()),
            ..SearchFilter::default()
        };
        let mode_all = store
            .search_filtered(&SearchScope::All, "星河预算", &mixed_mode_filter, 10)
            .unwrap();
        let mode_rec = store
            .search_filtered(&SearchScope::Record("rec-ask".into()), "星河预算", &mixed_mode_filter, 10)
            .unwrap();
        assert_eq!(mode_all.len(), mode_rec.len(), "mixed-case mode must match identically across scopes");
        assert_eq!(mode_all.len(), 2);
    }
}
