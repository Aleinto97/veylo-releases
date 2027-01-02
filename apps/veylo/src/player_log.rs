//! What the player says of itself (`log::warn!` and the like), redacted, beside what the app prints: on
//! the terminal, in Android's log, in the LG app's file. A shader the graphics driver refused or a
//! decoder that gave up then leaves a trace, instead of a film that only looks wrong.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;
use veylo_base::log::{self, Level, Said};

/// How often one line of code may speak: what goes wrong with every picture need not say so each
/// time.
const MOST: u32 = 5;

struct PlayerLog {
    /// Up to this level, and `chatty` for the parts of the LG player a test build listens to.
    most: Level,
    chatty: Level,
    /// Every part of it is as chatty.
    whole: bool,
    /// How often each line of code spoke; none is counted where every line is wanted.
    said: Option<Mutex<HashMap<(String, u32), u32>>>,
    began: Instant,
}

/// Listens to the player from here on: to its warnings, and on an LG television, where the log is all
/// there is to go by, to its notes too.
pub fn listen() {
    static LOG: OnceLock<PlayerLog> = OnceLock::new();
    // (The benchmark hears it all if somebody asks: VEYLO_BENCH_TOLD.)
    let told = cfg!(feature = "bench") && std::env::var_os("VEYLO_BENCH_TOLD").is_some();
    let (notes, all) = (cfg!(feature = "webos"), cfg!(feature = "webos-dev"));
    let log = LOG.get_or_init(|| PlayerLog {
        whole: told,
        ..PlayerLog::new(notes || told, all || told)
    });
    log::listen(log, log.most.max(log.chatty));
}

impl PlayerLog {
    fn new(notes: bool, all: bool) -> Self {
        let most = if notes { Level::Info } else { Level::Warn };
        Self {
            most,
            chatty: if all { Level::Trace } else { most },
            whole: false,
            said: (!notes).then(Default::default),
            began: Instant::now(),
        }
    }

    /// Whether this line of code may still speak, which counts.
    fn may_speak(&self, part: &str, line: u32) -> bool {
        let Some(said) = &self.said else {
            return true;
        };
        let mut said = said.lock().unwrap_or_else(PoisonError::into_inner);
        let times = said.entry((part.to_owned(), line)).or_default();
        *times += 1;
        *times <= MOST
    }
    fn hears(&self, part: &str, level: Level) -> bool {
        let heard = ["veylo_player::hwdec::starfish", "veylo_player::io"];
        let most = match self.whole || heard.iter().any(|of| part.starts_with(of)) {
            true => self.chatty,
            false => self.most,
        };
        level <= most && part.starts_with("veylo_player")
    }
}

impl log::Listener for PlayerLog {
    fn hear(&self, said: &Said<'_>) {
        if self.hears(said.part, said.level) && self.may_speak(said.part, said.line) {
            eprintln!(
                "{:9.3} player: {}",
                self.began.elapsed().as_secs_f64(),
                crate::backend::redact_diagnostic(&said.words.to_string())
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warnings_of_the_player_are_heard_a_few_times_each() {
        listen();
        assert!(log::is_heard(Level::Warn));
        let usual = PlayerLog::new(false, false);
        assert!(usual.hears("veylo_player::render::dmabuf_egl", Level::Warn));
        assert!(!usual.hears("veylo_player::render", Level::Info));
        assert!(!usual.hears("veylo::art", Level::Error));
        let set = PlayerLog::new(true, false);
        assert!(set.hears("veylo_player::engine", Level::Info));
        assert!(!set.hears("veylo_player::io::http", Level::Debug));
        let test_build = PlayerLog::new(true, true);
        assert!(test_build.hears("veylo_player::io::http", Level::Trace));
        assert!(!test_build.hears("veylo_player::engine", Level::Debug));

        let part = "veylo_player::render";
        let heard = |l: &PlayerLog, line| (0..20).filter(|_| l.may_speak(part, line)).count();
        assert_eq!(heard(&usual, 7), MOST as usize);
        assert_eq!(heard(&usual, 8), MOST as usize);
        assert_eq!(heard(&set, 7), 20);
    }
}
