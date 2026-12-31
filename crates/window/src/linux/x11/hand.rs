//! Pointers and fingers, by X's input extension.

use std::collections::HashMap;
use std::ffi::{c_int, c_ulong};

use egui::{vec2, MouseWheelSource, PointerButton, TouchPhase, Vec2};

use super::library::{Axis, HandEvent, Hands as Api, Id, Mask, ScrollAxis};
use super::server::Server;
use crate::input::{Input, Scrolled};

/// Numbers of `<X11/extensions/XI2.h>` that are used here.
#[rustfmt::skip]
mod is {
    use std::ffi::c_int;

    pub const ALL_DEVICES: c_int = 0;
    pub const ALL_MASTERS: c_int = 1;
    pub const DEVICE_CHANGED: c_int = 1;
    pub const PRESS: c_int = 4;
    pub const RELEASE: c_int = 5;
    pub const MOTION: c_int = 6;
    pub const ENTER: c_int = 7;
    pub const LEAVE: c_int = 8;
    pub const HIERARCHY: c_int = 11;
    pub const TOUCH_BEGIN: c_int = 18;
    pub const TOUCH_UPDATE: c_int = 19;
    pub const TOUCH_END: c_int = 20;
    /// Made by the server of something it tells in a better way, too.
    pub const EMULATED: c_int = 1 << 16;
    pub const AXIS: c_int = 2;
    pub const SCROLL_AXIS: c_int = 3;
}

pub struct Hands {
    api: &'static Api,
    /// What its events are called in the server.
    pub extension: c_int,
    /// How each device scrolls.
    devices: HashMap<c_int, Vec<Scroll>>,
}
#[derive(Clone, Copy)]
struct Scroll {
    number: c_int,
    is_across: bool,
    step: f64,
    value: f64,
}
impl Hands {
    pub fn new(server: &Server, window: Id) -> Result<Self, String> {
        let api = Api::get()?;
        let (mut extension, mut event, mut error) = (0, 0, 0);
        let (mut major, mut minor) = (2, 2);
        // SAFETY: a name that ends as it should, and places for numbers.
        let is_there = unsafe {
            let name = c"XInputExtension".as_ptr();
            let (x, display) = (server.x, server.display);
            (x.extension)(display, name, &mut extension, &mut event, &mut error) != 0
                && (api.version)(display, &mut major, &mut minor) == 0
        };
        if !is_there {
            return Err("this X server knows no pointers of today (XInput 2)".into());
        }
        let mut wanted = vec![
            is::DEVICE_CHANGED,
            is::PRESS,
            is::RELEASE,
            is::MOTION,
            is::ENTER,
            is::LEAVE,
        ];
        if (major, minor) >= (2, 2) {
            wanted.extend([is::TOUCH_BEGIN, is::TOUCH_UPDATE, is::TOUCH_END]);
        }
        select(api, server, window, is::ALL_MASTERS, &wanted);
        select(api, server, server.root, is::ALL_DEVICES, &[is::HIERARCHY]);
        let mut hands = Self {
            api,
            extension,
            devices: HashMap::new(),
        };
        hands.look(server);
        Ok(hands)
    }
    /// How the devices scroll, and where they stand now. (That changes while the pointer is elsewhere.)
    fn look(&mut self, server: &Server) {
        self.devices.clear();
        let mut count = 0;
        // SAFETY: a list as long as it says, of devices that have as many classes as they say, each beginning with its
        // kind; all of it is given back.
        unsafe {
            let all = (self.api.devices)(server.display, is::ALL_DEVICES, &mut count);
            if all.is_null() {
                return;
            }
            for device in std::slice::from_raw_parts(all, usize::try_from(count).unwrap_or(0)) {
                let count = usize::try_from(device.count).unwrap_or(0);
                let classes = match device.classes.is_null() {
                    true => &[],
                    false => std::slice::from_raw_parts(device.classes, count),
                };
                let mut scrolls = Vec::new();
                for class in classes
                    .iter()
                    .filter(|class| (***class).kind == is::SCROLL_AXIS)
                {
                    let axis = &*class.cast::<ScrollAxis>();
                    scrolls.push(Scroll {
                        number: axis.number,
                        is_across: axis.way == 2,
                        step: axis.step,
                        value: 0.0,
                    });
                }
                for class in classes.iter().filter(|class| (***class).kind == is::AXIS) {
                    let axis = &*class.cast::<Axis>();
                    let known = scrolls.iter_mut().filter(|one| one.number == axis.number);
                    known.for_each(|one| one.value = axis.value);
                }
                if !scrolls.is_empty() {
                    self.devices.insert(device.id, scrolls);
                }
            }
            (self.api.devices_end)(all);
        }
    }
    /// Whether the middle button was pressed: what is selected somewhere is written there then.
    ///
    /// # Safety
    /// `data` is what came with an event of this extension, of the kind `event`.
    pub unsafe fn hear(
        &mut self,
        server: &Server,
        event: c_int,
        data: *const HandEvent,
        input: &mut Input,
        last: &mut c_ulong,
    ) -> bool {
        if matches!(event, is::DEVICE_CHANGED | is::HIERARCHY) {
            self.look(server);
            return false;
        }
        // SAFETY: all the others begin like this.
        let Some(told) = (unsafe { data.as_ref() }) else {
            return false;
        };
        let at = [told.x as f32, told.y as f32];
        // (A finger's number is unique among all there are.)
        let finger = u64::from(told.detail.cast_unsigned());
        match event {
            is::ENTER => {
                self.look(server);
                input.point(at);
            }
            is::LEAVE => input.leave(),
            is::MOTION => {
                // SAFETY: a motion has all of it.
                let by = unsafe { self.scrolled(told) };
                if by != Vec2::ZERO {
                    let by = Scrolled::Lines(by);
                    input.scroll(by, TouchPhase::Move, MouseWheelSource::Unknown);
                }
                // (What is only a turn of the wheel says where the pointer is as well.)
                if !input.is_at(at) {
                    input.point(at);
                }
            }
            is::PRESS | is::RELEASE if told.flags & is::EMULATED == 0 => {
                let is_down = event == is::PRESS;
                if is_down {
                    *last = told.time;
                }
                let button = match told.detail {
                    1 => PointerButton::Primary,
                    2 => PointerButton::Middle,
                    3 => PointerButton::Secondary,
                    // Back and forward.
                    8 => PointerButton::Extra1,
                    9 => PointerButton::Extra2,
                    // The wheel of a server that knows no better.
                    wheel @ 4..=7 if is_down => {
                        let by = [vec2(0., 1.), vec2(0., -1.), vec2(1., 0.), vec2(-1., 0.)];
                        let by = Scrolled::Lines(by[wheel as usize - 4]);
                        input.scroll(by, TouchPhase::Move, MouseWheelSource::Unknown);
                        return false;
                    }
                    _ => return false,
                };
                if !input.is_at(at) {
                    input.point(at);
                }
                input.button(button, is_down);
                return is_down && button == PointerButton::Middle;
            }
            is::TOUCH_BEGIN => {
                *last = told.time;
                input.touch(finger, TouchPhase::Start, at, None);
            }
            is::TOUCH_UPDATE => input.touch(finger, TouchPhase::Move, at, None),
            is::TOUCH_END => input.touch(finger, TouchPhase::End, at, None),
            _ => {}
        }
        false
    }
    /// How many steps of a wheel a motion is.
    ///
    /// # Safety
    /// It is one.
    unsafe fn scrolled(&mut self, told: &HandEvent) -> Vec2 {
        let mut by = Vec2::ZERO;
        let Some(scrolls) = self.devices.get_mut(&told.source) else {
            return by;
        };
        if told.axes.mask.is_null() || told.axes.values.is_null() {
            return by;
        }
        // SAFETY: as many bytes as it says; there is a value for each bit that is set in them.
        let mut value = told.axes.values;
        let bytes = unsafe {
            std::slice::from_raw_parts(told.axes.mask, usize::try_from(told.axes.long).unwrap_or(0))
        };
        for (at, byte) in bytes.iter().enumerate() {
            for bit in (0..8).filter(|bit| byte >> bit & 1 != 0) {
                // SAFETY: as above.
                let now = unsafe {
                    let now = *value;
                    value = value.add(1);
                    now
                };
                let number = at as c_int * 8 + bit;
                for scroll in scrolls.iter_mut().filter(|scroll| scroll.number == number) {
                    let steps = (now - scroll.value) / scroll.step;
                    scroll.value = now;
                    // (Down is where the page goes here, and where the eyes go there.)
                    let steps = if steps.is_finite() {
                        -steps as f32
                    } else {
                        0.0
                    };
                    *(if scroll.is_across {
                        &mut by.x
                    } else {
                        &mut by.y
                    }) += steps;
                }
            }
        }
        by
    }
}
fn select(api: &Api, server: &Server, window: Id, device: c_int, events: &[c_int]) {
    let mut bits = [0_u8; 4];
    for event in events {
        bits[*event as usize / 8] |= 1 << (event % 8);
    }
    let mut mask = Mask {
        device,
        long: 4,
        bits: bits.as_mut_ptr(),
    };
    // SAFETY: one mask, as long as it says.
    unsafe { (api.select)(server.display, window, &mut mask, 1) };
}
