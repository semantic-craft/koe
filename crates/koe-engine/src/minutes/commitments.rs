//! Positive evidence for personal commitments. Never use a name in model
//! prose or in a terminology suggestion to establish someone's identity.
use crate::domain::{MeetingMinutes, MinutePoint, SegmentId, UtteranceSegment, UtteranceSpine};

fn sentence(text: &str) -> &str {
    text.trim().trim_end_matches(['。', '！', '!', '.']).trim()
}

fn changes_plan(text: &str) -> bool {
    const CHANGE: &[&str] = &[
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
        "先不",
        "不干",
        "不算",
        "不行",
        "推到",
        "缓一缓",
        "有意见",
        "有保留",
        "改口",
        "改为",
        "改成",
        "改由",
        "转交",
        "交给",
        "转派",
        "换成",
        "反对",
        "异议",
        "不同意",
        "不再",
        "不做",
        "不会",
        "不能",
        "不打算",
        "不准备",
        "别做",
        "暂缓",
        "先停",
        "算了",
        "不接",
        "无法",
        "不负责",
        "不用",
        "不要",
        "放弃",
        "另定",
        "重新安排",
        "cancel",
        "withdraw",
        "instead",
        "reschedule",
        "disagree",
        "reassign",
    ];
    CHANGE.iter().any(|m| text.contains(m))
}

fn reverses(
    line: &UtteranceSegment,
    promise: &UtteranceSegment,
    task: &str,
    due: Option<&str>,
) -> bool {
    let text = sentence(&line.text);
    if !changes_plan(text) {
        return text
            .split_once('不')
            .is_some_and(|(_, rest)| rest.starts_with(task));
    }
    let object = [
        "提交", "整理", "核对", "核实", "编写", "撰写", "发送", "完成", "准备", "收集", "打印",
        "联系", "审查", "修改", "上传", "下载", "复核", "校对", "审阅", "检查", "更新", "审核",
        "翻译", "访谈", "草拟", "补充",
    ]
    .iter()
    .find_map(|v| task.strip_prefix(v))
    .filter(|s| s.chars().count() >= 2);
    if text.contains(task) || object.is_some_and(|s| text.contains(s)) {
        return true;
    }
    // A delayed, unspecific self-retraction puts that speaker's outstanding
    // commitments in doubt. Do not transfer them to the objecting speaker.
    if line.speaker == promise.speaker
        && ["我撤回刚才", "刚才的承诺", "我收回刚才"]
            .iter()
            .any(|k| text.contains(k))
    {
        return true;
    }
    if line.id.ordinal() != promise.id.ordinal() + 1 {
        return false;
    }
    // A direct objection may repeat only the deadline, not the task.
    if due.is_some_and(|d| text.starts_with(d) && text.contains("不行")) {
        return true;
    }
    if text.ends_with("我撤回") || text.ends_with("我收回") {
        return true;
    }
    let lead = text.strip_prefix('我').unwrap_or(text);
    [
        "改到",
        "改为",
        "改期",
        "改成",
        "改由",
        "转交给",
        "改派给",
        "推迟到",
        "延期到",
        "不同意",
        "不接了",
        "先不做",
    ]
    .iter()
    .any(|prefix| lead.starts_with(prefix))
        || [
            "刚才", "这件", "这个", "那件", "这项", "这事", "刚说", "上面",
        ]
        .iter()
        .any(|k| text.contains(k))
        || matches!(
            lead,
            "撤回" | "反对" | "算了" | "取消" | "暂停" | "不行" | "不做了" | "不干了" | "不负责了"
        )
}

pub(super) fn accepts_request(reply: &str) -> bool {
    matches!(
        sentence(reply),
        "同意，我来做"
            | "我来做"
            | "我接"
            | "我负责"
            | "好，我来"
            | "没问题，我来"
            | "我来"
            | "同意，我负责"
    )
}

// Match the whole predicate, not a substring of reported speech, negation,
// conditional language or a different deadline in another clause.
fn accepts(text: &str, task: &str, due: Option<&str>) -> bool {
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
        "I will",
        "I'll",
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
        || task.contains(['。', '；', '，', ';', ','])
        || due.is_some_and(|d| {
            !d.chars()
                .any(|ch| ch.is_ascii_digit() || "今明后周月日年季星期天点晚午".contains(ch))
        })
        || task.contains(['？', '?'])
        || changes_plan(task)
        || lines.len() != ids.len()
    {
        return Err(pending);
    }
    let promise = match lines.as_slice() {
        [one] if accepts(&one.text, task, due) => *one,
        [a, b] if b.id.ordinal() == a.id.ordinal() + 1 => {
            let request = sentence(&a.text).trim_end_matches(['?', '？']);
            let reply = sentence(&b.text);
            let request_matches = ["请", "请你", "建议", "我建议", "能否", "麻烦你", "你负责"]
                .iter()
                .any(|prefix| request.strip_prefix(prefix) == Some(task));
            let answered = a.speaker.is_some()
                && a.speaker != b.speaker
                && request_matches
                && (accepts(reply, task, due) || (due.is_none() && accepts_request(reply)));
            let continued = a.speaker == b.speaker
                && !a.text.ends_with(['。', '！', '？', '?', '!'])
                && accepts(&format!("{}{}", a.text, b.text), task, due);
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

/// Recheck generated drafts and the publication boundary. Rejected plans
/// remain readable, with the original and superseding turns in spoken order.
pub(crate) fn review_actions(note: &mut MeetingMinutes, spine: &UtteranceSpine, meeting: bool) {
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
        // Unattributed personal notes and collective decisions are not
        // personal assignments. Meetings always require positive evidence.
        if !meeting && point.owner.is_none() && point.speaker.is_none() {
            actions.push(point);
            continue;
        }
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
