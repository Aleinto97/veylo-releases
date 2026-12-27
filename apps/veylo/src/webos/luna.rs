//! The television's own services ("Luna"), asked through LG's helper library, which keeps one
//! connection for the app.

use serde_json::{json, Value};
use std::ffi::{c_char, c_int, c_ulong, c_void, CStr, CString};
use std::sync::OnceLock;

use super::log_line;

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

pub fn client() -> String {
    std::env::var("APPID").unwrap_or_else(|_| super::APP_ID.into())
}

pub type Reply = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> bool;

/// Asks a service, which answers `reply` once, or (`multiple`) again and again.
pub fn send(to: &CStr, words: &Value, reply: Reply, multiple: bool) -> bool {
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
pub unsafe fn words_of(message: *mut c_void) -> Option<Value> {
    let text = (helpers()?.message)(message);
    if text.is_null() {
        return None;
    }
    serde_json::from_slice(CStr::from_ptr(text).to_bytes()).ok()
}

/// For an answer that matters only when it is a no.
pub unsafe extern "C" fn on_answered(_: *mut c_void, message: *mut c_void, _: *mut c_void) -> bool {
    if let Some(words) = words_of(message).filter(|w| w["returnValue"] == false) {
        log_line(&format!("the television says no: {}", words["errorText"]));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_is_as_long_as_the_library_takes_it_for() {
        // Four pointers' worth, two integers and none between them on the television.
        let words = std::mem::size_of::<*mut c_void>();
        assert_eq!(std::mem::size_of::<Call>(), 4 * words + 8);
    }
}
