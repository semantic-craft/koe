#![forbid(unsafe_code)]
//! Offline quality scorecard. Combine --json and --strict for a machine-readable gate.
//! All rankings, source citations and expected cut times are labeled independently.

use std::io::Cursor;
use std::process::ExitCode;

use koe_engine::minutes::{
    build_multi_day_rollup_plan, parse_and_validate_multi_day_rollup, RollupRecordInput,
};
use koe_engine::product::{
    find_related_item_hint, ItemKind, ItemRelation, ReviewState, SourcedItem,
};
use koe_engine::waveform::{extract_wav_waveform, DEFAULT_WAVEFORM_BUCKETS};
use koe_engine::{
    validate_minutes_grounding, AllDayVadSegmenter, ContextSearchIndex, MeetingMinutes, MinutePoint,
    MinuteTerm, MinuteTermAdoption, MinutesValidationError, SegmentDecision, SegmentId, UtteranceSpine,
    VadPhase, VadSegmenterConfig,
};

const MRR_MIN: f64 = 0.80;
const RECALL_MIN: f64 = 0.90;

// Labels below are zero-based document indices. Keep speakers in the indexed text.
const UTTERANCES: &[&str] = &[
    // 0–5: dispute preparation
    "林律师：劳动仲裁的申请书我看了，先把加班费那一项单列。",
    "陈晓：加班费的证据呢，打卡记录和排班表我都拿到了。",
    "林律师：对，打卡记录要和工资流水逐月核对。",
    "赵敏：竞业限制协议找到了，补偿金那页没有签字。",
    "林律师：保密协议另算，别跟竞业限制混在一起。",
    "陈晓：仲裁那边说，送达回证得带原件去。",
    // 6–11: field study
    "周老师：访谈录音要先匿名化，尤其是里面的公司名称。",
    "赵敏：访谈提纲还少一题，离职以后补偿金到账了吗？",
    "周老师：嗯，样本偏差可能挺大，夜班工人还没访到。",
    "Mia: For the control group, let's match by shift and tenure.",
    "周老师：双人编码的分歧，下周拿原始录音来复核。",
    "Mia：匿名化的 transcript 可以共享，原始录音先别传。",
    // 12–17: release review
    "小许：灰度发布先开百分之十，观察一天再扩量。",
    "Kevin：离线队列里那个 retryUploadTask，断网后会跑两次。",
    "小许：这个 upload 重试得加去重，别让用户收到两条通知。",
    "Kevin：我把 requestTraceId 加进日志了，能串起两次请求。",
    "小许：如果崩溃率反弹，灰度发布就回滚到上个版本。",
    "Mia: The retention dashboard still counts reinstalled devices twice.",
    // 18–23: follow-ups with overlapping vocabulary
    "陈晓：公司发来的工资流水少了三月，得再催一次。",
    "赵敏：保密协议的英文版，NDA 里的期限也要改吗？",
    "周老师：control group 这边也得补夜班样本。",
    "Kevin：日志里的设备号要匿名化，不能直接贴到工单。",
    "小许：离线录音导出 PDF 的时候，时间戳丢了。",
    "林律师：录音要作为证据提交，记得保留原始文件。",
];

const QUERIES: &[(&str, &[usize])] = &[
    ("劳动仲裁", &[0]),
    ("加班费的证据有哪些", &[1]),
    ("打卡记录", &[1, 2]),
    ("工资流水少了哪月", &[18]),
    ("林律师说的竞业限制", &[4]),
    ("送达回证得带", &[5]),
    ("NDA 期限", &[19]),
    ("周老师 访谈录音", &[6]),
    ("样本偏差 夜班", &[8]),
    ("control group", &[9, 20]),
    ("双人编码怎么复核", &[10]),
    ("匿名化 transcript 能共享吗", &[11]),
    ("灰度发布", &[12, 16]),
    ("发布后崩溃率高了怎么办", &[16]),
    ("retryUploadTask", &[13]),
    ("trace id 日志", &[15]),
    ("retention dashboard", &[17]),
    ("Kevin 提到的匿名化", &[21]),
    ("导出 PDF 时间戳", &[22]),
    ("林律师说录音当证据要留什么", &[23]),
];

fn query_metrics(ranked: &[usize], relevant: &[usize]) -> (f64, f64) {
    let rr = ranked
        .iter()
        .take(10)
        .position(|id| relevant.contains(id))
        .map_or(0.0, |i| 1.0 / (i + 1) as f64);
    let top_five = &ranked[..ranked.len().min(5)];
    let found = relevant.iter().filter(|id| top_five.contains(id)).count();
    (rr, found as f64 / relevant.len() as f64)
}

// Macro-average so queries with several relevant utterances get equal weight.
fn retrieval() -> (f64, f64) {
    let mut index = ContextSearchIndex::build(UTTERANCES);
    let mut rr = 0.0;
    let mut recall = 0.0;
    for &(query, relevant) in QUERIES {
        let ranked = index.query_indices(query, 10);
        let (score, fraction) = query_metrics(&ranked, relevant);
        rr += score;
        recall += fraction;
        if score < 1.0 || fraction < 1.0 {
            eprintln!("retrieval {query:?}: relevant {relevant:?}, ranked {ranked:?}");
        }
    }
    (rr / QUERIES.len() as f64, recall / QUERIES.len() as f64)
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Accept,
    Citation,
    Heard,
    Percentage,
    Ratio,
    Wage,
    Unexpected,
}

#[derive(Default)]
struct Grounding {
    accepted: usize,
    valid: usize,
    blocked: usize,
    invalid: usize,
    wrong_reason: usize,
}

fn grounding() -> Grounding {
    use Verdict::*;
    let mut spine = UtteranceSpine::new("review");
    for (i, text) in [
        "林律师：仲裁申请书请在周五提交。",
        "陈晓：这份合同写的月薪是两万元。",
        "赵敏：上个月访谈的回收率是百分之八十。",
        "林律师：这份和解协议写明，补偿按月薪的60%计算。",
        "Mia：试点组的 retention 是 12.5 percent。",
        "小许：语音识别把灰度发布写成了灰度发步。",
        "陈晓：工资流水已经拿到。问卷回收率是80%。",
        "小许：渠道返佣按成交额的５％计算。",
    ]
    .iter()
    .enumerate()
    {
        let start = i as u64 * 4000;
        let id = spine.append_segment(*text, start, start + 4000, "zh", "synthetic");
        assert!(id.is_some(), "missing synthetic utterance {i}");
    }

    let draft = || MeetingMinutes {
        version: 2,
        spine_revision: spine.revision(),
        title: "项目复盘".into(),
        overview: String::new(),
        topics: vec![],
        decisions: vec![],
        actions: vec![],
        questions: vec![],
        fishbones: vec![],
        terms: vec![],
        custom_sections: vec![],
        chapters: vec![],
        organized: vec![],
        review_items: vec![],
    };
    let citation = |id| SegmentId::new(id).unwrap_or_else(|| panic!("invalid fixture S{id}"));
    let point = |claim: &str, ids: &[u32]| {
        let mut minutes = draft();
        minutes.decisions.push(MinutePoint {
            claim: claim.into(),
            citations: ids.iter().copied().map(citation).collect(),
            speaker: None,
            owner: None,
            due: None,
        });
        minutes
    };
    let term = |heard: &str, id| {
        let mut minutes = draft();
        minutes.terms.push(MinuteTerm {
            term: "灰度发布".into(),
            definition: "逐步扩大试点范围".into(),
            heard: vec![heard.into()],
            adoption: MinuteTermAdoption::Suggested,
            citations: vec![citation(id)],
        });
        minutes
    };
    let cases = [
        (Accept, point("周五提交仲裁申请书", &[1])),
        (Accept, point("访谈回收率80%", &[3])),
        (Accept, point("试点组 retention 为12.50%", &[5])),
        (Accept, point("补偿按月薪的60%计算", &[4])),
        (Accept, point("渠道返佣按成交额的5%计算", &[8])),
        (Accept, term("灰度发步", 6)),
        (Citation, point("周五提交仲裁申请书", &[1, 9])),
        (Citation, point("周五提交仲裁申请书", &[])),
        (Heard, term("灰度法布", 6)),
        (Heard, term("灰度发步", 5)),
        (Percentage, point("访谈回收率为81%", &[3])),
        (Percentage, point("试点组 retention 为80%", &[5])),
        (Percentage, point("retention 为负百分之十二点五", &[5])),
        (Ratio, point("按80%计算返佣", &[3, 8])),
        (Ratio, point("以成交额为基数按12.5%计算", &[5])),
        (Wage, point("补偿等于月薪乘以80%", &[2, 3])),
        (Wage, point("工资 × 80%", &[7])),
    ];

    let mut result = Grounding::default();
    for (expected, minutes) in cases {
        let actual = match validate_minutes_grounding(&minutes, &spine) {
            Ok(()) => Accept,
            Err(MinutesValidationError::InvalidCitation { .. }) => Citation,
            Err(MinutesValidationError::UngroundedHeardVariant { .. }) => Heard,
            Err(MinutesValidationError::UncitedPercentageNumber { .. }) => Percentage,
            Err(MinutesValidationError::BaselessRatioCalculation { .. }) => Ratio,
            Err(MinutesValidationError::UngroundedWageCalculation { .. }) => Wage,
            Err(_) => Unexpected,
        };
        if expected == Accept {
            result.valid += 1;
            result.accepted += usize::from(actual == Accept);
        } else {
            result.invalid += 1;
            result.blocked += usize::from(actual != Accept);
            result.wrong_reason += usize::from(actual != Accept && actual != expected);
        }
        if actual != expected {
            eprintln!("grounding: expected {expected:?}, got {actual:?} for {minutes:?}");
        }
    }
    result
}

struct Timeline {
    name: &'static str,
    duration_ms: u64,
    speech_ms: &'static [(u64, u64)],
    cafe: bool,
    expected: Option<(u64, SegmentDecision)>,
}

const TIMELINES: [Timeline; 4] = [
    Timeline {
        name: "quiet",
        duration_ms: 150_000,
        speech_ms: &[],
        cafe: false,
        expected: None,
    },
    Timeline {
        name: "clean",
        duration_ms: 130_000,
        // The first pause is too early. The second lasts 2.5 s.
        speech_ms: &[(0, 50_000), (53_000, 125_000), (127_500, 130_000)],
        cafe: false,
        expected: Some((127_000, SegmentDecision::RotateOnSilence)),
    },
    Timeline {
        name: "continuous",
        duration_ms: 305_000,
        speech_ms: &[(0, 305_000)],
        cafe: false,
        expected: Some((300_000, SegmentDecision::RotateOnHardCap)),
    },
    Timeline {
        name: "cafe",
        duration_ms: 128_000,
        speech_ms: &[(10_000, 18_000), (113_000, 122_000)],
        cafe: true,
        expected: Some((124_000, SegmentDecision::RotateOnSilence)),
    },
];

fn evaluate_timeline(scene: &Timeline) -> (bool, usize, usize) {
    use std::f64::consts::TAU;
    let mut vad = match AllDayVadSegmenter::new(16_000, VadSegmenterConfig::default()) {
        Ok(vad) => vad,
        Err(error) => {
            eprintln!("VAD {}: {error}", scene.name);
            return (false, 0, 0);
        }
    };
    // One 20 ms frame contains four periods of a 200 Hz voiced tone.
    let tone: [f64; 320] = std::array::from_fn(|i| (TAU * i as f64 / 80.0).sin());
    let mut seed = 705_u32;
    let mut noise = 0;
    let mut start = 0;
    let mut cuts = Vec::new();
    let mut false_cuts = 0;
    let mut detected = false;
    let mut adapted = !scene.cafe;
    for ms in (0..scene.duration_ms).step_by(20) {
        let speaking = scene.speech_ms.iter().any(|&(a, b)| (a..b).contains(&ms));
        let peak = if speaking {
            5000.0 + 1500.0 * (TAU * ms as f64 / 260.0).sin()
        } else {
            0.0
        };
        let frame = tone.map(|sample| {
            if scene.cafe {
                // Low-pass seeded noise, approximately 0.02 RMS at full scale.
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                noise = (noise + (seed >> 20) as i32 - 2048) / 2;
            }
            (sample * peak) as i16 + noise as i16
        });
        let end = ms + 20;
        let decision = vad.feed_pcm16(&frame, end - start);
        detected |= speaking && vad.phase() == VadPhase::Speech;
        if scene.cafe && end == 10_000 {
            adapted = !vad.seen_speech() && (0.015..=0.025).contains(&vad.noise_floor());
        }
        if decision != SegmentDecision::Continue {
            false_cuts += usize::from(speaking && decision == SegmentDecision::RotateOnSilence);
            cuts.push((end, decision));
            start = end;
            vad.reset_segment();
        }
    }
    let speech_ok = if scene.speech_ms.is_empty() {
        !vad.seen_speech()
    } else {
        detected
    };
    let pass = cuts == scene.expected.as_slice() && false_cuts == 0 && adapted && speech_ok;
    if !pass {
        eprintln!(
            "VAD {}: expected {:?}, got {cuts:?}, speech_ok={speech_ok}, adapted={adapted}",
            scene.name, scene.expected
        );
    }
    (pass, cuts.len(), false_cuts)
}

fn dedup_eval() -> (usize, usize, usize) {
    let make = |id: &str, text: &str| SourcedItem {
        id: id.into(),
        kind: ItemKind::Task,
        text: text.into(),
        sources: Vec::new(),
        review: ReviewState::Proposed,
        completed: false,
        user_edited: false,
        due: None,
    };
    let cases = [
        ("请尽快核对发票", "核对发票", Some(ItemRelation::PossibleDuplicate)),
        ("周六提交季度报告", "周五提交季度报告", Some(ItemRelation::PossibleUpdate)),
        ("暂缓提交论文", "提交论文", Some(ItemRelation::PossibleUpdate)),
        ("联系张三签合同", "联系李四签合同", None),
        ("准备 Q1 报告", "准备 Q2 报告", None),
        ("向供应商支付一万元采购款", "向供应商支付十一万元采购款", None),
    ];
    let mut matched = 0;
    let mut false_positives = 0;
    for &(left, right, ref expected) in &cases {
        let got = find_related_item_hint(&make("new", left), &[&make("old", right)])
            .map(|h| h.relation);
        if got == *expected {
            matched += 1;
        } else if expected.is_none() && got.is_some() {
            false_positives += 1;
        }
    }
    (matched, cases.len(), false_positives)
}

fn multi_day_rollup_eval() -> (usize, usize) {
    let mut s1 = UtteranceSpine::new("rec-1");
    let _ = s1.append_segment("甲：本周先冻结音频接口。", 0, 1_000, "zh", "eval");
    let mut s2 = UtteranceSpine::new("rec-2");
    let _ = s2.append_segment("乙：下周推进端到端延迟压测。", 0, 1_000, "zh", "eval");
    let inputs = [
        RollupRecordInput {
            record_id: "rec-1",
            date: "2026-12-28",
            mode_label: "随心闪记",
            title: "闪记",
            project: None,
            summary_overview: None,
            spine: &s1,
            highlights: &[],
        },
        RollupRecordInput {
            record_id: "rec-2",
            date: "2026-12-29",
            mode_label: "实时纪要",
            title: "周会",
            project: None,
            summary_overview: None,
            spine: &s2,
            highlights: &[],
        },
    ];
    let Ok(plan) = build_multi_day_rollup_plan(
        "2026-12-28 至 2026-12-29",
        "deepseek-chat",
        &inputs,
        4_000,
    ) else {
        return (0, 3);
    };
    let valid_json = r#"{"overview":"先冻结音频接口 [rec-1:S1]，再推进压测 [rec-2:S1]。","themes":[{"title":"性能与接口","evolution":"从接口冻结走向延迟压测 [rec-1:S1] [rec-2:S1]","citations":[{"recordId":"rec-1","segmentId":1},{"recordId":"rec-2","segmentId":1}]}],"openQuestions":[]}"#;
    let bad_inline = r#"{"overview":"虚构引用 [rec-1:S99]。","themes":[{"title":"主题","evolution":"有效引用 [rec-1:S1]","citations":[{"recordId":"rec-1","segmentId":1}]}],"openQuestions":[]}"#;
    let uncited = r#"{"overview":"纯摘要没有引用。","themes":[],"openQuestions":[]}"#;
    let checks = [
        parse_and_validate_multi_day_rollup(valid_json, &plan.grounding).is_ok(),
        parse_and_validate_multi_day_rollup(bad_inline, &plan.grounding).is_err(),
        parse_and_validate_multi_day_rollup(uncited, &plan.grounding).is_err(),
    ];
    (checks.iter().filter(|&&ok| ok).count(), checks.len())
}

fn waveform_eval() -> bool {
    // 1.5s mono 16kHz PCM16: 0.4s speech + 0.7s silence + 0.4s speech
    let sample_rate = 16_000u32;
    let mut pcm = Vec::with_capacity(24_000 * 2);
    for i in 0..24_000usize {
        let sample: i16 = if (6_400..17_600).contains(&i) {
            0
        } else if i % 2 == 0 {
            18_000
        } else {
            -18_000
        };
        pcm.extend_from_slice(&sample.to_le_bytes());
    }
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&((36 + pcm.len()) as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(&pcm);
    let mut cursor = Cursor::new(wav);
    match extract_wav_waveform(&mut cursor, DEFAULT_WAVEFORM_BUCKETS) {
        Ok(wf) => !wf.peaks.is_empty() && !wf.silence_spans.is_empty() && wf.peaks.iter().copied().max().unwrap_or(0) > 100,
        Err(_) => false,
    }
}

fn status(pass: bool) -> &'static str {
    if pass {
        "PASS"
    } else {
        "FAIL"
    }
}

fn main() -> ExitCode {
    let mut strict = false;
    let mut json = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--strict" => strict = true,
            "--json" => json = true,
            _ => {
                eprintln!("Usage: quality_eval [--strict] [--json]");
                return ExitCode::from(2);
            }
        }
    }

    let (mrr, recall) = retrieval();
    let retrieval_ok = mrr >= MRR_MIN && recall >= RECALL_MIN;
    let g = grounding();
    let tpr = g.accepted as f64 / g.valid as f64;
    let tnr = g.blocked as f64 / g.invalid as f64;
    let grounding_ok = tpr >= 1.0 && tnr >= 1.0 && g.wrong_reason == 0;

    let mut matched = 0;
    let mut false_cuts = 0;
    let mut counts = Vec::new();
    for scene in &TIMELINES {
        let (ok, cuts, early) = evaluate_timeline(scene);
        matched += usize::from(ok);
        false_cuts += early;
        counts.push(format!(r#""{}":{}"#, scene.name, cuts));
    }
    let total = TIMELINES.len();
    let vad_ok = matched == total && false_cuts == 0;
    let (dedup_matched, dedup_total, dedup_fp) = dedup_eval();
    let dedup_ok = dedup_matched == dedup_total && dedup_fp == 0;
    let (rollup_matched, rollup_total) = multi_day_rollup_eval();
    let rollup_ok = rollup_matched == rollup_total;
    let waveform_ok = waveform_eval();
    let passed = retrieval_ok && grounding_ok && vad_ok && dedup_ok && rollup_ok && waveform_ok;

    if json {
        println!(
            concat!(
                r#"{{"passed":{},"retrieval":{{"passed":{},"utterances":{},"queries":{},"#,
                r#""mrr_at_10":{:.6},"recall_at_5":{:.6},"min_mrr_at_10":{},"min_recall_at_5":{}}},"#,
                r#""grounding":{{"passed":{},"valid":{},"invalid":{},"tpr":{:.6},"tnr":{:.6},"#,
                r#""min_tpr":1,"min_tnr":1,"wrong_reason":{}}},"#,
                r#""vad":{{"passed":{},"matched":{},"timelines":{},"false_silence_cuts":{},"cuts":{{{}}}}},"#,
                r#""item_dedup":{{"passed":{},"matched":{},"total":{},"false_positives":{}}},"#,
                r#""multi_day_rollup":{{"passed":{},"matched":{},"total":{}}},"#,
                r#""waveform":{{"passed":{}}}}}"#
            ),
            passed, retrieval_ok, UTTERANCES.len(), QUERIES.len(),
            mrr, recall, MRR_MIN, RECALL_MIN,
            grounding_ok, g.valid, g.invalid, tpr, tnr, g.wrong_reason,
            vad_ok, matched, total, false_cuts, counts.join(","),
            dedup_ok, dedup_matched, dedup_total, dedup_fp,
            rollup_ok, rollup_matched, rollup_total,
            waveform_ok
        );
    } else {
        println!("Suite              Status  Metrics (required)");
        println!(
            "Spoken retrieval   {}    MRR@10 {mrr:.4} (>={MRR_MIN:.2})  Recall@5 {recall:.4} (>={RECALL_MIN:.2})",
            status(retrieval_ok)
        );
        println!(
            "Minutes grounding  {}    TPR {tpr:.4} (1.00)  TNR {tnr:.4} (1.00)  wrong reasons {} (0)",
            status(grounding_ok), g.wrong_reason
        );
        println!(
            "All-day VAD        {}    exact timelines {matched}/{total}  false silence cuts {false_cuts} (0)",
            status(vad_ok)
        );
        println!(
            "Item dedup         {}    exact pairs {dedup_matched}/{dedup_total}  false positives {dedup_fp} (0)",
            status(dedup_ok)
        );
        println!(
            "Multi-day rollup   {}    grounding checks {rollup_matched}/{rollup_total}",
            status(rollup_ok)
        );
        println!(
            "WAV waveform       {}    envelope + silence spans verified",
            status(waveform_ok)
        );
    }
    if strict && !passed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[test]
fn rank_cutoffs_and_partial_recall() {
    let ranked = [9, 4, 3, 5, 2, 7, 6, 8, 0, 1, 10];
    assert_eq!(query_metrics(&ranked, &[4, 7]), (0.5, 0.5));
    assert_eq!(query_metrics(&ranked, &[2]), (0.2, 1.0));
    assert_eq!(query_metrics(&ranked, &[1]), (0.1, 0.0));
    assert_eq!(query_metrics(&ranked, &[10]), (0.0, 0.0));
}
