//! Glossary adoption and citation-scoped transcript corrections.

use std::collections::BTreeSet;

use super::super::{
    MAX_SEGMENT_TEXT_CHARS, ProductError, ProductWorkspace, RecordId, SegmentId, SourceRef,
    normalize_minutes_vocabulary,
};
use crate::domain::{MinuteTerm, MinuteTermAdoption, UtteranceSpine};

/// One proposed correction to a cited utterance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentTermEdit {
    /// Cited utterance within the recording.
    pub segment_id: SegmentId,
    /// Current transcript text.
    pub before: String,
    /// Text after all non-overlapping substitutions.
    pub after: String,
    /// Number of heard variants replaced in this segment.
    pub replacements: usize,
}

/// Preview of adopting one term, without changing the recording or vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TermAdoptionPlan {
    /// Trimmed spelling from the minutes.
    pub canonical_term: String,
    /// Changed segments in transcript order.
    pub edits: Vec<SegmentTermEdit>,
    /// Verbatim occurrences already present in the cited text.
    pub skipped_existing_canonical: usize,
    /// Whether the canonical spelling is new to the vocabulary.
    pub vocabulary_added: bool,
    /// Normalized vocabulary after adoption.
    pub next_vocabulary: Vec<String>,
}

/// Result of adopting a term in a recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TermAdoptionReceipt {
    /// Recording containing the term.
    pub record_id: RecordId,
    /// Adopted spelling.
    pub canonical_term: String,
    /// Number of transcript segments actually changed.
    pub updated_segments: usize,
    /// Whether adoption added a vocabulary entry.
    pub vocabulary_added: bool,
    /// Content revision after all edits.
    pub content_revision: u64,
}

/// Plans corrections in cited segments. Adopted terms only update the vocabulary.
pub fn plan_minute_term_adoption(
    spine: &UtteranceSpine,
    term: &MinuteTerm,
    current_vocabulary: &[String],
) -> Result<TermAdoptionPlan, ProductError> {
    let canonical = term.term.trim();
    if canonical.is_empty() {
        return Err(ProductError::InvalidInput("术语不能为空".into()));
    }
    // Validate the raw spelling so trimming cannot hide a control character.
    let mut vocabulary = current_vocabulary.to_vec();
    vocabulary.push(term.term.clone());
    let next_vocabulary = normalize_minutes_vocabulary(&vocabulary)
        .map_err(|err| ProductError::InvalidInput(err.to_string()))?;
    let vocabulary_added = !current_vocabulary.iter().any(|s| s.trim() == canonical);
    let mut plan = TermAdoptionPlan {
        canonical_term: canonical.into(),
        edits: Vec::new(),
        skipped_existing_canonical: 0,
        vocabulary_added,
        next_vocabulary,
    };
    if term.adoption == MinuteTermAdoption::Adopted {
        return Ok(plan);
    }

    let mut variants: Vec<_> = term
        .heard
        .iter()
        .map(|s| s.trim())
        .filter(|&s| !s.is_empty() && s != canonical)
        .collect();
    variants.sort_unstable_by_key(|s| (std::cmp::Reverse(s.len()), *s));
    variants.dedup();

    for id in term.citations.iter().copied().collect::<BTreeSet<_>>() {
        let Some(segment) = spine.get(id) else {
            continue;
        };
        let (after, replacements, skipped) = correct_text(&segment.text, canonical, &variants);
        plan.skipped_existing_canonical += skipped;
        if after != segment.text {
            plan.edits.push(SegmentTermEdit {
                segment_id: id,
                before: segment.text.clone(),
                after,
                replacements,
            });
        }
    }
    Ok(plan)
}

fn correct_text(text: &str, canonical: &str, variants: &[&str]) -> (String, usize, usize) {
    // Look ahead to prevent a variant starting before a canonical span from consuming it.
    let mut protected = text
        .char_indices()
        .map(|(i, _)| i)
        .filter(|&i| text[i..].starts_with(canonical))
        .peekable();
    let mut after = String::with_capacity(text.len());
    let mut replacements = 0;
    let mut skipped = 0;
    let mut next_free = 0;
    let mut copied = 0;
    for (i, _) in text.char_indices() {
        if protected.peek() == Some(&i) {
            protected.next();
            skipped += 1;
            next_free = i + canonical.len();
        }
        if i < next_free {
            continue;
        }
        let limit = protected.peek().copied().unwrap_or(text.len());
        let Some(heard) = variants
            .iter()
            .copied()
            .find(|&s| text[i..limit].starts_with(s) && has_boundaries(text, i, s))
        else {
            continue;
        };
        after.push_str(&text[copied..i]);
        after.push_str(canonical);
        replacements += 1;
        next_free = i + heard.len();
        copied = next_free;
    }
    after.push_str(&text[copied..]);
    (after, replacements, skipped)
}

fn has_boundaries(text: &str, start: usize, heard: &str) -> bool {
    let bytes = text.as_bytes();
    let heard = heard.as_bytes();
    let alnum = |byte: Option<&u8>| byte.is_some_and(u8::is_ascii_alphanumeric);
    (!alnum(heard.first()) || !alnum(bytes[..start].last()))
        && (!alnum(heard.last()) || !alnum(bytes.get(start + heard.len())))
}

// Mirror edit_segment_text before taking a mutable record or advancing its version.
fn validate_edit(spine: &UtteranceSpine, edit: &SegmentTermEdit) -> Result<(), ProductError> {
    if edit
        .after
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(ProductError::InvalidInput(
            "片段内容不能包含控制字符".into(),
        ));
    }
    let clean = edit.after.trim();
    if clean.is_empty() {
        return Err(ProductError::InvalidInput("片段内容不能为空".into()));
    }
    // Each CRLF becomes one character. Lone CRs keep their length.
    if clean.chars().count() - clean.matches("\r\n").count() > MAX_SEGMENT_TEXT_CHARS {
        return Err(ProductError::InvalidInput(format!(
            "片段内容不能超过 {MAX_SEGMENT_TEXT_CHARS} 个字符"
        )));
    }
    spine
        .get(edit.segment_id)
        .ok_or(ProductError::SegmentNotFound)?;
    Ok(())
}

impl ProductWorkspace {
    /// Accepts a minutes term and corrects its cited transcript segments.
    ///
    /// Matches entries by exact trimmed spelling and merges repeated non-dismissed entries
    /// (which can arise across multi-block assembled minutes) so every cited segment is updated.
    pub fn adopt_minute_term(
        &mut self,
        record_id: &str,
        term_name: &str,
    ) -> Result<TermAdoptionReceipt, ProductError> {
        let record = self.record(record_id).ok_or(ProductError::UnknownRecord)?;
        record.ensure_transcript_editable()?;
        let target = term_name.trim();
        let active: Vec<(usize, &MinuteTerm)> = record
            .aggregate
            .minutes
            .iter()
            .flat_map(|minutes| minutes.terms.iter())
            .enumerate()
            .filter(|(_, term)| term.adoption != MinuteTermAdoption::Dismissed)
            .collect();
        let exact: Vec<(usize, &MinuteTerm)> = active
            .iter()
            .copied()
            .filter(|(_, term)| term.term.trim() == target)
            .collect();
        let matches = if !exact.is_empty() {
            exact
        } else {
            let lower = target.to_lowercase();
            active
                .into_iter()
                .filter(|(_, term)| term.term.trim().to_lowercase() == lower)
                .collect()
        };
        if matches.is_empty() {
            return Err(ProductError::InvalidInput("未找到该纪要术语".into()));
        }
        let indices: Vec<usize> = matches.iter().map(|(i, _)| *i).collect();
        let adopt = matches
            .iter()
            .any(|(_, term)| term.adoption != MinuteTermAdoption::Adopted);
        let mut merged_heard = Vec::new();
        let mut merged_citations = Vec::new();
        for (_, term) in &matches {
            if term.adoption == MinuteTermAdoption::Adopted {
                continue;
            }
            merged_heard.extend(term.heard.iter().cloned());
            merged_citations.extend(term.citations.iter().copied());
        }
        let merged = MinuteTerm {
            term: matches[0].1.term.clone(),
            definition: matches[0].1.definition.clone(),
            heard: merged_heard,
            adoption: if adopt {
                MinuteTermAdoption::Suggested
            } else {
                MinuteTermAdoption::Adopted
            },
            citations: merged_citations,
        };
        let vocabulary = &self.provider_configuration.minutes_vocabulary;
        let plan = plan_minute_term_adoption(&record.aggregate.spine, &merged, vocabulary)?;
        for edit in &plan.edits {
            validate_edit(&record.aggregate.spine, edit)?;
        }
        let mut content_revision = record.content_revision;
        let mut updated_segments = 0;

        for edit in plan.edits {
            let source = SourceRef {
                record_id: record_id.into(),
                segment_id: edit.segment_id,
            };
            let receipt = self.edit_segment_text(&source, &edit.after)?;
            updated_segments += receipt.updated_segments;
            content_revision = receipt.content_revision;
        }
        if adopt {
            let minutes = self
                .records
                .get_mut(record_id)
                .and_then(|r| r.aggregate.minutes.as_mut())
                .ok_or(ProductError::InvalidEvidence)?;
            for index in indices {
                if let Some(term) = minutes.terms.get_mut(index) {
                    term.adoption = MinuteTermAdoption::Adopted;
                }
            }
        }
        if plan.vocabulary_added || adopt {
            self.provider_configuration.minutes_vocabulary = plan.next_vocabulary;
            self.changed();
        }
        Ok(TermAdoptionReceipt {
            record_id: record_id.into(),
            canonical_term: plan.canonical_term,
            updated_segments,
            vocabulary_added: plan.vocabulary_added,
            content_revision,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::MeetingMinutes;
    use crate::product::{
        AnalysisStage, MAX_MINUTES_VOCABULARY_TERM_CHARS, MAX_MINUTES_VOCABULARY_TERMS,
        RecordOrigin,
    };

    fn candidate(name: &str, heard: &[&str], citations: Vec<SegmentId>) -> MinuteTerm {
        MinuteTerm {
            term: name.into(),
            definition: String::new(),
            heard: heard.iter().map(|s| (*s).into()).collect(),
            adoption: MinuteTermAdoption::Suggested,
            citations,
        }
    }

    fn plan_for(text: &str, name: &str, heard: &[&str]) -> Result<TermAdoptionPlan, ProductError> {
        let mut spine = UtteranceSpine::new("r");
        spine.append_segment(text, 0, 1, "auto", "test");
        let term = candidate(name, heard, spine.segment_ids());
        plan_minute_term_adoption(&spine, &term, &[])
    }

    #[test]
    fn longest_heard_phrase_wins_only_in_cited_segments() -> Result<(), ProductError> {
        let mut spine = UtteranceSpine::new("r");
        let before = "声纳系统和声纳，还有生纳。";
        let id = spine
            .append_segment(before, 0, 1, "zh", "test")
            .ok_or(ProductError::SegmentNotFound)?;
        spine.append_segment("声纳和声呐", 1, 2, "zh", "test");
        let mut term = candidate(
            " 声呐 ",
            &[" 声纳 ", "声纳系统", "生纳", "声纳", " ", "声呐"],
            vec![id, id],
        );
        let plan = plan_minute_term_adoption(&spine, &term, &[" 已有 ".into(), "已有".into()])?;
        assert_eq!(plan.canonical_term, "声呐");
        assert_eq!(plan.next_vocabulary, ["已有", "声呐"]);
        assert!(plan.vocabulary_added);
        assert_eq!(
            plan.edits,
            [SegmentTermEdit {
                segment_id: id,
                before: before.into(),
                after: "声呐和声呐，还有声呐。".into(),
                replacements: 3,
            }]
        );
        assert_eq!(plan.skipped_existing_canonical, 0);
        term.citations.clear();
        let uncited = plan_minute_term_adoption(&spine, &term, &plan.next_vocabulary)?;
        assert!(uncited.edits.is_empty());
        assert_eq!(uncited.skipped_existing_canonical, 0);
        assert!(!uncited.vocabulary_added);
        Ok(())
    }

    #[test]
    fn ascii_variants_require_both_boundaries() -> Result<(), ProductError> {
        let plan = plan_for("arc architecture marc arc2 3arc 用arc。arc", "Ark", &["arc"])?;
        assert_eq!(plan.edits.len(), 1);
        assert_eq!(
            plan.edits[0].after,
            "Ark architecture marc arc2 3arc 用Ark。Ark"
        );
        assert_eq!(plan.edits[0].replacements, 3);
        Ok(())
    }

    #[test]
    fn ascii_boundaries_depend_on_each_end_of_the_variant() -> Result<(), ProductError> {
        let city = plan_for("New York, New Yorker, aNew York", "纽约", &["New York"])?;
        assert_eq!(city.edits[0].after, "纽约, New Yorker, aNew York");
        let language = plan_for("xC++ C++17 C++", "语言", &["C++"])?;
        assert_eq!(language.edits[0].after, "xC++ 语言17 语言");
        let version = plan_for("v2.0 xv2.0 v2.01", "版本", &["v2.0"])?;
        assert_eq!(version.edits[0].after, "版本 xv2.0 v2.01");
        let tag = plan_for("x#tag #tags", "标签", &["#tag"])?;
        assert_eq!(tag.edits[0].after, "x标签 #tags");
        Ok(())
    }

    #[test]
    fn protects_existing_canonical_spans_even_across_a_match() -> Result<(), ProductError> {
        let plan = plan_for("Koe Ko Koe", "Koe", &["Ko", "Koe"])?;
        assert_eq!(plan.skipped_existing_canonical, 2);
        assert_eq!(plan.edits[0].after, "Koe Koe Koe");
        assert_eq!(plan.edits[0].replacements, 1);
        let overlap = plan_for("用声呐声呐", "声呐", &["用声", "呐声", "呐"])?;
        assert_eq!(overlap.skipped_existing_canonical, 2);
        assert!(overlap.edits.is_empty());
        Ok(())
    }

    #[test]
    fn rejects_empty_and_invalid_spellings_before_trimming_controls() {
        let long = "词".repeat(MAX_MINUTES_VOCABULARY_TERM_CHARS + 1);
        for name in ["   ", "Koe\n", "a\u{2028}b", &long] {
            assert!(matches!(
                plan_for("科伊", name, &["科伊"]),
                Err(ProductError::InvalidInput(_))
            ));
        }
    }

    fn workspace(second: &str) -> Result<ProductWorkspace, ProductError> {
        workspace_with_term(second, " Koe ", &["科伊"])
    }

    fn workspace_with_term(
        second: &str,
        name: &str,
        heard: &[&str],
    ) -> Result<ProductWorkspace, ProductError> {
        let mut ws = ProductWorkspace::new();
        ws.insert_record(
            "r".into(),
            "Test".into(),
            RecordOrigin::ImportedText,
            0,
            0,
            2,
        )?;
        let first = ws.append_transcript("r", "Koe 和科伊", 0, 1, "test")?;
        let last = ws.append_transcript("r", second, 1, 2, "test")?;
        let key = ws.begin_analysis("r", AnalysisStage::Summarizing)?;
        let minutes = MeetingMinutes {
            version: 2,
            spine_revision: ws.records()["r"].aggregate.spine.revision(),
            title: "Koe".into(),
            overview: String::new(),
            topics: vec![],
            decisions: vec![],
            actions: vec![],
            questions: vec![],
            fishbones: vec![],
            terms: vec![candidate(name, heard, vec![last, first])],
            custom_sections: vec![],
            chapters: vec![],
            organized: vec![],
            review_items: vec![],
        };
        ws.complete_summary(&key, minutes)?;
        Ok(ws)
    }

    #[test]
    fn adoption_uses_normal_edits_and_repeating_it_is_a_noop() -> Result<(), ProductError> {
        let mut ws = workspace("科伊")?;
        let revision = ws.records()["r"].content_revision;
        let receipt = ws.adopt_minute_term("r", " kOE ")?;
        assert_eq!(receipt.record_id, "r");
        assert_eq!(receipt.canonical_term, "Koe");
        assert_eq!(receipt.updated_segments, 2);
        assert!(receipt.vocabulary_added);
        assert_eq!(ws.provider_configuration().minutes_vocabulary, ["Koe"]);
        let record = &ws.records()["r"];
        assert_eq!(receipt.content_revision, revision + 2);
        assert_eq!(record.content_revision, receipt.content_revision);
        assert!(record.is_minutes_stale());
        let minutes = record
            .aggregate
            .minutes
            .as_ref()
            .ok_or(ProductError::InvalidEvidence)?;
        assert_eq!(minutes.terms[0].adoption, MinuteTermAdoption::Adopted);
        let texts: Vec<_> = record
            .aggregate
            .spine
            .iter()
            .map(|s| (s.text.as_str(), s.original_text.as_deref()))
            .collect();
        assert_eq!(
            texts,
            [("Koe 和Koe", Some("Koe 和科伊")), ("Koe", Some("科伊"))]
        );
        let before = ws.clone();
        let again = ws.adopt_minute_term("r", "Koe")?;
        assert!(!again.vocabulary_added);
        assert_eq!(again.updated_segments, 0);
        assert_eq!(ws, before);
        assert_eq!(ws.record_version("r"), before.record_version("r"));
        Ok(())
    }

    #[test]
    fn repeat_adoption_preserves_legacy_correction() -> Result<(), ProductError> {
        let mut ws = workspace_with_term("乙BCD", "甲", &["乙B", "CD"])?;
        let first = ws.adopt_minute_term("r", "甲")?;
        // The B/C boundary now blocks both variants on a fresh adoption.
        assert_eq!(first.updated_segments, 0);

        // Reproduce the persisted 乙BCD -> 甲CD edit made by the old matcher.
        let source = SourceRef {
            record_id: "r".into(),
            segment_id: ws.records()["r"].aggregate.spine.segment_ids()[1],
        };
        let correction = ws.edit_segment_text(&source, "甲CD")?;
        let version = ws.record_version("r");
        let again = ws.adopt_minute_term("r", "甲")?;
        let segment = ws.records()["r"]
            .aggregate
            .spine
            .get(source.segment_id)
            .ok_or(ProductError::SegmentNotFound)?;
        assert_eq!(segment.original_text.as_deref(), Some("乙BCD"));
        assert_eq!(segment.text, "甲CD");
        assert_eq!(again.updated_segments, 0);
        assert_eq!(again.content_revision, correction.content_revision);
        assert_eq!(ws.record_version("r"), version);
        Ok(())
    }

    #[test]
    fn repeat_adoption_only_restores_missing_vocabulary_within_cap() -> Result<(), ProductError> {
        let mut ws = workspace("科伊")?;
        let first = ws.adopt_minute_term("r", "Koe")?;
        let full: Vec<_> = (0..MAX_MINUTES_VOCABULARY_TERMS)
            .map(|i| format!("word{i}"))
            .collect();
        ws.set_minutes_vocabulary(&full)?;
        assert!(matches!(
            ws.adopt_minute_term("r", "Koe"),
            Err(ProductError::InvalidInput(_))
        ));
        assert_eq!(ws.provider_configuration().minutes_vocabulary, full);
        ws.set_minutes_vocabulary(&[])?;
        let again = ws.adopt_minute_term("r", "Koe")?;
        assert!(again.vocabulary_added);
        assert_eq!(again.updated_segments, 0);
        assert_eq!(again.content_revision, first.content_revision);
        assert_eq!(ws.provider_configuration().minutes_vocabulary, ["Koe"]);
        Ok(())
    }

    #[test]
    fn full_vocabulary_rejects_only_new_terms_without_mutation() -> Result<(), ProductError> {
        let mut ws = workspace("科伊")?;
        let mut words: Vec<_> = (0..MAX_MINUTES_VOCABULARY_TERMS)
            .map(|i| format!("word{i}"))
            .collect();
        ws.set_minutes_vocabulary(&words)?;
        let before = ws.clone();
        assert!(matches!(
            ws.adopt_minute_term("r", "Koe"),
            Err(ProductError::InvalidInput(message)) if message.contains("200")
        ));
        assert_eq!(ws, before);
        assert_eq!(ws.record_version("r"), before.record_version("r"));
        words[0] = "Koe".into();
        ws.set_minutes_vocabulary(&words)?;
        let receipt = ws.adopt_minute_term("r", "Koe")?;
        assert!(!receipt.vocabulary_added);
        assert_eq!(receipt.updated_segments, 2);
        assert_eq!(ws.provider_configuration().minutes_vocabulary, words);
        Ok(())
    }

    #[test]
    fn invalid_later_edit_does_not_leave_partial_corrections() -> Result<(), ProductError> {
        let mut ws = workspace(&"科伊".repeat(MAX_SEGMENT_TEXT_CHARS / 2))?;
        let before = ws.clone();
        assert!(matches!(
            ws.adopt_minute_term("r", "Koe"),
            Err(ProductError::InvalidInput(_))
        ));
        assert_eq!(ws, before);
        assert_eq!(ws.record_version("r"), before.record_version("r"));
        Ok(())
    }

    #[test]
    fn repeated_entries_merge_citations_and_preserve_exact_case() -> Result<(), ProductError> {
        let mut ws = workspace("科伊")?;
        let third = ws.append_transcript("r", "科伊未引用", 2, 3, "test")?;
        let ids = ws.records()["r"].aggregate.spine.segment_ids();
        let minutes = ws
            .records
            .get_mut("r")
            .and_then(|r| r.aggregate.minutes.as_mut())
            .ok_or(ProductError::UnknownRecord)?;
        minutes.terms = vec![
            candidate("Koe", &["科伊"], vec![ids[0]]),
            candidate("Koe", &["科伊"], vec![ids[1]]),
            candidate("koe", &["科伊"], vec![third]),
        ];
        let receipt = ws.adopt_minute_term("r", "Koe")?;
        assert_eq!(receipt.updated_segments, 2);
        let spine = &ws.records()["r"].aggregate.spine;
        assert_eq!(spine.get(ids[0]).map(|s| s.text.as_str()), Some("Koe 和Koe"));
        assert_eq!(spine.get(ids[1]).map(|s| s.text.as_str()), Some("Koe"));
        // Distinct lower-case entry remains untouched and suggested.
        assert_eq!(spine.get(third).map(|s| s.text.as_str()), Some("科伊未引用"));
        let terms = &ws.records()["r"]
            .aggregate
            .minutes
            .as_ref()
            .ok_or(ProductError::UnknownRecord)?
            .terms;
        assert_eq!(terms[0].adoption, MinuteTermAdoption::Adopted);
        assert_eq!(terms[1].adoption, MinuteTermAdoption::Adopted);
        assert_eq!(terms[2].adoption, MinuteTermAdoption::Suggested);
        Ok(())
    }
}
