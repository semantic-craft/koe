use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use koe_client_base::atomic_fs::{read_checked_string, reject_symlink_path};
use koe_client_base::fault_injection::{check, FsFaultPoint};
use koe_engine::hash::sha256;
use koe_engine::product::ProductWorkspace;

use super::codec;
use super::header::RecordHeader;
use super::sqlite::{
    reject_db_family_symlinks, repair_private_permissions, repair_private_permissions_if_present,
    SqliteBackend, MIGRATION_COMPLETE, SCHEMA_VERSION,
};
use super::{
    StoreError, LEGACY_WORKSPACE_BACKUP_FILE, PRODUCT_WORKSPACE_FILE, WORKSPACE_DB_FILE,
};

const STAGING_DB_FILE: &str = ".workspace.db.migrating";
const LEGACY_SEARCH_CACHE_FILE: &str = "search-index.cache";

static BACKUP_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) type OpenedWorkspace = (SqliteBackend, ProductWorkspace, BTreeMap<String, RecordHeader>);

pub(super) fn open_readonly_fast(directory: &Path) -> Result<OpenedWorkspace, StoreError> {
    let db_path = directory.join(WORKSPACE_DB_FILE);
    let legacy_path = directory.join(PRODUCT_WORKSPACE_FILE);
    reject_db_family_symlinks(&db_path)?;
    reject_symlink_path(&legacy_path)?;

    if fs::symlink_metadata(&db_path).is_ok() {
        let backend = SqliteBackend::open_readonly(&db_path)?;
        let (version, state) = backend.read_migration_header()?;
        if version != SCHEMA_VERSION || state != MIGRATION_COMPLETE {
            return Err(StoreError::InvalidData(
                "SQLite workspace has unsupported schema_version or incomplete migration".into(),
            ));
        }
        let (meta, headers) = backend.load_headers_and_meta_fast()?;
        return Ok((backend, meta, headers));
    }

    if let Ok(dir_meta) = fs::symlink_metadata(directory) {
        if !dir_meta.is_dir() {
            return Err(StoreError::Io(io::Error::new(
                io::ErrorKind::NotADirectory,
                "workspace path is not a directory",
            )));
        }
    }

    if fs::symlink_metadata(&legacy_path).is_ok() {
        let raw = read_checked_string(&legacy_path)?;
        let decoded = codec::decode(&raw)?;
        let backend = SqliteBackend::create_in_memory_readonly(&decoded)?;
        let (meta, entries) = decoded.split_records();
        let headers = entries
            .into_iter()
            .map(|(id, (record, version))| (id, RecordHeader::from_record(&record, version)))
            .collect();
        return Ok((backend, meta, headers));
    }

    let workspace = ProductWorkspace::new();
    let backend = SqliteBackend::create_in_memory_readonly(&workspace)?;
    Ok((backend, workspace, BTreeMap::new()))
}

pub(super) fn open_or_migrate(directory: &Path) -> Result<OpenedWorkspace, StoreError> {
    let db_path = directory.join(WORKSPACE_DB_FILE);
    let legacy_path = directory.join(PRODUCT_WORKSPACE_FILE);
    let backup_path = directory.join(LEGACY_WORKSPACE_BACKUP_FILE);

    reject_db_family_symlinks(&db_path)?;
    reject_symlink_path(&legacy_path)?;
    reject_symlink_path(&backup_path)?;

    cleanup_stale_migration_files(directory);

    if fs::symlink_metadata(&db_path).is_ok() {
        let mut backend = SqliteBackend::open_existing(&db_path)?;
        let (version, state) = backend.read_migration_header()?;
        match (version, state.as_str()) {
            (1, MIGRATION_COMPLETE) => backend.upgrade_v1()?,
            (SCHEMA_VERSION, MIGRATION_COMPLETE) => {}
            (1, _) if legacy_path.exists() => {
                drop(backend);
                remove_db_family(&db_path);
                return migrate_legacy_json(directory, &legacy_path, &backup_path, &db_path);
            }
            _ => {
                return Err(StoreError::InvalidData(
                    "SQLite workspace has unsupported schema_version or incomplete migration"
                        .into(),
                ));
            }
        }
        let (meta, headers) = backend.load_headers_and_meta()?;
        backend.ensure_additive_columns()?;
        backend.enable_wal(&db_path)?;
        repair_private_permissions_if_present(&backup_path)?;
        if legacy_path.exists() && backup_path.exists() {
            remove_if_present(&legacy_path);
            remove_if_present(&directory.join(LEGACY_SEARCH_CACHE_FILE));
        }
        return Ok((backend, meta, headers));
    }

    remove_db_family(&db_path);

    if fs::symlink_metadata(&legacy_path).is_ok() {
        return migrate_legacy_json(directory, &legacy_path, &backup_path, &db_path);
    }

    create_fresh_staged(directory, &db_path)
}

fn create_fresh_staged(directory: &Path, db_path: &Path) -> Result<OpenedWorkspace, StoreError> {
    let workspace = ProductWorkspace::new();
    let staging_path = directory.join(STAGING_DB_FILE);
    remove_db_family(&staging_path);

    let build_result = (|| -> Result<(), StoreError> {
        let staging = SqliteBackend::create_fresh(&staging_path, &workspace)?;
        staging.checkpoint_and_verify_integrity()?;
        Ok(())
    })();
    if let Err(err) = build_result {
        remove_db_family(&staging_path);
        return Err(err);
    }

    if let Err(err) = publish_staging(directory, &staging_path, db_path) {
        remove_db_family(&staging_path);
        return Err(err);
    }

    let backend = SqliteBackend::open_existing(db_path)?;
    backend.enable_wal(db_path)?;
    Ok((backend, workspace, BTreeMap::new()))
}

fn migrate_legacy_json(
    directory: &Path,
    legacy_path: &Path,
    backup_path: &Path,
    db_path: &Path,
) -> Result<OpenedWorkspace, StoreError> {
    let raw = read_checked_string(legacy_path)?;
    let decoded = codec::decode(&raw)?;

    ensure_verified_backup(directory, backup_path, raw.as_bytes())?;

    let staging_path = directory.join(STAGING_DB_FILE);
    remove_db_family(&staging_path);

    let staging_result = build_and_verify_staging(&staging_path, &decoded);
    if let Err(err) = staging_result {
        remove_db_family(&staging_path);
        return Err(err);
    }

    if let Err(err) = publish_staging(directory, &staging_path, db_path) {
        remove_db_family(&staging_path);
        return Err(err);
    }

    remove_if_present(legacy_path);
    remove_if_present(&directory.join(LEGACY_SEARCH_CACHE_FILE));

    let backend = SqliteBackend::open_existing(db_path)?;
    backend.enable_wal(db_path)?;
    repair_private_permissions_if_present(backup_path)?;
    let (meta, entries) = decoded.split_records();
    let headers = entries
        .into_iter()
        .map(|(id, (record, version))| (id, RecordHeader::from_record(&record, version)))
        .collect();
    Ok((backend, meta, headers))
}

fn ensure_verified_backup(
    directory: &Path,
    backup_path: &Path,
    raw_bytes: &[u8],
) -> Result<(), StoreError> {
    if backup_path.exists() {
        repair_private_permissions_if_present(backup_path)?;
        return Ok(());
    }
    let src_hash = sha256(raw_bytes);
    let pid = process::id();
    let seq = BACKUP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = directory.join(format!(".{LEGACY_WORKSPACE_BACKUP_FILE}.{pid}.{seq}.tmp"));

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let write_res = (|| -> io::Result<()> {
        let mut file = options.open(&tmp_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        check(FsFaultPoint::AtomicWrite)?;
        file.write_all(raw_bytes)?;
        check(FsFaultPoint::AtomicSync)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        remove_if_present(&tmp_path);
        return Err(StoreError::Io(err));
    }

    let readback = match fs::read(&tmp_path) {
        Ok(bytes) => bytes,
        Err(err) => {
            remove_if_present(&tmp_path);
            return Err(StoreError::Io(err));
        }
    };
    if sha256(&readback) != src_hash {
        remove_if_present(&tmp_path);
        return Err(StoreError::InvalidData(
            "legacy backup SHA-256 verification mismatch".into(),
        ));
    }

    if let Err(err) = fs::rename(&tmp_path, backup_path) {
        remove_if_present(&tmp_path);
        return Err(StoreError::Io(err));
    }
    sync_directory(directory)?;
    Ok(())
}

fn build_and_verify_staging(
    staging_path: &Path,
    decoded: &ProductWorkspace,
) -> Result<(), StoreError> {
    {
        let staging = SqliteBackend::create_fresh(staging_path, decoded)?;
        staging.checkpoint_and_verify_integrity()?;
    }

    let readonly = SqliteBackend::open_readonly(staging_path)?;
    let reloaded = readonly.load_workspace()?;
    let (fts_titles, fts_segments) = readonly.fts_counts()?;
    drop(readonly);

    let decoded_segments: usize = decoded
        .records()
        .values()
        .map(|r| r.aggregate.spine.len())
        .sum();
    let reloaded_segments: usize = reloaded
        .records()
        .values()
        .map(|r| r.aggregate.spine.len())
        .sum();
    let expected_live_records = decoded
        .records()
        .values()
        .filter(|r| r.is_live() && !r.aggregate.spine.is_empty())
        .count();
    let expected_live_segments: usize = decoded
        .records()
        .values()
        .filter(|r| r.is_live())
        .map(|r| r.aggregate.spine.len())
        .sum();

    let counts_match = reloaded.records().len() == decoded.records().len()
        && reloaded_segments == decoded_segments
        && reloaded.items().len() == decoded.items().len()
        && reloaded.migrations().len() == decoded.migrations().len()
        && reloaded.revision() == decoded.revision()
        && reloaded.next_operation() == decoded.next_operation();
    if !counts_match || reloaded != *decoded {
        return Err(StoreError::InvalidData(
            "migration parity verification failed: workspace state mismatch".into(),
        ));
    }

    let decoded_canonical = codec::encode_canonical(decoded)?;
    let reloaded_canonical = codec::encode_canonical(&reloaded)?;
    if sha256(&reloaded_canonical) != sha256(&decoded_canonical) {
        return Err(StoreError::InvalidData(
            "migration parity verification failed: canonical digest mismatch".into(),
        ));
    }

    if fts_titles != expected_live_records || fts_segments != expected_live_segments {
        return Err(StoreError::InvalidData(
            "migration parity verification failed: FTS5 live corpus count mismatch".into(),
        ));
    }

    Ok(())
}

fn publish_staging(
    directory: &Path,
    staging_path: &Path,
    db_path: &Path,
) -> Result<(), StoreError> {
    repair_private_permissions(staging_path)?;
    check(FsFaultPoint::AtomicRename)?;
    fs::rename(staging_path, db_path)?;
    remove_if_present(&with_suffix(staging_path, "-wal"));
    remove_if_present(&with_suffix(staging_path, "-shm"));
    remove_if_present(&with_suffix(staging_path, "-journal"));
    sync_directory(directory)?;
    Ok(())
}

fn cleanup_stale_migration_files(directory: &Path) {
    let backup_prefix = format!(".{LEGACY_WORKSPACE_BACKUP_FILE}.");
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let is_stale_backup_tmp =
            name_str.starts_with(&backup_prefix) && name_str.ends_with(".tmp");
        let is_stale_staging = name_str == STAGING_DB_FILE
            || name_str.starts_with(&format!("{STAGING_DB_FILE}-"));
        if is_stale_backup_tmp || is_stale_staging {
            remove_if_present(&entry.path());
        }
    }
}

fn remove_db_family(db_path: &Path) {
    remove_if_present(db_path);
    remove_if_present(&with_suffix(db_path, "-wal"));
    remove_if_present(&with_suffix(db_path, "-shm"));
    remove_if_present(&with_suffix(db_path, "-journal"));
}

fn with_suffix(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    os.into()
}

fn remove_if_present(path: &Path) {
    let _ = fs::remove_file(path);
}

pub(super) fn sync_directory(directory: &Path) -> io::Result<()> {
    fs::File::open(directory)?.sync_all()
}
