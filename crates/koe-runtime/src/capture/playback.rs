use crate::KoeRuntime;
use koe_client_services::recording_assets;
use koe_engine::product::{CaptureLaneRecord, ProductRecord};
use serde_json::{json, Value};
use std::path::PathBuf;

struct PlaybackLane<'a> {
    id: &'a str,
    asset_id: Option<&'a str>,
    wav_path: Option<PathBuf>,
    available: bool,
    capture: Option<&'a CaptureLaneRecord>,
}

impl KoeRuntime {
    fn playback_lanes<'a>(&self, record: &'a ProductRecord) -> Vec<PlaybackLane<'a>> {
        let wav_path = |id: &str| {
            recording_assets::audio_path(&self.root, id)
                .ok()
                .filter(|p| p.is_file())
        };
        let has_opus = |id: &str| {
            recording_assets::opus_path(&self.root, id)
                .ok()
                .is_some_and(|p| p.is_file())
        };
        if record.capture_lanes.is_empty() {
            let asset_id = record.aggregate.recording_id.as_str();
            let wav = wav_path(asset_id);
            let available = wav.is_some() || has_opus(asset_id);
            vec![PlaybackLane {
                id: "original",
                asset_id: Some(asset_id),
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
                        id: &l.lane,
                        asset_id,
                        wav_path: wav,
                        available,
                        capture: Some(l),
                    }
                })
                .collect()
        }
    }

    fn selected_playback_lane(&self) -> Option<PlaybackLane<'_>> {
        let record = self
            .store
            .record(self.selection.playback.record.as_deref()?)
            .filter(|r| r.is_live())?;
        let lanes = self.playback_lanes(record);
        let index = lanes
            .iter()
            .position(|l| {
                Some(l.id) == self.selection.playback.lane.as_deref() && l.available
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
                .playback_lanes(record)
                .into_iter()
                .find(|l| l.id == lane && l.available);
            match found {
                Some(l) => (
                    true,
                    l.wav_path
                        .is_none()
                        .then(|| l.asset_id.map(str::to_owned))
                        .flatten(),
                ),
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
            .playback_lanes(record)
            .iter()
            .any(|l| l.id == lane && l.wav_path.is_some())
        {
            return Err("该音源没有可播放的音频".into());
        }
        self.selection.playback.lane = Some(lane);
        self.selection.playback.request_id = self.selection.playback.request_id.saturating_add(1);
        Ok(())
    }

    pub(crate) fn seek_playback(&mut self, position_ms: u64) -> Result<(), String> {
        let id = self
            .selection
            .location
            .record
            .clone()
            .ok_or("先选择一条录音")?;
        let record = self.store.record(&id).ok_or("录音不存在")?;
        record.ensure_live().map_err(|e| e.to_string())?;
        let duration = record.aggregate.duration_ms;
        self.selection.playback.record = Some(id.clone());
        self.selection.playback.position_ms = position_ms.min(duration);
        self.selection.playback.request_id = self.selection.playback.request_id.saturating_add(1);
        let _ = self.ensure_opus_preview(&id);
        Ok(())
    }

    pub(crate) fn set_playback(&mut self, playing: bool) -> Result<(), String> {
        if let Some(id) = self.selection.playback.record.as_deref() {
            if let Some(record) = self.store.record(id) {
                record.ensure_live().map_err(|e| e.to_string())?;
            }
        }
        if playing {
            let asset_to_materialize = self.selected_playback_lane().and_then(|l| {
                l.wav_path
                    .is_none()
                    .then(|| l.asset_id.map(str::to_owned))
                    .flatten()
            });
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
        let record = self.store.record(record_id).filter(|r| r.is_live())?;
        Some(position_ms.min(record.aggregate.duration_ms))
    }

    pub(crate) fn playback_json(&self) -> Value {
        let playback = &self.selection.playback;
        let record = playback
            .record
            .as_deref()
            .and_then(|id| self.store.record(id))
            .filter(|r| r.is_live());
        let lanes: Vec<_> = record
            .map(|r| self.playback_lanes(r))
            .unwrap_or_default()
            .iter()
            .map(|l| {
                json!({
                    "id":l.id,"available":l.available,
                    "interruption":l.capture.and_then(|l|l.interruption.as_deref())
                })
            })
            .collect();
        let selected = self.selected_playback_lane();
        let asset = selected.as_ref().and_then(|l| {
            let audio_path = l.wav_path.as_ref()?;
            let duration_ns = record.map_or(0, |r| r.capture_lanes.iter().filter_map(|l| l.timeline.last()?.end_ns(l.sample_rate?))
                .max().unwrap_or(0).max(r.aggregate.duration_ms.saturating_mul(1_000_000)));
            let segments: Vec<_> = l.capture.map(|l| l.timeline.iter().map(|s| json!({
                "sourceStartSample":s.sample_offset,"sampleCount":s.sample_count,"timelineStartNs":s.start_ns
            })).collect()).unwrap_or_default();
            Some(json!({"audioPath":audio_path.to_string_lossy(),"sampleRate":l.capture.and_then(|l|l.sample_rate),"durationNs":duration_ns,"segments":segments}))
        });
        json!({"recordId":record.map(|r| &r.aggregate.recording_id),"requestId":playback.request_id,"lane":selected.map(|l|l.id),
            "positionMs":playback.position_ms,"isPlaying":playback.playing,"lanes":lanes,"asset":asset})
    }
}
