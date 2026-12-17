use koe_client_providers::TranscriptSegment;
use koe_engine::dji::align::TrackEnergy;
use std::collections::VecDeque;

pub(crate) const MIC_SPEAKER_LABEL: &str = "我";
pub(crate) const SYSTEM_SPEAKER_LABEL: &str = "对方";
const LIVE_BLEED_WINDOW_MS: u64 = 120_000;
const LIVE_BLEED_PRUNE_SLOP_MS: u64 = 10_000;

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

    pub(crate) fn empty(speaker: &str, offset_ms: u64) -> Self {
        Self {
            speaker: speaker.to_owned(),
            energy: TrackEnergy::new(offset_ms),
        }
    }

    pub(crate) fn append_file_window(&mut self, pcm: &[u8]) {
        self.energy.append_pcm16(pcm);
    }

    pub(crate) fn append_aligned_pcm16(&mut self, offset_ms: u64, pcm: &[u8]) {
        self.energy.advance_to_ms(offset_ms, LIVE_BLEED_WINDOW_MS);
        self.energy.append_pcm16(pcm);
        let retained = self.energy.retained_ms() as u64;
        if retained > LIVE_BLEED_WINDOW_MS.saturating_add(LIVE_BLEED_PRUNE_SLOP_MS) {
            let cutoff = self.energy.end_ms().saturating_sub(LIVE_BLEED_WINDOW_MS);
            self.energy.trim_before_ms(cutoff);
        }
    }

    pub(crate) fn is_dominated_by(&self, peer: &Self, start_ms: u64, end_ms: u64) -> bool {
        self.energy.dominated_by(&peer.energy, start_ms, end_ms)
    }

    pub(crate) fn window_energy(&self, start_ms: u64, end_ms: u64) -> Option<f64> {
        self.energy.window_energy(start_ms, end_ms)
    }

    #[cfg(test)]
    fn retained_ms(&self) -> usize {
        self.energy.retained_ms()
    }
}

pub(crate) struct LiveDualLaneBleed {
    mic_energy: Option<SpeakerEnergy>,
    system_energy: Option<SpeakerEnergy>,
    recent_finals: VecDeque<(TranscriptSegment, Vec<char>)>,
}

impl LiveDualLaneBleed {
    pub(crate) fn new() -> Self {
        Self {
            mic_energy: None,
            system_energy: None,
            recent_finals: VecDeque::new(),
        }
    }

    fn append_track(
        slot: &mut Option<SpeakerEnergy>,
        label: &str,
        offset_ms: u64,
        pcm: &[u8],
    ) {
        if pcm.is_empty() {
            return;
        }
        let energy = slot.get_or_insert_with(|| SpeakerEnergy::empty(label, offset_ms));
        energy.append_aligned_pcm16(offset_ms, pcm);
    }

    pub(crate) fn append_lane_pcm(&mut self, lane: &str, offset_ms: u64, pcm: &[u8]) {
        match lane {
            "microphone" => Self::append_track(&mut self.mic_energy, MIC_SPEAKER_LABEL, offset_ms, pcm),
            "system" => Self::append_track(&mut self.system_energy, SYSTEM_SPEAKER_LABEL, offset_ms, pcm),
            _ => {}
        }
    }

    pub(crate) fn should_suppress(&mut self, segment: &TranscriptSegment) -> bool {
        let (own, peer) = match segment.speaker.as_deref() {
            Some(MIC_SPEAKER_LABEL) => (self.mic_energy.as_ref(), self.system_energy.as_ref()),
            Some(SYSTEM_SPEAKER_LABEL) => (self.system_energy.as_ref(), self.mic_energy.as_ref()),
            _ => return false,
        };
        if let (Some(own), Some(peer)) = (own, peer) {
            if own.is_dominated_by(peer, segment.start_ms, segment.end_ms) {
                return true;
            }
        }
        let norm = normalized_alnum_chars(&segment.text);
        const EDGE_TOLERANCE_MS: u64 = 500;
        for (prev, prev_norm) in &self.recent_finals {
            if prev.speaker == segment.speaker {
                continue;
            }
            if prev.start_ms.abs_diff(segment.start_ms) > EDGE_TOLERANCE_MS
                || prev.end_ms.abs_diff(segment.end_ms) > EDGE_TOLERANCE_MS
            {
                continue;
            }
            let ov_start = prev.start_ms.max(segment.start_ms);
            let ov_end = prev.end_ms.min(segment.end_ms);
            let min_dur = prev
                .end_ms
                .saturating_sub(prev.start_ms)
                .min(segment.end_ms.saturating_sub(segment.start_ms));
            if ov_end <= ov_start || (ov_end - ov_start) < min_dur.div_ceil(2) {
                continue;
            }
            if !near_identical_text(prev_norm, &norm) {
                continue;
            }
            let e_own = own
                .and_then(|track| track.window_energy(ov_start, ov_end))
                .unwrap_or(0.0);
            let e_peer = peer
                .and_then(|track| track.window_energy(ov_start, ov_end))
                .unwrap_or(0.0);
            if e_peer >= e_own {
                return true;
            }
        }
        if self.recent_finals.len() >= 32 {
            self.recent_finals.pop_front();
        }
        self.recent_finals.push_back((segment.clone(), norm));
        false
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
    dedup_identical_overlap(a, b, segments);
}

fn normalized_alnum_chars(text: &str) -> Vec<char> {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn near_identical_text(lhs: &[char], rhs: &[char]) -> bool {
    const MIN_LEN: usize = 4;
    if lhs.len().min(rhs.len()) < MIN_LEN {
        return false;
    }
    if lhs == rhs {
        return true;
    }
    let lhs_bigrams = lhs.len().saturating_sub(1);
    let rhs_bigrams = rhs.len().saturating_sub(1);
    let total = lhs_bigrams + rhs_bigrams;
    if total == 0 {
        return false;
    }
    let mut rhs_counts = std::collections::BTreeMap::<(char, char), usize>::new();
    for pair in rhs.windows(2) {
        *rhs_counts.entry((pair[0], pair[1])).or_insert(0) += 1;
    }
    let mut matches = 0usize;
    for pair in lhs.windows(2) {
        if let Some(count) = rhs_counts.get_mut(&(pair[0], pair[1])) {
            if *count > 0 {
                *count -= 1;
                matches += 1;
            }
        }
    }
    matches.saturating_mul(200) >= total.saturating_mul(85)
}

fn dedup_identical_overlap(
    primary: &SpeakerEnergy,
    secondary: &SpeakerEnergy,
    segments: &mut Vec<TranscriptSegment>,
) {
    const EDGE_TOLERANCE_MS: u64 = 500;
    let norms: Vec<Vec<char>> = segments
        .iter()
        .map(|s| normalized_alnum_chars(&s.text))
        .collect();
    let mut dropped = vec![false; segments.len()];
    for i in 0..segments.len() {
        if dropped[i] {
            continue;
        }
        let Some(slot_i) = speaker_slot(segments[i].speaker.as_deref(), primary, secondary) else {
            continue;
        };
        for j in (i + 1)..segments.len() {
            if dropped[j] {
                continue;
            }
            let Some(slot_j) = speaker_slot(segments[j].speaker.as_deref(), primary, secondary)
            else {
                continue;
            };
            if slot_i == slot_j {
                continue;
            }
            let si = &segments[i];
            let sj = &segments[j];
            if si.start_ms.abs_diff(sj.start_ms) > EDGE_TOLERANCE_MS
                || si.end_ms.abs_diff(sj.end_ms) > EDGE_TOLERANCE_MS
            {
                continue;
            }
            let ov_start = si.start_ms.max(sj.start_ms);
            let ov_end = si.end_ms.min(sj.end_ms);
            let min_dur = si
                .end_ms
                .saturating_sub(si.start_ms)
                .min(sj.end_ms.saturating_sub(sj.start_ms));
            if ov_end <= ov_start || (ov_end - ov_start) < min_dur.div_ceil(2) {
                continue;
            }
            if !near_identical_text(&norms[i], &norms[j]) {
                continue;
            }
            let e_primary = primary.energy.window_energy(ov_start, ov_end).unwrap_or(0.0);
            let e_secondary = secondary.energy.window_energy(ov_start, ov_end).unwrap_or(0.0);
            let keep_slot = if e_secondary > e_primary { 1 } else { 0 };
            if slot_i == keep_slot {
                dropped[j] = true;
            } else {
                dropped[i] = true;
                break;
            }
        }
    }
    let mut drop_iter = dropped.into_iter();
    segments.retain(|_| !drop_iter.next().unwrap_or(false));
}

fn speaker_slot(
    speaker: Option<&str>,
    primary: &SpeakerEnergy,
    secondary: &SpeakerEnergy,
) -> Option<usize> {
    match speaker {
        Some(label) if label == primary.speaker => Some(0),
        Some(label) if label == secondary.speaker => Some(1),
        _ => None,
    }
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

    #[test]
    fn near_identical_overlapping_sentence_with_small_rms_gap_keeps_louder_track() {
        let track = |speaker, level: i16| {
            SpeakerEnergy::new(speaker, 0, &level.to_le_bytes().repeat(16_000 * 3))
        };
        let seg = |speaker: &str, start_ms, end_ms, text: &str| TranscriptSegment {
            start_ms,
            end_ms,
            text: text.into(),
            speaker: Some(speaker.into()),
        };
        // Only ~1.9 dB difference (< 6 dB), mirroring a single speaker holding both TXs close.
        let tracks = [track("我", 3000), track("对方", 2400)];
        let mut segments = vec![
            seg("对方", 100, 1800, "放电脑声音是怎么回事？我是没有懂啊。"),
            seg("我", 130, 1800, "放电脑声音是怎么回事？我是没有懂啊。"),
            // Distinct simultaneous speech with small RMS gap must both survive.
            seg("我", 1900, 2600, "这一段我说的是完全不同的内容。"),
            seg("对方", 1920, 2620, "另一位同时在补充别的技术方案。"),
            // Very short simultaneous backchannel ("好啊") must both survive.
            seg("我", 2700, 2900, "好啊"),
            seg("对方", 2710, 2910, "好啊"),
        ];
        merge_segments(&tracks, &mut segments);
        let texts: Vec<_> = segments
            .iter()
            .map(|s| (s.speaker.as_deref().unwrap_or(""), s.text.as_str()))
            .collect();
        assert_eq!(
            texts,
            vec![
                ("我", "放电脑声音是怎么回事？我是没有懂啊。"),
                ("我", "这一段我说的是完全不同的内容。"),
                ("对方", "另一位同时在补充别的技术方案。"),
                ("我", "好啊"),
                ("对方", "好啊"),
            ]
        );
    }

    #[test]
    fn live_dual_lane_bleed_bounds_energy_history_and_tracks_late_system_offset() {
        let mut bleed = LiveDualLaneBleed::new();
        let pcm_sec = |lvl: i16| -> Vec<u8> {
            std::iter::repeat_n(lvl.to_le_bytes(), 16_000)
                .flatten()
                .collect()
        };
        let quiet = pcm_sec(1000);
        let loud = pcm_sec(9000);
        for sec in 0..160u64 {
            bleed.append_lane_pcm("microphone", sec * 1_000, &quiet);
            if sec >= 10 {
                bleed.append_lane_pcm("system", sec * 1_000, &loud);
            }
        }
        assert!(
            bleed.mic_energy.as_ref().unwrap().retained_ms()
                <= (LIVE_BLEED_WINDOW_MS + LIVE_BLEED_PRUNE_SLOP_MS) as usize
        );
        assert!(
            bleed.system_energy.as_ref().unwrap().retained_ms()
                <= (LIVE_BLEED_WINDOW_MS + LIVE_BLEED_PRUNE_SLOP_MS) as usize
        );
        let late_bleed = TranscriptSegment {
            start_ms: 158_100,
            end_ms: 158_900,
            text: "麦克风漏音".into(),
            speaker: Some(MIC_SPEAKER_LABEL.into()),
        };
        assert!(bleed.should_suppress(&late_bleed));
    }
}
