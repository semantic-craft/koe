use crate::command::Page;
use crate::KoeRuntime;
use koe_client_base::atomic_fs::{read_regular_file_nofollow, write_atomic_private};
use koe_client_services::recording_assets;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const SAVE_INTERVAL_MS: u64 = 5_000;
const MAX_MARK_BYTES: usize = 4096;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResumeListening<'a> {
    record_id: &'a str,
    title: &'a str,
    position_ms: u64,
    duration_ms: u64,
}

// The same record can get a different original after a Bean download. Prefer
// the retained Opus source over its disposable WAV preview when both exist.
#[derive(Serialize, Deserialize, PartialEq)]
struct MediaIdentity {
    opus: bool,
    modified: SystemTime,
    bytes: u64,
    #[cfg(unix)]
    inode: u64,
}

fn identify(root: &Path, id: &str) -> Option<MediaIdentity> {
    let opus = recording_assets::opus_path(root, id).ok()?;
    let wav = recording_assets::audio_path(root, id).ok()?;
    let (meta, opus) = match opus.symlink_metadata() {
        Ok(meta) => (meta, true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            (wav.symlink_metadata().ok()?, false)
        }
        Err(_) => return None,
    };
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    Some(MediaIdentity {
        opus,
        modified: meta.modified().ok()?,
        bytes: meta.len(),
        #[cfg(unix)]
        inode: std::os::unix::fs::MetadataExt::ino(&meta),
    })
}

#[derive(Serialize, Deserialize)]
struct Mark {
    record_id: String,
    lane: String,
    asset_id: String,
    media: MediaIdentity,
    position_ms: u64,
    duration_ms: u64,
}

#[derive(Default)]
pub(crate) struct ListeningState {
    path: Option<PathBuf>,
    mark: Option<Mark>,
    request: Option<u64>,
    saved_ms: Option<u64>,
}

impl ListeningState {
    pub(crate) fn open(root: &Path) -> Self {
        let path = root.join("listening-position.json");
        let mark = read_regular_file_nofollow(&path, MAX_MARK_BYTES)
            .ok()
            .and_then(|bytes| {
                serde_json::from_slice::<Option<Mark>>(&bytes)
                    .ok()
                    .flatten()
            });
        Self {
            path: Some(path),
            saved_ms: mark.as_ref().map(|m| m.position_ms),
            mark,
            request: None,
        }
    }

    pub(crate) fn flush(&mut self) {
        let position = self.mark.as_ref().map(|m| m.position_ms);
        if self.saved_ms == position {
            return;
        }
        let Some(path) = &self.path else { return };
        if let Ok(bytes) = serde_json::to_vec(&self.mark) {
            if write_atomic_private(path, &bytes).is_ok() {
                self.saved_ms = position;
            }
        }
    }
}

impl Drop for ListeningState {
    fn drop(&mut self) {
        self.flush();
    }
}

impl KoeRuntime {
    fn listening_mark(&self, id: &str, position_ms: u64, duration_ms: u64) -> Option<Mark> {
        let lane = self.preferred_playback_lane(id)?;
        let asset_id = lane.asset_id?;
        Some(Mark {
            record_id: id.into(),
            lane: lane.id,
            media: identify(&self.root, &asset_id)?,
            asset_id,
            position_ms,
            duration_ms,
        })
    }

    // Completing a file only completes the note at its last cut. Never skip
    // a gap, and bind the next mark to the actual original before persisting.
    fn mark_after_cut(&self, id: &str) -> Option<Mark> {
        let note = self.store.voice_note_for_record(id)?;
        let part = note.members.iter().find(|m| m.record_id == id)?;
        let next = note.member_at_ms(part.end_ms)?;
        if next.start_ms != part.end_ms || next.record_id == id {
            return None;
        }
        let duration = self.store.record_header(&next.record_id)?.duration_ms();
        self.listening_mark(&next.record_id, next.file_offset_ms, duration)
    }

    pub(crate) fn remember_listening(&mut self, id: &str, position: u64, playing: bool) -> bool {
        let playback = &self.selection.playback;
        if !playback.playing || self.listening.path.is_none() {
            return false;
        }
        let Some(header) = self.store.record_header(id) else {
            return false;
        };
        let duration = header.duration_ms();
        let advanced = position > playback.position_ms.saturating_add(1);
        let at_end =
            position >= duration || (!playing && duration - position <= (duration / 20).min(500));
        if at_end && (advanced || self.listening.request == Some(playback.request_id)) {
            let next = self.mark_after_cut(id);
            if next.is_some() {
                self.listening.saved_ms = None;
            } else if self
                .listening
                .mark
                .as_ref()
                .is_none_or(|m| self.entry_id(&m.record_id) != self.entry_id(id))
            {
                return false;
            }
            self.listening.mark = next;
            self.listening.request = None;
            self.listening.flush();
            return true;
        }
        if !playing {
            self.listening.flush();
            return self.listening.request == Some(playback.request_id);
        }
        if !advanced || at_end {
            return false;
        }
        let first = self.listening.request != Some(playback.request_id);
        if first {
            let Some(mark) = self.listening_mark(id, position, duration) else {
                return false;
            };
            self.listening.mark = Some(mark);
            self.listening.request = Some(playback.request_id);
            self.listening.saved_ms = None;
        } else if let Some(mark) = self.listening.mark.as_mut() {
            mark.position_ms = position;
        }
        let due = self
            .listening
            .saved_ms
            .is_none_or(|saved| saved.abs_diff(position) >= SAVE_INTERVAL_MS);
        if due {
            self.listening.flush();
        }
        due && self.selection.location.page == Page::Today
    }

    pub(crate) fn resume_listening_dto(&self) -> Option<ResumeListening<'_>> {
        let mark = self.listening.mark.as_ref()?;
        let header = self
            .store
            .record_header(&mark.record_id)
            .filter(|h| h.is_live())?;
        if mark.position_ms >= mark.duration_ms
            || mark.duration_ms != header.duration_ms()
            || identify(&self.root, &mark.asset_id)? != mark.media
        {
            return None;
        }
        let entry = self.entry_id(header.id());
        let (position_ms, duration_ms) =
            if let Some(note) = self.store.voice_note_for_record(header.id()) {
                let member = note.members.iter().find(|m| m.record_id == header.id())?;
                let offset = mark.position_ms.checked_sub(member.file_offset_ms)?;
                let position = member.start_ms.checked_add(offset)?;
                if position >= member.end_ms {
                    return None;
                }
                (position, note.source_duration_ms)
            } else {
                (mark.position_ms, mark.duration_ms)
            };
        (position_ms > 0).then_some(ResumeListening {
            title: self.store.record_header(entry)?.title(),
            record_id: header.id(),
            position_ms,
            duration_ms,
        })
    }

    pub(crate) fn resume_listening(&mut self, id: &str) -> Result<(), String> {
        let unavailable = "续听位置已失效，请重新选择录音";
        let mark = self
            .listening
            .mark
            .as_ref()
            .filter(|m| m.record_id == id)
            .ok_or(unavailable)?;
        self.resume_listening_dto().ok_or(unavailable)?;
        let record = self.store.record(id).ok_or(unavailable)?;
        let lane = self
            .playback_lanes(&record)
            .into_iter()
            .find(|l| {
                l.id == mark.lane && l.available && l.asset_id.as_ref() == Some(&mark.asset_id)
            })
            .ok_or(unavailable)?;
        let position = mark.position_ms;
        if lane.wav_path.is_none() {
            let asset_id = mark.asset_id.clone();
            self.ensure_opus_preview(&asset_id)?;
        }
        self.open_record(id, None)?;
        self.select_playback_lane(lane.id)?;
        self.selection.playback.missing_source_time = false;
        self.selection.playback.position_ms = position;
        self.set_playback(true)
    }
}
