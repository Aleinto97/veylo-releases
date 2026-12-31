//! How a part of Java is named: `30 android/view/Window.getInsetsController()Landroid/view/WindowInsetsController;`.

use std::ffi::CString;

/// A method (or a field) in its class.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Name {
    /// The first Android that has it, where that is a later one than Veylo needs.
    pub since: i32,
    pub class: &'static str,
    pub name: &'static str,
    /// What goes to a method and comes from it (`(I)V`), or what a field is (`I`).
    pub kinds: &'static str,
}
pub fn parse(line: &'static str) -> Option<Name> {
    let (since, line) = match line.split_once(' ') {
        Some((since, line)) => (since.parse().ok()?, line),
        None => (0, line),
    };
    let (class, rest) = line.split_once('.')?;
    let (name, kinds) = match rest.split_once(':') {
        Some(field) => field,
        None => rest.split_at(rest.find('(')?),
    };
    Some(Name {
        since,
        class,
        name,
        kinds,
    })
}
/// As C wants a name.
pub fn c(name: &str) -> CString {
    CString::new(name).unwrap_or_default()
}
