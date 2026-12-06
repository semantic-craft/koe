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
        let first = windows.partition_point(|w| w.1 <= s.start_ms);
        windows.get(first).is_none_or(|w| w.0 >= s.end_ms)
    });
}
