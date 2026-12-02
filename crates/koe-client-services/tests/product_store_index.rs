#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use koe_client_base::fault_injection::{arm_fs_fault, check, FsFaultPoint};
use koe_client_services::product_store::{ProductStore, StoreError, PRODUCT_WORKSPACE_FILE};
use koe_engine::domain::SegmentId;
use koe_engine::product::{ProductError, ProductWorkspace, RecordOrigin, SearchScope, SourceRef};

const CACHE: &str = "search-index.cache";

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "koe-store-index-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn open(&self) -> ProductStore {
        ProductStore::open(&self.0).unwrap()
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn insert(workspace: &mut ProductWorkspace, id: &str) -> Result<(), ProductError> {
    workspace.insert_record(id.into(), id.into(), RecordOrigin::Note, 0, 100, 0)?;
    Ok(())
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        record_id: id.into(),
        segment_id: SegmentId::new(1).unwrap(),
    }
}

fn replace(store: &mut ProductStore, text: &str) -> Result<(), StoreError> {
    store.transact(|workspace| {
        workspace.edit_segment_text(&source("a"), text)?;
        Ok(())
    })
}

fn seed(dir: &Directory) -> ProductStore {
    let mut store = dir.open();
    store
        .transact(|workspace| {
            insert(workspace, "a")?;
            workspace.append_transcript("a", "alpha", 0, 100, "manual")?;
            Ok(())
        })
        .unwrap();
    store
}

#[test]
fn damaged_cache_rebuilds_without_touching_workspace() {
    let dir = Directory::new();
    let mut store = seed(&dir);
    let cache_path = dir.0.join(CACHE);
    let old = fs::read(&cache_path).expect("a committed store must persist its derived index");
    replace(&mut store, "bravo").unwrap();
    drop(store);
    let current = fs::read(&cache_path).unwrap();
    let primary_path = dir.0.join(PRODUCT_WORKSPACE_FILE);
    let primary = fs::read(&primary_path).unwrap();
    let mut bad_magic = current.clone();
    bad_magic[0] ^= 1;
    let mut bad_version = current.clone();
    bad_version[8] ^= 1;
    let mut bad_body = current.clone();
    let middle = bad_body.len() * 3 / 4;
    bad_body[middle] ^= 1;
    let mut bad_digest = current.clone();
    bad_digest[20] ^= 1;
    for damaged in [
        &old[..],
        &current[..current.len() - 1],
        &bad_magic,
        &bad_version,
        &bad_digest,
        &bad_body,
    ] {
        fs::write(&cache_path, damaged).unwrap();
        let reopened = dir.open();
        assert_eq!(fs::read(&cache_path).unwrap(), current);
        assert_eq!(fs::read(&primary_path).unwrap(), primary);
        assert_text(&reopened, "bravo", "alpha");
    }

    let guard = arm_fs_fault(
        FsFaultPoint::SearchIndexCacheWrite,
        0,
        "valid cache must be reused",
    );
    let reopened = dir.open();
    assert_text(&reopened, "bravo", "alpha");
    assert!(check(FsFaultPoint::SearchIndexCacheWrite).is_err());
    drop(guard);
    drop(reopened);

    // The revision alone cannot identify the live corpus of a restored snapshot.
    let mut saved: serde_json::Value = serde_json::from_slice(&primary).unwrap();
    saved["records"][0]["segments"][0]["text"] = "charlie".into();
    let restored = serde_json::to_vec(&saved).unwrap();
    fs::write(&primary_path, &restored).unwrap();
    let reopened = dir.open();
    assert_text(&reopened, "charlie", "bravo");
    let updated = fs::read(&cache_path).unwrap();
    assert_eq!(&updated[12..20], &current[12..20]);
    assert_ne!(updated, current);
    assert_eq!(fs::read(&primary_path).unwrap(), restored);
}

fn assert_text(store: &ProductStore, present: &str, absent: &str) {
    let hits = store.search(&SearchScope::All, present, 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].quote, present);
    assert!(store
        .search(&SearchScope::All, absent, 10)
        .unwrap()
        .is_empty());
}

#[test]
fn primary_and_derived_faults_preserve_commit_boundaries() {
    let dir = Directory::new();
    let mut store = seed(&dir);
    let cache = dir.0.join(CACHE);
    let primary = dir.0.join(PRODUCT_WORKSPACE_FILE);
    let initial_cache = fs::read(&cache).unwrap();
    let initial_primary = fs::read(&primary).unwrap();
    let initial_version = store.workspace().record_version("a");
    let rejected = store.transact(|workspace| {
        workspace.edit_segment_text(&source("a"), "rejected")?;
        Err::<(), _>(ProductError::UnknownRecord)
    });
    assert!(matches!(rejected, Err(StoreError::Domain(_))));
    assert_eq!(store.workspace().record_version("a"), initial_version);
    assert_eq!(fs::read(&cache).unwrap(), initial_cache);
    assert_eq!(fs::read(&primary).unwrap(), initial_primary);
    assert_text(&store, "alpha", "rejected");

    let fault = arm_fs_fault(FsFaultPoint::AtomicRename, 0, "primary rename");
    assert!(matches!(
        replace(&mut store, "bravo"),
        Err(StoreError::Io(_))
    ));
    drop(fault);
    assert!(!store.requires_reopen());
    assert_eq!(store.workspace().record_version("a"), initial_version);
    assert_eq!(fs::read(&cache).unwrap(), initial_cache);
    assert_eq!(fs::read(&primary).unwrap(), initial_primary);
    assert_text(&store, "alpha", "bravo");

    let fault = arm_fs_fault(FsFaultPoint::SearchIndexCacheWrite, 0, "derived write");
    replace(&mut store, "charlie").unwrap();
    drop(fault);
    assert!(!store.requires_reopen());
    assert_eq!(fs::read(&cache).unwrap(), initial_cache);
    assert_ne!(fs::read(&primary).unwrap(), initial_primary);
    assert_text(&store, "charlie", "bravo");
    drop(store);
    let mut store = dir.open();
    assert_text(&store, "charlie", "alpha");
    let repaired_cache = fs::read(&cache).unwrap();
    assert_ne!(repaired_cache, initial_cache);

    let fault = arm_fs_fault(FsFaultPoint::StoreDirSync, 0, "primary directory sync");
    assert!(matches!(
        replace(&mut store, "delta"),
        Err(StoreError::CommitUncertain(_))
    ));
    drop(fault);
    assert!(store.requires_reopen());
    assert_text(&store, "charlie", "delta");
    assert_eq!(fs::read(&cache).unwrap(), repaired_cache);
    assert!(matches!(
        replace(&mut store, "echo"),
        Err(StoreError::Unavailable)
    ));
    drop(store);
    let store = dir.open();
    assert_text(&store, "delta", "charlie");
    assert_ne!(fs::read(&cache).unwrap(), repaired_cache);
}

#[test]
fn incremental_store_search_matches_full_rebuild_after_seeded_mutations() {
    let dir = Directory::new();
    let mut store = dir.open();
    let mut random = 7u32;
    for step in 0..100 {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let id = ["a", "b", "c", "d", "e"][(random >> 16) as usize % 5];
        store
            .transact(|workspace| {
                let Some(record) = workspace.record(id) else {
                    insert(workspace, id)?;
                    workspace.append_transcript(id, "北京计划 Running alpha", 0, 100, "manual")?;
                    return Ok(());
                };
                if !record.is_live() {
                    if random.is_multiple_of(3) {
                        workspace.purge_record(id)?;
                    } else {
                        workspace.restore_record(id)?;
                    }
                    return Ok(());
                }
                match random % 6 {
                    0 => workspace.trash_record(id, 200)?,
                    1 => {
                        workspace.edit_segment_text(&source(id), "上海计划 runs beta")?;
                    }
                    2 => {
                        workspace.set_segment_speaker(&source(id), Some("SpeakerAlice"))?;
                    }
                    3 => {
                        if record.aggregate.spine.segments()[0].speaker.as_deref()
                            == Some("SpeakerAlice")
                        {
                            workspace.rename_speaker(id, "SpeakerAlice", "SpeakerBob")?;
                        }
                    }
                    4 => {
                        workspace.append_transcript(
                            id,
                            "计划 alpha alpha longer text",
                            0,
                            100,
                            "manual",
                        )?;
                    }
                    _ => workspace.rename_record(id, "updated title")?,
                }
                Ok(())
            })
            .unwrap();
        if step % 11 == 0 {
            drop(store);
            store = dir.open();
        }
        for scope in [SearchScope::All, SearchScope::Record(id.into())] {
            for query in [
                "计划 alpha",
                "Running",
                "SpeakerAlice",
                "SpeakerBob",
                "上海",
                "我们",
                "",
            ] {
                for limit in [0, 1, 8] {
                    assert_eq!(
                        store.search(&scope, query, limit),
                        store.workspace().search(&scope, query, limit),
                        "step={step} scope={scope:?} query={query} limit={limit}"
                    );
                }
            }
        }
    }
}

#[test]
fn one_record_reencoded_in_ten_thousand_segment_workspace() {
    let dir = Directory::new();
    let mut store = dir.open();
    let start = Instant::now();
    store
        .transact(|workspace| {
            for n in 0..200 {
                let id = format!("record-{n:03}");
                insert(workspace, &id)?;
                for offset in 0..50 {
                    workspace.append_transcript(
                        &id,
                        &format!("会议记录 budget plans team{n} segment{offset}"),
                        offset * 100,
                        offset * 100 + 100,
                        "manual",
                    )?;
                }
            }
            Ok(())
        })
        .unwrap();
    let seed_time = start.elapsed();
    assert_eq!(store.last_record_encode_misses(), 200);
    let start = Instant::now();
    store
        .transact(|workspace| {
            workspace.edit_segment_text(&source("record-017"), "needle 稀有词")?;
            Ok(())
        })
        .unwrap();
    let update_time = start.elapsed();
    assert_eq!(store.last_record_encode_misses(), 1);
    let start = Instant::now();
    let hits = store.search(&SearchScope::All, "needle", 10).unwrap();
    let search_time = start.elapsed();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source, source("record-017"));
    let start = Instant::now();
    assert_eq!(
        store
            .workspace()
            .search(&SearchScope::All, "needle", 10)
            .unwrap(),
        hits
    );
    let full_search_time = start.elapsed();
    assert_eq!(
        store.search(&SearchScope::All, "会议 budget", 10),
        store
            .workspace()
            .search(&SearchScope::All, "会议 budget", 10)
    );
    eprintln!(
        "200 records / 10,000 segments; 199 JSON cache hits, 1 miss; seed={seed_time:?}, update={update_time:?}, selective search={search_time:?}, full rebuild and search={full_search_time:?}"
    );
    drop(store);
    assert_text(&dir.open(), "needle 稀有词", "unmatched");
}

#[test]
fn replacing_workspace_with_a_same_revision_branch_invalidates_both_caches() {
    let dir = Directory::new();
    let mut store = seed(&dir);
    let mut branch = store.workspace().clone();
    branch.edit_segment_text(&source("a"), "charlie").unwrap();
    replace(&mut store, "bravo").unwrap();
    assert_eq!(branch.revision(), store.workspace().revision());
    assert_ne!(
        branch.record_version("a"),
        store.workspace().record_version("a")
    );

    store
        .transact(|workspace| {
            *workspace = branch;
            Ok(())
        })
        .unwrap();
    assert_eq!(store.last_record_encode_misses(), 1);
    assert_text(&store, "charlie", "bravo");
    drop(store);
    assert_text(&dir.open(), "charlie", "bravo");
}
