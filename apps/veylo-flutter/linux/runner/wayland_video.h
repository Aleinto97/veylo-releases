#ifndef VEYLO_WAYLAND_VIDEO_H_
#define VEYLO_WAYLAND_VIDEO_H_

#include <flutter_linux/flutter_linux.h>
#include <gtk/gtk.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct _VeyloWaylandVideo VeyloWaylandVideo;

// Render hooks exported by libveylo_bridge.so. Dart passes the table's address
// to "attachRust"; every hook except set_wakeup runs on the video thread with
// the subsurface's EGL context current.
typedef void (*VeyloRustWakeupFn)(void* user_data);

// Hooks v2: presentation telemetry. Every struct starts with its own size
// (sizeof as the runner was built), so either side can grow them by appending.
// Numbers only: nothing here names a stream, path or title.

// One render_gl call that drew, cleared or failed. Times are CLOCK_MONOTONIC
// nanoseconds; commit_seq is the surface commit's number (0 when nothing was
// committed: a failed draw or swap).
typedef struct VeyloPresentSample {
  uint32_t size;
  int32_t rc;  // render_gl's result; -1 also when eglSwapBuffers failed.
  uint64_t commit_seq;
  int64_t render_start_ns;
  int64_t render_end_ns;
  int64_t swap_end_ns;  // == render_end_ns where nothing is swapped.
} VeyloPresentSample;

// wp_presentation feedback for commit commit_seq (presented_ns in
// CLOCK_MONOTONIC nanoseconds, refresh_ns 0 when unknown, flags as
// wp_presentation_feedback.kind).
typedef struct VeyloPresentFeedback {
  uint32_t size;
  uint64_t commit_seq;
  int64_t presented_ns;
  uint32_t refresh_ns;
  uint32_t flags;
  uint8_t discarded;
} VeyloPresentFeedback;

// The output surface as it is described to the compositor now.
typedef struct VeyloSurfaceInfo {
  uint32_t size;
  int32_t depth;            // Bits per colour channel.
  int32_t transfer;         // 0 = SDR, 1 = PQ, 2 = HLG.
  uint32_t peak_nits;       // Described peak (0 for SDR).
  uint8_t path;             // 0 = wayland, 1 = x11_texture.
  uint8_t color_management; // wp_color_management_v1 is in use.
  uint8_t presentation_feedback;  // wp_presentation feedback is requested.
  uint8_t hdr_active;
  uint8_t p3_active;
  uint8_t wide_gamut;
  uint8_t can_pq;
  uint8_t can_hlg;
  uint8_t can_p3;
  uint32_t rejected_descriptions;  // Image descriptions the compositor refused.
} VeyloSurfaceInfo;

typedef struct VeyloRustRenderHooks {
  uint32_t version;  // 1, or 2 with the report_* hooks below.
  void (*set_wakeup)(VeyloRustWakeupFn cb, void* user_data);
  int32_t (*init_gl)(void* egl_display);  // 0 on success, < 0 on error.
  // fit: 0 = Fit, 1 = Fill, 2 = Stretch. Returns:
  //    1  a new frame was drawn: swap it in (counts as presented),
  //    0  it only cleared to black (before the first picture, or resized
  //       between pictures): swap it in,
  //   -2  nothing new at the same size: keep the current frame on screen, do
  //       NOT swap (the back buffer holds nothing worth showing),
  //   -1  (any other < 0) an error: do not swap.
  int32_t (*render_gl)(int32_t width, int32_t height, int32_t fit);
  void (*shutdown_gl)(void);
  // Version >= 2 only (may still be null). report_present and report_feedback
  // run on the thread that calls render_gl; report_surface on any thread.
  void (*report_present)(const VeyloPresentSample* sample);
  void (*report_feedback)(const VeyloPresentFeedback* feedback);
  void (*report_surface)(const VeyloSurfaceInfo* info);
} VeyloRustRenderHooks;

// Copies the table at hooks_ptr into *out: version 1 tables (which end at
// shutdown_gl) leave the v2 hooks null. False for an unknown version or a
// missing v1 hook, with *error_out set (free with g_free).
gboolean veylo_rust_render_hooks_copy(int64_t hooks_ptr,
                                      VeyloRustRenderHooks* out,
                                      char** error_out);

VeyloWaylandVideo* veylo_wayland_video_new(GtkWindow* window,
                                          FlView* view,
                                          FlMethodChannel* channel);
FlValue* veylo_wayland_video_screen(VeyloWaylandVideo* self);
FlValue* veylo_wayland_video_refresh(VeyloWaylandVideo* self);
gboolean veylo_wayland_video_attach(VeyloWaylandVideo* self,
                                    int64_t mpv_handle_ptr,
                                    gboolean hdr_output,
                                    char** error_out);
gboolean veylo_wayland_video_attach_rust(VeyloWaylandVideo* self,
                                         int64_t hooks_ptr,
                                         gboolean hdr_output,
                                         char** error_out);
void veylo_wayland_video_set_fit(VeyloWaylandVideo* self, int fit_mode);
// Rust mode: describes the picture to the compositor. hdr with transfer "pq"
// or "hlg" asks for native HDR (BT.2020 PQ/HLG passthrough) when HDR output is
// on, the subsurface is 10-bit and the compositor supports it (via
// wp_color_management_v1); anything else describes SDR. For SDR, gamut
// "p3" (or "auto" on a wide-gamut screen) describes Display P3 with an sRGB /
// gamma 2.2 transfer when the compositor can; "bt709" or nullptr (older
// callers) keeps BT.709. Returns a new map {"hdrActive": bool, "transfer":
// "pq" | "hlg" | "sdr", "p3Active": bool, "wideGamut": bool, "canDescribeP3":
// bool}: what the subsurface now shows (or will with the next frame, once the
// compositor accepted it) and what the screen offers.
FlValue* veylo_wayland_video_set_rust_color(VeyloWaylandVideo* self,
                                            gboolean hdr,
                                            const char* transfer,
                                            const char* gamut);
void veylo_wayland_video_set_rect(VeyloWaylandVideo* self,
                                  gboolean active,
                                  int x,
                                  int y,
                                  int width,
                                  int height);
void veylo_wayland_video_detach(VeyloWaylandVideo* self);
void veylo_wayland_video_free(VeyloWaylandVideo* self);

#ifdef __cplusplus
}
#endif

#endif  // VEYLO_WAYLAND_VIDEO_H_
