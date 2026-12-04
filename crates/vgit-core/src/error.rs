use std::path::PathBuf;

/// Errors returned by the vgit core engine.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid scene graph: {0}")]
    InvalidGraph(String),

    #[error("parse error: {0}")]
    Parse(String),

    #[error("serialization error: {0}")]
    Serialize(String),

    #[error("object not found: {0}")]
    NotFound(String),

    #[error("invalid conflict resolution: {0}")]
    InvalidResolution(String),

    #[error("invalid repository operation: {0}")]
    InvalidOperation(String),

    #[error("concurrent modification: {0}")]
    ConcurrentModification(String),

    #[error("invalid hash: {0}")]
    InvalidHash(String),

    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
