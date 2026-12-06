use koe_client_providers::TranscriptSegment;
use koe_engine::dji::align::TrackEnergy;

#[derive(Clone)]
pub(crate) struct SpeakerEnergy {
    speaker: String,
    energy: TrackEnergy,
}

impl SpeakerEnergy {
    pub(crate) fn new(speaker: &str, offset_ms: u64, pcm: &[u8]) -> Self {
        Self {
            speaker: speaker.to_owned(),
            energy: TrackEnergy::from_pcm16(pcm, offset_ms),
        }
    }
}

pub(crate) fn merge_segments(tracks: &[SpeakerEnergy], segments: &mut Vec<TranscriptSegment>) {
    segments.sort_by(|a, b| {
        (a.start_ms, a.end_ms, &a.speaker).cmp(&(b.start_ms, b.end_ms, &b.speaker))
    });
    let [a, b] = tracks else { return };
    let mut confirmed = [Vec::<(u64, u64)>::new(), Vec::new()];
    let dominated: Vec<_> = segments
        .iter()
        .map(|segment| {
            let (slot, own, peer) = match segment.speaker.as_deref() {
                Some(label) if label == a.speaker => (0, a, b),
                Some(label) if label == b.speaker => (1, b, a),
                _ => return None,
            };
            if own
                .energy
                .dominated_by(&peer.energy, segment.start_ms, segment.end_ms)
            {
                return Some(1 - slot);
            }
            let windows = &mut confirmed[slot];
            if let Some(last) = windows.last_mut().filter(|w| w.1 >= segment.start_ms) {
                last.1 = last.1.max(segment.end_ms);
            } else if segment.start_ms < segment.end_ms {
                windows.push((segment.start_ms, segment.end_ms));
            }
            None
        })
        .collect();
    // Only discard a quieter sentence if a surviving peer transcript covers
    // speech there. This preserves solo recognition and prevents mutual deletion.
    let mut candidates = dominated.into_iter();
    segments.retain(|s| {
        let Some(Some(peer)) = candidates.next() else {
            return true;
        };
        let windows = &confirmed[peer];
        // File ASR on the two microphones can disagree slightly on sentence edges.
        const EDGE_TOLERANCE_MS: u64 = 150;
        let duration = s.end_ms - s.start_ms;
        let midpoint = s.start_ms + duration / 2;
        let first = windows.partition_point(|w| w.1 <= midpoint);
        windows.get(first).is_none_or(|&(start, end)| {
            let covered = end.min(s.end_ms).saturating_sub(start.max(s.start_ms));
            covered < duration.div_ceil(2)
                || start.saturating_sub(s.start_ms) > EDGE_TOLERANCE_MS
                || s.end_ms.saturating_sub(end) > EDGE_TOLERANCE_MS
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_brief_overlap_cannot_remove_a_longer_unique_transcript() {
        let track = |speaker, level: i16| {
            SpeakerEnergy::new(speaker, 0, &level.to_le_bytes().repeat(16_000 * 2))
        };
        let sentence = |speaker: &str, start_ms, end_ms| TranscriptSegment {
            start_ms,
            end_ms,
            text: speaker.into(),
            speaker: Some(speaker.into()),
        };
        let tracks = [track("我", 4000), track("对方", 1000)];
        let mut segments = vec![sentence("我", 100, 300), sentence("对方", 299, 2000)];
        merge_segments(&tracks, &mut segments);
        assert_eq!(segments.len(), 2);
    }
}
