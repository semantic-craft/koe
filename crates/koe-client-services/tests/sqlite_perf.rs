#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use koe_client_services::product_store::{
    ProductStore, RecordQuery, SearchFilter, WORKSPACE_DB_FILE,
};
use koe_engine::domain::SegmentId;
use koe_engine::product::{
    ItemKind, RecordMode, RecordOrigin, ReviewDecision, SearchScope, SourceRef,
};

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "koe-sqlite-perf-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn percentile(sorted: &[f64], pct: usize) -> f64 {
    let idx = (sorted.len() * pct).div_ceil(100).saturating_sub(1);
    sorted[idx.min(sorted.len() - 1)]
}

fn summarize(label: &str, mut samples_ms: Vec<f64>) -> (f64, f64) {
    samples_ms.sort_by(f64::total_cmp);
    let p50 = percentile(&samples_ms, 50);
    let p95 = percentile(&samples_ms, 95);
    let p99 = percentile(&samples_ms, 99);
    let min = samples_ms[0];
    let max = samples_ms[samples_ms.len() - 1];
    println!(
        "{label}: n={} p50={p50:.3}ms p95={p95:.3}ms p99={p99:.3}ms min={min:.3}ms max={max:.3}ms",
        samples_ms.len()
    );
    (p50, p95)
}

#[test]
#[ignore = "run in release mode with --ignored --nocapture"]
fn sqlite_wal_fts5_3000_records_120000_segments_benchmark() {
    const RECORDS: usize = 3_000;
    const SEGMENTS_PER_RECORD: usize = 40;
    const TOTAL_SEGMENTS: usize = RECORDS * SEGMENTS_PER_RECORD;

    let dir = TempWorkspace::new("3k-120k");
    let seed_start = Instant::now();
    {
        let mut store = ProductStore::open(&dir.0).unwrap();
        store
            .transact(|w| {
                for r in 0..RECORDS {
                    let id = format!("record-{r:04}");
                    let title = if r == 1_234 {
                        format!("第{r}场架构评审 OrionQueries A股专项")
                    } else {
                        format!("第{r}场例会 季度项目规划")
                    };
                    w.insert_record(
                        id.clone(),
                        title,
                        RecordOrigin::Note,
                        0,
                        1_800_000_000 + r as u64 * 60,
                        (SEGMENTS_PER_RECORD as u64) * 5_000,
                    )?;
                    for s in 0..SEGMENTS_PER_RECORD {
                        let text = if r == 777 && s == 19 {
                            "核心结论：量子加密网关方案在灰度环境通过压力测试并准备上线。".to_string()
                        } else if r == 2_048 && s == 31 {
                            "Quarterly budget roadmap review confirmed milestone deliverables for team2048."
                                .to_string()
                        } else {
                            format!(
                                "第{r}场会议第{s}段记录：讨论产品交付节奏与研发排期，确认关键里程碑与预算对齐，record{r} segment{s} meeting transcript."
                            )
                        };
                        let start_ms = (s as u64) * 5_000;
                        w.append_transcript(&id, &text, start_ms, start_ms + 4_500, "qwen")?;
                    }
                }
                Ok(())
            })
            .unwrap();
    }
    let seed_ms = seed_start.elapsed().as_secs_f64() * 1000.0;

    {
        let settled = ProductStore::open(&dir.0).unwrap();
        assert_eq!(settled.hydrated_cache_len(), 0);
        assert_eq!(settled.query_headers(RecordQuery::All).len(), RECORDS);
    }

    let file_size_bytes = |name: &str| fs::metadata(dir.0.join(name)).map(|m| m.len()).unwrap_or(0);
    let to_mib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
    let steady_db_bytes = file_size_bytes(WORKSPACE_DB_FILE);
    let steady_wal_bytes = file_size_bytes("workspace.db-wal");
    let steady_shm_bytes = file_size_bytes("workspace.db-shm");
    println!(
        "seeded {RECORDS} records / {TOTAL_SEGMENTS} segments in {seed_ms:.1}ms | \
         steady workspace.db={steady_db_bytes} bytes ({:.2} MiB), wal={steady_wal_bytes} bytes ({:.2} MiB), shm={steady_shm_bytes} bytes ({:.2} MiB)",
        to_mib(steady_db_bytes),
        to_mib(steady_wal_bytes),
        to_mib(steady_shm_bytes),
    );

    let mut errors = 0usize;

    let mut open_samples = Vec::with_capacity(7);
    for _ in 0..7 {
        let start = Instant::now();
        let store = ProductStore::open(&dir.0).unwrap();
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(
            store.hydrated_cache_len(),
            0,
            "cold open must hydrate 0 full records"
        );
        let all = store.query_headers(RecordQuery::All);
        let seg_total: usize = all.iter().map(|r| r.segment_count()).sum();
        if all.len() != RECORDS || seg_total != TOTAL_SEGMENTS || store.hydrated_cache_len() != 0 {
            errors += 1;
        }
        black_box(&store);
        drop(store);
        open_samples.push(elapsed_ms);
    }
    summarize("cold_open", open_samples);

    let mut store = ProductStore::open(&dir.0).unwrap();

    let mut write_samples = Vec::with_capacity(25);
    for iter in 0..28usize {
        let seg_offset = (SEGMENTS_PER_RECORD + iter) as u64 * 5_000;
        let text = format!(
            "增量转写片段 #{iter}：实时会议补充确认 SQLite WAL 写入延迟与检索一致性。"
        );
        let start = Instant::now();
        let res = store.transact_record("record-1500", |w| {
            w.append_transcript(
                "record-1500",
                &text,
                seg_offset,
                seg_offset + 4_500,
                "qwen",
            )
        });
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        if res.is_err() || store.last_record_write_count() != 1 {
            errors += 1;
        }
        if iter >= 3 {
            write_samples.push(elapsed_ms);
        }
    }
    summarize("single_segment_append", write_samples);

    let queries = [
        ("量子加密网关", 1usize),
        ("OrionQueries A股", 1usize),
        ("Quarterly budget roadmap", 1usize),
        ("增量转写 SQLite WAL", 1usize),
    ];
    let mut search_samples = Vec::with_capacity(28);
    for _ in 0..7 {
        for &(query, min_hits) in &queries {
            let start = Instant::now();
            let res = store.search(&SearchScope::All, query, 20);
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            match res {
                Ok(hits) if hits.len() >= min_hits => {
                    black_box(hits);
                }
                _ => {
                    errors += 1;
                }
            }
            search_samples.push(elapsed_ms);
        }
    }
    let (search_p50, _) = summarize("fts5_search", search_samples);

    let mut broad_samples = Vec::with_capacity(14);
    for _ in 0..7 {
        for query in ["交付节奏 里程碑", "meeting transcript"] {
            let start = Instant::now();
            let res = store.search(&SearchScope::All, query, 20);
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            match res {
                Ok(hits) if hits.len() == 20 => {
                    black_box(hits);
                }
                _ => {
                    errors += 1;
                }
            }
            broad_samples.push(elapsed_ms);
        }
    }
    let (broad_p50, _) = summarize("fts5_broad_search", broad_samples);

    let mut record_scope_samples = Vec::with_capacity(28);
    let scoped = SearchScope::Record("record-1500".into());
    for _ in 0..7 {
        for query in ["增量转写 SQLite", "里程碑", "meeting transcript", "budget"] {
            let start = Instant::now();
            let res = store.search(&scoped, query, 20);
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            match res {
                Ok(hits) => {
                    black_box(hits);
                }
                Err(_) => {
                    errors += 1;
                }
            }
            record_scope_samples.push(elapsed_ms);
        }
    }
    summarize("record_scope_search", record_scope_samples);

    let mut ask_samples = Vec::with_capacity(12);
    for round in 0..3u64 {
        for (q_idx, &(query, _)) in queries.iter().enumerate() {
            let now = 1_900_000_000 + round * 100 + q_idx as u64;
            let start = Instant::now();
            let res = store.begin_ask(SearchScope::All, query, now, true);
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            match res {
                Ok(None) if store.hydrated_cache_len() <= 64 => {
                    black_box(store.state().revision);
                }
                _ => {
                    errors += 1;
                }
            }
            ask_samples.push(elapsed_ms);
        }
    }
    summarize("begin_ask_local", ask_samples);

    drop(store);
    let post_db_bytes = file_size_bytes(WORKSPACE_DB_FILE);
    let post_wal_bytes = file_size_bytes("workspace.db-wal");
    let post_shm_bytes = file_size_bytes("workspace.db-shm");
    println!(
        "post_run sizes | workspace.db={post_db_bytes} bytes ({:.2} MiB), wal={post_wal_bytes} bytes ({:.2} MiB), shm={post_shm_bytes} bytes ({:.2} MiB), errors={errors}",
        to_mib(post_db_bytes),
        to_mib(post_wal_bytes),
        to_mib(post_shm_bytes),
    );
    assert_eq!(errors, 0, "benchmark encountered {errors} errors");
    assert!(
        search_p50 < 5.0,
        "120k fts5_search p50 {search_p50:.3}ms exceeded 5.0ms budget"
    );
    assert!(
        broad_p50 < 5.0,
        "120k fts5_broad_search p50 {broad_p50:.3}ms exceeded 5.0ms budget"
    );
}

#[test]
#[ignore = "run in release mode with --ignored --nocapture"]
fn cold_lru_10000_records_400000_segments_zero_full_hydration() {
    const RECORDS: usize = 10_000;
    const SEGMENTS_PER_RECORD: usize = 40;
    const TOTAL_SEGMENTS: usize = RECORDS * SEGMENTS_PER_RECORD;
    const ITEMS: usize = 1_000;
    const ITERATIONS: usize = 15;

    let dir = TempWorkspace::new("10k-400k-zero-hydration");
    let seed_start = Instant::now();
    let item_ids: Vec<String> = {
        let mut store = ProductStore::open(&dir.0).unwrap();
        let seg1 = SegmentId::new(1).unwrap();
        store
            .transact(|w| {
                let mut created_items = Vec::with_capacity(ITEMS);
                for r in 0..RECORDS {
                    let id = format!("record-{r:05}");
                    w.insert_record(
                        id.clone(),
                        format!("第{r}场会议 季度复盘"),
                        RecordOrigin::Note,
                        0,
                        1_800_000_000 + r as u64 * 60,
                        (SEGMENTS_PER_RECORD as u64) * 5_000,
                    )?;
                    for s in 0..SEGMENTS_PER_RECORD {
                        let text = if s == 0 && r < 200 {
                            format!(
                                "唯一锚点 asktoken{r:05}：第{r}场会议确认交付排期与里程碑。"
                            )
                        } else {
                            format!(
                                "第{r}场会议第{s}段记录：常规进度同步与研发排期讨论 record{r} seg{s}."
                            )
                        };
                        let start_ms = (s as u64) * 5_000;
                        w.append_transcript(&id, &text, start_ms, start_ms + 4_500, "qwen")?;
                    }
                    if r < ITEMS {
                        let item_id = w.propose_item(
                            ItemKind::Task,
                            &format!("跟进事项 #{r}"),
                            vec![SourceRef {
                                record_id: id,
                                segment_id: seg1,
                            }],
                        )?;
                        created_items.push(item_id);
                    }
                }
                Ok(created_items)
            })
            .unwrap()
    };
    let seed_ms = seed_start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(item_ids.len(), ITEMS);

    {
        let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute_batch(
            "INSERT INTO record_search_fts(record_search_fts) VALUES('optimize');
             INSERT INTO record_title_fts(record_title_fts) VALUES('optimize');
             PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .unwrap();
    }

    let mut store = ProductStore::open(&dir.0).unwrap();
    assert_eq!(store.hydrated_cache_len(), 0);
    assert_eq!(store.full_hydration_count(), 0);
    let headers = store.query_headers(RecordQuery::All);
    assert_eq!(headers.len(), RECORDS);
    assert_eq!(
        headers.iter().map(|h| h.segment_count()).sum::<usize>(),
        TOTAL_SEGMENTS
    );
    assert_eq!(store.state().items.len(), ITEMS);
    println!(
        "seeded {RECORDS} records / {TOTAL_SEGMENTS} segments / {ITEMS} items in {seed_ms:.1}ms | cold_cache={} full_hydration_count={}",
        store.hydrated_cache_len(),
        store.full_hydration_count()
    );

    let mut errors = 0usize;

    let mut review_samples = Vec::with_capacity(ITERATIONS);
    for iter in 0..ITERATIONS {
        let item_id = &item_ids[500 + iter];
        let start = Instant::now();
        let res = store.transact_item(item_id, |w| {
            w.review_item(item_id, ReviewDecision::Accept)
        });
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        if res.is_err() || store.last_record_write_count() != 0 {
            errors += 1;
        }
        review_samples.push(elapsed_ms);
    }
    let (review_p50, review_p95) = summarize("review_item_cold", review_samples);

    let mut trash_samples = Vec::with_capacity(ITERATIONS);
    let mut restore_samples = Vec::with_capacity(ITERATIONS);
    for iter in 0..ITERATIONS {
        let rec_id = format!("record-{:05}", 2_000 + iter);
        let now_ms = 1_900_000_000_000 + iter as u64 * 1_000;
        let trash_start = Instant::now();
        let trash_res = store.transact_records(&[rec_id.as_str()], |w| {
            w.trash_record(&rec_id, now_ms)
        });
        let trash_ms = trash_start.elapsed().as_secs_f64() * 1000.0;
        if trash_res.is_err() || store.last_record_write_count() != 1 {
            errors += 1;
        }
        trash_samples.push(trash_ms);

        let restore_start = Instant::now();
        let restore_res = store.transact_records(&[rec_id.as_str()], |w| {
            w.restore_record(&rec_id)
        });
        let restore_ms = restore_start.elapsed().as_secs_f64() * 1000.0;
        if restore_res.is_err() || store.last_record_write_count() != 1 {
            errors += 1;
        }
        restore_samples.push(restore_ms);
    }
    let (trash_p50, trash_p95) = summarize("trash_record_cold", trash_samples);
    let (restore_p50, restore_p95) = summarize("restore_record_cold", restore_samples);

    let mut complete_ask_samples = Vec::with_capacity(ITERATIONS);
    for iter in 0..ITERATIONS {
        let query = format!("asktoken{:05}", 50 + iter);
        let now = 1_910_000_000 + iter as u64 * 10;
        let req = store
            .begin_ask(SearchScope::All, &query, now, false)
            .unwrap()
            .unwrap();
        let start = Instant::now();
        let res = store.complete_ask(req.operation, "已确认交付排期 [S1]。");
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        if res.is_err() || store.last_record_write_count() != 0 {
            errors += 1;
        }
        complete_ask_samples.push(elapsed_ms);
    }
    let (ask_p50, ask_p95) = summarize("complete_ask", complete_ask_samples);

    let mut provider_samples = Vec::with_capacity(ITERATIONS);
    for iter in 0..ITERATIONS {
        let model = format!("qwen-plus-iter-{iter}");
        let start = Instant::now();
        let res = store.transact_meta_and_items(|w| {
            let mut config = w.provider_configuration().clone();
            config.model = model;
            w.configure_provider(config)
        });
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        if res.is_err() || store.last_record_write_count() != 0 {
            errors += 1;
        }
        provider_samples.push(elapsed_ms);
    }
    let (provider_p50, provider_p95) = summarize("configure_provider", provider_samples);

    let full_hydrations = store.full_hydration_count();
    println!(
        "summary: full_hydration_count={full_hydrations} hydrated_cache_len={} errors={errors}",
        store.hydrated_cache_len()
    );
    assert_eq!(errors, 0, "benchmark encountered {errors} errors");
    assert_eq!(
        full_hydrations, 0,
        "zero full-DB hydrations permitted across narrow transactions"
    );
    for (label, p50, p95) in [
        ("review_item_cold", review_p50, review_p95),
        ("trash_record_cold", trash_p50, trash_p95),
        ("restore_record_cold", restore_p50, restore_p95),
        ("complete_ask", ask_p50, ask_p95),
        ("configure_provider", provider_p50, provider_p95),
    ] {
        assert!(p50 < 2.0, "{label} p50 {p50:.3}ms exceeded 2.0ms budget");
        assert!(p95 < 10.0, "{label} p95 {p95:.3}ms exceeded 10.0ms budget");
    }
}

#[test]
#[ignore = "run in release mode with --ignored --nocapture"]
fn fts5_two_stage_10000_records_400000_segments_benchmark() {
    const RECORDS: usize = 10_000;
    const SEGMENTS_PER_RECORD: usize = 40;
    const TOTAL_SEGMENTS: usize = RECORDS * SEGMENTS_PER_RECORD;

    let dir = TempWorkspace::new("10k-400k-fts5");
    let seed_start = Instant::now();
    {
        let mut store = ProductStore::open(&dir.0).unwrap();
        store
            .transact(|w| {
                for r in 0..RECORDS {
                    let id = format!("record-{r:05}");
                    let title = if r == 4_321 {
                        format!("第{r}场架构评审 OrionQueries A股专项")
                    } else {
                        format!("第{r}场例会 季度项目规划")
                    };
                    w.insert_record(
                        id.clone(),
                        title,
                        RecordOrigin::Note,
                        0,
                        1_800_000_000 + r as u64 * 60,
                        (SEGMENTS_PER_RECORD as u64) * 5_000,
                    )?;
                    for s in 0..SEGMENTS_PER_RECORD {
                        let text = if r == 2_777 && s == 19 {
                            "核心结论：量子加密网关方案在灰度环境通过压力测试并准备上线，确认交付节奏与关键里程碑。"
                                .to_string()
                        } else if r == 7_048 && s == 31 {
                            "Quarterly budget roadmap review confirmed milestone deliverables for team7048 meeting transcript."
                                .to_string()
                        } else {
                            format!(
                                "第{r}场会议第{s}段记录：讨论产品交付节奏与研发排期，确认关键里程碑与预算对齐，record{r} segment{s} meeting transcript."
                            )
                        };
                        let start_ms = (s as u64) * 5_000;
                        w.append_transcript(&id, &text, start_ms, start_ms + 4_500, "qwen")?;
                    }
                }
                Ok(())
            })
            .unwrap();
    }
    let seed_ms = seed_start.elapsed().as_secs_f64() * 1000.0;

    {
        let conn = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
        conn.execute_batch(
            "INSERT INTO record_search_fts(record_search_fts) VALUES('optimize');
             INSERT INTO record_title_fts(record_title_fts) VALUES('optimize');
             PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .unwrap();
    }

    let store = ProductStore::open(&dir.0).unwrap();
    assert_eq!(store.hydrated_cache_len(), 0);
    assert_eq!(store.full_hydration_count(), 0);
    println!("seeded {RECORDS} records / {TOTAL_SEGMENTS} segments in {seed_ms:.1}ms");

    let mut errors = 0usize;

    let selective_queries = [
        ("量子加密网关", "record-02777"),
        ("OrionQueries A股", "record-04321"),
        ("Quarterly budget roadmap", "record-07048"),
        ("交付节奏 量子加密", "record-02777"),
    ];
    let mut selective_samples = Vec::with_capacity(28);
    for _ in 0..7 {
        for &(query, expected_id) in &selective_queries {
            let start = Instant::now();
            let res = store.search(&SearchScope::All, query, 20);
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            match res {
                Ok(hits) if hits.first().is_some_and(|h| h.source.record_id == expected_id) => {
                    black_box(hits);
                }
                _ => {
                    errors += 1;
                }
            }
            selective_samples.push(elapsed_ms);
        }
    }
    let (selective_p50, _) = summarize("fts5_400k_selective_search", selective_samples);

    let mut broad_samples = Vec::with_capacity(14);
    for _ in 0..7 {
        for query in ["交付节奏 里程碑", "meeting transcript"] {
            let start = Instant::now();
            let res = store.search(&SearchScope::All, query, 20);
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            match res {
                Ok(hits) if hits.len() == 20 => {
                    black_box(hits);
                }
                _ => {
                    errors += 1;
                }
            }
            broad_samples.push(elapsed_ms);
        }
    }
    let (broad_p50, _) = summarize("fts5_400k_broad_search", broad_samples);

    let mut grouped_broad_samples = Vec::with_capacity(14);
    for _ in 0..7 {
        for query in ["交付节奏 里程碑", "meeting transcript"] {
            let start = Instant::now();
            let res = store.search_records_grouped(query, 20);
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            match res {
                Ok(hits) if hits.len() == 20 => {
                    black_box(hits);
                }
                _ => {
                    errors += 1;
                }
            }
            grouped_broad_samples.push(elapsed_ms);
        }
    }
    let (grouped_p50, _) = summarize("fts5_400k_grouped_broad_search", grouped_broad_samples);

    assert_eq!(errors, 0, "400k FTS5 benchmark encountered {errors} errors");
    assert!(
        selective_p50 < 5.0,
        "400k selective search p50 {selective_p50:.3}ms exceeded 5.0ms budget"
    );
    assert!(
        broad_p50 < 15.0,
        "400k broad search p50 {broad_p50:.3}ms exceeded 15.0ms budget"
    );
    assert!(
        grouped_p50 < 15.0,
        "400k grouped broad search p50 {grouped_p50:.3}ms exceeded 15.0ms budget"
    );
}

#[test]
#[ignore = "run in release mode with --ignored --nocapture"]
fn fts5_400k_historical_recall_and_filter_pushdown_benchmark() {
    const RECORDS: usize = 10_000;
    const SEGMENTS_PER_RECORD: usize = 40;
    const TOTAL_SEGMENTS: usize = RECORDS * SEGMENTS_PER_RECORD;

    let dir = TempWorkspace::new("10k-400k-history-recall");
    let seed_start = Instant::now();
    {
        let mut store = ProductStore::open(&dir.0).unwrap();
        store
            .transact(|w| {
                for r in 0..RECORDS {
                    let id = format!("record-{r:05}");
                    let mode = if r % 10 == 0 {
                        RecordMode::Meeting
                    } else if r % 5 == 0 {
                        RecordMode::AllDay
                    } else {
                        RecordMode::QuickNote
                    };
                    let created_at = 1_750_000_000 + (r as u64) * 300;
                    w.insert_record(
                        id.clone(),
                        format!("第{r}场例会 季度项目规划"),
                        RecordOrigin::Note,
                        0,
                        created_at,
                        (SEGMENTS_PER_RECORD as u64) * 5_000,
                    )?;
                    w.set_record_mode(&id, mode)?;
                    for s in 0..SEGMENTS_PER_RECORD {
                        let text = if r == 100 && s == 5 {
                            "凤凰计划核心决议：凤凰计划灰度窗口锁定，凤凰计划预算审批全部通过，确认交付节奏。"
                                .to_string()
                        } else if !(50..4_500).contains(&r) && s == 0 {
                            format!(
                                "第{r}场会议例行进度同步，背景提及凤凰计划排期，讨论常规研发事项 record{r} seg{s}."
                            )
                        } else if r == 100 && s == 12 {
                            "北极星方案最终结论：北极星方案架构定型，北极星方案性能验收通过。".to_string()
                        } else if r >= 6_000 && s < 3 {
                            format!(
                                "第{r}场会议第{s}段常规沟通，顺带提及北极星方案与一般研发进度 record{r} seg{s}."
                            )
                        } else {
                            format!(
                                "第{r}场会议第{s}段记录：常规进度同步与研发排期讨论 record{r} segment{s} meeting transcript."
                            )
                        };
                        let start_ms = (s as u64) * 5_000;
                        let seg_id =
                            w.append_transcript(&id, &text, start_ms, start_ms + 4_500, "qwen")?;
                        if r == 100 && (s == 5 || s == 12) {
                            w.set_segment_speaker(
                                &SourceRef {
                                    record_id: id.clone(),
                                    segment_id: seg_id,
                                },
                                Some("Alice"),
                            )?;
                        }
                    }
                }
                Ok(())
            })
            .unwrap();
        let opt = store.maybe_optimize_fts_idle(1_800_000_000).unwrap();
        assert!(opt.optimized, "idle FTS optimize should run after 400k seed");
    }
    let seed_ms = seed_start.elapsed().as_secs_f64() * 1000.0;

    let store = ProductStore::open(&dir.0).unwrap();
    assert_eq!(store.hydrated_cache_len(), 0);
    assert_eq!(store.full_hydration_count(), 0);
    assert_eq!(store.fts_optimize_count(), 1);
    println!("seeded {RECORDS} records / {TOTAL_SEGMENTS} segments in {seed_ms:.1}ms");

    let mut recall_5k_samples = Vec::with_capacity(21);
    let mut recall_5k_rank = None;
    for _ in 0..21 {
        let start = Instant::now();
        let hits = store.search(&SearchScope::All, "凤凰计划", 20).unwrap();
        recall_5k_samples.push(start.elapsed().as_secs_f64() * 1000.0);
        let rank = hits
            .iter()
            .position(|h| h.source.record_id == "record-00100")
            .map(|i| i + 1);
        assert!(
            rank.is_some_and(|r| r <= 5),
            "record-00100 must rank in Top 5 among 5,501 hits, got rank={rank:?}"
        );
        recall_5k_rank = rank;
    }
    let (recall_5k_p50, _) = summarize("fts5_400k_historical_recall_5500hits", recall_5k_samples);

    let mut grouped_5k_samples = Vec::with_capacity(21);
    let mut grouped_5k_rank = None;
    for _ in 0..21 {
        let start = Instant::now();
        let hits = store.search_records_grouped("凤凰计划", 20).unwrap();
        grouped_5k_samples.push(start.elapsed().as_secs_f64() * 1000.0);
        let rank = hits
            .iter()
            .position(|h| h.source.record_id == "record-00100")
            .map(|i| i + 1);
        assert!(
            rank.is_some_and(|r| r <= 5),
            "grouped record-00100 must rank in Top 5 among 5,501 hits, got rank={rank:?}"
        );
        grouped_5k_rank = rank;
    }
    let (grouped_5k_p50, _) = summarize(
        "fts5_400k_historical_recall_5500hits_grouped",
        grouped_5k_samples,
    );

    let mut recall_12k_samples = Vec::with_capacity(21);
    let mut recall_12k_rank = None;
    for _ in 0..21 {
        let start = Instant::now();
        let hits = store.search(&SearchScope::All, "北极星方案", 20).unwrap();
        recall_12k_samples.push(start.elapsed().as_secs_f64() * 1000.0);
        let rank = hits
            .iter()
            .position(|h| h.source.record_id == "record-00100")
            .map(|i| i + 1);
        assert!(
            rank.is_some_and(|r| r <= 5),
            "stratified record-00100 must rank in Top 5 among 12,001 hits, got rank={rank:?}"
        );
        recall_12k_rank = rank;
    }
    let (recall_12k_p50, _) = summarize(
        "fts5_400k_stratified_recall_12000hits",
        recall_12k_samples,
    );

    let filter = SearchFilter {
        date_from: Some(1_750_000_000),
        date_to: Some(1_750_060_000),
        speaker: Some("Alice".into()),
        mode: Some("meeting".into()),
    };
    let mut filtered_samples = Vec::with_capacity(21);
    for _ in 0..21 {
        let start = Instant::now();
        let hits = store
            .search_filtered(&SearchScope::All, "凤凰计划", &filter, 20)
            .unwrap();
        filtered_samples.push(start.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source.record_id, "record-00100");
    }
    let (filtered_p50, _) = summarize("fts5_400k_filtered_date_mode_speaker", filtered_samples);

    let mut broad_400k_samples = Vec::with_capacity(21);
    for _ in 0..21 {
        let start = Instant::now();
        let hits = store
            .search(&SearchScope::All, "meeting transcript", 20)
            .unwrap();
        broad_400k_samples.push(start.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(hits.len(), 20);
    }
    let (broad_400k_p50, _) = summarize("fts5_400k_broad_stratified", broad_400k_samples);

    println!(
        "historical_recall_ranks: exact_5500={recall_5k_rank:?} grouped_5500={grouped_5k_rank:?} stratified_12000={recall_12k_rank:?}"
    );
    assert!(
        recall_5k_p50 < 5.0,
        "400k 5500-hit historical recall p50 {recall_5k_p50:.3}ms exceeded 5.0ms budget"
    );
    assert!(
        grouped_5k_p50 < 5.0,
        "400k 5500-hit grouped historical recall p50 {grouped_5k_p50:.3}ms exceeded 5.0ms budget"
    );
    assert!(
        recall_12k_p50 < 5.0,
        "400k 12000-hit stratified recall p50 {recall_12k_p50:.3}ms exceeded 5.0ms budget"
    );
    assert!(
        filtered_p50 < 5.0,
        "400k filtered search p50 {filtered_p50:.3}ms exceeded 5.0ms budget"
    );
    assert!(
        broad_400k_p50 < 5.0,
        "400k broad stratified search p50 {broad_400k_p50:.3}ms exceeded 5.0ms budget"
    );
}

type SeedSegmentSpec = (Option<String>, String);
type SeedRecordSpec = (String, String, RecordMode, u64, Vec<SeedSegmentSpec>);

fn seed_bulk_records(store: &mut ProductStore, records: Vec<SeedRecordSpec>) {
    let mut chunk = Vec::with_capacity(256);
    for rec in records {
        chunk.push(rec);
        if chunk.len() >= 256 {
            let batch = std::mem::take(&mut chunk);
            store
                .transact(|w| {
                    for (id, title, mode, created_at, segs) in batch {
                        w.insert_record(id.clone(), title, RecordOrigin::Microphone, 0, created_at, 10_000)?;
                        w.set_record_mode(&id, mode)?;
                        for (idx, (spk, text)) in segs.into_iter().enumerate() {
                            let seg_id = w.append_transcript(
                                &id,
                                &text,
                                (idx as u64) * 1_000,
                                (idx as u64 + 1) * 1_000,
                                "qwen",
                            )?;
                            if let Some(speaker) = spk {
                                w.set_segment_speaker(
                                    &SourceRef {
                                        record_id: id.clone(),
                                        segment_id: seg_id,
                                    },
                                    Some(&speaker),
                                )?;
                            }
                        }
                    }
                    Ok(())
                })
                .unwrap();
        }
    }
    if !chunk.is_empty() {
        store
            .transact(|w| {
                for (id, title, mode, created_at, segs) in chunk {
                    w.insert_record(id.clone(), title, RecordOrigin::Microphone, 0, created_at, 10_000)?;
                    w.set_record_mode(&id, mode)?;
                    for (idx, (spk, text)) in segs.into_iter().enumerate() {
                        let seg_id = w.append_transcript(
                            &id,
                            &text,
                            (idx as u64) * 1_000,
                            (idx as u64 + 1) * 1_000,
                            "qwen",
                        )?;
                        if let Some(speaker) = spk {
                            w.set_segment_speaker(
                                &SourceRef {
                                    record_id: id.clone(),
                                    segment_id: seg_id,
                                },
                                Some(&speaker),
                            )?;
                        }
                    }
                }
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn mid_bucket_historical_record_ranks_top5_in_search_and_grouped_above_2048_hits() {
    let dir = TempWorkspace::new("repro1_mid_bucket");
    let mut store = ProductStore::open(&dir.0).unwrap();
    let records = (0..2_500usize)
        .map(|i| {
            let text = if i == 50 {
                "凤凰计划核心架构确认，凤凰计划关键里程碑对齐，凤凰计划下周正式封板".to_string()
            } else {
                format!("第{i}次例会背景纪要，顺带提了一下凤凰计划后续再看，其余均为日常杂项安排和待办确认")
            };
            (
                format!("rec-{i:05}"),
                format!("记录 {i}"),
                RecordMode::Meeting,
                1_750_000_000 + i as u64 * 60,
                vec![(Some("Alice".to_string()), text)],
            )
        })
        .collect();
    seed_bulk_records(&mut store, records);

    let ungrouped = store.search(&SearchScope::All, "凤凰计划", 10).unwrap();
    let ungrouped_top5: Vec<&str> = ungrouped
        .iter()
        .take(5)
        .map(|h| h.source.record_id.as_str())
        .collect();
    assert!(
        ungrouped_top5.contains(&"rec-00050"),
        "repro 1 ungrouped: mid-bucket rec-00050 must rank in Top 5, got {ungrouped_top5:?}"
    );

    let grouped = store.search_records_grouped("凤凰计划", 10).unwrap();
    let grouped_top5: Vec<&str> = grouped
        .iter()
        .take(5)
        .map(|h| h.source.record_id.as_str())
        .collect();
    assert!(
        grouped_top5.contains(&"rec-00050"),
        "repro 1 grouped: mid-bucket rec-00050 must rank in Top 5, got {grouped_top5:?}"
    );
}

#[test]
fn single_record_weak_segment_crowding_does_not_starve_high_relevance_neighbor_in_grouped_search() {
    for total_records in [2_500usize, 7_000usize] {
        let dir = TempWorkspace::new(&format!("repro2_crowding_{total_records}"));
        let mut store = ProductStore::open(&dir.0).unwrap();
        let records = (0..total_records)
            .map(|i| {
                let segs = if i == 0 {
                    (0..25)
                        .map(|s| {
                            (
                                Some("Bob".to_string()),
                                format!("杂项闲聊第{s}段，末尾顺口提了一句北极星方案待定，无实质结论和细节"),
                            )
                        })
                        .collect()
                } else if i == 1 {
                    vec![(
                        Some("Alice".to_string()),
                        "北极星方案核心结论：北极星方案正式定稿，北极星方案本月落地验收".to_string(),
                    )]
                } else {
                    vec![(
                        Some("Carol".to_string()),
                        format!("第{i}条日常同步，顺带提到北极星方案后续再议"),
                    )]
                };
                (
                    format!("rec-{i:05}"),
                    format!("记录 {i}"),
                    RecordMode::Meeting,
                    1_750_000_000 + i as u64 * 60,
                    segs,
                )
            })
            .collect();
        seed_bulk_records(&mut store, records);

        let grouped = store.search_records_grouped("北极星方案", 10).unwrap();
        let top5: Vec<&str> = grouped
            .iter()
            .take(5)
            .map(|h| h.source.record_id.as_str())
            .collect();
        assert!(
            top5.contains(&"rec-00001"),
            "repro 2 ({total_records} recs): rec-00000 25-segment crowding starved rec-00001; got {top5:?}"
        );
    }
}

#[test]
fn broad_speaker_filter_ignores_body_mentions_and_handles_single_char_speakers() {
    let dir_3b = TempWorkspace::new("repro3b_speaker_mentions");
    let mut store_3b = ProductStore::open(&dir_3b.0).unwrap();
    let records_3b = (0..2_600usize)
        .map(|i| {
            let is_alice = (500..532).contains(&i);
            let (spk, text) = if is_alice {
                ("Alice".to_string(), format!("第{i}条预算审批通过"))
            } else {
                ("Bob".to_string(), format!("第{i}条记录提到Alice之前说过预算要控制"))
            };
            (
                format!("rec-{i:05}"),
                format!("记录 {i}"),
                RecordMode::Meeting,
                1_750_000_000 + i as u64 * 60,
                vec![(Some(spk), text)],
            )
        })
        .collect();
    seed_bulk_records(&mut store_3b, records_3b);

    let alice_filter = SearchFilter {
        speaker: Some("Alice".into()),
        ..SearchFilter::default()
    };
    let alice_hits = store_3b
        .search_filtered(&SearchScope::All, "预算", &alice_filter, 50)
        .unwrap();
    assert_eq!(
        alice_hits.len(),
        32,
        "repro 3b: expected all 32 Alice segments despite 2,568 Bob mentions of Alice"
    );
    drop(store_3b);
    let conn_3b = rusqlite::Connection::open(dir_3b.0.join(WORKSPACE_DB_FILE)).unwrap();
    conn_3b.execute("DROP INDEX idx_record_segments_speaker", []).unwrap();
    drop(conn_3b);
    let legacy_3b = ProductStore::open(&dir_3b.0).unwrap();
    assert_eq!(
        legacy_3b
            .search_filtered(&SearchScope::All, "预算", &alice_filter, 50)
            .unwrap()
            .len(),
        32,
        "repro 3b legacy DB without speaker index must still return all 32 Alice segments"
    );

    let dir_3c = TempWorkspace::new("repro3c_single_char_speaker");
    let mut store_3c = ProductStore::open(&dir_3c.0).unwrap();
    let records_3c = (0..2_500usize)
        .map(|i| {
            let spk = if i == 50 { "A" } else { "Bob" };
            (
                format!("rec-{i:05}"),
                format!("记录 {i}"),
                RecordMode::Meeting,
                1_750_000_000 + i as u64 * 60,
                vec![(Some(spk.to_string()), format!("第{i}条年度预算同步"))],
            )
        })
        .collect();
    seed_bulk_records(&mut store_3c, records_3c);

    let a_filter = SearchFilter {
        speaker: Some("A".into()),
        ..SearchFilter::default()
    };
    let a_hits = store_3c
        .search_filtered(&SearchScope::All, "预算", &a_filter, 10)
        .unwrap();
    assert_eq!(a_hits.len(), 1, "repro 3c: 1-char speaker 'A' must not be dropped");
    assert_eq!(a_hits[0].source.record_id, "rec-00050");
}

#[test]
fn broad_mode_filter_and_stage1_and_precedence_survive_beyond_direct_record_cap() {
    for (qn_count, mtg_count) in [(2_200usize, 301usize), (4_600usize, 600usize)] {
        let dir = TempWorkspace::new(&format!("repro4_8_mode_{mtg_count}"));
        let mut store = ProductStore::open(&dir.0).unwrap();
        let mut records = Vec::with_capacity(qn_count + mtg_count);
        for i in 0..qn_count {
            records.push((
                format!("qn-{i:05}"),
                format!("闪记 {i}"),
                RecordMode::QuickNote,
                1_750_000_000 + i as u64 * 60,
                vec![(Some("Bob".to_string()), format!("闪记{i}提到星河预算与星河项目预算安排"))],
            ));
        }
        for i in 0..mtg_count {
            let text = if i == 30 {
                "星河预算最终锁定，星河项目预算全面审批通过".to_string()
            } else {
                format!("第{i}次例会只讨论了常规预算，未涉及目标代号")
            };
            records.push((
                format!("mtg-{i:05}"),
                format!("会议 {i}"),
                RecordMode::Meeting,
                1_750_400_000 + i as u64 * 60,
                vec![(Some("Alice".to_string()), text)],
            ));
        }
        seed_bulk_records(&mut store, records);

        let mtg_filter = SearchFilter {
            mode: Some("meeting".into()),
            ..SearchFilter::default()
        };
        let exact_hits = store
            .search_filtered(&SearchScope::All, "星河预算", &mtg_filter, 10)
            .unwrap();
        assert_eq!(
            exact_hits.first().map(|h| h.source.record_id.as_str()),
            Some("mtg-00030"),
            "repro 4 ({mtg_count} meetings): early mtg-00030 must be found under mode=meeting"
        );

        let two_term_hits = store
            .search_filtered(&SearchScope::All, "星河 预算", &mtg_filter, 5)
            .unwrap();
        assert_eq!(
            two_term_hits.first().map(|h| h.source.record_id.as_str()),
            Some("mtg-00030"),
            "repro 8 ({mtg_count} meetings): Stage-1 AND mtg-00030 must outrank partial-OR recent meetings; got {:?}",
            two_term_hits
                .iter()
                .map(|h| h.source.record_id.as_str())
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn filtered_title_only_match_beyond_256_ranks_is_not_truncated() {
    let dir = TempWorkspace::new("repro7_title_filter");
    let mut store = ProductStore::open(&dir.0).unwrap();
    let records = (0..300usize)
        .map(|i| {
            let (spk, mode) = if i == 299 {
                ("Alice", RecordMode::Meeting)
            } else {
                ("Bob", RecordMode::QuickNote)
            };
            (
                format!("rec-{i:05}"),
                "星河例会".to_string(),
                mode,
                1_750_000_000 + i as u64 * 60,
                vec![(Some(spk.to_string()), format!("正文内容第{i}条完全不含标题词"))],
            )
        })
        .collect();
    seed_bulk_records(&mut store, records);

    let spk_filter = SearchFilter {
        speaker: Some("Alice".into()),
        ..SearchFilter::default()
    };
    let spk_hits = store
        .search_filtered(&SearchScope::All, "星河例会", &spk_filter, 10)
        .unwrap();
    assert_eq!(
        spk_hits.iter().map(|h| h.source.record_id.as_str()).collect::<Vec<_>>(),
        vec!["rec-00299"],
        "repro 7 speaker: title-only match rec-00299 past LIMIT 256 must not be dropped"
    );

    let mode_filter = SearchFilter {
        mode: Some("meeting".into()),
        ..SearchFilter::default()
    };
    let mode_hits = store
        .search_filtered(&SearchScope::All, "星河例会", &mode_filter, 10)
        .unwrap();
    assert_eq!(
        mode_hits.iter().map(|h| h.source.record_id.as_str()).collect::<Vec<_>>(),
        vec!["rec-00299"],
        "repro 7 mode: title-only match rec-00299 past LIMIT 256 must not be dropped"
    );
    drop(store);
    let conn_7 = rusqlite::Connection::open(dir.0.join(WORKSPACE_DB_FILE)).unwrap();
    conn_7.execute("DROP INDEX idx_record_segments_speaker", []).unwrap();
    drop(conn_7);
    let legacy_7 = ProductStore::open(&dir.0).unwrap();
    assert_eq!(
        legacy_7
            .search_filtered(&SearchScope::All, "星河例会", &spk_filter, 10)
            .unwrap()
            .iter()
            .map(|h| h.source.record_id.as_str())
            .collect::<Vec<_>>(),
        vec!["rec-00299"],
        "repro 7 legacy DB without speaker index must still push speaker EXISTS before title LIMIT"
    );
}
