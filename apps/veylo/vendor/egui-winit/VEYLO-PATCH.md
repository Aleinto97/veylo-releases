# Veylo's copy of egui-winit 0.38.1

This folder is the published `egui-winit` 0.38.1 crate (crates.io, MIT OR Apache-2.0, the egui
authors) with some key mappings added, used through `[patch.crates-io]` in the root `Cargo.toml`.

## Why

egui 0.38 knows a remote's Back (`Key::BrowserBack`), Play/Pause (`Key::MediaPlayPause`) and a
keyboard's menu key (`Key::Menu`), but `key_from_named_key` still drops a TV remote's channel keys,
its separate Play, Pause, Rewind and Fast forward keys and the button on a wired headset, and
Android's Menu key has no name in winit at all.

## The change

`src/lib.rs`:

- `key_from_named_key`: `NamedKey::ChannelUp => Key::PageUp`, `NamedKey::ChannelDown => Key::PageDown`
  (CH+ and CH-: the TV layout switches shelves with them, the player steps chapters);
  `NamedKey::MediaPlay` and `NamedKey::HeadsetHook => Key::MediaPlayPause`;
  `NamedKey::MediaPause => Key::Pause`; `NamedKey::MediaRewind => Key::ArrowLeft` and
  `NamedKey::MediaFastForward => Key::ArrowRight`.
- `key_from_winit_key`: Android's unnamed `KEYCODE_MENU`
  (`Key::Unidentified(NativeKey::Android(82))`) `=> Key::Menu`.

Nothing else differs from the published crate (its `Cargo.toml.orig` and `Cargo.lock` are not
copied).

## Dropping it

When egui-winit maps these keys itself, this copy and the `[patch.crates-io]` entry go away.
The 0.31 copy also mapped Back to Escape and used F34/F35 for Menu and Play; egui 0.38 has
those keys, and the app turns Back into Escape itself (`App::raw_input_hook`).
