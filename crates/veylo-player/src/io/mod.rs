//! Byte sources for demuxers: local files and HTTP Range streaming.
//!
//! Anything implementing [`crate::ReadSeek`] can feed a demuxer:
//! [`std::fs::File`] for local media and [`http::HttpRangeReader`] for
//! `http://` / `https://` sources (see [`crate::demux::open_source`]).
//! [`disk_cache::DiskCache`] is the optional on-disk ring cache behind the
//! reader's RAM cache, and [`http::HttpStatsHandle`] reads live network and
//! cache figures after the reader has been handed to a demuxer.

mod cookies;
pub mod disk_cache;
pub mod film;
pub mod http;
mod space;
pub mod net;

#[cfg(test)]
pub(crate) mod test_server;

pub(crate) use cookies::Cookies;
pub use disk_cache::{cache_root, set_cache_root, DiskCache};
pub use film::{FilmFile, Mark};
pub use http::{prewarm_head, HttpConfig, HttpRangeReader, HttpStats, HttpStatsHandle};
pub use net::CancelToken;
pub use space::{free_space, KEEP_FREE};
