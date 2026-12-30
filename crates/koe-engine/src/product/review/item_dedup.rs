use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::context::tokenize_for_query;
use super::super::{ReviewState, SourcedItem};

/// A possible relationship for the user to review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemRelation {
    /// Similar content with compatible timing and intent.
    PossibleDuplicate,
    /// Similar content with a changed schedule or revision cue.
    PossibleUpdate,
}

/// A read-only comparison with an existing item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedItemHint {
    /// Stable identity of the matched item.
    pub existing_item_id: String,
    /// Original, unnormalized text for review.
    pub existing_text: String,
    /// Original due date for review.
    pub existing_due: Option<String>,
    /// Reason to compare these items.
    pub relation: ItemRelation,
    /// Core token similarity in thousandths, from 0 to 1000 inclusive.
    pub score_milli: u16,
}

/// Finds the strongest active match, breaking ties by ascending item ID.
#[must_use]
pub fn find_related_item_hint(
    candidate: &SourcedItem,
    existing: &[&SourcedItem],
) -> Option<RelatedItemHint> {
    let active: Vec<_> = existing
        .iter()
        .copied()
        .filter(|item| !item.completed && item.review != ReviewState::Dismissed)
        .map(Comparison::new)
        .collect();
    Comparison::new(candidate).best(&active)
}

/// Compares active proposals with accepted items first, then with earlier proposals.
#[must_use]
pub fn build_related_item_hints(items: &[SourcedItem]) -> BTreeMap<String, RelatedItemHint> {
    let accepted: Vec<_> = items
        .iter()
        .filter(|item| item.review == ReviewState::Accepted && !item.completed)
        .map(Comparison::new)
        .collect();
    let mut earlier = Vec::new();
    let mut hints = BTreeMap::new();
    for item in items
        .iter()
        .filter(|i| i.review == ReviewState::Proposed && !i.completed)
    {
        let candidate = Comparison::new(item);
        if let Some(hint) = candidate.best(&accepted).or_else(|| candidate.best(&earlier)) {
            hints.insert(item.id.clone(), hint);
        }
        earlier.push(candidate);
    }
    hints
}

struct Comparison<'a> {
    item: &'a SourcedItem,
    terms: BTreeSet<String>,
    han: BTreeSet<char>,
    identifiers: Vec<String>,
    numbers: Vec<String>,
    weekdays: BTreeSet<Weekday>,
    cues: BTreeSet<&'static str>,
}

fn due(item: &SourcedItem) -> Option<&str> {
    item.due
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn strip_fillers(mut text: &str) -> &str {
    const FILLERS: &[&str] = &[
        "麻烦", "帮我", "请", "需要", "记得", "尽快", "本周", "今天", "明天", "下周", "这周",
    ];
    loop {
        text = text
            .trim_matches(|c: char| !c.is_alphanumeric())
            .trim_end_matches(['吧', '啊', '了', '哦']);
        let rest = FILLERS
            .iter()
            .find_map(|s| text.strip_prefix(s).or_else(|| text.strip_suffix(s)))
            .or_else(|| text.strip_prefix(['把', '先', '再']));
        match rest {
            Some(shorter) => text = shorter,
            None => return text,
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Weekday {
    week: Option<char>,
    day: char,
}

fn weekday_prefix(text: &str) -> Option<(Weekday, &str)> {
    let mut chars = text.chars();
    let (week, rest) = match chars.next()? {
        '下' => (Some('下'), chars.as_str()),
        '本' | '这' => (Some('本'), chars.as_str()),
        '周' | '星' | '礼' => (None, text),
        _ => return None,
    };
    let mut tail = ["周星期", "周礼拜", "周", "星期", "礼拜"]
        .iter()
        .find_map(|prefix| rest.strip_prefix(prefix))?
        .chars();
    let day = match tail.next()? {
        '天' | '日' => '日',
        day @ ('一' | '二' | '三' | '四' | '五' | '六') => day,
        _ => return None,
    };
    Some((Weekday { week, day }, tail.as_str()))
}

fn strip_schedule(item: &SourcedItem, weekdays: &mut BTreeSet<Weekday>) -> String {
    let text = item.text.to_ascii_lowercase();
    let date = due(item)
        .filter(|s| s.chars().count() > 1)
        .map(str::to_ascii_lowercase);
    // Match both against the original text: 周五 can be part of either
    // a longer spoken weekday (下周五) or a longer due phrase (周五 10:00).
    let mut core = String::with_capacity(text.len());
    let mut due_end = 0;
    let mut weekday_end = 0;
    for (offset, ch) in text.char_indices() {
        let rest = &text[offset..];
        if offset >= due_end {
            if let Some(date) = date.as_deref().filter(|d| rest.starts_with(*d)) {
                due_end = offset + date.len();
            }
        }
        if offset >= weekday_end {
            if let Some((weekday, tail)) = weekday_prefix(rest) {
                weekdays.insert(weekday);
                weekday_end = text.len() - tail.len();
            }
        }
        if offset >= due_end && offset >= weekday_end {
            core.push(ch);
        }
    }
    core
}

fn core_text(
    item: &SourcedItem,
    cues: &mut BTreeSet<&'static str>,
    weekdays: &mut BTreeSet<Weekday>,
) -> String {
    let mut text = strip_schedule(item, weekdays);
    for (cue, words) in [
        ("cancel", &["取消", "撤销", "作废"][..]),
        ("defer", &["暂缓", "推迟", "延期", "延后", "暂停"][..]),
        ("revise", &["改期", "改为", "改成", "改到", "更正"][..]),
        ("negate", &["不再", "不用", "不要", "无需", "先别", "不", "勿"][..]),
    ] {
        for word in words {
            if text.contains(word) {
                cues.insert(cue);
                text = text.replace(word, "");
            }
        }
    }
    text = text
        .replace("一下", "")
        .replace("do not ", "not ")
        .replace("don't ", "not ")
        .replace("don’t ", "not ");
    let core = strip_fillers(&text);
    if let Some(rest) = core.strip_prefix('别') {
        cues.insert("negate");
        return strip_fillers(rest).to_owned();
    }
    core.to_owned()
}

impl<'a> Comparison<'a> {
    fn new(item: &'a SourcedItem) -> Self {
        let mut cues = BTreeSet::new();
        let mut weekdays = BTreeSet::new();
        let core = core_text(item, &mut cues, &mut weekdays);
        // Compare Latin words by their final query form (the stem when present).
        // Preserve order and isolated digits that query tokenization can omit.
        let mut identifiers = Vec::new();
        for word in core.split(|c: char| !c.is_ascii_alphanumeric()) {
            let cue = match word {
                "" | "please" => continue,
                "not" | "never" => "negate",
                "cancel" | "cancelled" | "canceled" => "cancel",
                "postpone" | "delay" | "defer" => "defer",
                "reschedule" | "revise" => "revise",
                _ => {
                    let stem = tokenize_for_query(word).pop().unwrap_or_else(|| word.into());
                    identifiers.push(stem);
                    continue;
                }
            };
            cues.insert(cue);
        }
        let han = core
            .chars()
            .filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c))
            .collect();
        // Keep whole quantities: 一万 and 十一万 can have nearly identical bigrams.
        let numbers = core
            .split(|c: char| !c.is_numeric() && !"零〇一二两三四五六七八九十百千万亿".contains(c))
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect();
        let terms = tokenize_for_query(&core)
            .into_iter()
            .filter(|term| !term.is_ascii())
            .chain(identifiers.iter().cloned())
            .collect();
        Self {
            item,
            terms,
            han,
            identifiers,
            numbers,
            weekdays,
            cues,
        }
    }

    fn score(&self, other: &Self) -> Option<u16> {
        // A long shared template can mask a swapped name, project or amount.
        // Allow extra Han detail on one side, but distrust substitutions.
        if self.numbers != other.numbers
            || self.identifiers != other.identifiers
            || !(self.han.is_subset(&other.han) || other.han.is_subset(&self.han))
        {
            return None;
        }
        let shared = self.terms.intersection(&other.terms).count();
        if shared < 2 {
            return None;
        }
        // Sørensen–Dice on distinct terms, in integer thousandths.
        let score = 2000 * shared / (self.terms.len() + other.terms.len());
        (score >= 750).then_some(score as u16)
    }

    fn best(&self, existing: &[Self]) -> Option<RelatedItemHint> {
        let (score_milli, best) = existing
            .iter()
            .filter(|other| other.item.kind == self.item.kind && other.item.id != self.item.id)
            .filter_map(|other| self.score(other).map(|score| (score, other)))
            .max_by_key(|(score, other)| (*score, Reverse(&other.item.id)))?;
        let rescheduled = due(self.item)
            .zip(due(best.item))
            .is_some_and(|(a, b)| a != b)
            || (!self.weekdays.is_empty()
                && !best.weekdays.is_empty()
                && self.weekdays != best.weekdays);
        Some(RelatedItemHint {
            existing_item_id: best.item.id.clone(),
            existing_text: best.item.text.clone(),
            existing_due: best.item.due.clone(),
            relation: if rescheduled || self.cues != best.cues {
                ItemRelation::PossibleUpdate
            } else {
                ItemRelation::PossibleDuplicate
            },
            score_milli,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::product::ItemKind;
    use ItemRelation::{PossibleDuplicate, PossibleUpdate};

    fn task(id: &str, text: &str) -> SourcedItem {
        SourcedItem {
            id: id.into(),
            kind: ItemKind::Task,
            text: text.into(),
            sources: Vec::new(),
            review: ReviewState::Proposed,
            completed: false,
            user_edited: false,
            due: None,
        }
    }

    #[test]
    fn spoken_variants_preserve_the_action_and_object() {
        for (kind, left, right) in [
            (ItemKind::Task, "需要尽快整理一下书架", "记得整理书架。"),
            (ItemKind::Task, "明天请提交季度报告", "下周提交季度报告"),
            (ItemKind::Task, "本周把季度报告提交", "提交季度报告"),
            (ItemKind::Task, "联系张三签合同", "请联系张三签一下合同"),
            (ItemKind::Task, "请核对发票，尽快", "核对发票"),
            (ItemKind::Task, "检查 API logs", "检查 api LOG"),
            (ItemKind::Task, "Please review reports", "Reviewing REPORT"),
            (ItemKind::Memory, "记得小王喜欢喝黑咖啡", "小王喜欢黑咖啡"),
            (ItemKind::Memory, "她喜欢 Rust projects", "她喜欢 RUST project"),
            (ItemKind::Memory, "不喜欢喝咖啡", "不喜欢喝咖啡。"),
        ] {
            let mut candidate = task("new", left);
            let mut existing = task("old", right);
            candidate.kind = kind;
            existing.kind = kind;
            let hint = find_related_item_hint(&candidate, &[&existing]);
            assert_eq!(
                hint.map(|h| h.relation),
                Some(PossibleDuplicate),
                "{left} / {right}"
            );
        }
    }

    #[test]
    fn revision_and_polarity_changes_are_updates_in_either_direction() {
        for (left, right) in [
            ("提交论文", "暂缓提交论文"),
            ("取消预订机票", "预订机票"),
            ("请不要发送合同", "发送合同"),
            ("安排项目会议", "项目会议改期安排"),
            ("小王喜欢黑咖啡", "小王不喜欢黑咖啡"),
            ("Deploy API server", "Do not deploy api server"),
            ("Don't send the report", "send the report"),
            ("先别提交论文了", "提交论文"),
            ("推迟提交报告", "取消提交报告"),
        ] {
            for (a, b) in [(left, right), (right, left)] {
                let hint = find_related_item_hint(&task("new", a), &[&task("old", b)]);
                assert_eq!(
                    hint.map(|h| h.relation),
                    Some(PossibleUpdate),
                    "{a} / {b}"
                );
            }
        }
    }

    #[test]
    fn weekday_changes_reschedule_the_same_task_with_or_without_dates() {
        let mut candidate = task("new", "周六提交季度报告");
        let mut existing = task("old", "周五提交季度报告");
        for (new, old) in [(None, None), (Some("2026-12-05"), Some("2026-12-04"))] {
            candidate.due = new.map(str::to_owned);
            existing.due = old.map(str::to_owned);
            let hint = find_related_item_hint(&candidate, &[&existing]);
            assert_eq!(
                hint.map(|h| (h.relation, h.score_milli)),
                Some((PossibleUpdate, 1000))
            );
        }
    }

    #[test]
    fn a_weekday_due_preserves_the_spoken_week() {
        let mut candidate = task("new", "下周五提交季度报告");
        let mut existing = task("old", "本周五提交季度报告");
        candidate.due = Some("周五".into());
        existing.due = Some("周五".into());
        let hint = find_related_item_hint(&candidate, &[&existing]);
        assert_eq!(hint.map(|h| h.relation), Some(PossibleUpdate));
    }

    #[test]
    fn a_due_phrase_with_a_weekday_is_removed_as_a_whole() {
        let mut candidate = task("new", "周六 11:00提交季度报告");
        candidate.due = Some("周六 11:00".into());
        let mut existing = task("old", "周五 10:00提交季度报告");
        existing.due = Some("周五 10:00".into());
        let hint = find_related_item_hint(&candidate, &[&existing]);
        assert_eq!(hint.map(|h| h.relation), Some(PossibleUpdate));
    }

    #[test]
    fn weekday_aliases_and_week_qualifiers_preserve_the_core_task() {
        for (left, right, relation) in [
            ("请下周一提交季度报告", "本周一提交季度报告", PossibleUpdate),
            ("记得星期二提交季度报告", "礼拜三提交季度报告", PossibleUpdate),
            ("提交季度报告周四", "提交季度报告礼拜天", PossibleUpdate),
            ("下周日提交季度报告", "下星期天提交季度报告", PossibleDuplicate),
            ("下周星期五提交季度报告", "本周礼拜五提交季度报告", PossibleUpdate),
            ("周天提交季度报告", "礼拜日提交季度报告", PossibleDuplicate),
            ("周五提交季度报告", "提交季度报告", PossibleDuplicate),
        ] {
            let hint = find_related_item_hint(&task("new", left), &[&task("old", right)]);
            assert_eq!(
                hint.map(|h| (h.relation, h.score_milli)),
                Some((relation, 1000)),
                "{left} / {right}"
            );
        }
    }

    #[test]
    fn only_two_different_nonblank_dates_signal_rescheduling() {
        let mut candidate = task("new", "提交季度报告");
        let mut existing = task("old", "提交季度报告");
        existing.due = Some("周五".into());
        for (due, relation) in [
            (Some("下周一"), PossibleUpdate),
            (Some(" 周五 "), PossibleDuplicate),
            (Some(" "), PossibleDuplicate),
            (None, PossibleDuplicate),
        ] {
            candidate.due = due.map(str::to_owned);
            assert_eq!(
                find_related_item_hint(&candidate, &[&existing]),
                Some(RelatedItemHint {
                    existing_item_id: existing.id.clone(),
                    existing_text: existing.text.clone(),
                    existing_due: existing.due.clone(),
                    relation,
                    score_milli: 1000,
                })
            );
        }
    }

    #[test]
    fn conflicting_details_or_generic_overlap_are_insufficient() {
        for (left, right) in [
            ("周五准备 Q1 报告", "周六准备 Q2 报告"),
            ("星期五读完第3章", "星期六读完第5章"),
            ("礼拜五联系张三签合同", "礼拜六联系李四签合同"),
            ("下周五读完第三章", "下周六读完第五章"),
            ("联系张三签合同", "联系李四签合同"),
            ("联系张三确认华东项目采购合同", "联系张四确认华东项目采购合同"),
            ("请联系 Alice 确认项目会议时间", "联系 Bob 确认项目会议时间"),
            ("准备 Q1 报告", "准备 Q2 报告"),
            ("读完第3章", "读完第5章"),
            ("给客户转账 300 元", "给客户转账 500 元"),
            ("给客户转账 3 元", "给客户转账 5 元"),
            ("向供应商支付一万元采购款", "向供应商支付十一万元采购款"),
            ("整理一下", "整理书架"),
            ("需要整理一下", "请整理"),
            ("更新项目进度报告", "取消预订酒店"),
            ("提交论文", "暂缓提交合同"),
            ("……", "！"),
        ] {
            let hint = find_related_item_hint(&task("new", left), &[&task("old", right)]);
            assert_eq!(hint, None, "{left} / {right}");
        }
    }

    #[test]
    fn excludes_self_other_kinds_and_inactive_matches() {
        let candidate = task("new", "提交论文");
        let mut other = task("old", "提交论文");
        other.kind = ItemKind::Memory;
        let mut dismissed = task("dismissed", "提交论文");
        dismissed.review = ReviewState::Dismissed;
        let mut completed = task("done", "提交论文");
        completed.review = ReviewState::Accepted;
        completed.completed = true;
        assert_eq!(
            find_related_item_hint(&candidate, &[&candidate, &other, &dismissed, &completed]),
            None
        );
    }

    #[test]
    fn highest_score_then_smallest_id_wins_regardless_of_order() {
        let candidate = task("new", "提交季度报告");
        let close = task("a", "提交季度报告初稿");
        let first = task("b", "记得提交季度报告！");
        let second = task("c", "提交季度报告");
        let weaker = find_related_item_hint(&candidate, &[&close]);
        assert!(weaker.is_some_and(|h| h.score_milli < 1000));
        for items in [[&second, &first, &close], [&close, &first, &second]] {
            let hint = find_related_item_hint(&candidate, &items);
            assert_eq!(hint.map(|h| h.existing_text), Some(first.text.clone()));
        }
    }

    #[test]
    fn batch_prefers_accepted_even_when_later_and_limits_proposals_to_history() {
        let mut accepted = task("z", "提交季度报告初稿");
        accepted.review = ReviewState::Accepted;
        let mut completed_proposal = task("e", "提交季度报告");
        completed_proposal.completed = true;
        let items = [
            task("a", "提交季度报告"),
            task("b", "提交季度报告"),
            task("c", "检查邮件"),
            task("d", "检查邮件"),
            completed_proposal,
            accepted,
        ];
        let hints = build_related_item_hints(&items);
        let pairs: Vec<_> = hints
            .iter()
            .map(|(id, hint)| (id.as_str(), hint.existing_item_id.as_str()))
            .collect();
        assert_eq!(pairs, [("a", "z"), ("b", "z"), ("d", "c")]);
    }
}
