pub mod allowlist;
pub mod auth;
pub mod config;
pub mod imap;
pub mod imap_parse;
pub mod message;
pub mod smtp;
pub mod tls;


use std::fmt;
use std::time::Duration;

pub use allowlist::{ALLOW_RCPT_ENV, Refused, allow_recipients};
pub use auth::{lookup_netrc, match_pass_entry, pass_show, resolve_password};
pub use config::{
    AccountConfig, ConfigureParams, ImapConfig, SecretString, SmtpConfig, SyncMode, TlsMode,
};
pub use imap::{FlagOp, ImapClient, TimeoutControl};
pub use imap_parse::{
    AppendUid, IdleEvent, MailboxInfo, MessageHeaderInfo, SelectedMailbox, UntaggedEvent,
};
pub use message::{ParsedEnvelope, extract_addresses, parse_envelope, prepare_smtp_data};
pub use smtp::{
    SendReceipt, SmtpCapabilities, SmtpClient, SmtpReply, send_message, send_message_with_allowlist,
    send_raw_message,
};
pub use tls::TlsStream;

/// Protocol error classification matching `doc/mail-protocol.org`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Refused,
    Auth,
    Network,
    Smtp,
    Imap,
    Config,
}

impl ErrorKind {
    /// Wire error kind name used in JSON-RPC error `data.kind`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::Auth => "auth",
            Self::Network => "network",
            Self::Smtp => "smtp",
            Self::Imap => "imap",
            Self::Config => "config",
        }
    }
}

/// Error returned by the SMTP, IMAP, TLS, credential, and allowlist clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetError {
    pub kind: ErrorKind,
    pub message: String,
}

impl NetError {
    #[must_use]
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn refused(err: &Refused) -> Self {
        Self::new(ErrorKind::Refused, err.to_string())
    }
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.as_str(), self.message)
    }
}

impl std::error::Error for NetError {}

/// Socket connect/read/write timeouts for blocking network operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetTimeouts {
    pub connect: Duration,
    pub read: Duration,
    pub write: Duration,
}

impl Default for NetTimeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(20),
            read: Duration::from_secs(30),
            write: Duration::from_secs(30),
        }
    }
}
