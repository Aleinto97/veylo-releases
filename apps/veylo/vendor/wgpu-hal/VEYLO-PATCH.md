# Veylo's copy of wgpu-hal 24.0.4

This folder is the published `wgpu-hal` 24.0.4 crate (crates.io, MIT OR Apache-2.0,
gfx-rs developers) with one addition, used through `[patch.crates-io]` in
`apps/veylo/Cargo.toml`. The `examples/` folder and the crate's own `Cargo.lock`
are not copied; the three `[[example]]` tables are removed from `Cargo.toml`.

## Why

On Windows the app draws its interface with wgpu on Direct3D 12 and shows the video in a
separate swap chain underneath it (zero-copy from the hardware decoder, and HDR10 when the
display is in HDR). For the interface to sit on top of that picture its swap chain has to be
a DirectComposition swap chain with premultiplied alpha. Upstream 24.0.4 cannot do that for a
window: `egui-wgpu` creates the surface from the window handle, the window swap chain ignores
alpha, `map_acomposite_alpha_mode` always answers `DXGI_ALPHA_MODE_IGNORE`, and the swap chain
is private.

## What changed

- `src/dx12/veylo_composition.rs` (new): a process-wide hook. When one is installed and it
  returns an `IDCompositionVisual` for the window, the swap chain is created with
  `CreateSwapChainForComposition` and `DXGI_ALPHA_MODE_PREMULTIPLIED` and set as that
  visual's content. Any failure falls back to `CreateSwapChainForHwnd`, as upstream.
- `src/dx12/mod.rs`: `pub mod veylo_composition;` and the `SurfaceTarget::WndHandle` arm of
  `Surface::configure` asks the hook first.

Nothing else differs from the published crate (`diff -r` against the registry copy shows
exactly these two files). Without a hook the behaviour is upstream's.

## Dropping it

When eframe moves to a wgpu release that can present a window through a composition visual
with premultiplied alpha and lets the application add its own visual below, this copy and
the `[patch.crates-io]` entry go away.
