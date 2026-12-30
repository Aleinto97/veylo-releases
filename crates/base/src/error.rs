//! What went wrong, in words, with what was being done when it did.

use std::error::Error as Any;
use std::fmt;

/// An error of any kind, and what was being done, the last thing said first.
pub struct Error(Box<Inside>);
struct Inside {
    /// Said on the way out, the last one last.
    doing: Vec<String>,
    what: What,
}
enum What {
    Said(String),
    Error(Box<dyn Any + Send + Sync>),
}
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    /// An error that is only words.
    pub fn said(words: impl fmt::Display) -> Self {
        Self::of(What::Said(words.to_string()))
    }
    /// One of a kind that can be asked for again ([`Error::downcast_ref`]).
    pub fn new(e: impl Any + Send + Sync + 'static) -> Self {
        Self::of(What::Error(Box::new(e)))
    }
    fn of(what: What) -> Self {
        let doing = Vec::new();
        Self(Box::new(Inside { doing, what }))
    }
    /// The same with what was being done.
    pub fn context(mut self, doing: impl fmt::Display) -> Self {
        self.0.doing.push(doing.to_string());
        self
    }
    /// The error itself, if it is one of that kind, whatever was being done.
    pub fn downcast_ref<T: Any + 'static>(&self) -> Option<&T> {
        match &self.0.what {
            What::Error(e) => e.downcast_ref(),
            What::Said(_) => None,
        }
    }
    pub fn is<T: Any + 'static>(&self) -> bool {
        self.downcast_ref::<T>().is_some()
    }
    fn whole(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for doing in self.0.doing.iter().rev() {
            write!(f, "{doing}: ")?;
        }
        match &self.0.what {
            What::Said(what) => f.write_str(what),
            What::Error(e) => {
                write!(f, "{e}")?;
                let mut behind = e.source();
                while let Some(e) = behind {
                    write!(f, ": {e}")?;
                    behind = e.source();
                }
                Ok(())
            }
        }
    }
}
/// The last thing that was said of it. `{:#}` is all of it, down to where it began.
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if f.alternate() {
            return self.whole(f);
        }
        match (self.0.doing.last(), &self.0.what) {
            (Some(said), _) | (None, What::Said(said)) => f.write_str(said),
            (None, What::Error(e)) => fmt::Display::fmt(e, f),
        }
    }
}
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.whole(f)
    }
}
impl<E: Any + Send + Sync + 'static> From<E> for Error {
    fn from(e: E) -> Self {
        Self::new(e)
    }
}

/// Says what was being done when something went wrong, or was not there.
pub trait Context<T> {
    fn context(self, doing: impl fmt::Display) -> Result<T>;
    fn with_context<S: fmt::Display>(self, doing: impl FnOnce() -> S) -> Result<T>;
}
impl<T, E: Into<Error>> Context<T> for std::result::Result<T, E> {
    fn context(self, doing: impl fmt::Display) -> Result<T> {
        self.with_context(|| doing)
    }
    fn with_context<S: fmt::Display>(self, doing: impl FnOnce() -> S) -> Result<T> {
        self.map_err(|e| e.into().context(doing()))
    }
}
impl<T> Context<T> for Option<T> {
    fn context(self, what: impl fmt::Display) -> Result<T> {
        self.ok_or_else(|| Error::said(what))
    }
    fn with_context<S: fmt::Display>(self, what: impl FnOnce() -> S) -> Result<T> {
        self.ok_or_else(|| Error::said(what()))
    }
}

/// An error in words: a text with the program's values in it, or anything that can be told in words.
#[macro_export]
macro_rules! error {
    ($words:literal $($more:tt)*) => {
        $crate::error::Error::said(::std::format_args!($words $($more)*))
    };
    ($what:expr) => {
        $crate::error::Error::said($what)
    };
}
/// Ends with an error in words.
#[macro_export]
macro_rules! bail {
    ($($words:tt)+) => {
        return ::std::result::Result::Err($crate::error!($($words)+))
    };
}
/// Ends with an error in words unless something is so.
#[macro_export]
macro_rules! ensure {
    ($so:expr $(,)?) => {
        $crate::ensure!($so, "not so: {}", ::std::stringify!($so))
    };
    ($so:expr, $($words:tt)+) => {
        if !$so {
            $crate::bail!($($words)+);
        }
    };
}
// (The macros by the path of this module.)
pub use crate::{bail, ensure, error};

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    struct Told(u32);
    impl fmt::Display for Told {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "told {}", self.0)
        }
    }
    impl Any for Told {}
    #[derive(Debug)]
    struct Behind(Told);
    impl fmt::Display for Behind {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("in front")
        }
    }
    impl Any for Behind {
        fn source(&self) -> Option<&(dyn Any + 'static)> {
            Some(&self.0)
        }
    }

    #[test]
    fn an_error_says_the_last_thing_and_all_of_it() {
        let e: Result<()> = Err(Behind(Told(7))).context("reading").context("starting");
        let e = e.unwrap_err();
        assert_eq!(e.to_string(), "starting");
        assert_eq!(format!("{e:#}"), "starting: reading: in front: told 7");
        assert_eq!(format!("{e:?}"), "starting: reading: in front: told 7");
        assert!(e.is::<Behind>() && !e.is::<Told>());
        assert_eq!(Error::from(Told(3)).downcast_ref(), Some(&Told(3)));
        assert_eq!(Error::new(Told(3)).to_string(), "told 3");
    }
    #[test]
    fn errors_in_words() {
        fn try_it(n: u32) -> Result<u32> {
            ensure!(n > 1, "{n} is too little");
            ensure!(n < 9, "that is too much: {}", n);
            if n == 5 {
                bail!("not five");
            }
            let words = String::from("not six either");
            if n == 6 {
                return Err(error!(words));
            }
            None.context("nothing there")?;
            Ok(n)
        }
        let says = |n| try_it(n).unwrap_err().to_string();
        assert_eq!(says(1), "1 is too little");
        assert_eq!(says(10), "that is too much: 10");
        assert_eq!(
            (says(5), says(6)),
            ("not five".into(), "not six either".into())
        );
        assert_eq!(says(3), "nothing there");
        let e = "x"
            .parse::<u32>()
            .with_context(|| format!("a number of {}", 3));
        assert_eq!(e.unwrap_err().to_string(), "a number of 3");
    }
}
