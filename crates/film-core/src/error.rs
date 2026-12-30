use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Stable error codes. Never rename one: add a new one instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// The request is malformed. The message names the faulty field.
    InvalidRequest,
    /// Missing or wrong access token.
    Unauthorized,
    /// The web page that sent the request is not in the list of allowed origins.
    ForbiddenOrigin,
    NotFound,
    /// The request body is larger than allowed.
    TooLarge,
    /// The external service did not answer in time.
    UpstreamTimeout,
    /// The external service cannot be reached (DNS, connection, TLS).
    UpstreamUnreachable,
    /// The external service asked us to slow down.
    UpstreamRateLimited,
    /// The external service answered with an error status.
    UpstreamError,
    /// The answer is not what the protocol promises (cut JSON, wrong shape).
    UpstreamInvalid,
    /// The answer is larger than allowed.
    UpstreamTooLarge,
    /// The service failed too many times in a row and is left alone for a moment.
    UpstreamPaused,
    /// A link received from an addon points to a private network address.
    BlockedAddress,
    /// There is no usable addon at this link.
    AddonInvalid,
    /// The addon must be configured on its own website, which gives another link.
    AddonNeedsConfiguration,
    /// Restored from a backup: its link must be given again.
    AddonNeedsLink,
    /// This backup file cannot be restored. Nothing was changed.
    BackupDamaged,
    /// The service refuses the key.
    AccountKeyInvalid,
    /// The subscription is over, or does not allow this.
    AccountPlanInsufficient,
    /// A limit of the account is reached: downloads of the month, simultaneous downloads.
    AccountLimitReached,
    /// This source is a torrent, and no debrid account is connected.
    DebridMissing,
    /// The debrid service does not have this torrent ready.
    NotCached,
    /// Nobody who has this torrent answers now. Another source, or later.
    NobodyShares,
    /// The torrent does not clearly hold the wanted video. Nothing is played by guess.
    FileNotFound,
    /// The service refuses this source.
    SourceRefused,
    /// This kind of source cannot be played by the backend.
    SourceUnsupported,
    /// The device announced that it cannot read this video.
    DeviceUnsupported,
    /// The name of the file says it is another episode.
    WrongEpisode,
    /// The settings hide this source.
    HiddenBySettings,
    /// The address does not lead to a video, or not any more.
    LinkDead,
    /// Nobody has this video, or nothing that can be played.
    NoSources,
    /// The best sources were tried, and none works. See `attempts`.
    AllSourcesFailed,
    /// The playback is over, or the backend restarted: ask `/play` again.
    SessionGone,
    /// The disk is full. Nothing was changed.
    StorageFull,
    /// The database file is damaged.
    StorageCorrupt,
    StorageError,
    /// The master key that protects the stored secrets is missing or wrong.
    KeyUnavailable,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("{message}")]
pub struct Error {
    pub code: Code,
    /// For developers. Interfaces choose their own words from `code`.
    pub message: String,
    pub retryable: bool,
    /// Sources tried or put aside, for the errors of `/play`.
    #[serde(default)]
    pub attempts: Vec<Attempt>,
}

/// A source that does not play, and why. Without `source_id`, a whole addon that did not answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Attempt {
    pub addon_name: String,
    pub source_id: Option<String>,
    pub code: Code,
}

impl Error {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        let retryable = matches!(
            code,
            Code::UpstreamTimeout
                | Code::UpstreamUnreachable
                | Code::UpstreamRateLimited
                | Code::UpstreamError
                | Code::UpstreamPaused
        );
        Self {
            code,
            message: message.into(),
            retryable,
            attempts: Vec::new(),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(Code::InvalidRequest, message)
    }

    pub fn not_found(what: &str) -> Self {
        Self::new(Code::NotFound, format!("{what} not found"))
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        // SQLite primary result codes: https://sqlite.org/rescode.html
        let primary = error
            .as_database_error()
            .and_then(|e| e.code())
            .and_then(|code| code.parse::<i32>().ok())
            .map(|code| code & 0xff);
        match primary {
            Some(13) => Self::new(Code::StorageFull, "the disk is full, nothing was changed"),
            Some(11 | 26) => Self::new(Code::StorageCorrupt, "the database file is damaged"),
            _ => Self::new(Code::StorageError, format!("database error: {error}")),
        }
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        // The text of a serde error can quote its input, which may hold a secret.
        Self::new(
            Code::Internal,
            format!(
                "unexpected JSON at line {} column {}",
                error.line(),
                error.column()
            ),
        )
    }
}
