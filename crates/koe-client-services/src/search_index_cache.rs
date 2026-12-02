use std::borrow::Cow;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::Path;

use koe_client_base::atomic_fs::{read_private_regular_file, write_atomic_private};
use koe_client_base::fault_injection::{check, FsFaultPoint};
use koe_engine::context::WorkspaceSearchIndex;
use koe_engine::domain::UtteranceSegment;
use koe_engine::hash::Sha256;
use koe_engine::product::{ProductRecord, ProductWorkspace};

const CACHE_FILE: &str = "search-index.cache";

pub(crate) fn open(directory: &Path, workspace: &ProductWorkspace) -> (WorkspaceSearchIndex, bool) {
    let path = directory.join(CACHE_FILE);
    let digest = content_digest(workspace);
    let cached = read_private_regular_file(&path, WorkspaceSearchIndex::MAX_CACHE_BYTES)
        .ok()
        .and_then(|bytes| WorkspaceSearchIndex::from_bytes(&bytes, &digest).ok());
    if let Some(index) = cached.filter(|index| {
        index.matches_titled_corpus(corpus(workspace).map(|(id, title, segments)| {
            (
                id,
                title,
                segments
                    .iter()
                    .map(|segment| (segment.id, speaker(segment), segment.text.as_str())),
            )
        }))
    }) {
        return (index, true);
    }

    let mut index = WorkspaceSearchIndex::default();
    for (id, title, segments) in corpus(workspace) {
        upsert(&mut index, id, title, segments);
    }
    let clean = write_cache(&path, &digest, &index);
    (index, clean)
}

pub(crate) fn refresh(
    directory: &Path,
    workspace: &ProductWorkspace,
    index: &WorkspaceSearchIndex,
) -> bool {
    write_cache(
        &directory.join(CACHE_FILE),
        &content_digest(workspace),
        index,
    )
}

pub(crate) fn update(
    index: &mut WorkspaceSearchIndex,
    id: &str,
    previous: Option<&ProductRecord>,
    current: Option<&ProductRecord>,
) -> bool {
    let (previous_title, previous) = live_record(previous).unwrap_or_default();
    let (title, current) = live_record(current).unwrap_or_default();
    if previous_title == title
        && previous.len() == current.len()
        && previous
            .iter()
            .zip(current)
            .all(|(a, b)| a.id == b.id && a.text == b.text && speaker(a) == speaker(b))
    {
        return false;
    }
    upsert(index, id, title, current);
    true
}

fn corpus(workspace: &ProductWorkspace) -> impl Iterator<Item = (&str, &str, &[UtteranceSegment])> {
    workspace.records().iter().filter_map(|(id, record)| {
        let (title, segments) = live_record(Some(record))?;
        Some((id.as_str(), title, segments))
    })
}

fn live_record(record: Option<&ProductRecord>) -> Option<(&str, &[UtteranceSegment])> {
    let record = record.filter(|record| record.is_live() && !record.aggregate.spine.is_empty())?;
    Some((&record.title, record.aggregate.spine.segments()))
}

fn speaker(segment: &UtteranceSegment) -> &str {
    segment.speaker.as_deref().unwrap_or_default()
}

fn upsert(index: &mut WorkspaceSearchIndex, id: &str, title: &str, segments: &[UtteranceSegment]) {
    let segments: Vec<_> = segments
        .iter()
        .map(|segment| {
            let label = speaker(segment);
            let text = if label.is_empty() {
                Cow::Borrowed(segment.text.as_str())
            } else {
                Cow::Owned(format!("{label} {}", segment.text))
            };
            (segment.id, text)
        })
        .collect();
    let borrowed: Vec<_> = segments
        .iter()
        .map(|(id, text)| (*id, text.as_ref()))
        .collect();
    index.upsert_titled_record(id, title, &borrowed);
}

fn content_digest(workspace: &ProductWorkspace) -> [u8; 32] {
    fn hash_string(hasher: &mut Sha256, value: &str) {
        hasher.update(&(value.len() as u64).to_le_bytes());
        hasher.update(value.as_bytes());
    }

    let mut hasher = Sha256::new();
    for (id, title, segments) in corpus(workspace) {
        hash_string(&mut hasher, id);
        hash_string(&mut hasher, title);
        hasher.update(&(segments.len() as u64).to_le_bytes());
        for segment in segments {
            hasher.update(&segment.id.ordinal().to_le_bytes());
            hash_string(&mut hasher, speaker(segment));
            hash_string(&mut hasher, &segment.text);
        }
    }
    hasher.finalize()
}

fn write_cache(path: &Path, digest: &[u8; 32], index: &WorkspaceSearchIndex) -> bool {
    let saved = check(FsFaultPoint::SearchIndexCacheWrite)
        .ok()
        .and_then(|()| index.try_to_bytes(digest))
        .is_some_and(|bytes| write_atomic_private(path, &bytes).is_ok() && sync_parent(path));
    if saved {
        return true;
    }
    match check(FsFaultPoint::SearchIndexCacheRemove).and_then(|()| fs::remove_file(path)) {
        Ok(()) => {
            sync_parent(path);
            true
        }
        Err(error) => error.kind() == ErrorKind::NotFound,
    }
}

fn sync_parent(path: &Path) -> bool {
    path.parent().is_some_and(|parent| {
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .is_ok()
    })
}
