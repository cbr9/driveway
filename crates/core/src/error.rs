use std::time::Duration;
use thiserror::Error;

pub type CoreResult<T> = Result<T, CoreError>;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("not found: {0}")]
    NotFound(String),

    #[error("permission denied: {0}")]
    PermissionDenied(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("rate limited (retry_after={retry_after:?}): {message}")]
    RateLimited {
        retry_after: Option<Duration>,
        message: String,
    },

    #[error("offline: {0}")]
    Offline(String),

    #[error("authentication required: {0}")]
    AuthRequired(String),

    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("read-only configuration: {0}")]
    ReadOnlyConfig(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("google drive api error: {0}")]
    Api(String),

    #[error("{0}")]
    Other(String),
}
