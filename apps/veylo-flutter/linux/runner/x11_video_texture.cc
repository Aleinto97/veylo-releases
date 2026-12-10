// The Rust player's fallback presenter for X11 / XWayland: a Flutter GL texture.
//
// Flutter's Linux embedder renders with EGL on X11 as well as on Wayland (through
// libepoxy), so populate runs on Flutter's raster thread with an EGL context
// current and the Rust renderer can attach to it there (init_gl, render_gl and
// shutdown_gl all run on that thread). Flutter samples external textures top row
// first, so render_gl is asked (kFitFlipY) to draw upside down for GL straight into
// the texture Flutter shows: no private framebuffer and no full-frame Y-flip blit.

#include "x11_video_texture.h"

#include <epoxy/egl.h>
#include <epoxy/gl.h>

#include <time.h>

#include <algorithm>
#include <atomic>
#include <mutex>
#include <string>
#include <vector>

namespace {

constexpr int kDefaultWidth = 1280;
constexpr int kDefaultHeight = 720;
constexpr int kMaxSide = 16384;
// How long detach waits for a last populate (which releases the GL side on the
// raster thread) before unregistering the texture.
constexpr guint kDetachGraceMs = 500;
// GL names released off the raster thread are deleted by a later populate once
// they are this old, so a frame Flutter still draws never loses its texture.
constexpr gint64 kGraveAgeUs = G_USEC_PER_SEC;

struct GlTarget {
  GLuint fbo = 0;
  GLuint tex = 0;
};

struct Grave {
  std::vector<GLuint> fbos;
  std::vector<GLuint> textures;
  gint64 since = 0;
};

struct PendingShutdown {
  uint64_t serial = 0;
  void (*fn)(void) = nullptr;
};

// Shared by every texture; touched under g_grave_mutex.
std::mutex g_grave_mutex;
std::vector<Grave> g_graves;
// Renderers that were never shut down (their texture was finalized off the
// raster thread): each is shut down by a later populate unless a newer
// texture's init_gl replaced it already. A queue, so two textures finalized
// before the next populate both get theirs.
std::vector<PendingShutdown> g_pending_shutdowns;
// render_gl's fit flag (rust_player.rs FIT_FLIP_Y_FLAG): draw upside down for GL, the
// picture's top row at framebuffer row 0, which is how Flutter samples the texture.
constexpr int kFitFlipY = 0x100;

// Render errors are logged for the first few and then every this many.
constexpr int64_t kRenderErrorLogEvery = 300;

// Raster thread only: the texture whose init_gl made the Rust renderer current.
std::atomic<uint64_t> g_gl_owner{0};
std::atomic<uint64_t> g_next_serial{1};

struct State {
  VeyloRustRenderHooks hooks{};
  uint64_t serial = 0;
  FlTextureRegistrar* registrar = nullptr;  // Owned reference.

  std::atomic<int> fit{0};
  std::atomic<int> width{kDefaultWidth};
  std::atomic<int> height{kDefaultHeight};
  std::atomic<bool> closing{false};
  std::atomic<bool> registered{false};
  std::atomic<bool> wake_pending{false};
  std::atomic<int64_t> frames_presented{0};

  // Raster-thread GL state; the main thread only reads error and frees leftovers.
  std::mutex gl_mutex;
  // Flutter samples this one (top row first). The Rust renderer draws straight into it,
  // flipped (kFitFlipY), so there is no private render target and no Y-flip blit.
  GlTarget output;
  int tex_w = 0;
  int tex_h = 0;
  bool init_tried = false;
  bool init_ok = false;
  bool gl_released = false;
  int64_t render_errors = 0;  // render_gl calls that failed (rc < 0 other than -2).
  bool populate_failed_logged = false;
  uint64_t commit_seq = 0;  // Pictures and clears copied out (diagnostics).
  std::string error;
};

void bury(std::vector<GLuint> fbos, std::vector<GLuint> textures) {
  if (fbos.empty() && textures.empty()) return;
  std::lock_guard<std::mutex> lock(g_grave_mutex);
  g_graves.push_back({std::move(fbos), std::move(textures), g_get_monotonic_time()});
}

// Raster thread, Flutter's context current.
void drain_graves() {
  std::vector<Grave> ready;
  std::vector<PendingShutdown> shutdowns;
  {
    std::lock_guard<std::mutex> lock(g_grave_mutex);
    const gint64 now = g_get_monotonic_time();
    auto keep = std::stable_partition(g_graves.begin(), g_graves.end(), [&](const Grave& g) {
      return now - g.since < kGraveAgeUs;
    });
    ready.assign(std::make_move_iterator(keep), std::make_move_iterator(g_graves.end()));
    g_graves.erase(keep, g_graves.end());
    shutdowns.swap(g_pending_shutdowns);
  }
  for (const PendingShutdown& pending : shutdowns) {
    // Only the renderer still current for that texture: a newer init_gl already replaced
    // (and so dropped) any other.
    if (pending.fn && pending.serial != 0 && g_gl_owner.load() == pending.serial) {
      pending.fn();
      g_gl_owner.store(0);
    }
  }
  for (const Grave& grave : ready) {
    if (!grave.fbos.empty()) {
      glDeleteFramebuffers(static_cast<GLsizei>(grave.fbos.size()), grave.fbos.data());
    }
    if (!grave.textures.empty()) {
      glDeleteTextures(static_cast<GLsizei>(grave.textures.size()), grave.textures.data());
    }
  }
}

int64_t monotonic_ns() {
  timespec ts{};
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return static_cast<int64_t>(ts.tv_sec) * 1000000000LL + ts.tv_nsec;
}

// Raster thread: one render_gl call for the player's diagnostics (v2 hooks).
// There is no swap here (Flutter composites the texture), so the swap ends
// with the render and nothing reports presentation feedback.
void report_present(State* s, int32_t rc, int64_t start_ns, int64_t end_ns) {
  if (s->hooks.version < 2 || !s->hooks.report_present || rc == -2) return;
  VeyloPresentSample sample{};
  sample.size = sizeof(sample);
  sample.rc = rc;
  sample.commit_seq = rc >= 0 ? ++s->commit_seq : 0;
  sample.render_start_ns = start_ns;
  sample.render_end_ns = end_ns;
  sample.swap_end_ns = end_ns;
  s->hooks.report_present(&sample);
}

// The texture path, once its renderer is up: 8-bit RGBA, SDR, no colour
// management or presentation feedback.
void report_surface(State* s) {
  if (s->hooks.version < 2 || !s->hooks.report_surface) return;
  VeyloSurfaceInfo info{};
  info.size = sizeof(info);
  info.depth = 8;
  info.transfer = 0;
  info.path = 1;
  s->hooks.report_surface(&info);
}

// Flutter's raster context: GLES or desktop GL, and its version. epoxy answers both by reading
// and parsing GL_VERSION on every call, so they are asked once (populate always runs on the
// raster thread, with Flutter's context current; its API and version never change).
struct GlInfo {
  bool es = false;
  int version = 0;
};

const GlInfo& gl_info() {
  thread_local bool known = false;
  thread_local GlInfo info;
  if (!known) {
    info.es = !epoxy_is_desktop_gl();
    info.version = epoxy_gl_version();
    known = true;
  }
  return info;
}

bool gl_es() { return gl_info().es; }
bool gl3() { return gl_info().version >= 30; }

// The GL state populate itself changes, put back exactly as Skia/Impeller left it. render_gl
// runs on this shared context and puts back everything it changes itself (rust_player.rs keeps
// the renderer non-exclusive on the texture path), so a populate that only draws captures just
// what it sets around render_gl: the framebuffer bindings, viewport, scissor test and colour
// mask. The texture, unpack-buffer and clear-colour state (three more glGet* per frame, each a
// pipeline sync on threaded drivers) is captured by capture_more, before a populate that
// allocates the output texture, initialises the renderer or clears.
struct SavedGl {
  GLint draw_fb = 0;
  GLint read_fb = 0;
  GLint viewport[4] = {0, 0, 0, 0};
  GLboolean scissor = GL_FALSE;
  GLboolean color_mask[4] = {GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE};
  bool has3 = false;
  // capture_more's part.
  bool more = false;
  GLint active_texture = GL_TEXTURE0;
  GLint texture_2d = 0;
  GLint unpack_buffer = 0;
  GLfloat clear_color[4] = {0, 0, 0, 0};

  void capture() {
    has3 = gl3();
    if (has3) {
      glGetIntegerv(GL_DRAW_FRAMEBUFFER_BINDING, &draw_fb);
      glGetIntegerv(GL_READ_FRAMEBUFFER_BINDING, &read_fb);
    } else {
      glGetIntegerv(GL_FRAMEBUFFER_BINDING, &draw_fb);
      read_fb = draw_fb;
    }
    glGetIntegerv(GL_VIEWPORT, viewport);
    scissor = glIsEnabled(GL_SCISSOR_TEST);
    glGetBooleanv(GL_COLOR_WRITEMASK, color_mask);
  }

  // Before populate binds a texture, specifies texture storage or clears (after capture). Leaves
  // texture unit 0 active and no unpack buffer bound (glTexImage2D(nullptr) must not read from
  // one).
  void capture_more() {
    if (more) return;
    more = true;
    if (has3) glGetIntegerv(GL_PIXEL_UNPACK_BUFFER_BINDING, &unpack_buffer);
    glGetIntegerv(GL_ACTIVE_TEXTURE, &active_texture);
    glActiveTexture(GL_TEXTURE0);
    glGetIntegerv(GL_TEXTURE_BINDING_2D, &texture_2d);
    glGetFloatv(GL_COLOR_CLEAR_VALUE, clear_color);
    if (has3) glBindBuffer(GL_PIXEL_UNPACK_BUFFER, 0);
  }

  void restore() const {
    if (has3) {
      glBindFramebuffer(GL_DRAW_FRAMEBUFFER, static_cast<GLuint>(draw_fb));
      glBindFramebuffer(GL_READ_FRAMEBUFFER, static_cast<GLuint>(read_fb));
    } else {
      glBindFramebuffer(GL_FRAMEBUFFER, static_cast<GLuint>(draw_fb));
    }
    glViewport(viewport[0], viewport[1], viewport[2], viewport[3]);
    if (scissor) glEnable(GL_SCISSOR_TEST);
    else glDisable(GL_SCISSOR_TEST);
    glColorMask(color_mask[0], color_mask[1], color_mask[2], color_mask[3]);
    if (more) {
      if (has3) glBindBuffer(GL_PIXEL_UNPACK_BUFFER, static_cast<GLuint>(unpack_buffer));
      glActiveTexture(GL_TEXTURE0);
      glBindTexture(GL_TEXTURE_2D, static_cast<GLuint>(texture_2d));
      glActiveTexture(static_cast<GLenum>(active_texture));
      glClearColor(clear_color[0], clear_color[1], clear_color[2], clear_color[3]);
    }
  }
};

// After SavedGl::capture_more: may change the texture, framebuffer and unpack bindings.
bool alloc_target(GlTarget* target, int w, int h, std::string* error) {
  if (!target->tex) glGenTextures(1, &target->tex);
  if (!target->fbo) glGenFramebuffers(1, &target->fbo);
  glBindTexture(GL_TEXTURE_2D, target->tex);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
  // Flutter only accepts GL_RGBA8 textures (unsized GL_RGBA on GLES 2).
  const GLint internal = (gl_es() && !gl3()) ? GL_RGBA : GL_RGBA8;
  glTexImage2D(GL_TEXTURE_2D, 0, internal, w, h, 0, GL_RGBA, GL_UNSIGNED_BYTE, nullptr);
  glBindFramebuffer(GL_FRAMEBUFFER, target->fbo);
  glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, target->tex, 0);
  const GLenum status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
  if (status != GL_FRAMEBUFFER_COMPLETE) {
    *error = "Video texture framebuffer incomplete: 0x" + std::to_string(status);
    return false;
  }
  // Black until the first picture (the renderer may keep "the current frame").
  glViewport(0, 0, w, h);
  glClearColor(0, 0, 0, 1);
  glClear(GL_COLOR_BUFFER_BIT);
  return true;
}

// Hands a target Flutter may still sample (the texture it composited last) to the
// graves, for a later populate to delete once no frame can use it.
void bury_target(GlTarget* target) {
  std::vector<GLuint> fbos, textures;
  if (target->fbo) fbos.push_back(target->fbo);
  if (target->tex) textures.push_back(target->tex);
  *target = GlTarget{};
  bury(std::move(fbos), std::move(textures));
}

void set_error(State* s, std::string error);

// The output target already exists at w x h (ensure_targets has nothing to do).
bool targets_ready(const State* s, int w, int h) {
  return s->tex_w == w && s->tex_h == h && s->output.tex;
}

// After SavedGl::capture_more. The output target at w x h, cleared black when (re)made.
bool ensure_targets(State* s, int w, int h) {
  if (targets_ready(s, w, h)) return true;
  if (s->tex_w != w || s->tex_h != h) {
    // The output texture is what Flutter composited last, possibly still in a frame in
    // flight: bury it.
    bury_target(&s->output);
  }
  std::string error;
  if (!alloc_target(&s->output, w, h, &error)) {
    set_error(s, error + " (" + std::to_string(w) + "x" + std::to_string(h) + ")");
    bury_target(&s->output);
    s->tex_w = s->tex_h = 0;
    return false;
  }
  s->tex_w = w;
  s->tex_h = h;
  return true;
}

// Raster thread, Flutter's context current, gl_mutex held.
void release_gl(State* s) {
  if (s->gl_released) return;
  s->gl_released = true;
  if (s->init_ok && g_gl_owner.load() == s->serial) {
    s->hooks.shutdown_gl();
    g_gl_owner.store(0);
  }
  // Flutter draws the returned texture this frame: delete it later.
  bury_target(&s->output);
}

void set_error(State* s, std::string error) {
  // A failure that repeats every populate (an incomplete framebuffer) is printed once.
  if (error != s->error) g_printerr("veylo: Rust GL texture: %s\n", error.c_str());
  s->error = std::move(error);
}

// A failed render_gl (the Rust side logs its own error text, see rust_player.rs): counted,
// and logged for the first one and then every kRenderErrorLogEvery, so a texture that never
// presents says so on stderr instead of staying silently black.
void note_render_failure(State* s, int32_t rc) {
  const int64_t n = ++s->render_errors;
  if (n == 1 || n % kRenderErrorLogEvery == 0) {
    set_error(s, "render_gl failed (rc " + std::to_string(rc) + ", " + std::to_string(n) +
                     " so far)");
  }
}

}  // namespace

struct _VeyloRustGlTexture {
  FlTextureGL parent_instance;
  State* state;
};

G_DEFINE_TYPE(VeyloRustGlTexture, veylo_rust_gl_texture, fl_texture_gl_get_type())

static gboolean veylo_rust_gl_texture_populate(FlTextureGL* texture,
                                               uint32_t* target,
                                               uint32_t* name,
                                               uint32_t* width,
                                               uint32_t* height,
                                               GError** error) {
  State* s = VEYLO_RUST_GL_TEXTURE(texture)->state;
  std::lock_guard<std::mutex> lock(s->gl_mutex);
  drain_graves();

  const int w = std::clamp(s->width.load(), 1, kMaxSide);
  const int h = std::clamp(s->height.load(), 1, kMaxSide);
  const bool closing = s->closing.load();

  SavedGl saved;
  saved.capture();
  glDisable(GL_SCISSOR_TEST);
  glColorMask(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
  // (Re)allocating the output texture, initialising the renderer (init_gl may leave its own
  // bindings behind) and the last clear touch texture, unpack and clear-colour state too; a
  // populate that only draws does not.
  if ((!s->gl_released && !targets_ready(s, w, h)) || !s->init_tried || closing) {
    saved.capture_more();
  }
  bool ok = !s->gl_released && ensure_targets(s, w, h);

  if (ok && !closing) {
    if (!s->init_tried) {
      s->init_tried = true;
      EGLDisplay display = eglGetCurrentDisplay();
      const bool egl = display != EGL_NO_DISPLAY && eglGetCurrentContext() != EGL_NO_CONTEXT;
      // No EGL context (Flutter on GLX): the renderer reports the error itself, and the
      // message below says which kind of context populate ran with.
      const int32_t rc = s->hooks.init_gl(display == EGL_NO_DISPLAY ? nullptr : display);
      s->init_ok = rc == 0;
      if (s->init_ok) {
        g_gl_owner.store(s->serial);
        report_surface(s);
        g_printerr("veylo: Rust GL texture: renderer up (%s %s, %s)\n",
                   gl_es() ? "GLES" : "GL", gl3() ? ">= 3.0" : "< 3.0",
                   egl ? "EGL context" : "no EGL context current");
      } else {
        set_error(s, "Rust init_gl failed: " + std::to_string(rc) +
                         (egl ? "" : " (no EGL context current: Flutter is not rendering with "
                                     "EGL here)"));
      }
      // init_gl may leave its own bindings behind.
      glDisable(GL_SCISSOR_TEST);
    }
    if (s->init_ok) {
      // Drawn flipped straight into the texture Flutter samples (top row first): no
      // private render target, no full-frame Y-flip blit. 1 drew a picture, 0 cleared to
      // black, -2 kept the frame already in the texture, other < 0 failed.
      glBindFramebuffer(GL_FRAMEBUFFER, s->output.fbo);
      glViewport(0, 0, w, h);
      const int64_t render_start = monotonic_ns();
      const int32_t rc = s->hooks.render_gl(w, h, s->fit.load() | kFitFlipY);
      const int64_t render_end = monotonic_ns();
      report_present(s, rc, render_start, render_end);
      if (rc == 1) s->frames_presented.fetch_add(1);
      if (rc < 0 && rc != -2) note_render_failure(s, rc);
    }
  }

  const uint32_t out_tex = s->output.tex;
  if (closing && !s->gl_released) {
    // The last populate after detach: show black while the texture goes away.
    if (s->output.fbo) {
      glBindFramebuffer(GL_FRAMEBUFFER, s->output.fbo);
      glViewport(0, 0, w, h);
      glClearColor(0, 0, 0, 1);
      glClear(GL_COLOR_BUFFER_BIT);
    }
    release_gl(s);
  }
  saved.restore();

  if (out_tex == 0) {
    const char* why = s->error.empty() ? "video texture released" : s->error.c_str();
    if (!closing && !s->gl_released && !s->populate_failed_logged) {
      // Flutter shows nothing for this texture until a populate succeeds.
      s->populate_failed_logged = true;
      g_printerr("veylo: Rust GL texture: populate failed: %s\n", why);
    }
    g_set_error(error, g_quark_from_static_string("veylo-rust-gl-texture"), 1, "%s", why);
    return FALSE;
  }
  *target = GL_TEXTURE_2D;
  *name = out_tex;
  *width = static_cast<uint32_t>(w);
  *height = static_cast<uint32_t>(h);
  return TRUE;
}

static void veylo_rust_gl_texture_finalize(GObject* object) {
  VeyloRustGlTexture* self = VEYLO_RUST_GL_TEXTURE(object);
  State* s = self->state;
  if (s) {
    {
      // Not on the raster thread: leave the GL side to a later populate.
      std::lock_guard<std::mutex> lock(s->gl_mutex);
      if (!s->gl_released) {
        std::vector<GLuint> fbos, textures;
        if (s->output.fbo) fbos.push_back(s->output.fbo);
        if (s->output.tex) textures.push_back(s->output.tex);
        bury(std::move(fbos), std::move(textures));
        if (s->init_ok) {
          std::lock_guard<std::mutex> grave_lock(g_grave_mutex);
          g_pending_shutdowns.push_back({s->serial, s->hooks.shutdown_gl});
        }
      }
    }
    g_clear_object(&s->registrar);
    delete s;
    self->state = nullptr;
  }
  G_OBJECT_CLASS(veylo_rust_gl_texture_parent_class)->finalize(object);
}

static void veylo_rust_gl_texture_class_init(VeyloRustGlTextureClass* klass) {
  FL_TEXTURE_GL_CLASS(klass)->populate = veylo_rust_gl_texture_populate;
  G_OBJECT_CLASS(klass)->finalize = veylo_rust_gl_texture_finalize;
}

static void veylo_rust_gl_texture_init(VeyloRustGlTexture* self) {
  self->state = new State();
}

static gboolean on_wake_idle(gpointer user_data) {
  VeyloRustGlTexture* self = VEYLO_RUST_GL_TEXTURE(user_data);
  State* s = self->state;
  s->wake_pending.store(false);
  if (!s->closing.load() && s->registered.load()) {
    fl_texture_registrar_mark_texture_frame_available(s->registrar, FL_TEXTURE(self));
  }
  return G_SOURCE_REMOVE;
}

// Any thread. The Rust side stops calling this before set_wakeup(nullptr) returns,
// and detach holds a reference until then, so self is alive here.
static void on_rust_wakeup(void* user_data) {
  auto* self = static_cast<VeyloRustGlTexture*>(user_data);
  State* s = self->state;
  if (s->closing.load() || s->wake_pending.exchange(true)) return;
  g_idle_add_full(G_PRIORITY_DEFAULT, on_wake_idle, g_object_ref(self), g_object_unref);
}

VeyloRustGlTexture* veylo_rust_gl_texture_attach(FlView* view,
                                                 int64_t hooks_ptr,
                                                 int fit_mode,
                                                 char** error_out) {
  if (!view || hooks_ptr == 0) {
    if (error_out) *error_out = g_strdup("Invalid Rust render hooks");
    return nullptr;
  }
  VeyloRustRenderHooks hooks{};
  if (!veylo_rust_render_hooks_copy(hooks_ptr, &hooks, error_out)) return nullptr;
  FlTextureRegistrar* registrar = fl_engine_get_texture_registrar(fl_view_get_engine(view));
  if (!registrar) {
    if (error_out) *error_out = g_strdup("No Flutter texture registrar");
    return nullptr;
  }

  auto* self = VEYLO_RUST_GL_TEXTURE(g_object_new(veylo_rust_gl_texture_get_type(), nullptr));
  State* s = self->state;
  s->hooks = hooks;
  s->serial = g_next_serial.fetch_add(1);
  s->registrar = FL_TEXTURE_REGISTRAR(g_object_ref(registrar));
  s->fit.store(fit_mode);

  // Start at the view's size in physical pixels until Dart says otherwise.
  GtkWidget* widget = GTK_WIDGET(view);
  const int scale = std::max(1, gtk_widget_get_scale_factor(widget));
  const int vw = gtk_widget_get_allocated_width(widget) * scale;
  const int vh = gtk_widget_get_allocated_height(widget) * scale;
  if (vw > 1 && vh > 1) {
    s->width.store(vw);
    s->height.store(vh);
  }

  if (!fl_texture_registrar_register_texture(registrar, FL_TEXTURE(self))) {
    if (error_out) *error_out = g_strdup("Could not register the video texture");
    g_object_unref(self);
    return nullptr;
  }
  s->registered.store(true);
  hooks.set_wakeup(on_rust_wakeup, self);
  // The first populate initialises the renderer.
  fl_texture_registrar_mark_texture_frame_available(registrar, FL_TEXTURE(self));
  return self;
}

int64_t veylo_rust_gl_texture_get_id(VeyloRustGlTexture* self) {
  return self ? fl_texture_get_id(FL_TEXTURE(self)) : -1;
}

void veylo_rust_gl_texture_set_fit(VeyloRustGlTexture* self, int fit_mode) {
  if (!self) return;
  State* s = self->state;
  if (s->fit.exchange(fit_mode) != fit_mode && s->registered.load() && !s->closing.load()) {
    fl_texture_registrar_mark_texture_frame_available(s->registrar, FL_TEXTURE(self));
  }
}

void veylo_rust_gl_texture_set_size(VeyloRustGlTexture* self, int width, int height) {
  if (!self || width <= 0 || height <= 0) return;
  State* s = self->state;
  width = std::min(width, kMaxSide);
  height = std::min(height, kMaxSide);
  const bool changed = s->width.exchange(width) != width;
  if ((s->height.exchange(height) != height || changed) && s->registered.load() &&
      !s->closing.load()) {
    fl_texture_registrar_mark_texture_frame_available(s->registrar, FL_TEXTURE(self));
  }
}

FlValue* veylo_rust_gl_texture_refresh(VeyloRustGlTexture* self) {
  FlValue* result = fl_value_new_map();
  fl_value_set_string_take(result, "hdr", fl_value_new_bool(FALSE));
  fl_value_set_string_take(result, "transfer", fl_value_new_string(self ? "bt.1886" : ""));
  fl_value_set_string_take(result, "peakNits", fl_value_new_int(0));
  fl_value_set_string_take(
      result, "framesPresented",
      fl_value_new_int(self ? self->state->frames_presented.load() : -1));
  std::string error;
  if (self) {
    std::lock_guard<std::mutex> lock(self->state->gl_mutex);
    error = self->state->error;
  }
  fl_value_set_string_take(result, "error",
                           error.empty() ? fl_value_new_null()
                                         : fl_value_new_string(error.c_str()));
  return result;
}

static gboolean finish_detach(gpointer user_data) {
  VeyloRustGlTexture* self = VEYLO_RUST_GL_TEXTURE(user_data);
  State* s = self->state;
  if (s->registered.exchange(false)) {
    fl_texture_registrar_unregister_texture(s->registrar, FL_TEXTURE(self));
  }
  g_object_unref(self);
  return G_SOURCE_REMOVE;
}

void veylo_rust_gl_texture_detach(VeyloRustGlTexture* self) {
  if (!self) return;
  State* s = self->state;
  if (s->closing.exchange(true)) {
    g_object_unref(self);
    return;
  }
  // No wakeup reaches self once this returns. Naming self removes only our own wakeup: if a
  // newer presenter registered since, it keeps its wakeups (and so its pictures).
  s->hooks.set_wakeup(nullptr, self);
  // One more populate (if the Texture widget is still shown) releases the renderer
  // and the GL objects on the raster thread; finalize covers the rest.
  if (s->registered.load()) {
    fl_texture_registrar_mark_texture_frame_available(s->registrar, FL_TEXTURE(self));
  }
  g_timeout_add(kDetachGraceMs, finish_detach, self);
}
