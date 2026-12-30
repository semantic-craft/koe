use crate::domain::{MeetingMinutes, MinutePoint, SegmentId, UtteranceSegment, UtteranceSpine};

#[cfg(test)]
std::thread_local! {
    static MINUTES_VALIDATION_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_validation_pass_count() {
    MINUTES_VALIDATION_PASSES.with(|c| c.set(0));
}

#[cfg(test)]
pub(crate) fn validation_pass_count() -> usize {
    MINUTES_VALIDATION_PASSES.with(std::cell::Cell::get)
}

#[cfg(test)]
fn record_validation_pass() {
    MINUTES_VALIDATION_PASSES.with(|c| c.set(c.get() + 1));
}

/// Validation failure returned when a [`MeetingMinutes`] document or claim violates `S1..Sn` grounding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MinutesValidationError {
    /// Raw output was not valid JSON or missed required schema fields.
    InvalidJson(String),
    /// A plain string in `organized` cannot carry its own source sentence IDs.
    UncitedParagraph,
    /// `schemaVersion` was neither `1` nor `2`.
    UnsupportedSchemaVersion(i64),
    /// A claim referenced an empty citation list or a [`SegmentId`] outside `spine`.
    InvalidCitation {
        /// The ungrounded claim text.
        claim: String,
        /// The missing or invalid citation, if any.
        invalid_id: Option<SegmentId>,
    },
    /// A `terms[].heard` variant did not appear verbatim in any cited `S{k}` segment.
    UngroundedHeardVariant {
        /// Canonical term name.
        term: String,
        /// Misheard spelling that was not found in the cited source segments.
        heard: String,
    },
    /// A claim synthesized a wage/salary + percentage calculation across multiple segments
    /// instead of citing a single source sentence that already states both figures.
    UngroundedWageCalculation {
        /// The rejected calculation claim text.
        claim: String,
    },
    /// A claim synthesized a calculation ratio (`基数`, `按...计算`, `基于...计算`, `按...比例...缴纳/计算`)
    /// with a percentage without a single cited sentence supporting that calculation.
    BaselessRatioCalculation {
        /// The rejected calculation ratio claim text.
        claim: String,
    },
    /// A concrete percentage figure in `claim` (such as `80%` or `百分之80`) did not appear
    /// in any of its cited `S{k}` source segments.
    UncitedPercentageNumber {
        /// The claim containing the fabricated percentage.
        claim: String,
        /// The ungrounded percentage token.
        percentage: String,
    },
}

const CHINESE_PERCENT_PREFIX: &str = "百分之";

fn extract_percentage_tokens(text: &str) -> Vec<String> {
    const PERCENT: [char; 7] = ['p', 'e', 'r', 'c', 'e', 'n', 't'];

    let mut tokens = Vec::new();
    let chars: Vec<char> = text
        .chars()
        .map(|ch| match ch {
            '０'..='９' => char::from_u32(ch as u32 - '０' as u32 + '0' as u32).unwrap_or(ch),
            '％' => '%',
            '．' => '.',
            _ => ch,
        })
        .collect();
    let mut i = 0;
    while i < chars.len() {
        let start = i;
        // A hyphen after another number or % joins a range, not a negative value.
        let signed_start = i - usize::from(
            i > 0
                && (chars[i - 1] == '负'
                    || (matches!(chars[i - 1], '-' | '−' | '－')
                        && (i < 2
                            || (chars[i - 2] != '%' && numeral_digit(chars[i - 2]).is_none())))),
        );
        let chinese_prefix = chars[i..].starts_with(&['百', '分', '之']);
        if chinese_prefix {
            i += 3;
            while chars.get(i).is_some_and(|ch| ch.is_whitespace()) {
                i += 1;
            }
            let number_start = i;
            while chars
                .get(i)
                .is_some_and(|&ch| numeral_digit(ch).is_some() || matches!(ch, '十' | '百'))
            {
                i += 1;
            }
            if i > number_start {
                if chars.get(i).is_some_and(|ch| matches!(ch, '.' | '点'))
                    && chars.get(i + 1).copied().and_then(numeral_digit).is_some()
                {
                    i += 1;
                    while chars.get(i).copied().and_then(numeral_digit).is_some() {
                        i += 1;
                    }
                }
                tokens.push(chars[signed_start..i].iter().collect());
            } else {
                // An incomplete percentage must still trigger formula checks.
                tokens.push(CHINESE_PERCENT_PREFIX.to_owned());
            }
            continue;
        }
        if chars[i].is_ascii_digit() {
            i = ascii_number_end(&chars, i);
        } else {
            i += 1;
        }
        if !chars[start].is_ascii_digit() {
            continue;
        }

        let mut suffix = i;
        while chars.get(suffix).is_some_and(|ch| matches!(ch, ' ' | '\t')) {
            suffix += 1;
        }
        let end = if chars.get(suffix).is_some_and(|ch| *ch == '%') {
            suffix + 1
        } else if suffix > i
            && chars
                .get(suffix..suffix + PERCENT.len())
                .is_some_and(|word| {
                    word.iter()
                        .zip(PERCENT)
                        .all(|(a, b)| a.eq_ignore_ascii_case(&b))
                })
            && chars
                .get(suffix + PERCENT.len())
                .is_none_or(|ch| !ch.is_ascii_alphanumeric())
        {
            suffix + PERCENT.len()
        } else {
            continue;
        };
        tokens.push(chars[signed_start..end].iter().collect());
        i = end;
    }
    tokens
}

fn ascii_number_end(chars: &[char], mut end: usize) -> usize {
    while chars.get(end).is_some_and(char::is_ascii_digit) {
        end += 1;
    }
    if chars.get(end) == Some(&'.') && chars.get(end + 1).is_some_and(char::is_ascii_digit) {
        end += 1;
        while chars.get(end).is_some_and(char::is_ascii_digit) {
            end += 1;
        }
    }
    end
}

fn normalize_percentage_value(token: &str) -> String {
    let (sign, token) = token
        .strip_prefix(['-', '−', '－', '负'])
        .map_or(("", token), |rest| ("-", rest));
    let number = if let Some(rest) = token.strip_prefix(CHINESE_PERCENT_PREFIX) {
        let rest = rest.trim_start();
        if rest.is_empty() {
            return token.to_owned();
        }
        let Some(converted) = chinese_num_to_ascii(rest) else {
            return token.to_owned();
        };
        converted
    } else {
        token
            .trim_end_matches(|ch: char| !ch.is_ascii_digit())
            .to_owned()
    };
    let (whole, fractional) = number.split_once('.').unwrap_or((&number, ""));
    let whole = whole.trim_start_matches('0');
    let whole = if whole.is_empty() { "0" } else { whole };
    let fractional = fractional.trim_end_matches('0');
    let sign = if whole == "0" && fractional.is_empty() { "" } else { sign };
    if fractional.is_empty() {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{fractional}")
    }
}

fn numeral_digit(ch: char) -> Option<char> {
    match ch {
        '0'..='9' => Some(ch),
        '零' | '〇' => Some('0'),
        '一' => Some('1'),
        '二' | '两' => Some('2'),
        '三' => Some('3'),
        '四' => Some('4'),
        '五' => Some('5'),
        '六' => Some('6'),
        '七' => Some('7'),
        '八' => Some('8'),
        '九' => Some('9'),
        _ => None,
    }
}

fn chinese_num_to_ascii(number: &str) -> Option<String> {
    fn digit(text: &str) -> Option<u32> {
        let mut chars = text.chars();
        let value = numeral_digit(chars.next()?)?.to_digit(10)?;
        chars.next().is_none().then_some(value)
    }

    fn under_hundred(text: &str) -> Option<u32> {
        let Some((tens, ones)) = text.split_once('十') else {
            return digit(text);
        };
        let tens = if tens.is_empty() { 1 } else { digit(tens)? };
        let ones = if ones.is_empty() { 0 } else { digit(ones)? };
        (tens > 0).then_some(tens * 10 + ones)
    }

    let (whole, fractional) = number.split_once(['点', '.']).unwrap_or((number, ""));
    let mut normalized = if let Some((hundreds, rest)) = whole.split_once('百') {
        let hundreds = if whole == "百" {
            1
        } else {
            digit(hundreds).filter(|&value| value > 0)?
        };
        let tail = if rest.is_empty() {
            0
        } else if let Some(ones) = rest.strip_prefix(['零', '〇']) {
            digit(ones)?
        } else {
            under_hundred(rest).filter(|&value| value >= 10)?
        };
        (hundreds * 100 + tail).to_string()
    } else if whole.contains('十') {
        under_hundred(whole)?.to_string()
    } else {
        whole
            .chars()
            .map(numeral_digit)
            .collect::<Option<String>>()?
    };
    if !fractional.is_empty() {
        normalized.push('.');
        for ch in fractional.chars() {
            normalized.push(numeral_digit(ch)?);
        }
    }
    Some(normalized)
}

fn contains_wage_keyword(text: &str) -> bool {
    const WAGE_KEYWORDS: [&str; 6] = ["工资", "薪资", "底薪", "月薪", "基本工资", "实发"];
    WAGE_KEYWORDS.iter().any(|kw| text.contains(kw))
}

fn contains_percentage(text: &str) -> bool {
    text.contains(CHINESE_PERCENT_PREFIX) || !extract_percentage_tokens(text).is_empty()
}

fn contains_ratio_calculation_pattern(text: &str) -> bool {
    text.contains("基数")
        || clauses(text).any(|clause| {
            // The percentage is the operand of the calculation, before its verb.
            let calculation = ["按", "基于", "以"].into_iter().any(|marker| {
                clause.match_indices(marker).any(|(offset, _)| {
                    let expression = &clause[offset + marker.len()..];
                    ["计算", "核算", "折算"].into_iter().any(|verb| {
                        expression.split_once(verb).is_some_and(|(operand, _)| {
                            operand.chars().count() <= 24 && contains_percentage(operand)
                        })
                    })
                })
            });
            let contribution = clause.split_once("比例").is_some_and(|(operand, payment)| {
                contains_percentage(operand)
                    && payment
                        .find("缴纳")
                        .is_some_and(|offset| payment[..offset].chars().count() <= 16)
            });
            calculation || contribution
        })
}

fn clauses(text: &str) -> impl Iterator<Item = &str> {
    // ASCII periods also occur inside decimal numbers.
    text.split(['。', '；', '！', '？', ';', '!', '?', '\n'])
        .flat_map(|part| part.split(". "))
}

fn contains_multiplication(text: &str) -> bool {
    text.contains("乘以") || text.contains(['×', '*'])
}

fn validate_claim_grounding_inner(
    claim: &str,
    citations: &[SegmentId],
    spine: &UtteranceSpine,
    check_uncited_percentage_number: bool,
) -> Result<(), MinutesValidationError> {
    if citations.is_empty() {
        return Err(MinutesValidationError::InvalidCitation {
            claim: claim.to_string(),
            invalid_id: None,
        });
    }
    for &id in citations {
        if !spine.validate_citation(id) {
            return Err(MinutesValidationError::InvalidCitation {
                claim: claim.to_string(),
                invalid_id: Some(id),
            });
        }
    }

    let claim_pcts = extract_percentage_tokens(claim);
    if claim_pcts.is_empty() {
        return Ok(());
    }

    let source_clauses: Vec<_> = citations
        .iter()
        .filter_map(|&id| spine.get(id))
        .flat_map(|seg| clauses(&seg.text))
        .map(|clause| (clause, extract_percentage_tokens(clause)))
        .filter(|(_, percentages)| !percentages.is_empty())
        .map(|(clause, percentages)| {
            let percentages: Vec<_> = percentages
                .iter()
                .filter(|value| value.as_str() != CHINESE_PERCENT_PREFIX)
                .map(|value| normalize_percentage_value(value))
                .collect();
            (clause, percentages)
        })
        .collect();

    let grounds = |claim_pcts: &[String], context: fn(&str) -> bool| {
        source_clauses.iter().any(|(source, source_pcts)| {
            context(source)
                && claim_pcts
                    .iter()
                    .all(|value| source_pcts.contains(&normalize_percentage_value(value)))
        })
    };
    let has_wage_multiplication = contains_wage_keyword(claim) && contains_multiplication(claim);
    let has_ratio = contains_ratio_calculation_pattern(claim);
    let mut checked_wage_multiplication = false;
    let mut checked_ratio = false;
    for clause in clauses(claim) {
        let percentages = extract_percentage_tokens(clause);
        if percentages.is_empty() {
            continue;
        }
        let wage = contains_wage_keyword(clause)
            || (has_wage_multiplication && contains_multiplication(clause));
        if wage {
            checked_wage_multiplication |= contains_multiplication(clause);
            if !grounds(&percentages, |source| {
                contains_wage_keyword(source) || source.contains("基数")
            }) {
                return Err(MinutesValidationError::UngroundedWageCalculation {
                    claim: claim.to_string(),
                });
            }
        }
        if contains_ratio_calculation_pattern(clause) {
            checked_ratio = true;
            let context = if wage || clause.contains("基数") {
                |source: &str| {
                    (contains_wage_keyword(source) || source.contains("基数"))
                        && contains_ratio_calculation_pattern(source)
                }
            } else {
                contains_ratio_calculation_pattern
            };
            if !grounds(&percentages, context) {
                return Err(MinutesValidationError::BaselessRatioCalculation {
                    claim: claim.to_string(),
                });
            }
        }
    }
    if has_wage_multiplication && !checked_wage_multiplication {
        return Err(MinutesValidationError::UngroundedWageCalculation {
            claim: claim.to_string(),
        });
    }
    if has_ratio && !checked_ratio {
        return Err(MinutesValidationError::BaselessRatioCalculation {
            claim: claim.to_string(),
        });
    }

    if check_uncited_percentage_number {
        for pct in claim_pcts {
            if !grounds(std::slice::from_ref(&pct), |_| true) {
                return Err(MinutesValidationError::UncitedPercentageNumber {
                    claim: claim.to_string(),
                    percentage: pct,
                });
            }
        }
    }

    Ok(())
}

/// Validates every overview, topic, point, decision, action, question, fishbone cause, term
/// (including `heard` variants), and custom section in `minutes` against `spine`.
pub fn validate_minutes_grounding(
    minutes: &MeetingMinutes,
    spine: &UtteranceSpine,
) -> Result<(), MinutesValidationError> {
    #[cfg(test)]
    record_validation_pass();
    if !spine.is_empty() && !minutes.overview.trim().is_empty() {
        let all_ids = spine.segment_ids();
        validate_claim_grounding_inner(&minutes.overview, &all_ids, spine, false)?;
    }

    for topic in &minutes.topics {
        if !topic.citations.is_empty() {
            validate_claim_grounding_inner(&topic.title, &topic.citations, spine, true)?;
            if !topic.summary.trim().is_empty() {
                validate_claim_grounding_inner(&topic.summary, &topic.citations, spine, true)?;
            }
        }
        for point in &topic.points {
            validate_point(point, spine)?;
        }
        if let Some(fb) = &topic.fishbone {
            for cause in &fb.causes {
                let combined = format!("{} {}", cause.category, cause.description);
                validate_claim_grounding_inner(&combined, &cause.citations, spine, true)?;
            }
        }
    }

    for d in minutes.decisions.iter().chain(&minutes.organized) {
        validate_point(d, spine)?;
    }
    for a in &minutes.actions {
        validate_point(a, spine)?;
    }
    for q in &minutes.questions {
        validate_point(q, spine)?;
    }
    for fb in &minutes.fishbones {
        for cause in &fb.causes {
            let combined = format!("{} {}", cause.category, cause.description);
            validate_claim_grounding_inner(&combined, &cause.citations, spine, true)?;
        }
    }
    for term in &minutes.terms {
        for spelling in &term.heard {
            let trimmed = spelling.trim();
            if trimmed.is_empty() {
                return Err(MinutesValidationError::UngroundedHeardVariant {
                    term: term.term.clone(),
                    heard: spelling.clone(),
                });
            }
            let grounded = term
                .citations
                .iter()
                .any(|&id| spine.get(id).is_some_and(|seg| seg.text.contains(trimmed)));
            if !grounded {
                return Err(MinutesValidationError::UngroundedHeardVariant {
                    term: term.term.clone(),
                    heard: trimmed.to_string(),
                });
            }
        }
        let combined = format!("{} {}", term.term, term.definition);
        validate_claim_grounding_inner(&combined, &term.citations, spine, true)?;
    }
    for section in &minutes.custom_sections {
        for point in &section.points {
            validate_point(point, spine)?;
        }
    }
    Ok(())
}

fn validate_point(
    point: &MinutePoint,
    spine: &UtteranceSpine,
) -> Result<(), MinutesValidationError> {
    validate_claim_grounding_inner(&point.claim, &point.citations, spine, true)
}

fn validate_citation_slice(
    claim: &str,
    citations: &[SegmentId],
    spine: &UtteranceSpine,
) -> Result<(), MinutesValidationError> {
    if citations.is_empty() {
        return Err(MinutesValidationError::InvalidCitation {
            claim: claim.to_string(),
            invalid_id: None,
        });
    }
    for &id in citations {
        if !spine.validate_citation(id) {
            return Err(MinutesValidationError::InvalidCitation {
                claim: claim.to_string(),
                invalid_id: Some(id),
            });
        }
    }
    Ok(())
}

/// Validates non-empty citation lists and live `S1..Sn` existence across all sections of `minutes`.
pub fn validate_minutes_citations(
    minutes: &MeetingMinutes,
    spine: &UtteranceSpine,
) -> Result<(), MinutesValidationError> {
    #[cfg(test)]
    record_validation_pass();
    for topic in &minutes.topics {
        if !topic.citations.is_empty() {
            validate_citation_slice(&topic.title, &topic.citations, spine)?;
        }
        for point in &topic.points {
            validate_citation_slice(&point.claim, &point.citations, spine)?;
        }
        if let Some(fb) = &topic.fishbone {
            for cause in &fb.causes {
                let combined = format!("{} {}", cause.category, cause.description);
                validate_citation_slice(&combined, &cause.citations, spine)?;
            }
        }
    }
    for d in minutes.decisions.iter().chain(&minutes.organized) {
        validate_citation_slice(&d.claim, &d.citations, spine)?;
    }
    for a in &minutes.actions {
        validate_citation_slice(&a.claim, &a.citations, spine)?;
    }
    for q in &minutes.questions {
        validate_citation_slice(&q.claim, &q.citations, spine)?;
    }
    for fb in &minutes.fishbones {
        for cause in &fb.causes {
            let combined = format!("{} {}", cause.category, cause.description);
            validate_citation_slice(&combined, &cause.citations, spine)?;
        }
    }
    for term in &minutes.terms {
        for spelling in &term.heard {
            let trimmed = spelling.trim();
            if trimmed.is_empty() || trimmed.chars().count() > 20_000 {
                return Err(MinutesValidationError::InvalidJson(
                    "empty or oversized term.heard item".to_string(),
                ));
            }
        }
        let combined = format!("{} {}", term.term, term.definition);
        validate_citation_slice(&combined, &term.citations, spine)?;
    }
    for section in &minutes.custom_sections {
        for point in &section.points {
            validate_citation_slice(&point.claim, &point.citations, spine)?;
        }
    }
    Ok(())
}

// Limit automatic intervention to a verbatim predicate. A tentative marker elsewhere
// in the sentence says nothing about the action, e.g. a commitment to investigate it.
const DECLARATIONS: &[&str] = &["已经决定", "已决定", "一致同意", "决定"];
const CLAUSE_BREAKS: &[char] = &['。', '，', '；', '！', '？', ',', ';', '!', '?', '\n'];

// An elliptical reply can endorse a single proposal, but cannot establish
// unanimity or settle an exchange with further cited turns.
fn accepts_proposal(
    proposal: &UtteranceSegment,
    clause: &str,
    ids: &[SegmentId],
    spine: &UtteranceSpine,
) -> bool {
    let [a, b] = ids else { return false };
    let Some(reply) = spine.get(*a.max(b)) else {
        return false;
    };
    let end = ['。', '！', '!', '.'];
    if reply.id.ordinal().checked_sub(1) != Some(proposal.id.ordinal())
        || (proposal.speaker.is_some() && proposal.speaker == reply.speaker)
        || proposal.text.trim().trim_end_matches(end) != clause
    {
        return false;
    }
    if super::commitments::accepts_request(&reply.text)
        && proposal.speaker.is_some() && reply.speaker.is_some() {
        return true;
    }
    let answer = reply.text.trim().trim_end_matches(end);
    let Some((yes, plan)) = answer.split_once(['，', ',', '。', '！', '!', '.']) else {
        return false;
    };
    yes.trim() == "同意"
        && matches!(
            plan.trim(),
            "就按这个方案执行" | "按这个方案执行" | "就这么办"
        )
}

fn tentative_source<'a>(
    claim: &str,
    headings: Option<[&str; 2]>,
    ids: &[SegmentId],
    spine: &'a UtteranceSpine,
) -> Option<(SegmentId, &'a str)> {
    let claim = claim.trim().trim_end_matches(CLAUSE_BREAKS);
    let explicit = DECLARATIONS
        .iter()
        .find_map(|marker| claim.split_once(marker));
    let (subject, predicate) = match explicit {
        Some(parts) => parts,
        None if headings.is_some() => ("", claim),
        None => return None,
    };
    // A single character is too ambiguous to match an action.
    predicate.chars().nth(1)?;

    // A collective declaration can be an upgrade of one person's proposal.
    // Do not drop arbitrary subjects (including negations) from the draft.
    let collective =
        matches!(subject, "大家" | "我们") && claim.strip_prefix(subject)?.starts_with("一致同意");
    // A shortened declaration can omit the subject of the same full
    // declaration in the title or overview. Never guess one from a suffix.
    let implied = headings
        .filter(|_| explicit.is_some() && subject.is_empty())
        .into_iter()
        .flatten()
        .flat_map(|s| s.split(CLAUSE_BREAKS))
        .filter_map(|part| part.trim().strip_suffix(claim))
        .find(|noun| !noun.is_empty());
    let mut tentative = None;
    let mut reply = None;
    for &id in ids {
        let source = spine.get(id)?;
        for clause in source.text.split(CLAUSE_BREAKS).map(str::trim) {
            let Some(prefix) = clause.strip_suffix(predicate) else {
                continue;
            };
            // Only compare whole prefixes. A modal embedded in a commitment
            // or a phrase such as "按建议" is not a proposal.
            let lead = if collective {
                prefix
            } else {
                let rest = prefix.strip_prefix(subject)?;
                implied.and_then(|s| rest.strip_prefix(s)).unwrap_or(rest)
            };
            let marker = lead
                .strip_prefix("我们")
                .or_else(|| lead.strip_prefix("大家"))
                .or_else(|| lead.strip_prefix('我'))
                .unwrap_or(lead);
            if matches!(
                marker,
                "建议" | "可能会" | "可能" | "也许可以" | "也许" | "或许可以" | "或许"
            ) {
                if marker == "建议"
                    && explicit.is_none()
                    && accepts_proposal(source, clause, ids, spine)
                {
                    return None;
                }
                tentative = Some((id, clause));
            } else if reply.is_none_or(|(previous, _)| id >= previous) {
                // Citation order is model supplied. Follow transcript order for
                // an explicit rejection or a later commitment to the same step.
                let refused = marker == "不同意";
                reply = Some((id, refused.then_some(clause)));
            }
        }
    }
    match reply {
        Some((id, refusal)) => refusal.map(|text| (id, text)),
        None => tentative,
    }
}

// Run on generated drafts only. Never mutate saved minutes or confirmed actions.
pub(super) fn review_tentative_outcomes(minutes: &mut MeetingMinutes, spine: &UtteranceSpine) {
    let mut review = std::collections::BTreeSet::new();
    let headings = [minutes.title.as_str(), minutes.overview.as_str()];
    for items in [&mut minutes.decisions, &mut minutes.actions] {
        items.retain(|point| {
            if let Some((id, source)) =
                tentative_source(&point.claim, Some(headings), &point.citations, spine)
            {
                review.insert(format!("{id}：{source}"));
                return false;
            }
            true
        });
    }

    // Title and overview have no citation field. Keep the rest of each sentence intact.
    let mut restore = |text: &mut String, ids: &[SegmentId]| {
        if !DECLARATIONS.iter().any(|marker| text.contains(marker)) {
            return;
        }
        let mut restored = String::with_capacity(text.len());
        for part in text.split_inclusive(CLAUSE_BREAKS) {
            if let Some((id, source)) = tentative_source(part, None, ids, spine) {
                let claim = part.trim().trim_end_matches(CLAUSE_BREAKS);
                restored.push_str(&part.replacen(claim, source, 1));
                review.insert(format!("{id}：{source}"));
            } else {
                restored.push_str(part);
            }
        }
        *text = restored;
    };
    let all_ids = spine.segment_ids();
    restore(&mut minutes.title, &all_ids);
    restore(&mut minutes.overview, &all_ids);
    for topic in &mut minutes.topics {
        restore(&mut topic.title, &topic.citations);
        restore(&mut topic.summary, &topic.citations);
        for point in &mut topic.points {
            restore(&mut point.claim, &point.citations);
        }
    }
    minutes.review_items.extend(review);
}
