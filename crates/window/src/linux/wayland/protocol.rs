//! What can be said to a Wayland compositor and what it says, from the protocol's own papers (`wayland.xml` and
//! `wayland-protocols`): each message by its name, the kinds of what goes with it, and which objects these are.

#![allow(non_camel_case_types, non_upper_case_globals, dead_code)]

use std::ffi::{c_char, c_int};

/// `wl_interface`: what the library has to know of a kind of object.
#[repr(C)]
pub struct Interface {
    name: *const c_char,
    pub version: c_int,
    ask_count: c_int,
    asks: *const Message,
    tell_count: c_int,
    tells: *const Message,
    /// (Behind all that the library reads.)
    pub kind: Kind,
}
/// `wl_message`. Of the kinds: `i` a number, `u` one that is not negative, `f` one with a fraction, `s` a text, `o` an
/// object, `n` a new one, `a` bytes, `h` a file; `?` before one that may be missing, and in front of all the version
/// the message came with.
#[repr(C)]
pub struct Message {
    name: *const c_char,
    pub kinds: *const c_char,
    /// As many as there are kinds. None: any object, or none at all.
    objects: *const Option<&'static Interface>,
}
// SAFETY: all they point to is part of the program and never changes.
unsafe impl Sync for Interface {}
// SAFETY: as above.
unsafe impl Sync for Message {}

macro_rules! many {
    ($($thing:tt)*) => {
        <[&str]>::len(&[$(stringify!($thing)),*])
    };
}
macro_rules! object {
    (_) => {
        None
    };
    ($interface:ident) => {
        Some(&super::$interface::INTERFACE)
    };
}
macro_rules! message {
    ($name:ident $kinds:literal [$($object:tt)*]) => {
        Message {
            name: concat!(stringify!($name), "\0").as_ptr().cast(),
            kinds: concat!($kinds, "\0").as_ptr().cast(),
            objects: {
                static OBJECTS: [Option<&Interface>; many!($($object)*)] = [$(object!($object),)*];
                OBJECTS.as_ptr()
            },
        }
    };
}
macro_rules! protocol {
    ($($interface:ident $version:literal {
        asks { $($ask:ident $asked:literal [$($ask_object:tt)*];)* }
        tells { $($tell:ident $told:literal [$($tell_object:tt)*];)* }
    })+) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(usize)]
        pub enum Kind { $($interface,)+ }
        impl Kind {
            pub fn interface(self) -> &'static Interface {
                match self { $(Self::$interface => &$interface::INTERFACE,)+ }
            }
            pub fn from_number(number: usize) -> Option<Self> {
                const ALL: &[Kind] = &[$(Kind::$interface,)+];
                ALL.get(number).copied()
            }
        }
        $(
            pub mod $interface {
                use super::{Interface, Kind, Message};

                static ASKS: [Message; many!($($ask)*)] = [$(message!($ask $asked [$($ask_object)*]),)*];
                static TELLS: [Message; many!($($tell)*)] = [$(message!($tell $told [$($tell_object)*]),)*];
                pub static INTERFACE: Interface = Interface {
                    name: concat!(stringify!($interface), "\0").as_ptr().cast(),
                    version: $version,
                    ask_count: ASKS.len() as i32,
                    asks: ASKS.as_ptr(),
                    tell_count: TELLS.len() as i32,
                    tells: TELLS.as_ptr(),
                    kind: Kind::$interface,
                };
                /// The numbers of what can be said to it.
                pub mod ask {
                    enum All { $($ask,)* }
                    $(pub const $ask: u32 = All::$ask as u32;)*
                }
                /// The numbers of what it says.
                pub mod tell {
                    enum All { $($tell,)* }
                    $(pub const $tell: u32 = All::$tell as u32;)*
                }
            }
        )+
    };
}
#[rustfmt::skip]
protocol! {
    wl_registry 1 {
        asks {
            bind "usun" [_ _ _ _];
        }
        tells {
            global "usu" [_ _ _];
            global_remove "u" [_];
        }
    }
    wl_callback 1 {
        asks {}
        tells {
            done "u" [_];
        }
    }
    wl_compositor 6 {
        asks {
            create_surface "n" [wl_surface];
            create_region "n" [wl_region];
        }
        tells {}
    }
    wl_region 1 {
        asks {
            destroy "" [];
            add "iiii" [_ _ _ _];
            subtract "iiii" [_ _ _ _];
        }
        tells {}
    }
    wl_surface 6 {
        asks {
            destroy "" [];
            attach "?oii" [wl_buffer _ _];
            damage "iiii" [_ _ _ _];
            frame "n" [wl_callback];
            set_opaque_region "?o" [wl_region];
            set_input_region "?o" [wl_region];
            commit "" [];
            set_buffer_transform "2i" [_];
            set_buffer_scale "3i" [_];
            damage_buffer "4iiii" [_ _ _ _];
            offset "5ii" [_ _];
        }
        tells {
            enter "o" [wl_output];
            leave "o" [wl_output];
            preferred_buffer_scale "6i" [_];
            preferred_buffer_transform "6u" [_];
        }
    }
    wl_subcompositor 1 {
        asks {
            destroy "" [];
            get_subsurface "noo" [wl_subsurface wl_surface wl_surface];
        }
        tells {}
    }
    wl_subsurface 1 {
        asks {
            destroy "" [];
            set_position "ii" [_ _];
            place_above "o" [wl_surface];
            place_below "o" [wl_surface];
            set_sync "" [];
            set_desync "" [];
        }
        tells {}
    }
    wl_shm 1 {
        asks {
            create_pool "nhi" [wl_shm_pool _ _];
        }
        tells {
            format "u" [_];
        }
    }
    wl_shm_pool 1 {
        asks {
            create_buffer "niiiiu" [wl_buffer _ _ _ _ _];
            destroy "" [];
            resize "i" [_];
        }
        tells {}
    }
    wl_buffer 1 {
        asks {
            destroy "" [];
        }
        tells {
            release "" [];
        }
    }
    wl_seat 9 {
        asks {
            get_pointer "n" [wl_pointer];
            get_keyboard "n" [wl_keyboard];
            get_touch "n" [wl_touch];
            release "5" [];
        }
        tells {
            capabilities "u" [_];
            name "2s" [_];
        }
    }
    wl_pointer 9 {
        asks {
            set_cursor "u?oii" [_ wl_surface _ _];
            release "3" [];
        }
        tells {
            enter "uoff" [_ wl_surface _ _];
            leave "uo" [_ wl_surface];
            motion "uff" [_ _ _];
            button "uuuu" [_ _ _ _];
            axis "uuf" [_ _ _];
            frame "5" [];
            axis_source "5u" [_];
            axis_stop "5uu" [_ _];
            axis_discrete "5ui" [_ _];
            axis_value120 "8ui" [_ _];
            axis_relative_direction "9uu" [_ _];
        }
    }
    wl_keyboard 9 {
        asks {
            release "3" [];
        }
        tells {
            keymap "uhu" [_ _ _];
            enter "uoa" [_ wl_surface _];
            leave "uo" [_ wl_surface];
            key "uuuu" [_ _ _ _];
            modifiers "uuuuu" [_ _ _ _ _];
            repeat_info "4ii" [_ _];
        }
    }
    wl_touch 9 {
        asks {
            release "3" [];
        }
        tells {
            down "uuoiff" [_ _ wl_surface _ _ _];
            up "uui" [_ _ _];
            motion "uiff" [_ _ _ _];
            frame "" [];
            cancel "" [];
            shape "6iff" [_ _ _];
            orientation "6if" [_ _];
        }
    }
    wl_output 4 {
        asks {
            release "3" [];
        }
        tells {
            geometry "iiiiissi" [_ _ _ _ _ _ _ _];
            mode "uiii" [_ _ _ _];
            done "2" [];
            scale "2i" [_];
            name "4s" [_];
            description "4s" [_];
        }
    }
    wl_data_device_manager 3 {
        asks {
            create_data_source "n" [wl_data_source];
            get_data_device "no" [wl_data_device wl_seat];
        }
        tells {}
    }
    wl_data_device 3 {
        asks {
            start_drag "?oo?ou" [wl_data_source wl_surface wl_surface _];
            set_selection "?ou" [wl_data_source _];
            release "2" [];
        }
        tells {
            data_offer "n" [wl_data_offer];
            enter "uoff?o" [_ wl_surface _ _ wl_data_offer];
            leave "" [];
            motion "uff" [_ _ _];
            drop "" [];
            selection "?o" [wl_data_offer];
        }
    }
    wl_data_source 3 {
        asks {
            offer "s" [_];
            destroy "" [];
            set_actions "3u" [_];
        }
        tells {
            target "?s" [_];
            send "sh" [_ _];
            cancelled "" [];
            dnd_drop_performed "3" [];
            dnd_finished "3" [];
            action "3u" [_];
        }
    }
    wl_data_offer 3 {
        asks {
            accept "u?s" [_ _];
            receive "sh" [_ _];
            destroy "" [];
            finish "3" [];
            set_actions "3uu" [_ _];
        }
        tells {
            offer "s" [_];
            source_actions "3u" [_];
            action "3u" [_];
        }
    }
    zwp_primary_selection_device_manager_v1 1 {
        asks {
            create_source "n" [zwp_primary_selection_source_v1];
            get_device "no" [zwp_primary_selection_device_v1 wl_seat];
            destroy "" [];
        }
        tells {}
    }
    zwp_primary_selection_device_v1 1 {
        asks {
            set_selection "?ou" [zwp_primary_selection_source_v1 _];
            destroy "" [];
        }
        tells {
            data_offer "n" [zwp_primary_selection_offer_v1];
            selection "?o" [zwp_primary_selection_offer_v1];
        }
    }
    zwp_primary_selection_source_v1 1 {
        asks {
            offer "s" [_];
            destroy "" [];
        }
        tells {
            send "sh" [_ _];
            cancelled "" [];
        }
    }
    zwp_primary_selection_offer_v1 1 {
        asks {
            receive "sh" [_ _];
            destroy "" [];
        }
        tells {
            offer "s" [_];
        }
    }
    xdg_wm_base 6 {
        asks {
            destroy "" [];
            create_positioner "n" [_];
            get_xdg_surface "no" [xdg_surface wl_surface];
            pong "u" [_];
        }
        tells {
            ping "u" [_];
        }
    }
    xdg_surface 6 {
        asks {
            destroy "" [];
            get_toplevel "n" [xdg_toplevel];
            get_popup "n?oo" [_ xdg_surface _];
            set_window_geometry "iiii" [_ _ _ _];
            ack_configure "u" [_];
        }
        tells {
            configure "u" [_];
        }
    }
    xdg_toplevel 6 {
        asks {
            destroy "" [];
            set_parent "?o" [xdg_toplevel];
            set_title "s" [_];
            set_app_id "s" [_];
            show_window_menu "ouii" [wl_seat _ _ _];
            r#move "ou" [wl_seat _];
            resize "ouu" [wl_seat _ _];
            set_max_size "ii" [_ _];
            set_min_size "ii" [_ _];
            set_maximized "" [];
            unset_maximized "" [];
            set_fullscreen "?o" [wl_output];
            unset_fullscreen "" [];
            set_minimized "" [];
        }
        tells {
            configure "iia" [_ _ _];
            close "" [];
            configure_bounds "4ii" [_ _];
            wm_capabilities "5a" [_];
        }
    }
    zxdg_decoration_manager_v1 1 {
        asks {
            destroy "" [];
            get_toplevel_decoration "no" [zxdg_toplevel_decoration_v1 xdg_toplevel];
        }
        tells {}
    }
    zxdg_toplevel_decoration_v1 1 {
        asks {
            destroy "" [];
            set_mode "u" [_];
            unset_mode "" [];
        }
        tells {
            configure "u" [_];
        }
    }
    wp_viewporter 1 {
        asks {
            destroy "" [];
            get_viewport "no" [wp_viewport wl_surface];
        }
        tells {}
    }
    wp_viewport 1 {
        asks {
            destroy "" [];
            set_source "ffff" [_ _ _ _];
            set_destination "ii" [_ _];
        }
        tells {}
    }
    wp_fractional_scale_manager_v1 1 {
        asks {
            destroy "" [];
            get_fractional_scale "no" [wp_fractional_scale_v1 wl_surface];
        }
        tells {}
    }
    wp_fractional_scale_v1 1 {
        asks {
            destroy "" [];
        }
        tells {
            preferred_scale "u" [_];
        }
    }
    wp_cursor_shape_manager_v1 1 {
        asks {
            destroy "" [];
            get_pointer "no" [wp_cursor_shape_device_v1 wl_pointer];
            get_tablet_tool_v2 "no" [wp_cursor_shape_device_v1 _];
        }
        tells {}
    }
    wp_cursor_shape_device_v1 1 {
        asks {
            destroy "" [];
            set_shape "uu" [_ _];
        }
        tells {}
    }
    zwp_text_input_manager_v3 1 {
        asks {
            destroy "" [];
            get_text_input "no" [zwp_text_input_v3 wl_seat];
        }
        tells {}
    }
    zwp_text_input_v3 1 {
        asks {
            destroy "" [];
            enable "" [];
            disable "" [];
            set_surrounding_text "sii" [_ _ _];
            set_text_change_cause "u" [_];
            set_content_type "uu" [_ _];
            set_cursor_rectangle "iiii" [_ _ _ _];
            commit "" [];
        }
        tells {
            enter "o" [wl_surface];
            leave "o" [wl_surface];
            preedit_string "?sii" [_ _ _];
            commit_string "?s" [_];
            delete_surrounding_text "uu" [_ _];
            done "u" [_];
        }
    }
    xdg_activation_v1 1 {
        asks {
            destroy "" [];
            get_activation_token "n" [xdg_activation_token_v1];
            activate "so" [_ wl_surface];
        }
        tells {}
    }
    xdg_activation_token_v1 1 {
        asks {
            set_serial "uo" [_ wl_seat];
            set_app_id "s" [_];
            set_surface "o" [wl_surface];
            commit "" [];
            destroy "" [];
        }
        tells {
            done "s" [_];
        }
    }
}
