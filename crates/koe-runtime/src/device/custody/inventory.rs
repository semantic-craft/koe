use super::staging::DiskBeanPullStaging;
use super::SavedBeanRecording;
use koe_client_services::recording_assets;
use koe_engine::commands::is_synced_epoch_file_id;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) const HAS_OPUS: u8 = 1;
pub(super) const HAS_WAV: u8 = 2;
const FAST_LANE_MAX_DURATION_MS: u32 = 15 * 60 * 1_000;
const MAX_FAST_LANE_STREAK: u8 = 3;

pub(super) struct PullCandidate {
    pub(super) file_id: u32,
    pub(super) duration_ms: u32,
    pub(super) staged_slices: u32,
    pub(super) short_preview: bool,
}

impl PullCandidate {
    fn is_short(&self) -> bool {
        self.duration_ms < FAST_LANE_MAX_DURATION_MS
            && u64::from(self.staged_slices) * 20 < u64::from(FAST_LANE_MAX_DURATION_MS)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DirStamp {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    size: u64,
    #[cfg(unix)]
    nlink: u64,
    #[cfg(unix)]
    mtime: i64,
    #[cfg(unix)]
    mtime_nsec: i64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    #[cfg(unix)]
    mode: u32,
    #[cfg(not(unix))]
    len: u64,
    #[cfg(not(unix))]
    modified: Option<std::time::SystemTime>,
}

impl DirStamp {
    fn from_metadata(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                dev: meta.dev(),
                ino: meta.ino(),
                size: meta.size(),
                nlink: meta.nlink(),
                mtime: meta.mtime(),
                mtime_nsec: meta.mtime_nsec(),
                ctime: meta.ctime(),
                ctime_nsec: meta.ctime_nsec(),
                mode: meta.mode(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                len: meta.len(),
                modified: meta.modified().ok(),
            }
        }
    }
}

struct CachedAudioInventory {
    stamp: DirStamp,
    has_symlinks: bool,
    entries: Arc<HashMap<String, u8>>,
}

#[derive(Default)]
pub(in crate::device) struct AudioInventoryCache {
    cached: RefCell<Option<CachedAudioInventory>>,
    revision: Cell<u64>,
    staging: RefCell<Option<(PathBuf, Arc<DiskBeanPullStaging>)>>,
    #[cfg(test)]
    pub(super) fast_lane_streak: Cell<u8>,
    #[cfg(not(test))]
    fast_lane_streak: Cell<u8>,
    pending_split_saved: RefCell<VecDeque<SavedBeanRecording>>,
    #[cfg(test)]
    disable_disk_staging: Cell<bool>,
    #[cfg(test)]
    scans: Cell<usize>,
    #[cfg(test)]
    stat_checks: Cell<usize>,
}

impl AudioInventoryCache {
    pub(super) fn ensure_staging(
        &self,
        root: &Path,
        owner: &str,
    ) -> Option<Arc<DiskBeanPullStaging>> {
        #[cfg(test)]
        if self.disable_disk_staging.get() {
            self.staging.borrow_mut().take();
            return None;
        }
        if let Some((cached_root, staging)) = self.staging.borrow().as_ref() {
            if cached_root == root && staging.owner == owner {
                return Some(Arc::clone(staging));
            }
        }
        let created = Arc::new(DiskBeanPullStaging::new(root.to_path_buf(), owner));
        *self.staging.borrow_mut() = Some((root.to_path_buf(), Arc::clone(&created)));
        Some(created)
    }

    pub(super) fn queue_revisions(&self) -> (u64, u64, u8) {
        let staging_rev = self
            .staging
            .borrow()
            .as_ref()
            .map_or(0, |(_, s)| s.revision());
        (
            self.revision.get(),
            staging_rev,
            self.fast_lane_streak.get(),
        )
    }

    #[cfg(test)]
    pub(super) fn disable_disk_staging_for_test(&self) {
        self.disable_disk_staging.set(true);
    }

    pub(super) fn select_next_pull_candidate(
        &self,
        candidates: &[PullCandidate],
    ) -> Option<(u32, u32)> {
        use std::cmp::Reverse;

        // P1 never spends or waits for a fast-lane turn. Apply fairness only
        // within the winning class, so P3 never jumps ahead of a checkpoint.
        let streak = self.fast_lane_streak.get();
        let prefer_short = streak < MAX_FAST_LANE_STREAK;
        let chosen = candidates.iter().min_by_key(|c| {
            let priority = if c.short_preview {
                1
            } else if c.staged_slices > 0 {
                2
            } else {
                3
            };
            let preferred = c.short_preview || c.is_short() == prefer_short;
            let progress = if priority == 2 && !c.is_short() {
                c.staged_slices
            } else {
                0
            };
            let epoch = is_synced_epoch_file_id(c.file_id).then_some(c.file_id);
            (priority, !preferred, Reverse(progress), Reverse(epoch))
        })?;
        if !chosen.short_preview {
            let long_waiting = chosen.is_short()
                && candidates
                    .iter()
                    .any(|c| !c.is_short() && (c.staged_slices > 0) == (chosen.staged_slices > 0));
            self.fast_lane_streak.set(if long_waiting {
                streak.saturating_add(1)
            } else {
                0
            });
        }
        Some((chosen.file_id, chosen.duration_ms))
    }

    pub(super) fn pop_pending_split_saved(&self) -> Option<SavedBeanRecording> {
        self.pending_split_saved.borrow_mut().pop_front()
    }

    pub(super) fn extend_pending_split_saved(
        &self,
        items: impl IntoIterator<Item = SavedBeanRecording>,
    ) {
        self.pending_split_saved.borrow_mut().extend(items);
    }

    pub(super) fn pending_split_filenames(&self) -> Vec<String> {
        let queue = self.pending_split_saved.borrow();
        let mut out = Vec::with_capacity(queue.len() * 2);
        for saved in queue.iter() {
            out.push(format!("{}.opus", saved.id));
            out.push(format!("{}.wav", saved.id));
        }
        out
    }

    pub(super) fn has_pending_split_id(&self, id: &str) -> bool {
        self.pending_split_saved.borrow().iter().any(|s| s.id == id)
    }

    pub(in crate::device) fn invalidate(&self) {
        self.cached.borrow_mut().take();
        self.revision.set(self.revision.get().wrapping_add(1));
    }

    fn clear_cached_if_present(&self) {
        if self.cached.borrow_mut().take().is_some() {
            self.revision.set(self.revision.get().wrapping_add(1));
        }
    }

    pub(super) fn is_cacheable(&self) -> bool {
        self.cached
            .borrow()
            .as_ref()
            .is_none_or(|cached| !cached.has_symlinks)
    }

    pub(in crate::device) fn get_or_scan(&self, root: &Path) -> Option<Arc<HashMap<String, u8>>> {
        let audio_dir = root.join("audio");
        #[cfg(test)]
        self.stat_checks.set(self.stat_checks.get() + 1);
        let meta = match fs::symlink_metadata(&audio_dir) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.clear_cached_if_present();
                return Some(Arc::new(HashMap::new()));
            }
            Err(_) => {
                self.clear_cached_if_present();
                return None;
            }
        };
        if !meta.file_type().is_dir() {
            self.clear_cached_if_present();
            return None;
        }
        let stamp = DirStamp::from_metadata(&meta);
        if let Some(cached) = self.cached.borrow().as_ref() {
            if !cached.has_symlinks && cached.stamp == stamp {
                return Some(Arc::clone(&cached.entries));
            }
        }
        #[cfg(test)]
        self.scans.set(self.scans.get() + 1);
        let mut inventory = HashMap::new();
        let mut has_symlinks = false;
        let entries = match fs::read_dir(&audio_dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.clear_cached_if_present();
                return Some(Arc::new(inventory));
            }
            Err(_) => {
                self.clear_cached_if_present();
                return None;
            }
        };
        for entry in entries {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let (stem, flag) = if let Some(stem) = name.strip_suffix(".opus") {
                (stem, HAS_OPUS)
            } else if let Some(stem) = name.strip_suffix(".wav") {
                (stem, HAS_WAV)
            } else {
                continue;
            };
            if recording_assets::opus_path(root, stem).is_err() {
                continue;
            }
            let ft = entry.file_type().ok()?;
            if ft.is_symlink() {
                has_symlinks = true;
                if entry.path().is_file() {
                    *inventory.entry(stem.to_owned()).or_default() |= flag;
                }
            } else if ft.is_file() {
                *inventory.entry(stem.to_owned()).or_default() |= flag;
            }
        }
        let entries = Arc::new(inventory);
        *self.cached.borrow_mut() = Some(CachedAudioInventory {
            stamp,
            has_symlinks,
            entries: Arc::clone(&entries),
        });
        self.revision.set(self.revision.get().wrapping_add(1));
        Some(entries)
    }

    #[cfg(test)]
    pub(in crate::device) fn scan_count(&self) -> usize {
        self.scans.get()
    }

    #[cfg(test)]
    pub(in crate::device) fn stat_check_count(&self) -> usize {
        self.stat_checks.get()
    }

    #[cfg(test)]
    pub(super) fn note_stat_check(&self) {
        self.stat_checks.set(self.stat_checks.get() + 1);
    }
}
