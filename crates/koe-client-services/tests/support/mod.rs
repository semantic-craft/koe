#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use koe_client_services::product_store::{
    ProductStore, LEGACY_WORKSPACE_BACKUP_FILE, PRODUCT_WORKSPACE_FILE, WORKSPACE_DB_FILE,
};
use koe_engine::domain::SegmentId;
use koe_engine::product::{ProductError, ProductWorkspace, RecordOrigin, SourceRef};

pub struct Directory(pub PathBuf);

impl Directory {
    pub fn new(prefix: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    pub fn open(&self) -> ProductStore {
        ProductStore::open(&self.0).unwrap()
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn reset_to_legacy_json(dir: &Path, json: &str) {
    for name in [
        WORKSPACE_DB_FILE,
        "workspace.db-wal",
        "workspace.db-shm",
        LEGACY_WORKSPACE_BACKUP_FILE,
    ] {
        let _ = fs::remove_file(dir.join(name));
    }
    fs::write(dir.join(PRODUCT_WORKSPACE_FILE), json).unwrap();
}

pub fn insert(workspace: &mut ProductWorkspace, id: &str) -> Result<(), ProductError> {
    workspace.insert_record(id.into(), id.into(), RecordOrigin::Note, 0, 100, 0)?;
    Ok(())
}

pub fn source(id: &str) -> SourceRef {
    SourceRef {
        record_id: id.into(),
        segment_id: SegmentId::new(1).unwrap(),
    }
}
