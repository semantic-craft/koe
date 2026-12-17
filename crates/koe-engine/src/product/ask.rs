use super::*;
use crate::context::{
    cited_labels, AskRole, AskScope, AskStatus, AskStepOutcome, SearchFilter, SearchQuery,
    SourceLine, SourcePointer, WorkspaceSearchHit, ASK_TOP_K_LIMIT,
};
use crate::domain::UtteranceSegment;

fn is_record_overview(question: &str) -> bool {
    let text = question.trim_end_matches(['。', '？', '?', '！', '!']);
    let instruction = text.strip_prefix('请').unwrap_or(text).trim_start();
    matches!(
        instruction,
        "根据这条记录，下一步最值得做什么？请列出具体行动并引用原文"
            | "总结这条记录"
            | "总结这段录音"
            | "概括这条记录"
            | "归纳这条记录的要点"
            | "分析这条记录的下一步"
            | "分析下一步"
            | "下一步最值得做什么"
    )
}

fn outline_hits(id: &str, record: &ProductRecord) -> Vec<(String, SegmentId)> {
    let spine = &record.aggregate.spine;
    if spine.len() <= ASK_TOP_K_LIMIT {
        return spine.iter().map(|seg| (id.to_owned(), seg.id)).collect();
    }
    // Each anchor can bring both adjacent segments into the existing evidence budget.
    let anchors = ASK_TOP_K_LIMIT / 3;
    (0..anchors)
        .filter_map(|i| SegmentId::from_zero_based(i * (spine.len() - 1) / (anchors - 1)))
        .map(|segment| (id.to_owned(), segment))
        .collect()
}

fn ask_source_text(segment: &UtteranceSegment) -> String {
    match segment
        .speaker
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(spk) => format!("{spk}：{}", segment.text),
        None => segment.text.clone(),
    }
}

fn source_line(id: &str, record: &ProductRecord, segment: &UtteranceSegment) -> SourceLine {
    let created = record.aggregate.created_at_epoch_sec;
    SourceLine {
        label: String::new(),
        title: record.title.clone(),
        text: ask_source_text(segment),
        source: SourcePointer {
            recording_key: id.to_owned(),
            path: None,
            start_ms: segment.start_ms,
            end_ms: Some(segment.end_ms),
            segment_id: segment.id,
        },
        at_epoch_sec: (created != 0).then(|| created.saturating_add(segment.start_ms / 1000)),
    }
}

impl ProductWorkspace {
    /// Current durable conversation, including original source pointers.
    #[must_use]
    pub fn ask_session(&self) -> &AskSession {
        &self.ask_session
    }

    /// Currently selected question scope.
    #[must_use]
    pub fn ask_scope(&self) -> &SearchScope {
        &self.ask_scope
    }

    /// Pending immutable request, if a provider response is outstanding.
    #[must_use]
    pub fn pending_ask(&self) -> Option<&AskRequest> {
        self.pending_ask.as_ref()
    }

    /// Changes the next question's scope without changing an in-flight request's evidence.
    pub fn set_ask_scope(&mut self, scope: SearchScope) -> Result<(), ProductError> {
        self.validate_scope(&scope)?;
        if self.ask_scope != scope {
            self.ask_scope = scope;
            self.changed();
        }
        Ok(())
    }

    /// Searches a real corpus and persists a pending question before any network request.
    pub fn begin_ask(
        &mut self,
        scope: SearchScope,
        question: &str,
        now: u64,
    ) -> Result<Option<AskRequest>, ProductError> {
        let stats = self.compute_ask_scope(&scope);
        self.begin_ask_inner(scope, question, now, stats, None, AskRetrieval::Rebuild)
    }

    /// Prepares an Ask using pre-ranked search hits and header-computed corpus stats,
    /// allowing callers to hydrate only the records referenced by `hits`.
    pub fn begin_ask_with_hits(
        &mut self,
        scope: SearchScope,
        question: &str,
        now: u64,
        stats: AskScope,
        is_record_live: impl Fn(&str) -> bool,
        hits: Vec<WorkspaceSearchHit>,
    ) -> Result<Option<AskRequest>, ProductError> {
        self.begin_ask_inner(
            scope,
            question,
            now,
            stats,
            Some(&is_record_live),
            AskRetrieval::Hits { hits, filter: None },
        )
    }

    /// Prepares a filtered Ask using pre-ranked search hits while enforcing `query.filter`
    /// on both neighbor segment expansion and follow-up source carryover.
    pub fn begin_ask_with_hits_filtered(
        &mut self,
        scope: SearchScope,
        query: &SearchQuery,
        now: u64,
        stats: AskScope,
        is_record_live: impl Fn(&str) -> bool,
        hits: Vec<WorkspaceSearchHit>,
    ) -> Result<Option<AskRequest>, ProductError> {
        self.begin_ask_inner(
            scope,
            &query.text,
            now,
            stats,
            Some(&is_record_live),
            AskRetrieval::Hits {
                hits,
                filter: (!query.filter.is_empty()).then_some(&query.filter),
            },
        )
    }

    fn compute_ask_scope(&self, scope: &SearchScope) -> AskScope {
        let selected: Vec<_> = self
            .records
            .iter()
            .filter(|(id, record)| {
                record.is_live()
                    && (matches!(scope, SearchScope::All)
                        || matches!(scope, SearchScope::Record(wanted) if *id == wanted))
            })
            .collect();
        AskScope {
            with_text: selected
                .iter()
                .filter(|(_, r)| !r.aggregate.spine.is_empty())
                .count(),
            without_text: selected
                .iter()
                .filter(|(_, r)| r.aggregate.spine.is_empty())
                .count(),
            processing: selected
                .iter()
                .filter(|(_, r)| {
                    r.aggregate.spine.is_empty()
                        && matches!(r.analysis, AnalysisState::Pending { .. })
                })
                .count(),
        }
    }

    /// Returns the follow-up expanded search query when `question` refers back to prior Ask turns
    /// within `scope`.
    #[must_use]
    pub fn followup_query(&self, scope: &SearchScope, question: &str) -> Option<String> {
        let record_id = match scope {
            SearchScope::All => None,
            SearchScope::Record(id) => Some(id.as_str()),
        };
        self.ask_session.followup_expanded_query(record_id, question)
    }

    fn begin_ask_inner(
        &mut self,
        scope: SearchScope,
        question: &str,
        now: u64,
        stats: AskScope,
        is_record_live: Option<&dyn Fn(&str) -> bool>,
        retrieval: AskRetrieval<'_>,
    ) -> Result<Option<AskRequest>, ProductError> {
        self.validate_scope(&scope)?;
        let question = nonempty(question)?;
        if self.pending_ask.is_some() || self.ask_session.in_flight {
            return Err(ProductError::Busy);
        }
        let record_id = match &scope {
            SearchScope::All => None,
            SearchScope::Record(id) => Some(id.as_str()),
        };
        let (index, mut precomputed, active_filter) = match retrieval {
            AskRetrieval::Rebuild => (Some(self.build_search_index(record_id)), None, None),
            AskRetrieval::Hits { hits, filter } => (None, Some(hits), filter),
        };
        self.ask_scope = scope.clone();
        let records = &self.records;
        let result = self.ask_session.submit_question_with_retrieval(
            &question,
            false,
            now,
            stats,
            (record_id, |line: &SourceLine| {
                let live = match is_record_live {
                    Some(check) => check(&line.source.recording_key),
                    None => records
                        .get(&line.source.recording_key)
                        .is_some_and(|record| record.is_live()),
                };
                if !live {
                    return false;
                }
                if let Some(filter) = active_filter {
                    if !filter.matches_timestamp(line.at_epoch_sec) {
                        return false;
                    }
                    if filter.normalized_speaker().is_some() {
                        let speaker_prefix = line
                            .text
                            .split_once('：')
                            .or_else(|| line.text.split_once(':'))
                            .map(|(speaker, _)| speaker);
                        if !filter.matches_speaker(speaker_prefix) {
                            return false;
                        }
                    }
                }
                true
            }),
            |question, previous| {
                AskSession::pack_ranked_sources(
                    question,
                    previous,
                    |query| {
                        let hits = if let Some(index) = index.as_ref() {
                            index.search_scoped(
                                record_id,
                                query,
                                ASK_TOP_K_LIMIT,
                                ScoringMode::default(),
                            )
                        } else {
                            precomputed.take().unwrap_or_default()
                        };
                        if hits.is_empty() && active_filter.is_none() && is_record_overview(query) {
                            if let Some((id, record)) =
                                record_id.and_then(|id| records.get_key_value(id))
                            {
                                return outline_hits(id, record);
                            }
                        }
                        hits.into_iter()
                            .map(|hit| (hit.record_id, hit.segment_id))
                            .collect()
                    },
                    |id, segment| {
                        let record = records.get(id).filter(|record| record.is_live())?;
                        let seg = record.aggregate.spine.get(segment)?;
                        if let Some(filter) = active_filter {
                            if !filter.matches_record(
                                record.aggregate.created_at_epoch_sec,
                                Some(record.mode.as_str()),
                            ) || !filter.matches_speaker(seg.speaker.as_deref())
                            {
                                return None;
                            }
                        }
                        Some(source_line(id, record, seg))
                    },
                )
            },
        );
        let request = if let AskStepOutcome::DispatchLlm(plan) = result {
            let evidence: Result<Vec<_>, _> = plan
                .candidate_sources
                .iter()
                .map(|line| {
                    let mut ev = self.resolve_live_source(&source_ref(line))?;
                    ev.quote.clone_from(&line.text);
                    Ok(ev)
                })
                .collect();
            let request = AskRequest {
                operation: self.operation(),
                scope,
                question,
                system_prompt: plan.system_prompt,
                source_text: plan.source_text,
                instruction: plan.instruction,
                evidence: evidence?,
            };
            self.pending_ask = Some(request.clone());
            Some(request)
        } else {
            None
        };
        self.changed();
        Ok(request)
    }

    /// Validates request identity and every cited source before accepting a model answer.
    pub fn complete_ask(&mut self, operation: u64, answer: &str) -> Result<(), ProductError> {
        self.finish_ask(operation, answer, false)
    }

    /// Returns clearly labeled local evidence snippets when no language-model request is made.
    pub fn complete_retrieval(&mut self, operation: u64) -> Result<(), ProductError> {
        let request = self
            .pending_ask
            .as_ref()
            .filter(|r| r.operation == operation)
            .ok_or(ProductError::StaleRequest)?;
        self.validate_request_evidence(request)?;
        let mut answer = "本地检索找到以下原话：\n".to_string();
        for (index, evidence) in request.evidence.iter().enumerate() {
            let quote = evidence.quote.replace('[', "［").replace(']', "］");
            answer.push_str(&format!("\n{quote} [S{}]\n", index + 1));
        }
        self.finish_ask(operation, &answer, true)
    }

    fn finish_ask(
        &mut self,
        operation: u64,
        answer: &str,
        notice: bool,
    ) -> Result<(), ProductError> {
        let answer = nonempty(answer)?;
        if self.last_ask_operation == Some(operation)
            && self.pending_ask.is_none()
            && self.ask_session.messages.last().is_some_and(|m| {
                m.role == AskRole::Koe && m.status == AskStatus::Done && m.text == answer
            })
        {
            return Ok(());
        }
        let request = self
            .pending_ask
            .as_ref()
            .filter(|r| r.operation == operation)
            .ok_or(ProductError::StaleRequest)?;
        self.validate_request_evidence(request)?;
        let cited = cited_labels(&answer);
        if cited.is_empty()
            || cited.iter().any(|label| {
                SegmentId::parse_citation(label)
                    .is_none_or(|id| id.ordinal() as usize > request.evidence.len())
            })
        {
            return Err(ProductError::InvalidEvidence);
        }
        let outcome = if notice {
            self.ask_session.complete_notice_answer(answer)
        } else {
            self.ask_session.complete_answer(answer)
        };
        if !matches!(outcome, AskStepOutcome::AnswerCompleted { .. }) {
            return Err(ProductError::InvalidTransition);
        }
        self.pending_ask = None;
        self.last_ask_operation = Some(operation);
        self.changed();
        Ok(())
    }

    /// Records a real request failure without substituting a fabricated answer.
    pub fn fail_ask(&mut self, operation: u64, message: &str) -> Result<(), ProductError> {
        if !self
            .pending_ask
            .as_ref()
            .is_some_and(|r| r.operation == operation)
        {
            return Err(ProductError::StaleRequest);
        }
        self.ask_session.fail_answer(Some(&nonempty(message)?));
        self.pending_ask = None;
        self.changed();
        Ok(())
    }

    pub(super) fn validate_request_evidence(
        &self,
        request: &AskRequest,
    ) -> Result<(), ProductError> {
        self.validate_scope(&request.scope)?;
        if request.evidence.is_empty() {
            return Err(ProductError::InvalidEvidence);
        }
        for evidence in &request.evidence {
            if matches!(&request.scope, SearchScope::Record(id) if id != &evidence.source.record_id)
            {
                return Err(ProductError::InvalidEvidence);
            }
            self.resolve_live_source(&evidence.source)?;
            let segment = self.records[&evidence.source.record_id]
                .aggregate
                .spine
                .get(evidence.source.segment_id)
                .ok_or(ProductError::InvalidSource)?;
            if ask_source_text(segment) != evidence.quote {
                return Err(ProductError::StaleRequest);
            }
        }
        Ok(())
    }
}

enum AskRetrieval<'a> {
    Rebuild,
    Hits {
        hits: Vec<WorkspaceSearchHit>,
        filter: Option<&'a SearchFilter>,
    },
}

pub(super) fn source_ref(line: &SourceLine) -> SourceRef {
    SourceRef {
        record_id: line.source.recording_key.clone(),
        segment_id: line.source.segment_id,
    }
}
