//! The picture test's eye on the screen (macOS, a child of `picture_test.rs`). A picture on the
//! system video layer under the UI is composited by the window server, not drawn by the
//! renderer, so the renderer's own read-back cannot see it: `screencapture` can.

use std::path::Path;
use std::process::Command;

/// The main screen as RGBA with its width and height, also written to `path` (PNG). The
/// window must be on that screen and not covered; CI's runner has one screen and one window.
pub(super) fn capture(path: &Path) -> Result<(Vec<u8>, usize, usize), String> {
    let _ = std::fs::remove_file(path);
    let status = Command::new("/usr/sbin/screencapture")
        .args(["-x", "-t", "png"])
        .arg(path)
        .status()
        .map_err(|e| format!("screencapture did not start: {e}"))?;
    if !status.success() {
        return Err(format!("screencapture failed ({status})"));
    }
    let shot = image::ImageReader::open(path)
        .and_then(|r| r.with_guessed_format())
        .map_err(|e| format!("the screen capture cannot be opened: {e}"))?
        .decode()
        .map_err(|e| format!("the screen capture cannot be read: {e}"))?
        .to_rgba8();
    let (w, h) = shot.dimensions();
    Ok((shot.into_raw(), w as usize, h as usize))
}

/// The size of the colour-bar picture fitted in a window of `window` pixels.
pub(super) fn fitted(window: (f32, f32)) -> (f32, f32) {
    let aspect = veylo_picture_check::WIDTH as f32 / veylo_picture_check::HEIGHT as f32;
    if window.0 / window.1 > aspect {
        (window.1 * aspect, window.1)
    } else {
        (window.0, window.0 / aspect)
    }
}
