use crate::domain::{MeetingMinutes, MinutePoint, SegmentId, UtteranceSpine};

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
        let chinese_prefix = chars[i..].starts_with(&['百', '分', '之']);
        if chinese_prefix {
            i += 3;
        }
        let number_start = i;
        if chinese_prefix {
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
                tokens.push(chars[start..i].iter().collect());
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
        tokens.push(chars[start..end].iter().collect());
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
    let number = if let Some(rest) = token.strip_prefix("百分之") {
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
    if fractional.is_empty() {
        whole.to_owned()
    } else {
        format!("{whole}.{fractional}")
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

fn calculation_verb_positions(text: &str) -> impl Iterator<Item = usize> + '_ {
    text.match_indices("计算").filter_map(|(offset, verb)| {
        (!text[..offset].ends_with('云') && !text[offset + verb.len()..].starts_with(['机', '器']))
            .then_some(offset)
    })
}

fn contains_ratio_calculation_pattern(text: &str) -> bool {
    // Keep claim detection broad. An ambiguous term may still introduce a formula.
    ratio_calculation_pattern(text, |text| text.find("计算"))
}

fn ratio_calculation_pattern(text: &str, calculation: fn(&str) -> Option<usize>) -> bool {
    if text.contains("基数") {
        return true;
    }
    for clause in clauses(text) {
        let chars: Vec<char> = clause.chars().collect();
        let n = chars.len();
        for i in 0..n {
            if i + 1 < n && chars[i] == '基' && chars[i + 1] == '于' {
                let rest: String = chars[i + 2..(i + 2 + 26).min(n)].iter().collect();
                if calculation(&rest).is_some_and(|pos| rest[..pos].chars().count() <= 24) {
                    return true;
                }
            }
            if chars[i] == '按' {
                let window: String = chars[i + 1..(i + 1 + 48).min(n)].iter().collect();
                if let Some(pos) = calculation(&window) {
                    if window[..pos].chars().count() <= 24 {
                        return true;
                    }
                }
                if let Some(p_pos) = window.find("比例") {
                    if window[..p_pos].chars().count() <= 24 {
                        let after_ratio = &window[p_pos + "比例".len()..];
                        if after_ratio
                            .find("缴纳")
                            .into_iter()
                            .chain(calculation(after_ratio))
                            .any(|offset| after_ratio[..offset].chars().count() <= 16)
                        {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

fn clauses(text: &str) -> impl Iterator<Item = &str> {
    // ASCII periods also occur inside decimal numbers.
    text.split(['。', '；', '！', '？', ';', '!', '?', '\n'])
        .flat_map(|part| part.split(". "))
}

fn contains_multiplication(text: &str) -> bool {
    text.contains("乘以") || text.contains(['×', '*'])
}

fn contains_calculation_context(text: &str) -> bool {
    ratio_calculation_pattern(text, |text| calculation_verb_positions(text).next())
        || contains_multiplication(text)
        || calculation_verb_positions(text).next().is_some()
        || ["核算", "折算", "比例缴纳", "calculate", "computed"]
            .iter()
            .any(|keyword| text.contains(keyword))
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
                        && contains_calculation_context(source)
                }
            } else {
                contains_calculation_context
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
        let all_ids: Vec<SegmentId> = spine.segments().iter().map(|s| s.id).collect();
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

    for d in &minutes.decisions {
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
    for d in &minutes.decisions {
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
