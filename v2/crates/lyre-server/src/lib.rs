//! Everything that crosses the network.
//!
//! Only original files are ever requested. There is no bitrate cap to forget
//! about: if the engine can't decode a file, playback fails visibly instead of
//! turning into an MP3.

pub mod api;
pub mod cache;
pub mod socket;

pub use api::{
    Account, Client, Credentials, ItemPage, ListenReport, Page, PlaybackReport, ServerInfo,
};
pub use cache::{AudioCache, RemoteFile};
pub use socket::{Socket, SocketEvent};

#[derive(Debug, Clone, thiserror::Error)]
pub enum ServerError {
    #[error("the server can't be reached: {0}")]
    Unreachable(String),
    /// Sign in again.
    #[error("the sign-in is no longer valid")]
    Unauthorized,
    #[error("the user name or password is wrong")]
    BadCredentials,
    #[error("this account isn't allowed to do that")]
    Forbidden,
    #[error("not found on the server")]
    NotFound,
    /// Someone else changed it first; reload and try again.
    #[error("it changed on the server in the meantime")]
    Conflict,
    #[error("the server answered {status}: {message}")]
    Status { status: u16, message: String },
    #[error("the server's answer made no sense: {0}")]
    Malformed(String),
}

impl ServerError {
    /// True when the same request may work later without any change.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Unreachable(_) => true,
            Self::Status { status, .. } => matches!(status, 408 | 429 | 500..=599),
            _ => false,
        }
    }
}

pub type Result<T> = std::result::Result<T, ServerError>;
