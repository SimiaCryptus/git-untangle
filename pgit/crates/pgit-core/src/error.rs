use std::path::PathBuf;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, PgitError>;

#[derive(Debug, Error)]
pub enum PgitError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("git command failed (exit {code:?}): {command}\n{stderr}")]
    GitFailed {
        command: String,
        code: Option<i32>,
        stderr: String,
    },

    #[error("invalid repository URL '{url}': {reason}")]
    InvalidUrl { url: String, reason: String },

    #[error("offline mode is enabled (PGIT_OFFLINE=1), cannot fetch '{url}'")]
    OfflineCacheMiss { url: String },

    #[error("dirty submodules would be affected by branch switch:\n{details}")]
    DirtySubmodules { details: String },

    #[error("configuration error: {0}")]
    Config(String),

    #[error("cache entry not found: {0}")]
    CacheNotFound(String),

    #[error("lock error on {path}: {source}")]
    Lock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("{0}")]
    Other(String),
}
