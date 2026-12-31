//! What is asked of the system in a few words: to open a page, and which language it speaks.

/// Opens a page in the system's browser. `Err`: it could not even begin to.
#[cfg(not(any(target_os = "android", feature = "webos")))]
pub(crate) use browser::open;
/// (An LG has a browser, but none that an app like this one may ask for.)
#[cfg(feature = "webos")]
pub(crate) fn open(_: &str) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// A program that opens a page has so long to fail; if it still runs then, it is at work.
#[cfg(not(any(target_os = "android", feature = "webos")))]
const PATIENCE: std::time::Duration = std::time::Duration::from_millis(250);

#[cfg(all(unix, not(any(target_os = "android", feature = "webos"))))]
mod browser {
    use std::io;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// What opens a page, the desktop's own choice first. (The last one is that of Linux inside of Windows.)
    #[cfg(not(target_os = "macos"))]
    const OPENERS: [&[&str]; 7] = [
        &["xdg-open"],
        &["gio", "open"],
        &["gnome-open"],
        &["kde-open6"],
        &["kde-open5"],
        &["kde-open"],
        &["wslview"],
    ];
    #[cfg(target_os = "macos")]
    const OPENERS: [&[&str]; 1] = [&["/usr/bin/open"]];

    pub fn open(url: &str) -> io::Result<()> {
        open_by(&OPENERS, url)
    }
    pub(super) fn open_by(openers: &[&[&str]], url: &str) -> io::Result<()> {
        let mut failed = None;
        for opener in openers {
            match open_with(opener, url) {
                Ok(()) => return Ok(()),
                // (One that is there and fails says more than one that is not.)
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    failed.get_or_insert(e);
                }
                Err(e) => failed = Some(e),
            }
        }
        Err(failed.unwrap_or_else(|| io::ErrorKind::NotFound.into()))
    }
    fn open_with(opener: &[&str], url: &str) -> io::Result<()> {
        let mut child = Command::new(opener[0])
            .args(&opener[1..])
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let until = Instant::now() + super::PATIENCE;
        loop {
            match child.try_wait()? {
                Some(end) if end.success() => return Ok(()),
                Some(end) => return Err(io::Error::other(format!("{}: {end}", opener[0]))),
                None if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
                None => {
                    // Somebody has to hear of its end.
                    std::thread::spawn(move || child.wait());
                    return Ok(());
                }
            }
        }
    }
}
#[cfg(windows)]
mod browser {
    use std::ffi::c_void;
    use std::io;
    use std::ptr::null;
    use std::sync::mpsc;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            window: *const c_void,
            what: *const u16,
            file: *const u16,
            words: *const u16,
            folder: *const u16,
            show: i32,
        ) -> isize;
    }
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *const c_void, how: u32) -> i32;
        fn CoUninitialize();
    }
    /// A thread of its own for what opens it, without the old way of programs to talk to each other.
    const APARTMENT_WITHOUT_DDE: u32 = 2 | 4;
    const SHOWN: i32 = 1;

    pub fn open(url: &str) -> io::Result<()> {
        let url: Vec<u16> = url.encode_utf16().chain([0]).collect();
        let (tell, told) = mpsc::channel();
        std::thread::Builder::new().spawn(move || {
            // SAFETY: a text that ends with a zero, on a thread that is set up for what the system may
            // start to open it.
            let done = unsafe {
                let set_up = CoInitializeEx(null(), APARTMENT_WITHOUT_DDE) >= 0;
                let done = ShellExecuteW(null(), null(), url.as_ptr(), null(), null(), SHOWN);
                if set_up {
                    CoUninitialize();
                }
                done
            };
            // (Up to 32 it is the number of what went wrong.)
            let _ = tell.send(match done {
                33.. => Ok(()),
                wrong => Err(io::Error::from_raw_os_error(wrong as i32)),
            });
        })?;
        told.recv_timeout(super::PATIENCE).unwrap_or(Ok(()))
    }
}

/// The language the system speaks, the first where it has several: "it-IT", "it_CH.UTF-8".
pub(crate) fn language() -> Option<String> {
    language::first().filter(|name| !name.is_empty())
}
#[cfg(all(unix, not(any(target_os = "android", target_os = "macos"))))]
mod language {
    pub fn first() -> Option<String> {
        // (The first of these may name several.)
        let names = ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"].into_iter();
        let mut set = names.filter_map(|name| std::env::var(name).ok());
        let first = set.find(|value| !value.is_empty())?;
        first.split(':').next().map(str::to_owned)
    }
}
#[cfg(target_os = "android")]
mod language {
    pub fn first() -> Option<String> {
        [c"persist.sys.locale", c"ro.product.locale"]
            .into_iter()
            .find_map(veylo_base::unix::property)
    }
}
#[cfg(target_os = "macos")]
mod language {
    use std::ffi::{c_char, c_void, CStr};

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFLocaleCopyPreferredLanguages() -> *const c_void;
        fn CFArrayGetCount(array: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(array: *const c_void, at: isize) -> *const c_void;
        fn CFStringGetCString(
            string: *const c_void,
            text: *mut c_char,
            room: isize,
            encoding: u32,
        ) -> u8;
        fn CFRelease(what: *const c_void);
    }
    const UTF8: u32 = 0x0800_0100;

    pub fn first() -> Option<String> {
        // SAFETY: a list of texts that is ours until it is let go, and room for the name of a language.
        unsafe {
            let all = CFLocaleCopyPreferredLanguages();
            if all.is_null() {
                return None;
            }
            let mut text: [c_char; 128] = [0; 128];
            let is_told = CFArrayGetCount(all) > 0
                && CFStringGetCString(
                    CFArrayGetValueAtIndex(all, 0),
                    text.as_mut_ptr(),
                    text.len() as isize,
                    UTF8,
                ) != 0;
            CFRelease(all);
            is_told.then(|| CStr::from_ptr(text.as_ptr()).to_string_lossy().into_owned())
        }
    }
}
#[cfg(windows)]
mod language {
    use std::ptr::null_mut;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserPreferredUILanguages(
            how: u32,
            many: *mut u32,
            names: *mut u16,
            long: *mut u32,
        ) -> i32;
    }
    /// By their names, not by numbers.
    const NAMES: u32 = 8;

    pub fn first() -> Option<String> {
        let (mut many, mut long) = (0, 0);
        // SAFETY: first how long the names are together, and then the names into as much room.
        let names = unsafe {
            if GetUserPreferredUILanguages(NAMES, &mut many, null_mut(), &mut long) == 0 {
                return None;
            }
            let mut names = vec![0u16; long as usize];
            let done = GetUserPreferredUILanguages(NAMES, &mut many, names.as_mut_ptr(), &mut long);
            (done != 0).then_some(names)?
        };
        let first = names.split(|c| *c == 0).next()?;
        String::from_utf16(first).ok()
    }
}

/// What Windows does for the app beside that.
#[cfg(windows)]
pub(crate) mod windows {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    /// `SYSTEMTIME`
    #[repr(C)]
    #[derive(Clone, Copy, Default, Debug)]
    pub struct Time {
        pub year: u16,
        pub month: u16,
        pub weekday: u16,
        pub day: u16,
        pub hour: u16,
        pub minute: u16,
        pub second: u16,
        pub thousandth: u16,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(time: *mut Time);
        fn GetSystemTime(time: *mut Time);
        fn AttachConsole(process: u32) -> i32;
        fn SetThreadExecutionState(how: u32) -> u32;
        fn ExitProcess(status: u32) -> !;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(window: *mut c_void, text: *const u16, title: *const u16, how: u32) -> i32;
    }

    /// What the clock on the wall says here, and in Greenwich.
    pub fn times() -> [Time; 2] {
        let mut times = [Time::default(); 2];
        // SAFETY: places for the answers.
        unsafe {
            GetLocalTime(&mut times[0]);
            GetSystemTime(&mut times[1]);
        }
        times
    }
    /// What is written goes to where the program was called from, if that is somewhere.
    pub fn use_console() {
        /// `ATTACH_PARENT_PROCESS`
        const OF_PARENT: u32 = u32::MAX;
        // SAFETY: a plain call.
        unsafe { AttachConsole(OF_PARENT) };
    }
    /// The screen stays on, and the computer awake, until this thread says otherwise or ends.
    pub fn stay_awake(is_on: bool) {
        /// `ES_CONTINUOUS`, `ES_SYSTEM_REQUIRED`, `ES_DISPLAY_REQUIRED`
        const FROM_NOW_ON: u32 = 0x8000_0000;
        const COMPUTER: u32 = 1;
        const SCREEN: u32 = 2;
        let how = if is_on { COMPUTER | SCREEN } else { 0 };
        // SAFETY: a plain call.
        unsafe { SetThreadExecutionState(FROM_NOW_ON | how) };
    }
    /// The end, at once: nothing of ours is taken apart.
    pub fn leave(status: u32) -> ! {
        // SAFETY: a plain call.
        unsafe { ExitProcess(status) }
    }
    /// A message that somebody has to have seen.
    pub fn say(text: &str) {
        /// `MB_ICONERROR`
        const AN_ERROR: u32 = 0x10;
        let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (text, title) = (wide(text), wide("Veylo"));
        // SAFETY: texts that end with a zero.
        unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), AN_ERROR) };
    }
}

#[cfg(test)]
mod tests {
    #[cfg(all(unix, not(any(target_os = "android", feature = "webos"))))]
    #[test]
    fn a_page_is_opened_by_the_first_that_can() {
        use super::browser::open_by;
        let folder = veylo_base::temp::folder().unwrap();
        let seen = folder.path().join("seen");
        let touch = |name: &str| format!("echo \"{name} $0\" >> {}", seen.display());
        let (first, second, slow) = (touch("first") + "; exit 3", touch("second"), "sleep 1");
        let (first, second) = (["sh", "-c", &first], ["sh", "-c", &second]);
        let url = "https://veylo.example/a?b=c&d=e";
        open_by(&[&["veylo-has-no-such-program"], &first, &second], url).unwrap();
        let seen = std::fs::read_to_string(&seen).unwrap();
        assert_eq!(seen, format!("first {url}\nsecond {url}\n"));
        // One that goes on is at work; where none can, the last one that was there says why.
        open_by(&[&["sh", "-c", slow]], url).unwrap();
        let none = open_by(&[&first, &["veylo-has-no-such-program"]], url);
        assert!(none.unwrap_err().to_string().contains("sh: "));
        assert!(open_by(&[&["veylo-has-no-such-program"]], url).is_err());
    }
    #[test]
    fn the_system_says_which_language_it_speaks_or_nothing() {
        let language = super::language();
        assert!(language.is_none_or(|name| name.len() < 100 && !name.contains(':')));
    }
}
