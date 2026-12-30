//! Compare only the model's proposals. User-owned tasks and memories are never
//! used as a baseline for regenerating the minutes.
use koe_engine::domain::{MeetingMinutes, MinutePoint};
use serde::Serialize;
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Task,
    Memory,
    Question,
}

#[derive(Clone, Copy)]
struct Proposal<'a> {
    kind: Kind,
    point: &'a MinutePoint,
}

impl Proposal<'_> {
    fn label(self) -> String {
        let label = match self.kind {
            Kind::Task => "待办",
            Kind::Memory => "记忆",
            Kind::Question => "待确认问题",
        };
        let mut description = format!("{label} · {}", self.point.claim);
        for field in [&self.point.owner, &self.point.due].into_iter().flatten() {
            description.push_str(" · ");
            description.push_str(field);
        }
        description
    }

    fn append_to(self, minutes: &mut MeetingMinutes) {
        let points = match self.kind {
            Kind::Task => &mut minutes.actions,
            Kind::Memory => &mut minutes.decisions,
            Kind::Question => &mut minutes.questions,
        };
        points.push(self.point.clone());
    }
}

fn proposals(minutes: &MeetingMinutes) -> impl Iterator<Item = Proposal<'_>> {
    [
        (Kind::Task, &minutes.actions),
        (Kind::Memory, &minutes.decisions),
        (Kind::Question, &minutes.questions),
    ]
    .into_iter()
    .flat_map(|(kind, points)| points.iter().map(move |point| Proposal { kind, point }))
}

#[derive(Serialize)]
pub(super) struct Change {
    id: String,
    kind: &'static str,
    before: Option<String>,
    after: Option<String>,
    citations: Vec<String>,
}

struct Pair<'a> {
    before: Option<Proposal<'a>>,
    after: Option<Proposal<'a>>,
}

// Prefer an exact match over any fuzzy pairing. In particular two commitments
// cited to the very same sentence need independent removal/addition controls.
fn pairs<'a>(old: Option<&'a MeetingMinutes>, new: &'a MeetingMinutes) -> Vec<Pair<'a>> {
    let mut remaining: Vec<_> = old.into_iter().flat_map(proposals).map(Some).collect();
    let mut pairs: Vec<_> = proposals(new)
        .map(|after| Pair {
            before: None,
            after: Some(after),
        })
        .collect();
    for pass in 0..3 {
        for pair in &mut pairs {
            let Some(after) = pair.after else { continue };
            if pair.before.is_some() {
                continue;
            }
            let mut candidates = remaining.iter().enumerate().filter_map(|(i, entry)| {
                let before = (*entry)?;
                let same_claim = before.point.claim.trim() == after.point.claim.trim();
                let same_sources = before.point.citations == after.point.citations;
                let matches = match pass {
                    0 => before.kind == after.kind && before.point == after.point,
                    1 => same_claim && same_sources,
                    _ => same_claim && before.kind == after.kind,
                };
                matches.then_some(i)
            });
            if let Some(index) = candidates.next() {
                if pass == 0 || candidates.next().is_none() {
                    pair.before = remaining[index].take();
                }
            }
        }
    }
    pairs.extend(remaining.into_iter().flatten().map(|before| Pair {
        before: Some(before),
        after: None,
    }));
    pairs
}

impl Pair<'_> {
    fn kind(&self) -> Option<&'static str> {
        match (self.before, self.after) {
            (None, Some(_)) => Some("added"),
            (Some(_), None) => Some("removed"),
            (Some(a), Some(b)) if a.kind != b.kind => Some("reclassified"),
            (Some(a), Some(b)) if a.point != b.point => Some("updated"),
            _ => None,
        }
    }
}

pub(super) fn changes(old: Option<&MeetingMinutes>, new: &MeetingMinutes) -> Vec<Change> {
    pairs(old, new)
        .into_iter()
        .enumerate()
        .filter_map(|(index, pair)| {
            let kind = pair.kind()?;
            let mut seen = BTreeSet::new();
            let citations = pair
                .after
                .into_iter()
                .chain(pair.before)
                .flat_map(|p| &p.point.citations)
                .filter(|id| seen.insert(**id))
                .map(ToString::to_string)
                .collect();
            Some(Change {
                id: format!("c{index}"),
                kind,
                before: pair.before.map(Proposal::label),
                after: pair.after.map(Proposal::label),
                citations,
            })
        })
        .collect()
}

pub(super) fn merge(
    old: Option<&MeetingMinutes>,
    new: &MeetingMinutes,
    accepted: &[String],
) -> Result<MeetingMinutes, String> {
    let invalid = "事项列表已变化，请刷新后重试";
    let mut pending: BTreeSet<_> = accepted.iter().map(String::as_str).collect();
    if pending.len() != accepted.len() {
        return Err(invalid.into());
    }
    let mut merged = new.clone();
    merged.actions.clear();
    merged.decisions.clear();
    merged.questions.clear();
    for (index, pair) in pairs(old, new).into_iter().enumerate() {
        let use_new = pair.kind().is_none() || pending.remove(format!("c{index}").as_str());
        if let Some(proposal) = if use_new { pair.after } else { pair.before } {
            proposal.append_to(&mut merged);
        }
    }
    if pending.is_empty() {
        Ok(merged)
    } else {
        Err(invalid.into())
    }
}
