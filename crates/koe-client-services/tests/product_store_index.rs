#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use koe_client_base::fault_injection::{arm_fs_fault, check, FsFaultPoint};
use koe_client_services::product_store::{ProductStore, StoreError, PRODUCT_WORKSPACE_FILE};
use koe_engine::domain::SegmentId;
use koe_engine::product::{
    ProductError, ProductRecord, ProductWorkspace, RecordOrigin, SearchScope, SourceRef,
};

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
    for damaged in [
        &old[..],
        &current[..current.len() - 1],
        &bad_magic,
        &bad_version,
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
    let initial_ptr = store.record("a").unwrap() as *const ProductRecord as usize;
    let initial_revision = store.state().revision;
    let rejected = store.transact(|workspace| {
        workspace.edit_segment_text(&source("a"), "rejected")?;
        Err::<(), _>(ProductError::UnknownRecord)
    });
    assert!(matches!(rejected, Err(StoreError::Domain(_))));
    assert_eq!(
        store.record("a").unwrap() as *const ProductRecord as usize,
        initial_ptr
    );
    assert_eq!(store.state().revision, initial_revision);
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
    assert_eq!(
        store.record("a").unwrap() as *const ProductRecord as usize,
        initial_ptr
    );
    assert_eq!(store.state().revision, initial_revision);
    assert_eq!(fs::read(&cache).unwrap(), initial_cache);
    assert_eq!(fs::read(&primary).unwrap(), initial_primary);
    assert_text(&store, "alpha", "bravo");

    let fault = arm_fs_fault(FsFaultPoint::SearchIndexCacheWrite, 0, "derived write");
    replace(&mut store, "charlie").unwrap();
    drop(fault);
    assert!(!store.requires_reopen());
    assert!(!cache.exists());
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
    let mut oracle = ProductWorkspace::new();
    let mut random = 7u32;
    for step in 0..100 {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let id = ["a", "b", "c", "d", "e"][(random >> 16) as usize % 5];
        let mutate = |workspace: &mut ProductWorkspace| -> Result<(), ProductError> {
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
                    if record.aggregate.spine.first().unwrap().speaker.as_deref()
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
        };
        store.transact(mutate).unwrap();
        mutate(&mut oracle).unwrap();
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
                "updated title",
                "上海",
                "我们",
                "",
            ] {
                for limit in [0, 1, 8] {
                    assert_eq!(
                        store.search(&scope, query, limit),
                        oracle.search(&scope, query, limit),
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
    let mut oracle = ProductWorkspace::new();
    let seed_records = |workspace: &mut ProductWorkspace| -> Result<(), ProductError> {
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
    };
    let start = Instant::now();
    store.transact(seed_records).unwrap();
    let seed_time = start.elapsed();
    seed_records(&mut oracle).unwrap();
    assert_eq!(store.last_record_encode_misses(), 200);
    let start = Instant::now();
    store
        .transact(|workspace| {
            workspace.edit_segment_text(&source("record-017"), "needle 稀有词")?;
            Ok(())
        })
        .unwrap();
    let update_time = start.elapsed();
    oracle
        .edit_segment_text(&source("record-017"), "needle 稀有词")
        .unwrap();
    assert_eq!(store.last_record_encode_misses(), 1);
    let start = Instant::now();
    let hits = store.search(&SearchScope::All, "needle", 10).unwrap();
    let search_time = start.elapsed();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source, source("record-017"));
    let start = Instant::now();
    assert_eq!(
        oracle.search(&SearchScope::All, "needle", 10).unwrap(),
        hits
    );
    let full_search_time = start.elapsed();
    assert_eq!(
        store.search(&SearchScope::All, "会议 budget", 10),
        oracle.search(&SearchScope::All, "会议 budget", 10)
    );
    eprintln!(
        "200 records / 10,000 segments; 199 JSON cache hits, 1 miss; seed={seed_time:?}, update={update_time:?}, selective search={search_time:?}, full rebuild and search={full_search_time:?}"
    );
    #[cfg(unix)]
    let identity = cache_identity(&dir);
    store
        .transact(|workspace| {
            workspace.set_ble_auto_connect(!workspace.ble_auto_connect());
            Ok(())
        })
        .unwrap();
    assert_eq!(store.last_record_encode_misses(), 0);
    #[cfg(unix)]
    assert_eq!(cache_identity(&dir), identity);
    drop(store);
    let reopened = dir.open();
    #[cfg(unix)]
    assert_eq!(cache_identity(&dir), identity);
    assert_text(&reopened, "needle 稀有词", "unmatched");
}

#[test]
fn replacing_workspace_with_a_same_revision_branch_invalidates_both_caches() {
    let dir = Directory::new();
    let mut store = seed(&dir);
    let mut branch = ProductWorkspace::new();
    insert(&mut branch, "a").unwrap();
    branch
        .append_transcript("a", "alpha", 0, 100, "manual")
        .unwrap();
    branch.edit_segment_text(&source("a"), "charlie").unwrap();
    replace(&mut store, "bravo").unwrap();
    assert_eq!(branch.revision(), store.state().revision);
    assert_ne!(
        branch.record("a").unwrap().aggregate.spine.first().unwrap().text,
        store
            .record("a")
            .unwrap()
            .aggregate
            .spine
            .first()
            .unwrap()
            .text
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

#[cfg(unix)]
#[test]
fn cache_starts_private_and_repairs_broad_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = Directory::new();
    let store = seed(&dir);
    drop(store);
    let path = dir.0.join(CACHE);
    let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    let created_mode = mode();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let reopened = dir.open();
    assert_text(&reopened, "alpha", "unmatched");
    assert_eq!((created_mode, mode()), (0o600, 0o600));
}

#[test]
fn failed_refresh_removes_cached_terms_after_trash_and_purge() {
    let dir = Directory::new();
    let mut store = seed(&dir);
    let path = dir.0.join(CACHE);
    assert!(fs::read(&path)
        .unwrap()
        .windows(5)
        .any(|word| word == b"alpha"));
    let fault = arm_fs_fault(FsFaultPoint::SearchIndexCacheWrite, 0, "trash refresh");
    store
        .transact(|workspace| workspace.trash_record("a", 100))
        .unwrap();
    drop(fault);
    assert!(!path.exists(), "the old on-disk terms must be unlinked");
    assert!(store
        .search(&SearchScope::All, "alpha", 10)
        .unwrap()
        .is_empty());
    let fault = arm_fs_fault(FsFaultPoint::SearchIndexCacheWrite, 0, "purge refresh");
    store
        .transact(|workspace| workspace.purge_record("a"))
        .unwrap();
    drop(fault);
    assert!(!path.exists());
    drop(store);
    let reopened = dir.open();
    assert!(reopened.record("a").is_none());
    assert!(reopened
        .search(&SearchScope::All, "alpha", 10)
        .unwrap()
        .is_empty());
}

#[cfg(unix)]
fn cache_identity(dir: &Directory) -> (u64, std::time::SystemTime) {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(dir.0.join(CACHE)).unwrap();
    (meta.ino(), meta.modified().unwrap())
}

#[cfg(unix)]
#[test]
fn ask_recovery_canonicalizes_legacy_records_without_refreshing_search_cache() {
    let dir = Directory::new();
    let mut store = seed(&dir);
    let seed_ask = |workspace: &mut ProductWorkspace| -> Result<(), ProductError> {
        insert(workspace, "b")?;
        workspace.append_transcript("b", "escapes: \\ \" { } [ ]", 0, 100, "manual")?;
        assert!(workspace
            .begin_ask(SearchScope::All, "alpha", 100)?
            .is_some());
        Ok(())
    };
    store.transact(seed_ask).unwrap();
    let mut recovered = ProductWorkspace::new();
    insert(&mut recovered, "a").unwrap();
    recovered
        .append_transcript("a", "alpha", 0, 100, "manual")
        .unwrap();
    seed_ask(&mut recovered).unwrap();
    let version = recovered.record_version("a");
    let other_version = recovered.record_version("b");
    assert!(recovered.interrupt_pending());
    assert_eq!(recovered.record_version("a"), version);
    assert_eq!(recovered.record_version("b"), other_version);

    let identity = cache_identity(&dir);
    let primary_path = dir.0.join(PRODUCT_WORKSPACE_FILE);
    let before: serde_json::Value =
        serde_json::from_slice(&fs::read(&primary_path).unwrap()).unwrap();
    drop(store);

    let mut legacy = before.clone();
    legacy["records"][0]["coarse_place"] = serde_json::json!("legacy location");
    legacy["records"][0]["selected_format"] = serde_json::json!("legacy format");
    fs::write(&primary_path, serde_json::to_vec(&legacy).unwrap()).unwrap();

    let mut reopened = dir.open();
    assert!(reopened.state().pending_ask.is_none());
    assert_eq!(cache_identity(&dir), identity);
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(&primary_path).unwrap()).unwrap();
    assert!(after["records"][0].get("coarse_place").is_none());
    assert!(after["records"][0].get("selected_format").is_none());
    assert_eq!(after["records"], before["records"]);
    assert!(after["ask"]["pending"].is_null());

    reopened
        .transact(|workspace| {
            workspace.set_ble_auto_connect(!workspace.ble_auto_connect());
            Ok(())
        })
        .unwrap();
    assert_eq!(reopened.last_record_encode_misses(), 0);
    assert_eq!(cache_identity(&dir), identity);
    assert_text(&reopened, "alpha", "unmatched");
}

#[cfg(unix)]
#[test]
fn analysis_recovery_fills_json_cache_without_refreshing_search_cache() {
    use koe_engine::product::{AnalysisStage, AnalysisState};

    let dir = Directory::new();
    let mut store = seed(&dir);
    store
        .transact(|workspace| {
            insert(workspace, "b")?;
            workspace.append_transcript("b", "stable", 0, 100, "manual")?;
            workspace.begin_analysis("a", AnalysisStage::Transcribing)?;
            Ok(())
        })
        .unwrap();
    let identity = cache_identity(&dir);
    drop(store);

    let mut reopened = dir.open();
    assert!(matches!(
        reopened.record("a").unwrap().analysis,
        AnalysisState::Interrupted { .. }
    ));
    assert_eq!(reopened.last_record_encode_misses(), 2);
    reopened
        .transact(|workspace| {
            workspace.set_ble_auto_connect(!workspace.ble_auto_connect());
            Ok(())
        })
        .unwrap();
    assert_eq!(reopened.last_record_encode_misses(), 0);
    assert_eq!(cache_identity(&dir), identity);
    assert_text(&reopened, "stable", "unmatched");
}

#[test]
fn purge_retries_cache_cleanup_after_refresh_and_unlink_both_fail() {
    let dir = Directory::new();
    let mut store = seed(&dir);
    let path = dir.0.join(CACHE);
    let stale = fs::read(&path).unwrap();
    assert!(stale.windows(b"alpha".len()).any(|word| word == b"alpha"));

    let write_fault = arm_fs_fault(FsFaultPoint::SearchIndexCacheWrite, 0, "refresh failed");
    let remove_fault = arm_fs_fault(FsFaultPoint::SearchIndexCacheRemove, 0, "unlink denied");
    store
        .transact(|workspace| workspace.trash_record("a", 100))
        .unwrap();
    assert!(
        check(FsFaultPoint::SearchIndexCacheRemove).is_ok(),
        "unlink fault must fire"
    );
    drop(remove_fault);
    drop(write_fault);
    assert_eq!(fs::read(&path).unwrap(), stale);
    assert!(store
        .search(&SearchScope::All, "alpha", 10)
        .unwrap()
        .is_empty());

    store
        .transact(|workspace| workspace.purge_record("a"))
        .unwrap();
    assert!(store.record("a").is_none());
    assert!(!fs::read(&path)
        .unwrap()
        .windows(b"alpha".len())
        .any(|word| word == b"alpha"));
}

#[test]
fn title_search_survives_rename_and_v2_cache_rebuild_without_rewriting_workspace() {
    let dir = Directory::new();
    let mut store = seed(&dir);
    let primary = dir.0.join(PRODUCT_WORKSPACE_FILE);
    let cache = dir.0.join(CACHE);
    store
        .transact(|workspace| workspace.rename_record("a", "A股 OrionQueries"))
        .unwrap();
    assert_eq!(
        store
            .search(&SearchScope::All, "A股 query", 10)
            .unwrap()
            .len(),
        1
    );
    let before_rename = fs::read(&cache).unwrap();
    store
        .transact(|workspace| workspace.rename_record("a", "B站 预算税"))
        .unwrap();
    assert_text(&store, "alpha", "A股 query");
    assert_eq!(store.search(&SearchScope::All, "B站", 10).unwrap().len(), 1);
    drop(store);

    let saved = fs::read(&primary).unwrap();
    let version_three = fs::read(&cache).unwrap();
    assert_ne!(before_rename, version_three);
    // Give v2 framing a valid checksum so reopening must reject the version.
    let mut v2 = version_three.clone();
    v2[8..12].copy_from_slice(&2u32.to_le_bytes());
    let body_end = v2.len() - 32;
    let checksum = koe_engine::hash::sha256(&v2[..body_end]);
    v2[body_end..].copy_from_slice(&checksum);
    fs::write(&cache, v2).unwrap();
    let reopened = dir.open();
    assert_eq!(
        reopened.search(&SearchScope::All, "税", 10).unwrap()[0].quote,
        "alpha"
    );
    assert_eq!(fs::read(&cache).unwrap(), version_three);
    assert_eq!(fs::read(&primary).unwrap(), saved);
    drop(reopened);

    let guard = arm_fs_fault(
        FsFaultPoint::SearchIndexCacheWrite,
        0,
        "valid v3 must be reused",
    );
    let reopened = dir.open();
    assert_eq!(
        reopened.search(&SearchScope::All, "B站", 10).unwrap().len(),
        1
    );
    assert!(check(FsFaultPoint::SearchIndexCacheWrite).is_err());
    drop(guard);
    drop(reopened);

    let mut snapshot: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    snapshot["records"][0]["title"] = "A股 预算税".into();
    let restored = serde_json::to_vec(&snapshot).unwrap();
    fs::write(&primary, &restored).unwrap();
    let reopened = dir.open();
    assert_eq!(
        reopened.search(&SearchScope::All, "A股", 10).unwrap().len(),
        1
    );
    assert!(reopened
        .search(&SearchScope::All, "B站", 10)
        .unwrap()
        .is_empty());
    assert_ne!(fs::read(&cache).unwrap(), version_three);
    assert_eq!(fs::read(&primary).unwrap(), restored);
}

#[test]
fn existing_periodic_wage_ratio_minutes_reopen_byte_exactly() {
    assert_existing_ratio_minutes_reopen_byte_exactly("按工资的 15% 这一比例逐月缴纳");
}

#[test]
fn existing_ticket_reimbursement_minutes_reopen_byte_exactly() {
    assert_existing_ratio_minutes_reopen_byte_exactly("按票价的80%计算机票报销金额，随工资发放。");
}

fn assert_existing_ratio_minutes_reopen_byte_exactly(text: &str) {
    use koe_engine::minutes::parse_meeting_minutes_json;
    use koe_engine::product::AnalysisStage;

    let dir = Directory::new();
    let mut store = seed(&dir);
    store.transact(|workspace| {
        let key = workspace.begin_analysis("a", AnalysisStage::Summarizing)?;
        let spine = &workspace.record("a").unwrap().aggregate.spine;
        let minutes = parse_meeting_minutes_json(
            r#"{"title":"核对","overview":"缴纳","topics":[{"text":"缴纳","sources":["S1"]}],"decisions":[],"actions":[],"questions":[]}"#,
            spine,
        ).unwrap();
        workspace.complete_summary(&key, minutes)
    }).unwrap();
    drop(store);

    let path = dir.0.join(PRODUCT_WORKSPACE_FILE);
    let mut snapshot: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    snapshot["records"][0]["segments"][0]["text"] = text.into();
    let mut minutes: serde_json::Value =
        serde_json::from_str(snapshot["records"][0]["minutes"].as_str().unwrap()).unwrap();
    minutes["topics"][0]["text"] = text.into();
    snapshot["records"][0]["minutes"] = minutes.to_string().into();
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    fs::write(&path, &bytes).unwrap();

    let reopened = dir.open();
    assert_eq!(
        reopened
            .record("a")
            .unwrap()
            .aggregate
            .minutes
            .as_ref()
            .unwrap()
            .topics[0]
            .title,
        text
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[test]
fn title_only_match_does_not_fan_out_across_every_segment() {
    let dir = Directory::new();
    let mut store = dir.open();
    let mut oracle = ProductWorkspace::new();
    let setup = |workspace: &mut ProductWorkspace| -> Result<(), ProductError> {
        let title = format!(
            "needle {}",
            (0..999)
                .map(|n| format!("term{n}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        workspace.insert_record("a".into(), title, RecordOrigin::Note, 0, 100, 0)?;
        for n in 0..1000 {
            workspace.append_transcript("a", "same body", n * 100, n * 100 + 100, "manual")?;
        }
        Ok(())
    };
    store.transact(setup).unwrap();
    setup(&mut oracle).unwrap();
    let hits = store.search(&SearchScope::All, "needle", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source.segment_id, SegmentId::new(1).unwrap());
    assert_eq!(
        oracle.search(&SearchScope::All, "needle", 10).unwrap(),
        hits
    );
    assert!(fs::metadata(dir.0.join(CACHE)).unwrap().len() < 100_000);
    drop(store);
    assert_eq!(
        dir.open().search(&SearchScope::All, "needle", 10).unwrap(),
        hits
    );
}

#[test]
fn streaming_finals_append_and_correct_the_search_index_without_duplicates() {
    use koe_engine::product::{AnalysisStage, TranscriptFinal};

    let dir = Directory::new();
    let mut store = dir.open();
    let mut oracle = ProductWorkspace::new();
    let begin = |workspace: &mut ProductWorkspace| -> Result<_, ProductError> {
        insert(workspace, "a")?;
        workspace.begin_analysis("a", AnalysisStage::Transcribing)
    };
    let key = store.transact(begin).unwrap();
    let oracle_key = begin(&mut oracle).unwrap();
    assert_eq!(key, oracle_key);
    for (final_id, text, speaker, start, title) in [
        ("f1", "alpha 北京计划", "Alice", 0, "originaltitle"),
        ("f2", "bravo 上海会议", "Bob", 100, "renamedtitle"),
        ("f2", "charlie 深圳预算", "Carol", 100, "renamedtitle"),
        ("f2", "charlie 深圳预算", "Diane", 101, "renamedtitle"),
        ("f3", "delta 新片段", "Frank", 200, "renamedtitle"),
    ] {
        let step = |workspace: &mut ProductWorkspace| -> Result<_, ProductError> {
            workspace.rename_record("a", title)?;
            if final_id == "f3" {
                // A growing transcript with a revised prefix is not a pure append.
                workspace.accept_transcript_with_speaker(
                    &key,
                    TranscriptFinal {
                        final_id: "f1",
                        text: "alpha 北京计划",
                        start_ms: 0,
                        end_ms: 99,
                        provider: "manual",
                        speaker: Some("Eve"),
                    },
                )?;
            }
            workspace.accept_transcript_with_speaker(
                &key,
                TranscriptFinal {
                    final_id,
                    text,
                    start_ms: start,
                    end_ms: start + 100,
                    provider: "manual",
                    speaker: Some(speaker),
                },
            )
        };
        let id = store.transact(step).unwrap();
        let oracle_id = step(&mut oracle).unwrap();
        assert_eq!(id, oracle_id);
        let count = match final_id {
            "f1" => 1,
            "f2" => 2,
            _ => 3,
        };
        assert_eq!(id, SegmentId::new(count).unwrap());
        let spine = &store
            .record("a")
            .unwrap()
            .aggregate
            .spine;
        assert_eq!(spine.len(), count as usize);
        for query in [
            "alpha",
            "Alice",
            "bravo",
            "Bob",
            "charlie",
            "Carol",
            "Diane",
            "Eve",
            "Frank",
            "delta",
            "北京计划",
            "上海会议",
            "深圳预算",
            "originaltitle",
            "renamedtitle",
        ] {
            for scope in [SearchScope::All, SearchScope::Record("a".into())] {
                assert_eq!(
                    store.search(&scope, query, 10).unwrap(),
                    oracle.search(&scope, query, 10).unwrap(),
                    "{final_id} {speaker} {scope:?} {query}"
                );
            }
        }
        for query in [text, speaker] {
            let hits = store.search(&SearchScope::All, query, 10).unwrap();
            assert_eq!(hits.len(), 1, "{query}");
            assert_eq!(hits[0].source.segment_id, id);
        }
        let cache = fs::read(dir.0.join(CACHE)).unwrap();
        let digest: [u8; 32] = cache[12..44].try_into().unwrap();
        let mut rebuilt = koe_engine::context::WorkspaceSearchIndex::default();
        rebuilt.upsert_spine("a", title, spine);
        assert_eq!(rebuilt.try_to_bytes(&digest).unwrap(), cache);
    }
    store
        .transact(|workspace| workspace.finish_transcription(&key))
        .unwrap();
    let cache = fs::read(dir.0.join(CACHE)).unwrap();
    drop(store);
    let store = dir.open();
    assert_eq!(fs::read(dir.0.join(CACHE)).unwrap(), cache);
    for old in [
        "bravo",
        "上海会议",
        "Bob",
        "Carol",
        "Alice",
        "originaltitle",
    ] {
        assert!(
            store.search(&SearchScope::All, old, 10).unwrap().is_empty(),
            "{old}"
        );
    }
    for query in [
        "charlie",
        "Diane",
        "深圳预算",
        "renamedtitle",
        "Eve",
        "Frank",
        "delta",
    ] {
        assert_eq!(
            store.search(&SearchScope::All, query, 10).unwrap().len(),
            1,
            "{query}"
        );
    }
}
