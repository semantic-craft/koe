use std::ops::Range;

use crate::domain::{RecordingAggregate, SegmentId, UtteranceSpine};
use crate::product::SourceRef;

/// One file in note order. Segment and input mark times are file-local.
#[derive(Clone, Copy)]
pub struct NotePart<'a> {
    /// Existing transcript and file duration, including silence.
    pub recording: &'a RecordingAggregate,
    /// Version of this recording when the note was read.
    pub record_version: u64,
    /// File origin on the original clock. Defaults to the preceding file's end.
    pub offset_ms: Option<u64>,
    /// Explicit pauses on the original clock, supplied once across the parts.
    pub pauses_ms: &'a [Range<u64>],
    /// File-local marks, including repeated actions. The owner supplies each mark once.
    pub marks_ms: &'a [u64],
    /// A missing interval or independent event separates this file from the last.
    pub break_before: bool,
}

impl<'a> NotePart<'a> {
    /// Continuous file with the recording's existing bookmarks.
    #[must_use]
    pub fn new(recording: &'a RecordingAggregate, record_version: u64) -> Self {
        Self {
            recording,
            record_version,
            offset_ms: None,
            pauses_ms: &[],
            marks_ms: &recording.bookmarks,
            break_before: false,
        }
    }

    fn aligned_marks(&self, offset: u64) -> Vec<Vec<u64>> {
        // A mark at a shared cut belongs to the later sentence; keep the file
        // endpoint too. Unaligned marks stay on the source timeline.
        let mut marks = vec![Vec::new(); self.recording.spine.len()];
        for &at in self.marks_ms {
            if let Some(seg) = self
                .recording
                .spine
                .iter()
                .rev()
                .find(|s| s.end_ms != 0 && s.start_ms <= at && at <= s.end_ms)
            {
                marks[seg.id.zero_based_index()].push(offset + at);
            }
        }
        marks
    }
}

/// Evidence for one block-local citation, including the exact untrimmed slice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoteLine {
    /// Stable file and original utterance identity.
    pub source: SourceRef,
    /// Version of the source recording.
    pub record_version: u64,
    /// Original segment revision.
    pub revision: u32,
    /// Whole utterance on the original clock, absent for untimed text.
    pub audio_ms: Option<Range<u64>>,
    /// Utterance start after excluding explicit pauses.
    pub effective_start_ms: Option<u64>,
    /// Half-open Unicode scalar range within the current source text.
    pub chars: Range<usize>,
    /// Verbatim source substring.
    pub text: String,
    /// Speaker on the source revision.
    pub speaker: Option<String>,
    /// Individual marks on the original clock.
    pub marks_ms: Vec<u64>,
}

/// One extraction request. Only the numbered spine can be cited.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NoteBlock {
    /// Local S1..Sn for the existing minutes validator.
    pub spine: UtteranceSpine,
    /// Source map in the same order as the spine.
    pub lines: Vec<NoteLine>,
    /// Unnumbered adjacent background, never an extraction target.
    pub context: Option<NoteLine>,
}

impl NoteBlock {
    /// Resolves a local citation without assuming global segment numbers.
    #[must_use]
    pub fn line(&self, id: SegmentId) -> Option<&NoteLine> {
        self.lines.get(id.zero_based_index())
    }

    /// Numbered evidence with unnumbered background and explicit human marks.
    #[must_use]
    pub fn numbered_transcript(&self) -> String {
        let speaker = |line: &NoteLine| {
            line.speaker
                .as_ref()
                .map_or_else(String::new, |s| format!("{s}: "))
        };
        let mut rows = Vec::new();
        if let Some(previous) = &self.context {
            rows.push(format!(
                "前情（仅供理解，不提取、不引用） {}{}",
                speaker(previous),
                previous.text.trim()
            ));
        }
        for (seg, line) in self.spine.iter().zip(&self.lines) {
            let mark = if line.marks_ms.is_empty() {
                ""
            } else {
                " ★ 重点标记"
            };
            rows.push(format!("[{}{mark}] {}{}", seg.id, speaker(line), seg.text));
        }
        rows.join("\n")
    }
}

/// Plans extraction in source order. Only explicit pauses stop the ten-minute clock.
/// `max_chars` budgets the new evidence per call, excluding prompt and background.
/// Returns `None` for missing timing without explicit consent or invalid input.
#[must_use]
pub fn note_blocks(
    parts: &[NotePart<'_>],
    max_chars: usize,
    explicit_request: bool,
) -> Option<Vec<NoteBlock>> {
    const WINDOW_MS: u64 = 600_000;
    let mut pauses: Vec<_> = parts.iter().flat_map(|p| p.pauses_ms).collect();
    pauses.sort_unstable_by_key(|p| p.start);
    if max_chars == 0
        || pauses.iter().any(|p| p.is_empty())
        || pauses.windows(2).any(|p| p[0].end > p[1].start)
    {
        return None;
    }
    let mut blocks: Vec<NoteBlock> = Vec::new();
    let mut end = 0;
    let mut interrupted = false;
    let mut remaining = 0;
    let mut window = None;
    for part in parts {
        let rec = part.recording;
        interrupted |= part.break_before;
        let offset = part.offset_ms.unwrap_or(end);
        end = offset.checked_add(rec.duration_ms.max(rec.spine.max_end_ms()))?;

        for (seg, mut marked) in rec.spine.iter().zip(part.aligned_marks(offset)) {
            let audio = (seg.end_ms != 0).then_some(offset + seg.start_ms..offset + seg.end_ms);
            if audio.is_none() && !explicit_request {
                return None;
            }
            let effective = audio.as_ref().map(|r| {
                let paused: u64 = pauses
                    .iter()
                    .map(|p| p.end.min(r.start).saturating_sub(p.start))
                    .sum();
                r.start - paused
            });
            let slot = effective.map(|ms| ms / WINDOW_MS);

            // Split only overlong sentences. Join blank runs to the following
            // fragment: append_segment trims them but provenance must not.
            let chars: Vec<_> = seg.text.chars().collect();
            let mut start = 0;
            while start < chars.len() {
                let first = start + chars[start..].iter().position(|c| !c.is_whitespace())?;
                let chunk_start = if first - start >= max_chars {
                    first
                } else {
                    start
                };
                let stop = chunk_start.saturating_add(max_chars).min(chars.len());
                let text: String = chars[start..stop].iter().collect();
                let size = stop - chunk_start;
                if interrupted || window != slot || size > remaining {
                    let mut block = NoteBlock::default();
                    if !interrupted && window.is_some() == slot.is_some() {
                        block.context = blocks.last().and_then(|b| b.lines.last()).cloned();
                    }
                    blocks.push(block);
                    remaining = max_chars;
                    window = slot;
                    interrupted = false;
                }
                remaining -= size;
                let block = blocks.last_mut()?;
                let (from, to) = audio.as_ref().map_or((0, 0), |r| (r.start, r.end));
                let id = block.spine.append_segment(
                    &text,
                    from,
                    to,
                    &seg.source_language,
                    &seg.provider,
                )?;
                block.spine.set_speaker(id, seg.speaker.clone());
                block.lines.push(NoteLine {
                    source: SourceRef {
                        record_id: rec.recording_id.clone(),
                        segment_id: seg.id,
                    },
                    record_version: part.record_version,
                    revision: seg.revision,
                    audio_ms: audio.clone(),
                    effective_start_ms: effective,
                    chars: start..stop,
                    text,
                    speaker: seg.speaker.clone(),
                    marks_ms: std::mem::take(&mut marked),
                });
                start = stop;
            }
        }
    }
    Some(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recording(id: &str, duration: u64, rows: &[(u64, u64, &str)]) -> RecordingAggregate {
        let mut rec = RecordingAggregate::new(id, 0, 0, duration);
        for &(start, end, text) in rows {
            assert!(rec
                .spine
                .append_segment(text, start, end, "zh", "test")
                .is_some());
        }
        rec
    }

    #[test]
    fn crossing_sentence_belongs_to_start_and_is_background_only_later() -> Result<(), &'static str>
    {
        let rec = recording(
            "r",
            601_100,
            &[(599_999, 600_050, "旧意见"), (600_000, 601_100, "修正")],
        );
        let blocks = note_blocks(&[NotePart::new(&rec, 5)], 100, false).ok_or("plan")?;
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].lines[0].audio_ms, Some(599_999..600_050));
        assert_eq!(blocks[1].context.as_ref(), blocks[0].lines.first());
        assert_eq!(blocks[1].spine.len(), 1);
        assert_eq!(
            blocks[1]
                .line(SegmentId::new(1).ok_or("id")?)
                .ok_or("line")?
                .source
                .segment_id,
            SegmentId::new(2).ok_or("id")?
        );
        assert!(blocks[1].line(SegmentId::new(2).ok_or("id")?).is_none());
        assert_eq!(blocks[1].numbered_transcript().matches("[S").count(), 1);
        Ok(())
    }

    #[test]
    fn pause_moves_only_effective_clock_and_silence_stays() -> Result<(), &'static str> {
        let rec = recording(
            "r",
            630_000,
            &[
                (1, 2, "甲"),
                (619_999, 620_000, "乙"),
                (620_000, 620_005, "丙"),
            ],
        );
        let mut part = NotePart::new(&rec, 4);
        let pause = 5_000..25_000;
        part.pauses_ms = std::slice::from_ref(&pause);
        let blocks = note_blocks(&[part], 64, false).ok_or("plan")?;
        let rows: Vec<_> = blocks.iter().flat_map(|b| &b.lines).collect();
        assert_eq!(rows[1].effective_start_ms, Some(599_999));
        assert_eq!(rows[2].audio_ms, Some(620_000..620_005));
        assert_eq!(rows[2].effective_start_ms, Some(600_000));
        assert_eq!(blocks.last().ok_or("block")?.lines.len(), 1);
        Ok(())
    }

    #[test]
    fn file_offsets_preserve_silence_and_repeated_s1_and_marks() -> Result<(), &'static str> {
        let a = recording("a", 500_000, &[(1, 20, "开头")]);
        let mut b = recording(
            "b",
            100_100,
            &[
                (1, 20, "换人"),
                (20, 100, "补充"),
                (100_000, 100_100, "收尾"),
            ],
        );
        let first = b.spine.first().ok_or("first")?.id;
        b.spine.set_speaker(first, Some("乙".into()));
        let mut second = NotePart::new(&b, 9);
        second.marks_ms = &[5, 7, 20, 100_100];
        let blocks = note_blocks(&[NotePart::new(&a, 3), second], 100, false).ok_or("plan")?;
        assert_eq!(blocks.len(), 2);
        let lines = &blocks[0].lines;
        assert_eq!(lines[0].source.segment_id, lines[1].source.segment_id);
        assert_eq!(lines[1].source.record_id, "b");
        assert_eq!((lines[1].record_version, lines[1].revision), (9, 2));
        assert_eq!(lines[1].marks_ms, [500_005, 500_007]);
        assert_eq!(lines[2].marks_ms, [500_020]);
        assert_eq!(blocks[1].lines[0].marks_ms, [600_100]);
        assert!(blocks[0]
            .numbered_transcript()
            .contains("[S2 ★ 重点标记] 乙: 换人"));
        Ok(())
    }

    #[test]
    fn unknown_time_requires_explicit_order_without_synthetic_offsets() -> Result<(), &'static str>
    {
        let rec = recording("a", 0, &[(0, 0, "原文"), (0, 0, "补充")]);
        let mut part = NotePart::new(&rec, 1);
        part.offset_ms = Some(800_000);
        part.marks_ms = &[0];
        assert!(note_blocks(&[part], 10, false).is_none());
        let blocks = note_blocks(&[part], 10, true).ok_or("legacy")?;
        let lines = &blocks[0].lines;
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["原文", "补充"]
        );
        assert!(lines.iter().all(|l| l.audio_ms.is_none()
            && l.effective_start_ms.is_none()
            && l.marks_ms.is_empty()));
        assert_eq!(blocks[0].spine.max_end_ms(), 0);
        Ok(())
    }

    #[test]
    fn range_split_round_trips_unicode_and_whitespace_without_copying_marks(
    ) -> Result<(), &'static str> {
        let text = "第一😀     第三条。A。";
        let rec = recording("r", 11, &[(1, 11, text)]);
        let mut part = NotePart::new(&rec, 3);
        part.marks_ms = &[2, 3];
        let blocks = note_blocks(&[part], 3, false).ok_or("plan")?;
        let mut next = 0;
        let mut marks = Vec::new();
        for block in blocks {
            assert!(
                block
                    .spine
                    .iter()
                    .map(|s| s.text.chars().count())
                    .sum::<usize>()
                    <= 3
            );
            for l in block.lines {
                assert_eq!(l.chars.start, next);
                assert_eq!(
                    l.text,
                    text.chars()
                        .skip(next)
                        .take(l.chars.len())
                        .collect::<String>()
                );
                assert_eq!(l.audio_ms, Some(1..11));
                marks.extend(l.marks_ms);
                next = l.chars.end;
            }
        }
        assert_eq!(next, text.chars().count());
        assert_eq!(marks, [2, 3]);
        Ok(())
    }

    #[test]
    fn interruption_even_on_empty_file_blocks_background() -> Result<(), &'static str> {
        let a = recording("a", 10, &[(1, 5, "前段")]);
        let empty = recording("gap", 0, &[]);
        let b = recording("b", 10, &[(0, 10, "后段")]);
        let mut gap = NotePart::new(&empty, 2);
        gap.break_before = true;
        let mut next = NotePart::new(&b, 3);
        next.offset_ms = Some(300_000);
        let blocks = note_blocks(&[NotePart::new(&a, 1), gap, next], 100, false).ok_or("plan")?;
        assert_eq!(blocks.len(), 2);
        assert!(blocks[1].context.is_none());
        assert_eq!(blocks[1].lines[0].effective_start_ms, Some(300_000));
        assert!(!blocks[1].numbered_transcript().contains("前段"));
        assert!(note_blocks(&[gap], 100, false).ok_or("empty")?.is_empty());
        Ok(())
    }

    #[test]
    fn changing_the_file_cut_keeps_original_and_effective_positions() -> Result<(), &'static str> {
        let whole = recording(
            "w",
            631_000,
            &[
                (2, 3, "甲"),
                (629_999, 630_001, "乙"),
                (630_000, 631_000, "丙"),
            ],
        );
        let a = recording("a", 100_000, &[(2, 3, "甲")]);
        let b = recording("b", 1_001, &[(0, 2, "乙"), (1, 1_001, "丙")]);
        let pause = 200_000..230_000;
        let mut one = NotePart::new(&whole, 1);
        one.pauses_ms = std::slice::from_ref(&pause);
        let mut second = NotePart::new(&b, 1);
        second.pauses_ms = one.pauses_ms;
        second.offset_ms = Some(629_999);
        let expected = note_blocks(&[one], 32, false).ok_or("whole")?;
        let split = note_blocks(&[NotePart::new(&a, 1), second], 32, false).ok_or("split")?;
        assert_eq!(split.len(), 2);
        assert_eq!(split.len(), expected.len());
        for (actual, original) in split.iter().zip(expected) {
            assert_eq!(actual.spine, original.spine);
            assert_eq!(actual.numbered_transcript(), original.numbered_transcript());
        }
        assert_eq!(split[1].lines[0].effective_start_ms, Some(600_000));
        Ok(())
    }
}
