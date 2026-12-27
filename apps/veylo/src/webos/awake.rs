//! LG's screen saver, turned down while a film plays, and while one left paused is a quiet screen of
//! our own (`player/quiet.rs`), which spares the panel as well.
//!
//! Two or three minutes after the last key it covers whatever is on the screen; only LG's own
//! full-screen video keeps it away, not an app's. But the television asks first: those who
//! registered with its power service are sent a request, and one of them answering no is enough,
//! until it asks again a few minutes later. An answer counts only on the connection that
//! registered, so both go through LG's helper library, which keeps one for the app.

use serde_json::{json, Value};
use std::ffi::{c_char, c_int, c_ulong, c_void, CStr, CString};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Once, OnceLock};
use std::time::Instant;

use super::log_line;

/// The films that play.
static FILMS: AtomicUsize = AtomicUsize::new(0);
/// Until when the quiet screen is up, in the app's own milliseconds. It says so with each of its
/// pictures: an app that is left paints none, and speaks for nobody.
static QUIET: AtomicU64 = AtomicU64::new(0);
const PICTURE: u64 = 2000;

fn clock() -> u64 {
    static BEGAN: OnceLock<Instant> = OnceLock::new();
    BEGAN.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}
/// The quiet screen is up.
pub fn quiet() {
    QUIET.store(clock() + PICTURE, Ordering::Release);
}

const REGISTER: &CStr = c"luna://com.webos.service.tvpower/power/registerScreenSaverRequest";
const ANSWER: &CStr = c"luna://com.webos.service.tvpower/power/responseScreenSaverRequest";

/// The library's own record of a call (`HContext`); it stays with it as long as replies come.
#[repr(C)]
struct Call {
    reply: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> bool,
    user: *mut c_void,
    reserved: *mut c_void,
    /// Replies keep coming (a subscription).
    multiple: c_int,
    /// 0: on the bus open to every app.
    private: c_int,
    token: c_ulong,
}

struct Helpers {
    call: unsafe extern "C" fn(*const c_char, *const c_char, *mut Call) -> c_int,
    message: unsafe extern "C" fn(*mut c_void) -> *const c_char,
}

fn helpers() -> Option<&'static Helpers> {
    static HELPERS: OnceLock<Option<Helpers>> = OnceLock::new();
    HELPERS
        .get_or_init(|| {
            // SAFETY: a system library that the television's SDL has open already; both symbols
            // have the signatures of its public header. The handle is never closed.
            unsafe {
                let lib = libloading::Library::new("libhelpers.so.2").ok()?;
                let lib: &'static libloading::Library = Box::leak(Box::new(lib));
                Some(Helpers {
                    call: *lib.get(b"HLunaServiceCall\0").ok()?,
                    message: *lib.get(b"HLunaServiceMessage\0").ok()?,
                })
            }
        })
        .as_ref()
}

pub type Open = ();

/// A film that plays.
pub struct Hold(());

impl Hold {
    /// The first one registers, for as long as the app runs.
    pub fn new() -> Self {
        FILMS.fetch_add(1, Ordering::AcqRel);
        static REGISTERED: Once = Once::new();
        REGISTERED.call_once(|| {
            // The library's first call waits for its answer, up to ten seconds: not on this thread.
            let _ = std::thread::Builder::new()
                .name("veylo-awake".into())
                .spawn(|| {
                    let words = json!({ "subscribe": true, "clientName": client() });
                    if !send(REGISTER, &words, on_request, true) {
                        log_line("the screen saver cannot be turned down");
                    }
                });
        });
        Self(())
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        FILMS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn client() -> String {
    std::env::var("APPID").unwrap_or_else(|_| super::APP_ID.into())
}

type Reply = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> bool;

fn send(to: &CStr, words: &Value, reply: Reply, multiple: bool) -> bool {
    let (Some(helpers), Ok(words)) = (helpers(), CString::new(words.to_string())) else {
        return false;
    };
    // The library writes into it until the last reply, and says no word of when that was. (One a
    // few minutes, 24 bytes.)
    let call = Box::leak(Box::new(Call {
        reply,
        user: std::ptr::null_mut(),
        reserved: std::ptr::null_mut(),
        multiple: c_int::from(multiple),
        private: 0,
        token: 0,
    }));
    // SAFETY: NUL-terminated words, copied by the call, and a record that is never freed.
    unsafe { (helpers.call)(to.as_ptr(), words.as_ptr(), call) == 0 }
}

/// A line of the television's own over whatever is on, for when Veylo has no window to say it in.
pub fn toast(text: &str) {
    const TOAST: &CStr = c"luna://com.webos.notification/createToast";
    let words = json!({ "sourceId": client(), "message": text });
    if !send(TOAST, &words, on_answered, false) {
        log_line("the television shows no line of ours");
    }
}

/// What the message of a reply says.
///
/// # Safety
/// `message` is the one the library handed to a callback that has not returned yet.
unsafe fn words_of(message: *mut c_void) -> Option<Value> {
    let text = (helpers()?.message)(message);
    if text.is_null() {
        return None;
    }
    serde_json::from_slice(CStr::from_ptr(text).to_bytes()).ok()
}

/// The answer to a request of the television's; `None` when there is nothing to answer.
fn answer(request: &Value, film: bool, client: &str) -> Option<Value> {
    // (It also tells when the screen saver went.)
    (request["state"] == "Active")
        .then(|| json!({ "clientName": client, "ack": !film, "timestamp": request["timestamp"] }))
}

unsafe extern "C" fn on_request(_: *mut c_void, message: *mut c_void, _: *mut c_void) -> bool {
    let Some(request) = words_of(message) else {
        return true;
    };
    if request["returnValue"] == false {
        log_line(&format!(
            "the screen saver cannot be turned down: {}",
            request["errorText"]
        ));
    }
    let film = FILMS.load(Ordering::Acquire) > 0 || QUIET.load(Ordering::Acquire) > clock();
    if let Some(words) = answer(&request, film, &client()) {
        let sent = send(ANSWER, &words, on_answered, false);
        log_line(if film {
            "the screen saver may not start: a film is on"
        } else {
            "the screen saver may start"
        });
        if !sent {
            log_line("the television could not be told so");
        }
    }
    true
}

unsafe extern "C" fn on_answered(_: *mut c_void, message: *mut c_void, _: *mut c_void) -> bool {
    if let Some(words) = words_of(message).filter(|w| w["returnValue"] == false) {
        log_line(&format!("the television says no: {}", words["errorText"]));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_film_turns_the_screen_saver_down() {
        let asked = json!({ "state": "Active", "timestamp": "123456" });
        let no = answer(&asked, true, "dev.veylo.tv").unwrap();
        assert_eq!(
            no,
            json!({ "clientName": "dev.veylo.tv", "ack": false, "timestamp": "123456" })
        );
        assert_eq!(answer(&asked, false, "x").unwrap()["ack"], true);
        // The stamp goes back as it came.
        let number = json!({ "state": "Active", "timestamp": 77 });
        assert_eq!(answer(&number, true, "x").unwrap()["timestamp"], 77);
        for other in [
            json!({ "returnValue": true, "subscribed": true }),
            json!({ "state": "Idle", "timestamp": "1" }),
        ] {
            assert_eq!(answer(&other, true, "x"), None);
        }
    }

    #[test]
    fn a_call_is_as_long_as_the_library_takes_it_for() {
        // Four pointers' worth, two integers and none between them on the television.
        let words = std::mem::size_of::<*mut c_void>();
        assert_eq!(std::mem::size_of::<Call>(), 4 * words + 8);
    }
}
