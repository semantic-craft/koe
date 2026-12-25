use std::fmt;
use std::io;

use koe_engine::product::ProductError;
use rusqlite::ErrorCode;

/// Storage failures remain distinct from rejected domain operations.
#[derive(Debug)]
pub enum StoreError {
    /// Filesystem, SQLite, or exclusive-lock failure before a confirmed commit.
    Io(io::Error),
    /// Existing data does not satisfy the supported schema or domain invariants.
    InvalidData(String),
    /// The requested product operation was rejected.
    Domain(ProductError),
    /// Commit succeeded but the durability barrier failed; this store stops writing.
    CommitUncertain(io::Error),
    /// A prior uncertain commit requires closing and reopening the store.
    Unavailable,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "无法保存或读取工作区：{error}"),
            Self::InvalidData(error) => write!(f, "工作区数据无效：{error}"),
            Self::Domain(error) => error.fmt(f),
            Self::CommitUncertain(error) => {
                write!(f, "无法确认保存结果，请重新打开工作区：{error}")
            }
            Self::Unavailable => f.write_str("保存结果尚未确认，请重新打开工作区"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ProductError> for StoreError {
    fn from(error: ProductError) -> Self {
        Self::Domain(error)
    }
}

pub(super) fn map_open_error(err: rusqlite::Error) -> StoreError {
    if let rusqlite::Error::SqliteFailure(ffi_err, _) = &err {
        if matches!(
            ffi_err.code,
            ErrorCode::CannotOpen
                | ErrorCode::PermissionDenied
                | ErrorCode::SystemIoFailure
                | ErrorCode::DiskFull
                | ErrorCode::DatabaseBusy
                | ErrorCode::DatabaseLocked
        ) {
            return StoreError::Io(io::Error::other(err));
        }
    }
    StoreError::InvalidData(err.to_string())
}

pub(super) fn map_write_error(err: rusqlite::Error) -> StoreError {
    StoreError::Io(io::Error::other(err))
}

pub(super) fn invalid(message: impl Into<String>) -> StoreError {
    StoreError::InvalidData(message.into())
}
