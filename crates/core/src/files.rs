//! Files that others may be at.

use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

/// Gives a file another name, in the place of whatever had it. On Windows that fails for as long as somebody else
/// has either of them open (a virus scanner, the indexer), which is over in a moment: it is tried again for a
/// second there.
pub(crate) fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let attempts = if cfg!(windows) { 10 } else { 1 };
    let mut attempt = 1;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if attempt < attempts && e.kind() == ErrorKind::PermissionDenied => {
                std::thread::sleep(Duration::from_millis(20 * attempt));
                attempt += 1;
            }
            done => return done,
        }
    }
}
