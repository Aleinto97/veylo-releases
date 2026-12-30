//! Folders and files for a while, gone with whoever has them.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// A folder of its own, where the system keeps such.
#[derive(Debug)]
pub struct Folder(PathBuf);
pub fn folder() -> io::Result<Folder> {
    new(|path| {
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut folder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
        folder.create(path)
    })
    .map(|(path, ())| Folder(path))
}
impl Folder {
    pub fn path(&self) -> &Path {
        &self.0
    }
}
impl AsRef<Path> for Folder {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A file of its own, open for reading and writing.
#[derive(Debug)]
pub struct Named {
    path: PathBuf,
    file: File,
}
/// `ending`: what its name ends with (`.srt`).
pub fn file(ending: &str) -> io::Result<Named> {
    let (path, file) = new(|path| {
        path.as_mut_os_string().push(ending);
        let mut file = OpenOptions::new();
        file.read(true).write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
        file.open(path)
    })?;
    Ok(Named { path, file })
}
impl Named {
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn as_file(&self) -> &File {
        &self.file
    }
}
impl io::Write for Named {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
impl Drop for Named {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Makes something with a name that nothing has yet.
fn new<T>(make: impl Fn(&mut PathBuf) -> io::Result<T>) -> io::Result<(PathBuf, T)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.unwrap_or_default().subsec_nanos();
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("veylo-{}-{next}-{now:x}", std::process::id());
        let mut path = std::env::temp_dir().join(name);
        match make(&mut path) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            made => return made.map(|made| (path, made)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn they_are_there_for_a_while() {
        let (one, two) = (folder().unwrap(), folder().unwrap());
        assert!(one.path() != two.path() && one.path().is_dir());
        std::fs::write(one.path().join("x"), "y").unwrap();
        let mut named = file(".srt").unwrap();
        named.write_all(b"words").unwrap();
        named.flush().unwrap();
        assert_eq!(std::fs::read(named.path()).unwrap(), b"words");
        assert!(named.path().extension().is_some_and(|kind| kind == "srt"));
        assert_eq!(named.as_file().metadata().unwrap().len(), 5);
        let gone = [one.path().to_owned(), named.path().to_owned()];
        drop((one, named));
        assert!(gone.iter().all(|path| !path.exists()) && two.path().exists());
    }
}
