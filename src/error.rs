use std::path::PathBuf;

/// Errors returned by the library. Messages are safe to show to a user: they
/// never include tokens, cookies or full request URLs with signed parameters.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not signed in: {0}")]
    NotSignedIn(String),

    #[error("Epic API refused the request: {0}")]
    Api(String),

    #[error("network error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("file error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid data: {0}")]
    InvalidData(String),

    #[error("manifest error: {0}")]
    Manifest(String),

    #[error("download failed: {0}")]
    Download(String),

    #[error("unsupported: {0}")]
    Unsupported(String),

    #[error("game is not installed: {0}")]
    NotInstalled(String),

    #[error("operation cancelled")]
    Cancelled,

    #[error("path is not safe: {}", .0.display())]
    UnsafePath(PathBuf),
}

pub type Result<T> = std::result::Result<T, Error>;

impl From<serde_json::Error> for Error {
    fn from(value: serde_json::Error) -> Self {
        Error::InvalidData(format!("invalid JSON: {value}"))
    }
}
