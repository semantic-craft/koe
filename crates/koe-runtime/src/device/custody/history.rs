//! A device listing is evidence only for the identified link that supplied it.
//! Keep per-host preferences and receipts out of portable recording backups.
use crate::device::{DeviceHub, ProductStore};
use koe_client_base::atomic_fs::{read_private_regular_file, write_atomic_private};
use koe_client_services::product_store::RecordHeader;
use koe_engine::hash::sha256_hex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::Path;

const FILE: &str = "bean-catalog.json";
const MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Default, Serialize, Deserialize)]
struct Disk {
    pause_downloads: bool,
    last: Option<String>,
    devices: BTreeMap<String, Listing>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Listing {
    last_checked: u64,
    entries: BTreeMap<u32, Entry>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    skip_auto_transcribe: BTreeSet<u32>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Entry {
    duration_ms: u32,
    last_seen: u64,
    listed: bool,
    saved: bool,
    record: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    purged: bool,
}

impl Entry {
    fn local_record<'a>(&self, store: &'a ProductStore, id: u32) -> Option<&'a RecordHeader> {
        store
            .record_header(self.record.as_deref()?)
            .filter(|r| r.file_id() == id && r.origin() == koe_engine::product::RecordOrigin::Bean)
    }
}

#[derive(Default)]
pub(in crate::device) struct CatalogHistory {
    disk: Disk,
    device: Option<String>,
    // The last bound owner survives a link reset until new telemetry arrives.
    // A missing serial never authorizes cross-link or cross-process resume.
    pub(super) staging_owner: String,
    link_bound: bool,
    received: Option<Vec<u32>>,
    current: bool,
    revision: Option<u64>,
    unreadable: bool,
    receipt_changed: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::device) struct CatalogDto {
    current: bool,
    last_checked_epoch_sec: u64,
    known_count: usize,
    not_listed_count: usize,
    never_saved_count: usize,
    entries: Vec<EntryDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EntryDto {
    id: u32,
    duration_ms: u32,
    last_seen_epoch_sec: u64,
    listed: bool,
    saved: bool,
    record_id: Option<String>,
    status: &'static str,
}

impl Disk {
    fn entry_mut(&mut self, key: &str, id: u32) -> Option<&mut Entry> {
        self.devices.get_mut(key)?.entries.get_mut(&id)
    }

    fn save(&self, root: &Path) -> Result<(), String> {
        let data = serde_json::to_vec(self).map_err(|_| "无法写入录音豆历史清单")?;
        if data.len() > MAX_BYTES {
            return Err("录音豆历史清单超出本机存储限制".into());
        }
        write_atomic_private(&root.join(FILE), &data)
            .map_err(|_| "无法保存录音豆取回设置与历史清单".into())
    }
}

impl CatalogHistory {
    fn unverified_owner() -> String {
        let now = crate::observability::env::RuntimeClock::system()
            .now_nanos()
            .unwrap_or(0);
        format!("unknown-{}-{now}", std::process::id())
    }

    pub(in crate::device) fn open(root: &Path) -> Self {
        let disk = match read_private_regular_file(&root.join(FILE), MAX_BYTES) {
            Ok(data) => serde_json::from_slice(&data).ok(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Some(Disk::default()),
            Err(_) => None,
        };
        Self {
            staging_owner: Self::unverified_owner(),
            unreadable: disk.is_none(),
            disk: disk.unwrap_or_default(),
            ..Self::default()
        }
    }

    // A link interruption clears "current", but a cached catalog keeps its confirmed owner.
    pub(in crate::device) fn confirmed_owner(&self) -> Option<&str> {
        (!self.staging_owner.starts_with("unknown-")).then_some(self.staging_owner.as_str())
    }

    #[cfg(test)]
    pub(super) fn mark_skip_auto_transcribe(
        &mut self,
        root: &Path,
        ids: impl IntoIterator<Item = u32>,
    ) -> Result<(), String> {
        let Some(key) = self.confirmed_owner() else {
            return Ok(());
        };
        let by_owner = BTreeMap::from([(key.to_owned(), ids.into_iter().collect())]);
        self.mark_skip_auto_transcribe_for_owners(root, by_owner)
    }

    pub(super) fn mark_skip_auto_transcribe_for_owners(
        &mut self,
        root: &Path,
        by_owner: BTreeMap<String, BTreeSet<u32>>,
    ) -> Result<(), String> {
        let mut changed = false;
        for (owner, ids) in by_owner {
            if ids.is_empty() {
                continue;
            }
            let listing = self.disk.devices.entry(owner).or_default();
            listing.skip_auto_transcribe.extend(ids);
            changed = true;
        }
        if changed && !self.unreadable {
            self.disk.save(root)?;
        }
        Ok(())
    }

    pub(super) fn has_skip_auto_transcribe(&self, id: u32) -> bool {
        self.confirmed_owner()
            .and_then(|key| self.disk.devices.get(key))
            .is_some_and(|listing| listing.skip_auto_transcribe.contains(&id))
    }

    pub(super) fn clear_skip_auto_transcribe(&mut self, root: &Path, id: u32) -> bool {
        if self.confirmed_owner().is_none() {
            return false;
        }
        let removed = self
            .disk
            .devices
            .get_mut(&self.staging_owner)
            .is_some_and(|listing| listing.skip_auto_transcribe.remove(&id));
        if removed && !self.unreadable {
            let _ = self.disk.save(root);
        }
        removed
    }

    pub(super) fn reset_skip_auto_transcribe(&mut self, root: &Path) -> Result<(), String> {
        let mut changed = false;
        for listing in self.disk.devices.values_mut() {
            changed |= !listing.skip_auto_transcribe.is_empty();
            listing.skip_auto_transcribe.clear();
        }
        if changed && !self.unreadable {
            self.disk.save(root)?;
        }
        Ok(())
    }

    pub(in crate::device) fn auto_download(&self) -> bool {
        !self.unreadable && !self.disk.pause_downloads
    }

    pub(in crate::device) fn incomplete(&mut self) {
        self.current = false;
    }

    pub(in crate::device) fn reset_link(&mut self) {
        self.device = None;
        self.link_bound = false;
        self.current = false;
        self.received = None;
        self.revision = None;
    }

    pub(in crate::device) fn observe(
        &mut self,
        serial: Option<&str>,
        ids: Option<Vec<u32>>,
    ) -> bool {
        let identity = serial
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.bytes().any(|b| b != b'0' && b != 0))
            .map(|s| sha256_hex(s.as_bytes()));
        let mut switched = false;
        if !self.link_bound || identity != self.device {
            self.reset_link();
            switched = identity.as_deref() != Some(&self.staging_owner);
            self.staging_owner = identity.clone().unwrap_or_else(Self::unverified_owner);
            self.device = identity;
            self.link_bound = true;
        }
        if self.device.is_some() && ids.is_some() {
            self.received = ids;
        }
        switched
    }

    // D3200 file numbers may be timestamps. Keep the pre-history fallback
    // only where there is no conflicting evidence from an identified device.
    pub(super) fn belongs_elsewhere(&self, id: u32, matches: impl Fn(&str) -> bool) -> bool {
        let Some(key) = self.confirmed_owner() else {
            return false;
        };
        let owns = |listing: &Listing| {
            listing
                .entries
                .get(&id)
                .filter(|entry| !entry.purged)
                .and_then(|entry| entry.record.as_deref())
                .is_some_and(&matches)
        };
        !self.disk.devices.get(key).is_some_and(owns)
            && self
                .disk
                .devices
                .iter()
                .any(|(k, listing)| k != key && owns(listing))
    }

    pub(super) fn offline_batch_id(&self, store: &ProductStore, id: u32) -> String {
        let original = format!("bean-offline-{id}");
        let Some(device) = &self.device else {
            return original;
        };
        // Preserve the original batch and its conflict checks unless a receipt
        // ties it to another recorder. The alternate must survive deletion of
        // the original without putting a stable device identifier in backups.
        let key = sha256_hex(format!("{original}:{device}").as_bytes());
        let alternate = format!("{original}-{key}");
        if store.voice_note_for_batch(&alternate).is_some()
            || store.voice_note_for_batch(&original).is_some_and(|note| {
                self.belongs_elsewhere(id, |record| {
                    note.members.iter().any(|member| member.record_id == record)
                })
            })
        {
            alternate
        } else {
            original
        }
    }

    fn purged_for(&self, key: &str, store: &ProductStore, id: u32) -> bool {
        let deleted = |listing: &Listing| listing.entries.get(&id).is_some_and(|e| e.purged);
        self.disk.devices.get(key).is_some_and(deleted)
            // A legacy tombstone without a device receipt still protects all links.
            || (store.state().is_bean_file_purged(id) && !self.disk.devices.values().any(deleted))
    }

    pub(super) fn purged(&self, store: &ProductStore, id: u32) -> bool {
        self.device.as_deref().map_or_else(
            || store.state().is_bean_file_purged(id),
            |key| self.purged_for(key, store, id),
        )
    }

    pub(super) fn remember_purges(
        &mut self,
        root: &Path,
        store: &ProductStore,
        removed: &BTreeSet<String>,
    ) -> Result<(), String> {
        if removed.iter().all(|id| store.record_header(id).is_some()) {
            return Ok(()); // Moving to trash is reversible.
        }
        // Only receipts for the removed local record identify its devices. A
        // different recording with the same file number may still be in the
        // library, in which case the workspace creates no numeric tombstone.
        let has_survivor = |id| {
            self.disk
                .devices
                .values()
                .filter_map(|listing| listing.entries.get(&id))
                .any(|e| !e.purged && e.local_record(store, id).is_some())
        };
        let mut deleted = Vec::new();
        for (key, listing) in &self.disk.devices {
            for (&id, entry) in &listing.entries {
                let Some(record) = entry.record.as_ref() else {
                    continue;
                };
                if entry.purged
                    || !removed.contains(record)
                    || store.record_header(record).is_some()
                {
                    continue;
                }
                if store.state().is_bean_file_purged(id) || (entry.saved && has_survivor(id)) {
                    deleted.push((key.clone(), id));
                }
            }
        }
        if deleted.is_empty() {
            return Ok(());
        }
        for (key, id) in deleted {
            if let Some(entry) = self.disk.entry_mut(&key, id) {
                entry.purged = true;
            }
        }
        self.disk.save(root)
    }

    pub(in crate::device) fn restore_download(
        &mut self,
        root: &Path,
        id: u32,
    ) -> Result<(), String> {
        let Some(key) = self.device.as_ref() else {
            return Ok(());
        };
        if self.disk.entry_mut(key, id).is_some_and(|e| e.purged) {
            let mut disk = self.disk.clone();
            if let Some(entry) = disk.entry_mut(key, id) {
                entry.purged = false;
            }
            disk.save(root)?;
            self.disk = disk;
        }
        Ok(())
    }

    // A second device can contain byte-identical audio. Its own successful
    // pull is evidence even when content addressing reused the same record.
    pub(super) fn received_record(
        &mut self,
        file: &koe_engine::session::RecordingEntry,
        record: &str,
        now: u64,
    ) {
        if let Some(key) = &self.device {
            let listing = self.disk.devices.entry(key.clone()).or_default();
            let entry = listing.entries.entry(file.id).or_default();
            entry.duration_ms = u32::try_from(file.duration_ms).unwrap_or(u32::MAX);
            entry.last_seen = now;
            entry.record = Some(record.to_owned());
            entry.saved = true;
            self.revision = None;
            self.receipt_changed = true;
        }
    }

    pub(in crate::device) fn dto(
        &self,
        store: &ProductStore,
        connected: bool,
        loading: bool,
    ) -> Option<CatalogDto> {
        let key = if connected {
            &self.device
        } else {
            &self.disk.last
        };
        let key = key.as_ref()?;
        let listing = self.disk.devices.get(key)?;
        let current = connected && self.current && !loading;
        let mut entries: Vec<_> = listing
            .entries
            .iter()
            .filter_map(|(&id, entry)| {
                if self.purged_for(key, store, id) {
                    return None;
                }
                let record = entry.local_record(store, id);
                if record.is_some_and(|r| r.is_trashed()) {
                    return None;
                }
                Some(EntryDto {
                    id,
                    duration_ms: entry.duration_ms,
                    last_seen_epoch_sec: entry.last_seen,
                    listed: entry.listed,
                    saved: entry.saved,
                    record_id: record.filter(|r| r.is_live()).map(|r| r.id().to_owned()),
                    status: match (entry.listed, entry.saved) {
                        (false, false) if !current => "上次未列出 · 未曾保存到本机",
                        (false, true) if !current => "上次未列出 · 曾保存到本机",
                        (false, false) => "本次未列出 · 未曾保存到本机",
                        (false, true) => "本次未列出 · 曾保存到本机",
                        (true, false) => "设备列出 · 尚未保存到本机",
                        (true, true) => "设备列出 · 曾保存到本机",
                    },
                })
            })
            .collect();
        entries.sort_by_key(|e| {
            (
                e.listed,
                std::cmp::Reverse(e.last_seen_epoch_sec),
                std::cmp::Reverse(e.id),
            )
        });
        Some(CatalogDto {
            current,
            last_checked_epoch_sec: listing.last_checked,
            known_count: entries.len(),
            not_listed_count: entries.iter().filter(|e| !e.listed).count(),
            never_saved_count: entries.iter().filter(|e| !e.listed && !e.saved).count(),
            entries,
        })
    }

    fn set_auto_download(&mut self, root: &Path, enabled: bool) -> Result<(), String> {
        if self.unreadable {
            return Err("录音豆历史清单不可读，已暂停自动取回，仍可手动取回".into());
        }
        let mut disk = self.disk.clone();
        disk.pause_downloads = !enabled;
        disk.save(root)?;
        self.disk = disk;
        Ok(())
    }

    // The index borrows the session and uses our existing receipts. Build it
    // only for a new listing or store revision, before replacing those receipts.
    fn reconciled_disk<'a>(
        &self,
        root: &Path,
        revision: u64,
        now: u64,
        index: impl FnOnce() -> HashMap<u32, super::CatalogRecord<'a>>,
    ) -> Result<Option<Disk>, String> {
        let Some(key) = self.device.as_ref() else {
            return Ok(None);
        };
        if self.received.is_none() && (!self.current || self.revision == Some(revision)) {
            return Ok(None);
        }
        if self.unreadable {
            return Err("录音豆历史清单不可读，已暂停自动取回，仍可手动取回".into());
        }
        let index = index();
        let mut disk = self.disk.clone();
        let listing = disk.devices.entry(key.clone()).or_default();
        let mut changed = self.received.is_some() || self.receipt_changed;
        if let Some(ids) = &self.received {
            disk.last = Some(key.clone());
            listing.last_checked = now;
            for entry in listing.entries.values_mut() {
                entry.listed = false;
            }
            for &id in ids {
                // A zero-duration entry still proves presence, but is not a new recording.
                let duration = index.get(&id).map_or(0, |r| r.file.duration_ms);
                if duration == 0 && !listing.entries.contains_key(&id) {
                    continue;
                }
                let entry = listing.entries.entry(id).or_default();
                if duration != 0 {
                    entry.duration_ms = duration;
                }
                entry.last_seen = now;
                entry.listed = true;
            }
        }
        for (&id, file) in &index {
            let Some(entry) = listing
                .entries
                .get_mut(&id)
                .filter(|e| e.listed && !e.purged)
            else {
                continue;
            };
            if file.synced && !entry.saved {
                entry.saved = true;
                changed = true;
            }
            if let Some(id) = file.latest_record.map(|r| r.id()).or(file.trashed_id) {
                if entry.record.as_deref() != Some(id) {
                    entry.record = Some(id.to_owned());
                    changed = true;
                }
            }
        }
        if changed {
            disk.save(root)?;
        }
        Ok(Some(disk))
    }

    fn apply_listing(&mut self, disk: Disk, revision: u64) {
        self.disk = disk;
        self.revision = Some(revision);
        self.received = None;
        self.receipt_changed = false;
        self.current = true;
    }
}

impl DeviceHub {
    pub(crate) fn set_auto_download(&mut self, root: &Path, enabled: bool) -> Result<(), String> {
        self.catalog_history.set_auto_download(root, enabled)?;
        self.auto_pull_idle_key = None;
        Ok(())
    }

    pub(crate) fn reconcile_catalog_history(
        &mut self,
        root: &Path,
        store: &ProductStore,
        now: u64,
    ) -> Result<(), String> {
        // A first-page pull can finish before the listing. Persist its owner
        // without applying a partial catalog or advancing last_checked.
        let history = &mut self.catalog_history;
        if history.receipt_changed && !history.current && history.received.is_none() {
            if history.unreadable {
                return Err("录音豆历史清单不可读，已暂停自动取回，仍可手动取回".into());
            }
            history.disk.save(root)?;
            history.receipt_changed = false;
            return Ok(());
        }
        let revision = store.state().revision;
        if let Some(disk) = self
            .catalog_history
            .reconciled_disk(root, revision, now, || {
                self.catalog_record_index(root, store)
            })?
        {
            self.catalog_history.apply_listing(disk, revision);
        }
        Ok(())
    }
}
