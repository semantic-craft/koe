#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use koe_client_services::product_store::{ProductStore, RecordQuery, WORKSPACE_DB_FILE};
use koe_engine::product::{RecordOrigin, SearchScope};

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

fn summarize(label: &str, mut samples_ms: Vec<f64>) {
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
    summarize("fts5_search", search_samples);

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
    summarize("fts5_broad_search", broad_samples);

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
}
