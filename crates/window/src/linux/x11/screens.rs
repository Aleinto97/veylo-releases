//! How large the screens are, and how large a point is on them.

use std::ffi::CStr;

use super::library::{Id, Screens as Api};
use super::server::{Said, Server};

/// One of them, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub at: [i32; 2],
    pub size: [i32; 2],
    /// Pictures in a second.
    pub rate: Option<f32>,
    /// Pixels in a point, by how large it is on the wall. (It may say nothing of that.)
    pub scale: f32,
}
/// All there are.
pub fn all(server: &Server) -> Vec<Screen> {
    let Ok(api) = Api::get() else {
        return Vec::new();
    };
    let display = server.display;
    let mut all = Vec::new();
    // SAFETY: what the library gives is as long as it says, and is given back.
    unsafe {
        let (mut major, mut minor) = (1, 3);
        if (api.version)(display, &mut major, &mut minor) == 0 {
            return all;
        }
        let told = (api.all)(display, server.root);
        let Some(of) = told.as_ref() else {
            return all;
        };
        let list = |at: *const Id, many: i32| match many > 0 && !at.is_null() {
            true => std::slice::from_raw_parts(at, many as usize),
            false => &[],
        };
        let modes = match of.mode_count > 0 && !of.modes.is_null() {
            true => std::slice::from_raw_parts(of.modes, of.mode_count as usize),
            false => &[],
        };
        for id in list(of.screens, of.count) {
            let one = (api.one)(display, told, *id);
            let Some(screen) = one.as_ref() else { continue };
            let mode = modes.iter().find(|mode| mode.id == screen.mode);
            if let Some(mode) = mode.filter(|_| screen.wide > 0 && screen.high > 0) {
                let lines = u64::from(mode.h[2]) * u64::from(mode.v[2]);
                let rate = (lines > 0).then_some((mode.clock as f64 / lines as f64) as f32);
                let first = list(screen.outputs, screen.output_count).first();
                let output = first.map(|id| (api.output)(display, told, *id));
                let size = output.and_then(|output| {
                    let size = output
                        .as_ref()
                        .map(|output| [output.wide_mm, output.high_mm]);
                    if !output.is_null() {
                        (api.output_end)(output);
                    }
                    size
                });
                all.push(Screen {
                    at: [screen.x, screen.y],
                    size: [screen.wide as i32, screen.high as i32],
                    rate,
                    scale: size.map_or(1.0, |mm| by_size([screen.wide, screen.high], mm)),
                });
            }
            (api.one_end)(one);
        }
        (api.all_end)(told);
    }
    all
}
/// How many pixels are in a point of a screen that is so large on the wall, in twelfths.
fn by_size([wide, high]: [u32; 2], mm: [u64; 2]) -> f32 {
    let [wide_mm, high_mm] = mm.map(|side| side as f64);
    // (Some say how it is shaped, and not how large it is.)
    if wide_mm < 32.0 || high_mm < 18.0 || matches!(mm, [160, 90] | [160, 100] | [16, 9] | [16, 10])
    {
        return 1.0;
    }
    let each = (f64::from(wide) * f64::from(high) / (wide_mm * high_mm)).sqrt();
    let scale = (each * 12.0 * 25.4 / 96.0).round() / 12.0;
    match scale.is_finite() && (1.0..=20.0).contains(&scale) {
        true => scale as f32,
        false => 1.0,
    }
}
/// What whoever sits there set: pixels in a point, on all screens. None: nobody set anything.
pub fn set(server: &Server) -> Option<f32> {
    let dots = by_settings(server).or_else(|| by_resources(server))?;
    let scale = dots / 96.0;
    (0.5..=20.0).contains(&scale).then_some(scale as f32)
}
/// Whose window has the desktop's settings.
pub fn settings_window(server: &Server) -> Id {
    // SAFETY: a plain question.
    unsafe { (server.x.owner)(server.display, server.atoms.settings_owner) }
}
fn by_settings(server: &Server) -> Option<f64> {
    let window = settings_window(server);
    let said = (window != 0).then(|| server.read(window, server.atoms.settings, false));
    match said?? {
        (_, Said::Bytes(bytes)) => read_settings(&bytes).filter(|dots| *dots > 0.0),
        _ => None,
    }
}
/// `Xft/DPI` of the desktop's settings (XSETTINGS), in dots an inch.
fn read_settings(bytes: &[u8]) -> Option<f64> {
    let is_little = *bytes.first()? == 0;
    let four = |at: usize| {
        let four: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
        Some(match is_little {
            true => u32::from_le_bytes(four),
            false => u32::from_be_bytes(four),
        })
    };
    let two = |at: usize| {
        let two: [u8; 2] = bytes.get(at..at + 2)?.try_into().ok()?;
        Some(usize::from(match is_little {
            true => u16::from_le_bytes(two),
            false => u16::from_be_bytes(two),
        }))
    };
    let count = four(8)?;
    let mut at = 12;
    for _ in 0..count {
        let kind = *bytes.get(at)?;
        let long = two(at + 2)?;
        let name = bytes.get(at + 4..at + 4 + long)?;
        // (Behind the name stands when it was changed.)
        let value = at + 4 + long.next_multiple_of(4) + 4;
        at = match kind {
            0 if name == b"Xft/DPI" => {
                return Some(f64::from(four(value)?.cast_signed()) / 1024.0);
            }
            0 => value + 4,
            1 => {
                value
                    + 4
                    + usize::try_from(four(value)?)
                        .ok()?
                        .checked_next_multiple_of(4)?
            }
            _ => value + 8,
        };
    }
    None
}
fn by_resources(server: &Server) -> Option<f64> {
    // (The library reads them once, when the line is opened.)
    let now = server.read(server.root, server.atoms.resources, false);
    let text = match now {
        Some((_, Said::Bytes(bytes))) => String::from_utf8_lossy(&bytes).into_owned(),
        _ => {
            // SAFETY: a text of the library's own, or none.
            let text = unsafe { (server.x.resources)(server.display) };
            if text.is_null() {
                return None;
            }
            // SAFETY: as above.
            unsafe { CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned()
        }
    };
    read_resources(&text)
}
fn read_resources(text: &str) -> Option<f64> {
    let line = text
        .lines()
        .find_map(|line| line.trim_start().strip_prefix("Xft.dpi:"))?;
    line.trim()
        .parse()
        .ok()
        .filter(|dots: &f64| dots.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_is_as_large_as_somebody_set_it() {
        assert_eq!(
            read_resources("Xcursor.size:\t24\nXft.dpi:\t144\nXft.x: 1"),
            Some(144.0)
        );
        assert_eq!(read_resources("Xft.dpi: many"), None);
        // One number, a text, a colour, and then the one that is looked for.
        let mut told = vec![0, 0, 0, 0, 1, 0, 0, 0, 4, 0, 0, 0];
        told.extend(b"\0\0\x05\0Net/A\0\0\0\x01\0\0\0\x07\0\0\0");
        told.extend(b"\x01\0\x03\0abc\0\x01\0\0\0\x05\0\0\0hello\0\0\0");
        told.extend(b"\x02\0\x01\0c\0\0\0\x01\0\0\0rrggbbaa");
        told.extend(b"\0\0\x07\0Xft/DPI\0\x01\0\0\0");
        told.extend((192_i32 * 1024).to_le_bytes());
        assert_eq!(read_settings(&told), Some(192.0));
        for end in 0..told.len() {
            read_settings(&told[..end]);
        }
        for at in 0..told.len() {
            let mut bad = told.clone();
            bad[at] ^= 0xff;
            read_settings(&bad);
        }
    }
    #[test]
    fn a_screen_says_how_large_it_is() {
        // A 27-inch one of 4K, one of a laptop, and one that only tells its shape.
        assert_eq!(by_size([3840, 2160], [597, 336]), 20.0 / 12.0);
        assert_eq!(by_size([1920, 1080], [344, 194]), 18.0 / 12.0);
        assert_eq!(by_size([1920, 1080], [160, 90]), 1.0);
        assert_eq!(by_size([1920, 1080], [0, 0]), 1.0);
    }
}
