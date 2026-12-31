//! Windows on Linux: Wayland's, or those of an X server.

mod keys;
mod pipe;
mod wake;
mod wayland;
mod x11;
mod xkb;

use crate::{Create, Failed, Look};

/// Opens a window where the environment says there is somebody to show it, and runs the app in it until it is closed.
pub fn run(look: &Look, create: Create<'_>) -> Result<(), Failed> {
    let is_set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let mut create = Some(create);
    if !is_set("WAYLAND_DISPLAY") && !is_set("WAYLAND_SOCKET") {
        return x11::run(look, &mut create);
    }
    match wayland::run(look, &mut create) {
        // (There may be an X server as well, for whatever cannot speak to the other.)
        Err(Failed::None(why)) if create.is_some() && is_set("DISPLAY") => {
            eprintln!("veylo: {why}; asking the X server");
            x11::run(look, &mut create)
        }
        done => done,
    }
}
