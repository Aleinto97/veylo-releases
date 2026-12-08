#ifndef VEYLO_X11_VIDEO_TEXTURE_H_
#define VEYLO_X11_VIDEO_TEXTURE_H_

#include <flutter_linux/flutter_linux.h>
#include <gtk/gtk.h>
#include <stdint.h>

#include "wayland_video.h"

#ifdef __cplusplus
extern "C" {
#endif

// The Rust player's picture as a Flutter GL texture: the fallback presenter when
// the Wayland subsurface can't attach (X11, XWayland, GDK_BACKEND=x11). Flutter
// draws it with a Texture widget; the Rust renderer draws into an FBO on
// Flutter's raster thread, with Flutter's EGL context current, from populate.
G_DECLARE_FINAL_TYPE(VeyloRustGlTexture,
                     veylo_rust_gl_texture,
                     VEYLO,
                     RUST_GL_TEXTURE,
                     FlTextureGL)

// Validates the hooks table at hooks_ptr, registers a new texture with view's
// engine and starts the frame wakeups. Returns a new reference, or nullptr with
// *error_out set (free with g_free).
VeyloRustGlTexture* veylo_rust_gl_texture_attach(FlView* view,
                                                 int64_t hooks_ptr,
                                                 int fit_mode,
                                                 char** error_out);
// The id for Dart's Texture(textureId: ...).
int64_t veylo_rust_gl_texture_get_id(VeyloRustGlTexture* self);
// fit: 0 = Fit, 1 = Fill, 2 = Stretch.
void veylo_rust_gl_texture_set_fit(VeyloRustGlTexture* self, int fit_mode);
// The texture's size in physical pixels (the Texture widget's size times the
// device pixel ratio). Values <= 0 are ignored.
void veylo_rust_gl_texture_set_size(VeyloRustGlTexture* self, int width, int height);
// {"hdr": false, "transfer": "bt.1886", "peakNits": 0, "framesPresented": int,
//  "error": string?}: like veylo_wayland_video_refresh.
FlValue* veylo_rust_gl_texture_refresh(VeyloRustGlTexture* self);
// Stops wakeups, lets the raster thread release the GL side and unregisters the
// texture. Drops the caller's reference: self must not be used afterwards.
void veylo_rust_gl_texture_detach(VeyloRustGlTexture* self);

#ifdef __cplusplus
}
#endif

#endif  // VEYLO_X11_VIDEO_TEXTURE_H_
