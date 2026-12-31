//! What Linux, Android and the Mac do beyond the standard library, each as a plain function.

use std::ffi::{c_char, c_int, c_long, c_ulong, CString};
use std::mem::ManuallyDrop;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::time::Duration;

/// `struct timespec`
#[repr(C)]
struct Moment {
    seconds: c_long,
    nanoseconds: c_long,
}
/// `struct tm`
#[repr(C)]
struct Clock {
    second: c_int,
    minute: c_int,
    hour: c_int,
    day: c_int,
    month: c_int,
    year: c_int,
    weekday: c_int,
    day_of_year: c_int,
    is_summer: c_int,
    ahead: c_long,
    zone: *const c_char,
}
/// `struct pollfd`: a file that is waited for.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub file: RawFd,
    pub wants: i16,
    /// What there is, once it was waited for; more than was asked for if something is wrong with it.
    pub came: i16,
}
impl Look {
    /// `POLLIN`, `POLLOUT`
    pub const READ: i16 = 1;
    pub const WRITE: i16 = 4;

    /// Until it can be read from.
    pub fn at(file: RawFd) -> Self {
        Self {
            file,
            wants: Self::READ,
            came: 0,
        }
    }
}
#[cfg(target_os = "macos")]
type Many = std::ffi::c_uint;
#[cfg(not(target_os = "macos"))]
type Many = c_ulong;

unsafe extern "C" {
    fn clock_gettime(which: c_int, at: *mut Moment) -> c_int;
    fn localtime_r(at: *const c_long, clock: *mut Clock) -> *mut Clock;
    fn poll(looks: *mut Look, many: Many, milliseconds: c_int) -> c_int;
    fn getuid() -> u32;
    fn dup2(file: RawFd, instead: RawFd) -> RawFd;
    fn _exit(status: c_int) -> !;
}

/// A clock that nobody sets, in nanoseconds (`CLOCK_MONOTONIC`).
pub const STEADY: c_int = if cfg!(target_os = "macos") { 6 } else { 1 };
pub fn steady() -> i64 {
    let mut at = Moment {
        seconds: 0,
        nanoseconds: 0,
    };
    // SAFETY: a place for the answer; this clock is always there.
    unsafe { clock_gettime(STEADY, &mut at) };
    #[allow(clippy::useless_conversion)] // (Thirty-two bits on some.)
    let (seconds, nanoseconds) = (i64::from(at.seconds), i64::from(at.nanoseconds));
    seconds * 1_000_000_000 + nanoseconds
}
/// What the clock on the wall says at a time told in seconds since 1970.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wall {
    pub hour: u32,
    pub minute: u32,
    /// So many seconds before Greenwich.
    pub ahead: i64,
}
pub fn wall(at: i64) -> Option<Wall> {
    let at = c_long::try_from(at).ok()?;
    // SAFETY: numbers only, and a pointer that nobody follows; a place for the answer.
    unsafe {
        let mut clock: Clock = std::mem::zeroed();
        if localtime_r(&at, &mut clock).is_null() {
            return None;
        }
        Some(Wall {
            hour: clock.hour.try_into().ok()?,
            minute: clock.minute.try_into().ok()?,
            #[allow(clippy::useless_conversion)]
            ahead: i64::from(clock.ahead),
        })
    }
}
/// Waits until something comes of one of these, at most for `time`; says of how many.
pub fn wait(looks: &mut [Look], time: Option<Duration>) -> std::io::Result<usize> {
    let time = time.map_or(-1, |time| {
        // (A little too late is better than again and again.)
        c_int::try_from(time.as_micros().div_ceil(1000)).unwrap_or(c_int::MAX)
    });
    // SAFETY: as many as it says.
    let many = unsafe { poll(looks.as_mut_ptr(), looks.len() as Many, time) };
    usize::try_from(many).map_err(|_| std::io::Error::last_os_error())
}
/// The number of who is signed in.
pub fn user() -> u32 {
    // SAFETY: a plain call.
    unsafe { getuid() }
}
/// From now on what goes to `instead` (1 is what a program says, 2 what it complains of) goes to this file.
pub fn stand_in(file: &OwnedFd, instead: RawFd) {
    // SAFETY: an open file, and a number that every program has.
    unsafe { dup2(file.as_raw_fd(), instead) };
}
/// The end, at once: nothing is taken apart, and nobody is told.
pub fn leave(status: i32) -> ! {
    // SAFETY: a plain call.
    unsafe { _exit(status) }
}
/// What tells a file from all others that are open, whatever it is called: its disk, and its number there.
pub fn identity(file: &OwnedFd) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let its = as_file(file).metadata().ok()?;
    Some((its.dev(), its.ino()))
}
/// How long it is, by going to its end. (Pictures of the graphics say it in no other way.)
pub fn length(file: &OwnedFd) -> Option<u64> {
    use std::io::Seek;
    let mut file = as_file(file);
    let long = file.seek(std::io::SeekFrom::End(0)).ok()?;
    file.rewind().ok()?;
    Some(long)
}
fn as_file(file: &OwnedFd) -> ManuallyDrop<std::fs::File> {
    // SAFETY: open for as long as it is borrowed, and not closed by this one.
    ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(file.as_raw_fd()) })
}

/// What may still be written to the disk that a folder is on, in bytes.
pub fn free_space(folder: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    /// The beginning of `struct statvfs64` (`statvfs` on the Mac), and room for the rest of it.
    #[repr(C)]
    struct Disk {
        block: c_ulong,
        piece: c_ulong,
        all: Count,
        free: Count,
        free_for_us: Count,
        more: [u64; 16],
    }
    #[cfg(target_os = "macos")]
    type Count = u32;
    #[cfg(not(target_os = "macos"))]
    type Count = u64;
    unsafe extern "C" {
        #[cfg_attr(not(target_os = "macos"), link_name = "statvfs64")]
        fn statvfs(path: *const c_char, disk: *mut Disk) -> c_int;
    }
    let folder = CString::new(folder.as_os_str().as_bytes()).ok()?;
    // SAFETY: numbers only; a path that ends as it should, and a place for the answer.
    let disk = unsafe {
        let mut disk: Disk = std::mem::zeroed();
        (statvfs(folder.as_ptr(), &mut disk) == 0).then_some(disk)?
    };
    #[allow(clippy::useless_conversion)]
    let (free, piece) = (u64::from(disk.free_for_us), u64::from(disk.piece));
    Some(free.saturating_mul(piece))
}
/// `O_NOFOLLOW`, for [`std::os::unix::fs::OpenOptionsExt::custom_flags`]: not if it only points somewhere else.
pub const NO_LINK: i32 = if cfg!(target_os = "macos") {
    0x100
} else if cfg!(any(target_arch = "arm", target_arch = "aarch64")) {
    0o100_000
} else {
    0o400_000
};

/// This thread goes before others (below zero, as far as it may), or behind them.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn step(back: i32) -> std::io::Result<()> {
    unsafe extern "C" {
        fn setpriority(what: c_int, which: u32, back: c_int) -> c_int;
    }
    // SAFETY: a plain call; to Linux nought is the thread that asks.
    match unsafe { setpriority(0, 0, back) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}
/// This thread works for what somebody waits for a little (`QOS_CLASS_UTILITY`).
#[cfg(target_os = "macos")]
pub fn step_back() {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: std::ffi::c_uint, less: c_int) -> c_int;
    }
    // SAFETY: a plain call.
    unsafe { pthread_set_qos_class_self_np(0x11, 0) };
}
/// Of this part of a file nothing has to be kept in memory.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn need_no_more(file: &std::fs::File, from: u64, long: usize) {
    unsafe extern "C" {
        fn posix_fadvise64(file: RawFd, from: i64, long: i64, what: c_int) -> c_int;
    }
    const DONTNEED: c_int = 4;
    if let (Ok(from), Ok(long)) = (i64::try_from(from), i64::try_from(long)) {
        // SAFETY: a plain call for an open file.
        unsafe { posix_fadvise64(file.as_raw_fd(), from, long, DONTNEED) };
    }
}
/// One of the values that Android keeps of itself; none if there is none.
#[cfg(target_os = "android")]
pub fn property(name: &std::ffi::CStr) -> Option<String> {
    unsafe extern "C" {
        fn __system_property_get(name: *const c_char, value: *mut u8) -> c_int;
    }
    // (As long as one can be, `PROP_VALUE_MAX`.)
    let mut value = [0; 92];
    // SAFETY: a name that ends as it should, and as much room as a value may take.
    let long = unsafe { __system_property_get(name.as_ptr(), value.as_mut_ptr()) };
    let value = value.get(..usize::try_from(long).ok()?)?;
    let value = String::from_utf8_lossy(value).trim().to_owned();
    (!value.is_empty()).then_some(value)
}

/// A bell that can be waited for like a file (`eventfd`).
#[cfg(target_os = "linux")]
pub fn bell() -> std::io::Result<std::fs::File> {
    unsafe extern "C" {
        fn eventfd(first: std::ffi::c_uint, how: c_int) -> RawFd;
    }
    /// `EFD_CLOEXEC`, `EFD_NONBLOCK`
    const HOW: c_int = 0o2_000_000 | 0o4000;
    // SAFETY: a plain call; what it gives is ours alone.
    unsafe {
        match eventfd(0, HOW) {
            file @ 0.. => Ok(std::fs::File::from_raw_fd(file)),
            _ => Err(std::io::Error::last_os_error()),
        }
    }
}
/// Bytes that go through a line between programs with an open file among them.
#[cfg(target_os = "linux")]
pub mod handing {
    use std::ffi::{c_int, c_void};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::net::UnixStream;
    use std::ptr::null_mut;

    /// `struct iovec`
    #[repr(C)]
    struct Part {
        at: *mut c_void,
        long: usize,
    }
    /// `struct msghdr`
    #[repr(C)]
    struct Message {
        name: *mut c_void,
        name_long: u32,
        parts: *mut Part,
        many: usize,
        beside: *mut c_void,
        beside_long: usize,
        how: c_int,
    }
    /// `struct cmsghdr` with one file in it, and with what there is up to the next one.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Beside {
        long: usize,
        level: c_int,
        kind: c_int,
        file: RawFd,
        #[cfg(target_pointer_width = "64")]
        nothing: u32,
    }
    unsafe extern "C" {
        fn recvmsg(line: RawFd, message: *mut Message, how: c_int) -> isize;
        fn sendmsg(line: RawFd, message: *const Message, how: c_int) -> isize;
    }
    /// `SOL_SOCKET`, `SCM_RIGHTS`
    const A_FILE: (c_int, c_int) = (1, 1);
    /// How long one is with its file, without what is left free after it.
    const LONG: usize = std::mem::offset_of!(Beside, file) + size_of::<RawFd>();

    fn message(part: &mut Part, beside: &mut Beside) -> Message {
        Message {
            name: null_mut(),
            name_long: 0,
            parts: part,
            many: 1,
            beside: (&raw mut *beside).cast(),
            beside_long: size_of::<Beside>(),
            how: 0,
        }
    }
    /// How much came, and the file that came with it.
    pub fn take(line: &UnixStream, to: &mut [u8]) -> std::io::Result<(usize, Option<OwnedFd>)> {
        /// `MSG_CMSG_CLOEXEC`: no program that is started has it, too.
        const OURS_ALONE: c_int = 0x4000_0000;
        let mut beside = Beside::default();
        let mut part = Part {
            at: to.as_mut_ptr().cast(),
            long: to.len(),
        };
        let mut message = message(&mut part, &mut beside);
        // SAFETY: as much room as each says. (There is room for one file: the system closes any more.)
        let came = unsafe { recvmsg(line.as_raw_fd(), &mut message, OURS_ALONE) };
        let came = usize::try_from(came).map_err(|_| std::io::Error::last_os_error())?;
        let is_there = message.beside_long >= LONG
            && beside.long >= LONG
            && (beside.level, beside.kind) == A_FILE;
        // SAFETY: a new file, which is ours alone.
        let file = is_there.then(|| unsafe { OwnedFd::from_raw_fd(beside.file) });
        Ok((came, file))
    }
    pub fn give(line: &UnixStream, bytes: &[u8], file: &OwnedFd) -> std::io::Result<usize> {
        #[allow(clippy::needless_update)] // (On 64 bits there is a little more of it.)
        let mut beside = Beside {
            long: LONG,
            level: A_FILE.0,
            kind: A_FILE.1,
            file: file.as_raw_fd(),
            ..Beside::default()
        };
        let mut part = Part {
            at: bytes.as_ptr().cast_mut().cast(),
            long: bytes.len(),
        };
        let message = message(&mut part, &mut beside);
        // SAFETY: as many bytes as it says, which are only read, and an open file.
        let went = unsafe { sendmsg(line.as_raw_fd(), &message, 0) };
        usize::try_from(went).map_err(|_| std::io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn clocks_say_what_the_standard_library_says() {
        let (ours, theirs) = (steady(), std::time::Instant::now());
        std::thread::sleep(Duration::from_millis(30));
        let (ours, theirs) = (steady() - ours, theirs.elapsed().as_nanos() as i64);
        assert!((ours - theirs).abs() < 20_000_000, "{ours} {theirs}");

        let at = 1_798_761_600; // Midnight in Greenwich, at the beginning of 2027.
        let wall = wall(at).unwrap();
        let here = (at + wall.ahead).rem_euclid(86_400);
        assert_eq!(here / 60, i64::from(wall.hour * 60 + wall.minute));
        assert!(wall.ahead.abs() <= 14 * 3600 && wall.ahead % 900 == 0);
    }
    #[test]
    fn files_are_known_and_waited_for() {
        let folder = crate::temp::folder().unwrap();
        let path = folder.path().join("a");
        std::fs::write(&path, [7; 1234]).unwrap();
        let open = || OwnedFd::from(std::fs::File::open(&path).unwrap());
        let (one, other) = (open(), open());
        assert_eq!(length(&one), Some(1234));
        assert_eq!(identity(&one), identity(&other));
        let (mut from, mut to) = std::io::pipe().unwrap();
        assert_ne!(identity(&one), identity(&from.try_clone().unwrap().into()));

        let mut looks = [Look::at(from.as_raw_fd())];
        let soon = Some(Duration::from_millis(20));
        assert_eq!(wait(&mut looks, soon).unwrap(), 0);
        to.write_all(b"ab").unwrap();
        assert_eq!(wait(&mut looks, None).unwrap(), 1);
        assert_eq!(looks[0].came, Look::READ);
        from.read_exact(&mut [0; 2]).unwrap();
        assert_eq!(wait(&mut looks, soon).unwrap(), 0);
    }
    #[test]
    fn there_is_room_on_the_disk() {
        let folder = std::env::temp_dir();
        let room = free_space(&folder).unwrap();
        assert!((1 << 20..1 << 60).contains(&room), "{room}");
        assert_eq!(free_space(&folder.join("not there")), None);
        // As the system's own program says.
        let said = std::process::Command::new("df")
            .args(["-Pk"])
            .arg(&folder)
            .output();
        if let Ok(said) = said {
            let said = String::from_utf8_lossy(&said.stdout).into_owned();
            let free = said.lines().nth(1).and_then(|line| {
                let mut words = line.split_whitespace().rev();
                words.nth(2)?.parse::<u64>().ok()
            });
            if let Some(free) = free {
                let off = free.abs_diff(room >> 10);
                assert!(off < 2 << 20, "{free} kB there, and {} kB here", room >> 10);
            }
        }
    }
    #[test]
    fn what_only_points_elsewhere_is_not_opened() {
        use std::os::unix::fs::OpenOptionsExt;
        let folder = crate::temp::folder().unwrap();
        let (path, link) = (folder.path().join("a"), folder.path().join("b"));
        std::fs::write(&path, "a").unwrap();
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let open = |path| {
            let mut how = std::fs::OpenOptions::new();
            how.read(true).custom_flags(NO_LINK).open(path).is_ok()
        };
        assert_eq!((open(&path), open(&link)), (true, false));
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn a_bell_rings_until_it_is_heard() {
        let mut bell = bell().unwrap();
        let mut looks = [Look::at(bell.as_raw_fd())];
        let rings = |looks: &mut [Look]| wait(looks, Some(Duration::ZERO)).unwrap() == 1;
        assert!(!rings(&mut looks));
        bell.write_all(&1_u64.to_ne_bytes()).unwrap();
        bell.write_all(&1_u64.to_ne_bytes()).unwrap();
        assert!(rings(&mut looks));
        let mut many = [0; 8];
        bell.read_exact(&mut many).unwrap();
        assert_eq!(u64::from_ne_bytes(many), 2);
        assert!(!rings(&mut looks));
        // (Nobody waits for it when it does not ring.)
        assert!(bell.read(&mut many).is_err());
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_goes_from_one_to_the_other() {
        use std::os::unix::net::UnixStream;
        let (here, there) = UnixStream::pair().unwrap();
        let (from, mut to) = std::io::pipe().unwrap();
        assert_eq!(handing::give(&here, b"take", &from.into()).unwrap(), 4);
        (&here).write_all(b" it").unwrap();
        let mut bytes = [0; 16];
        let (many, file) = handing::take(&there, &mut bytes).unwrap();
        assert_eq!(&bytes[..many], b"take");
        to.write_all(b"through").unwrap();
        drop(to);
        let mut said = String::new();
        let mut file = std::fs::File::from(file.unwrap());
        file.read_to_string(&mut said).unwrap();
        assert_eq!(said, "through");
        let (many, file) = handing::take(&there, &mut bytes).unwrap();
        assert_eq!((&bytes[..many], file.is_none()), (&b" it"[..], true));
    }
}
