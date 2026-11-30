//! Server-side error type for auth handlers. Maps cleanly to
//! `protocol::auth::ErrorCode` for wire responses.

use protocol::auth::ErrorCode;

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("username already taken")]
    NameTaken,
    #[error("authentication failed")]
    AuthFailed,
    /// Too many auth attempts from this client. Display is the bare message (no
    /// "rate limited:" prefix) so the launcher renders it cleanly; maps to the
    /// existing `InvalidInput` wire code to avoid a protocol change.
    #[error("{0}")]
    RateLimited(String),
    /// Shown as is by the launcher, old builds included (they print the
    /// server's line after the error code), so it says what to do.
    #[error("this copy of the game is out of date (version {client}; the server needs {required} or newer). Please get the newest build.")]
    VersionMismatch { client: String, required: String },
    #[error("session token expired or unknown")]
    SessionExpired,
    #[error("account is banned: {0}")]
    Banned(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("not found")]
    NotFound,
    /// Register without a usable invite code. The string is the whole
    /// user-facing line (no prefix), like `RateLimited`.
    #[error("{0}")]
    InviteInvalid(String),
    /// A character past `db::MAX_CHARACTERS_PER_ACCOUNT` on one account. The
    /// whole user-facing line, like `RateLimited`; it maps to `InvalidInput` on
    /// the wire so the launcher needs no change.
    #[error("{0}")]
    CharacterCapReached(String),
    #[error("internal: {0}")]
    Internal(#[from] anyhow::Error),
}

impl AuthError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::NameTaken => ErrorCode::NameTaken,
            Self::AuthFailed => ErrorCode::AuthFailed,
            // No dedicated wire code — reuse InvalidInput so the client (which
            // already handles it) needs no change; the message carries the detail.
            Self::RateLimited(_) => ErrorCode::InvalidInput,
            Self::VersionMismatch { .. } => ErrorCode::VersionMismatch,
            Self::SessionExpired => ErrorCode::SessionExpired,
            Self::Banned(_) => ErrorCode::Banned,
            Self::InvalidInput(_) => ErrorCode::InvalidInput,
            Self::NotFound => ErrorCode::NotFound,
            Self::InviteInvalid(_) => ErrorCode::InviteInvalid,
            Self::CharacterCapReached(_) => ErrorCode::InvalidInput,
            Self::Internal(_) => ErrorCode::Internal,
        }
    }

    pub fn user_msg(&self) -> String {
        match self {
            Self::Internal(_) => "internal server error".into(),
            other => other.to_string(),
        }
    }
}

// Convenience conversions from sqlx errors.
impl From<sqlx::Error> for AuthError {
    fn from(e: sqlx::Error) -> Self {
        AuthError::Internal(anyhow::Error::from(e))
    }
}

impl From<argon2::password_hash::Error> for AuthError {
    fn from(e: argon2::password_hash::Error) -> Self {
        AuthError::Internal(anyhow::anyhow!("password hash error: {e}"))
    }
}

pub type AuthResult<T> = Result<T, AuthError>;

/// What the world's persistence can fail with: the saves and loads, corpses,
/// the item ledger, the GM audit, the ban sweep. Kept apart from `AuthError`,
/// the auth service's player-facing type, so a failed save is never read as a
/// login outcome. The auth service converts it with `?` (a missing row stays
/// `NotFound`, anything else is `Internal`).
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// The row asked for does not exist (a deleted character, say).
    #[error("not found")]
    NotFound,
    #[error("database: {0}")]
    Sqlx(#[from] sqlx::Error),
}

pub type DbResult<T> = Result<T, DbError>;

impl From<DbError> for AuthError {
    fn from(e: DbError) -> Self {
        match e {
            DbError::NotFound => AuthError::NotFound,
            DbError::Sqlx(e) => AuthError::Internal(anyhow::Error::from(e)),
        }
    }
}
