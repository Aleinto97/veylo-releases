# Veylo's copy of egui_glow 0.31.1

This folder is the published `egui_glow` 0.31.1 crate (crates.io, MIT OR Apache-2.0, the egui
authors) with one change, used through `[patch.crates-io]` in `apps/veylo/Cargo.toml`.

## Why

egui's shaders ask for `precision mediump float` on OpenGL ES. Many GPUs compute mediump at full
precision anyway, but PowerVR (the owner's TCL TV) and some Mali GPUs really use 16-bit floats.
There, screen positions near 1920 px round to whole pixels and font-atlas coordinates land on
neighbouring texels: every glyph showed a faint box around it and slivers of the letters next to
it in the atlas, and thin lines and rounded edges were uneven.

## The change

`src/shader/vertex.glsl`: `precision highp float` (every GLSL ES vertex shader has highp).
`src/shader/fragment.glsl`: `precision highp float` where `GL_FRAGMENT_PRECISION_HIGH` is
defined, else mediump as before. Nothing else differs from the published crate (its
`examples/`, `Cargo.toml.orig`, `Cargo.lock` and `.cargo_vcs_info.json` are left out).

Drop this copy when the app moves to an egui_glow that asks for highp itself.
