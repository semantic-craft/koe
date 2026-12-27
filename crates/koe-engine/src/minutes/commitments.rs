//! Positive evidence for personal commitments. Never use a name in model
//! prose or in a terminology suggestion to establish someone's identity.
use crate::domain::{MeetingMinutes, MinutePoint, SegmentId, UtteranceSegment, UtteranceSpine};

const CLAUSE_BREAKS: &[char] = &['。', '，', '；', '！', '？', ',', ';', '!', '?', '\n'];

const TASK_VERBS_ZH: &[&str] = &[
    "提交", "整理", "核对", "核实", "编写", "撰写", "发送", "完成", "准备", "收集", "打印",
    "联系", "审查", "修改", "上传", "下载", "复核", "校对", "审阅", "检查", "更新", "审核",
    "翻译", "访谈", "草拟", "补充",
];

const CHANGE_ZH: &[&str] = &[
    "撤回",
    "收回",
    "作废",
    "取消",
    "暂停",
    "作罢",
    "延期",
    "推迟",
    "改期",
    "改到",
    "改在",
    "改派",
    "移交",
    "搁置",
    "推到",
    "缓一缓",
    "有意见",
    "有保留",
    "改口",
    "改为",
    "改成",
    "改由",
    "转交",
    "转派",
    "换成",
    "反对",
    "异议",
    "暂缓",
    "先停",
    "算了",
    "放弃",
    "另定",
    "重新安排",
];

const REFUSAL_ZH: &[&str] = &[
    "先不做",
    "不做",
    "不干",
    "不接",
    "不负责",
    "不行",
    "不算",
    "不同意",
    "别做",
];

const CHANGE_EN: &[&str] = &[
    "cancel",
    "cancelled",
    "canceled",
    "canceling",
    "cancelling",
    "withdraw",
    "withdrawn",
    "withdrawing",
    "postpone",
    "postponed",
    "postponing",
    "delay",
    "delayed",
    "delaying",
    "reschedule",
    "rescheduled",
    "rescheduling",
    "disagree",
    "object",
    "objection",
    "objections",
    "reassign",
    "reassigned",
    "reassigning",
    "scratch",
    "drop",
    "dropped",
    "instead",
];

const GENERIC_ANAPHOR_TAILS: &[&str] = &[
    "",
    "了",
    "的",
    "事",
    "事情",
    "安排",
    "计划",
    "承诺",
    "任务",
    "工作",
    "分工",
    "提议",
    "方案",
    "说的",
    "讲的",
    "提的",
    "的事",
    "的事情",
    "的安排",
    "的计划",
    "的承诺",
    "的任务",
    "的工作",
    "的分工",
    "的提议",
    "的方案",
];

fn sentence(text: &str) -> &str {
    text.trim().trim_end_matches(['。', '！', '!', '.']).trim()
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| text.get(prefix.len()..))
        .flatten()
}

fn strip_suffix_ci<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let start = text.len().checked_sub(suffix.len())?;
    let tail = text.get(start..)?;
    tail.eq_ignore_ascii_case(suffix)
        .then(|| text.get(..start))
        .flatten()
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    !needle.is_empty()
        && haystack
            .as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

fn zh_negated_before(before: &str) -> bool {
    let before = before.trim_end();
    let stemmed = ["会", "再", "能", "要", "打算", "准备", "曾", "太", "敢"]
        .iter()
        .find_map(|aux| before.strip_suffix(aux))
        .unwrap_or(before)
        .trim_end();
    [before, stemmed].into_iter().any(|prefix| {
        [
            "不", "没", "没有", "未", "无", "毫无", "没人", "无人", "别", "不用", "不要", "并非",
            "不是",
        ]
        .iter()
        .any(|neg| prefix.ends_with(neg))
    })
}

fn zh_change_in_clause(clause: &str) -> bool {
    CHANGE_ZH.iter().any(|m| {
        clause
            .match_indices(m)
            .any(|(idx, _)| !zh_negated_before(clause.get(..idx).unwrap_or("")))
    })
}

fn zh_refusal_in_clause(clause: &str) -> bool {
    REFUSAL_ZH.iter().any(|m| {
        clause.match_indices(m).any(|(idx, _)| {
            let before = clause.get(..idx).unwrap_or("").trim_end();
            !before.ends_with("不是") && !before.ends_with("并非")
        })
    })
}

fn en_words(clause: &str) -> Vec<String> {
    clause
        .split(|c: char| !c.is_ascii_alphabetic() && c != '\'')
        .map(|w| w.trim_matches('\''))
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

fn en_change_in_clause(clause: &str) -> bool {
    const EN_NEG: &[&str] = &[
        "no", "not", "never", "without", "won't", "don't", "doesn't", "didn't", "can't", "cannot",
        "isn't", "aren't",
    ];
    let words = en_words(clause);
    words.iter().enumerate().any(|(i, w)| {
        let is_hold_off = w == "hold" && words.get(i + 1).is_some_and(|next| next == "off");
        if !is_hold_off && !CHANGE_EN.contains(&w.as_str()) {
            return false;
        }
        let start = i.saturating_sub(3);
        !words
            .get(start..i)
            .unwrap_or(&[])
            .iter()
            .any(|prev| EN_NEG.contains(&prev.as_str()))
    })
}

fn changes_plan(text: &str) -> bool {
    text.split(CLAUSE_BREAKS)
        .any(|clause| zh_change_in_clause(clause) || en_change_in_clause(clause))
}

fn directly_negates_task(text: &str, task: &str) -> bool {
    let zh = [
        "不同意",
        "不打算",
        "不准备",
        "不负责",
        "不会",
        "不能",
        "不要",
        "不用",
        "不再",
        "无法",
        "先不",
        "别",
        "不",
    ]
    .iter()
    .any(|neg| {
        text.match_indices(neg).any(|(idx, _)| {
            let before = text.get(..idx).unwrap_or("").trim_end();
            let after = text.get(idx + neg.len()..).unwrap_or("").trim_start();
            !before.ends_with("不是") && !before.ends_with("并非") && after.starts_with(task)
        })
    });
    if zh {
        return true;
    }
    text.split(CLAUSE_BREAKS).any(|clause| {
        let mut s = clause.trim();
        for subject in ["i ", "we "] {
            if let Some(rest) = strip_prefix_ci(s, subject) {
                s = rest.trim_start();
                break;
            }
        }
        [
            "will not ",
            "won't ",
            "do not ",
            "don't ",
            "cannot ",
            "can't ",
            "am not going to ",
            "are not going to ",
            "not going to ",
            "no longer ",
        ]
        .iter()
        .any(|neg| {
            strip_prefix_ci(s, neg).is_some_and(|rest| {
                strip_prefix_ci(rest.trim_start(), task).is_some_and(|tail| {
                    tail.is_empty() || tail.starts_with(|c: char| !c.is_ascii_alphabetic())
                })
            })
        })
    })
}

fn refuses_named_task(text: &str, task: &str) -> bool {
    text.split(CLAUSE_BREAKS).any(|clause| {
        clause.match_indices(task).any(|(idx, _)| {
            let after = clause.get(idx + task.len()..).unwrap_or("");
            zh_refusal_in_clause(after)
        })
    })
}

fn mentions_noncompeting_object(text: &str, task: &str) -> bool {
    if let Some((verb, object)) = TASK_VERBS_ZH
        .iter()
        .find_map(|&v| task.strip_prefix(v).map(|obj| (v, obj)))
        .filter(|(_, obj)| obj.chars().count() >= 2)
    {
        return text.match_indices(object).any(|(idx, _)| {
            let before = text.get(..idx).unwrap_or("");
            !TASK_VERBS_ZH
                .iter()
                .any(|&other| other != verb && before.ends_with(other))
        });
    }
    if task.is_ascii() {
        if let Some((_, rest)) = task.split_once(' ') {
            let rest = rest.trim();
            if rest.split_whitespace().count() >= 2 {
                return contains_ci(text, rest);
            }
        }
    }
    false
}

fn anaphoric_clause_retraction(text: &str) -> bool {
    const DEMONSTRATIVES: &[&str] = &[
        "刚才", "刚说", "上面", "这件", "那件", "这个", "那个", "这项", "那项", "这事", "那事",
    ];
    text.split(CLAUSE_BREAKS).any(|clause| {
        let clause = clause.trim();
        if !zh_change_in_clause(clause) && !zh_refusal_in_clause(clause) {
            return false;
        }
        DEMONSTRATIVES.iter().any(|dem| {
            clause.match_indices(dem).any(|(idx, _)| {
                let after = clause.get(idx + dem.len()..).unwrap_or("").trim_start();
                if GENERIC_ANAPHOR_TAILS.contains(&after) {
                    return true;
                }
                GENERIC_ANAPHOR_TAILS.iter().any(|tail| {
                    let Some(mut rest) = after.strip_prefix(tail) else {
                        return false;
                    };
                    rest = rest.trim_start();
                    for adv in ["我", "先", "就", "还是", "暂时", "也", "都"] {
                        if let Some(stripped) = rest.strip_prefix(adv) {
                            rest = stripped.trim_start();
                        }
                    }
                    CHANGE_ZH.iter().any(|m| rest.starts_with(m))
                        || REFUSAL_ZH.iter().any(|m| rest.starts_with(m))
                })
            })
        })
    })
}

fn reverses(
    line: &UtteranceSegment,
    promise: &UtteranceSegment,
    task: &str,
    due: Option<&str>,
) -> bool {
    let text = sentence(&line.text);
    if directly_negates_task(text, task) || refuses_named_task(text, task) {
        return true;
    }
    let has_change = changes_plan(text);
    if has_change && (contains_ci(text, task) || mentions_noncompeting_object(text, task)) {
        return true;
    }
    // A delayed, unspecific self-retraction puts that speaker's outstanding
    // commitments in doubt. Do not transfer them to the objecting speaker.
    if has_change
        && line.speaker == promise.speaker
        && [
            "我撤回刚才",
            "刚才的承诺",
            "我收回刚才",
            "i withdraw my earlier",
        ]
        .iter()
        .any(|k| contains_ci(text, k))
    {
        return true;
    }
    if line.id.ordinal() != promise.id.ordinal() + 1 {
        return false;
    }
    // A direct objection may repeat only the deadline, not the task.
    if due.is_some_and(|d| {
        strip_prefix_ci(text, d).is_some()
            && (text.contains("不行")
                || contains_ci(text, "doesn't work")
                || contains_ci(text, "won't work"))
    }) {
        return true;
    }
    if has_change
        && (text.ends_with("我撤回")
            || text.ends_with("我收回")
            || strip_suffix_ci(text, "i withdraw").is_some())
    {
        return true;
    }
    let lead = text.strip_prefix('我').unwrap_or(text).trim();
    if matches!(
        lead,
        "撤回"
            | "收回"
            | "反对"
            | "算了"
            | "取消"
            | "暂停"
            | "暂缓"
            | "先停"
            | "不行"
            | "不同意"
            | "不同意了"
            | "不接"
            | "不接了"
            | "先不做"
            | "先不做了"
            | "不做"
            | "不做了"
            | "不干"
            | "不干了"
            | "不负责"
            | "不负责了"
    ) || matches!(
        text.to_ascii_lowercase().as_str(),
        "i withdraw"
            | "i withdraw that"
            | "cancel that"
            | "scratch that"
            | "hold off"
            | "hold off on that"
            | "postpone that"
            | "i disagree"
            | "never mind"
    ) {
        return true;
    }
    (has_change
        && [
            "改到",
            "改为",
            "改期",
            "改成",
            "改由",
            "转交给",
            "改派给",
            "推迟到",
            "延期到",
        ]
        .iter()
        .any(|prefix| lead.starts_with(prefix)))
        || anaphoric_clause_retraction(text)
}

pub(super) fn accepts_request(reply: &str) -> bool {
    let clean = sentence(reply);
    matches!(
        clean,
        "同意，我来做"
            | "我来做"
            | "我接"
            | "我负责"
            | "好，我来"
            | "没问题，我来"
            | "我来"
            | "同意，我负责"
    ) || matches!(
        clean.to_ascii_lowercase().as_str(),
        "i will"
            | "i'll do it"
            | "i will do it"
            | "agreed, i will"
            | "agreed, i'll do it"
            | "sure, i will"
            | "sure, i'll do it"
            | "i'll take it"
            | "i'll handle it"
    )
}

fn en_matches_due_tail(tail: &str, due: &str) -> bool {
    let tail = tail.trim();
    if tail.eq_ignore_ascii_case(due) {
        return true;
    }
    ["by ", "on ", "before "]
        .iter()
        .any(|prep| strip_prefix_ci(tail, prep).is_some_and(|rest| rest.trim().eq_ignore_ascii_case(due)))
}

fn accepts_en(text: &str, task: &str, due: Option<&str>) -> bool {
    const EN_DEFAULT_DUES: &[&str] = &[
        "today",
        "tonight",
        "tomorrow",
        "this week",
        "next week",
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
        "by monday",
        "by tuesday",
        "by wednesday",
        "by thursday",
        "by friday",
        "by saturday",
        "by sunday",
        "on monday",
        "on tuesday",
        "on wednesday",
        "on thursday",
        "on friday",
        "on saturday",
        "on sunday",
    ];
    let mut s = sentence(text);
    for agree in ["agreed,", "sure,", "okay,", "ok,", "yes,"] {
        if let Some(rest) = strip_prefix_ci(s, agree) {
            s = rest.trim_start();
            break;
        }
    }
    let mut leading_due = false;
    if let Some(d) = due {
        for prep in ["", "by ", "on ", "before "] {
            let candidate = format!("{prep}{d}");
            if let Some(rest) = strip_prefix_ci(s, &candidate) {
                if let Some(after) = rest
                    .strip_prefix(',')
                    .or_else(|| rest.strip_prefix(' '))
                    .map(str::trim_start)
                {
                    s = after;
                    leading_due = true;
                    break;
                }
            }
        }
    }
    let Some(rem) = [
        "i will ",
        "i'll ",
        "i'm going to ",
        "i am going to ",
        "i commit to ",
        "i promise to ",
    ]
    .iter()
    .find_map(|prefix| strip_prefix_ci(s, prefix))
    else {
        return false;
    };
    let rem = rem.trim();
    match due {
        Some(d) => {
            if leading_due {
                return rem.eq_ignore_ascii_case(task);
            }
            let Some(tail) = strip_prefix_ci(rem, task) else {
                return false;
            };
            if tail.is_empty() {
                return strip_suffix_ci(task, d).is_some_and(|head| head.ends_with(' '));
            }
            tail.starts_with(' ') && en_matches_due_tail(tail, d)
        }
        None => {
            if rem.eq_ignore_ascii_case(task) {
                return true;
            }
            let Some(tail) = strip_prefix_ci(rem, task) else {
                return false;
            };
            tail.starts_with(' ')
                && EN_DEFAULT_DUES
                    .iter()
                    .any(|d| tail.trim().eq_ignore_ascii_case(d))
        }
    }
}

// Match the whole predicate, not a substring of reported speech, negation,
// conditional language or a different deadline in another clause.
fn accepts(text: &str, task: &str, due: Option<&str>) -> bool {
    if accepts_en(text, task, due) {
        return true;
    }
    let text = sentence(text);
    let Some(lead) = text.strip_suffix(task) else {
        return false;
    };
    let lead = lead.trim();
    let lead = lead.strip_prefix("同意，").unwrap_or(lead);
    let leading_date = due.and_then(|d| lead.strip_prefix(d));
    let lead = leading_date.unwrap_or(lead);
    let prefixes = [
        "我负责",
        "我来",
        "我会",
        "我承诺",
        "我接手",
        "我先",
        "我保证",
        "我将",
        "我答应",
        "由我负责",
        "我",
    ];
    prefixes.iter().any(|p| {
        let Some(rest) = lead.strip_prefix(p) else {
            return false;
        };
        let rest = rest.trim();
        match due {
            Some(d) => {
                (leading_date.is_some() && rest.is_empty() && *p != "我")
                    || rest == d
                    || rest.strip_suffix('前') == Some(d)
                    || (rest.is_empty() && task.starts_with(d) && *p != "我")
            }
            _ => {
                (rest.is_empty() && *p != "我")
                    || matches!(
                        rest,
                        "今天"
                            | "明天"
                            | "后天"
                            | "下周"
                            | "本周"
                            | "周一"
                            | "周二"
                            | "周三"
                            | "周四"
                            | "周五"
                            | "周六"
                            | "周日"
                    )
            }
        }
    })
}

fn has_time_marker(due: &str) -> bool {
    if due
        .chars()
        .any(|ch| ch.is_ascii_digit() || "今明后周月日年季星期天点晚午".contains(ch))
    {
        return true;
    }
    const EN_TIME_WORDS: &[&str] = &[
        "today",
        "tonight",
        "tomorrow",
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
        "week",
        "month",
        "quarter",
        "year",
        "morning",
        "afternoon",
        "evening",
        "noon",
        "eod",
        "eow",
        "eom",
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    en_words(due)
        .iter()
        .any(|tok| EN_TIME_WORDS.contains(&tok.as_str()))
}

fn commitment<'a>(
    point: &MinutePoint,
    spine: &'a UtteranceSpine,
) -> Result<&'a UtteranceSegment, (&'static str, Option<SegmentId>)> {
    let task = sentence(&point.claim);
    let mut ids = point.citations.clone();
    ids.sort_unstable();
    let lines: Vec<_> = ids.iter().filter_map(|id| spine.get(*id)).collect();
    let due = point.due.as_deref();
    let pending = ("承诺或期限缺少直接依据", None);
    if task.chars().count() < 2
        || [
            "不",
            "没",
            "建议",
            "考虑让",
            "让他",
            "请他",
            "听说",
            "可能",
            "也许",
            "如果",
            "不会",
        ]
        .iter()
        .any(|p| task.starts_with(p))
        || ["not ", "never ", "maybe ", "perhaps ", "if ", "suggest "]
            .iter()
            .any(|p| strip_prefix_ci(task, p).is_some())
        || task.contains(['。', '；', '，', ';', ','])
        || due.is_some_and(|d| !has_time_marker(d))
        || task.contains(['？', '?'])
        || changes_plan(task)
        || zh_refusal_in_clause(task)
        || lines.len() != ids.len()
    {
        return Err(pending);
    }
    let promise = match lines.as_slice() {
        [one] if accepts(&one.text, task, due) => *one,
        [a, b] if b.id.ordinal() == a.id.ordinal() + 1 => {
            let request = sentence(&a.text).trim_end_matches(['?', '？']).trim();
            let reply = sentence(&b.text);
            let request_matches = ["请", "请你", "建议", "我建议", "能否", "麻烦你", "你负责"]
                .iter()
                .any(|prefix| request.strip_prefix(prefix) == Some(task))
                || ["please ", "can you ", "could you ", "would you "]
                    .iter()
                    .any(|prefix| {
                        strip_prefix_ci(request, prefix)
                            .is_some_and(|rest| rest.trim().eq_ignore_ascii_case(task))
                    });
            let answered = a.speaker.is_some()
                && a.speaker != b.speaker
                && request_matches
                && (accepts(reply, task, due) || (due.is_none() && accepts_request(reply)));
            let separator = if a.text.is_ascii() && b.text.is_ascii() {
                " "
            } else {
                ""
            };
            let continued = a.speaker == b.speaker
                && !a.text.ends_with(['。', '！', '？', '?', '!', '.'])
                && accepts(&format!("{}{separator}{}", a.text, b.text), task, due);
            if !answered && !continued {
                return Err(pending);
            }
            *b
        }
        _ => return Err(pending),
    };
    let Some(speaker) = promise.speaker.as_ref() else {
        return Err(("说话人未知", None));
    };
    if point.owner.as_ref().is_some_and(|v| v != speaker)
        || point.speaker.as_ref().is_some_and(|v| v != speaker)
    {
        return Err(("发言人与承诺人不符", None));
    }
    if let Some(change) = spine
        .iter()
        .skip(promise.id.ordinal() as usize)
        .find(|line| reverses(line, promise, task, due))
    {
        return Err(("后文有变更或异议", Some(change.id)));
    }
    Ok(promise)
}

/// Recheck generated meeting drafts at the publication boundary. Rejected plans
/// remain readable, with the original and superseding turns in spoken order.
pub(crate) fn review_actions(note: &mut MeetingMinutes, spine: &UtteranceSpine) {
    for p in note
        .topics
        .iter_mut()
        .flat_map(|t| &mut t.points)
        .chain(&mut note.decisions)
        .chain(&mut note.questions)
    {
        if let Some(label) = p.speaker.as_ref() {
            if !p
                .citations
                .iter()
                .all(|id| spine.get(*id).and_then(|l| l.speaker.as_ref()) == Some(label))
            {
                p.speaker = None;
            }
        }
        p.owner = None;
        p.due = None;
    }
    let mut actions = Vec::new();
    for mut point in std::mem::take(&mut note.actions) {
        match commitment(&point, spine) {
            Ok(line) => {
                point.owner.clone_from(&line.speaker);
                point.speaker.clone_from(&line.speaker);
                point.citations.sort_unstable();
                actions.push(point);
            }
            Err((reason, change)) => {
                point.citations.extend(change);
                point.citations.sort_unstable();
                point.citations.dedup();
                point.claim = format!("待核（{reason}） {}", point.claim);
                point.speaker = None;
                point.owner = None;
                point.due = None;
                note.questions.push(point);
            }
        }
    }
    note.actions = actions;
}
