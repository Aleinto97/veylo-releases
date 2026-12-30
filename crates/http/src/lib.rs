//! HTTP for all of Veylo: one client of our own, on threads, with rustls for the secret.
//!
//! [`Client::builder`] begins it. [`RequestBuilder::send`] is for tasks, [`RequestBuilder::send_here`] for a
//! thread that reads the answer itself (the player's do). TLS trusts Mozilla's roots on every system alike.
//! [`place`] says where an address may lead: whoever follows one that somebody else wrote asks it.

mod answer;
mod client;
mod connect;
mod connection;
mod error;
pub mod header;
pub mod here;
pub mod json;
mod names;
pub mod packed;
mod place;
mod pool;
mod proxy;
#[cfg(any(test, fuzzing))]
pub mod said;
mod secure;
mod status;
#[cfg(test)]
mod tests;
mod wire;

pub use answer::Response;
pub use client::{Client, ClientBuilder, IntoUrl, Redirects, RequestBuilder};
pub use error::{Error, Result};
pub use header::{HeaderMap, HeaderName, HeaderValue};
pub use names::ask_the_router_too;
pub use place::{ip_place, is_here, may_follow, may_lead, may_name, place_of, Place};
pub use status::{Method, StatusCode};
