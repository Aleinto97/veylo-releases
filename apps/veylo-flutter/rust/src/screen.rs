use crate::engine::Screen;
use serde_json::Value;
use std::sync::RwLock;

#[derive(Clone, Copy, Default)]
struct ScreenState {
    caps: Option<Screen>,
    headroom: f64,
}

impl ScreenState {
    fn from_request(request: &Value) -> Self {
        if request["known"].as_bool() == Some(false) {
            return Self::default();
        }

        Self {
            caps: Some(Screen {
                hdr10: request["hdr10"].as_bool().unwrap_or(false),
                hlg: request["hlg"].as_bool().unwrap_or(false),
                hdr10_plus: request["hdr10_plus"].as_bool().unwrap_or(false),
                dolby_vision: request["dolby_vision"].as_bool().unwrap_or(false),
                peak_nits: request["peak_nits"]
                    .as_u64()
                    .and_then(|nits| u32::try_from(nits).ok())
                    .unwrap_or(0),
            }),
            headroom: request["headroom"].as_f64().unwrap_or(0.0).max(0.0),
        }
    }
}

#[derive(Default)]
struct ScreenStore(RwLock<ScreenState>);

impl ScreenStore {
    fn set(&self, request: &Value) {
        *self.0.write().unwrap_or_else(|err| err.into_inner()) = ScreenState::from_request(request);
    }

    fn get(&self) -> ScreenState {
        *self.0.read().unwrap_or_else(|err| err.into_inner())
    }
}

static SCREEN: ScreenStore = ScreenStore(RwLock::new(ScreenState {
    caps: None,
    headroom: 0.0,
}));

pub fn set(request: &Value) {
    SCREEN.set(request);
}

pub fn capabilities() -> Option<Screen> {
    SCREEN.get().caps
}

pub fn headroom() -> f64 {
    SCREEN.get().headroom
}

pub fn summary(hdr_output: bool) -> (String, String) {
    let mut caps = crate::display::screen();
    if cfg!(target_os = "linux") {
        caps = caps.or_else(capabilities);
    }
    describe(caps, hdr_output)
}

fn describe(caps: Option<Screen>, hdr_output: bool) -> (String, String) {
    let (title, mut about) = crate::display::summary(caps, hdr_output);
    // Flutter's HDR setting also applies to its Android surface and Linux subsurface.
    if !hdr_output && title.starts_with("HDR:") {
        about = "HDR output is set to Always SDR: HDR videos are tone-mapped.".into();
    }
    (title, about)
}

#[cfg(target_os = "windows")]
pub fn hwnd() -> Option<isize> {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM};

    // The crate enables Win32_Foundation and DXGI, without WindowsAndMessaging.
    // Use its ABI types for the three User32 exports needed here.
    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(
            callback: unsafe extern "system" fn(HWND, LPARAM) -> BOOL,
            param: LPARAM,
        ) -> BOOL;
        fn GetWindowThreadProcessId(hwnd: HWND, process_id: *mut u32) -> u32;
        fn GetClassNameW(hwnd: HWND, class_name: *mut u16, capacity: i32) -> i32;
    }

    const RUNNER_CLASS: &str = "FLUTTER_RUNNER_WIN32_WINDOW";

    unsafe extern "system" fn find(hwnd: HWND, param: LPARAM) -> BOOL {
        let mut process_id = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut process_id) };
        if process_id != std::process::id() {
            return BOOL(1);
        }

        let mut class_name = [0_u16; 64];
        let len = unsafe { GetClassNameW(hwnd, class_name.as_mut_ptr(), class_name.len() as i32) };
        if len == RUNNER_CLASS.len() as i32
            && class_name[..len as usize]
                .iter()
                .copied()
                .eq(RUNNER_CLASS.encode_utf16())
        {
            unsafe { *(param.0 as *mut HWND) = hwnd };
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut found = HWND::default();
    // EnumWindows calls back synchronously, while found is still on the stack.
    // FALSE also means the callback stopped early on the match.
    let _ = unsafe { EnumWindows(find, LPARAM((&mut found as *mut HWND) as isize)) };
    (!found.0.is_null()).then_some(found.0 as isize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn store_updates_and_clears_screen() {
        let store = ScreenStore::default();
        assert_eq!(store.get().caps, None);
        store.set(&json!({
            "known": true, "hdr10": true, "hlg": true,
            "hdr10_plus": true, "dolby_vision": true, "peak_nits": 1400, "headroom": 2.5
        }));
        assert_eq!(
            store.get().caps,
            Some(Screen {
                hdr10: true,
                hlg: true,
                hdr10_plus: true,
                dolby_vision: true,
                peak_nits: 1400
            })
        );
        assert_eq!(store.get().headroom, 2.5);
        store.set(&json!({"known": true}));
        assert_eq!(store.get().caps, Some(Screen::default()));
        store.set(&json!({"known": false}));
        assert_eq!(store.get().caps, None);
        assert_eq!(store.get().headroom, 0.0);
    }

    #[test]
    fn summary_reports_capabilities_and_override() {
        let hdr = Some(Screen {
            hdr10: true,
            peak_nits: 1000,
            ..Screen::default()
        });
        let (title, about) = describe(hdr, true);
        assert_eq!(title, "HDR: HDR10, up to 1000 nits");
        assert_eq!(about, "HDR videos play in HDR.");
        assert!(describe(hdr, false).1.contains("Always SDR"));
        assert_eq!(describe(Some(Screen::default()), true).0, "SDR");
    }
}
