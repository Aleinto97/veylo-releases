//! The pointer's picture.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr::NonNull;
use std::sync::OnceLock;

use egui::CursorIcon;
use veylo_base::library::Library;

use super::link::{number, object, size, Link, Proxy};
use super::protocol::{wl_pointer, wl_surface, wp_cursor_shape_device_v1};

/// The number a compositor knows a picture by, and its names in the themes. None: no picture at all.
fn shape(icon: CursorIcon) -> Option<(u32, &'static [&'static CStr])> {
    use CursorIcon as Icon;
    Some(match icon {
        Icon::None => return None,
        Icon::ContextMenu => (2, &[c"context-menu"]),
        Icon::Help => (3, &[c"help", c"question_arrow"]),
        Icon::PointingHand => (4, &[c"pointer", c"hand2", c"hand1"]),
        Icon::Progress => (5, &[c"progress", c"left_ptr_watch"]),
        Icon::Wait => (6, &[c"wait", c"watch"]),
        Icon::Cell => (7, &[c"cell", c"plus"]),
        Icon::Crosshair => (8, &[c"crosshair", c"cross"]),
        Icon::Text => (9, &[c"text", c"xterm"]),
        Icon::VerticalText => (10, &[c"vertical-text"]),
        Icon::Alias => (11, &[c"alias", c"link"]),
        Icon::Copy => (12, &[c"copy"]),
        Icon::Move => (13, &[c"move", c"fleur"]),
        Icon::NoDrop => (14, &[c"no-drop"]),
        Icon::NotAllowed => (15, &[c"not-allowed", c"crossed_circle"]),
        Icon::Grab => (16, &[c"grab", c"openhand"]),
        Icon::Grabbing => (17, &[c"grabbing", c"closedhand"]),
        Icon::ResizeEast => (18, &[c"e-resize", c"right_side"]),
        Icon::ResizeNorth => (19, &[c"n-resize", c"top_side"]),
        Icon::ResizeNorthEast => (20, &[c"ne-resize", c"top_right_corner"]),
        Icon::ResizeNorthWest => (21, &[c"nw-resize", c"top_left_corner"]),
        Icon::ResizeSouth => (22, &[c"s-resize", c"bottom_side"]),
        Icon::ResizeSouthEast => (23, &[c"se-resize", c"bottom_right_corner"]),
        Icon::ResizeSouthWest => (24, &[c"sw-resize", c"bottom_left_corner"]),
        Icon::ResizeWest => (25, &[c"w-resize", c"left_side"]),
        Icon::ResizeHorizontal => (26, &[c"ew-resize", c"sb_h_double_arrow"]),
        Icon::ResizeVertical => (27, &[c"ns-resize", c"sb_v_double_arrow"]),
        Icon::ResizeNeSw => (28, &[c"nesw-resize", c"fd_double_arrow"]),
        Icon::ResizeNwSe => (29, &[c"nwse-resize", c"bd_double_arrow"]),
        Icon::ResizeColumn => (30, &[c"col-resize", c"sb_h_double_arrow"]),
        Icon::ResizeRow => (31, &[c"row-resize", c"sb_v_double_arrow"]),
        Icon::AllScroll => (32, &[c"all-scroll", c"fleur"]),
        Icon::ZoomIn => (33, &[c"zoom-in"]),
        Icon::ZoomOut => (34, &[c"zoom-out"]),
        _ => (1, &[c"default", c"left_ptr"]),
    })
}

/// How the pointer looks over the window, and who draws it: the compositor if it can, else we from the theme.
pub struct Cursor {
    pub icon: CursorIcon,
    /// The message with which it came over the window. None: it is elsewhere.
    serial: Option<u32>,
    device: Option<Proxy>,
    themed: Option<Themed>,
}
struct Themed {
    surface: Proxy,
    shared: Proxy,
    theme: Option<(u32, Theme)>,
}
impl Cursor {
    /// `device`: who draws it; else `surface` and `shared` memory to draw it into.
    pub fn new(device: Option<Proxy>, ours: Option<(Proxy, Proxy)>) -> Self {
        let themed = |(surface, shared)| Themed {
            surface,
            shared,
            theme: None,
        };
        Self {
            icon: CursorIcon::Default,
            serial: None,
            device,
            themed: ours.map(themed),
        }
    }
    /// It came over the window (with this message), or left.
    pub fn over(&mut self, serial: Option<u32>) {
        self.serial = serial;
    }
    /// From now on it looks like this.
    pub fn look(&mut self, link: &Link, pointer: Proxy, icon: CursorIcon, scale: f32) {
        if self.icon != icon {
            self.icon = icon;
            self.show(link, pointer, scale);
        }
    }
    /// Shows it as it is to look. (A compositor forgets that whenever it comes over the window.)
    pub fn show(&mut self, link: &Link, pointer: Proxy, scale: f32) {
        let Some(serial) = self.serial else { return };
        let hide = || {
            let nothing = [size(serial), object(None), number(0), number(0)];
            link.ask(pointer, wl_pointer::ask::set_cursor, &nothing);
        };
        let Some((shape, names)) = shape(self.icon) else {
            return hide();
        };
        if let Some(device) = self.device {
            let with = [size(serial), size(shape)];
            return link.ask(device, wp_cursor_shape_device_v1::ask::set_shape, &with);
        }
        let Some(themed) = &mut self.themed else {
            return;
        };
        // (As sharp as the screen, in whole steps.)
        let scale = scale.ceil().clamp(1.0, 8.0) as u32;
        if themed.theme.as_ref().is_none_or(|(of, _)| *of != scale) {
            themed.theme = Theme::load(themed.shared, scale).map(|theme| (scale, theme));
        }
        let image = themed
            .theme
            .as_ref()
            .and_then(|(_, theme)| theme.find(names));
        let Some((image, buffer)) = image else { return };
        let surface = themed.surface;
        let at = |spot: u32| number((spot / scale).cast_signed());
        let (wide, high) = (
            number(image.wide.cast_signed()),
            number(image.high.cast_signed()),
        );
        link.ask(
            surface,
            wl_surface::ask::set_buffer_scale,
            &[number(scale.cast_signed())],
        );
        link.ask(
            surface,
            wl_surface::ask::attach,
            &[object(buffer), number(0), number(0)],
        );
        link.ask(
            surface,
            wl_surface::ask::damage_buffer,
            &[number(0), number(0), wide, high],
        );
        link.ask(surface, wl_surface::ask::commit, &[]);
        let with = [size(serial), object(surface), at(image.x), at(image.y)];
        link.ask(pointer, wl_pointer::ask::set_cursor, &with);
    }
}

type Handle = *mut c_void;
/// The functions of `<wayland-cursor.h>` that are used here.
struct Api {
    load: unsafe extern "C" fn(*const c_char, c_int, Handle) -> Handle,
    end: unsafe extern "C" fn(Handle),
    find: unsafe extern "C" fn(Handle, *const c_char) -> *const Found,
    buffer: unsafe extern "C" fn(*const Image) -> Option<Proxy>,
}
/// `wl_cursor`.
#[repr(C)]
struct Found {
    count: u32,
    images: *const *const Image,
    name: *const c_char,
}
/// `wl_cursor_image`.
#[repr(C)]
struct Image {
    wide: u32,
    high: u32,
    /// Where it points.
    x: u32,
    y: u32,
    delay: u32,
}
impl Api {
    fn get() -> Option<&'static Self> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        // SAFETY: a library of the system; each function is taken for what its header says it is.
        let load = || unsafe {
            let library = Library::open("libwayland-cursor.so.0").ok()?;
            Some(Api {
                load: library.get("wl_cursor_theme_load").ok()?,
                end: library.get("wl_cursor_theme_destroy").ok()?,
                find: library.get("wl_cursor_theme_get_cursor").ok()?,
                buffer: library.get("wl_cursor_image_get_buffer").ok()?,
            })
        };
        API.get_or_init(load).as_ref()
    }
}
/// The pictures of all pointers, in one size.
struct Theme(&'static Api, NonNull<c_void>);
impl Theme {
    /// The one that is set in the environment, or the system's own.
    fn load(shared: Proxy, scale: u32) -> Option<Self> {
        let api = Api::get()?;
        let name = std::env::var("XCURSOR_THEME").ok();
        let name = name.and_then(|name| CString::new(name).ok());
        let size = std::env::var("XCURSOR_SIZE").ok();
        let size = size.and_then(|size| size.parse::<u32>().ok());
        let size = size.filter(|size| (1..=512).contains(size)).unwrap_or(24) * scale;
        let name = name.as_ref().map_or(std::ptr::null(), |name| name.as_ptr());
        // SAFETY: a name or none, and the compositor's shared memory.
        let theme = unsafe { (api.load)(name, size.cast_signed(), shared.as_ptr()) };
        Some(Self(api, NonNull::new(theme)?))
    }
    fn find(&self, names: &[&CStr]) -> Option<(&Image, Proxy)> {
        let names = names.iter().chain(&[c"default", c"left_ptr"]);
        // SAFETY: its own theme; what is found belongs to that, and has as many pictures as it says.
        names.copied().find_map(|name| unsafe {
            let found = (self.0.find)(self.1.as_ptr(), name.as_ptr()).as_ref()?;
            let first = (found.count > 0).then(|| (*found.images).as_ref())??;
            Some((first, (self.0.buffer)(first)?))
        })
    }
}
impl Drop for Theme {
    fn drop(&mut self) {
        // SAFETY: nobody shows a picture of it any more: the next one is set at once.
        unsafe { (self.0.end)(self.1.as_ptr()) };
    }
}
