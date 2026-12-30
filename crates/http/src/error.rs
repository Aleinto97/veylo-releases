//! Why a request came to nothing. The address is never told: it may hold a key.

use crate::StatusCode;
use std::fmt;
use std::io;

pub type Result<T> = std::result::Result<T, Error>;

/// Where it went wrong, and why.
#[derive(Clone, Debug)]
pub struct Error {
    at: At,
    is_timeout: bool,
    why: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum At {
    /// It could not be sent as it was.
    Asking,
    /// On the way to the server.
    Way,
    /// Between the request and the answer's first lines.
    Answer,
    Body,
    Redirect,
    /// The server answered, and said no.
    Status(StatusCode),
}
impl Error {
    pub(crate) fn new(at: At, why: impl Into<String>) -> Self {
        let (why, is_timeout) = (why.into(), false);
        Self {
            at,
            is_timeout,
            why,
        }
    }
    pub(crate) fn late(at: At) -> Self {
        Self {
            is_timeout: true,
            ..Self::new(at, "it took too long")
        }
    }
    pub(crate) fn io(at: At, e: &io::Error) -> Self {
        // (What a socket says when its time is over depends on the system.)
        match e.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Self::late(at),
            _ => Self::new(at, e.to_string()),
        }
    }
    pub(crate) fn of(status: StatusCode) -> Self {
        Self::new(At::Status(status), String::new())
    }

    /// It took longer than it may.
    pub fn is_timeout(&self) -> bool {
        self.is_timeout
    }
    /// The server was not reached.
    pub fn is_connect(&self) -> bool {
        self.at == At::Way
    }
    /// The server was not reached, or it did not answer.
    pub fn is_request(&self) -> bool {
        matches!(self.at, At::Way | At::Answer)
    }
    /// The answer broke off.
    pub fn is_body(&self) -> bool {
        self.at == At::Body
    }
    pub fn is_redirect(&self) -> bool {
        self.at == At::Redirect
    }
    /// What the server said, where it is an error that it said this.
    pub fn status(&self) -> Option<StatusCode> {
        match self.at {
            At::Status(status) => Some(status),
            _ => None,
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.at {
            At::Asking => "no request to send",
            At::Way => "the server was not reached",
            At::Answer => "no answer",
            At::Body => "the answer broke off",
            At::Redirect => "sent on to nowhere",
            At::Status(status) => return write!(f, "HTTP {status}"),
        };
        write!(f, "{what}: {}", self.why)
    }
}
impl std::error::Error for Error {}
