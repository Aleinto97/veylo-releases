//! Answers that are read by whoever asked, on their own thread.

use crate::answer::Answer;
use crate::error::{At, Error, Result};
use crate::{HeaderMap, StatusCode};
use std::io::{self, ErrorKind, Read};
use veylo_base::url::Url;

/// An answer: what stands before the body, and the body to read. (A server that says nothing for longer than it
/// may is an error of the kind `TimedOut`.)
pub struct Response {
    answer: Box<Answer>,
    length: Option<u64>,
}
impl Response {
    pub(crate) fn new(answer: Answer) -> Self {
        let length = answer.body.length();
        let answer = Box::new(answer);
        Self { answer, length }
    }
    pub fn status(&self) -> StatusCode {
        self.answer.head.status
    }
    pub fn headers(&self) -> &HeaderMap {
        &self.answer.head.headers
    }
    /// Where it came from in the end.
    pub fn url(&self) -> &Url {
        &self.answer.url
    }
    /// How long the body is, if that is known. (Nothing, where none can come.)
    pub fn content_length(&self) -> Option<u64> {
        self.length
    }
    /// An answer that says no is an error.
    pub fn error_for_status(self) -> Result<Self> {
        let status = self.status();
        match status.is_client_error() || status.is_server_error() {
            true => Err(Error::of(status)),
            false => Ok(self),
        }
    }
    /// All of the body.
    pub fn bytes(mut self) -> Result<Vec<u8>> {
        let mut all = Vec::new();
        let read = self.read_to_end(&mut all);
        read.map_err(|e| Error::io(At::Body, &e))?;
        Ok(all)
    }
    pub fn text(self) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.bytes()?).into_owned())
    }
}
impl Read for Response {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        self.answer.body.read(into).map_err(|e| match e.kind() {
            // (What a socket says when its time is over depends on the system.)
            ErrorKind::WouldBlock => ErrorKind::TimedOut.into(),
            _ => e,
        })
    }
}
impl std::fmt::Debug for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Response({})", self.status())
    }
}
