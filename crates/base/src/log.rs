//! What the parts of Veylo say of themselves, for whoever listens: `log::warn!("the decoder gave up: {e}")`.
//! Without a listener nothing is made of the words.

use std::fmt;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

/// How much something matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error = 1,
    Warn,
    Info,
    Debug,
    Trace,
}
impl Level {
    const ALL: [Self; 5] = [
        Self::Error,
        Self::Warn,
        Self::Info,
        Self::Debug,
        Self::Trace,
    ];
    /// By its name, in letters of any size.
    pub fn named(name: &str) -> Option<Self> {
        let is_it = |level: &Self| level.to_string().eq_ignore_ascii_case(name.trim());
        Self::ALL.into_iter().find(is_it)
    }
}
impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
            Self::Trace => "TRACE",
        })
    }
}

/// Something that is said.
#[derive(Clone, Copy)]
pub struct Said<'a> {
    pub level: Level,
    /// The part of Veylo that says it (a module, unless it names itself otherwise).
    pub part: &'a str,
    /// The line of code.
    pub line: u32,
    pub words: fmt::Arguments<'a>,
}
/// Hears what is said.
pub trait Listener: Sync {
    fn hear(&self, said: &Said<'_>);
}

static LISTENER: OnceLock<&'static dyn Listener> = OnceLock::new();
/// The least that matters and is still handed on; nothing while nobody listens.
static MOST: AtomicU8 = AtomicU8::new(0);

/// From here on `listener` hears all that matters as much as `most`, or more. Only the first one is ever heard:
/// whether it was this one.
pub fn listen(listener: &'static dyn Listener, most: Level) -> bool {
    let first = LISTENER.set(listener).is_ok();
    if first {
        MOST.store(most as u8, Ordering::Release);
    }
    first
}
/// From here on it is printed, on the standard error: for programs that try things out.
pub fn print(most: Level) {
    struct Printer;
    impl Listener for Printer {
        fn hear(&self, said: &Said<'_>) {
            eprintln!("{:5} {}: {}", said.level, said.part, said.words);
        }
    }
    listen(&Printer, most);
}
/// Whether somebody hears what matters so much.
pub fn is_heard(level: Level) -> bool {
    level as u8 <= MOST.load(Ordering::Acquire)
}
/// (For the macros.)
#[doc(hidden)]
pub fn say(level: Level, part: &str, line: u32, words: fmt::Arguments<'_>) {
    if let Some(listener) = LISTENER.get() {
        listener.hear(&Said {
            level,
            part,
            line,
            words,
        });
    }
}

/// Says something that matters so much.
#[macro_export]
macro_rules! log_say {
    ($level:ident, target: $part:expr, $($words:tt)+) => {
        if $crate::log::is_heard($crate::log::Level::$level) {
            $crate::log::say(
                $crate::log::Level::$level, $part, ::std::line!(), ::std::format_args!($($words)+),
            );
        }
    };
    ($level:ident, $($words:tt)+) => {
        $crate::log_say!($level, target: ::std::module_path!(), $($words)+)
    };
}
/// Something is lost.
#[macro_export]
macro_rules! log_error { ($($words:tt)+) => { $crate::log_say!(Error, $($words)+) }; }
/// Something is not as it should be, and goes on.
#[macro_export]
macro_rules! log_warn { ($($words:tt)+) => { $crate::log_say!(Warn, $($words)+) }; }
#[macro_export]
macro_rules! log_info { ($($words:tt)+) => { $crate::log_say!(Info, $($words)+) }; }
#[macro_export]
macro_rules! log_debug { ($($words:tt)+) => { $crate::log_say!(Debug, $($words)+) }; }
#[macro_export]
macro_rules! log_trace { ($($words:tt)+) => { $crate::log_say!(Trace, $($words)+) }; }
pub use crate::{
    log_debug as debug, log_error as error, log_info as info, log_trace as trace, log_warn as warn,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log;
    use std::sync::Mutex;

    #[test]
    fn what_is_said_is_heard_by_whoever_listens() {
        struct Ear(Mutex<Vec<String>>);
        impl Listener for Ear {
            fn hear(&self, said: &Said<'_>) {
                let Said {
                    level, part, words, ..
                } = said;
                assert!(said.line > 0);
                self.0
                    .lock()
                    .unwrap()
                    .push(format!("{level:5} {part}: {words}"));
            }
        }
        static EAR: Ear = Ear(Mutex::new(Vec::new()));
        log::warn!("nobody hears this");
        assert!(!is_heard(Level::Error));
        assert!(listen(&EAR, Level::Info));
        assert!(!listen(&EAR, Level::Trace), "only the first one");
        assert_eq!(Level::named(" debug"), Some(Level::Debug));
        assert_eq!(Level::named("all"), None);
        let n = 7;
        log::warn!("{n} pictures of {}", 9);
        log::info!(target: "somebody", "a note");
        log::debug!("too much");
        log::error!("lost",);
        let heard = EAR.0.lock().unwrap().clone();
        let here = "veylo_base::log::tests";
        assert_eq!(
            heard,
            [
                format!("WARN  {here}: 7 pictures of 9"),
                "INFO  somebody: a note".into(),
                format!("ERROR {here}: lost"),
            ]
        );
    }
}
