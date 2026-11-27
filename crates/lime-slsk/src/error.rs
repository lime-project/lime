//! Error types.

use std::io;

/// Errors produced while decoding protocol data.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProtoError {
    #[error("message truncated (needed {needed} more bytes)")]
    Truncated { needed: usize },
    #[error("invalid message: {0}")]
    Invalid(String),
    #[error("message too large ({0} bytes)")]
    TooLarge(usize),
    #[error("zlib error: {0}")]
    Zlib(String),
}

/// Top-level crate error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    #[error("protocol error: {0}")]
    Proto(#[from] ProtoError),
    #[error("login rejected by server: {0}")]
    LoginRejected(String),
    #[error("not connected")]
    NotConnected,
    #[error("timed out: {0}")]
    Timeout(&'static str),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;
