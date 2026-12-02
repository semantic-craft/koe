use std::borrow::Cow;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use koe_client_base::atomic_fs::{reject_symlink_path, write_atomic};
use koe_client_base::fault_injection::{check, FsFaultPoint};
use koe_engine::context::WorkspaceSearchIndex;
use koe_engine::hash::Sha256;
use koe_engine::product::{ProductRecord, ProductWorkspace};

const CACHE_FILE: &str = "search-index.cache";

pub(crate) fn open(directory: &Path, workspace: &ProductWorkspace) -> WorkspaceSearchIndex {
    let path = directory.join(CACHE_FILE);
    let digest = content_digest(workspace);
    if let Some(index) = read_cache(&path).and_then(|bytes| {
        WorkspaceSearchIndex::from_bytes(&bytes, workspace.revision(), &digest).ok()
    }) {
        return index;
    }

    let mut index = WorkspaceSearchIndex::default();
    for (id, record) in workspace.records() {
        update(&mut index, id, record);
    }
    write_cache(&path, workspace.revision(), &digest, &index);
    index
}

pub(crate) fn refresh(
    directory: &Path,
    workspace: &ProductWorkspace,
    index: &WorkspaceSearchIndex,
) {
    write_cache(
        &directory.join(CACHE_FILE),
        workspace.revision(),
        &content_digest(workspace),
        index,
    );
}

pub(crate) fn update(index: &mut WorkspaceSearchIndex, id: &str, record: &ProductRecord) {
    if !record.is_live() {
        index.remove_record(id);
        return;
    }

    let segments: Vec<_> = record
        .aggregate
        .spine
        .segments()
        .iter()
        .map(|segment| {
            let text = match segment.speaker.as_deref().filter(|name| !name.is_empty()) {
                Some(speaker) => Cow::Owned(format!("{speaker} {}", segment.text)),
                None => Cow::Borrowed(segment.text.as_str()),
            };
            (segment.id, text)
        })
        .collect();
    let borrowed: Vec<_> = segments
        .iter()
        .map(|(id, text)| (*id, text.as_ref()))
        .collect();
    index.upsert_record(id, &borrowed);
}

fn content_digest(workspace: &ProductWorkspace) -> [u8; 32] {
    fn hash_string(hasher: &mut Sha256, value: &str) {
        hasher.update(&(value.len() as u64).to_le_bytes());
        hasher.update(value.as_bytes());
    }

    let mut hasher = Sha256::new();
    for (id, record) in workspace.records() {
        let segments = record.aggregate.spine.segments();
        if !record.is_live() || segments.is_empty() {
            continue;
        }

        hash_string(&mut hasher, id);
        hasher.update(&(segments.len() as u64).to_le_bytes());
        for segment in segments {
            hasher.update(&segment.id.ordinal().to_le_bytes());
            hash_string(&mut hasher, segment.speaker.as_deref().unwrap_or_default());
            hash_string(&mut hasher, &segment.text);
        }
    }
    hasher.finalize()
}

fn read_cache(path: &Path) -> Option<Vec<u8>> {
    reject_symlink_path(path).ok()?;
    let metadata = fs::symlink_metadata(path).ok()?;
    let max = WorkspaceSearchIndex::MAX_CACHE_BYTES as u64;
    if !metadata.is_file() || metadata.len() > max {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(max + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= max).then_some(bytes)
}

fn write_cache(path: &Path, revision: u64, digest: &[u8; 32], index: &WorkspaceSearchIndex) {
    if check(FsFaultPoint::SearchIndexCacheWrite).is_ok() {
        let bytes = index.to_bytes(revision, digest);
        if bytes.len() <= WorkspaceSearchIndex::MAX_CACHE_BYTES {
            let _ = write_atomic(path, &bytes);
        }
    }
}
