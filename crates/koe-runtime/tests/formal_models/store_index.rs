use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use koe_client_services::product_store::{ProductStore, StoreError, PRODUCT_WORKSPACE_FILE};
use koe_engine::domain::SegmentId;
use koe_engine::product::{ProductError, ProductWorkspace, RecordOrigin, SearchScope, SourceRef};

use crate::checker::{check_liveness, explore_bfs, LivenessOutcome, ModelOutcome, ProtocolModel};

const CACHE: &str = "search-index.cache";
const REVISION_BOUND: u8 = 7;
const MAX_STATES: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Text {
    Alpha,
    Bravo,
}

impl Text {
    fn word(self) -> &'static str {
        match self {
            Self::Alpha => "alpha",
            Self::Bravo => "bravo",
        }
    }

    fn edited(self) -> Self {
        match self {
            Self::Alpha => Self::Bravo,
            Self::Bravo => Self::Alpha,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Record {
    Absent,
    Live(Text),
    Trashed(Text),
}

impl Record {
    fn indexed(self) -> Option<Text> {
        match self {
            Self::Live(text) => Some(text),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Workspace {
    revision: u8,
    record: Record,
    record_version: u8,
}

impl Workspace {
    fn next(self, change: Change) -> Self {
        let record = match (change, self.record) {
            (Change::Insert, Record::Absent) => Record::Live(Text::Alpha),
            (Change::Edit, Record::Live(text)) => Record::Live(text.edited()),
            (Change::Trash, Record::Live(text)) => Record::Trashed(text),
            (Change::Restore, Record::Trashed(text)) => Record::Live(text),
            (Change::Purge, Record::Trashed(_)) => Record::Absent,
            (Change::Preference, record) => record,
            _ => panic!("illegal modeled change {change:?} for {:?}", self.record),
        };
        let revision = self.revision + 1;
        let record_version = if change == Change::Preference {
            self.record_version
        } else {
            revision
        };
        Self {
            revision,
            record,
            record_version,
        }
    }

    fn fragment(self) -> Option<(u8, Record)> {
        (self.record != Record::Absent).then_some((self.record_version, self.record))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CachedIndex {
    revision: u8,
    digest: Option<Text>,
    postings: Option<Text>,
}

impl CachedIndex {
    fn from_workspace(workspace: Workspace, postings: Option<Text>) -> Self {
        Self {
            revision: workspace.revision,
            digest: workspace.record.indexed(),
            postings,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CacheFile {
    Missing,
    Corrupt,
    Snapshot(CachedIndex),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct State {
    published: Workspace,
    disk: Workspace,
    uncertain: bool,
    record_json: Option<(u8, Record)>,
    anchor_json_cached: bool,
    encode_misses: u8,
    index: Option<Text>,
    cache: CacheFile,
}

impl State {
    fn expected_cache(self) -> CacheFile {
        CacheFile::Snapshot(CachedIndex::from_workspace(
            self.disk,
            self.disk.record.indexed(),
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Insert,
    Edit,
    Trash,
    Restore,
    Purge,
    Preference,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Commit {
    Success,
    Reject,
    PrimaryIo,
    Uncertain,
    CacheIo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Transact(Change, Commit),
    Corrupt,
    RemoveCache,
    Reopen { can_write_cache: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mutant {
    Clean,
    KeepTrashedPostings,
    AcceptWrongCacheRevision,
}

struct StoreIndexModel(Mutant);

impl ProtocolModel for StoreIndexModel {
    type State = State;
    type Action = Action;

    fn init(&self) -> Vec<State> {
        let workspace = Workspace {
            revision: 0,
            record: Record::Live(Text::Alpha),
            record_version: 0,
        };
        let state = State {
            published: workspace,
            disk: workspace,
            uncertain: false,
            record_json: workspace.fragment(),
            anchor_json_cached: true,
            encode_misses: 2,
            index: Some(Text::Alpha),
            cache: CacheFile::Missing,
        };
        vec![State {
            cache: state.expected_cache(),
            ..state
        }]
    }

    fn actions(&self, state: &State) -> Vec<Action> {
        let mut actions = vec![
            Action::Corrupt,
            Action::RemoveCache,
            Action::Reopen {
                can_write_cache: false,
            },
            Action::Reopen {
                can_write_cache: true,
            },
        ];
        if !state.uncertain && state.disk.revision < REVISION_BOUND {
            let changes: &[_] = match state.published.record {
                Record::Absent => &[Change::Insert, Change::Preference],
                Record::Live(_) => &[Change::Edit, Change::Trash, Change::Preference],
                Record::Trashed(_) => &[Change::Restore, Change::Purge, Change::Preference],
            };
            for &change in changes {
                for commit in [
                    Commit::Success,
                    Commit::Reject,
                    Commit::PrimaryIo,
                    Commit::Uncertain,
                    Commit::CacheIo,
                ] {
                    actions.push(Action::Transact(change, commit));
                }
            }
        }
        actions
    }

    fn step(&self, state: &State, action: &Action) -> Vec<State> {
        let mut next = *state;
        match *action {
            Action::Transact(_, Commit::Reject | Commit::PrimaryIo) => {}
            Action::Transact(change, Commit::Uncertain) => {
                next.uncertain = true;
                next.disk = state.published.next(change);
                return vec![
                    next,
                    State {
                        disk: state.disk,
                        ..next
                    },
                ];
            }
            Action::Transact(change, commit) => {
                let candidate = state.published.next(change);
                let fragment = candidate.fragment();
                next.encode_misses = u8::from(!state.anchor_json_cached)
                    + u8::from(fragment.is_some() && fragment != state.record_json);
                next.anchor_json_cached = true;
                next.record_json = fragment;
                next.disk = candidate;
                next.published = candidate;
                if self.0 != Mutant::KeepTrashedPostings || change != Change::Trash {
                    next.index = candidate.record.indexed();
                }
                if commit == Commit::Success {
                    next.cache =
                        CacheFile::Snapshot(CachedIndex::from_workspace(candidate, next.index));
                }
            }
            Action::Corrupt => next.cache = CacheFile::Corrupt,
            Action::RemoveCache => next.cache = CacheFile::Missing,
            Action::Reopen { can_write_cache } => {
                next.uncertain = false;
                next.published = state.disk;
                next.record_json = None;
                next.anchor_json_cached = false;
                next.encode_misses = 0;
                let corpus = state.disk.record.indexed();
                match state.cache {
                    CacheFile::Snapshot(cache)
                        if (cache.revision == state.disk.revision
                            || self.0 == Mutant::AcceptWrongCacheRevision)
                            && cache.digest == corpus =>
                    {
                        next.index = cache.postings;
                    }
                    _ => {
                        next.index = corpus;
                        if can_write_cache {
                            next.cache = next.expected_cache();
                        }
                    }
                }
            }
        }
        vec![next]
    }

    fn check_invariants(
        &self,
        previous: Option<&State>,
        action: Option<&Action>,
        next: &State,
    ) -> Result<(), String> {
        if next.index != next.published.record.indexed() {
            return Err("search index disagrees with published live corpus".into());
        }
        let expected_fragment = next
            .anchor_json_cached
            .then(|| next.published.fragment())
            .flatten();
        if next.record_json != expected_fragment {
            return Err("JSON cache disagrees with published record versions".into());
        }
        if !next.uncertain && next.published != next.disk {
            return Err("published workspace disagrees with primary snapshot".into());
        }
        match (previous, action) {
            (Some(previous), Some(Action::Transact(_, Commit::Reject | Commit::PrimaryIo)))
                if previous != next =>
            {
                Err("failed transaction changed committed state".into())
            }
            (Some(previous), Some(Action::Transact(_, Commit::Uncertain)))
                if !next.uncertain
                    || next.published != previous.published
                    || next.cache != previous.cache
                    || next.record_json != previous.record_json
                    || next.encode_misses != previous.encode_misses
                    || next.anchor_json_cached != previous.anchor_json_cached =>
            {
                Err("uncertain commit published derived state".into())
            }
            (Some(previous), Some(Action::Transact(change, Commit::CacheIo)))
                if next.uncertain
                    || next.published != previous.published.next(*change)
                    || next.cache != previous.cache =>
            {
                Err("derived I/O failure disturbed a confirmed commit".into())
            }
            (
                _,
                Some(Action::Reopen {
                    can_write_cache: true,
                }),
            ) if next.cache != next.expected_cache() => {
                Err("reopen accepted a stale cache revision instead of healing".into())
            }
            _ => Ok(()),
        }
    }

    fn is_live_goal(&self, state: &State) -> bool {
        !state.uncertain && state.cache == state.expected_cache()
    }

    fn is_fair_edge(&self, _: &State, action: &Action, _: &State) -> bool {
        // Faults may recur, but liveness assumes a restart with working cache I/O is possible.
        matches!(
            action,
            Action::Transact(_, Commit::Success | Commit::Reject)
                | Action::Reopen {
                    can_write_cache: true
                }
        )
    }
}

#[test]
fn store_index_safety_liveness_and_mutants() {
    let clean = StoreIndexModel(Mutant::Clean);
    let safety = explore_bfs(&clean, MAX_STATES);
    let liveness = check_liveness(&clean, MAX_STATES);
    eprintln!("store_index safety: {safety:?}; liveness: {liveness:?}");
    assert!(matches!(safety, ModelOutcome::Pass { .. }), "{safety:?}");
    assert!(
        matches!(liveness, LivenessOutcome::Pass { .. }),
        "{liveness:?}"
    );
    for (mutant, expected) in [
        (Mutant::KeepTrashedPostings, "live corpus"),
        (Mutant::AcceptWrongCacheRevision, "stale cache revision"),
    ] {
        let outcome = explore_bfs(&StoreIndexModel(mutant), MAX_STATES);
        let ModelOutcome::InvariantViolation {
            violation, trace, ..
        } = outcome
        else {
            panic!("{mutant:?} survived: {outcome:?}");
        };
        assert!(violation.contains(expected), "{mutant:?}: {violation}");
        eprintln!(
            "store_index mutant {mutant:?}: {violation}, {} steps",
            trace.len() - 1
        );
    }
}

fn append(workspace: &mut ProductWorkspace, id: &str, text: &str) -> Result<(), ProductError> {
    workspace.insert_record(id.into(), id.into(), RecordOrigin::Note, 0, 1, 0)?;
    workspace.append_transcript(id, text, 0, 100, "manual")?;
    Ok(())
}

fn apply_change(
    workspace: &mut ProductWorkspace,
    change: Change,
    target: Record,
) -> Result<(), ProductError> {
    match change {
        Change::Insert => append(workspace, "a", "alpha")?,
        Change::Edit => {
            let source = SourceRef {
                record_id: "a".into(),
                segment_id: SegmentId::new(1).unwrap(),
            };
            workspace.edit_segment_text(&source, target.indexed().unwrap().word())?;
        }
        Change::Trash => workspace.trash_record("a", 1)?,
        Change::Restore => workspace.restore_record("a")?,
        Change::Purge => {
            workspace.purge_record("a")?;
        }
        Change::Preference => workspace.set_ble_auto_connect(!workspace.ble_auto_connect()),
    }
    Ok(())
}

#[test]
fn product_store_refines_index_model_through_failures_and_restart() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path =
        std::env::temp_dir().join(format!("koe-index-refine-{}-{nanos}", std::process::id()));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(path.clone());
    let mut store = ProductStore::open(&path).unwrap();
    store
        .transact(|workspace| {
            append(workspace, "a", "alpha")?;
            append(workspace, "stable", "anchor")
        })
        .unwrap();

    let model = StoreIndexModel(Mutant::Clean);
    let mut state = model.init()[0];
    let cache_path = path.join(CACHE);
    for action in [
        Action::Transact(Change::Edit, Commit::Reject),
        Action::Transact(Change::Edit, Commit::PrimaryIo),
        Action::Transact(Change::Edit, Commit::CacheIo),
        Action::Reopen {
            can_write_cache: false,
        },
        Action::Transact(Change::Trash, Commit::Success),
        Action::Corrupt,
        Action::Reopen {
            can_write_cache: true,
        },
        Action::Transact(Change::Restore, Commit::Uncertain),
        Action::Reopen {
            can_write_cache: true,
        },
        Action::Transact(Change::Trash, Commit::Success),
        Action::Transact(Change::Purge, Commit::Success),
        Action::Transact(Change::Insert, Commit::Success),
        Action::RemoveCache,
        Action::Reopen {
            can_write_cache: true,
        },
        Action::Transact(Change::Preference, Commit::Success),
    ] {
        assert!(model.actions(&state).contains(&action), "{action:?}");
        let cache_before = fs::read(&cache_path).ok();
        let disk_before = fs::read(path.join(PRODUCT_WORKSPACE_FILE)).unwrap();
        if let Action::Transact(change, commit) = action {
            let fault = match commit {
                Commit::PrimaryIo => Some(FsFaultPoint::AtomicRename),
                Commit::Uncertain => Some(FsFaultPoint::StoreDirSync),
                Commit::CacheIo => Some(FsFaultPoint::SearchIndexCacheWrite),
                _ => None,
            };
            let _guard = fault.map(|point| arm_fs_fault(point, 0, "modeled transaction"));
            let result = store.transact(|workspace| {
                apply_change(workspace, change, state.published.next(change).record)?;
                if commit == Commit::Reject {
                    return Err(ProductError::UnknownRecord);
                }
                Ok(())
            });
            match commit {
                Commit::Success | Commit::CacheIo => result.unwrap(),
                Commit::Reject => assert!(matches!(result, Err(StoreError::Domain(_)))),
                Commit::PrimaryIo => assert!(matches!(result, Err(StoreError::Io(_)))),
                Commit::Uncertain => assert!(matches!(result, Err(StoreError::CommitUncertain(_)))),
            }
            assert_eq!(
                disk_before == fs::read(path.join(PRODUCT_WORKSPACE_FILE)).unwrap(),
                matches!(commit, Commit::Reject | Commit::PrimaryIo)
            );
        } else {
            match action {
                Action::Reopen { can_write_cache } => {
                    drop(store);
                    let _guard = (!can_write_cache).then(|| {
                        arm_fs_fault(FsFaultPoint::SearchIndexCacheWrite, 0, "modeled repair")
                    });
                    store = ProductStore::open(&path).unwrap();
                }
                Action::Corrupt => fs::write(&cache_path, b"corrupt").unwrap(),
                Action::RemoveCache => fs::remove_file(&cache_path).unwrap(),
                Action::Transact(..) => unreachable!(),
            }
        }

        // The injected sync error happens after rename, so this process observes the new file.
        let next = model.step(&state, &action)[0];
        model
            .check_invariants(Some(&state), Some(&action), &next)
            .unwrap();
        assert_eq!(store.requires_reopen(), next.uncertain, "{action:?}");
        assert_eq!(
            store.last_record_encode_misses(),
            usize::from(next.encode_misses),
            "{action:?}"
        );
        assert_eq!(
            store
                .workspace()
                .record("a")
                .map(|record| {
                    let text = &record.aggregate.spine.segments()[0].text;
                    let text = if text == "alpha" {
                        Text::Alpha
                    } else {
                        assert_eq!(text, "bravo");
                        Text::Bravo
                    };
                    if record.is_live() {
                        Record::Live(text)
                    } else {
                        Record::Trashed(text)
                    }
                })
                .unwrap_or(Record::Absent),
            next.published.record,
            "{action:?}"
        );
        for text in [Text::Alpha, Text::Bravo] {
            let hits = store.search(&SearchScope::All, text.word(), 10).unwrap();
            assert_eq!(!hits.is_empty(), next.index == Some(text), "{action:?}");
        }
        assert_eq!(
            store.search(&SearchScope::All, "anchor", 10).unwrap().len(),
            1
        );
        let cache_after = fs::read(&cache_path).ok();
        match next.cache {
            CacheFile::Missing => assert!(cache_after.is_none()),
            CacheFile::Corrupt => assert_eq!(cache_after.as_deref(), Some(b"corrupt".as_slice())),
            CacheFile::Snapshot(cache) => {
                if next.cache == state.cache {
                    assert_eq!(cache_after, cache_before, "{action:?}");
                }
                let bytes = cache_after.unwrap();
                assert_eq!(&bytes[..8], b"KOEIDX01");
                if cache.revision == next.published.revision {
                    let revision = u64::from_le_bytes(bytes[12..20].try_into().unwrap());
                    assert_eq!(revision, store.workspace().revision(), "{action:?}");
                }
            }
        }
        state = next;
    }
}
