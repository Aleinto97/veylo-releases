//! What this television is: LG's configuration service says which HDR its panel shows (it answers
//! LG's own script for web apps the same).

use std::ffi::{c_void, CStr};
use std::sync::OnceLock;
use veylo_base::json;
use veylo_base::json::Value;

use super::log_line;
use super::luna::{send, words_of};

const CONFIGS: &CStr = c"luna://com.webos.service.config/getConfigs";
const HDR: &str = "tv.model.supportHDR";
const DOLBY_VISION: &str = "tv.config.supportDolbyHDRContents";

/// What the panel shows as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Panel {
    pub hdr: bool,
    pub dolby_vision: bool,
}

static PANEL: OnceLock<Panel> = OnceLock::new();

/// What it shows, as far as it has said so. Until then a set that has this pipeline counts as one
/// that shows everything, as every one with an OLED or NanoCell panel does.
pub fn panel() -> Panel {
    PANEL.get().copied().unwrap_or(Panel {
        hdr: true,
        dolby_vision: true,
    })
}

/// Asks, once, at the start. (The library's first call waits for its answer, up to ten seconds.)
pub fn ask() {
    let _ = std::thread::Builder::new()
        .name("veylo-panel".into())
        .spawn(|| {
            if !send(
                CONFIGS,
                &json!({ "configNames": [HDR, DOLBY_VISION] }),
                on_configs,
                false,
            ) {
                log_line("the television does not say what its panel shows");
            }
        });
}

unsafe extern "C" fn on_configs(_: *mut c_void, message: *mut c_void, _: *mut c_void) -> bool {
    if let Some(panel) = words_of(message).as_ref().and_then(read) {
        log_line(&format!("the panel shows {panel:?}"));
        veylo_player::hwdec::starfish::set_dolby_vision(panel.dolby_vision);
        let _ = PANEL.set(panel);
    }
    true
}

/// What an answer says. A name the set does not know is left out of it: nothing is taken from that.
fn read(answer: &Value) -> Option<Panel> {
    let configs = answer.get("configs")?;
    let said = |name: &str| configs.get(name).and_then(Value::as_bool);
    let hdr = said(HDR);
    let dolby_vision = said(DOLBY_VISION);
    (hdr.is_some() || dolby_vision.is_some()).then(|| Panel {
        hdr: hdr.unwrap_or(true),
        dolby_vision: dolby_vision.unwrap_or(true),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_says_what_its_panel_shows() {
        let said = |configs: Value| read(&json!({ "returnValue": true, "configs": configs }));
        assert_eq!(
            said(json!({ HDR: true, DOLBY_VISION: true })),
            Some(Panel {
                hdr: true,
                dolby_vision: true
            })
        );
        // An UHD set without Dolby Vision.
        assert_eq!(
            said(json!({ HDR: true, DOLBY_VISION: false })),
            Some(Panel {
                hdr: true,
                dolby_vision: false
            })
        );
        // One that knows only the first name, or none, or does not answer.
        assert_eq!(
            said(json!({ HDR: false })),
            Some(Panel {
                hdr: false,
                dolby_vision: true
            })
        );
        assert_eq!(said(json!({})), None);
        assert_eq!(
            read(&json!({ "returnValue": false, "errorCode": -1 })),
            None
        );
    }
}
