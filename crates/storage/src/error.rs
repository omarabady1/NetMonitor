//! Error types for SQLite persistence operations.

use thiserror::Error;

/// Errors returned by [`crate::Storage`] operations.
#[derive(Debug, Error)]
pub enum StorageError {
    /// Failed to create parent directories for the database file.
    #[error("failed to create database directory: {0}")]
    Io(#[from] std::io::Error),
    /// SQLite query or connection failure.
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// Schema migration failure.
    #[error("database migration failed: {0}")]
    Migration(#[from] rusqlite_migration::Error),
    /// Failed to serialize or deserialize a JSON settings value.
    #[error("settings serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}
