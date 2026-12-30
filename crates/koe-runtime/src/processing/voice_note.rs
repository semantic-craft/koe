//! One in-memory plan per reading. The queue owns the live RequestKey and rechecks
//! the stored checkpoint before accepting a response. A checkpoint is never a grant.

use koe_client_services::product_store::VoiceNoteRead;
use koe_engine::domain::{MeetingMinutes, RecordingAggregate};
use koe_engine::minutes::{
    encode_meeting_minutes_json, note_blocks, parse_meeting_minutes_json, MinutesValidationError,
    NoteAssembly, NoteBlock, NotePart,
};
use koe_engine::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const GAP_WARNING: &str = "录音有缺段，不推断缺失内容或前后因果。\n";
const BLOCK_CHARS: usize = 6_000;
const USER_CHARS: usize = 24_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Grant {
    Once,
    Note,
}

pub(super) enum Step {
    Request { user: String, progress: Value },
    Paused(Value),
    Complete(Box<MeetingMinutes>),
}

#[derive(Debug)]
pub(super) enum Error {
    NeedsRetry,
    Stale,
    Invalid(MinutesValidationError),
}

pub(super) struct Plan<'a> {
    rec: &'a RecordingAggregate,
    version: u64,
    blocks: Vec<NoteBlock>,
    scope: String,
    gap: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    attempt: u64,
    pending: bool,
    grant: Grant,
    drafts: Vec<String>,
    signature: String,
}

impl Progress {
    fn signature(&self, scope: &str) -> Result<String, Error> {
        let data =
            serde_json::to_vec(&(scope, self.attempt, self.pending, self.grant, &self.drafts))
                .map_err(|_| Error::Stale)?;
        Ok(sha256_hex(&data))
    }
}

impl<'a> Plan<'a> {
    /// Pass the endpoint, model and thinking mode as provider identity, never a credential.
    pub(super) fn new(
        read: &'a VoiceNoteRead,
        version: u64,
        explicit: bool,
        provider_identity: &str,
        system: &str,
    ) -> Option<Self> {
        Self::build(
            &read.aggregate,
            version,
            explicit,
            provider_identity,
            system,
            Some(read),
        )
    }

    fn build(
        rec: &'a RecordingAggregate,
        version: u64,
        explicit: bool,
        provider: &str,
        system: &str,
        read: Option<&VoiceNoteRead>,
    ) -> Option<Self> {
        let members = read.map(|r| &r.members);
        let gap = members.is_some_and(|m| {
            m.members.first().is_none_or(|f| f.start_ms != 0)
                || m.members
                    .last()
                    .is_none_or(|f| f.end_ms != m.source_duration_ms)
                || m.members
                    .windows(2)
                    .any(|pair| pair[0].end_ms != pair[1].start_ms)
        });
        let mut limit = BLOCK_CHARS;
        let blocks = loop {
            let mut blocks = note_blocks(&[NotePart::new(rec, version)], limit, explicit)?;
            if blocks.is_empty() {
                return None;
            }
            if gap {
                blocks = separate_gaps(read?, blocks)?;
            }
            if blocks
                .iter()
                .all(|b| extraction(b, gap).chars().count() <= USER_CHARS)
            {
                break blocks;
            }
            limit /= 2;
        };
        // Hash the full evidence, including the source identity behind each global S number.
        // The plan is immutable, so the ordered draft prefix also identifies the next range.
        let mut signatures = Vec::new();
        for block in &blocks {
            let mut lines = Vec::new();
            for line in block.context.iter().chain(&block.lines) {
                let id = line.source.segment_id;
                let origin = match read {
                    Some(r) => {
                        let s = r.source(id)?;
                        Some((
                            &s.source.record_id,
                            s.source.segment_id.ordinal(),
                            s.content_revision,
                            s.revision,
                        ))
                    }
                    None => None,
                };
                lines.push((
                    origin,
                    id.ordinal(),
                    line.revision,
                    &line.audio_ms,
                    &line.chars,
                    &line.text,
                    &line.speaker,
                    &line.marks_ms,
                ));
            }
            signatures.push(sha256_hex(
                &serde_json::to_vec(&(block.context.is_some(), lines)).ok()?,
            ));
        }
        let scope = sha256_hex(
            &serde_json::to_vec(&(
                "voice-note-v1",
                &rec.recording_id,
                rec.duration_ms,
                &rec.bookmarks,
                members,
                version,
                provider,
                system,
                signatures,
            ))
            .ok()?,
        );
        Some(Self {
            rec,
            version,
            blocks,
            scope,
            gap,
        })
    }

    fn restore(&self, saved: &Value) -> Result<Progress, Error> {
        let p: Progress = serde_json::from_value(saved.clone()).map_err(|_| Error::Stale)?;
        if p.drafts.len() > self.blocks.len() || p.signature != p.signature(&self.scope)? {
            return Err(Error::Stale);
        }
        Ok(p)
    }

    /// Only a newly authorized retry may resume a checkpoint, including after restart.
    pub(super) fn start(
        &self,
        saved: Option<&Value>,
        grant: Grant,
        retry: bool,
    ) -> Result<Step, Error> {
        if saved.is_some() && !retry {
            return Err(Error::NeedsRetry);
        }
        let mut p = saved
            .and_then(|s| self.restore(s).ok())
            .unwrap_or(Progress {
                attempt: 0,
                pending: false,
                grant,
                drafts: Vec::new(),
                signature: String::new(),
            });
        p.grant = grant;
        self.next(p, true)
    }

    pub(super) fn accept(&self, saved: &Value, grant: Grant, raw: &str) -> Result<Step, Error> {
        let mut p = self.restore(saved)?;
        if !p.pending || p.grant != grant {
            return Err(Error::Stale);
        }
        if self.blocks.len() == 1 {
            return parse_meeting_minutes_json(raw, &self.rec.spine)
                .map(|m| Step::Complete(Box::new(m)))
                .map_err(Error::Invalid);
        }
        let Some(block) = self.blocks.get(p.drafts.len()) else {
            return Ok(Step::Complete(Box::new(
                self.assembly(&p)?.finish(Some(raw)),
            )));
        };
        let draft = parse_meeting_minutes_json(raw, &block.spine).map_err(Error::Invalid)?;
        p.drafts.push(encode_meeting_minutes_json(&draft));
        self.next(p, grant == Grant::Note)
    }

    pub(super) fn retry_invalid(&self, saved: &Value) -> Result<Step, Error> {
        let p = self.restore(saved)?;
        if !p.pending || p.grant != Grant::Note || p.drafts.len() >= self.blocks.len() {
            return Err(Error::NeedsRetry);
        }
        self.next(p, true)
    }

    /// Known failure of the final edit only. Unknown outcomes still wait for a retry.
    pub(super) fn fallback(&self, saved: &Value) -> Option<MeetingMinutes> {
        let p = self.restore(saved).ok()?;
        if !p.pending {
            return None;
        }
        Some(self.assembly(&p).ok()?.finish(None))
    }

    fn assembly(&self, p: &Progress) -> Result<NoteAssembly<'a>, Error> {
        if p.drafts.len() != self.blocks.len() {
            return Err(Error::Stale);
        }
        let drafts = p
            .drafts
            .iter()
            .zip(&self.blocks)
            .map(|(raw, b)| parse_meeting_minutes_json(raw, &b.spine).map_err(Error::Invalid))
            .collect::<Result<Vec<_>, _>>()?;
        NoteAssembly::new(self.rec, self.version, &self.blocks, &drafts).ok_or(Error::Stale)
    }

    fn next(&self, mut p: Progress, authorized: bool) -> Result<Step, Error> {
        let user = if let Some(block) = self.blocks.get(p.drafts.len()) {
            extraction(block, self.gap)
        } else {
            let edit = self.assembly(&p)?;
            let warning = if self.gap { GAP_WARNING } else { "" };
            let Some(user) = edit.prompt(USER_CHARS - warning.chars().count()) else {
                return Ok(Step::Complete(Box::new(edit.finish(None))));
            };
            format!("{warning}{user}")
        };
        p.pending = authorized;
        if authorized {
            p.attempt = p.attempt.checked_add(1).ok_or(Error::Stale)?;
        }
        p.signature = p.signature(&self.scope)?;
        let progress = serde_json::to_value(p).map_err(|_| Error::Stale)?;
        Ok(if authorized {
            Step::Request { user, progress }
        } else {
            Step::Paused(progress)
        })
    }
}

fn extraction(block: &NoteBlock, gap: bool) -> String {
    let warning = if gap { GAP_WARNING } else { "" };
    format!("{warning}带编号原话：\n{}", block.numbered_transcript())
}

// A missing file separates evidence even within one ten-minute window. Keep the
// original global line IDs for assembly and restart only the local citation spine.
fn separate_gaps(read: &VoiceNoteRead, blocks: Vec<NoteBlock>) -> Option<Vec<NoteBlock>> {
    let mut group = 0;
    let mut end = 0;
    let mut groups = std::collections::BTreeMap::new();
    for member in &read.members.members {
        if end != member.start_ms {
            group += 1;
        }
        groups.insert(&member.record_id, group);
        end = member.end_ms;
    }
    let mut out = Vec::new();
    let mut previous = None;
    for block in blocks {
        let mut part = NoteBlock::default();
        for (segment, line) in block.spine.iter().zip(block.lines) {
            let source = read.source(line.source.segment_id)?;
            let current = *groups.get(&source.source.record_id)?;
            if previous != Some(current) {
                if !part.lines.is_empty() {
                    out.push(std::mem::take(&mut part));
                }
            } else if part.lines.is_empty() {
                part.context.clone_from(&block.context);
            }
            let id = part.spine.append_segment(
                &segment.text,
                segment.start_ms,
                segment.end_ms,
                &segment.source_language,
                &segment.provider,
            )?;
            part.spine.set_speaker(id, segment.speaker.clone());
            part.lines.push(line);
            previous = Some(current);
        }
        out.push(part);
    }
    Some(out)
}

#[cfg(test)]
mod tests;
