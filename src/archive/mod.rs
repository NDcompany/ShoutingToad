//! Wayback Machine and archive client utilities.
//!
//! All requests go through [`archive_client`] with redirects disabled and are
//! paced politely by [`pace::Pacer`].

pub mod cc;
pub mod cdx;
pub mod cli;
pub mod download;
pub mod history;
pub mod pace;
pub mod paths;
pub mod relink;
pub mod wayback;

use std::fmt;
use std::time::Duration;

/// Default base URL for Wayback Machine requests.
pub const DEFAULT_BASE: &str = "https://web.archive.org";

/// Base URL for archive.org requests.
///
/// Reads `SHOUTINGTOAD_ARCHIVE_BASE` when set (for tests only), otherwise returns
/// [`DEFAULT_BASE`]. Any trailing slash is trimmed.
pub fn base_url() -> String {
    std::env::var("SHOUTINGTOAD_ARCHIVE_BASE")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_BASE.to_string())
}

/// Errors returned by archive clients and pacers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArchiveError {
    /// Non-200 HTTP status returned by the archive server.
    Http(u16),
    /// Stopped after 3 consecutive HTTP 429 responses.
    RateLimited,
    /// Transport or connection failure.
    Network(String),
    /// Unexpected or malformed response body.
    Parse(String),
    /// Cancelled via the shared stop flag.
    Stopped,
}

impl ArchiveError {
    /// Process exit code corresponding to this error.
    ///
    /// Returns `4` for [`ArchiveError::RateLimited`], `130` for
    /// [`ArchiveError::Stopped`], and `1` for all other errors.
    pub fn exit_code(&self) -> i32 {
        match self {
            ArchiveError::RateLimited => 4,
            ArchiveError::Stopped => 130,
            ArchiveError::Http(_) | ArchiveError::Network(_) | ArchiveError::Parse(_) => 1,
        }
    }
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArchiveError::Http(code) => write!(f, "archive server returned HTTP {code}"),
            ArchiveError::RateLimited => {
                write!(
                    f,
                    "stopped by archive.org rate limits after 3 consecutive 429s"
                )
            }
            ArchiveError::Network(msg) => write!(f, "network error: {msg}"),
            ArchiveError::Parse(msg) => write!(f, "invalid archive response: {msg}"),
            ArchiveError::Stopped => write!(f, "stopped"),
        }
    }
}

impl std::error::Error for ArchiveError {}

/// Build a blocking HTTP client for archive.org requests.
///
/// Automatic redirects are disabled so 3xx captures remain observable, and the
/// supplied `user_agent` and `timeout_secs` are applied. `Accept-Encoding` gzip
/// is handled as elsewhere in the crate.
pub fn archive_client(user_agent: &str, timeout_secs: u64) -> reqwest::blocking::Client {
    let secs = timeout_secs.max(1);
    reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(user_agent)
        .timeout(Duration::from_secs(secs))
        .connect_timeout(Duration::from_secs(secs.clamp(1, 15)))
        .build()
        .or_else(|_| {
            reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(secs))
                .build()
        })
        .unwrap_or_else(|_| reqwest::blocking::Client::new())
}
