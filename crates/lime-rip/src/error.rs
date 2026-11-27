use crate::drive::DriveError;

/// Errors surfaced by the ripping pipeline.
#[derive(Debug, thiserror::Error)]
pub enum RipError {
    #[error("drive error: {0}")]
    Drive(#[from] DriveError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("operation cancelled")]
    Cancelled,
    #[error("encoder error: {0}")]
    Encode(String),
    #[error("tagging error: {0}")]
    Tag(String),
    #[error("invalid TOC: {0}")]
    InvalidToc(String),
    #[error("parse error: {0}")]
    Parse(String),
    #[error("{0}")]
    Other(String),
}
