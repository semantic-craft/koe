//! Atomic persistence for the single product workspace; the codec is private.

#[path = "product_store_codec.rs"]
mod codec;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use koe_client_base::atomic_fs::{read_checked_string, write_atomic, WorkspaceLockGuard};
use koe_engine::context::{AskSession, ScoringMode, WorkspaceSearchIndex};
use koe_engine::product::{
    AskRequest, Evidence, MigrationReceipt, ProductError, ProductRecord, ProductWorkspace,
    ProviderConfiguration, SearchScope, SourceRef, SourcedItem,
};

use crate::search_index_cache;

/// Filename of the versioned product metadata snapshot.
pub const PRODUCT_WORKSPACE_FILE: &str = "product-workspace.json";

/// Storage failures remain distinct from rejected domain operations.
#[derive(Debug)]
pub enum StoreError {
    /// Filesystem or exclusive-lock failure before a confirmed commit.
    Io(io::Error),
    /// Existing data does not satisfy the supported schema or domain invariants.
    InvalidData(String),
    /// The requested product operation was rejected.
    Domain(ProductError),
    /// Rename succeeded but the durability barrier failed; this store stops writing.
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

/// Exclusive writer whose successful transactions are durable before becoming visible.
#[derive(Debug)]
pub struct ProductStore {
    path: PathBuf,
    workspace: ProductWorkspace,
    record_json_cache: codec::RecordJsonCache,
    last_record_encode_misses: usize,
    search_index: WorkspaceSearchIndex,
    search_cache_dirty: bool,
    has_trashed_records: bool,
    next_trashed_expiry_ms: Option<u64>,
    _lock: WorkspaceLockGuard,
    uncertain: bool,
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
    /// Opens an existing valid snapshot or an empty workspace. Corrupt data is never replaced.
    pub fn open(directory: impl AsRef<Path>) -> Result<Self, StoreError> {
        let directory = directory.as_ref();
        let lock = WorkspaceLockGuard::acquire(directory)?;
        let path = directory.join(PRODUCT_WORKSPACE_FILE);
        let workspace = match read_checked_string(&path) {
            Ok(raw) => codec::decode(&raw)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => ProductWorkspace::new(),
            Err(error) => return Err(StoreError::Io(error)),
        };
        let (search_index, search_cache_clean) = search_index_cache::open(directory, &workspace);
        let (has_trashed_records, next_trashed_expiry_ms) = compute_trash_summary(&workspace);
        let mut store = Self {
            path,
            workspace,
            record_json_cache: codec::RecordJsonCache::new(),
            last_record_encode_misses: 0,
            search_index,
            search_cache_dirty: !search_cache_clean,
            has_trashed_records,
            next_trashed_expiry_ms,
            _lock: lock,
            uncertain: false,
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

    /// Number of record JSON fragments encoded by the last confirmed commit in this store.
    #[must_use]
    pub const fn last_record_encode_misses(&self) -> usize {
        self.last_record_encode_misses
    }

    /// Searches live recording evidence using the committed workspace index.
    pub fn search(
        &self,
        scope: &SearchScope,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Evidence>, ProductError> {
        self.workspace.validate_scope(scope)?;
        let record_id = match scope {
            SearchScope::All => None,
            SearchScope::Record(id) => Some(id.as_str()),
        };
        self.search_index
            .search_scoped(record_id, query, limit, ScoringMode::default())
            .into_iter()
            .map(|hit| {
                self.workspace.resolve_live_source(&SourceRef {
                    record_id: hit.record_id,
                    segment_id: hit.segment_id,
                })
            })
            .collect()
    }

    /// Starts a durable Ask using the incremental index. Local retrieval is completed
    /// in the same transaction and returns no provider request.
    pub fn begin_ask(
        &mut self,
        scope: SearchScope,
        question: &str,
        now: u64,
        local: bool,
    ) -> Result<Option<AskRequest>, StoreError> {
        self.transact_with_index(|workspace, index| {
            let request = workspace.begin_ask_with_index(scope, question, now, index)?;
            if local {
                if let Some(request) = request {
                    workspace.complete_retrieval(request.operation)?;
                }
                Ok(None)
            } else {
                Ok(request)
            }
        })
    }

    /// Validates a candidate, commits it atomically, then exposes the new state and result.
    pub fn transact<T>(
        &mut self,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        self.transact_with_index(|workspace, _| change(workspace))
    }

    fn transact_with_index<T>(
        &mut self,
        change: impl FnOnce(&mut ProductWorkspace, &WorkspaceSearchIndex) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        if self.uncertain {
            return Err(StoreError::Unavailable);
        }
        let mut candidate = self.workspace.clone();
        let output = change(&mut candidate, &self.search_index)?;
        if candidate.revision() != self.workspace.revision() || candidate != self.workspace {
            self.commit(candidate)?;
        }
        Ok(output)
    }

    fn commit(&mut self, candidate: ProductWorkspace) -> Result<(), StoreError> {
        let (raw, updates) = codec::encode(&candidate, &self.record_json_cache)?;
        write_atomic(&self.path, &raw)?;
        drop(raw);
        let parent = self
            .path
            .parent()
            .ok_or_else(|| StoreError::InvalidData("工作区路径无父目录".to_string()))?;
        if let Err(error) = fs::File::open(parent)
            .and_then(|directory| directory.sync_all())
            .and_then(|()| {
                koe_client_base::fault_injection::check(
                    koe_client_base::fault_injection::FsFaultPoint::StoreDirSync,
                )
            })
        {
            self.uncertain = true;
            return Err(StoreError::CommitUncertain(error));
        }
        let mut corpus_changed = false;
        for (id, record) in self.workspace.records() {
            if candidate.record_version(id).is_none() {
                corpus_changed |=
                    search_index_cache::update(&mut self.search_index, id, Some(record), None);
            }
        }
        for (id, record) in candidate.records() {
            if self.workspace.record_version(id) != candidate.record_version(id) {
                corpus_changed |= search_index_cache::update(
                    &mut self.search_index,
                    id,
                    self.workspace.record(id),
                    Some(record),
                );
            }
        }
        self.record_json_cache
            .retain(|id, _| candidate.records().contains_key(id));
        self.last_record_encode_misses = updates.len();
        self.record_json_cache.extend(updates);
        self.workspace = candidate;
        (self.has_trashed_records, self.next_trashed_expiry_ms) =
            compute_trash_summary(&self.workspace);
        if corpus_changed || self.search_cache_dirty {
            self.search_cache_dirty =
                !search_index_cache::refresh(parent, &self.workspace, &self.search_index);
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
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
