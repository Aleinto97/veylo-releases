#include "wayland_video.h"

#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <gdk/gdkwayland.h>
#include <mpv/client.h>
#include <mpv/render.h>
#include <mpv/render_gl.h>
#include <pthread.h>
#include <wayland-client.h>
#include <wayland-egl.h>

#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
#include "color-management-v1-client.h"
#include <unistd.h>
#endif
#ifdef HAVE_WP_PRESENTATION
#include "presentation-time-client-protocol.h"
#endif

#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <cmath>
#include <condition_variable>
#include <cstddef>
#include <cstring>
#include <ctime>
#include <functional>
#include <future>
#include <memory>
#include <mutex>
#include <set>
#include <string>
#include <thread>
#include <vector>

// The v2 telemetry structs are part of the ABI with libveylo_bridge.so.
static_assert(sizeof(VeyloPresentSample) == 40, "VeyloPresentSample layout");
static_assert(sizeof(VeyloPresentFeedback) == 40, "VeyloPresentFeedback layout");
static_assert(sizeof(VeyloSurfaceInfo) == 32, "VeyloSurfaceInfo layout");
static_assert(offsetof(VeyloRustRenderHooks, report_present) ==
                  offsetof(VeyloRustRenderHooks, shutdown_gl) + sizeof(void*),
              "v2 hooks follow the v1 table");

gboolean veylo_rust_render_hooks_copy(int64_t hooks_ptr,
                                      VeyloRustRenderHooks* out,
                                      char** error_out) {
  *out = VeyloRustRenderHooks{};
  if (hooks_ptr == 0) {
    if (error_out) *error_out = g_strdup("Invalid Rust render hooks");
    return FALSE;
  }
  const auto* src = reinterpret_cast<const VeyloRustRenderHooks*>(hooks_ptr);
  const uint32_t version = src->version;
  if (version != 1 && version != 2) {
    if (error_out) {
      *error_out = g_strdup_printf("Unsupported Rust render hooks version %u", version);
    }
    return FALSE;
  }
  // A version 1 table ends at shutdown_gl: never read past it.
  std::memcpy(out, src,
              version >= 2 ? sizeof(VeyloRustRenderHooks)
                           : offsetof(VeyloRustRenderHooks, report_present));
  if (!out->set_wakeup || !out->init_gl || !out->render_gl || !out->shutdown_gl) {
    *out = VeyloRustRenderHooks{};
    if (error_out) *error_out = g_strdup("Incomplete Rust render hooks");
    return FALSE;
  }
  return TRUE;
}

namespace {

#ifdef HAVE_WP_PRESENTATION
using PresentationHandle = wp_presentation*;
#else
using PresentationHandle = void*;  // Never set: no presentation feedback.
#endif

int64_t monotonic_ns() {
  timespec ts{};
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return static_cast<int64_t>(ts.tv_sec) * 1000000000LL + ts.tv_nsec;
}

// What the video subsurface is described as to the compositor.
enum PictureTransfer : int { kTransferSdr = 0, kTransferPq = 1, kTransferHlg = 2 };
// SDR output gamut asked of the Rust player's subsurface.
enum OutputGamut : int { kGamutBt709 = 0, kGamutAuto = 1, kGamutP3 = 2 };

#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
constexpr uint32_t kReferenceWhite = 203;
// The Rust player's HDR passthrough carries no mastering peak to the runner:
// describe it with the common HDR10 grade unless the screen is brighter.
constexpr uint32_t kRustHdrPeak = 1000;
constexpr uint32_t kMaxPqNits = 10000;
constexpr uint32_t kPqMin = 50;  // 0.005 nits in Wayland's units.

struct ScreenColor {
  bool known = false;
  bool hdr = false;
  uint32_t peak = 0;
  // The screen's gamut (its target primaries when the compositor reports
  // them, else the preferred description's) is clearly wider than BT.709.
  bool wide_gamut = false;
};

// Area of the xy chromaticity triangle, coordinates * 1M as Wayland sends them.
static double GamutArea(const std::array<int32_t, 6>& xy) {
  const double rx = xy[0] / 1e6, ry = xy[1] / 1e6, gx = xy[2] / 1e6, gy = xy[3] / 1e6,
               bx = xy[4] / 1e6, by = xy[5] / 1e6;
  return std::fabs((gx - rx) * (by - ry) - (bx - rx) * (gy - ry)) / 2.0;
}

// BT.709 / sRGB primaries; a gamut counts as wide past 110% of this area.
static bool IsWideGamut(const std::array<int32_t, 6>& xy) {
  static const double kBt709Area =
      GamutArea({640000, 330000, 300000, 600000, 150000, 60000});
  return GamutArea(xy) > kBt709Area * 1.10;
}

static bool IsWideNamedPrimaries(uint32_t primaries) {
  switch (primaries) {
    case WP_COLOR_MANAGER_V1_PRIMARIES_GENERIC_FILM:
    case WP_COLOR_MANAGER_V1_PRIMARIES_BT2020:
    case WP_COLOR_MANAGER_V1_PRIMARIES_CIE1931_XYZ:
    case WP_COLOR_MANAGER_V1_PRIMARIES_DCI_P3:
    case WP_COLOR_MANAGER_V1_PRIMARIES_DISPLAY_P3:
    case WP_COLOR_MANAGER_V1_PRIMARIES_ADOBE_RGB:
      return true;
    default:
      return false;
  }
}

using ImageDescription = std::shared_ptr<wp_image_description_v1>;

struct PqDescription {
  int transfer = kTransferPq;  // kTransferPq or kTransferHlg; peak 0 = no description.
  uint32_t peak = 0;
  // SDR in Display P3 (sRGB/gamma 2.2 transfer) instead of HDR; peak stays 0.
  bool p3 = false;
  uint32_t min = kPqMin;
  uint32_t cll = 0;
  uint32_t fall = 0;
  std::array<int32_t, 8> mastering_primaries{};

  bool operator==(const PqDescription& other) const {
    return transfer == other.transfer && peak == other.peak && p3 == other.p3 &&
           min == other.min &&
           cll == other.cll &&
           fall == other.fall && mastering_primaries == other.mastering_primaries;
  }
};

// GDK dispatches the default Wayland queue on the platform thread. Keep colour
// feedback there, independently of the event queue used to create the video
// surface. No display round trip is required to answer screen or refresh.
class ColorManagement {
 public:
  ColorManagement(wl_display* display, FlMethodChannel* channel)
      : display_(display), channel_(channel) {
    registry_ = wl_display_get_registry(display_);
    static const wl_registry_listener listener = {
        [](void* data, wl_registry* registry, uint32_t id, const char* name,
           uint32_t version) {
          auto& self = *static_cast<ColorManagement*>(data);
          if (self.manager_ || std::strcmp(name, wp_color_manager_v1_interface.name)) {
            return;
          }
          self.Bind(registry, id, version);
        },
        [](void*, wl_registry*, uint32_t) {},
    };
    wl_registry_add_listener(registry_, &listener, this);
    auto* sync = wl_display_sync(display_);
    static const wl_callback_listener sync_listener = {
        [](void* data, wl_callback* callback, uint32_t) {
          auto& self = *static_cast<ColorManagement*>(data);
          wl_callback_destroy(callback);
          self.registry_sync_ = nullptr;
        },
    };
    registry_sync_ = sync;
    wl_callback_add_listener(sync, &sync_listener, this);
    wl_display_flush(display_);
  }

  ~ColorManagement() {
    if (registry_sync_) wl_callback_destroy(registry_sync_);
    ClearPreferenceQuery();
    if (feedback_) wp_color_management_surface_feedback_v1_destroy(feedback_);
    if (output_) wp_color_management_output_v1_destroy(output_);
    description_.reset();
    if (surface_) wp_color_management_surface_v1_destroy(surface_);
    if (manager_) wp_color_manager_v1_destroy(manager_);
    wl_registry_destroy(registry_);
    wl_display_flush(display_);
  }

  void SetSurfaces(wl_surface* parent, wl_surface* child, wl_output* output) {
    const bool surface_changed = child != child_ || (!child && parent != parent_);
    const bool output_changed = output != wl_output_;
    if (output_changed) screen_ = {};
    parent_ = parent;
    child_ = child;
    wl_output_ = output;
    if (output_changed) ConfigureOutput();
    if (surface_changed) ConfigureSurfaces();
    else if (output_changed && feedback_) QueryPreference();
  }

  ScreenColor screen() const { return screen_; }
  wp_color_management_surface_v1* surface() const { return surface_; }

  uint64_t description_generation() const { return description_generation_; }
  uint32_t rejected_descriptions() const { return rejected_descriptions_; }
  bool PqPending() const { return description_ && !description_ready_; }
  void DisablePq() { pq_disabled_ = true; }

  bool MayDescribePq() const {
    return registry_sync_ || (manager_ && (!manager_ready_ || CanDescribePq()));
  }

  bool CanDescribePq() const {
    return !pq_disabled_ && HasFeature(WP_COLOR_MANAGER_V1_FEATURE_PARAMETRIC) &&
           transfers_.count(WP_COLOR_MANAGER_V1_TRANSFER_FUNCTION_ST2084_PQ) &&
           primaries_.count(WP_COLOR_MANAGER_V1_PRIMARIES_BT2020) &&
           perceptual_;
  }

  bool CanDescribeHlg() const {
    return !pq_disabled_ && HasFeature(WP_COLOR_MANAGER_V1_FEATURE_PARAMETRIC) &&
           transfers_.count(WP_COLOR_MANAGER_V1_TRANSFER_FUNCTION_HLG) &&
           primaries_.count(WP_COLOR_MANAGER_V1_PRIMARIES_BT2020) &&
           perceptual_;
  }

  // SDR in Display P3: a parametric description with P3 primaries and an
  // sRGB-like transfer the compositor names.
  bool CanDescribeDisplayP3() const {
    return HasFeature(WP_COLOR_MANAGER_V1_FEATURE_PARAMETRIC) &&
           primaries_.count(WP_COLOR_MANAGER_V1_PRIMARIES_DISPLAY_P3) &&
           (transfers_.count(WP_COLOR_MANAGER_V1_TRANSFER_FUNCTION_SRGB) ||
            transfers_.count(WP_COLOR_MANAGER_V1_TRANSFER_FUNCTION_GAMMA22)) &&
           perceptual_;
  }

  // Called on the platform thread whenever NotifyChanged tells Dart.
  void SetOnChanged(std::function<void()> on_changed) { on_changed_ = std::move(on_changed); }

  ImageDescription RequestPq(const PqDescription& params) {
    if (params == params_) return description_ready_ ? description_ : nullptr;
    params_ = params;
    ++description_generation_;
    description_.reset();
    description_ready_ = false;
    if (params.p3) {
      auto* creator = wp_color_manager_v1_create_parametric_creator(manager_);
      wp_image_description_creator_params_v1_set_tf_named(
          creator, transfers_.count(WP_COLOR_MANAGER_V1_TRANSFER_FUNCTION_SRGB)
                       ? WP_COLOR_MANAGER_V1_TRANSFER_FUNCTION_SRGB
                       : WP_COLOR_MANAGER_V1_TRANSFER_FUNCTION_GAMMA22);
      wp_image_description_creator_params_v1_set_primaries_named(
          creator, WP_COLOR_MANAGER_V1_PRIMARIES_DISPLAY_P3);
      return Create(creator);
    }
    if (!params.peak) return nullptr;

    auto* creator = wp_color_manager_v1_create_parametric_creator(manager_);
    if (params.transfer == kTransferHlg) {
      // HLG is scene-referred: the compositor's defaults fit it, and PQ's
      // luminance and mastering metadata do not apply.
      wp_image_description_creator_params_v1_set_tf_named(
          creator, WP_COLOR_MANAGER_V1_TRANSFER_FUNCTION_HLG);
      wp_image_description_creator_params_v1_set_primaries_named(
          creator, WP_COLOR_MANAGER_V1_PRIMARIES_BT2020);
      return Create(creator);
    }
    wp_image_description_creator_params_v1_set_tf_named(
        creator, WP_COLOR_MANAGER_V1_TRANSFER_FUNCTION_ST2084_PQ);
    wp_image_description_creator_params_v1_set_primaries_named(
        creator, WP_COLOR_MANAGER_V1_PRIMARIES_BT2020);
    if (HasFeature(WP_COLOR_MANAGER_V1_FEATURE_SET_LUMINANCES)) {
      wp_image_description_creator_params_v1_set_luminances(
          creator, kPqMin, kMaxPqNits, kReferenceWhite);
    }
    uint32_t target_max = kMaxPqNits;
    if (HasFeature(WP_COLOR_MANAGER_V1_FEATURE_SET_MASTERING_DISPLAY_PRIMARIES)) {
      const auto& xy = params.mastering_primaries;
      if (xy[0]) {
        wp_image_description_creator_params_v1_set_mastering_display_primaries(
            creator, xy[0], xy[1], xy[2], xy[3], xy[4], xy[5], xy[6], xy[7]);
      }
      // Wayland represents target luminance as mastering luminance. Describe
      // the tone-mapped buffer using the same peak given to mpv.
      target_max = params.peak;
      wp_image_description_creator_params_v1_set_mastering_luminance(
          creator, params.min, target_max);
    }
    const uint32_t cll = std::min(params.cll, target_max);
    const uint32_t fall = std::min(params.fall, cll ? cll : target_max);
    if (cll) wp_image_description_creator_params_v1_set_max_cll(creator, cll);
    if (fall) wp_image_description_creator_params_v1_set_max_fall(creator, fall);
    return Create(creator);
  }

  // Sends the parametric description; it is usable once the compositor says ready.
  ImageDescription Create(wp_image_description_creator_params_v1* creator) {
    description_ = ImageDescription(
        wp_image_description_creator_params_v1_create(creator), wp_image_description_v1_destroy);
    static const wp_image_description_v1_listener listener = {
        [](void* data, wp_image_description_v1*, uint32_t, const char*) {
          auto& self = *static_cast<ColorManagement*>(data);
          self.description_.reset();
          ++self.rejected_descriptions_;
          g_message("veylo: compositor rejected the Wayland image description");
          self.NotifyChanged();
        },
        [](void* data, wp_image_description_v1*, uint32_t) {
          static_cast<ColorManagement*>(data)->PqReady();
        },
        [](void* data, wp_image_description_v1*, uint32_t, uint32_t) {
          static_cast<ColorManagement*>(data)->PqReady();
        },
    };
    wp_image_description_v1_add_listener(description_.get(), &listener, this);
    wl_display_flush(display_);
    return nullptr;
  }

 private:
  void Bind(wl_registry* registry, uint32_t id, uint32_t version) {
    manager_ = static_cast<wp_color_manager_v1*>(wl_registry_bind(
        registry, id, &wp_color_manager_v1_interface,
        std::min(version, static_cast<uint32_t>(wp_color_manager_v1_interface.version))));
    static const wp_color_manager_v1_listener listener = {
        [](void* data, wp_color_manager_v1*, uint32_t intent) {
          if (intent == WP_COLOR_MANAGER_V1_RENDER_INTENT_PERCEPTUAL) {
            static_cast<ColorManagement*>(data)->perceptual_ = true;
          }
        },
        [](void* data, wp_color_manager_v1*, uint32_t feature) {
          static_cast<ColorManagement*>(data)->features_.insert(feature);
        },
        [](void* data, wp_color_manager_v1*, uint32_t tf) {
          static_cast<ColorManagement*>(data)->transfers_.insert(tf);
        },
        [](void* data, wp_color_manager_v1*, uint32_t primaries) {
          static_cast<ColorManagement*>(data)->primaries_.insert(primaries);
        },
        [](void* data, wp_color_manager_v1*) {
          auto& self = *static_cast<ColorManagement*>(data);
          self.manager_ready_ = true;
          self.ConfigureOutput();
          self.ConfigureSurfaces();
        },
    };
    wp_color_manager_v1_add_listener(manager_, &listener, this);
  }

  bool HasFeature(uint32_t feature) const { return features_.count(feature); }

  void ConfigureOutput() {
    if (!manager_ready_) return;
    if (output_) wp_color_management_output_v1_destroy(output_);
    output_ = wl_output_ ? wp_color_manager_v1_get_output(manager_, wl_output_) : nullptr;
    if (!output_) return;
    static const wp_color_management_output_v1_listener listener = {
        [](void* data, wp_color_management_output_v1*) {
          static_cast<ColorManagement*>(data)->QueryPreference();
        },
    };
    wp_color_management_output_v1_add_listener(output_, &listener, this);
  }

  void ConfigureSurfaces() {
    if (!manager_ready_ || !parent_) return;
    ClearPreferenceQuery();
    if (feedback_) wp_color_management_surface_feedback_v1_destroy(feedback_);
    if (surface_) wp_color_management_surface_v1_destroy(surface_);
    surface_ = child_ ? wp_color_manager_v1_get_surface(manager_, child_) : nullptr;
    feedback_ = wp_color_manager_v1_get_surface_feedback(manager_, child_ ? child_ : parent_);
    static const wp_color_management_surface_feedback_v1_listener listener = {
        [](void* data, wp_color_management_surface_feedback_v1*, uint32_t) {
          static_cast<ColorManagement*>(data)->QueryPreference();
        },
        [](void* data, wp_color_management_surface_feedback_v1*, uint32_t, uint32_t) {
          static_cast<ColorManagement*>(data)->QueryPreference();
        },
    };
    wp_color_management_surface_feedback_v1_add_listener(feedback_, &listener, this);
    QueryPreference();
  }

  void ClearPreferenceQuery() {
    if (preference_) wp_image_description_v1_destroy(preference_);
    if (info_) wp_image_description_info_v1_destroy(info_);
    preference_ = nullptr;
    info_ = nullptr;
  }

  void QueryPreference(bool use_output = false) {
    if (!feedback_) return;
    ClearPreferenceQuery();
    querying_output_ = use_output;
    preferred_tf_ = 0;
    preferred_reference_ = 0;
    preferred_max_ = 0;
    preferred_target_max_ = 0;
    preferred_parametric_ = false;
    preferred_primaries_named_ = 0;
    preferred_primaries_ = {};
    preferred_target_primaries_ = {};
    if (use_output) {
      preference_ = wp_color_management_output_v1_get_image_description(output_);
    } else if (HasFeature(WP_COLOR_MANAGER_V1_FEATURE_PARAMETRIC)) {
      preference_ = wp_color_management_surface_feedback_v1_get_preferred_parametric(feedback_);
    } else {
      preference_ = wp_color_management_surface_feedback_v1_get_preferred(feedback_);
    }
    static const wp_image_description_v1_listener listener = {
        [](void* data, wp_image_description_v1*, uint32_t, const char*) {
          static_cast<ColorManagement*>(data)->FinishPreference();
        },
        [](void* data, wp_image_description_v1*, uint32_t) {
          static_cast<ColorManagement*>(data)->ReadPreference();
        },
        [](void* data, wp_image_description_v1*, uint32_t, uint32_t) {
          static_cast<ColorManagement*>(data)->ReadPreference();
        },
    };
    wp_image_description_v1_add_listener(preference_, &listener, this);
    wl_display_flush(display_);
  }

  void ReadPreference() {
    static const wp_image_description_info_v1_listener listener = {
        [](void* data, wp_image_description_info_v1* info) {
          auto& self = *static_cast<ColorManagement*>(data);
          wp_image_description_info_v1_destroy(info);
          self.info_ = nullptr;
          self.FinishPreference();
        },
        [](void*, wp_image_description_info_v1*, int32_t fd, uint32_t) { close(fd); },
        [](void* data, wp_image_description_info_v1*, int32_t r_x, int32_t r_y, int32_t g_x,
           int32_t g_y, int32_t b_x, int32_t b_y, int32_t, int32_t) {
          static_cast<ColorManagement*>(data)->preferred_primaries_ = {r_x, r_y, g_x,
                                                                       g_y, b_x, b_y};
        },
        [](void* data, wp_image_description_info_v1*, uint32_t primaries) {
          static_cast<ColorManagement*>(data)->preferred_primaries_named_ = primaries;
        },
        [](void*, wp_image_description_info_v1*, uint32_t) {},
        [](void* data, wp_image_description_info_v1*, uint32_t tf) {
          static_cast<ColorManagement*>(data)->preferred_tf_ = tf;
        },
        [](void* data, wp_image_description_info_v1*, uint32_t, uint32_t max,
           uint32_t reference) {
          auto& self = *static_cast<ColorManagement*>(data);
          self.preferred_max_ = max;
          self.preferred_reference_ = reference;
          self.preferred_parametric_ = true;
        },
        [](void* data, wp_image_description_info_v1*, int32_t r_x, int32_t r_y, int32_t g_x,
           int32_t g_y, int32_t b_x, int32_t b_y, int32_t, int32_t) {
          static_cast<ColorManagement*>(data)->preferred_target_primaries_ = {
              r_x, r_y, g_x, g_y, b_x, b_y};
        },
        [](void* data, wp_image_description_info_v1*, uint32_t, uint32_t max) {
          static_cast<ColorManagement*>(data)->preferred_target_max_ = max;
        },
        [](void*, wp_image_description_info_v1*, uint32_t) {},
        [](void*, wp_image_description_info_v1*, uint32_t) {},
    };
    info_ = wp_image_description_v1_get_information(preference_);
    wp_image_description_info_v1_add_listener(info_, &listener, this);
    wl_display_flush(display_);
  }

  void FinishPreference() {
    ClearPreferenceQuery();
    if (!preferred_parametric_ && !querying_output_ && output_) {
      QueryPreference(true);
      return;
    }
    const bool pq = preferred_tf_ == WP_COLOR_MANAGER_V1_TRANSFER_FUNCTION_ST2084_PQ;
    const uint32_t peak = preferred_target_max_ ? preferred_target_max_ : preferred_max_;
    const bool bright_preference = !querying_output_ && preferred_target_max_ >= 400;
    const bool capable_output = querying_output_ && CanDescribePq() &&
                                peak > std::max(kReferenceWhite, preferred_reference_);
    // The target primaries are the screen's own gamut; without them the
    // preferred description's primaries (named, else as coordinates) stand in.
    bool wide = false;
    if (preferred_target_primaries_[0] || preferred_target_primaries_[2]) {
      wide = IsWideGamut(preferred_target_primaries_);
    } else if (preferred_primaries_named_) {
      wide = IsWideNamedPrimaries(preferred_primaries_named_);
    } else if (preferred_primaries_[0] || preferred_primaries_[2]) {
      wide = IsWideGamut(preferred_primaries_);
    }
    screen_ = {preferred_parametric_, pq || bright_preference || capable_output, peak, wide};
    NotifyChanged();
  }

  void PqReady() {
    description_ready_ = true;
    NotifyChanged();
  }

  void NotifyChanged() const {
    fl_method_channel_invoke_method(channel_, "changed", nullptr, nullptr, nullptr,
                                    nullptr);
    if (on_changed_) on_changed_();
  }

  wl_display* display_;
  FlMethodChannel* channel_;
  wl_registry* registry_ = nullptr;
  wl_callback* registry_sync_ = nullptr;
  wp_color_manager_v1* manager_ = nullptr;
  wl_surface* parent_ = nullptr;
  wl_surface* child_ = nullptr;
  wl_output* wl_output_ = nullptr;
  wp_color_management_output_v1* output_ = nullptr;
  wp_color_management_surface_v1* surface_ = nullptr;
  wp_color_management_surface_feedback_v1* feedback_ = nullptr;
  wp_image_description_v1* preference_ = nullptr;
  wp_image_description_info_v1* info_ = nullptr;
  ImageDescription description_;
  std::set<uint32_t> features_;
  std::set<uint32_t> transfers_;
  std::set<uint32_t> primaries_;
  bool manager_ready_ = false;
  bool perceptual_ = false;
  bool description_ready_ = false;
  bool pq_disabled_ = false;
  uint64_t description_generation_ = 0;
  uint32_t rejected_descriptions_ = 0;
  PqDescription params_;
  ScreenColor screen_;
  uint32_t preferred_tf_ = 0;
  bool querying_output_ = false;
  uint32_t preferred_reference_ = 0;
  uint32_t preferred_max_ = 0;
  uint32_t preferred_target_max_ = 0;
  bool preferred_parametric_ = false;
  uint32_t preferred_primaries_named_ = 0;
  std::array<int32_t, 6> preferred_primaries_{};
  std::array<int32_t, 6> preferred_target_primaries_{};
  std::function<void()> on_changed_;
};
#endif

struct WaylandGlobals {
  wl_compositor* compositor = nullptr;
  wl_subcompositor* subcompositor = nullptr;
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
  bool color_manager = false;
#endif
#ifdef HAVE_WP_PRESENTATION
  // Rust mode binds wp_presentation for presentation feedback.
  bool want_presentation = false;
  wp_presentation* presentation = nullptr;
  bool clock_known = false;
  uint32_t clock_id = 0;
#endif
};

#ifdef HAVE_WP_PRESENTATION
// Sent once, right after the bind; the user data is cleared after the
// round trip that delivers it (it points at a WaylandGlobals on the stack).
void presentation_clock_id_cb(void* data, wp_presentation*, uint32_t clock_id) {
  auto* g = static_cast<WaylandGlobals*>(data);
  if (!g) return;
  g->clock_known = true;
  g->clock_id = clock_id;
}

const wp_presentation_listener kPresentationListener = {
    presentation_clock_id_cb,
};
#endif

void registry_global_cb(void* data,
                        wl_registry* registry,
                        uint32_t name,
                        const char* interface,
                        uint32_t version) {
  auto* g = static_cast<WaylandGlobals*>(data);
  if (std::strcmp(interface, wl_compositor_interface.name) == 0) {
    uint32_t v = version < 4 ? version : 4;
    g->compositor = static_cast<wl_compositor*>(
        wl_registry_bind(registry, name, &wl_compositor_interface, v));
  } else if (std::strcmp(interface, wl_subcompositor_interface.name) == 0) {
    g->subcompositor = static_cast<wl_subcompositor*>(
        wl_registry_bind(registry, name, &wl_subcompositor_interface, 1));
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
  } else if (std::strcmp(interface, wp_color_manager_v1_interface.name) == 0) {
    g->color_manager = true;
#endif
#ifdef HAVE_WP_PRESENTATION
  } else if (g->want_presentation && !g->presentation &&
             std::strcmp(interface, wp_presentation_interface.name) == 0) {
    g->presentation = static_cast<wp_presentation*>(
        wl_registry_bind(registry, name, &wp_presentation_interface, 1));
    if (g->presentation) {
      wp_presentation_add_listener(g->presentation, &kPresentationListener, g);
    }
#endif
  }
}

void registry_global_remove_cb(void*, wl_registry*, uint32_t) {}

const wl_registry_listener kRegistryListener = {
    registry_global_cb,
    registry_global_remove_cb,
};

void* mpv_egl_get_proc_address(void*, const char* name) {
  return reinterpret_cast<void*>(eglGetProcAddress(name));
}

struct RenderShared {
  std::mutex mutex;
  std::condition_variable cv;
  // The subsurface's buffer size in physical pixels and its buffer scale. The platform thread
  // only writes them here: the render thread sets the scale and the opaque region on the surface
  // itself, with the buffer of that size, so both always land in the same commit.
  int width = 1;
  int height = 1;
  int scale = 1;
  bool frame = true;
  bool quit = false;
  bool redraw = false;
  std::mutex presentation_mutex;
  // Guarded by presentation_mutex. The platform thread changes mpv's
  // options, then hands the matching description to the render thread.
  bool changing_color = false;
  uint32_t target_peak = 0;
  int target_transfer = kTransferSdr;  // Rust mode: what next_description describes.
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
  wp_color_management_surface_v1* color_surface = nullptr;
  ImageDescription next_description;
#endif
  int depth = 8;            // Set before attach returns.
  std::atomic<int64_t> frames_presented{0};
  std::atomic<uint32_t> presented_peak{0};
  std::atomic<int> presented_transfer{kTransferSdr};
  std::atomic<int> fit_mode{0};  // Rust renderer: 0 = Fit, 1 = Fill, 2 = Stretch.
};

void mpv_update_cb(void* ctx) {
  auto* shared = static_cast<RenderShared*>(ctx);
  {
    std::lock_guard<std::mutex> lock(shared->mutex);
    shared->frame = true;
  }
  shared->cv.notify_all();
}

void set_opaque_region(wl_compositor* compositor,
                       wl_surface* surface,
                       int32_t w,
                       int32_t h) {
  if (!compositor || !surface) return;
  wl_region* region = wl_compositor_create_region(compositor);
  wl_region_add(region, 0, 0, w, h);
  wl_surface_set_opaque_region(surface, region);
  wl_region_destroy(region);
}

// Render thread, before drawing the first buffer of a new size or scale: resizes the EGL window
// and sets the surface's buffer scale and opaque region (surface coordinates), all of which go out
// with the commit eglSwapBuffers makes for that buffer. Never from the platform thread while the
// render thread commits buffers: a commit in between would pair the new scale with a buffer of
// the old size (a protocol error when the scale doesn't divide it, a wrongly sized picture
// otherwise).
void apply_surface_geometry(wl_compositor* compositor,
                            wl_surface* surface,
                            wl_egl_window* egl_win,
                            int width,
                            int height,
                            int scale) {
  scale = scale > 1 ? scale : 1;
  wl_egl_window_resize(egl_win, width, height, 0, 0);
  wl_surface_set_buffer_scale(surface, scale);
  set_opaque_region(compositor, surface, width / scale, height / scale);
}

void get_view_geometry(GtkWidget* view,
                       GtkWidget* toplevel,
                       int* out_x,
                       int* out_y,
                       int* out_w,
                       int* out_h,
                       int* out_scale) {
  gint x = 0, y = 0;
  if (!gtk_widget_translate_coordinates(view, toplevel, 0, 0, &x, &y)) {
    x = 0;
    y = 0;
  }
  int w = gtk_widget_get_allocated_width(view);
  int h = gtk_widget_get_allocated_height(view);
  int scale = gtk_widget_get_scale_factor(view);
  *out_x = x;
  *out_y = y;
  *out_w = w > 1 ? w : 1;
  *out_h = h > 1 ? h : 1;
  *out_scale = scale > 1 ? scale : 1;
}

struct EglWindow {
  EGLContext context = EGL_NO_CONTEXT;
  EGLSurface surface = EGL_NO_SURFACE;
  int depth = 8;
};

EglWindow create_egl_window(EGLDisplay display, wl_egl_window* window,
                            bool prefer_ten_bit) {
  const EGLint gl_attrs[] = {
      EGL_CONTEXT_MAJOR_VERSION, 3,
      EGL_CONTEXT_MINOR_VERSION, 2,
      EGL_CONTEXT_OPENGL_PROFILE_MASK, EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
      EGL_NONE,
  };
  const EGLint gles_attrs[] = {EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE};

  for (int depth : {10, 8}) {
    if (depth == 10 && !prefer_ten_bit) continue;
    for (EGLenum api : {EGL_OPENGL_API, EGL_OPENGL_ES_API}) {
      if (!eglBindAPI(api)) continue;
      const bool desktop = api == EGL_OPENGL_API;
      const EGLint attrs[] = {
          EGL_SURFACE_TYPE, EGL_WINDOW_BIT,
          EGL_RENDERABLE_TYPE, desktop ? EGL_OPENGL_BIT : EGL_OPENGL_ES3_BIT,
          EGL_RED_SIZE, depth,
          EGL_GREEN_SIZE, depth,
          EGL_BLUE_SIZE, depth,
          EGL_ALPHA_SIZE, 0,
          EGL_NONE,
      };
      EGLint count = 0;
      if (!eglChooseConfig(display, attrs, nullptr, 0, &count) || count < 1) continue;
      std::vector<EGLConfig> configs(count);
      if (!eglChooseConfig(display, attrs, configs.data(), count, &count)) continue;
      configs.resize(count);

      // EGL channel-size requests are minima. Check the actual channel sizes
      // so mpv's dithering depth matches the buffer sent to the compositor.
      for (EGLConfig config : configs) {
        EGLint red = 0, green = 0, blue = 0, alpha = 0;
        eglGetConfigAttrib(display, config, EGL_RED_SIZE, &red);
        eglGetConfigAttrib(display, config, EGL_GREEN_SIZE, &green);
        eglGetConfigAttrib(display, config, EGL_BLUE_SIZE, &blue);
        eglGetConfigAttrib(display, config, EGL_ALPHA_SIZE, &alpha);
        if (red != depth || green != depth || blue != depth ||
            (depth == 10 && alpha != 0 && alpha != 2)) {
          continue;
        }

        EGLContext context = eglCreateContext(
            display, config, EGL_NO_CONTEXT, desktop ? gl_attrs : gles_attrs);
        if (context == EGL_NO_CONTEXT) continue;
        EGLSurface surface = eglCreateWindowSurface(
            display, config, reinterpret_cast<EGLNativeWindowType>(window), nullptr);
        if (surface != EGL_NO_SURFACE && eglMakeCurrent(display, surface, surface, context)) {
          return {context, surface, depth};
        }
        if (surface != EGL_NO_SURFACE) eglDestroySurface(display, surface);
        eglDestroyContext(display, context);
      }
    }
  }
  return {};
}

// The Rust renderer imports dma-bufs and samples 16-bit planes, so it wants
// OpenGL ES 3 (EGL_EXT_image_dma_buf_import, GL_EXT_texture_norm16 on Mesa).
// Desktop OpenGL is the fallback. The surface is opaque RGB: 10-bit
// (RGB10 or RGB10_A2) first when native HDR output may be used, so PQ/HLG
// passthrough does not band, and 8-bit otherwise or when no 10-bit config works.
EglWindow create_rust_egl_window(EGLDisplay display, wl_egl_window* window,
                                 bool prefer_ten_bit) {
  const EGLint gles_attrs[] = {EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE};
  const EGLint gl_attrs[] = {
      EGL_CONTEXT_MAJOR_VERSION, 3,
      EGL_CONTEXT_MINOR_VERSION, 2,
      EGL_CONTEXT_OPENGL_PROFILE_MASK, EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
      EGL_NONE,
  };

  for (int depth : {10, 8}) {
    if (depth == 10 && !prefer_ten_bit) continue;
    for (EGLenum api : {EGL_OPENGL_ES_API, EGL_OPENGL_API}) {
      if (!eglBindAPI(api)) continue;
      const bool desktop = api == EGL_OPENGL_API;
      const EGLint attrs[] = {
          EGL_SURFACE_TYPE, EGL_WINDOW_BIT,
          EGL_RENDERABLE_TYPE, desktop ? EGL_OPENGL_BIT : EGL_OPENGL_ES3_BIT,
          EGL_RED_SIZE, depth,
          EGL_GREEN_SIZE, depth,
          EGL_BLUE_SIZE, depth,
          EGL_ALPHA_SIZE, 0,
          EGL_NONE,
      };
      EGLint count = 0;
      if (!eglChooseConfig(display, attrs, nullptr, 0, &count) || count < 1) continue;
      std::vector<EGLConfig> configs(count);
      if (!eglChooseConfig(display, attrs, configs.data(), count, &count)) continue;
      configs.resize(count);

      // Channel sizes are minima: prefer exact RGB at this depth, then (8-bit
      // only) take any match. A 10-bit surface must be exactly RGB10(_A2).
      for (bool exact : {true, false}) {
        if (depth == 10 && !exact) continue;
        for (EGLConfig config : configs) {
          EGLint red = 0, green = 0, blue = 0, alpha = 0;
          eglGetConfigAttrib(display, config, EGL_RED_SIZE, &red);
          eglGetConfigAttrib(display, config, EGL_GREEN_SIZE, &green);
          eglGetConfigAttrib(display, config, EGL_BLUE_SIZE, &blue);
          eglGetConfigAttrib(display, config, EGL_ALPHA_SIZE, &alpha);
          const bool matches = red == depth && green == depth && blue == depth &&
                               (depth != 10 || alpha == 0 || alpha == 2);
          if (matches != exact) continue;

          EGLContext context = eglCreateContext(
              display, config, EGL_NO_CONTEXT, desktop ? gl_attrs : gles_attrs);
          if (context == EGL_NO_CONTEXT) continue;
          EGLSurface surface = eglCreateWindowSurface(
              display, config, reinterpret_cast<EGLNativeWindowType>(window), nullptr);
          if (surface != EGL_NO_SURFACE && eglMakeCurrent(display, surface, surface, context)) {
            return {context, surface, red};
          }
          if (surface != EGL_NO_SURFACE) eglDestroySurface(display, surface);
          eglDestroyContext(display, context);
        }
      }
    }
  }
  return {};
}

bool has_egl_extension(const char* extensions, const char* name) {
  if (!extensions) return false;
  const size_t len = std::strlen(name);
  for (const char* p = extensions; (p = std::strstr(p, name)) != nullptr; p += len) {
    const bool starts = p == extensions || p[-1] == ' ';
    if (starts && (p[len] == ' ' || p[len] == '\0')) return true;
  }
  return false;
}

// The EGL display of the Rust video thread. eglGetDisplay(wl_display) hands
// back the very EGLDisplay GDK and Flutter draw with, and EGL 1.4 displays are
// not reference-counted: terminating it would pull it out from under them. So
// with EGL_KHR_display_reference the thread opens its own reference-tracked
// display (a separate EGLDisplay, as the attribute list differs) and
// terminates it on shutdown; without that extension it shares the display and
// leaves it initialised, releasing only this thread's EGL state.
struct VideoEglDisplay {
  EGLDisplay display = EGL_NO_DISPLAY;
  bool owned = false;  // eglTerminate on close.
};

VideoEglDisplay open_video_egl_display(wl_display* wl_dpy) {
#ifndef EGL_TRACK_REFERENCES_KHR
#define EGL_TRACK_REFERENCES_KHR 0x3352
#endif
#ifndef EGL_PLATFORM_WAYLAND_KHR
#define EGL_PLATFORM_WAYLAND_KHR 0x31D8
#endif
  const char* client = eglQueryString(EGL_NO_DISPLAY, EGL_EXTENSIONS);
  if (has_egl_extension(client, "EGL_KHR_display_reference") &&
      (has_egl_extension(client, "EGL_KHR_platform_wayland") ||
       has_egl_extension(client, "EGL_EXT_platform_wayland"))) {
    using GetPlatformDisplay = EGLDisplay (*)(EGLenum, void*, const EGLint*);
    if (auto get = reinterpret_cast<GetPlatformDisplay>(
            eglGetProcAddress("eglGetPlatformDisplayEXT"))) {
      const EGLint attrs[] = {EGL_TRACK_REFERENCES_KHR, EGL_TRUE, EGL_NONE};
      EGLDisplay display = get(EGL_PLATFORM_WAYLAND_KHR, wl_dpy, attrs);
      if (display != EGL_NO_DISPLAY && eglInitialize(display, nullptr, nullptr)) {
        return {display, true};
      }
    }
  }
  EGLDisplay display = eglGetDisplay(reinterpret_cast<EGLNativeDisplayType>(wl_dpy));
  if (display == EGL_NO_DISPLAY || !eglInitialize(display, nullptr, nullptr)) return {};
  return {display, false};
}

// Pairs open_video_egl_display, after this thread's surface and context are gone.
void close_video_egl_display(const VideoEglDisplay& egl) {
  if (egl.display == EGL_NO_DISPLAY) return;
  eglMakeCurrent(egl.display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
  if (egl.owned) eglTerminate(egl.display);
  eglReleaseThread();
}

// Called by the Rust player from any thread when a new frame is ready.
void rust_wakeup_cb(void* user_data) {
  auto* shared = static_cast<RenderShared*>(user_data);
  if (!shared) return;
  {
    std::lock_guard<std::mutex> lock(shared->mutex);
    shared->frame = true;
  }
  shared->cv.notify_all();
}

// Sends a VeyloPresentSample for one render_gl call (v2 hooks only).
void report_present(const VeyloRustRenderHooks& hooks,
                    int32_t rc,
                    uint64_t commit_seq,
                    int64_t render_start_ns,
                    int64_t render_end_ns,
                    int64_t swap_end_ns) {
  if (hooks.version < 2 || !hooks.report_present) return;
  VeyloPresentSample sample{};
  sample.size = sizeof(sample);
  sample.rc = rc;
  sample.commit_seq = commit_seq;
  sample.render_start_ns = render_start_ns;
  sample.render_end_ns = render_end_ns;
  sample.swap_end_ns = swap_end_ns;
  hooks.report_present(&sample);
}

#ifdef HAVE_WP_PRESENTATION
// wp_presentation feedback for the Rust render thread, which owns it
// entirely: requests go out through a wrapper on a private event queue, and
// the events are dispatched (never blocking) on that thread, which hands them
// to report_feedback. GDK's main loop reads the socket, so the events are
// already queued when Dispatch runs. A fixed pool of slots holds the
// feedback objects in flight; every one is destroyed by its presented or
// discarded event, by recycling the oldest slot, or in the destructor.
class PresentationFeedback {
 public:
  PresentationFeedback(wl_display* display,
                       wp_presentation* presentation,
                       const VeyloRustRenderHooks& hooks)
      : display_(display), hooks_(hooks) {
    if (!display || !presentation || hooks.version < 2 || !hooks.report_feedback) return;
    queue_ = wl_display_create_queue(display);
    if (!queue_) return;
    wrapped_ = static_cast<wp_presentation*>(wl_proxy_create_wrapper(presentation));
    if (!wrapped_) {
      wl_event_queue_destroy(queue_);
      queue_ = nullptr;
      return;
    }
    wl_proxy_set_queue(reinterpret_cast<wl_proxy*>(wrapped_), queue_);
  }

  ~PresentationFeedback() {
    for (Slot& slot : slots_) {
      if (slot.feedback) wp_presentation_feedback_destroy(slot.feedback);
      slot = Slot{};
    }
    if (wrapped_) wl_proxy_wrapper_destroy(wrapped_);
    if (queue_) wl_event_queue_destroy(queue_);
  }

  PresentationFeedback(const PresentationFeedback&) = delete;
  PresentationFeedback& operator=(const PresentationFeedback&) = delete;

  bool enabled() const { return wrapped_ != nullptr; }
  bool pending() const { return in_flight_ > 0; }

  // Asks for feedback on the next commit of surface (call before the swap).
  void Request(wl_surface* surface, uint64_t commit_seq) {
    if (!enabled() || !surface) return;
    Slot* slot = nullptr;
    for (Slot& candidate : slots_) {
      if (!candidate.feedback) {
        slot = &candidate;
        break;
      }
      if (!slot || candidate.commit_seq < slot->commit_seq) slot = &candidate;
    }
    if (slot->feedback) {
      // Every slot waits on the compositor (a hidden window may never be
      // presented): drop the oldest without a report.
      wp_presentation_feedback_destroy(slot->feedback);
      *slot = Slot{};
      --in_flight_;
    }
    struct wp_presentation_feedback* feedback = wp_presentation_feedback(wrapped_, surface);
    if (!feedback) return;
    slot->owner = this;
    slot->feedback = feedback;
    slot->commit_seq = commit_seq;
    ++in_flight_;
    wp_presentation_feedback_add_listener(feedback, &kListener, slot);
  }

  // Runs the listeners of the events already queued; never blocks.
  void Dispatch() {
    if (queue_) wl_display_dispatch_queue_pending(display_, queue_);
  }

 private:
  struct Slot {
    PresentationFeedback* owner = nullptr;
    struct wp_presentation_feedback* feedback = nullptr;
    uint64_t commit_seq = 0;
  };

  void Finish(Slot* slot, int64_t presented_ns, uint32_t refresh_ns, uint32_t flags,
              bool discarded) {
    VeyloPresentFeedback report{};
    report.size = sizeof(report);
    report.commit_seq = slot->commit_seq;
    report.presented_ns = presented_ns;
    report.refresh_ns = refresh_ns;
    report.flags = flags;
    report.discarded = discarded ? 1 : 0;
    wp_presentation_feedback_destroy(slot->feedback);
    *slot = Slot{};
    --in_flight_;
    hooks_.report_feedback(&report);
  }

  static void OnSyncOutput(void*, struct wp_presentation_feedback*, wl_output*) {}

  static void OnPresented(void* data,
                          struct wp_presentation_feedback*,
                          uint32_t tv_sec_hi,
                          uint32_t tv_sec_lo,
                          uint32_t tv_nsec,
                          uint32_t refresh,
                          uint32_t,
                          uint32_t,
                          uint32_t flags) {
    auto* slot = static_cast<Slot*>(data);
    if (!slot || !slot->owner) return;
    const uint64_t secs = (static_cast<uint64_t>(tv_sec_hi) << 32) | tv_sec_lo;
    const int64_t ns = static_cast<int64_t>(secs) * 1000000000LL + tv_nsec;
    slot->owner->Finish(slot, ns, refresh, flags, false);
  }

  static void OnDiscarded(void* data, struct wp_presentation_feedback*) {
    auto* slot = static_cast<Slot*>(data);
    if (!slot || !slot->owner) return;
    slot->owner->Finish(slot, 0, 0, 0, true);
  }

  static const wp_presentation_feedback_listener kListener;
  static constexpr size_t kSlots = 32;

  wl_display* display_ = nullptr;
  VeyloRustRenderHooks hooks_{};
  wl_event_queue* queue_ = nullptr;
  wp_presentation* wrapped_ = nullptr;
  std::array<Slot, kSlots> slots_{};
  int in_flight_ = 0;
};

const wp_presentation_feedback_listener PresentationFeedback::kListener = {
    PresentationFeedback::OnSyncOutput,
    PresentationFeedback::OnPresented,
    PresentationFeedback::OnDiscarded,
};
#endif

}  // namespace

struct _VeyloWaylandVideo {
  GtkWindow* window = nullptr;
  FlView* view = nullptr;
  FlMethodChannel* channel = nullptr;  // Owned by MyApplication.
  mpv_handle* mpv = nullptr;
  bool hdr_output = false;
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
  std::unique_ptr<ColorManagement> color;
  uint64_t applied_description = 0;
#endif

  wl_display* wl_dpy = nullptr;
  wl_event_queue* queue = nullptr;
  wl_compositor* compositor = nullptr;
  wl_subcompositor* subcompositor = nullptr;
  wl_surface* surface = nullptr;
  wl_subsurface* subsurface = nullptr;
  wl_egl_window* egl_window = nullptr;

  std::shared_ptr<RenderShared> shared;
  std::thread render_thread;
  gulong size_alloc_handler = 0;
  gulong scale_notify_handler = 0;
  bool attached = false;
  // The Rust player renders through VeyloRustRenderHooks; mpv stays nullptr.
  bool rust_mode = false;
  // Rust mode: the picture's transfer as Dart last set it (setRustColor).
  int rust_transfer = kTransferSdr;
  // Rust mode: the SDR output gamut Dart asked for (setRustColor "gamut").
  int rust_gamut = kGamutBt709;
  // Rust mode: what the last refresh described (or has on its way).
  bool rust_p3_active = false;
  bool rust_wide_gamut = false;
  bool rust_can_describe_p3 = false;
  // Rust mode: the peak in nits the last refresh described (0 for SDR).
  uint32_t rust_peak = 0;
  // Rust mode: the hooks table (copied), for report_surface on this thread.
  VeyloRustRenderHooks rust_hooks{};
  // Rust mode: presentation feedback is requested for each commit.
  bool presentation_feedback = false;
  // Rust mode: the last VeyloSurfaceInfo sent, so unchanged ones are not resent.
  bool surface_reported = false;
  VeyloSurfaceInfo last_surface{};
#ifdef HAVE_WP_PRESENTATION
  wp_presentation* presentation = nullptr;  // Rust mode, CLOCK_MONOTONIC only.
#endif
  int fit_mode = 0;  // 0 = Fit, 1 = Fill, 2 = Stretch; kept across sessions.
  bool has_rect = false;
  int rect_x = 0;
  int rect_y = 0;
  int rect_w = 1;
  int rect_h = 1;
};

static bool same_surface_info(const VeyloSurfaceInfo& a, const VeyloSurfaceInfo& b) {
  return a.depth == b.depth && a.transfer == b.transfer && a.peak_nits == b.peak_nits &&
         a.path == b.path && a.color_management == b.color_management &&
         a.presentation_feedback == b.presentation_feedback &&
         a.hdr_active == b.hdr_active && a.p3_active == b.p3_active &&
         a.wide_gamut == b.wide_gamut && a.can_pq == b.can_pq && a.can_hlg == b.can_hlg &&
         a.can_p3 == b.can_p3 && a.rejected_descriptions == b.rejected_descriptions;
}

// Rust mode: tells the player how the subsurface is described now (transfer
// as refresh_rust_color returned it), only when something changed.
static void report_rust_surface(VeyloWaylandVideo* self, int transfer) {
  if (!self || !self->rust_mode || !self->shared) return;
  const VeyloRustRenderHooks& hooks = self->rust_hooks;
  if (hooks.version < 2 || !hooks.report_surface) return;
  VeyloSurfaceInfo info{};
  info.size = sizeof(info);
  info.depth = self->shared->depth;
  info.transfer = transfer;
  info.peak_nits = transfer != kTransferSdr ? self->rust_peak : 0;
  info.path = 0;
  info.presentation_feedback = self->presentation_feedback ? 1 : 0;
  info.hdr_active = transfer != kTransferSdr ? 1 : 0;
  info.p3_active = self->rust_p3_active ? 1 : 0;
  info.wide_gamut = self->rust_wide_gamut ? 1 : 0;
  info.can_p3 = self->rust_can_describe_p3 ? 1 : 0;
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
  if (const auto* color = self->color.get()) {
    info.color_management = color->surface() ? 1 : 0;
    info.can_pq = color->CanDescribePq() ? 1 : 0;
    info.can_hlg = color->CanDescribeHlg() ? 1 : 0;
    info.rejected_descriptions = color->rejected_descriptions();
  }
#endif
  if (self->surface_reported && same_surface_info(info, self->last_surface)) return;
  self->surface_reported = true;
  self->last_surface = info;
  hooks.report_surface(&info);
}

#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
static int refresh_rust_color(VeyloWaylandVideo* self);

static void configure_color(VeyloWaylandVideo* self) {
  if (!self->window) return;
  GdkWindow* window = gtk_widget_get_window(GTK_WIDGET(self->window));
  if (!window || !GDK_IS_WAYLAND_WINDOW(window)) return;
  wl_surface* parent = gdk_wayland_window_get_wl_surface(window);
  if (!parent) return;
  GdkDisplay* display = gdk_window_get_display(window);
  if (!self->color) {
    auto* wl_display = gdk_wayland_display_get_wl_display(display);
    self->color = std::make_unique<ColorManagement>(wl_display, self->channel);
    // The Rust player has no mpv property watch to wake Dart into a refresh:
    // apply a description as soon as the compositor answers (ready, rejected,
    // or a new screen preference).
    self->color->SetOnChanged([self] {
      if (self->attached && self->rust_mode && self->shared) refresh_rust_color(self);
    });
  }
  GdkMonitor* monitor = gdk_display_get_monitor_at_window(display, window);
  wl_output* output = monitor ? gdk_wayland_monitor_get_wl_output(monitor) : nullptr;
  self->color->SetSurfaces(parent, self->surface, output);
}

class VideoParams {
 public:
  explicit VideoParams(mpv_handle* mpv) {
    mpv_get_property(mpv, "video-params", MPV_FORMAT_NODE, &node_);
  }

  ~VideoParams() { mpv_free_node_contents(&node_); }

  bool IsHdr(mpv_handle* mpv) const {
    // Reading the complete video-params map keeps the transfer, primaries,
    // and mastering metadata from the same decoded picture.
    const char* gamma = String("gamma");
    if (!*gamma || !*String("primaries")) return false;
    if (std::strcmp(gamma, "pq") == 0 || std::strcmp(gamma, "hlg") == 0 ||
        std::strcmp(String("colormatrix"), "dolbyvision") == 0) {
      return true;
    }
    int64_t dv_profile = 0;
    return mpv_get_property(mpv, "current-tracks/video/dolby-vision-profile",
                            MPV_FORMAT_INT64, &dv_profile) >= 0 && dv_profile > 0;
  }

  PqDescription DescribePq(uint32_t peak) const {
    PqDescription params;
    params.peak = std::max(kReferenceWhite, std::min(kMaxPqNits, peak));
    const double max = Number("max-luma");
    const double min = Number("min-luma", -1);
    if (min >= 0 && min < std::min<double>(max, params.peak)) {
      const auto min_scaled = std::lround(min * 10000);
      if (min_scaled < params.peak * 10000) params.min = min_scaled;
    }
    params.cll = std::lround(std::max(0.0, std::min<double>(params.peak, Number("max-cll"))));
    params.fall = std::lround(std::max(0.0, std::min<double>(params.peak, Number("max-fall"))));

    const char* coordinates[] = {
        "prim-red-x", "prim-red-y", "prim-green-x", "prim-green-y",
        "prim-blue-x", "prim-blue-y", "prim-white-x", "prim-white-y",
    };
    for (size_t i = 0; i < params.mastering_primaries.size(); i += 2) {
      const double x = Number(coordinates[i]);
      const double y = Number(coordinates[i + 1]);
      if (x <= 0 || y <= 0 || x + y > 1.000001) {
        // Use the encoded BT.2020 gamut when mastering metadata is absent.
        params.mastering_primaries = {};
        break;
      }
      params.mastering_primaries[i] = std::lround(x * 1000000);
      params.mastering_primaries[i + 1] = std::lround(y * 1000000);
    }
    return params;
  }

 private:
  const mpv_node* Find(const char* name) const {
    if (node_.format != MPV_FORMAT_NODE_MAP) return nullptr;
    const auto* list = node_.u.list;
    for (int i = 0; i < list->num; ++i) {
      if (std::strcmp(name, list->keys[i]) == 0) return &list->values[i];
    }
    return nullptr;
  }

  const char* String(const char* name) const {
    const auto* value = Find(name);
    return value && value->format == MPV_FORMAT_STRING ? value->u.string : "";
  }

  double Number(const char* name, double fallback = 0) const {
    const auto* value = Find(name);
    if (!value) return fallback;
    if (value->format == MPV_FORMAT_INT64) return value->u.int64;
    return value->format == MPV_FORMAT_DOUBLE && std::isfinite(value->u.double_)
               ? value->u.double_
               : fallback;
  }

  mpv_node node_{};
};
#endif

static bool set_mpv_target(mpv_handle* mpv, uint32_t peak) {
  const int trc = mpv_set_property_string(mpv, "target-trc", peak ? "pq" : "auto");
  const int prim = mpv_set_property_string(mpv, "target-prim", peak ? "bt.2020" : "auto");
  const int max = mpv_set_property_string(
      mpv, "target-peak", peak ? std::to_string(peak).c_str() : "auto");
  return trc >= 0 && prim >= 0 && max >= 0;
}

FlValue* veylo_wayland_video_screen(VeyloWaylandVideo* self) {
  bool known = false;
  bool hdr = false;
  uint32_t peak = 0;
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
  if (self) {
    configure_color(self);
    if (self->color) {
      const ScreenColor screen = self->color->screen();
      known = screen.known;
      hdr = screen.hdr;
      peak = screen.peak;
    }
  }
#endif
  FlValue* result = fl_value_new_map();
  fl_value_set_string_take(result, "known", fl_value_new_bool(known));
  fl_value_set_string_take(result, "hdr10", fl_value_new_bool(hdr));
  fl_value_set_string_take(result, "hlg", fl_value_new_bool(hdr));
  fl_value_set_string_take(result, "hdr10Plus", fl_value_new_bool(FALSE));
  fl_value_set_string_take(result, "dolbyVision", fl_value_new_bool(FALSE));
  fl_value_set_string_take(result, "peakNits", fl_value_new_int(peak));
  fl_value_set_string_take(result, "headroom", fl_value_new_float(0));
  return result;
}

#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
static void refresh_color(VeyloWaylandVideo* self) {
  auto* color = self->color.get();
  if (!color || !color->surface()) return;
  auto& shared = *self->shared;
  PqDescription desired;
  if (self->hdr_output && shared.depth == 10 && color->CanDescribePq() &&
      color->screen().hdr) {
    const VideoParams source(self->mpv);
    if (source.IsHdr(self->mpv)) desired = source.DescribePq(color->screen().peak);
  }

  auto description = color->RequestPq(desired);
  if (!description && color->PqPending()) return;
  uint32_t peak = description ? desired.peak : 0;
  const uint64_t generation = description ? color->description_generation() : 0;
  if (generation == self->applied_description && peak == shared.target_peak) return;

  // While mpv processes the options, keep servicing its render callbacks
  // without presenting partially updated colour. No synchronous mpv call
  // may hold a mutex needed by the render thread.
  if (shared.target_peak != peak) {
    {
      std::lock_guard<std::mutex> lock(shared.presentation_mutex);
      shared.changing_color = true;
    }
    if (!set_mpv_target(self->mpv, peak)) {
      set_mpv_target(self->mpv, 0);
      description = nullptr;
      peak = 0;
      color->DisablePq();
      g_message("veylo: libmpv rejected the Wayland HDR target");
    }
  }

  {
    std::lock_guard<std::mutex> lock(shared.presentation_mutex);
    self->applied_description = description ? generation : 0;
    shared.color_surface = color->surface();
    shared.next_description = std::move(description);
    shared.target_peak = peak;
    shared.changing_color = false;
  }
  {
    std::lock_guard<std::mutex> lock(shared.mutex);
    shared.redraw = true;
    shared.frame = true;
  }
  shared.cv.notify_all();
}
#endif

#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
// Rust mode: describes the subsurface as the picture Dart reported (PQ or HLG
// passthrough in BT.2020) when HDR output is on, the surface is 10-bit and the
// compositor can show it; SDR otherwise. The description reaches the screen
// with the next presented frame. Returns the transfer now in effect or on its
// way (a description still waiting for the compositor counts: it is applied
// from the ColorManagement change callback once ready).
static int refresh_rust_color_impl(VeyloWaylandVideo* self) {
  self->rust_p3_active = false;
  self->rust_peak = 0;
  auto* color = self->color.get();
  if (!color || !color->surface() || !self->shared) {
    self->rust_wide_gamut = false;
    self->rust_can_describe_p3 = false;
    return kTransferSdr;
  }
  auto& shared = *self->shared;
  PqDescription desired;  // peak 0: no description, plain SDR.
  const ScreenColor screen = color->screen();
  self->rust_wide_gamut = screen.wide_gamut;
  self->rust_can_describe_p3 = color->CanDescribeDisplayP3();
  if (self->hdr_output && shared.depth == 10 && screen.hdr) {
    const uint32_t peak = std::max(kReferenceWhite,
                                   std::min(kMaxPqNits, std::max(screen.peak, kRustHdrPeak)));
    if (self->rust_transfer == kTransferPq && color->CanDescribePq()) {
      desired.transfer = kTransferPq;
      desired.peak = peak;
    } else if (self->rust_transfer == kTransferHlg && color->CanDescribeHlg()) {
      desired.transfer = kTransferHlg;
      desired.peak = peak;
    }
  }
  // SDR output: Display P3 when asked for, or on "auto" for a wide-gamut
  // screen, and the compositor can describe it; BT.709 (no description)
  // otherwise.
  if (!desired.peak && self->rust_can_describe_p3 &&
      (self->rust_gamut == kGamutP3 ||
       (self->rust_gamut == kGamutAuto && screen.wide_gamut))) {
    desired.transfer = kTransferSdr;
    desired.p3 = true;
  }

  auto description = color->RequestPq(desired);
  if (!description && color->PqPending()) {
    self->rust_p3_active = desired.p3;
    self->rust_peak = desired.peak;
    return desired.transfer;
  }
  self->rust_p3_active = description && desired.p3;
  const uint32_t peak = description ? desired.peak : 0;
  self->rust_peak = peak;
  const int transfer = description ? desired.transfer : kTransferSdr;
  const uint64_t generation = description ? color->description_generation() : 0;
  if (generation == self->applied_description && peak == shared.target_peak &&
      transfer == shared.target_transfer) {
    return transfer;
  }
  {
    std::lock_guard<std::mutex> lock(shared.presentation_mutex);
    self->applied_description = description ? generation : 0;
    shared.color_surface = color->surface();
    shared.next_description = std::move(description);
    shared.target_peak = peak;
    shared.target_transfer = transfer;
  }
  {
    std::lock_guard<std::mutex> lock(shared.mutex);
    shared.redraw = true;
    shared.frame = true;
  }
  shared.cv.notify_all();
  return transfer;
}

// refresh_rust_color_impl, then the surface report for the player's diagnostics.
static int refresh_rust_color(VeyloWaylandVideo* self) {
  const int transfer = refresh_rust_color_impl(self);
  report_rust_surface(self, transfer);
  return transfer;
}
#endif

static const char* transfer_name(int transfer) {
  return transfer == kTransferHlg ? "hlg" : transfer == kTransferPq ? "pq" : "sdr";
}

FlValue* veylo_wayland_video_set_rust_color(VeyloWaylandVideo* self,
                                            gboolean hdr,
                                            const char* transfer,
                                            const char* gamut) {
  int active = kTransferSdr;
  bool p3_active = false;
  bool wide_gamut = false;
  bool can_describe_p3 = false;
  if (self) {
    int wanted = kTransferSdr;
    if (hdr && transfer && std::strcmp(transfer, "hlg") == 0) wanted = kTransferHlg;
    else if (hdr && transfer && std::strcmp(transfer, "pq") == 0) wanted = kTransferPq;
    self->rust_transfer = wanted;
    // No gamut (older callers): BT.709, as before P3 output existed.
    int wanted_gamut = kGamutBt709;
    if (gamut && std::strcmp(gamut, "auto") == 0) wanted_gamut = kGamutAuto;
    else if (gamut && std::strcmp(gamut, "p3") == 0) wanted_gamut = kGamutP3;
    self->rust_gamut = wanted_gamut;
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
    if (self->attached && self->rust_mode && self->shared) {
      configure_color(self);
      active = refresh_rust_color(self);
      p3_active = self->rust_p3_active;
      wide_gamut = self->rust_wide_gamut;
      can_describe_p3 = self->rust_can_describe_p3;
    }
#endif
  }
  FlValue* result = fl_value_new_map();
  fl_value_set_string_take(result, "hdrActive", fl_value_new_bool(active != kTransferSdr));
  fl_value_set_string_take(result, "transfer", fl_value_new_string(transfer_name(active)));
  fl_value_set_string_take(result, "p3Active", fl_value_new_bool(p3_active));
  fl_value_set_string_take(result, "wideGamut", fl_value_new_bool(wide_gamut));
  fl_value_set_string_take(result, "canDescribeP3", fl_value_new_bool(can_describe_p3));
  return result;
}

FlValue* veylo_wayland_video_refresh(VeyloWaylandVideo* self) {
  uint32_t peak = 0;
  int transfer = kTransferSdr;
  int64_t frames = -1;
  const bool attached = self && self->attached;
  if (attached) {
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
    configure_color(self);
    if (self->rust_mode) refresh_rust_color(self);
    else refresh_color(self);
#endif
    frames = self->shared->frames_presented.load();
    peak = self->shared->presented_peak.load();
    // The mpv path only ever describes PQ.
    transfer = peak ? (self->rust_mode ? self->shared->presented_transfer.load() : kTransferPq)
                    : kTransferSdr;
  }
  FlValue* result = fl_value_new_map();
  fl_value_set_string_take(result, "hdr", fl_value_new_bool(peak != 0));
  fl_value_set_string_take(
      result, "transfer",
      fl_value_new_string(transfer != kTransferSdr ? transfer_name(transfer)
                          : attached               ? "bt.1886"
                                                   : ""));
  fl_value_set_string_take(result, "peakNits", fl_value_new_int(peak));
  fl_value_set_string_take(result, "framesPresented", fl_value_new_int(frames));
  return result;
}

static void compute_target_geometry(VeyloWaylandVideo* self,
                                    int* out_x,
                                    int* out_y,
                                    int* out_w,
                                    int* out_h,
                                    int* out_scale) {
  int vx = 0, vy = 0, vw = 1, vh = 1, scale = 1;
  get_view_geometry(GTK_WIDGET(self->view), GTK_WIDGET(self->window), &vx, &vy,
                    &vw, &vh, &scale);
  if (self->has_rect && self->rect_w > 1 && self->rect_h > 1) {
    *out_x = vx + self->rect_x;
    *out_y = vy + self->rect_y;
    *out_w = self->rect_w;
    *out_h = self->rect_h;
  } else {
    *out_x = vx;
    *out_y = vy;
    *out_w = vw;
    *out_h = vh;
  }
  *out_scale = scale;
}

static void apply_geometry(VeyloWaylandVideo* self) {
  if (!self->attached || !self->view || !self->window || !self->surface ||
      !self->subsurface) {
    return;
  }
  int x = 0, y = 0, w = 1, h = 1, scale = 1;
  compute_target_geometry(self, &x, &y, &w, &h, &scale);
  // The position is the parent's state (applied with GTK's commit). The buffer scale and the
  // opaque region belong to the video surface, which the render thread commits: it sets them
  // with the buffer of the new size (apply_surface_geometry), never from this thread.
  wl_subsurface_set_position(self->subsurface, x, y);
  if (self->wl_dpy) {
    wl_display_flush(self->wl_dpy);
  }
  if (self->shared) {
    {
      std::lock_guard<std::mutex> lock(self->shared->mutex);
      self->shared->width = w * scale;
      self->shared->height = h * scale;
      self->shared->scale = scale;
      self->shared->frame = true;
    }
    self->shared->cv.notify_all();
  }
  gtk_widget_queue_draw(GTK_WIDGET(self->window));
}

void veylo_wayland_video_set_rect(VeyloWaylandVideo* self,
                                  gboolean active,
                                  int x,
                                  int y,
                                  int width,
                                  int height) {
  if (!self) return;
  self->has_rect = active != FALSE;
  self->rect_x = x;
  self->rect_y = y;
  self->rect_w = width > 1 ? width : 1;
  self->rect_h = height > 1 ? height : 1;
  if (self->attached) {
    apply_geometry(self);
  }
}

static void on_size_allocate(GtkWidget*, GtkAllocation*, gpointer user_data) {
  apply_geometry(static_cast<VeyloWaylandVideo*>(user_data));
}

static void on_scale_notify(GObject*, GParamSpec*, gpointer user_data) {
  apply_geometry(static_cast<VeyloWaylandVideo*>(user_data));
}

VeyloWaylandVideo* veylo_wayland_video_new(GtkWindow* window,
                                          FlView* view,
                                          FlMethodChannel* channel) {
  auto* self = new VeyloWaylandVideo();
  self->window = window;
  self->view = view;
  self->channel = channel;
  return self;
}

gboolean veylo_wayland_video_attach(VeyloWaylandVideo* self,
                                    int64_t mpv_handle_ptr,
                                    gboolean hdr_output,
                                    char** error_out) {
  if (!self || mpv_handle_ptr == 0) {
    if (error_out) *error_out = g_strdup("Invalid mpv handle");
    return FALSE;
  }
  if (self->attached) veylo_wayland_video_detach(self);

  GdkDisplay* gdk_dpy = gtk_widget_get_display(GTK_WIDGET(self->window));
  if (!gdk_dpy || !GDK_IS_WAYLAND_DISPLAY(gdk_dpy)) {
    if (error_out) *error_out = g_strdup("Not a Wayland display");
    return FALSE;
  }
  GdkWindow* gdk_win = gtk_widget_get_window(GTK_WIDGET(self->window));
  if (!gdk_win || !GDK_IS_WAYLAND_WINDOW(gdk_win)) {
    if (error_out) *error_out = g_strdup("Window has no Wayland surface");
    return FALSE;
  }

  wl_display* wl_dpy = gdk_wayland_display_get_wl_display(gdk_dpy);
  wl_surface* parent = gdk_wayland_window_get_wl_surface(gdk_win);
  if (!wl_dpy || !parent) {
    if (error_out) *error_out = g_strdup("Missing Wayland display or surface");
    return FALSE;
  }

  wl_event_queue* queue = wl_display_create_queue(wl_dpy);
  if (!queue) {
    if (error_out) *error_out = g_strdup("Failed to create Wayland event queue");
    return FALSE;
  }

  auto* dpy_wrapper =
      static_cast<wl_display*>(wl_proxy_create_wrapper(wl_dpy));
  wl_proxy_set_queue(reinterpret_cast<wl_proxy*>(dpy_wrapper), queue);

  WaylandGlobals globals;
  wl_registry* registry = wl_display_get_registry(dpy_wrapper);
  wl_registry_add_listener(registry, &kRegistryListener, &globals);
  wl_display_roundtrip_queue(wl_dpy, queue);
  wl_registry_destroy(registry);
  wl_proxy_wrapper_destroy(dpy_wrapper);

  if (!globals.compositor || !globals.subcompositor) {
    if (globals.compositor) wl_compositor_destroy(globals.compositor);
    if (globals.subcompositor) wl_subcompositor_destroy(globals.subcompositor);
    wl_event_queue_destroy(queue);
    if (error_out) *error_out = g_strdup("Missing wl_compositor/subcompositor");
    return FALSE;
  }

  wl_surface* surface = wl_compositor_create_surface(globals.compositor);
  wl_region* empty_input = wl_compositor_create_region(globals.compositor);
  wl_surface_set_input_region(surface, empty_input);
  wl_region_destroy(empty_input);

  wl_subsurface* sub = wl_subcompositor_get_subsurface(
      globals.subcompositor, surface, parent);
  // Stack immediately above the opaque GTK toplevel parent, which keeps us
  // strictly BELOW Flutter's already-placed transparent FlViewRendererSubsurface.
  wl_subsurface_place_above(sub, parent);
  wl_subsurface_set_desync(sub);

  int x = 0, y = 0, w = 1, h = 1, scale = 1;
  compute_target_geometry(self, &x, &y, &w, &h, &scale);
  wl_surface_set_buffer_scale(surface, scale);
  wl_subsurface_set_position(sub, x, y);
  set_opaque_region(globals.compositor, surface, w, h);

  int phys_w = w * scale;
  int phys_h = h * scale;
  wl_egl_window* egl_win = wl_egl_window_create(surface, phys_w, phys_h);
  if (!egl_win) {
    wl_subsurface_destroy(sub);
    wl_surface_destroy(surface);
    wl_subcompositor_destroy(globals.subcompositor);
    wl_compositor_destroy(globals.compositor);
    wl_event_queue_destroy(queue);
    if (error_out) *error_out = g_strdup("wl_egl_window_create failed");
    return FALSE;
  }

  bool prefer_ten_bit = false;
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
  // Discovery on the default queue is asynchronous. Allow 10-bit while
  // discovery is pending, but require compositor approval before sending PQ.
  configure_color(self);
  prefer_ten_bit = hdr_output && globals.color_manager && self->color &&
                   self->color->MayDescribePq();
#endif

  auto shared = std::make_shared<RenderShared>();
  shared->width = phys_w;
  shared->height = phys_h;
  shared->scale = scale;
  shared->frame = true;
  shared->quit = false;

  std::promise<std::string> init_promise;
  auto init_future = init_promise.get_future();
  auto* mpv = reinterpret_cast<mpv_handle*>(mpv_handle_ptr);

  self->wl_dpy = wl_dpy;
  self->queue = queue;
  self->compositor = globals.compositor;
  self->subcompositor = globals.subcompositor;
  self->surface = surface;
  self->subsurface = sub;
  self->egl_window = egl_win;
  self->shared = shared;

  const int vo_result = mpv_set_property_string(mpv, "vo", "libmpv");
  if (vo_result < 0) {
    veylo_wayland_video_detach(self);
    if (error_out) *error_out = g_strdup("Could not select libmpv video output");
    return FALSE;
  }
  self->mpv = mpv;
  set_mpv_target(mpv, 0);

  wl_compositor* compositor = globals.compositor;
  self->render_thread = std::thread([wl_dpy, egl_win, surface, compositor, mpv, shared,
                                     prefer_ten_bit,
                                     init_promise = std::move(init_promise)]() mutable {
    pthread_setname_np(pthread_self(), "veylo-video");

    EGLDisplay egl_dpy = eglGetDisplay(reinterpret_cast<EGLNativeDisplayType>(wl_dpy));
    if (egl_dpy == EGL_NO_DISPLAY || !eglInitialize(egl_dpy, nullptr, nullptr)) {
      init_promise.set_value("eglInitialize failed");
      return;
    }

    const EglWindow egl = create_egl_window(egl_dpy, egl_win, prefer_ten_bit);
    const EGLContext ctx = egl.context;
    const EGLSurface egl_surf = egl.surface;
    if (ctx == EGL_NO_CONTEXT) {
      init_promise.set_value("Could not create an EGL video surface");
      return;
    }
    shared->depth = egl.depth;

    // mpv paces frames itself; never block on compositor swap interval.
    eglSwapInterval(egl_dpy, 0);

    // A software OpenGL (llvmpipe/softpipe: VMs, machines without GPU drivers, CI) can't keep up
    // with the player's scalers and passes: use mpv's lightweight built-in profile there.
    using GetString = const unsigned char* (*)(unsigned int);
    constexpr unsigned int kGlRenderer = 0x1F01;  // GL_RENDERER
    if (auto get_string = reinterpret_cast<GetString>(eglGetProcAddress("glGetString"))) {
      const char* renderer = reinterpret_cast<const char*>(get_string(kGlRenderer));
      if (renderer && (std::strstr(renderer, "llvmpipe") || std::strstr(renderer, "softpipe") ||
                       std::strstr(renderer, "Software"))) {
        mpv_command_string(mpv, "apply-profile fast");
        g_print("veylo: software OpenGL (%s): mpv's fast profile\n", renderer);
      }
    }

    mpv_opengl_init_params gl_init = {mpv_egl_get_proc_address, nullptr};
    // No MPV_RENDER_PARAM_WL_DISPLAY: with it libva-wayland initialises VA-API on GTK's
    // display from this thread, racing GDK's event dispatch, and crashes in vaInitialize on
    // compositors without wl_drm (CI's headless Weston). mpv then opens VA-API on the DRM
    // render node instead, still zero-copy into EGL, or decodes without it.
    mpv_render_param create_params[] = {
        {MPV_RENDER_PARAM_API_TYPE, const_cast<char*>(MPV_RENDER_API_TYPE_OPENGL)},
        {MPV_RENDER_PARAM_OPENGL_INIT_PARAMS, &gl_init},
        {MPV_RENDER_PARAM_INVALID, nullptr},
    };
    mpv_render_context* render = nullptr;
    int rc = mpv_render_context_create(&render, mpv, create_params);
    if (rc < 0 || !render) {
      eglMakeCurrent(egl_dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
      eglDestroySurface(egl_dpy, egl_surf);
      eglDestroyContext(egl_dpy, ctx);
      init_promise.set_value("mpv_render_context_create failed: " +
                             std::to_string(rc));
      return;
    }

    mpv_render_context_set_update_callback(render, mpv_update_cb, shared.get());
    g_print("veylo: Wayland subsurface video active (%dx%d, %d-bit)\n",
            shared->width, shared->height, shared->depth);
    init_promise.set_value("");

    int cur_w = 0;
    int cur_h = 0;
    int cur_scale = 0;
    while (true) {
      int w = 1, h = 1, scale = 1;
      bool quit = false;
      bool redraw = false;
      {
        std::unique_lock<std::mutex> lock(shared->mutex);
        shared->cv.wait(lock, [&] { return shared->frame || shared->quit; });
        shared->frame = false;
        w = shared->width;
        h = shared->height;
        scale = shared->scale;
        quit = shared->quit;
        redraw = shared->redraw;
        shared->redraw = false;
      }
      if (quit) break;

      // A new scale at the same buffer size redraws too: the swap commits it.
      bool resized = (w != cur_w || h != cur_h || scale != cur_scale);
      if (resized) {
        cur_w = w;
        cur_h = h;
        cur_scale = scale;
        apply_surface_geometry(compositor, surface, egl_win, w, h, scale);
      }

      uint64_t flags = mpv_render_context_update(render);
      if (resized || redraw || (flags & MPV_RENDER_UPDATE_FRAME)) {
        mpv_render_frame_info frame_info{};
        mpv_render_context_get_info(
            render, {MPV_RENDER_PARAM_NEXT_FRAME_INFO, &frame_info});
        mpv_opengl_fbo fbo{0, w, h, 0};
        int flip_y = 1;
        mpv_render_param rparams[] = {
            {MPV_RENDER_PARAM_OPENGL_FBO, &fbo},
            {MPV_RENDER_PARAM_FLIP_Y, &flip_y},
            {MPV_RENDER_PARAM_DEPTH, &shared->depth},
            {MPV_RENDER_PARAM_INVALID, nullptr},
        };
        std::lock_guard<std::mutex> lock(shared->presentation_mutex);
        const int result = mpv_render_context_render(render, rparams);
        if (result < 0 || shared->changing_color) continue;
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
        if (shared->color_surface) {
          // Wayland applies the description with the surface commit issued
          // by eglSwapBuffers, after mpv has rendered with the new options.
          if (shared->next_description) {
            wp_color_management_surface_v1_set_image_description(
                shared->color_surface, shared->next_description.get(),
                WP_COLOR_MANAGER_V1_RENDER_INTENT_PERCEPTUAL);
          } else {
            wp_color_management_surface_v1_unset_image_description(shared->color_surface);
          }
        }
#endif
        if (eglSwapBuffers(egl_dpy, egl_surf)) {
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
          shared->color_surface = nullptr;
          shared->next_description.reset();
#endif
          if (frame_info.flags & MPV_RENDER_FRAME_INFO_PRESENT) {
            ++shared->frames_presented;
          }
          shared->presented_peak.store(shared->target_peak);
          mpv_render_context_report_swap(render);
        }
      }
    }

    mpv_render_context_set_update_callback(render, nullptr, nullptr);
    mpv_render_context_free(render);
    eglMakeCurrent(egl_dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroySurface(egl_dpy, egl_surf);
    eglDestroyContext(egl_dpy, ctx);
  });

  std::string err = init_future.get();
  if (!err.empty()) {
    veylo_wayland_video_detach(self);
    if (error_out) *error_out = g_strdup(err.c_str());
    return FALSE;
  }

  self->attached = true;
  self->hdr_output = hdr_output;
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
  configure_color(self);
#endif
  self->size_alloc_handler = g_signal_connect(
      self->view, "size-allocate", G_CALLBACK(on_size_allocate), self);
  self->scale_notify_handler = g_signal_connect(
      self->view, "notify::scale-factor", G_CALLBACK(on_scale_notify), self);
  wl_display_flush(wl_dpy);
  gtk_widget_queue_draw(GTK_WIDGET(self->window));
  return TRUE;
}

void veylo_wayland_video_set_fit(VeyloWaylandVideo* self, int fit_mode) {
  if (!self) return;
  self->fit_mode = std::max(0, std::min(2, fit_mode));
  if (!self->shared) return;
  {
    std::lock_guard<std::mutex> lock(self->shared->mutex);
    self->shared->fit_mode.store(self->fit_mode);
    self->shared->frame = true;  // Redraw the current frame with the new fit.
  }
  self->shared->cv.notify_all();
}

gboolean veylo_wayland_video_attach_rust(VeyloWaylandVideo* self,
                                         int64_t hooks_ptr,
                                         gboolean hdr_output,
                                         char** error_out) {
  if (!self) {
    if (error_out) *error_out = g_strdup("Invalid Rust render hooks");
    return FALSE;
  }
  // Copy the table: the render thread must not depend on the caller's memory.
  VeyloRustRenderHooks hooks{};
  if (!veylo_rust_render_hooks_copy(hooks_ptr, &hooks, error_out)) return FALSE;
  if (self->attached || self->shared) veylo_wayland_video_detach(self);

  GdkDisplay* gdk_dpy = gtk_widget_get_display(GTK_WIDGET(self->window));
  if (!gdk_dpy || !GDK_IS_WAYLAND_DISPLAY(gdk_dpy)) {
    if (error_out) *error_out = g_strdup("Not a Wayland display");
    return FALSE;
  }
  GdkWindow* gdk_win = gtk_widget_get_window(GTK_WIDGET(self->window));
  if (!gdk_win || !GDK_IS_WAYLAND_WINDOW(gdk_win)) {
    if (error_out) *error_out = g_strdup("Window has no Wayland surface");
    return FALSE;
  }

  wl_display* wl_dpy = gdk_wayland_display_get_wl_display(gdk_dpy);
  wl_surface* parent = gdk_wayland_window_get_wl_surface(gdk_win);
  if (!wl_dpy || !parent) {
    if (error_out) *error_out = g_strdup("Missing Wayland display or surface");
    return FALSE;
  }

  wl_event_queue* queue = wl_display_create_queue(wl_dpy);
  if (!queue) {
    if (error_out) *error_out = g_strdup("Failed to create Wayland event queue");
    return FALSE;
  }

  auto* dpy_wrapper =
      static_cast<wl_display*>(wl_proxy_create_wrapper(wl_dpy));
  wl_proxy_set_queue(reinterpret_cast<wl_proxy*>(dpy_wrapper), queue);

  WaylandGlobals globals;
#ifdef HAVE_WP_PRESENTATION
  globals.want_presentation = hooks.version >= 2 && hooks.report_feedback != nullptr;
#endif
  wl_registry* registry = wl_display_get_registry(dpy_wrapper);
  wl_registry_add_listener(registry, &kRegistryListener, &globals);
  wl_display_roundtrip_queue(wl_dpy, queue);
#ifdef HAVE_WP_PRESENTATION
  if (globals.presentation) {
    // The bind went out during the first round trip; this one brings clock_id.
    wl_display_roundtrip_queue(wl_dpy, queue);
    wl_proxy_set_user_data(reinterpret_cast<wl_proxy*>(globals.presentation), nullptr);
    // Feedback timestamps are compared with CLOCK_MONOTONIC render times.
    if (!globals.clock_known || globals.clock_id != CLOCK_MONOTONIC) {
      wp_presentation_destroy(globals.presentation);
      globals.presentation = nullptr;
    }
  }
#endif
  wl_registry_destroy(registry);
  wl_proxy_wrapper_destroy(dpy_wrapper);

  if (!globals.compositor || !globals.subcompositor) {
#ifdef HAVE_WP_PRESENTATION
    if (globals.presentation) wp_presentation_destroy(globals.presentation);
#endif
    if (globals.compositor) wl_compositor_destroy(globals.compositor);
    if (globals.subcompositor) wl_subcompositor_destroy(globals.subcompositor);
    wl_event_queue_destroy(queue);
    if (error_out) *error_out = g_strdup("Missing wl_compositor/subcompositor");
    return FALSE;
  }

  wl_surface* surface = wl_compositor_create_surface(globals.compositor);
  wl_region* empty_input = wl_compositor_create_region(globals.compositor);
  wl_surface_set_input_region(surface, empty_input);
  wl_region_destroy(empty_input);

  wl_subsurface* sub = wl_subcompositor_get_subsurface(
      globals.subcompositor, surface, parent);
  // Same stacking as the mpv path: directly above the GTK toplevel (which
  // paints the FlView background), strictly below Flutter's transparent
  // FlViewRendererSubsurface.
  wl_subsurface_place_above(sub, parent);
  wl_subsurface_set_desync(sub);

  int x = 0, y = 0, w = 1, h = 1, scale = 1;
  compute_target_geometry(self, &x, &y, &w, &h, &scale);
  wl_surface_set_buffer_scale(surface, scale);
  wl_subsurface_set_position(sub, x, y);
  set_opaque_region(globals.compositor, surface, w, h);

  int phys_w = w * scale;
  int phys_h = h * scale;
  wl_egl_window* egl_win = wl_egl_window_create(surface, phys_w, phys_h);
  if (!egl_win) {
#ifdef HAVE_WP_PRESENTATION
    if (globals.presentation) wp_presentation_destroy(globals.presentation);
#endif
    wl_subsurface_destroy(sub);
    wl_surface_destroy(surface);
    wl_subcompositor_destroy(globals.subcompositor);
    wl_compositor_destroy(globals.compositor);
    wl_event_queue_destroy(queue);
    if (error_out) *error_out = g_strdup("wl_egl_window_create failed");
    return FALSE;
  }

  bool prefer_ten_bit = false;
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
  // As in the mpv path: 10-bit only when HDR output is on and the compositor
  // may describe HDR (discovery can still be pending; setRustColor waits for
  // its answer before describing anything).
  configure_color(self);
  prefer_ten_bit = hdr_output && globals.color_manager && self->color &&
                   self->color->MayDescribePq();
#endif

  auto shared = std::make_shared<RenderShared>();
  shared->width = phys_w;
  shared->height = phys_h;
  shared->scale = scale;
  shared->frame = true;
  shared->quit = false;
  shared->fit_mode.store(self->fit_mode);

  std::promise<std::string> init_promise;
  auto init_future = init_promise.get_future();

  self->wl_dpy = wl_dpy;
  self->queue = queue;
  self->compositor = globals.compositor;
  self->subcompositor = globals.subcompositor;
  self->surface = surface;
  self->subsurface = sub;
  self->egl_window = egl_win;
  self->shared = shared;
  self->rust_mode = true;
  self->rust_transfer = kTransferSdr;  // Dart describes each session's picture.
  self->rust_hooks = hooks;
  self->rust_p3_active = false;
  self->rust_peak = 0;
  self->surface_reported = false;
  PresentationHandle presentation = nullptr;
#ifdef HAVE_WP_PRESENTATION
  presentation = globals.presentation;
  self->presentation = presentation;
#endif
  self->presentation_feedback = presentation != nullptr;

  wl_compositor* compositor = globals.compositor;
  self->render_thread = std::thread([wl_dpy, egl_win, surface, compositor, presentation, hooks,
                                     shared, prefer_ten_bit,
                                     init_promise = std::move(init_promise)]() mutable {
    pthread_setname_np(pthread_self(), "veylo-rust-vid");

    const VideoEglDisplay video_egl = open_video_egl_display(wl_dpy);
    const EGLDisplay egl_dpy = video_egl.display;
    if (egl_dpy == EGL_NO_DISPLAY) {
      init_promise.set_value("eglInitialize failed");
      return;
    }

    const EglWindow egl = create_rust_egl_window(egl_dpy, egl_win, prefer_ten_bit);
    const EGLContext ctx = egl.context;
    const EGLSurface egl_surf = egl.surface;
    if (ctx == EGL_NO_CONTEXT) {
      close_video_egl_display(video_egl);
      init_promise.set_value("Could not create an EGL video surface");
      return;
    }
    shared->depth = egl.depth;

    // The Rust player paces frames itself; never block on the swap interval.
    eglSwapInterval(egl_dpy, 0);

    const int32_t init_rc = hooks.init_gl(static_cast<void*>(egl_dpy));
    if (init_rc < 0) {
      eglMakeCurrent(egl_dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
      eglDestroySurface(egl_dpy, egl_surf);
      eglDestroyContext(egl_dpy, ctx);
      close_video_egl_display(video_egl);
      init_promise.set_value("Rust init_gl failed: " + std::to_string(init_rc));
      return;
    }

    hooks.set_wakeup(rust_wakeup_cb, shared.get());
    g_print("veylo: Wayland subsurface Rust video active (%dx%d, %d-bit)\n",
            shared->width, shared->height, shared->depth);
    init_promise.set_value("");

#ifdef HAVE_WP_PRESENTATION
    PresentationFeedback feedback(wl_dpy, presentation, hooks);
    // Feedback still owed by the compositor is collected this often while no
    // new picture wakes the thread (paused, or the last frames of a session).
    constexpr auto kFeedbackPoll = std::chrono::milliseconds(50);
#else
    (void)presentation;
#endif
    uint64_t commit_seq = 1;
    int cur_w = 0;
    int cur_h = 0;
    int cur_scale = 0;
    // The size of the buffer on screen (the last swap's), and whether a buffer scale / opaque
    // region set by apply_surface_geometry still waits for a commit.
    int shown_w = 0;
    int shown_h = 0;
    bool geometry_pending = false;
    while (true) {
      int w = 1, h = 1, scale = 1;
      bool quit = false;
      bool woken = false;
      {
        std::unique_lock<std::mutex> lock(shared->mutex);
        const auto ready = [&] { return shared->frame || shared->quit; };
#ifdef HAVE_WP_PRESENTATION
        if (feedback.pending()) shared->cv.wait_for(lock, kFeedbackPoll, ready);
        else shared->cv.wait(lock, ready);
#else
        shared->cv.wait(lock, ready);
#endif
        woken = shared->frame;
        shared->frame = false;
        w = shared->width;
        h = shared->height;
        scale = shared->scale;
        quit = shared->quit;
        if (woken) shared->redraw = false;
      }
      if (quit) break;
#ifdef HAVE_WP_PRESENTATION
      feedback.Dispatch();
#endif
      if (!woken) continue;

      if (w != cur_w || h != cur_h || scale != cur_scale) {
        cur_w = w;
        cur_h = h;
        cur_scale = scale;
        apply_surface_geometry(compositor, surface, egl_win, w, h, scale);
        geometry_pending = true;
      }

      // 1: a new picture, 0: cleared (black), -2: nothing new, keep what is
      // on screen (no swap), -1: error (no swap).
      const int64_t render_start = monotonic_ns();
      const int32_t rc = hooks.render_gl(w, h, shared->fit_mode.load());
      const int64_t render_end = monotonic_ns();
      if (rc < 0) {
        if (rc == -2 && geometry_pending && shown_w == w && shown_h == h) {
          // Only the scale changed (the buffer size did not) and nothing new was drawn: commit
          // the new scale and opaque region with the buffer already on screen, whose size the
          // new scale divides. Only this thread commits the surface.
          wl_surface_commit(surface);
          wl_display_flush(wl_dpy);
          geometry_pending = false;
        }
        if (rc != -2) report_present(hooks, rc, 0, render_start, render_end, render_end);
        continue;
      }
      bool swapped = false;
      {
        std::lock_guard<std::mutex> lock(shared->presentation_mutex);
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
        if (shared->color_surface) {
          // Committed by eglSwapBuffers with this picture, the first one drawn
          // after the description changed.
          if (shared->next_description) {
            wp_color_management_surface_v1_set_image_description(
                shared->color_surface, shared->next_description.get(),
                WP_COLOR_MANAGER_V1_RENDER_INTENT_PERCEPTUAL);
          } else {
            wp_color_management_surface_v1_unset_image_description(shared->color_surface);
          }
        }
#endif
#ifdef HAVE_WP_PRESENTATION
        // Goes out with the commit eglSwapBuffers makes.
        feedback.Request(surface, commit_seq);
#endif
        swapped = eglSwapBuffers(egl_dpy, egl_surf);
        if (swapped) {
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
          shared->color_surface = nullptr;
          shared->next_description.reset();
#endif
          if (rc > 0) ++shared->frames_presented;
          shared->presented_peak.store(shared->target_peak);
          shared->presented_transfer.store(shared->target_transfer);
          shown_w = w;
          shown_h = h;
          geometry_pending = false;
        }
      }
      const int64_t swap_end = monotonic_ns();
      if (swapped) {
        report_present(hooks, rc, commit_seq, render_start, render_end, swap_end);
        ++commit_seq;
      } else {
        report_present(hooks, -1, 0, render_start, render_end, swap_end);
      }
#ifdef HAVE_WP_PRESENTATION
      feedback.Dispatch();
#endif
    }

    // Stop wakeups before the GL side goes; shut it down while the context
    // is still current.
    hooks.set_wakeup(nullptr, nullptr);
    hooks.shutdown_gl();
    eglMakeCurrent(egl_dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroySurface(egl_dpy, egl_surf);
    eglDestroyContext(egl_dpy, ctx);
    close_video_egl_display(video_egl);
  });

  std::string err = init_future.get();
  if (!err.empty()) {
    veylo_wayland_video_detach(self);
    if (error_out) *error_out = g_strdup(err.c_str());
    return FALSE;
  }

  self->attached = true;
  // Native HDR follows setRustColor (PQ/HLG passthrough) when this is on.
  self->hdr_output = hdr_output;
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
  configure_color(self);
#endif
  // SDR until Dart describes the session's picture (setRustColor).
  report_rust_surface(self, kTransferSdr);
  self->size_alloc_handler = g_signal_connect(
      self->view, "size-allocate", G_CALLBACK(on_size_allocate), self);
  self->scale_notify_handler = g_signal_connect(
      self->view, "notify::scale-factor", G_CALLBACK(on_scale_notify), self);
  wl_display_flush(wl_dpy);
  gtk_widget_queue_draw(GTK_WIDGET(self->window));
  return TRUE;
}

void veylo_wayland_video_detach(VeyloWaylandVideo* self) {
  if (!self) return;
  self->has_rect = false;
  const bool was_attached = self->attached;
  self->attached = false;
  // In Rust mode mpv is nullptr; the render thread shuts the Rust GL side down.
  self->rust_mode = false;
  if (self->mpv) {
    mpv_set_property_string(self->mpv, "vo", "null");
    set_mpv_target(self->mpv, 0);
    self->mpv = nullptr;
  }

  if (self->size_alloc_handler && self->view) {
    g_signal_handler_disconnect(self->view, self->size_alloc_handler);
    self->size_alloc_handler = 0;
  }
  if (self->scale_notify_handler && self->view) {
    g_signal_handler_disconnect(self->view, self->scale_notify_handler);
    self->scale_notify_handler = 0;
  }
  if (self->shared) {
    {
      std::lock_guard<std::mutex> lock(self->shared->mutex);
      self->shared->quit = true;
    }
    self->shared->cv.notify_all();
  }
  if (self->render_thread.joinable()) {
    self->render_thread.join();
  }
  self->shared.reset();
  self->rust_hooks = VeyloRustRenderHooks{};
  self->presentation_feedback = false;
  self->surface_reported = false;
#ifdef HAVE_WP_PRESENTATION
  if (self->presentation) {
    wp_presentation_destroy(self->presentation);
    self->presentation = nullptr;
  }
#endif

#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
  self->color.reset();
  self->applied_description = 0;
#endif
  if (self->egl_window) {
    wl_egl_window_destroy(self->egl_window);
    self->egl_window = nullptr;
  }
  if (self->subsurface) {
    wl_subsurface_destroy(self->subsurface);
    self->subsurface = nullptr;
  }
  if (self->surface) {
    wl_surface_destroy(self->surface);
    self->surface = nullptr;
  }
  if (self->subcompositor) {
    wl_subcompositor_destroy(self->subcompositor);
    self->subcompositor = nullptr;
  }
  if (self->compositor) {
    wl_compositor_destroy(self->compositor);
    self->compositor = nullptr;
  }
  if (self->queue) {
    wl_event_queue_destroy(self->queue);
    self->queue = nullptr;
  }
  if (self->wl_dpy) {
    wl_display_flush(self->wl_dpy);
    self->wl_dpy = nullptr;
  }
  if (was_attached) {
    if (self->window) gtk_widget_queue_draw(GTK_WIDGET(self->window));
    g_print("veylo: Wayland subsurface video detached\n");
  }
}

void veylo_wayland_video_free(VeyloWaylandVideo* self) {
  if (!self) return;
  veylo_wayland_video_detach(self);
  delete self;
}
