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

#include <algorithm>
#include <array>
#include <atomic>
#include <cmath>
#include <condition_variable>
#include <cstring>
#include <future>
#include <memory>
#include <mutex>
#include <set>
#include <string>
#include <thread>
#include <vector>

namespace {

#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
constexpr uint32_t kReferenceWhite = 203;
constexpr uint32_t kMaxPqNits = 10000;
constexpr uint32_t kPqMin = 50;  // 0.005 nits in Wayland's units.

struct ScreenColor {
  bool known = false;
  bool hdr = false;
  uint32_t peak = 0;
};

using ImageDescription = std::shared_ptr<wp_image_description_v1>;

struct PqDescription {
  uint32_t peak = 0;
  uint32_t min = kPqMin;
  uint32_t cll = 0;
  uint32_t fall = 0;
  std::array<int32_t, 8> mastering_primaries{};

  bool operator==(const PqDescription& other) const {
    return peak == other.peak && min == other.min && cll == other.cll &&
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

  ImageDescription RequestPq(const PqDescription& params) {
    if (params == params_) return description_ready_ ? description_ : nullptr;
    params_ = params;
    ++description_generation_;
    description_.reset();
    description_ready_ = false;
    if (!params.peak) return nullptr;

    auto* creator = wp_color_manager_v1_create_parametric_creator(manager_);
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

    description_ = ImageDescription(
        wp_image_description_creator_params_v1_create(creator), wp_image_description_v1_destroy);
    static const wp_image_description_v1_listener listener = {
        [](void* data, wp_image_description_v1*, uint32_t, const char*) {
          auto& self = *static_cast<ColorManagement*>(data);
          self.description_.reset();
          g_message("veylo: compositor rejected the Wayland HDR image description");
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
        [](void*, wp_image_description_info_v1*, int32_t, int32_t, int32_t, int32_t,
           int32_t, int32_t, int32_t, int32_t) {},
        [](void*, wp_image_description_info_v1*, uint32_t) {},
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
        [](void*, wp_image_description_info_v1*, int32_t, int32_t, int32_t, int32_t,
           int32_t, int32_t, int32_t, int32_t) {},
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
    screen_ = {preferred_parametric_, pq || bright_preference || capable_output, peak};
    NotifyChanged();
  }

  void PqReady() {
    description_ready_ = true;
    NotifyChanged();
  }

  void NotifyChanged() const {
    fl_method_channel_invoke_method(channel_, "changed", nullptr, nullptr, nullptr,
                                    nullptr);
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
  PqDescription params_;
  ScreenColor screen_;
  uint32_t preferred_tf_ = 0;
  bool querying_output_ = false;
  uint32_t preferred_reference_ = 0;
  uint32_t preferred_max_ = 0;
  uint32_t preferred_target_max_ = 0;
  bool preferred_parametric_ = false;
};
#endif

struct WaylandGlobals {
  wl_compositor* compositor = nullptr;
  wl_subcompositor* subcompositor = nullptr;
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
  bool color_manager = false;
#endif
};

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
  int width = 1;
  int height = 1;
  bool frame = true;
  bool quit = false;
  bool redraw = false;
  std::mutex presentation_mutex;
  // Guarded by presentation_mutex. The platform thread changes mpv's
  // options, then hands the matching description to the render thread.
  bool changing_color = false;
  uint32_t target_peak = 0;
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
  wp_color_management_surface_v1* color_surface = nullptr;
  ImageDescription next_description;
#endif
  int depth = 8;            // Set before attach returns.
  std::atomic<int64_t> frames_presented{0};
  std::atomic<uint32_t> presented_peak{0};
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
  bool has_rect = false;
  int rect_x = 0;
  int rect_y = 0;
  int rect_w = 1;
  int rect_h = 1;
};

#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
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

FlValue* veylo_wayland_video_refresh(VeyloWaylandVideo* self) {
  uint32_t peak = 0;
  int64_t frames = -1;
  const bool attached = self && self->attached;
  if (attached) {
#ifdef VEYLO_WAYLAND_COLOR_MANAGEMENT
    configure_color(self);
    refresh_color(self);
#endif
    frames = self->shared->frames_presented.load();
    peak = self->shared->presented_peak.load();
  }
  FlValue* result = fl_value_new_map();
  fl_value_set_string_take(result, "hdr", fl_value_new_bool(peak != 0));
  fl_value_set_string_take(result, "transfer",
                           fl_value_new_string(peak ? "pq" : attached ? "bt.1886" : ""));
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
  wl_subsurface_set_position(self->subsurface, x, y);
  wl_surface_set_buffer_scale(self->surface, scale);
  set_opaque_region(self->compositor, self->surface, w, h);
  if (self->wl_dpy) {
    wl_display_flush(self->wl_dpy);
  }
  if (self->shared) {
    {
      std::lock_guard<std::mutex> lock(self->shared->mutex);
      self->shared->width = w * scale;
      self->shared->height = h * scale;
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

  self->render_thread = std::thread([wl_dpy, egl_win, mpv, shared, prefer_ten_bit,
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
    while (true) {
      int w = 1, h = 1;
      bool quit = false;
      bool redraw = false;
      {
        std::unique_lock<std::mutex> lock(shared->mutex);
        shared->cv.wait(lock, [&] { return shared->frame || shared->quit; });
        shared->frame = false;
        w = shared->width;
        h = shared->height;
        quit = shared->quit;
        redraw = shared->redraw;
        shared->redraw = false;
      }
      if (quit) break;

      bool resized = (w != cur_w || h != cur_h);
      if (resized) {
        cur_w = w;
        cur_h = h;
        wl_egl_window_resize(egl_win, w, h, 0, 0);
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

void veylo_wayland_video_detach(VeyloWaylandVideo* self) {
  if (!self) return;
  self->has_rect = false;
  const bool was_attached = self->attached;
  self->attached = false;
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
