//! Single-writer SQLite WAL + FTS5 persistence for the product workspace.

mod codec;
mod migrate;
mod sqlite;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use koe_client_base::atomic_fs::WorkspaceLockGuard;
use koe_client_base::fault_injection::{check, FsFaultPoint};
use koe_engine::context::{AskSession, ASK_TOP_K_LIMIT};
use koe_engine::product::{
    AskRequest, Evidence, MigrationReceipt, ProductError, ProductRecord, ProductWorkspace,
    ProviderConfiguration, SearchScope, SourceRef, SourcedItem,
};

/// Legacy JSON workspace snapshot filename (migrated automatically on open).
pub const PRODUCT_WORKSPACE_FILE: &str = "product-workspace.json";

/// SQLite WAL + FTS5 workspace database filename.
pub const WORKSPACE_DB_FILE: &str = "workspace.db";

/// Permanent backup created before migrating a legacy JSON workspace snapshot.
pub const LEGACY_WORKSPACE_BACKUP_FILE: &str = "product-workspace.json.bak";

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

/// Exclusive writer whose successful SQLite WAL transactions are durable before becoming visible.
#[derive(Debug)]
pub struct ProductStore {
    directory: PathBuf,
    workspace: ProductWorkspace,
    last_record_write_count: usize,
    has_trashed_records: bool,
    next_trashed_expiry_ms: Option<u64>,
    wal_dir_synced: bool,
    uncertain: bool,
    // Drop order: SQLite connection must close completely before `.koe-workspace.lock` unlocks.
    backend: sqlite::SqliteBackend,
    _lock: WorkspaceLockGuard,
}

fn compute_trash_summary(workspace: &ProductWorkspace) -> (bool, Option<u64>) {
    let mut has_trashed = false;
    let mut next_expiry: Option<u64> = None;
    for record in workspace.records().values() {
        if let Some(expires_at) = record.retention().expires_at_ms() {
            has_trashed = true;
            next_expiry = Some(next_expiry.map_or(expires_at, |cur| cur.min(expires_at)));
        }
    }
    (has_trashed, next_expiry)
}

impl ProductStore {
    /// Opens an existing SQLite workspace, auto-migrating legacy `product-workspace.json`
    /// with crash-safe backup and parity verification. Corrupt data is never replaced.
    pub fn open(directory: impl AsRef<Path>) -> Result<Self, StoreError> {
        let directory = directory.as_ref();
        let lock = WorkspaceLockGuard::acquire(directory)?;
        let (backend, workspace) = migrate::open_or_migrate(directory)?;
        let (has_trashed_records, next_trashed_expiry_ms) = compute_trash_summary(&workspace);
        let mut store = Self {
            directory: directory.to_path_buf(),
            workspace,
            last_record_write_count: 0,
            has_trashed_records,
            next_trashed_expiry_ms,
            wal_dir_synced: false,
            uncertain: false,
            backend,
            _lock: lock,
        };
        if store.workspace.has_pending_work() {
            let mut recovered = store.workspace.clone();
            if recovered.interrupt_pending() {
                store.commit(recovered)?;
            }
        }
        Ok(store)
    }

    /// An uncertain durability barrier requires reopening before further operations.
    #[must_use]
    pub fn requires_reopen(&self) -> bool {
        self.uncertain
    }

    /// Returns a zero-copy view of committed scalar, configuration, item, and Ask state.
    #[must_use]
    pub fn state(&self) -> StoreState<'_> {
        StoreState {
            revision: self.workspace.revision(),
            ble_auto_connect: self.workspace.ble_auto_connect(),
            provider: self.workspace.provider_configuration(),
            ask_scope: self.workspace.ask_scope(),
            ask_session: self.workspace.ask_session(),
            pending_ask: self.workspace.pending_ask(),
            has_trashed_records: self.has_trashed_records,
            next_trashed_expiry_ms: self.next_trashed_expiry_ms,
            purged_bean_file_ids: self.workspace.purged_bean_file_ids(),
            items: self.workspace.items(),
            migrations: self.workspace.migrations(),
        }
    }

    /// Returns one committed recording by identifier.
    #[must_use]
    pub fn record(&self, id: &str) -> Option<&ProductRecord> {
        self.workspace.record(id)
    }

    /// Queries committed recordings matching `query` in deterministic identifier order.
    #[must_use]
    pub fn query_records(&self, query: RecordQuery) -> Vec<&ProductRecord> {
        self.workspace
            .records()
            .values()
            .filter(|record| match query {
                RecordQuery::All => true,
                RecordQuery::Live => record.is_live(),
                RecordQuery::Trashed => record.is_trashed(),
                RecordQuery::ExpiredTrash(now_ms) => record.retention().is_expired_at(now_ms),
            })
            .collect()
    }

    /// Resolves a live recording utterance source into displayable evidence.
    pub fn resolve_live_source(&self, source: &SourceRef) -> Result<Evidence, ProductError> {
        self.workspace.resolve_live_source(source)
    }

    /// Number of record rows inserted, updated, or deleted by the last confirmed commit.
    #[must_use]
    pub const fn last_record_write_count(&self) -> usize {
        self.last_record_write_count
    }

    /// Encodes the committed workspace state into the canonical v1 JSON snapshot format.
    pub fn export_json(&self) -> Result<String, StoreError> {
        let bytes = codec::encode_canonical(&self.workspace)?;
        String::from_utf8(bytes).map_err(|err| StoreError::InvalidData(err.to_string()))
    }

    /// Searches live recording evidence using the committed SQLite FTS5 index.
    pub fn search(
        &self,
        scope: &SearchScope,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Evidence>, ProductError> {
        self.workspace.validate_scope(scope)?;
        if self.uncertain || matches!(scope, SearchScope::Record(_)) {
            return self.workspace.search(scope, query, limit);
        }
        let hits = self
            .backend
            .search_hits(query, limit)
            .map_err(|_| ProductError::InvalidPersistedState)?;
        hits.into_iter()
            .map(|hit| {
                self.workspace.resolve_live_source(&SourceRef {
                    record_id: hit.record_id,
                    segment_id: hit.segment_id,
                })
            })
            .collect()
    }

    /// Starts a durable Ask using the SQLite FTS5 index. Local retrieval is completed
    /// in the same transaction and returns no provider request.
    pub fn begin_ask(
        &mut self,
        scope: SearchScope,
        question: &str,
        now: u64,
        local: bool,
    ) -> Result<Option<AskRequest>, StoreError> {
        if self.uncertain {
            return Err(StoreError::Unavailable);
        }
        self.workspace.validate_scope(&scope)?;
        let mut candidate = self.workspace.clone();
        let request = match &scope {
            SearchScope::Record(_) => candidate.begin_ask(scope, question, now)?,
            SearchScope::All => {
                let mut direct = self.backend.search_hits(question, ASK_TOP_K_LIMIT)?;
                let hits = if let Some(expanded_q) = self.workspace.followup_query(&scope, question)
                {
                    let expanded = self.backend.search_hits(&expanded_q, ASK_TOP_K_LIMIT)?;
                    let mut merged = Vec::with_capacity(direct.len() + expanded.len());
                    let mut iter = direct.drain(..);
                    if let Some(best_direct) = iter.next() {
                        merged.push(best_direct);
                    }
                    merged.extend(expanded);
                    merged.extend(iter);
                    merged
                } else {
                    direct
                };
                candidate.begin_ask_with_hits(scope, question, now, hits)?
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
        if candidate.revision() != self.workspace.revision() || candidate != self.workspace {
            self.commit(candidate)?;
        }
        Ok(output)
    }

    /// Validates a candidate, commits it atomically, then exposes the new state and result.
    pub fn transact<T>(
        &mut self,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        if self.uncertain {
            return Err(StoreError::Unavailable);
        }
        let mut candidate = self.workspace.clone();
        let output = change(&mut candidate)?;
        if candidate.revision() != self.workspace.revision() || candidate != self.workspace {
            self.commit(candidate)?;
        }
        Ok(output)
    }

    fn commit(&mut self, candidate: ProductWorkspace) -> Result<(), StoreError> {
        let written = self.backend.commit_diff(&self.workspace, &candidate)?;
        let barrier = if !self.wal_dir_synced {
            fs::File::open(&self.directory)
                .and_then(|directory| directory.sync_all())
                .and_then(|()| {
                    self.wal_dir_synced = true;
                    check(FsFaultPoint::StoreDirSync)
                })
        } else {
            check(FsFaultPoint::StoreDirSync)
        };
        if let Err(error) = barrier {
            self.uncertain = true;
            return Err(StoreError::CommitUncertain(error));
        }
        self.last_record_write_count = written;
        self.workspace = candidate;
        (self.has_trashed_records, self.next_trashed_expiry_ms) =
            compute_trash_summary(&self.workspace);
        Ok(())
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
        let before = store.workspace.clone();
        let a_version = before.record_version("a");
        let b_version = before.record_version("b");

        store.transact(|_| Ok(())).unwrap();
        assert_eq!(&store.workspace, &before);
        assert!(std::ptr::eq(
            before.record("a").unwrap(),
            store.record("a").unwrap()
        ));
        let mut unchanged = before.clone();
        unchanged.rename_record("a", "a").unwrap();
        assert_ne!(unchanged.record_version("a"), a_version);
        assert_eq!(unchanged, before);
        store.transact(|w| w.rename_record("a", "a")).unwrap();
        assert_eq!(store.workspace.record_version("a"), a_version);

        store.transact(|w| w.rename_record("a", "renamed")).unwrap();
        let after = &store.workspace;
        assert!(std::ptr::eq(
            before.record("b").unwrap(),
            after.record("b").unwrap()
        ));
        assert!(!std::ptr::eq(
            before.record("a").unwrap(),
            after.record("a").unwrap()
        ));
        assert_eq!(before.record("a").unwrap().title, "a");
        assert_eq!(after.record("a").unwrap().title, "renamed");
        assert_ne!(after.record_version("a"), a_version);
        assert_eq!(after.record_version("b"), b_version);
        assert_eq!(before.record_version("a"), a_version);

        drop(store);
        assert_eq!(
            ProductStore::open(&dir.0)
                .unwrap()
                .record("a")
                .unwrap()
                .title,
            "renamed"
        );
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
        let all = store.query_records(RecordQuery::All);
        assert_eq!(all.len(), 3000);
        assert_eq!(
            all.iter().map(|r| r.aggregate.spine.len()).sum::<usize>(),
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

        measure("clone_rename_eq", 50, |i| {
            let original = &store.workspace;
            let mut candidate = black_box(original).clone();
            candidate
                .rename_record("record-1500", &format!("memory {i}"))
                .unwrap();
            assert_ne!(black_box(&candidate), black_box(original));
            black_box(candidate);
        });
        measure("store_rename", 30, |i| {
            store
                .transact(|w| w.rename_record("record-1500", &format!("disk {i}")))
                .unwrap();
        });
        let revision = store.state().revision;
        measure("store_noop", 30, |_| {
            black_box(&mut store).transact(|_| Ok(())).unwrap();
        });
        assert_eq!(store.state().revision, revision);
    }
}
