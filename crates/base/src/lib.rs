//! What every part of Veylo needs and the standard library does not have, each a module of its own.

pub mod base64;
pub mod channel;
#[cfg(windows)]
pub mod com;
pub mod dates;
pub mod error;
#[cfg(windows)]
pub mod graphics;
pub mod inflate;
#[cfg(any(target_os = "android", test))]
pub mod java;
pub mod json;
pub mod letters;
pub mod library;
pub mod log;
pub mod mapped;
#[cfg(target_os = "macos")]
pub mod objc;
pub mod pattern;
pub mod qr;
pub mod task;
pub mod temp;
#[cfg(unix)]
pub mod unix;
pub mod url;

/// `#[veylo_base::async_test]` makes a test of an `async fn`. With `(timeless)` its clock stands still, and goes on
/// to the next time that is waited for whenever there is nothing else to do; with `(threads)` there are four.
pub use veylo_base_macros::async_test;
// (Its own tests use the macros by this name, too.)
#[cfg(test)]
extern crate self as veylo_base;
