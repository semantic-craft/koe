use std::collections::BTreeSet;

use super::json::write_escaped_json_string;
use crate::domain::{SegmentId, UtteranceSegment, UtteranceSpine};

const MARK_PAUSE_FALLBACK_WINDOW_MS: u64 = 1_000;

fn segment_distance_ms(seg: &UtteranceSegment, timestamp_ms: u64) -> u64 {
    if timestamp_ms < seg.start_ms {
        seg.start_ms - timestamp_ms
    } else {
        timestamp_ms.saturating_sub(seg.end_ms)
    }
}

/// Formats an [`UtteranceSpine`] for LLM minutes grounding, tagging segments covered by
/// hardware double-tap `marks_ms` (or nearest within `1,000 ms` on an inter-segment pause)
/// as `[S# ★ 重点标记]` while formatting unmarked segments identically to
/// [`UtteranceSpine::format_cited_sources`].
#[must_use]
pub fn format_numbered_transcript_with_marks(spine: &UtteranceSpine, marks_ms: &[u64]) -> String {
    if spine.is_empty() {
        return String::new();
    }
    let mut flagged: BTreeSet<SegmentId> = BTreeSet::new();
    for &mark_ms in marks_ms {
        if let Some(seg) = spine.segment_covering_ms(mark_ms) {
            flagged.insert(seg.id);
        } else if let Some(nearest) = spine
            .iter()
            .min_by_key(|seg| (segment_distance_ms(seg, mark_ms), seg.id))
            .filter(|seg| segment_distance_ms(seg, mark_ms) <= MARK_PAUSE_FALLBACK_WINDOW_MS)
        {
            flagged.insert(nearest.id);
        }
    }
    spine
        .iter()
        .map(|seg| {
            let tag = if flagged.contains(&seg.id) {
                format!("{} ★ 重点标记", seg.id)
            } else {
                seg.id.to_string()
            };
            match &seg.speaker {
                Some(spk) if !spk.is_empty() => format!("[{tag}] {spk}: {}", seg.text),
                _ => format!("[{tag}] {}", seg.text),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl UtteranceSpine {
    /// Formats every segment for LLM minutes prompts, flagging segments matched by
    /// `marks_ms` as `[S# ★ 重点标记]` while keeping unflagged lines identical to
    /// [`Self::format_cited_sources`].
    #[must_use]
    pub fn format_numbered_transcript_with_marks(&self, marks_ms: &[u64]) -> String {
        format_numbered_transcript_with_marks(self, marks_ms)
    }
}

/// Builds the trilingual (`zh` / `en` / `ja`) meeting minutes LLM system/user prompt with
/// optional custom template sections, custom instructions, and hot-word vocabulary hints.
#[must_use]
pub fn build_meeting_minutes_prompt(
    numbered_transcript: &str,
    locale_code: &str,
    custom_sections: &[String],
    custom_instructions: Option<&str>,
    vocabulary: &[String],
) -> String {
    let system = build_meeting_minutes_system_prompt(
        locale_code,
        custom_sections,
        custom_instructions,
        vocabulary,
        MinutesStyle::Meeting,
    );
    let heading = match locale_code {
        "en" => "Numbered transcript:",
        "ja" => "番号付き文字起こし:",
        _ => "带编号原话：",
    };
    format!("{system}\n\n{heading}\n{numbered_transcript}")
}

/// Organization of the same grounded v2 minutes schema.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MinutesStyle {
    /// Discussion and outcomes.
    Meeting,
    /// Personal reading and reflection.
    ReadingNote,
    /// Chronological daily outline.
    AllDayOutline,
}

/// Builds the reusable system instructions for structured minutes. Send the numbered
/// transcript separately in the user message.
#[must_use]
pub fn build_meeting_minutes_system_prompt(
    locale_code: &str,
    custom_sections: &[String],
    custom_instructions: Option<&str>,
    vocabulary: &[String],
    style: MinutesStyle,
) -> String {
    let sections: Vec<String> = custom_sections
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let extra = custom_instructions
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("\n- {s}"))
        .unwrap_or_default();

    let clean_vocab: Vec<String> = vocabulary
        .iter()
        .map(|w| w.trim().to_string())
        .filter(|w| !w.is_empty())
        .take(200)
        .collect();

    let mut custom_schema = String::new();
    let mut custom_rule = extra.clone();
    if !sections.is_empty() {
        let entries: Vec<String> = sections
            .iter()
            .map(|h| {
                let mut key = String::new();
                write_escaped_json_string(h, &mut key);
                format!("    {key}: [{{ \"text\": \"...\", \"sources\": [\"S1\"] }}]")
            })
            .collect();
        custom_schema = format!(",\n  \"custom\": {{\n{}\n  }}", entries.join(",\n"));
        custom_rule = match locale_code {
            "en" => format!(
                "\n- Fill \"custom\" with the template sections ({}); use [] when a section has no grounded points.{extra}",
                sections.join(", ")
            ),
            "ja" => format!(
                "\n- \"custom\" にはテンプレートの各セクション（{}）を入れ、該当がない場合は [] にしてください。{extra}",
                sections.join("、")
            ),
            _ => format!(
                "\n- 按模板填写 \"custom\" 中的各个分栏（{}），原话未提及时填 []。{extra}",
                sections.join("、")
            ),
        };
    }

    custom_rule.push_str(match (locale_code, style) {
        ("en", MinutesStyle::ReadingNote) => "\n- Write a short reading or idea note with a thematic title, overview, topics and cited points. Use actions only for explicit next steps.",
        ("ja", MinutesStyle::ReadingNote) => "\n- 読書や発想の短い題名、概要、話題別の根拠付き要点、明示された行動をまとめてください。",
        ("en", MinutesStyle::AllDayOutline) => "\n- Organize the day by chronological activity, keeping unrelated contexts separate.",
        ("ja", MinutesStyle::AllDayOutline) => "\n- 一日の活動を時系列で整理し、別の話題を混ぜないでください。",
        ("en", MinutesStyle::Meeting) => "\n- Organize discussion, decisions, assignments, and open questions by meeting agenda. Every sentence in \"overview\" must copy its source transcript sentence verbatim; put synthesis in cited body sections. In \"actions\", keep the committed verb phrase verbatim in \"text\", put the deadline verbatim in \"due\", and set \"owner\" only to the speaker label who explicitly accepted. Cross-turn acceptances must cite both request and reply. Rescheduled, withdrawn, reassigned, or disputed commitments must cite both original and superseding turns and move unconfirmed items to \"questions\". Never use vocabulary terms to identify speakers.",
        ("ja", MinutesStyle::Meeting) => "\n- 会議の議題ごとに議論、決定事項、分担、未解決の問いを整理してください。\"overview\" の各文は該当する元の発言文をそのまま転記し、要約や補足は出典付きの本文に置いてください。\"actions\" の \"text\" には約束された動作と対象を原文のまま入れ、期限は原文のまま \"due\" に分け、\"owner\" には本人が明示的に引き受けた発言者ラベルのみを入れてください。発言をまたぐ承諾は依頼と返答の両方を引用し、延期・撤回・引き継ぎ・異議がある場合は前後の文を両方引用して未再確認の項目を \"questions\" に移してください。用語リストから人名を推定しないでください。",
        (_, MinutesStyle::Meeting) => "\n- 按会议议题梳理讨论、决定、分工与未决问题。概览每句沿用对应原句，细节放在带出处的正文。actions 的 text 沿用承诺中的动作和对象，期限原样单列 due，owner 只填本人明确接受时的发言标签。跨句答应须同时引用请求和答复。改期、撤回、转派或反对须同时引用前后原句，未重新确认的列入 questions。词表不能用来认定人名。",
        (_, MinutesStyle::ReadingNote) => "\n- 写成读书或个人思考笔记。写清真正关注的对象、具体术语和卡在哪里。分清作者的方法、说话人的理解和打算怎样用，顺带提及的对象不派任务。",
        (_, MinutesStyle::AllDayOutline) => "\n- 按发生顺序将全天活动分为独立主题，概括各时段进展与待办，不跨场景拼接结论。",
    });

    custom_rule.push_str(match locale_code {
        "en" => "\n- Name the actual subject and question in the title. A brief thought can stand as one sentence without repeated sections. For longer notes connect the reasoning, example, objection and revision. Keep each open question distinct.\n- Attribute ideas to the identified speaker, including an AI only when identified. Keep unknown speaker labels. Separate reported ideas from personal applications. Quote verbatim. Ground the title and overview in cited details.\n- Preserve uncertainty throughout. Suggestions and hypotheses belong in points. Only explicit decisions belong in decisions. List current, concrete next steps in order as separate candidates for user confirmation. Retain withdrawn plans only as context with the reason for changing course.",
        "ja" => "\n- 題名に対象と疑問を具体的に示し、短い発想は一文で十分です。重複を避け、例、反論、考えが変わった理由をつなぎ、未解決の問いを個別に残してください。\n- 発言者の番号を保持し、AIや本人と分かる場合だけ明記してください。紹介された考えと本人の応用を区別し、引用は原文のまま、題名と概要は出典付きの本文から導いてください。\n- 提案や仮説は意見として記し、明示的な決定だけを decisions に入れてください。撤回した案は経緯に残し、現在の具体的な手順だけを順番に分けて actions に確認候補として入れてください。",
        _ => "\n- 标题点出具体对象和最关心的问题，overview 用短句说清思路。寥寥几句原话可以一句成篇，不为凑栏目重复。长内容按意思分段，把比较、例子、质疑、反驳和推断之间的联系讲清楚。\n- 交代谁提出什么、谁追问或反对。只有身份明确时才写用户、AI 或姓名，否则沿用说话人编号，不凭口吻猜身份。引号内逐字引用，归纳用自己的话，综合多句时列齐依据。标题、概览的判断都能从带出处的正文核对。\n- 保留猜想的语气、尚缺的证据和每个未解的疑问。结束谈话不等于问题已解决。个人建议、设想放在 points，只有明确拍板的事项才列入 decisions，标题和概览也不能把建议写成共识。\n- 改口时保留原想法、改变理由和最后的选择。actions 只列仍然有效、明确要做的事，按先后拆为逐条可核对的待确认候选。核实某个方案不等于承诺实施。不得推断负责人、日期、确认或执行结果。没有可辨认的内容时不编写笔记。",
    });

    custom_rule.push_str(match locale_code {
        "en" => "\n- Give chapters short semantic titles and strictly increasing start IDs from S1. Start a new chapter when a theme returns. Keep topics thematic. Write organized as connected, cited paragraphs, preserving qualifications, attribution and corrections.",
        "ja" => "\n- chapters は S1 から原文順の開始番号と短い見出しを記入し、同じ話題に戻っても新しい章にしてください。topics は主題別のままにします。organized は段落ごとに出典を示し、話者、留保、訂正を保ってください。",
        _ => "\n- chapters 以 S1 开头，按原文顺序严格递增标出各章第一句和简短语义标题。话题中断后再回来另起一章。topics 仍按主题归纳。organized 写成可连读的整理稿，每段列齐原句编号，保留归属、限定、异议和更正，去除口头重复。简短录音可只写一章一段。",
    });

    custom_rule.push_str(match locale_code {
        "en" => "\n- Each organized entry must be an object with text and a nonempty sources array of actual sentence IDs. Never use plain strings. If no paragraph can be cited, return [].",
        "ja" => "\n- organized の各段落は text と空でない sources 配列を持つオブジェクトにし、原文の番号を示してください。文字列だけの配列は禁止です。出典を示せない場合は [] を返してください。",
        _ => "\n- organized 中每段都必须是含 text 和 sources 的对象。sources 用非空数组列出真实原句编号。禁止直接填写字符串。没有可引用的段落就返回 []。",
    });

    let vocab_rule = if clean_vocab.is_empty() {
        String::new()
    } else {
        let joined = clean_vocab.join(", ");
        match locale_code {
            "en" => format!(
                "\n- Known terms / proper nouns (correct obvious homophone ASR errors to these spellings when context matches, and cite the original sentence): {joined}"
            ),
            "ja" => format!(
                "\n- 既知の固有名詞・専門用語（同音異字の認識誤りがあれば文脈に応じてこの表記に揃え、元の文の番号を引用してください）：{joined}"
            ),
            _ => format!(
                "\n- 已知专有名词/术语表（若原话中有同音或近音识别错误，请在纪要与 terms.name 中统一写成以下标准写法，并在 terms.heard 中列出原话里实际出现的错别字，同时引用原句编号）：{}",
                clean_vocab.join("、")
            ),
        }
    };

    match locale_code {
        "en" => format!(
            "Turn the numbered transcript into a coherent note.\nReturn ONLY a single JSON object (no markdown fences, no commentary) matching this exact schema:\n{{\n  \"schemaVersion\": 2,\n  \"title\": \"Concise title (<= 16 words)\",\n  \"overview\": \"Overview, one sentence for a brief thought\",\n  \"chapters\": [{{\"title\": \"Chapter heading\", \"start\": \"S1\"}}],\n  \"organized\": [{{\"text\": \"Cited paragraph\", \"sources\": [\"S1\"]}}],\n  \"topics\": [\n    {{\n      \"text\": \"Topic title\",\n      \"summary\": \"1-2 sentence synthesis of this topic\",\n      \"sources\": [\"S1\", \"S2\"],\n      \"points\": [\n        {{ \"text\": \"Specific viewpoint, argument, or fact\", \"sources\": [\"S1\"] }}\n      ],\n      \"fishbone\": {{\n        \"question\": \"Core problem or question (optional: include ONLY when the topic analyzes causes of an issue)\",\n        \"branches\": [\n          {{ \"text\": \"Cause category\", \"detail\": \"Specific cause\", \"sources\": [\"S2\"] }}\n        ]\n      }}\n    }}\n  ],\n  \"decisions\": [\n    {{ \"text\": \"Decision reached\", \"sources\": [\"S3\"] }}\n  ],\n  \"actions\": [\n    {{ \"text\": \"Concrete next step\", \"owner\": \"Person (optional)\", \"due\": \"Deadline (optional)\", \"sources\": [\"S4\"] }}\n  ],\n  \"questions\": [\n    {{ \"text\": \"Unresolved question or risk\", \"sources\": [\"S5\"] }}\n  ],\n  \"terms\": [\n    {{ \"name\": \"Proper noun or domain term (<= 6 items)\", \"note\": \"Brief role or meaning in this recording\", \"heard\": [\"Exact substring in cited S# if ASR misheard it\"], \"sources\": [\"S1\"] }}\n  ],\n  \"reviewItems\": [\"S3: possible ASR error or ambiguity worth checking\"]{custom_schema}\n}}\n\nStrict grounding rules:\n- Every item in topics, topic.points, fishbone.branches, decisions, actions, questions, and terms MUST have a non-empty \"sources\" array containing only sentence IDs (S1, S2, ...) that directly support it.\n- Sentences tagged with \"[S# ★ 重点标记]\" were explicitly marked by the user during recording; prioritize surfacing their grounded key points, decisions, or action items, while keeping JSON \"sources\" strictly bare sentence IDs (such as \"S1\").\n- Never invent facts, numbers, ratios, formulas, or deadlines not stated in the transcript.\n- Never combine numbers from different sentences to infer a formula or calculation (e.g., do NOT write \"salary is base * 80%\" or \"calculated at 80% of X\" unless a single source sentence explicitly states that exact calculation).\n- Use [] for any list that has no grounded items; omit \"fishbone\" when a topic is not a root-cause discussion; omit \"owner\" / \"due\" when not explicitly mentioned.\n- In \"terms.heard\", include ONLY exact substrings that literally appear in the cited sentences when ASR misheard the term; omit \"heard\" if the transcript already uses the canonical spelling.\n- Keep the language of the transcript.{custom_rule}{vocab_rule}"
        ),
        "ja" => format!(
            "番号付きの文字起こしを、後から読み返せるノートにまとめてください。\nマークダウンのコードブロックや説明文は一切付けず、次のスキーマに厳密に従う JSON オブジェクトのみを返してください:\n{{\n  \"schemaVersion\": 2,\n  \"title\": \"簡潔なタイトル（25文字以内）\",\n  \"overview\": \"短い発言は一文でまとめる概要\",\n  \"chapters\": [{{\"title\": \"章の見出し\", \"start\": \"S1\"}}],\n  \"organized\": [{{\"text\": \"出典付きの段落\", \"sources\": [\"S1\"]}}],\n  \"topics\": [\n    {{\n      \"text\": \"トピック見出し\",\n      \"summary\": \"このトピックの1〜2文のまとめ\",\n      \"sources\": [\"S1\", \"S2\"],\n      \"points\": [\n        {{ \"text\": \"具体的な発言・論点・事実\", \"sources\": [\"S1\"] }}\n      ],\n      \"fishbone\": {{\n        \"question\": \"中心となる問題・問い（原因分析をしているトピックのみ任意で記載）\",\n        \"branches\": [\n          {{ \"text\": \"要因カテゴリ\", \"detail\": \"具体的な原因\", \"sources\": [\"S2\"] }}\n        ]\n      }}\n    }}\n  ],\n  \"decisions\": [\n    {{ \"text\": \"決定事項\", \"sources\": [\"S3\"] }}\n  ],\n  \"actions\": [\n    {{ \"text\": \"具体的な次のアクション\", \"owner\": \"担当者（任意）\", \"due\": \"期限（任意）\", \"sources\": [\"S4\"] }}\n  ],\n  \"questions\": [\n    {{ \"text\": \"未解決の課題・疑問\", \"sources\": [\"S5\"] }}\n  ],\n  \"terms\": [\n    {{ \"name\": \"固有名詞・専門用語（最大6件）\", \"note\": \"この録音における簡単な説明\", \"heard\": [\"誤変換されている場合、引用した S# 内に実際に出現する文字列\"], \"sources\": [\"S1\"] }}\n  ],\n  \"reviewItems\": [\"S3: 認識誤りや曖昧さがあり確認が必要な箇所\"]{custom_schema}\n}}\n\n厳守事項:\n- topics、topic.points、fishbone.branches、decisions、actions、questions、terms の各要素には、根拠となる文番号（S1, S2, ...）のみを含む非空の \"sources\" 配列を必ず付けてください。\n- \"[S# ★ 重点标记]\" が付いた文は録音中にユーザーが重要箇所としてマークした発言です。根拠がある場合は要点・決定事項・アクションとして優先的に取り上げつつ、JSON の \"sources\" には必ず通常の文番号のみ（例: \"S1\"）を記載してください。\n- 文字起こしにない事実・数値・割合・計算式・期限を絶対に創作しないでください。\n- 複数の文の数値を組み合わせて計算式や割合を推測しないでください（1つの文で明言されていない限り「基本給×80%」「Xの80%で計算」等と書かないこと）。\n- 該当がない配列は [] にし、原因分析でないトピックでは \"fishbone\" を省略し、明言されていない \"owner\" / \"due\" は省略してください。\n- \"terms.heard\" には、音声認識の誤りがある場合に引用元の文にそのまま含まれる部分文字列のみを入れてください。元の文がすでに正しい表記なら \"heard\" は省略してください。{custom_rule}{vocab_rule}"
        ),
        _ => format!(
            "把带编号的原话整理成一篇可以直接回读的笔记。\n只返回一个 JSON 对象（不要 ``` 代码块，不要任何额外说明），严格符合以下结构：\n{{\n  \"schemaVersion\": 2,\n  \"title\": \"简短标题（20字以内）\",\n  \"overview\": \"概括思路，短记一句即可\",\n  \"chapters\": [{{\"title\": \"章节标题\", \"start\": \"S1\"}}],\n  \"organized\": [{{\"text\": \"带出处的整理段落\", \"sources\": [\"S1\"]}}],\n  \"topics\": [\n    {{\n      \"text\": \"主题标题\",\n      \"summary\": \"1到2句话概括该主题的核心内容\",\n      \"sources\": [\"S1\", \"S2\"],\n      \"points\": [\n        {{ \"text\": \"该主题下的具体观点、论据或事实\", \"sources\": [\"S1\"] }}\n      ],\n      \"fishbone\": {{\n        \"question\": \"核心问题（可选：仅在该主题讨论问题成因/故障排查时填写）\",\n        \"branches\": [\n          {{ \"text\": \"原因类别（如人员/流程/环境）\", \"detail\": \"具体原因说明\", \"sources\": [\"S2\"] }}\n        ]\n      }}\n    }}\n  ],\n  \"decisions\": [\n    {{ \"text\": \"明确作出的决定\", \"sources\": [\"S3\"] }}\n  ],\n  \"actions\": [\n    {{ \"text\": \"待用户确认的下一步\", \"owner\": \"负责人（原话未提则省略）\", \"due\": \"期限（原话未提则省略）\", \"sources\": [\"S4\"] }}\n  ],\n  \"questions\": [\n    {{ \"text\": \"未解决的问题或风险\", \"sources\": [\"S5\"] }}\n  ],\n  \"terms\": [\n    {{ \"name\": \"专有名词/人名/项目名/术语（最多6个）\", \"note\": \"在本次录音中的简短说明\", \"heard\": [\"若原话被识别成同音错字，填所引原句中实际出现的错字子串\"], \"sources\": [\"S1\"] }}\n  ],\n  \"reviewItems\": [\"S3：疑似识别有误或表述含糊、建议人工复核的地方\"]{custom_schema}\n}}\n\n严格约束：\n- topics、topic.points、fishbone.branches、decisions、actions、questions、terms 中的每一条都必须带有非空的 \"sources\" 数组，且只能引用直接支撑该条内容的原句编号（S1、S2……）。\n- 带有 \"[S# ★ 重点标记]\" 标签的原句是用户在录音时双击重点标记的关键时刻，请在有据前提下优先提炼其中的核心观点、结论或待办，但 JSON 的 \"sources\" 数组仍必须严格只填纯编号（如 \"S1\"）。\n- 严禁编造原话中没有的事实、数字、比例、计算公式、人名或期限。\n- 严禁把不同句子的数字拼在一起推算工资、基数或比例公式（例如原话未在同一句明确说出“按基本工资乘以80%计算”，绝不能自行合成此类算式）。\n- 没有对应内容的列表填 []；非原因分析的主题省略 \"fishbone\"；未明确提及的 \"owner\" / \"due\" 直接省略字段。\n- \"terms.heard\" 只能填写所引原句（sources）中逐字出现过的错别字子串；若原话本身写法正确则省略 \"heard\"。{custom_rule}{vocab_rule}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::minutes::{parse_meeting_minutes_json, validate_minutes_grounding};

    #[test]
    fn format_numbered_transcript_with_marks_flags_covered_and_pause_adjacent_segments_and_grounds_bare_citations() {
        let mut spine = UtteranceSpine::new("rec-marks");
        let s1 = spine
            .append_segment("开场同步本季度硬件排期。", 0, 2_000, "zh", "qwen")
            .unwrap();
        let s2 = spine
            .append_segment("下周五前必须完成离线流式压测。", 2_600, 5_000, "zh", "qwen")
            .unwrap();
        spine.set_speaker(s2, Some("Alice".into()));
        let s3 = spine
            .append_segment("普通补充背景说明。", 7_500, 9_000, "zh", "qwen")
            .unwrap();
        let s4 = spine
            .append_segment("确认全量门禁零告警合并。", 11_000, 13_000, "zh", "qwen")
            .unwrap();
        let _ = (s1, s3, s4);

        assert_eq!(
            format_numbered_transcript_with_marks(&spine, &[]),
            spine.format_cited_sources().join("\n")
        );

        let formatted = format_numbered_transcript_with_marks(&spine, &[3_200, 6_200, 10_400]);
        assert_eq!(
            formatted,
            "[S1] 开场同步本季度硬件排期。\n\
             [S2 ★ 重点标记] Alice: 下周五前必须完成离线流式压测。\n\
             [S3] 普通补充背景说明。\n\
             [S4 ★ 重点标记] 确认全量门禁零告警合并。"
        );

        for locale in ["zh", "en", "ja"] {
            let sys =
                build_meeting_minutes_system_prompt(locale, &[], None, &[], MinutesStyle::Meeting);
            assert!(sys.contains("★ 重点标记"), "missing mark rule for {locale}");
        }

        let llm_json = r#"{
            "schemaVersion": 2,
            "title": "离线流式压测安排",
            "overview": "明确了下周五前完成压测与全量门禁零告警要求。",
            "topics": [
                {
                    "text": "压测与门禁",
                    "summary": "跟进离线流式压测及门禁标准。",
                    "sources": ["S2", "S4"],
                    "points": [
                        { "text": "下周五前必须完成离线流式压测", "sources": ["S2"] }
                    ]
                }
            ],
            "decisions": [
                { "text": "全量门禁零告警合并", "sources": ["S4"] }
            ],
            "actions": [
                { "text": "完成离线流式压测", "owner": "Alice", "due": "下周五前", "sources": ["S2"] }
            ],
            "questions": [],
            "terms": [],
            "reviewItems": []
        }"#;
        let parsed = parse_meeting_minutes_json(llm_json, &spine)
            .expect("grounded minutes citing marked S# lines must parse");
        assert_eq!(validate_minutes_grounding(&parsed, &spine), Ok(()));
    }
}
