# Veylo's copy of egui-winit 0.31.1

This folder is the published `egui-winit` 0.31.1 crate (crates.io, MIT OR Apache-2.0, the egui
authors) with one addition, used through `[patch.crates-io]` in `apps/veylo/Cargo.toml`.

## Why

On Android winit reports the Back key (the phone's back gesture or button, a TV remote's Back)
as `NamedKey::BrowserBack`. egui has no such key and `key_from_named_key` drops it, so Back
never reached the app: the player, menus and pages could only be left with on-screen buttons.

## The change

`src/lib.rs`, `key_from_named_key`: `NamedKey::BrowserBack => Key::Escape`. Every screen already
treats Escape as "back". Nothing else differs from the published crate (`Cargo.toml.orig` and
`.cargo_vcs_info.json` aside).

Drop this copy when the app moves to an egui-winit that maps Back itself.
