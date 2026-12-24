use chrono::NaiveDate;
use koe_client_base::atomic_fs::{read_checked_string, reject_symlink_path, write_atomic_private};
use koe_client_services::product_store::{ProductStore, RecordHeader, RecordQuery};
use koe_engine::domain::SegmentId;
use koe_engine::hash::sha256_hex;
use koe_engine::product::{AnalysisStage, AnalysisState, ProductRecord, RecordMode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

const DAILY_ROLLUP_FILE: &str = "daily-rollups.json";
const DAILY_ROLLUP_PROMPT_VERSION: &str = "all-day-rollup-v1";
const MAX_STORED_DAILY_ROLLUPS: usize = 180;
const MAX_FALLBACK_SEGMENTS_PER_SLICE: usize = 6;
const MAX_HIGHLIGHTS: usize = 12;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DailyRollupCitation {
    pub record_id: String,
    pub segment_id: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DailyRollupHighlight {
    pub text: String,
    pub citations: Vec<DailyRollupCitation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CachedDailyRollup {
    pub date: String,
    pub request_key: String,
    pub model: String,
    pub overview: String,
    pub highlights: Vec<DailyRollupHighlight>,
    pub generated_at_epoch_sec: u64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DailyRollupGrounding {
    pub valid_segments: BTreeMap<String, BTreeSet<u32>>,
}

#[derive(Clone, Debug)]
pub(crate) struct DailyRollupInput {
    pub request_key: String,
    pub system_prompt: String,
    pub user_prompt: String,
    pub grounding: DailyRollupGrounding,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct DailyRollupDiskState {
    rollups: BTreeMap<String, CachedDailyRollup>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DailyRollupStore {
    disk: DailyRollupDiskState,
    revision: u64,
}

pub(crate) fn canonical_date(date: &str) -> Result<String, String> {
    NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d")
        .map(|parsed| parsed.format("%Y-%m-%d").to_string())
        .map_err(|_| "日期格式无效（应为 YYYY-MM-DD）".to_owned())
}

impl DailyRollupStore {
    pub(crate) fn open(root: &Path) -> Result<Self, String> {
        let path = root.join(DAILY_ROLLUP_FILE);
        reject_symlink_path(&path).map_err(|e| format!("当日回顾缓存路径无效：{e}"))?;
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = match read_checked_string(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::InvalidData => {
                return Ok(Self::default());
            }
            Err(err) => return Err(format!("无法读取当日回顾缓存：{err}")),
        };
        let parsed: DailyRollupDiskState = match serde_json::from_str(&raw) {
            Ok(disk) => disk,
            Err(_) => return Ok(Self::default()),
        };
        let mut rollups = BTreeMap::new();
        for (key, mut value) in parsed.rollups {
            let canon = canonical_date(&value.date)
                .or_else(|_| canonical_date(&key))
                .unwrap_or_else(|_| key.trim().to_owned());
            value.date.clone_from(&canon);
            rollups.insert(canon, value);
        }
        Ok(Self {
            disk: DailyRollupDiskState { rollups },
            revision: 0,
        })
    }

    pub(crate) fn get(&self, date: &str) -> Option<&CachedDailyRollup> {
        let canon = canonical_date(date).ok();
        let key = canon.as_deref().unwrap_or_else(|| date.trim());
        self.disk.rollups.get(key)
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn save(&mut self, root: &Path, mut rollup: CachedDailyRollup) -> Result<(), String> {
        let canon = canonical_date(&rollup.date).unwrap_or_else(|_| rollup.date.trim().to_owned());
        rollup.date.clone_from(&canon);
        let mut next = self.disk.clone();
        next.rollups.insert(canon, rollup);
        while next.rollups.len() > MAX_STORED_DAILY_ROLLUPS {
            if let Some(oldest) = next.rollups.keys().next().cloned() {
                next.rollups.remove(&oldest);
            } else {
                break;
            }
        }
        let bytes = serde_json::to_vec_pretty(&next)
            .map_err(|e| format!("序列化当日回顾缓存失败：{e}"))?;
        let path = root.join(DAILY_ROLLUP_FILE);
        write_atomic_private(&path, &bytes).map_err(|e| format!("保存当日回顾缓存失败：{e}"))?;
        self.disk = next;
        self.revision = self.revision.saturating_add(1);
        Ok(())
    }
}

// Offline Bean transfers reuse all-day slicing. Explicit note membership owns
// the whole recording, including slices that are not the note's entry.
pub(crate) fn is_all_day_event(store: &ProductStore, record: &RecordHeader) -> bool {
    record.mode() == RecordMode::AllDay && store.voice_note_for_record(record.id()).is_none()
}

pub(crate) fn collect_day_records(
    store: &ProductStore,
    date: &str,
    local_date: impl Fn(u64) -> Option<NaiveDate>,
) -> Result<Vec<Arc<ProductRecord>>, String> {
    let parsed = NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d")
        .map_err(|_| "日期格式无效（应为 YYYY-MM-DD）".to_owned())?;
    let mut day_headers: Vec<&RecordHeader> = store
        .query_headers(RecordQuery::Live)
        .into_iter()
        .filter(|r| {
            r.is_live()
                && is_all_day_event(store, r)
                && local_date(r.created_at_epoch_sec()) == Some(parsed)
        })
        .collect();
    day_headers.sort_by_key(|r| {
        (
            r.created_at_epoch_sec(),
            r.all_day_ordinal().unwrap_or(0),
            r.id(),
        )
    });
    Ok(day_headers
        .iter()
        .filter_map(|h| store.record(h.id()))
        .collect())
}

fn completed_slices<'a>(day_records: &[&'a ProductRecord]) -> Vec<&'a ProductRecord> {
    let mut slices: Vec<&'a ProductRecord> = day_records
        .iter()
        .copied()
        .filter(|rec| {
            rec.is_live()
                && !rec.aggregate.spine.is_empty()
                && !matches!(
                    rec.analysis,
                    AnalysisState::Pending {
                        stage: AnalysisStage::Transcribing,
                        ..
                    }
                )
        })
        .collect();
    slices.sort_by_key(|r| {
        (
            r.aggregate.created_at_epoch_sec,
            r.all_day.as_ref().map_or(0, |s| s.ordinal),
            r.aggregate.recording_id.as_str(),
        )
    });
    slices
}

pub(crate) fn compute_daily_rollup_key(
    date: &str,
    day_records: &[&ProductRecord],
    model: &str,
) -> Option<String> {
    let slices = completed_slices(day_records);
    if slices.is_empty() {
        return None;
    }
    let canon_date = canonical_date(date).unwrap_or_else(|_| date.trim().to_owned());
    let mut payload = String::new();
    payload.push_str(DAILY_ROLLUP_PROMPT_VERSION);
    payload.push('|');
    payload.push_str(&canon_date);
    payload.push('|');
    payload.push_str(model.trim());
    for rec in slices {
        payload.push('\n');
        payload.push_str(&rec.aggregate.recording_id);
        payload.push(':');
        payload.push_str(&rec.content_revision.to_string());
        payload.push(':');
        payload.push_str(&rec.minutes_revision().unwrap_or(0).to_string());
        payload.push(':');
        payload.push(if rec.aggregate.minutes.is_some() && !rec.is_minutes_stale() {
            '1'
        } else {
            '0'
        });
        payload.push(':');
        payload.push_str(&rec.aggregate.spine.len().to_string());
        for mark in &rec.aggregate.bookmarks {
            payload.push(',');
            payload.push_str(&mark.to_string());
        }
        payload.push(';');
        for seg_id in &rec.highlighted_segments {
            payload.push(',');
            payload.push_str(&seg_id.ordinal().to_string());
        }
    }
    Some(sha256_hex(payload.as_bytes()))
}

pub(crate) fn build_daily_rollup_input(
    date: &str,
    day_records: &[&ProductRecord],
    model: &str,
) -> Option<DailyRollupInput> {
    let slices = completed_slices(day_records);
    let canon_date = canonical_date(date).unwrap_or_else(|_| date.trim().to_owned());
    let request_key = compute_daily_rollup_key(&canon_date, &slices, model)?;
    let mut valid_segments: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    let mut user_prompt = format!("日期：{canon_date}\n\n以下是当日已完成录音切片的浓缩纪要与带编号原话（所有引用必须严格使用 `[record_id + S#]` 格式）：\n");

    for rec in &slices {
        let rec_id = rec.aggregate.recording_id.as_str();
        let entry = valid_segments.entry(rec_id.to_owned()).or_default();
        for seg in &rec.aggregate.spine {
            entry.insert(seg.id.ordinal());
        }

        user_prompt.push_str(&format!("\n### 切片 {rec_id}（{}）\n", rec.title.trim()));
        let mut anchored_count = 0usize;
        if !rec.is_minutes_stale() {
            if let Some(minutes) = &rec.aggregate.minutes {
                let ov = minutes.overview.trim();
                if !ov.is_empty() {
                    user_prompt.push_str(&format!("- 概览：{ov}\n"));
                }
                for topic in &minutes.topics {
                    let cites = format_citations(rec_id, &topic.citations);
                    if !cites.is_empty() {
                        anchored_count += 1;
                    }
                    let summary = topic.summary.trim();
                    if summary.is_empty() {
                        user_prompt.push_str(&format!("- 议题：{} {cites}\n", topic.title.trim()));
                    } else {
                        user_prompt.push_str(&format!(
                            "- 议题：{}：{} {cites}\n",
                            topic.title.trim(),
                            summary
                        ));
                    }
                }
                for decision in &minutes.decisions {
                    let claim = decision.claim.trim();
                    if !claim.is_empty() {
                        let cites = format_citations(rec_id, &decision.citations);
                        if !cites.is_empty() {
                            anchored_count += 1;
                        }
                        user_prompt.push_str(&format!("- 决定：{claim} {cites}\n"));
                    }
                }
            }
        }

        let mut starred_ids: BTreeSet<u32> = rec
            .highlighted_segments
            .iter()
            .map(|id| id.ordinal())
            .collect();
        for &mark_ms in &rec.aggregate.bookmarks {
            if let Some(seg) = rec
                .aggregate
                .spine
                .iter()
                .min_by_key(|s| s.start_ms.abs_diff(mark_ms))
            {
                starred_ids.insert(seg.id.ordinal());
            }
        }
        for sid in &starred_ids {
            if let Some(seg_id) = SegmentId::new(*sid) {
                if let Some(seg) = rec.aggregate.spine.get(seg_id) {
                    let speaker = seg.speaker.as_deref().unwrap_or("");
                    let prefix = if speaker.is_empty() {
                        String::new()
                    } else {
                        format!("{speaker}：")
                    };
                    user_prompt.push_str(&format!(
                        "- 重点原话 [{rec_id} + S{sid}] {prefix}{}\n",
                        seg.text.trim()
                    ));
                    anchored_count += 1;
                }
            }
        }

        if anchored_count == 0 {
            for seg in rec.aggregate.spine.iter().take(MAX_FALLBACK_SEGMENTS_PER_SLICE) {
                let speaker = seg.speaker.as_deref().unwrap_or("");
                let prefix = if speaker.is_empty() {
                    String::new()
                } else {
                    format!("{speaker}：")
                };
                user_prompt.push_str(&format!(
                    "- 原话 [{rec_id} + S{}] {prefix}{}\n",
                    seg.id.ordinal(),
                    seg.text.trim()
                ));
            }
        }
    }

    let system_prompt = concat!(
        "你是 Koe 的全天听记二阶段每日总结助手。只基于用户提供的当日已完成切片纪要与带编号原话进行跨段归纳，",
        "绝不编造未在原话中出现的事实、时间段或引用，也不要对暂停或未录音空档做推测。\n",
        "只输出严格 JSON，不要包含额外解释：\n",
        "{\"schemaVersion\":1,\"overview\":\"2-3 句概括当日核心脉络\",\"highlights\":[{\"text\":\"关键主题或要点\",\"citations\":[\"[record_id + S1]\"]}]}\n",
        "规则：\n",
        "1. 每条 highlight 必须至少附带 1 条来自输入的精确 `[record_id + S#]` 引用。\n",
        "2. 仅引用输入中真实存在的 `record_id` 与 `S#` 编号。\n",
        "3. highlights 最多 8 条，按主题或时间脉络精炼归纳。"
    )
    .to_owned();

    Some(DailyRollupInput {
        request_key,
        system_prompt,
        user_prompt,
        grounding: DailyRollupGrounding { valid_segments },
    })
}

fn format_citations(record_id: &str, citations: &[SegmentId]) -> String {
    citations
        .iter()
        .map(|sid| format!("[{record_id} + S{}]", sid.ordinal()))
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_json_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let rest = rest.trim_start_matches(|c: char| c.is_ascii_alphabetic());
        let rest = rest.trim_start_matches(['\r', '\n']);
        if let Some(end) = rest.rfind("```") {
            return rest[..end].trim();
        }
    }
    trimmed
}

pub(crate) fn parse_citation_token(raw: &str) -> Option<DailyRollupCitation> {
    let trimmed = raw
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim();
    if trimmed.is_empty() {
        return None;
    }
    let (record_part, seg_part) = if let Some((l, r)) = trimmed.split_once('+') {
        (l.trim(), r.trim())
    } else if let Some((l, r)) = trimmed.rsplit_once(':') {
        (l.trim(), r.trim())
    } else if let Some((l, r)) = trimmed.rsplit_once('#') {
        (l.trim(), r.trim())
    } else {
        return None;
    };
    if record_part.is_empty() {
        return None;
    }
    let seg = SegmentId::parse_citation(seg_part)?;
    Some(DailyRollupCitation {
        record_id: record_part.to_owned(),
        segment_id: seg.ordinal(),
    })
}

fn parse_citation_value(val: &Value) -> Option<DailyRollupCitation> {
    if let Some(s) = val.as_str() {
        return parse_citation_token(s);
    }
    let obj = val.as_object()?;
    let record_id = obj
        .get("recordId")
        .or_else(|| obj.get("record_id"))
        .and_then(Value::as_str)?
        .trim();
    if record_id.is_empty() {
        return None;
    }
    let seg_val = obj.get("segmentId").or_else(|| obj.get("segment_id"))?;
    let segment_id = if let Some(s) = seg_val.as_str() {
        SegmentId::parse_citation(s)?.ordinal()
    } else {
        let n = seg_val.as_u64().and_then(|n| u32::try_from(n).ok())?;
        SegmentId::new(n)?.ordinal()
    };
    Some(DailyRollupCitation {
        record_id: record_id.to_owned(),
        segment_id,
    })
}

pub(crate) fn parse_and_verify_daily_rollup(
    raw_text: &str,
    date: &str,
    request_key: &str,
    model: &str,
    generated_at_epoch_sec: u64,
    grounding: &DailyRollupGrounding,
) -> Result<CachedDailyRollup, String> {
    let cleaned = strip_json_fence(raw_text);
    let value: Value =
        serde_json::from_str(cleaned).map_err(|e| format!("当日 AI 回顾 JSON 格式无效：{e}"))?;
    let obj = value
        .as_object()
        .ok_or_else(|| "当日 AI 回顾必须是 JSON 对象".to_owned())?;
    if let Some(ver) = obj.get("schemaVersion").and_then(Value::as_i64) {
        if ver != 1 {
            return Err(format!("当日 AI 回顾格式版本不受支持（{ver}）"));
        }
    }
    let overview = obj
        .get("overview")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "当日 AI 回顾缺少概览内容".to_owned())?
        .to_owned();

    let raw_highlights = obj
        .get("highlights")
        .and_then(Value::as_array)
        .ok_or_else(|| "当日 AI 回顾缺少带引用的要点列表".to_owned())?;

    let mut verified_highlights = Vec::new();
    for item in raw_highlights {
        let Some(item_obj) = item.as_object() else {
            continue;
        };
        let Some(text) = item_obj
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let raw_cites = item_obj
            .get("citations")
            .or_else(|| item_obj.get("sources"))
            .and_then(Value::as_array);
        let mut seen = BTreeSet::new();
        let mut citations = Vec::new();
        if let Some(arr) = raw_cites {
            for entry in arr {
                let Some(cite) = parse_citation_value(entry) else {
                    continue;
                };
                let exists = grounding
                    .valid_segments
                    .get(&cite.record_id)
                    .is_some_and(|segs| segs.contains(&cite.segment_id));
                if exists && seen.insert(cite.clone()) {
                    citations.push(cite);
                }
            }
        }
        if citations.is_empty() {
            continue;
        }
        verified_highlights.push(DailyRollupHighlight {
            text: text.to_owned(),
            citations,
        });
        if verified_highlights.len() >= MAX_HIGHLIGHTS {
            break;
        }
    }

    if verified_highlights.is_empty() {
        return Err("当日 AI 回顾缺少可核验的 [record_id + S#] 原话引用，已拒绝采纳".into());
    }

    Ok(CachedDailyRollup {
        date: date.to_owned(),
        request_key: request_key.to_owned(),
        model: model.to_owned(),
        overview,
        highlights: verified_highlights,
        generated_at_epoch_sec,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::KoeRuntime;
    use koe_client_providers::{ProviderEvent, ProviderOutput};
    use koe_engine::minutes::parse_meeting_minutes_json;
    use koe_engine::product::{AllDaySegment, AnalysisStage, RecordOrigin};
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let dir = std::env::temp_dir().join(format!(
                "koe-daily-rollup-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn seed_all_day_slice(
        runtime: &mut KoeRuntime,
        id: &str,
        ordinal: u64,
        created_at: u64,
        text: &str,
        overview: &str,
    ) {
        runtime
            .commit_record(id, |w| {
                w.insert_record(
                    id.to_owned(),
                    format!("全天片段 {ordinal}"),
                    RecordOrigin::Microphone,
                    0,
                    created_at,
                    600_000,
                )?;
                w.group_all_day(
                    id,
                    AllDaySegment {
                        run_id: "run-daily".into(),
                        ordinal,
                    },
                )?;
                w.append_transcript(id, text, 0, 15_000, "fixture")?;
                let spine = w.record(id).unwrap().aggregate.spine.clone();
                let minutes_json = json!({
                    "schemaVersion": 2,
                    "title": format!("议题 {ordinal}"),
                    "overview": overview,
                    "topics": [{"text": format!("主题 {ordinal}"), "summary": overview, "sources": ["S1"]}],
                    "decisions": [],
                    "actions": [],
                    "questions": [],
                    "terms": [],
                    "reviewItems": []
                })
                .to_string();
                let minutes = parse_meeting_minutes_json(&minutes_json, &spine).unwrap();
                let key = w.begin_analysis(id, AnalysisStage::Summarizing)?;
                w.complete_summary(&key, minutes)
            })
            .unwrap();
    }

    fn seed_offline_voice_note(runtime: &mut KoeRuntime, now: u64) {
        use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};

        let ids = ["bean-a", "bean-b"];
        let members = ids
            .iter()
            .enumerate()
            .map(|(i, id)| VoiceNoteMember {
                record_id: (*id).into(),
                start_ms: i as u64 * 600_000,
                end_ms: (i as u64 + 1) * 600_000,
                file_offset_ms: 0,
            })
            .collect();
        runtime
            .store
            .transact_voice_note(
                &ids,
                VoiceNoteMembers::new("bean-file".into(), 1_200_000, members, vec![]),
                |w| {
                    for (i, id) in ids.into_iter().enumerate() {
                        w.insert_record(
                            id.into(),
                            "普通录音".into(),
                            RecordOrigin::Bean,
                            42,
                            now + i as u64 * 600,
                            600_000,
                        )?;
                        w.group_all_day(
                            id,
                            AllDaySegment {
                                run_id: "bean-file".into(),
                                ordinal: i as u64 + 1,
                            },
                        )?;
                        w.append_transcript(id, "录音豆原话", 0, 15_000, "fixture")?;
                    }
                    Ok(())
                },
            )
            .unwrap();
    }

    #[test]
    fn offline_voice_note_alone_cannot_start_a_daily_rollup() {
        let sb = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sb.0).unwrap();
        let now = 1_763_172_000;
        seed_offline_voice_note(&mut runtime, now);
        let date = runtime.local_date(now).unwrap().to_string();
        let result = runtime.start_daily_rollup(&date, now);
        assert_eq!(
            result.unwrap_err(),
            "当日暂无已完成转写的切片，无法生成 AI 回顾"
        );
        assert!(runtime.processing.test_pending_is_empty());
    }

    #[test]
    fn offline_voice_note_is_absent_from_day_export_and_rollup_sources() {
        let sb = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sb.0).unwrap();
        let now = 1_763_172_000;
        seed_offline_voice_note(&mut runtime, now);
        seed_all_day_slice(&mut runtime, "ad", 1, now, "全天原话", "全天内容");
        let date = runtime.local_date(now).unwrap().to_string();
        let path = sb.0.join("day.md");
        runtime
            .export_workspace_markdown(None, Some(&date), &path, true, true)
            .unwrap();
        let markdown = std::fs::read_to_string(path).unwrap();
        assert!(markdown.contains("全天原话"));
        assert!(!markdown.contains("录音豆原话"));
        let records =
            collect_day_records(&runtime.store, &date, |ts| runtime.local_date(ts)).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].aggregate.recording_id.as_str(), "ad");
    }

    #[test]
    fn citation_validator_keeps_valid_citations_and_strips_fabricated_ones() {
        let mut valid_segments = BTreeMap::new();
        valid_segments.insert("ad-1".into(), BTreeSet::from([1, 2]));
        valid_segments.insert("ad-2".into(), BTreeSet::from([1]));
        let grounding = DailyRollupGrounding { valid_segments };

        let raw = json!({
            "schemaVersion": 1,
            "overview": "今天推进了双路转写和每日总结两项核心改动。",
            "highlights": [
                {
                    "text": "完成双路转写方案对齐",
                    "citations": ["[ad-1 + S1]", "[ad-1 + S99]", "[ghost-rec + S1]", "[ad-2 + S1]"]
                },
                {
                    "text": "纯编造的无依据结论",
                    "citations": ["[fake-id + S3]", "[ad-2 + S42]"]
                }
            ]
        })
        .to_string();

        let verified = parse_and_verify_daily_rollup(
            &raw,
            "2026-11-15",
            "key-abc",
            "deepseek-flash",
            1_800_000_000,
            &grounding,
        )
        .expect("valid rollup");

        assert_eq!(verified.highlights.len(), 1);
        assert_eq!(verified.highlights[0].text, "完成双路转写方案对齐");
        assert_eq!(
            verified.highlights[0].citations,
            vec![
                DailyRollupCitation {
                    record_id: "ad-1".into(),
                    segment_id: 1,
                },
                DailyRollupCitation {
                    record_id: "ad-2".into(),
                    segment_id: 1,
                },
            ]
        );

        let all_fabricated = json!({
            "schemaVersion": 1,
            "overview": "全部虚构",
            "highlights": [
                {"text": "虚构条目", "citations": ["[ad-1 + S999]"]}
            ]
        })
        .to_string();
        assert!(parse_and_verify_daily_rollup(
            &all_fabricated,
            "2026-11-15",
            "key-abc",
            "deepseek-flash",
            1_800_000_000,
            &grounding,
        )
        .is_err());
    }

    #[test]
    fn request_key_prevents_duplicate_llm_call_until_new_completed_slice_arrives() {
        let sb = Sandbox::new();
        let mut runtime = KoeRuntime::open(&sb.0).unwrap();
        let base_now = 1_763_172_000u64;
        runtime.dispatch_json(
            &json!({
                "type": "configure_provider",
                "deepseekApiKey": "sk-test-rollup",
                "llmProvider": "deepseek",
                "model": "deepseek-flash"
            })
            .to_string(),
            base_now,
        );
        seed_all_day_slice(
            &mut runtime,
            "ad-1",
            1,
            base_now,
            "上午确认 Mac 系统音双路接入方案。",
            "确认双路接入方案",
        );
        seed_all_day_slice(
            &mut runtime,
            "ad-2",
            2,
            base_now + 610,
            "继续评审全天每日总结的防幻觉引用校验。",
            "确认每日总结引用校验",
        );

        let date = runtime
            .local_date(base_now)
            .unwrap()
            .format("%Y-%m-%d")
            .to_string();
        runtime.dispatch_json(
            &json!({"type": "select_all_day_date", "date": date}).to_string(),
            base_now + 700,
        );

        let snap_before: Value = serde_json::from_str(&runtime.snapshot_json(base_now + 700)).unwrap();
        let spans = snap_before["workspaces"]["allDay"]["spans"].as_array().unwrap();
        let merged = spans.iter().find(|s| s["kind"] == "event").unwrap();
        let slices = merged["slices"].as_array().unwrap();
        assert_eq!(slices.len(), 2);
        assert_eq!(slices[0]["recordId"], "ad-1");
        assert_eq!(slices[1]["recordId"], "ad-2");
        assert_eq!(slices[0]["firstSegment"]["segmentId"], "S1");
        assert_eq!(slices[1]["firstSegment"]["segmentId"], "S1");

        let recs = [
            runtime.record("ad-1").unwrap(),
            runtime.record("ad-2").unwrap(),
        ];
        let rec_refs: Vec<&ProductRecord> = recs.iter().map(|r| r.as_ref()).collect();
        let input = build_daily_rollup_input(&date, &rec_refs, "deepseek-flash").unwrap();
        let op1 = runtime.job_seq.alloc();
        runtime.processing.test_queue_pending_daily_rollup(
            op1,
            date.clone(),
            input.request_key.clone(),
            "deepseek-flash".into(),
            input.grounding.clone(),
        );
        runtime.processing.test_push_completed(ProviderEvent {
            operation_id: op1,
            record_id: format!("daily-rollup:{date}"),
            result: Ok(ProviderOutput::Chat {
                text: json!({
                    "schemaVersion": 1,
                    "overview": "今天依次敲定了双路转写和全天每日总结方案。",
                    "highlights": [
                        {"text": "Mac 系统音双路接入方案落地", "citations": ["[ad-1 + S1]", "[fake + S9]"]},
                        {"text": "全天每日总结引入跨段引用校验", "citations": ["[ad-2 + S1]"]}
                    ]
                })
                .to_string(),
            }),
        });
        runtime.poll_timers(0, base_now + 710);

        let snap_after: Value = serde_json::from_str(&runtime.snapshot_json(base_now + 710)).unwrap();
        let review = &snap_after["workspaces"]["allDay"]["dailyReview"];
        assert_eq!(review["mode"], "ai");
        assert_eq!(review["isStale"], false);
        assert_eq!(snap_after["workspaces"]["allDay"]["canGenerateDailyRollup"], false);
        assert_eq!(review["highlightItems"].as_array().unwrap().len(), 2);
        assert_eq!(
            review["highlightItems"][0]["sources"][0]["recordId"],
            "ad-1"
        );
        assert_eq!(
            review["highlightItems"][0]["sources"][0]["segmentId"],
            "S1"
        );

        let repeat_snap: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({"type": "generate_daily_rollup", "date": date}).to_string(),
            base_now + 720,
        ))
        .unwrap();
        assert!(repeat_snap["error"].is_null());
        assert!(runtime.processing.test_pending_is_empty());

        drop(runtime);
        let mut reopened = KoeRuntime::open(&sb.0).unwrap();
        reopened.dispatch_json(
            &json!({"type": "select_all_day_date", "date": date}).to_string(),
            base_now + 730,
        );
        let snap_reopened: Value =
            serde_json::from_str(&reopened.snapshot_json(base_now + 730)).unwrap();
        assert_eq!(
            snap_reopened["workspaces"]["allDay"]["dailyReview"]["mode"],
            "ai"
        );
        assert_eq!(
            snap_reopened["workspaces"]["allDay"]["dailyReview"]["isStale"],
            false
        );

        seed_all_day_slice(
            &mut reopened,
            "ad-3",
            3,
            base_now + 1_250,
            "下午补齐系统探针和文档校验。",
            "补齐探针与文档",
        );
        let snap_stale: Value =
            serde_json::from_str(&reopened.snapshot_json(base_now + 1_300)).unwrap();
        assert_eq!(
            snap_stale["workspaces"]["allDay"]["dailyReview"]["isStale"],
            true
        );
        assert_eq!(
            snap_stale["workspaces"]["allDay"]["canGenerateDailyRollup"],
            true
        );

        let offline_snap: Value = serde_json::from_str(&reopened.dispatch_json(
            &json!({"type": "generate_daily_rollup", "date": date}).to_string(),
            base_now + 1_310,
        ))
        .unwrap();
        assert!(
            offline_snap["error"]
                .as_str()
                .is_some_and(|e| e.contains("模型设置") || e.contains("API Key")),
            "expected honest offline refusal, got: {:?}",
            offline_snap["error"]
        );
        assert!(reopened.processing.test_pending_is_empty());
    }

    #[test]
    fn corrupt_daily_rollups_file_recovers_cleanly_on_open_and_canonicalizes_dates() {
        let sb = Sandbox::new();
        std::fs::write(sb.0.join(DAILY_ROLLUP_FILE), "{corrupt").unwrap();
        let mut runtime = KoeRuntime::open(&sb.0).expect("corrupt rollup cache must not block open");

        let base_now = 1_775_376_000u64;
        let canonical = runtime
            .local_date(base_now)
            .unwrap()
            .format("%Y-%m-%d")
            .to_string();
        let parsed = NaiveDate::parse_from_str(&canonical, "%Y-%m-%d").unwrap();
        let uncanonical = format!(" {}-{}-{} ", parsed.format("%Y"), parsed.format("%-m"), parsed.format("%-d"));

        runtime.dispatch_json(
            &json!({
                "type": "configure_provider",
                "deepseekApiKey": "sk-test-rollup",
                "llmProvider": "deepseek",
                "model": "deepseek-flash"
            })
            .to_string(),
            base_now,
        );
        seed_all_day_slice(
            &mut runtime,
            "ad-corrupt-1",
            1,
            base_now,
            "确认损坏缓存恢复后仍可正常生成每日回顾。",
            "确认缓存恢复",
        );

        let rec = runtime.record("ad-corrupt-1").unwrap();
        let input = build_daily_rollup_input(&canonical, &[rec.as_ref()], "deepseek-flash").unwrap();
        let op = runtime.job_seq.alloc();
        runtime.processing.test_queue_pending_daily_rollup(
            op,
            uncanonical.clone(),
            input.request_key.clone(),
            "deepseek-flash".into(),
            input.grounding.clone(),
        );
        runtime.processing.test_push_completed(ProviderEvent {
            operation_id: op,
            record_id: format!("daily-rollup:{canonical}"),
            result: Ok(ProviderOutput::Chat {
                text: json!({
                    "schemaVersion": 1,
                    "overview": "今天验证了缓存损坏后的自愈恢复。",
                    "highlights": [
                        {"text": "损坏缓存可自动恢复并重建", "citations": ["[ad-corrupt-1 + S1]"]}
                    ]
                })
                .to_string(),
            }),
        });
        runtime.poll_timers(0, base_now + 10);

        let repeat: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({"type": "generate_daily_rollup", "date": uncanonical}).to_string(),
            base_now + 20,
        ))
        .unwrap();
        assert!(repeat["error"].is_null(), "{repeat}");
        assert!(runtime.processing.test_pending_is_empty());

        drop(runtime);
        let reopened = KoeRuntime::open(&sb.0).unwrap();
        let cached = reopened
            .processing
            .cached_daily_rollup(&canonical)
            .expect("canonical date cache entry");
        assert_eq!(cached.date, canonical);
        assert_eq!(cached.overview, "今天验证了缓存损坏后的自愈恢复。");

        drop(reopened);
        std::fs::write(sb.0.join(DAILY_ROLLUP_FILE), [0xffu8, 0xfe, 0x00]).unwrap();
        assert!(KoeRuntime::open(&sb.0).is_ok());
    }
}
