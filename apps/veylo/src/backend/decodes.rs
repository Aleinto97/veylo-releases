//! What this device decodes, for Play's choice (`sources.rs`). Its decoders are asked once, away
//! from the interface: a driver is opened for it and libraries are loaded.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use veylo_player::decoders::DecodeCaps;

static KNOWN: tokio::sync::OnceCell<DecodeCaps> = tokio::sync::OnceCell::const_new();
/// Settings has the hardware decoders switched off.
static WITHOUT_HARDWARE: AtomicBool = AtomicBool::new(false);
/// Play goes on without the answer after so long: every file counts as decoded then.
const PATIENCE: Duration = Duration::from_millis(1500);

pub(super) fn set_hardware_decoding(on: bool) {
    WITHOUT_HARDWARE.store(!on, Relaxed);
}

/// Asked from launch on, to be known when Play is pressed.
pub fn learn_decoders() {
    if let Some(runtime) = RUNTIME.get() {
        runtime.spawn(ask_once());
    }
}
/// Waits for the answer, for a moment.
pub(super) async fn decoders_known() {
    if !KNOWN.initialized() {
        let _ = tokio::time::timeout(PATIENCE, on_runtime(ask_once())).await;
    }
}
async fn ask_once() {
    let asked = KNOWN.get_or_try_init(|| async {
        let caps = tokio::task::spawn_blocking(ask).await.ok().flatten();
        if let Some(caps) = &caps {
            dev_log(&format!("this device decodes: {caps}"));
        }
        caps.ok_or(())
    });
    let _ = asked.await;
}
/// `None`: it could not be asked now.
fn ask() -> Option<DecodeCaps> {
    #[cfg(target_os = "android")]
    return crate::video_layer_android::decoders();
    #[cfg(not(target_os = "android"))]
    Some(veylo_player::decoders::probe())
}

/// Whether this device plays films without its hardware decoders: a computer does, by our own. (A
/// phone's or a television's processor is too slow for most of them.)
pub fn plays_in_software() -> bool {
    use veylo_player::decoders::WEAK_PROCESSOR;
    let known = KNOWN.get().filter(|_| !WEAK_PROCESSOR);
    known.is_some_and(|c| c.h264.software.is_some() && c.hevc.software.is_some())
}

/// The decode capabilities Play ranks by. `None` while they are not known: everything counts as
/// decoded in hardware.
#[cfg(not(test))]
pub fn decode_caps() -> Option<DecodeCaps> {
    let known = KNOWN.get().copied()?;
    let without_hardware = WITHOUT_HARDWARE.load(Relaxed);
    Some(if without_hardware {
        known.software_only()
    } else {
        known
    })
}
/// In a test, what that test says: settings are saved in others meanwhile.
#[cfg(test)]
pub fn decode_caps() -> Option<DecodeCaps> {
    tests::pretended()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    thread_local! {
        static HERE: std::cell::Cell<Option<DecodeCaps>> = const { std::cell::Cell::new(None) };
    }
    /// For a test that has a process of its own: links are checked on other threads.
    pub static EVERYWHERE: OnceLock<DecodeCaps> = OnceLock::new();

    pub(super) fn pretended() -> Option<DecodeCaps> {
        HERE.get().or_else(|| EVERYWHERE.get().copied())
    }
    /// Runs `f` with this thread's Play ranking seeing `caps` as the device's decoders.
    pub fn with_decode_caps<T>(caps: Option<DecodeCaps>, f: impl FnOnce() -> T) -> T {
        HERE.set(caps);
        let out = f();
        HERE.set(None);
        out
    }
}
