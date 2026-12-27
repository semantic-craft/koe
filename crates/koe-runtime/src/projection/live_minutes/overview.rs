// The v1/v2 overview is free text. A sentence can borrow a reference only
// when we can recover its words, including polarity, from the transcript.
use koe_engine::domain::{MeetingMinutes, SegmentId, UtteranceSpine};
use std::collections::HashMap;

fn split_ascii_period(mut text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    while let Some(pos) = text.find(". ") {
        if let Some(head) = text.get(..=pos) {
            parts.push(head);
        }
        text = text.get(pos + 2..).unwrap_or("");
    }
    parts.push(text);
    parts
}

fn sentences(text: &str) -> impl Iterator<Item = &str> {
    text.split_inclusive(['。', '！', '？', '!', '?', '；', ';', '\n'])
        .flat_map(split_ascii_period)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn key(text: &str) -> &str {
    text.trim_end_matches(['。', '！', '!', '；', ';', '.'])
        .trim()
}

pub(super) fn overview_points<'a>(
    minutes: &'a MeetingMinutes,
    spine: &UtteranceSpine,
) -> Vec<(&'a str, Vec<SegmentId>)> {
    let mut occurrences = HashMap::new();
    for line in spine {
        for sentence in sentences(&line.text) {
            occurrences
                .entry(key(sentence))
                .or_insert_with(Vec::new)
                .push(line.id);
        }
    }
    let details = minutes
        .topics
        .iter()
        .map(|t| (t.summary.as_str(), t.citations.as_slice()))
        .chain(
            minutes
                .topics
                .iter()
                .flat_map(|t| &t.points)
                .chain(&minutes.decisions)
                .chain(&minutes.questions)
                .chain(&minutes.actions)
                .map(|p| (p.claim.as_str(), p.citations.as_slice())),
        );
    sentences(&minutes.overview)
        .map(|sentence| {
            let text = key(sentence);
            let mut matches = occurrences.get(text).cloned().unwrap_or_default();
            matches.dedup();
            if matches.len() != 1 {
                // Resolve repeats only from a matching cited detail. A split
                // sentence must be contiguous, in order and from one speaker.
                let mut supported = Vec::new();
                for (claim, ids) in details.clone().filter(|(claim, _)| key(claim) == text) {
                    let mut ids = ids.to_vec();
                    ids.sort_unstable();
                    let Some(first) = ids.first().and_then(|id| spine.get(*id)) else {
                        continue;
                    };
                    let supported_here = if ids.len() == 1 {
                        matches.contains(&first.id)
                    } else {
                        ids.windows(2)
                            .all(|pair| pair[1].ordinal() == pair[0].ordinal() + 1)
                            && ids.iter().all(|id| {
                                spine.get(*id).is_some_and(|l| l.speaker == first.speaker)
                            })
                            && key(&ids
                                .iter()
                                .filter_map(|id| spine.get(*id))
                                .map(|l| l.text.as_str())
                                .collect::<String>())
                                == key(claim)
                    };
                    if supported_here {
                        if !supported.is_empty() && supported != ids {
                            return (sentence, vec![]);
                        }
                        supported = ids;
                    }
                }
                matches = supported;
            }
            (sentence, matches)
        })
        .collect()
}
