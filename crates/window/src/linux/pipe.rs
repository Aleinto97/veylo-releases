//! What other programs hand over, in a pipe and as a list of files.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Nobody pastes more than this.
const MOST: usize = 16 << 20;

/// The end to read from, and the one to write into.
pub fn pipe() -> Option<(OwnedFd, OwnedFd)> {
    let mut ends = [0; 2];
    // SAFETY: room for two files, which are ours alone then.
    unsafe {
        let is_made = libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) == 0;
        is_made.then(|| (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])))
    }
}
/// All that comes, if it comes in time.
pub fn read(from: OwnedFd, time: Duration) -> Option<Vec<u8>> {
    let end = Instant::now() + time;
    let mut all = Vec::new();
    let mut buffer = vec![0_u8; 64 << 10];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let mut look = libc::pollfd {
            fd: from.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one file to look at, and a buffer as long as it says.
        let count = unsafe {
            match libc::poll(&mut look, 1, left.as_millis() as i32) {
                1.. => libc::read(from.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()),
                0 => return None,
                _ => -1,
            }
        };
        match count {
            0 => return Some(all),
            1.. => all.extend_from_slice(&buffer[..count.cast_unsigned()]),
            _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
            _ => return None,
        }
        if all.len() > MOST {
            return None;
        }
    }
}
/// The files a `text/uri-list` names, as far as they are here.
pub fn files(list: &[u8]) -> Vec<PathBuf> {
    let lines = list.split(|byte| matches!(byte, b'\r' | b'\n'));
    let paths = lines.filter_map(|line| {
        let rest = line.strip_prefix(b"file:")?;
        // `file:///a`, `file://this-computer/a` or `file:/a`.
        let path = match rest.strip_prefix(b"//") {
            Some(rest) => &rest[rest.iter().position(|byte| *byte == b'/')?..],
            None => rest,
        };
        let path = veylo_base::url::unescaped(std::str::from_utf8(path).ok()?);
        let path: std::ffi::OsString = std::os::unix::ffi::OsStringExt::from_vec(path);
        Some(PathBuf::from(path)).filter(|path| path.is_absolute())
    });
    paths.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_list_names_files() {
        let list = b"# somebody's\r\nfile:///home/a%20b/caf%C3%A9.mkv\r\nhttps://a.b/c\r\nfile://here/c%25.mp4\r\nfile:/d\r\nfile:e\r\nfile://f\r\n";
        let paths = files(list);
        let paths: Vec<_> = paths.iter().map(|path| path.to_str().unwrap()).collect();
        assert_eq!(paths, ["/home/a b/café.mkv", "/c%.mp4", "/d"]);
        assert!(files(b"").is_empty() && files(&[0xff; 100]).is_empty());
    }
    #[test]
    fn a_pipe_is_read_to_its_end_and_not_for_ever() {
        let (from, to) = pipe().unwrap();
        let mut to = std::fs::File::from(to);
        let write = std::thread::spawn(move || to.write_all(&[7; 300_000]).unwrap());
        assert_eq!(read(from, Duration::from_secs(20)), Some(vec![7; 300_000]));
        write.join().unwrap();
        let (from, _to) = pipe().unwrap();
        assert_eq!(read(from, Duration::from_millis(20)), None);
    }
}
