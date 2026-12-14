use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use koe_client_base::fault_injection::{arm_fs_fault, FsFaultPoint};
use koe_client_services::product_store::{ProductStore, StoreError};
use koe_engine::domain::SegmentId;
use koe_engine::product::{ProductError, ProductWorkspace, RecordOrigin, SearchScope, SourceRef};

use crate::checker::{check_liveness, explore_bfs, LivenessOutcome, ModelOutcome, ProtocolModel};

const REVISION_BOUND: u8 = 9;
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
        Self {
            revision: self.revision + 1,
            record,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct State {
    published: Workspace,
    disk: Workspace,
    disk_fts: Option<Text>,
    published_search: Option<Text>,
    uncertain: bool,
    last_record_writes: u8,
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

impl Change {
    fn expected_record_writes(self) -> u8 {
        match self {
            Self::Preference => 0,
            Self::Insert | Self::Edit | Self::Trash | Self::Restore | Self::Purge => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Commit {
    Success,
    Reject,
    PreCommitIo,
    Uncertain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Transact(Change, Commit),
    Reopen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mutant {
    Clean,
    KeepTrashedInFts,
    LeakUncertainSearch,
    PublishAfterPreCommitIo,
    SkipUncertainLatch,
}

struct SqliteStoreModel(Mutant);

impl ProtocolModel for SqliteStoreModel {
    type State = State;
    type Action = Action;

    fn init(&self) -> Vec<State> {
        let workspace = Workspace {
            revision: 0,
            record: Record::Live(Text::Alpha),
        };
        vec![State {
            published: workspace,
            disk: workspace,
            disk_fts: Some(Text::Alpha),
            published_search: Some(Text::Alpha),
            uncertain: false,
            last_record_writes: 2,
        }]
    }

    fn actions(&self, state: &State) -> Vec<Action> {
        let mut actions = vec![Action::Reopen];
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
                    Commit::PreCommitIo,
                    Commit::Uncertain,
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
            Action::Transact(_, Commit::Reject) => {}
            Action::Transact(change, Commit::PreCommitIo) => {
                if self.0 == Mutant::PublishAfterPreCommitIo {
                    next.published = state.published.next(change);
                    next.published_search = next.published.record.indexed();
                }
            }
            Action::Transact(change, Commit::Uncertain) => {
                let candidate = state.published.next(change);
                next.uncertain = self.0 != Mutant::SkipUncertainLatch;
                let persisted = State {
                    disk: candidate,
                    disk_fts: candidate.record.indexed(),
                    published_search: if self.0 == Mutant::LeakUncertainSearch {
                        candidate.record.indexed()
                    } else {
                        state.published_search
                    },
                    ..next
                };
                let rolled_back = State {
                    disk: state.disk,
                    disk_fts: state.disk_fts,
                    ..next
                };
                return vec![persisted, rolled_back];
            }
            Action::Transact(change, Commit::Success) => {
                let candidate = state.published.next(change);
                next.disk = candidate;
                next.published = candidate;
                next.last_record_writes = change.expected_record_writes();
                if self.0 != Mutant::KeepTrashedInFts || change != Change::Trash {
                    next.disk_fts = candidate.record.indexed();
                }
                next.published_search = next.disk_fts;
            }
            Action::Reopen => {
                next.uncertain = false;
                next.published = state.disk;
                next.published_search = state.disk_fts;
                next.last_record_writes = 0;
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
        if next.disk_fts != next.disk.record.indexed() {
            return Err("SQLite FTS5 index disagrees with committed live corpus".into());
        }
        if next.published_search != next.published.record.indexed() {
            return Err("visible search disagrees with published live corpus".into());
        }
        if !next.uncertain && next.published != next.disk {
            return Err("published workspace disagrees with SQLite disk state".into());
        }
        match (previous, action) {
            (Some(previous), Some(Action::Transact(_, Commit::Reject | Commit::PreCommitIo)))
                if previous != next =>
            {
                Err("failed transaction changed committed state".into())
            }
            (Some(previous), Some(Action::Transact(_, Commit::Uncertain)))
                if !next.uncertain
                    || next.published != previous.published
                    || next.published_search != previous.published_search
                    || next.last_record_writes != previous.last_record_writes =>
            {
                Err("uncertain commit leaked or failed to latch".into())
            }
            (Some(previous), Some(Action::Transact(change, Commit::Success)))
                if next.uncertain
                    || next.published != previous.published.next(*change)
                    || next.last_record_writes != change.expected_record_writes() =>
            {
                Err("confirmed commit violated atomicity or row-write count".into())
            }
            _ => Ok(()),
        }
    }

    fn is_live_goal(&self, state: &State) -> bool {
        !state.uncertain
            && state.published == state.disk
            && state.disk_fts == state.disk.record.indexed()
            && state.published_search == state.published.record.indexed()
    }

    fn is_fair_edge(&self, _: &State, action: &Action, _: &State) -> bool {
        matches!(
            action,
            Action::Transact(_, Commit::Success | Commit::Reject) | Action::Reopen
        )
    }
}

#[test]
fn store_index_safety_liveness_and_mutants() {
    let clean = SqliteStoreModel(Mutant::Clean);
    let safety = explore_bfs(&clean, MAX_STATES);
    let liveness = check_liveness(&clean, MAX_STATES);
    eprintln!("sqlite_store safety: {safety:?}; liveness: {liveness:?}");
    assert!(matches!(safety, ModelOutcome::Pass { .. }), "{safety:?}");
    assert!(
        matches!(liveness, LivenessOutcome::Pass { .. }),
        "{liveness:?}"
    );
    for (mutant, expected) in [
        (Mutant::KeepTrashedInFts, "FTS5 index disagrees"),
        (Mutant::LeakUncertainSearch, "visible search disagrees"),
        (Mutant::PublishAfterPreCommitIo, "published workspace disagrees"),
        (Mutant::SkipUncertainLatch, "published workspace disagrees"),
    ] {
        let outcome = explore_bfs(&SqliteStoreModel(mutant), MAX_STATES);
        let ModelOutcome::InvariantViolation {
            violation, trace, ..
        } = outcome
        else {
            panic!("{mutant:?} survived: {outcome:?}");
        };
        assert!(violation.contains(expected), "{mutant:?}: {violation}");
        eprintln!(
            "sqlite_store mutant {mutant:?}: {violation}, {} steps",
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
        std::env::temp_dir().join(format!("koe-sqlite-refine-{}-{nanos}", std::process::id()));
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

    let model = SqliteStoreModel(Mutant::Clean);
    let mut state = model.init()[0];
    for action in [
        Action::Transact(Change::Edit, Commit::Reject),
        Action::Transact(Change::Edit, Commit::PreCommitIo),
        Action::Transact(Change::Edit, Commit::Success),
        Action::Reopen,
        Action::Transact(Change::Trash, Commit::Success),
        Action::Reopen,
        Action::Transact(Change::Restore, Commit::Uncertain),
        Action::Reopen,
        Action::Transact(Change::Trash, Commit::Success),
        Action::Transact(Change::Purge, Commit::Success),
        Action::Transact(Change::Insert, Commit::Success),
        Action::Reopen,
        Action::Transact(Change::Preference, Commit::Success),
        Action::Transact(Change::Edit, Commit::Uncertain),
        Action::Reopen,
    ] {
        assert!(model.actions(&state).contains(&action), "{action:?}");
        if let Action::Transact(change, commit) = action {
            let fault = match commit {
                Commit::PreCommitIo => Some(FsFaultPoint::AtomicRename),
                Commit::Uncertain => Some(FsFaultPoint::StoreDirSync),
                Commit::Success | Commit::Reject => None,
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
                Commit::Success => result.unwrap(),
                Commit::Reject => assert!(matches!(result, Err(StoreError::Domain(_)))),
                Commit::PreCommitIo => assert!(matches!(result, Err(StoreError::Io(_)))),
                Commit::Uncertain => {
                    assert!(matches!(result, Err(StoreError::CommitUncertain(_))));
                    assert!(matches!(
                        store.transact(|w| {
                            w.set_ble_auto_connect(!w.ble_auto_connect());
                            Ok(())
                        }),
                        Err(StoreError::Unavailable)
                    ));
                }
            }
        } else {
            drop(store);
            store = ProductStore::open(&path).unwrap();
        }

        let next = model.step(&state, &action)[0];
        model
            .check_invariants(Some(&state), Some(&action), &next)
            .unwrap();
        assert_eq!(store.requires_reopen(), next.uncertain, "{action:?}");
        assert_eq!(
            store.last_record_write_count(),
            usize::from(next.last_record_writes),
            "{action:?}"
        );
        assert_eq!(
            store
                .record("a")
                .map(|record| {
                    let text = &record.aggregate.spine.first().unwrap().text;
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
            assert_eq!(
                !hits.is_empty(),
                next.published_search == Some(text),
                "{action:?}"
            );
        }
        assert_eq!(
            store.search(&SearchScope::All, "anchor", 10).unwrap().len(),
            1
        );
        state = next;
    }
}

#[test]
fn narrow_transactions_refine_index_model_with_zero_full_hydration_when_healthy() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "koe-sqlite-narrow-refine-{}-{nanos}",
        std::process::id()
    ));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(path.clone());
    {
        let mut store = ProductStore::open(&path).unwrap();
        store
            .transact(|workspace| {
                for idx in 0..80 {
                    append(workspace, &format!("filler-{idx:02}"), "background")?;
                }
                Ok(())
            })
            .unwrap();
    }
    let mut store = ProductStore::open(&path).unwrap();
    assert_eq!(store.hydrated_cache_len(), 0);
    assert_eq!(store.full_hydration_count(), 0);
    store
        .transact_records(&["a", "stable"], |workspace| {
            append(workspace, "a", "alpha")?;
            append(workspace, "stable", "anchor")
        })
        .unwrap();
    assert_eq!(store.full_hydration_count(), 0);
    assert_eq!(store.hydrated_cache_len(), 2);

    let model = SqliteStoreModel(Mutant::Clean);
    let mut state = model.init()[0];
    for action in [
        Action::Transact(Change::Edit, Commit::Reject),
        Action::Transact(Change::Edit, Commit::PreCommitIo),
        Action::Transact(Change::Edit, Commit::Success),
        Action::Reopen,
        Action::Transact(Change::Trash, Commit::Success),
        Action::Reopen,
        Action::Transact(Change::Restore, Commit::Uncertain),
        Action::Reopen,
        Action::Transact(Change::Trash, Commit::Success),
        Action::Transact(Change::Purge, Commit::Success),
        Action::Transact(Change::Insert, Commit::Success),
        Action::Reopen,
        Action::Transact(Change::Preference, Commit::Success),
        Action::Transact(Change::Edit, Commit::Uncertain),
        Action::Reopen,
    ] {
        assert!(model.actions(&state).contains(&action), "{action:?}");
        if let Action::Transact(change, commit) = action {
            let hydrations_before = store.full_hydration_count();
            let fault = match commit {
                Commit::PreCommitIo => Some(FsFaultPoint::AtomicRename),
                Commit::Uncertain => Some(FsFaultPoint::StoreDirSync),
                Commit::Success | Commit::Reject => None,
            };
            let _guard = fault.map(|point| arm_fs_fault(point, 0, "modeled narrow transaction"));
            let target = state.published.next(change).record;
            let mutate = |workspace: &mut ProductWorkspace| {
                apply_change(workspace, change, target)?;
                if commit == Commit::Reject {
                    return Err(ProductError::UnknownRecord);
                }
                Ok(())
            };
            let result = match change {
                Change::Preference => store.transact_meta_and_items(mutate),
                Change::Purge => store.transact_purge(&["a"], mutate),
                Change::Insert | Change::Edit | Change::Trash | Change::Restore => {
                    store.transact_records(&["a"], mutate)
                }
            };
            assert_eq!(
                store.full_hydration_count(),
                hydrations_before,
                "narrow transaction must never trigger full hydration: {action:?}"
            );
            match commit {
                Commit::Success => result.unwrap(),
                Commit::Reject => assert!(matches!(result, Err(StoreError::Domain(_)))),
                Commit::PreCommitIo => assert!(matches!(result, Err(StoreError::Io(_)))),
                Commit::Uncertain => {
                    assert!(matches!(result, Err(StoreError::CommitUncertain(_))));
                    assert!(matches!(
                        store.transact_meta_and_items(|w| {
                            w.set_ble_auto_connect(!w.ble_auto_connect());
                            Ok(())
                        }),
                        Err(StoreError::Unavailable)
                    ));
                }
            }
        } else {
            drop(store);
            store = ProductStore::open(&path).unwrap();
            assert_eq!(store.full_hydration_count(), 0);
        }

        let next = model.step(&state, &action)[0];
        model
            .check_invariants(Some(&state), Some(&action), &next)
            .unwrap();
        assert_eq!(store.requires_reopen(), next.uncertain, "{action:?}");
        assert_eq!(
            store.last_record_write_count(),
            usize::from(next.last_record_writes),
            "{action:?}"
        );
        let hydrations_before_reads = store.full_hydration_count();
        assert_eq!(
            store
                .record("a")
                .map(|record| {
                    let text = &record.aggregate.spine.first().unwrap().text;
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
            assert_eq!(
                !hits.is_empty(),
                next.published_search == Some(text),
                "{action:?}"
            );
        }
        assert_eq!(
            store.search(&SearchScope::All, "anchor", 10).unwrap().len(),
            1
        );
        if !next.uncertain {
            assert_eq!(store.full_hydration_count(), hydrations_before_reads);
        }
        state = next;
    }
}
