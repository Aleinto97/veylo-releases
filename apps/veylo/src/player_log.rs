//! What the player says of itself (the `log` crate's lines), redacted, beside what the app prints: on
//! the terminal, in Android's log, in the LG app's file. A shader the graphics driver refused or a
//! decoder that gave up then leaves a trace, instead of a film that only looks wrong.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

/// How often one line of code may speak: what goes wrong with every picture need not say so each
/// time.
const MOST: u32 = 5;

struct PlayerLog {
    /// Up to this level, and `chatty` for the parts of the LG player a test build listens to.
    most: log::LevelFilter,
    chatty: log::LevelFilter,
    /// How often each line of code spoke; none is counted where every line is wanted.
    said: Option<Mutex<HashMap<(String, u32), u32>>>,
    began: Instant,
}

/// Listens to the player from here on: to its warnings, and on an LG television, where the log is all
/// there is to go by, to its notes too.
pub fn listen() {
    static LOG: OnceLock<PlayerLog> = OnceLock::new();
    let log =
        LOG.get_or_init(|| PlayerLog::new(cfg!(feature = "webos"), cfg!(feature = "webos-dev")));
    if log::set_logger(log).is_ok() {
        log::set_max_level(log.most.max(log.chatty));
    }
}

impl PlayerLog {
    fn new(notes: bool, all: bool) -> Self {
        let most = match notes {
            true => log::LevelFilter::Info,
            false => log::LevelFilter::Warn,
        };
        Self {
            most,
            chatty: if all { log::LevelFilter::Trace } else { most },
            said: (!notes).then(Default::default),
            began: Instant::now(),
        }
    }

    /// Whether this line of code may still speak, which counts.
    fn may_speak(&self, record: &log::Record<'_>) -> bool {
        let Some(said) = &self.said else {
            return true;
        };
        let at = (record.target().to_owned(), record.line().unwrap_or(0));
        let mut said = said.lock().unwrap_or_else(PoisonError::into_inner);
        let times = said.entry(at).or_default();
        *times += 1;
        *times <= MOST
    }
}

impl log::Log for PlayerLog {
    fn enabled(&self, m: &log::Metadata<'_>) -> bool {
        let heard = ["veylo_player::hwdec::starfish", "veylo_player::io"];
        let most = match heard.iter().any(|t| m.target().starts_with(t)) {
            true => self.chatty,
            false => self.most,
        };
        m.level() <= most && m.target().starts_with("veylo_player")
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) && self.may_speak(record) {
            eprintln!(
                "{:9.3} player: {}",
                self.began.elapsed().as_secs_f64(),
                crate::backend::redact_diagnostic(&record.args().to_string())
            );
        }
    }

    fn flush(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::{Level, Log, Metadata, Record};

    #[test]
    fn warnings_of_the_player_are_heard_a_few_times_each() {
        listen();
        assert!(log::max_level() >= log::LevelFilter::Warn);
        let hears = |l: &PlayerLog, target: &str, level| {
            l.enabled(&Metadata::builder().target(target).level(level).build())
        };
        let usual = PlayerLog::new(false, false);
        assert!(hears(
            &usual,
            "veylo_player::render::dmabuf_egl",
            Level::Warn
        ));
        assert!(!hears(&usual, "veylo_player::render", Level::Info));
        assert!(!hears(&usual, "wgpu_core::device", Level::Error));
        let set = PlayerLog::new(true, false);
        assert!(hears(&set, "veylo_player::engine", Level::Info));
        assert!(!hears(&set, "veylo_player::io::http", Level::Debug));
        let test_build = PlayerLog::new(true, true);
        assert!(hears(&test_build, "veylo_player::io::http", Level::Trace));
        assert!(!hears(&test_build, "veylo_player::engine", Level::Debug));

        let line = |n| {
            Record::builder()
                .target("veylo_player::render")
                .line(Some(n))
                .build()
        };
        let heard = |l: &PlayerLog, n| (0..20).filter(|_| l.may_speak(&line(n))).count();
        assert_eq!(heard(&usual, 7), MOST as usize);
        assert_eq!(heard(&usual, 8), MOST as usize);
        assert_eq!(heard(&set, 7), 20);
    }
}
