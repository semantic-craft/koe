mod listening;
pub(crate) use listening::{ListeningState, ResumeListening};

use crate::KoeRuntime;
use koe_client_services::recording_assets;
use koe_engine::product::{CaptureLaneRecord, ProductRecord};
use koe_engine::waveform::{extract_wav_waveform, DEFAULT_WAVEFORM_BUCKETS};
use serde::Serialize;
use std::collections::VecDeque;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

const WAVEFORM_CACHE_CAPACITY: usize = 16;

type WaveformCacheKey = (PathBuf, u64, Option<SystemTime>);
type WaveformCache = Mutex<VecDeque<(WaveformCacheKey, Vec<u8>)>>;

fn waveform_peaks_disabled() -> bool {
    std::env::var_os("KOE_NO_WAVEFORM_PEAKS").is_some_and(|v| v == "1")
}

fn load_waveform_peaks(path: &Path) -> Vec<u8> {
    load_waveform_peaks_with_disabled(path, waveform_peaks_disabled())
}

fn load_waveform_peaks_with_disabled(path: &Path, disabled: bool) -> Vec<u8> {
    if disabled {
        return Vec::new();
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Vec::new();
    };
    if !meta.file_type().is_file() {
        return Vec::new();
    }
    let key: WaveformCacheKey = (path.to_path_buf(), meta.len(), meta.modified().ok());
    static CACHE: OnceLock<WaveformCache> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(VecDeque::with_capacity(WAVEFORM_CACHE_CAPACITY)));
    if let Ok(guard) = cache.lock() {
        if let Some((_, peaks)) = guard.iter().find(|(k, _)| *k == key) {
            return peaks.clone();
        }
    }
    let peaks = File::open(path)
        .and_then(|mut file| extract_wav_waveform(&mut file, DEFAULT_WAVEFORM_BUCKETS))
        .map(|summary| summary.peaks)
        .unwrap_or_default();
    if let Ok(mut guard) = cache.lock() {
        if let Some(pos) = guard.iter().position(|(k, _)| k.0 == key.0) {
            guard.remove(pos);
        }
        if guard.len() >= WAVEFORM_CACHE_CAPACITY {
            guard.pop_front();
        }
        guard.push_back((key, peaks.clone()));
    }
    peaks
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PlaybackLaneDto {
    id: String,
    available: bool,
    interruption: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PlaybackSegmentDto {
    source_start_sample: u64,
    sample_count: u64,
    timeline_start_ns: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PlaybackAssetDto {
    audio_path: String,
    sample_rate: Option<u32>,
    duration_ns: u64,
    segments: Vec<PlaybackSegmentDto>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    waveform_peaks: Vec<u8>,
}

pub(crate) fn normalize_playback_rate(rate: f32) -> f32 {
    if !rate.is_finite() || rate <= 1.125 {
        1.0
    } else if rate <= 1.375 {
        1.25
    } else if rate <= 1.75 {
        1.5
    } else {
        2.0
    }
}

fn waveform_timeline_is_contiguous(
    segments: &[PlaybackSegmentDto],
    sample_rate: Option<u32>,
    duration_ns: u64,
) -> bool {
    if segments.is_empty() {
        return true;
    }
    if segments.len() != 1 {
        return false;
    }
    let seg = &segments[0];
    if seg.source_start_sample != 0 || seg.timeline_start_ns != 0 {
        return false;
    }
    let Some(sr) = sample_rate.filter(|&r| r > 0) else {
        return false;
    };
    let seg_ns = u128::from(seg.sample_count).saturating_mul(1_000_000_000) / u128::from(sr);
    seg_ns.abs_diff(u128::from(duration_ns)) <= 50_000_000
}

fn is_default_playback_rate(rate: &f32) -> bool {
    (*rate - 1.0).abs() < f32::EPSILON
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlaybackSnapshotDto {
    record_id: Option<String>,
    request_id: u64,
    lane: Option<String>,
    position_ms: u64,
    is_playing: bool,
    #[serde(skip_serializing_if = "is_default_playback_rate")]
    rate: f32,
    lanes: Vec<PlaybackLaneDto>,
    asset: Option<PlaybackAssetDto>,
}

struct PlaybackLane {
    id: String,
    asset_id: Option<String>,
    wav_path: Option<PathBuf>,
    available: bool,
    capture: Option<CaptureLaneRecord>,
}

impl KoeRuntime {
    fn playback_lanes(&self, record: &ProductRecord) -> Vec<PlaybackLane> {
        let present = |path: &PathBuf| {
            path.symlink_metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
        };
        let wav_path = |id: &str| {
            recording_assets::audio_path(&self.root, id)
                .ok()
                .filter(present)
        };
        let has_opus = |id: &str| {
            recording_assets::opus_path(&self.root, id)
                .ok()
                .as_ref()
                .is_some_and(present)
        };
        if record.capture_lanes.is_empty() {
            let asset_id = record.aggregate.recording_id.as_str();
            let wav = wav_path(asset_id);
            let available = wav.is_some() || has_opus(asset_id);
            vec![PlaybackLane {
                id: "original".to_owned(),
                asset_id: Some(asset_id.to_owned()),
                wav_path: wav,
                available,
                capture: None,
            }]
        } else {
            record
                .capture_lanes
                .iter()
                .map(|l| {
                    let asset_id = l.asset_id.as_deref();
                    let wav = asset_id.and_then(wav_path);
                    let available = wav.is_some() || asset_id.is_some_and(has_opus);
                    PlaybackLane {
                        id: l.lane.clone(),
                        asset_id: l.asset_id.clone(),
                        wav_path: wav,
                        available,
                        capture: Some(l.clone()),
                    }
                })
                .collect()
        }
    }

    /// Includes Opus that can be decoded on demand, without materializing it for a snapshot.
    pub(crate) fn has_playback_audio(&self, id: &str) -> bool {
        self.preferred_playback_lane(id).is_some()
    }

    fn selected_playback_lane(&self) -> Option<PlaybackLane> {
        self.preferred_playback_lane(self.selection.playback.record.as_deref()?)
    }

    fn preferred_playback_lane(&self, id: &str) -> Option<PlaybackLane> {
        let record = self.store.record(id).filter(|r| r.is_live())?;
        let lanes = self.playback_lanes(&record);
        let index = lanes
            .iter()
            .position(|l| {
                Some(l.id.as_str()) == self.selection.playback.lane.as_deref() && l.available
            })
            .or_else(|| lanes.iter().position(|l| l.available))?;
        lanes.into_iter().nth(index)
    }

    pub(crate) fn select_playback_lane(&mut self, lane: String) -> Result<(), String> {
        let record_id = self
            .selection
            .playback
            .record
            .clone()
            .ok_or("先选择一条录音")?;
        let (found_available, asset_to_materialize) = {
            let record = self.store.record(&record_id).ok_or("录音不存在")?;
            record.ensure_live().map_err(|e| e.to_string())?;
            let found = self
                .playback_lanes(&record)
                .into_iter()
                .find(|l| l.id == lane && l.available);
            match found {
                Some(l) => (true, l.wav_path.is_none().then_some(l.asset_id).flatten()),
                None => (false, None),
            }
        };
        if !found_available {
            return Err("该音源没有可播放的音频".into());
        }
        if let Some(asset_id) = asset_to_materialize {
            self.ensure_opus_preview(&asset_id)?;
        }
        let record = self.store.record(&record_id).ok_or("录音不存在")?;
        if !self
            .playback_lanes(&record)
            .iter()
            .any(|l| l.id == lane && l.wav_path.is_some())
        {
            return Err("该音源没有可播放的音频".into());
        }
        self.selection.playback.lane = Some(lane);
        self.selection.playback.request_id = self.selection.playback.request_id.saturating_add(1);
        Ok(())
    }

    /// A sentence is identified by its physical record and local S number. Only
    /// the reading uses the whole note's S number. Never seek on the note clock.
    pub(crate) fn open_source(
        &mut self,
        source: koe_engine::product::SourceRef,
        input_version: Option<u64>,
        mark_ms: Option<u64>,
        detail_id: Option<String>,
    ) -> Result<(), String> {
        use crate::command::{Location, Page};

        let id = &source.record_id;
        self.store.resolve_live_source(&source).map_err(|e| e.to_string())?;
        let record = self.store.record(id).ok_or("录音不存在")?;
        let stale = "原文已变化，请刷新后重试";
        let entry = self.store.voice_note_entry_id(id);
        if detail_id.as_deref().is_some_and(|detail| {
            entry.is_none() || self.store.voice_note_entry_id(detail) != entry
        }) {
            return Err(stale.into());
        }
        if let Some(version) = input_version {
            let current = match entry {
                Some(key) => self.store.voice_note_input_version(key).map_err(|e| e.to_string())?,
                None => Some(record.content_revision),
            };
            if current != Some(version) {
                return Err(stale.into());
            }
        }
        let read = match entry {
            Some(key) => Some(self.store.voice_note_read(key).map_err(|e| e.to_string())?.ok_or(stale)?),
            None => None,
        };
        let (aggregate, focus, marks) = match &read {
            Some(note) => (
                &note.aggregate,
                note.segment_id(&source).ok_or(stale)?,
                &note.members.marks_ms,
            ),
            None => (&record.aggregate, source.segment_id, &record.aggregate.bookmarks),
        };
        let line = aggregate.spine.get(focus).ok_or(stale)?;
        let position = if let Some(ms) = mark_ms {
            if !marks.contains(&ms)
                || ms < line.start_ms
                || ms >= line.end_ms
            {
                return Err("该标记不属于这句原文".into());
            }
            Some(ms)
        } else {
            (line.start_ms < line.end_ms).then_some(line.start_ms)
        };
        let position = match (&read, position) {
            (Some(note), Some(ms)) => {
                let (file, offset) = note.file_position(ms).ok_or(stale)?;
                if file != id {
                    return Err(stale.into());
                }
                Some(offset)
            }
            _ => position,
        };

        // Even jumping to another mark in the same sentence cancels the
        // previous native player request. Decode only on explicit playback.
        let current = &self.selection.location;
        let detail = detail_id.as_ref().unwrap_or(id);
        // A citation can move between files without opening another reading.
        // A jump back to the entry file omits detailId.
        let replace_focus = input_version.is_some()
            && current.record.as_ref() == Some(detail)
            && current.segment.is_some()
            && (detail_id.is_some() || self.selection.playback.record != current.record);
        let location = Location {
            page: Page::Detail,
            record: Some(detail.clone()),
            segment: Some(focus.to_string()),
        };
        if replace_focus {
            self.selection.set_location(location);
        } else {
            self.go(location);
        }
        let playback = &mut self.selection.playback;
        if playback.record.as_ref() != Some(id) {
            playback.record = Some(source.record_id);
            playback.lane = None;
        }
        playback.playing = false;
        playback.missing_source_time = position.is_none();
        playback.position_ms = position.unwrap_or_default();
        playback.request_id = playback.request_id.saturating_add(1);
        Ok(())
    }

    pub(crate) fn seek_playback(&mut self, position_ms: u64) -> Result<(), String> {
        let id = self
            .selection
            .playback
            .record
            .clone()
            .ok_or("先选择一条录音")?;
        let record = self.store.record_header(&id).ok_or("录音不存在")?;
        record.ensure_live().map_err(|e| e.to_string())?;
        let duration = record.duration_ms();
        self.selection.playback.missing_source_time = false;
        self.selection.playback.position_ms = position_ms.min(duration);
        self.selection.playback.request_id = self.selection.playback.request_id.saturating_add(1);
        let _ = self.ensure_opus_preview(&id);
        Ok(())
    }

    pub(crate) fn set_playback(&mut self, playing: bool) -> Result<(), String> {
        if let Some(id) = self.selection.playback.record.as_deref() {
            if let Some(record) = self.store.record_header(id) {
                record.ensure_live().map_err(|e| e.to_string())?;
            }
        }
        if playing {
            if self.selection.playback.missing_source_time {
                return Err("这句原文没有时间信息，无法定位回听".into());
            }
            let asset_to_materialize = self
                .selected_playback_lane()
                .and_then(|l| l.wav_path.is_none().then_some(l.asset_id).flatten());
            if let Some(asset_id) = asset_to_materialize {
                self.ensure_opus_preview(&asset_id)?;
            }
        }
        if !self
            .selected_playback_lane()
            .is_some_and(|l| l.wav_path.is_some())
        {
            return Err("这条记录没有可播放的音频".into());
        }
        self.selection.playback.playing = playing;
        self.selection.playback.request_id = self.selection.playback.request_id.saturating_add(1);
        Ok(())
    }

    pub(crate) fn set_playback_rate(&mut self, rate: f32) {
        self.selection.playback.rate = Some(normalize_playback_rate(rate));
    }

    pub(crate) fn clamped_playback_position(
        &self,
        record_id: &str,
        request_id: u64,
        position_ms: u64,
    ) -> Option<u64> {
        if self.selection.playback.record.as_deref() != Some(record_id)
            || self.selection.playback.request_id != request_id
        {
            return None;
        }
        let record = self.store.record_header(record_id).filter(|r| r.is_live())?;
        Some(position_ms.min(record.duration_ms()))
    }

    pub(crate) fn playback_dto(&self) -> PlaybackSnapshotDto {
        let playback = &self.selection.playback;
        let record = playback
            .record
            .as_deref()
            .and_then(|id| self.store.record(id))
            .filter(|r| r.is_live());
        let lanes: Vec<_> = record
            .as_deref()
            .map(|r| self.playback_lanes(r))
            .unwrap_or_default()
            .into_iter()
            .map(|l| PlaybackLaneDto {
                id: l.id,
                available: l.available,
                interruption: l.capture.and_then(|c| c.interruption),
            })
            .collect();
        let selected = self.selected_playback_lane();
        let asset = selected.as_ref().and_then(|l| {
            let audio_path = l.wav_path.as_ref()?;
            let duration_ns = record
                .as_deref()
                .map_or(0, |r| {
                    r.capture_lanes
                        .iter()
                        .filter_map(|l| l.timeline.last()?.end_ns(l.sample_rate?))
                        .max()
                        .unwrap_or(0)
                        .max(r.aggregate.duration_ms.saturating_mul(1_000_000))
                });
            let segments: Vec<_> = l
                .capture
                .as_ref()
                .map(|l| {
                    l.timeline
                        .iter()
                        .map(|s| PlaybackSegmentDto {
                            source_start_sample: s.sample_offset,
                            sample_count: s.sample_count,
                            timeline_start_ns: s.start_ns,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let sample_rate = l.capture.as_ref().and_then(|l| l.sample_rate);
            let waveform_peaks =
                if waveform_timeline_is_contiguous(&segments, sample_rate, duration_ns) {
                    load_waveform_peaks(audio_path)
                } else {
                    Vec::new()
                };
            Some(PlaybackAssetDto {
                audio_path: audio_path.to_string_lossy().into_owned(),
                sample_rate,
                duration_ns,
                segments,
                waveform_peaks,
            })
        });
        PlaybackSnapshotDto {
            record_id: record.as_deref().map(|r| r.aggregate.recording_id.clone()),
            request_id: playback.request_id,
            lane: selected.map(|l| l.id),
            position_ms: playback.position_ms,
            is_playing: playback.playing,
            rate: playback.effective_rate(),
            lanes,
            asset,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use koe_engine::wav::OpusWave;

    #[test]
    fn load_waveform_peaks_extracts_real_wav_honors_rollback_and_rejects_non_wav() {
        let dir = std::env::temp_dir().join(format!("koe-waveform-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let wav_path = dir.join("sample.wav");
        let samples: Vec<u8> = [0i16, 0, i16::MAX, i16::MIN, 4096, -4096]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let mut bytes = OpusWave::wav_header(samples.len() as u32).to_vec();
        bytes.extend_from_slice(&samples);
        assert!(std::fs::write(&wav_path, &bytes).is_ok());

        let peaks = load_waveform_peaks_with_disabled(&wav_path, false);
        assert_eq!(peaks.len(), 6);
        assert_eq!(peaks[0], 0);
        assert_eq!(peaks[2], 255);
        assert_eq!(peaks[3], 255);

        // Dynamic rollback flag returns empty peaks cleanly.
        assert!(load_waveform_peaks_with_disabled(&wav_path, true).is_empty());

        let bad_path = dir.join("not_a_wav.wav");
        assert!(std::fs::write(&bad_path, b"not-riff").is_ok());
        assert!(load_waveform_peaks_with_disabled(&bad_path, false).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn playback_rate_snaps_to_supported_steps_and_preserves_request_id() {
        assert_eq!(normalize_playback_rate(f32::NAN), 1.0);
        assert_eq!(normalize_playback_rate(-2.0), 1.0);
        assert_eq!(normalize_playback_rate(1.0), 1.0);
        assert_eq!(normalize_playback_rate(1.25), 1.25);
        assert_eq!(normalize_playback_rate(1.45), 1.5);
        assert_eq!(normalize_playback_rate(3.5), 2.0);

        let dir = std::env::temp_dir().join(format!("koe-rate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut rt = KoeRuntime::open(&dir).expect("open runtime");
        let before: serde_json::Value = serde_json::from_str(&rt.snapshot_json(100)).expect("snap");
        assert!(before["playback"].get("rate").is_none());
        let req_before = before["playback"]["requestId"].as_u64().expect("req");

        let after: serde_json::Value = serde_json::from_str(
            &rt.dispatch_json(r#"{"type":"set_playback_rate","rate":1.5}"#, 101),
        )
        .expect("dispatch");
        assert_eq!(after["playback"]["rate"], 1.5);
        assert_eq!(after["playback"]["requestId"].as_u64(), Some(req_before));

        let reset: serde_json::Value = serde_json::from_str(
            &rt.dispatch_json(r#"{"type":"set_playback_rate","rate":1.0}"#, 102),
        )
        .expect("reset");
        assert!(reset["playback"].get("rate").is_none());
        assert_eq!(reset["playback"]["requestId"].as_u64(), Some(req_before));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sparse_or_offset_segments_suppress_misaligned_source_waveform() {
        assert!(waveform_timeline_is_contiguous(&[], None, 10_000_000_000));
        let full = [PlaybackSegmentDto {
            source_start_sample: 0,
            sample_count: 16_000,
            timeline_start_ns: 0,
        }];
        assert!(waveform_timeline_is_contiguous(
            &full,
            Some(16_000),
            1_000_000_000
        ));
        let delayed = [PlaybackSegmentDto {
            source_start_sample: 0,
            sample_count: 320,
            timeline_start_ns: 50_000_000,
        }];
        assert!(!waveform_timeline_is_contiguous(
            &delayed,
            Some(16_000),
            110_000_000
        ));
        let split = [
            PlaybackSegmentDto {
                source_start_sample: 0,
                sample_count: 160,
                timeline_start_ns: 0,
            },
            PlaybackSegmentDto {
                source_start_sample: 160,
                sample_count: 160,
                timeline_start_ns: 90_000_000,
            },
        ];
        assert!(!waveform_timeline_is_contiguous(
            &split,
            Some(16_000),
            110_000_000
        ));
    }
}
