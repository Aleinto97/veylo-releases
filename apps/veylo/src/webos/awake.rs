//! LG's screen saver, turned down while a film plays, and while one left paused is a quiet screen of
//! our own (`player/quiet.rs`), which spares the panel as well.
//!
//! Two or three minutes after the last key it covers whatever is on the screen; only LG's own
//! full-screen video keeps it away, not an app's. But the television asks first: those who
//! registered with its power service are sent a request, and one of them answering no is enough,
//! until it asks again a few minutes later. An answer counts only on the connection that
//! registered, so both go through LG's helper library, which keeps one for the app.

use std::ffi::{c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::Instant;
use veylo_base::json;
use veylo_base::json::Value;

use super::log_line;
use super::luna::{client, on_answered, send, words_of};

/// The films that play.
static FILMS: AtomicUsize = AtomicUsize::new(0);
/// The television asks us before its screen saver comes.
static REGISTERED: AtomicBool = AtomicBool::new(false);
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

pub type Open = ();

/// A film that plays.
pub struct Hold(());

impl Hold {
    /// The first one registers, for as long as the app runs; where that did not work, or came to an
    /// end, the next one does.
    pub fn new() -> Self {
        FILMS.fetch_add(1, Ordering::AcqRel);
        if !REGISTERED.swap(true, Ordering::AcqRel) {
            // The library's first call waits for its answer, up to ten seconds: not on this thread.
            let _ = std::thread::Builder::new()
                .name("veylo-awake".into())
                .spawn(|| {
                    let words = json!({ "subscribe": true, "clientName": client() });
                    if !send(REGISTER, &words, on_request, true) {
                        log_line("the screen saver cannot be turned down");
                        REGISTERED.store(false, Ordering::Release);
                    }
                });
        }
        Self(())
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        FILMS.fetch_sub(1, Ordering::AcqRel);
    }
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
        REGISTERED.store(false, Ordering::Release);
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
}
