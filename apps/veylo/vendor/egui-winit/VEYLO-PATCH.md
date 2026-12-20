# Veylo's copy of egui-winit 0.31.1

This folder is the published `egui-winit` 0.31.1 crate (crates.io, MIT OR Apache-2.0, the egui
authors) with a few key mappings added, used through `[patch.crates-io]` in `apps/veylo/Cargo.toml`.

## Why

On Android winit reports the Back key (the phone's back gesture or button, a TV remote's Back)
as `NamedKey::BrowserBack`. egui has no such key and `key_from_named_key` drops it, so Back
never reached the app: the player, menus and pages could only be left with on-screen buttons.

A TV remote's channel keys and its Play/Pause key were dropped the same way: egui has no
channel or media keys.

## The change

`src/lib.rs`, `key_from_named_key`:

- `NamedKey::BrowserBack => Key::Escape`. Every screen already treats Escape as "back".
- `NamedKey::ChannelUp => Key::PageUp`, `NamedKey::ChannelDown => Key::PageDown` (CH+ and CH-):
  the TV layout switches shelves with them, the player steps chapters.
- `NamedKey::MediaPlayPause | NamedKey::MediaPlay => Key::F35`: no keyboard sends F35, so the app
  reads it as the remote's Play key (`MEDIA_PLAY` in `src/lib.rs`): it plays the focused card on
  the TV layout and toggles pause in the player.
- `NamedKey::ContextMenu` and Android's unnamed `KEYCODE_MENU` (`Key::Unidentified(NativeKey::Android(82))`
  in `key_from_winit_key`) `=> Key::F34`: the remote's Menu key (`MENU_KEY`).

Nothing else differs from the published crate (`Cargo.toml.orig` and `.cargo_vcs_info.json`
aside).

Drop this copy when the app moves to an egui-winit that maps Back itself.
