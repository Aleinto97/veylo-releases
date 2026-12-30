//! The file of the store: pieces one after the other, each of them whole or not there.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};
use veylo_base::error::{bail, ensure, Context, Result};

use super::tables::{apply, Tables, Text, Texts, NOT_YET};
use super::words::{check, Words};

/// The file begins with this and the number of its kind, which is written twice: as it is, and the other way
/// round.
const HEAD: &[u8; 12] = b"VEYLO STORE\n";
const KIND: u16 = 1;
const FIRST: u64 = 16;
/// Every piece begins with this. (No text has its first byte: it is none of UTF-8.)
const PIECE: &[u8; 4] = b"\xf5VyP";
/// Then come how long its rows are and how long its texts, its number, which only grows, a check of all that,
/// and one of that and the rows. (A text has a check of its own.)
const PIECE_HEAD: usize = 32;
/// More rows than any change has, written.
const MOST_ROWS: u32 = 1 << 30;
/// Changes are handed to the disk for good this long after they are made, many together: a power cut takes no
/// more than that.
const TOGETHER: Duration = Duration::from_millis(400);
/// The end of the file, as long as this, may have been on its way to the disk when the power went: there the
/// long texts are looked at, too, when the store is opened.
const LATELY: u64 = 2 << 20;
/// So much of the file is read at once.
const AT_ONCE: usize = 1 << 14;

/// A change on its way to the file.
#[derive(Default)]
pub(super) struct Piece {
    pub rows: Words,
    pub texts: Vec<u8>,
}
impl Piece {
    /// Adds a long text, which has no place in the file before the piece is written.
    pub fn text(&mut self, text: &str) -> Text {
        let at = NOT_YET | self.texts.len() as u64;
        self.texts.extend_from_slice(text.as_bytes());
        Text {
            at,
            long: text.len() as u32,
            check: check(0, text.as_bytes()),
        }
    }
}

pub(super) struct Log {
    place: Place,
    /// Where the next piece goes.
    end: u64,
    number: u64,
    disk: Option<Disk>,
    /// It takes no changes any more.
    closed: bool,
}
/// A file that was opened, and what the tables are by all changes in it.
pub(super) struct Loaded {
    pub log: Log,
    pub tables: Tables,
    /// Something that had been written could not be read.
    pub damaged: bool,
    /// The last long texts did not all come to the disk: what is there of their titles is older.
    pub worn: bool,
}

impl Log {
    /// Opens a file and reads it. `None`: there is no change in it that can be read, as in one that is empty.
    pub fn open(path: &Path) -> Result<Option<Loaded>> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        private(path);
        let disk = Disk::of(&file);
        let place = Place::File(file);
        let whole = Whole::read(&place, place.long()?)?;
        if whole.number == 0 {
            return Ok(None);
        }
        let mut log = Self {
            place,
            end: whole.end,
            number: whole.number,
            disk,
            closed: false,
        };
        if !whole.damaged {
            log.cut_rest();
        }
        Ok(Some(Loaded {
            log,
            tables: whole.tables,
            damaged: whole.damaged,
            worn: whole.worn,
        }))
    }
    /// What stands behind the last whole piece goes: a change that was cut off was never made. (Where it stays
    /// the next ones are written over it, and nothing of it is ever a whole piece.)
    pub fn cut_rest(&mut self) {
        if self.place.long().is_ok_and(|long| long > self.end) {
            let _ = self.place.cut(self.end);
        }
    }
    /// A new file, whatever was there.
    pub fn create(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        private(path);
        let disk = Disk::of(&file);
        Self::begin(Place::File(file), disk)
    }
    /// One that no file has.
    pub fn in_memory() -> Self {
        let begun = Self::begin(Place::Memory(Vec::new()), None);
        begun.expect("memory takes what is written to it")
    }
    /// One that has nothing and takes nothing.
    pub fn closed() -> Self {
        let mut log = Self::in_memory();
        log.close();
        log
    }
    fn begin(mut place: Place, disk: Option<Disk>) -> Result<Self> {
        let mut head = HEAD.to_vec();
        head.extend_from_slice(&KIND.to_le_bytes());
        head.extend_from_slice(&(!KIND).to_le_bytes());
        place.write_at(0, &head)?;
        Ok(Self {
            place,
            end: FIRST,
            number: 0,
            disk,
            closed: false,
        })
    }
    /// From now on whoever wants to change something hears that there is no room for it.
    pub fn close(&mut self) {
        self.closed = true;
    }
    /// The pieces, for somebody who reads them while this goes on.
    pub fn reader(&self) -> Result<Place> {
        Ok(match &self.place {
            Place::File(file) => Place::File(file.try_clone()?),
            Place::Memory(all) => Place::Memory(all.clone()),
            #[cfg(test)]
            Place::Broken(all, gone) => Place::Broken(all.clone(), gone.clone()),
        })
    }
    /// The tables as the file has them now, read from its beginning.
    pub fn as_written(&self) -> Result<Tables> {
        Ok(Whole::read(&self.place, self.end)?.tables)
    }

    pub fn long(&self) -> u64 {
        self.end
    }
    /// Writes a change. Says where its texts begin.
    pub fn append(&mut self, piece: &Piece) -> Result<u64> {
        ensure!(
            !self.closed,
            "There is no room for the library on this disk"
        );
        let long = |bytes: &[u8]| u32::try_from(bytes.len()).ok();
        let rows = long(&piece.rows.0).filter(|rows| *rows <= MOST_ROWS);
        let (rows, texts) = rows
            .zip(long(&piece.texts))
            .context("Too much for one change")?;
        let mut all = Vec::with_capacity(PIECE_HEAD + piece.rows.0.len() + piece.texts.len());
        all.extend_from_slice(PIECE);
        all.extend_from_slice(&rows.to_le_bytes());
        all.extend_from_slice(&texts.to_le_bytes());
        all.extend_from_slice(&(self.number + 1).to_le_bytes());
        all.extend_from_slice(&(check(0, &all) as u32).to_le_bytes());
        let sum = check(check(0, &all), &piece.rows.0);
        all.extend_from_slice(&sum.to_le_bytes());
        all.extend_from_slice(&piece.rows.0);
        all.extend_from_slice(&piece.texts);
        let end = self.end;
        if let Err(e) = self.place.write_at(end, &all) {
            // (The disk is full, most often: what there is of it goes again.)
            let _ = self.place.cut(end);
            return Err(e.into());
        }
        self.end += all.len() as u64;
        self.number += 1;
        if let Some(disk) = &self.disk {
            disk.soon();
        }
        Ok(end + PIECE_HEAD as u64 + u64::from(rows))
    }
    /// (See [`Place::read`].)
    pub fn read(&self, text: &Text) -> io::Result<Option<String>> {
        self.place.read(text)
    }
    /// All of it is on the disk for good when this returns.
    pub fn settle(&self) -> Result<()> {
        if let Place::File(file) = &self.place {
            file.sync_all()?;
        }
        Ok(())
    }
}

/// Where the pieces stand: in a file, or in memory where a disk has no room for one.
pub(super) enum Place {
    File(File),
    Memory(Vec<u8>),
    /// A disk that cannot give some of its bytes any more.
    #[cfg(test)]
    Broken(Vec<u8>, std::ops::Range<u64>),
}
impl Place {
    fn long(&self) -> io::Result<u64> {
        match self {
            Self::File(file) => Ok(file.metadata()?.len()),
            Self::Memory(all) => Ok(all.len() as u64),
            #[cfg(test)]
            Self::Broken(all, _) => Ok(all.len() as u64),
        }
    }
    /// What comes from there on goes.
    fn cut(&mut self, at: u64) -> io::Result<()> {
        match self {
            Self::File(file) => file.set_len(at),
            Self::Memory(all) => {
                all.truncate(at as usize);
                Ok(())
            }
            #[cfg(test)]
            Self::Broken(..) => Err(ErrorKind::Other.into()),
        }
    }
    /// Fills `into` from there on, whoever else is at another place of the file.
    fn read_at(&self, mut at: u64, mut into: &mut [u8]) -> io::Result<()> {
        let file = match self {
            Self::File(file) => file,
            #[cfg(test)]
            Self::Broken(_, gone) if at < gone.end && at + into.len() as u64 > gone.start => {
                return Err(ErrorKind::Other.into());
            }
            #[cfg(test)]
            Self::Broken(all, _) => {
                into.copy_from_slice(&all[at as usize..][..into.len()]);
                return Ok(());
            }
            Self::Memory(all) => {
                let from = all.get(at as usize..).and_then(|all| all.get(..into.len()));
                into.copy_from_slice(from.ok_or(ErrorKind::UnexpectedEof)?);
                return Ok(());
            }
        };
        while !into.is_empty() {
            #[cfg(unix)]
            let read = std::os::unix::fs::FileExt::read_at(file, into, at);
            #[cfg(windows)]
            let read = std::os::windows::fs::FileExt::seek_read(file, into, at);
            match read {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(many) => {
                    into = &mut into[many..];
                    at += many as u64;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    /// Writes `from` there, where it ends or before.
    fn write_at(&mut self, mut at: u64, mut from: &[u8]) -> io::Result<()> {
        let file = match self {
            Self::File(file) => file,
            Self::Memory(all) => {
                all.truncate(at as usize);
                all.extend_from_slice(from);
                return Ok(());
            }
            #[cfg(test)]
            Self::Broken(..) => return Err(ErrorKind::Other.into()),
        };
        while !from.is_empty() {
            #[cfg(unix)]
            let written = std::os::unix::fs::FileExt::write_at(file, from, at);
            #[cfg(windows)]
            let written = std::os::windows::fs::FileExt::seek_write(file, from, at);
            match written {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(many) => {
                    from = &from[many..];
                    at += many as u64;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    /// A long text; nothing where it is not what was written. (An error is one of the disk.)
    pub fn read(&self, text: &Text) -> io::Result<Option<String>> {
        // (Before there is room made for it: how long it is comes from the file, too.)
        let end = text.at.checked_add(u64::from(text.long));
        if end.is_none_or(|end| self.long().is_ok_and(|long| end > long)) {
            return Ok(None);
        }
        let mut bytes = vec![0; text.long as usize];
        self.read_at(text.at, &mut bytes)?;
        let right = check(0, &bytes) == text.check;
        Ok(String::from_utf8(bytes).ok().filter(|_| right))
    }
}

/// All pieces of a file, one after the other.
struct Whole {
    tables: Tables,
    /// Where the last whole one ends, and its number.
    end: u64,
    number: u64,
    /// Something between them could not be read.
    damaged: bool,
    /// See [`Loaded::worn`].
    worn: bool,
}
impl Whole {
    fn read(place: &Place, long: u64) -> Result<Self> {
        let mut from = Window::of(place, long);
        let mut all = Self {
            tables: Tables::default(),
            end: FIRST,
            number: 0,
            damaged: false,
            worn: false,
        };
        let head = from.bytes(0, FIRST as usize);
        let kind = head.and_then(|head| match head.strip_prefix(HEAD) {
            Some(&[a, b, c, d]) if [!a, !b] == [c, d] => Some(u16::from_le_bytes([a, b])),
            _ => None,
        });
        if kind.is_some_and(|kind| kind > KIND) {
            bail!("The store was written by a newer version of Veylo");
        }
        while all.end < long {
            let at = all.end;
            if let Some(found) = Found::at(&mut from, at, all.number) {
                let mut texts = Texts {
                    first: at + (PIECE_HEAD + found.rows.len()) as u64,
                    long: found.texts,
                    lately: found.lately,
                    worn: false,
                };
                if apply(&mut all.tables, found.rows, &mut texts).is_some() {
                    all.worn |= texts.worn;
                    all.number = found.number;
                    all.end = texts.first + u64::from(found.texts);
                    continue;
                }
            }
            // What is damaged in the middle costs what it said, and no more.
            match next_whole(&mut from, at + 1, all.number) {
                Some(next) => (all.end, all.damaged) = (next, true),
                None => break,
            }
        }
        // What the disk did not give is damage like any other, unless it gives nothing at all.
        let failed = from.failed.take();
        // (One whose very beginning is damaged has all its pieces, most often.)
        all.damaged |= kind.is_none() || failed.is_some();
        match failed {
            Some(e) if all.number == 0 => Err(e.into()),
            _ => Ok(all),
        }
    }
}

/// What the tables are by any pieces, and whether some were damaged.
#[cfg(any(test, fuzzing))]
pub(super) fn read_any(place: &Place) -> Result<(Tables, bool)> {
    let whole = Whole::read(place, place.long()?)?;
    Ok((whole.tables, whole.damaged))
}

/// The rows of a piece.
struct Found<'w> {
    rows: &'w [u8],
    /// How long its texts are; and those themselves, near the end of the file.
    texts: u32,
    lately: Option<&'w [u8]>,
    number: u64,
}
impl<'w> Found<'w> {
    /// The one that begins there, if all of it is there and its rows are what was written, after number `before`.
    fn at(from: &'w mut Window, at: u64, before: u64) -> Option<Self> {
        let head = from.bytes(at, PIECE_HEAD)?;
        let short = |at: usize| head[at..].first_chunk().map(|b| u32::from_le_bytes(*b));
        let long = |at: usize| head[at..].first_chunk().map(|b| u64::from_le_bytes(*b));
        let (rows, texts, number) = (short(4)?, short(8)?, long(12)?);
        let right = head.starts_with(PIECE) && short(20)? == check(0, &head[..20]) as u32;
        let (sum, own) = (check(0, &head[..24]), long(24)?);
        let end = at + PIECE_HEAD as u64 + u64::from(rows) + u64::from(texts);
        if !right || number <= before || rows > MOST_ROWS || end > from.long {
            return None;
        }
        let lately = from.long - end < LATELY;
        let rows = rows as usize;
        let more = if lately { texts as usize } else { 0 };
        let all = from.bytes(at, PIECE_HEAD + rows + more)?;
        let (rows, some) = all[PIECE_HEAD..].split_at(rows);
        (check(sum, rows) == own).then_some(Self {
            rows,
            texts,
            lately: lately.then_some(some),
            number,
        })
    }
}
/// Where the next whole piece begins, from `at` on, which comes after number `before`.
fn next_whole(from: &mut Window, mut at: u64, before: u64) -> Option<u64> {
    loop {
        let many = from.long.saturating_sub(at).min(AT_ONCE as u64) as usize;
        let some = from.bytes(at, many)?;
        if some.len() < PIECE_HEAD {
            return None;
        }
        match some.windows(PIECE.len()).position(|four| four == PIECE) {
            Some(i) => {
                at += i as u64;
                if Found::at(from, at, before).is_some() {
                    return Some(at);
                }
                at += 1;
            }
            // (One may begin at the very end of what was looked at.)
            None => at += (many - (PIECE.len() - 1)) as u64,
        }
    }
}

/// Reads the pieces a good many bytes at once.
struct Window<'p> {
    place: &'p Place,
    long: u64,
    /// What was read last, and where it begins.
    some: Vec<u8>,
    from: u64,
    /// The disk could not give some of it.
    failed: Option<io::Error>,
}
impl<'p> Window<'p> {
    fn of(place: &'p Place, long: u64) -> Self {
        Self {
            place,
            long,
            some: Vec::new(),
            from: 0,
            failed: None,
        }
    }
    /// So many bytes from there on; nothing where the file ends before.
    fn bytes(&mut self, at: u64, many: usize) -> Option<&[u8]> {
        let end = at
            .checked_add(many as u64)
            .filter(|end| *end <= self.long)?;
        let there = self.from..=self.from + self.some.len() as u64;
        if !(there.contains(&at) && there.contains(&end)) {
            let more = (self.long - at).min(many.max(AT_ONCE) as u64);
            self.some.resize(more as usize, 0);
            self.from = at;
            if self.place.read_at(at, &mut self.some).is_err() {
                // (A disk that grows old: around the place that is lost all may still be there.)
                let (mut at, mut rest) = (at, &mut self.some[..]);
                while !rest.is_empty() {
                    let to_next = 512 - (at % 512) as usize;
                    let (block, after) = rest.split_at_mut(to_next.min(rest.len()));
                    if let Err(e) = self.place.read_at(at, block) {
                        block.fill(0);
                        self.failed = Some(e);
                    }
                    at += block.len() as u64;
                    rest = after;
                }
            }
        }
        let first = (at - self.from) as usize;
        Some(&self.some[first..first + many])
    }
}

/// Only whoever it is of may read it.
fn private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}
/// A name that was given in a folder stays given.
pub(super) fn settle_folder(folder: &Path) {
    // (Only some systems need it, and know how.)
    #[cfg(unix)]
    let _ = File::open(folder).and_then(|folder| folder.sync_all());
    #[cfg(not(unix))]
    let _ = folder;
}

/// Hands changes to the disk for good, a little after they are made: whoever makes them need not wait.
struct Disk {
    soon: Option<mpsc::SyncSender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Disk {
    /// (Where there is no thread to be had, the system does it when it likes.)
    fn of(file: &File) -> Option<Self> {
        let file = file.try_clone().ok()?;
        let (soon, asked) = mpsc::sync_channel::<()>(1);
        let work = move || {
            while asked.recv().is_ok() {
                // Whatever else comes meanwhile goes along; when the store is closed it waits no longer.
                let until = Instant::now() + TOGETHER;
                loop {
                    let left = until.saturating_duration_since(Instant::now());
                    match asked.recv_timeout(left) {
                        Ok(()) => {}
                        Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
                    }
                }
                let _ = file.sync_data();
            }
        };
        let thread = std::thread::Builder::new().name("veylo-store".into());
        Some(Self {
            soon: Some(soon),
            thread: Some(thread.spawn(work).ok()?),
        })
    }
    fn soon(&self) {
        if let Some(soon) = &self.soon {
            // (Full: it is asked for already.)
            let _ = soon.try_send(());
        }
    }
}
impl Drop for Disk {
    fn drop(&mut self) {
        drop(self.soon.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
