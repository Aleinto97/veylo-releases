//! A real window of Windows' or a Mac's, on the desktop this runs on: what is drawn in it is read back, and what
//! happens to it is told to the app. (Without the usual frame of tests: a Mac has windows on its main thread alone.)

#[cfg(any(windows, target_os = "macos"))]
mod real;

fn main() {
    #[cfg(any(windows, target_os = "macos"))]
    real::a_window_is_drawn_in_and_tells_what_happens_to_it();
}
