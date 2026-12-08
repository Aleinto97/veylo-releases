#include "my_application.h"
#include "wayland_video.h"
#include "x11_video_texture.h"

#include <cstdlib>
#include <cstring>
#include <flutter_linux/flutter_linux.h>
#include <media_kit_libs_linux/media_kit_libs_linux_plugin.h>
#include <media_kit_video/media_kit_video_plugin.h>

#include "flutter/generated_plugin_registrant.h"

struct _MyApplication {
  GtkApplication parent_instance;
  char** dart_entrypoint_arguments;
  GtkWindow* window;
  gboolean fullscreen;
  FlMethodChannel* window_channel;
  FlMethodChannel* video_channel;
  VeyloWaylandVideo* wayland_video;
  FlView* view;
  // The Rust player's picture as a Flutter texture where the Wayland subsurface
  // can't attach (X11, XWayland). Null otherwise.
  VeyloRustGlTexture* rust_texture;
  int rust_fit;
};

G_DEFINE_TYPE(MyApplication, my_application, GTK_TYPE_APPLICATION)

static void detach_rust_texture(MyApplication* self) {
  if (self->rust_texture != nullptr) {
    veylo_rust_gl_texture_detach(self->rust_texture);  // Drops our reference.
    self->rust_texture = nullptr;
  }
}

static gboolean on_window_state_event(GtkWidget* widget,
                                      GdkEventWindowState* event,
                                      gpointer user_data) {
  MyApplication* self = MY_APPLICATION(user_data);
  self->fullscreen =
      (event->new_window_state & GDK_WINDOW_STATE_FULLSCREEN) != 0;
  return FALSE;
}

static void window_channel_call_cb(FlMethodChannel* channel,
                                   FlMethodCall* method_call,
                                   gpointer user_data) {
  MyApplication* self = MY_APPLICATION(user_data);
  const gchar* method = fl_method_call_get_name(method_call);
  g_autoptr(FlMethodResponse) response = nullptr;

  if (std::strcmp(method, "setFullscreen") == 0) {
    FlValue* args = fl_method_call_get_args(method_call);
    gboolean enable = (fl_value_get_type(args) == FL_VALUE_TYPE_BOOL)
                          ? fl_value_get_bool(args)
                          : FALSE;
    if (self->window != nullptr) {
      if (enable) {
        gtk_window_fullscreen(self->window);
      } else {
        gtk_window_unfullscreen(self->window);
      }
      self->fullscreen = enable;
    }
    g_autoptr(FlValue) result = fl_value_new_bool(self->fullscreen);
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(result));
  } else if (std::strcmp(method, "isFullscreen") == 0) {
    g_autoptr(FlValue) result = fl_value_new_bool(self->fullscreen);
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(result));
  } else {
    response = FL_METHOD_RESPONSE(fl_method_not_implemented_response_new());
  }

  fl_method_call_respond(method_call, response, nullptr);
}

static void video_channel_call_cb(FlMethodChannel* channel,
                                  FlMethodCall* method_call,
                                  gpointer user_data) {
  MyApplication* self = MY_APPLICATION(user_data);
  const gchar* method = fl_method_call_get_name(method_call);
  g_autoptr(FlMethodResponse) response = nullptr;

  if (std::strcmp(method, "screen") == 0) {
    g_autoptr(FlValue) result = veylo_wayland_video_screen(self->wayland_video);
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(result));
  } else if (std::strcmp(method, "attach") == 0) {
    FlValue* args = fl_method_call_get_args(method_call);
    FlValue* handle_value = args;
    const bool legacy = args && fl_value_get_type(args) == FL_VALUE_TYPE_INT;
    gboolean hdr_output = !legacy;
    if (args && fl_value_get_type(args) == FL_VALUE_TYPE_MAP) {
      handle_value = fl_value_lookup_string(args, "handle");
      FlValue* setting = fl_value_lookup_string(args, "hdrOutput");
      if (setting && fl_value_get_type(setting) == FL_VALUE_TYPE_BOOL) {
        hdr_output = fl_value_get_bool(setting);
      }
    }
    int64_t handle = handle_value && fl_value_get_type(handle_value) == FL_VALUE_TYPE_INT
                         ? fl_value_get_int(handle_value)
                         : 0;
    g_autofree char* err = nullptr;
    gboolean ok = veylo_wayland_video_attach(self->wayland_video, handle,
                                            hdr_output, &err);
    if (!ok && err) {
      g_printerr("veylo: Wayland video attach fallback: %s\n", err);
    }
    // The existing Dart callers use invokeMethod<bool> with a bare handle.
    g_autoptr(FlValue) result = legacy ? fl_value_new_bool(ok) : fl_value_new_map();
    if (!legacy) {
      fl_value_set_string_take(result, "ok", fl_value_new_bool(ok));
      fl_value_set_string_take(result, "path",
                               fl_value_new_string(ok ? "wayland-subsurface" : ""));
      fl_value_set_string_take(result, "error",
                               err ? fl_value_new_string(err) : fl_value_new_null());
    }
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(result));
  } else if (std::strcmp(method, "attachRust") == 0) {
    // Args: {"hooks": int (VeyloRustRenderHooks*), "hdrOutput": bool?} or a bare int.
    FlValue* args = fl_method_call_get_args(method_call);
    FlValue* hooks_value = args;
    gboolean hdr_output = FALSE;
    if (args && fl_value_get_type(args) == FL_VALUE_TYPE_MAP) {
      hooks_value = fl_value_lookup_string(args, "hooks");
      FlValue* setting = fl_value_lookup_string(args, "hdrOutput");
      if (setting && fl_value_get_type(setting) == FL_VALUE_TYPE_BOOL) {
        hdr_output = fl_value_get_bool(setting);
      }
    }
    int64_t hooks = hooks_value && fl_value_get_type(hooks_value) == FL_VALUE_TYPE_INT
                        ? fl_value_get_int(hooks_value)
                        : 0;
    // The hooks drive one presenter at a time.
    detach_rust_texture(self);
    g_autofree char* err = nullptr;
    gboolean ok = veylo_wayland_video_attach_rust(self->wayland_video, hooks,
                                                 hdr_output, &err);
    const char* path = ok ? "wayland-subsurface-rust" : "";
    int64_t texture_id = -1;
    if (!ok) {
      // X11 / XWayland: no subsurface, so Flutter draws the picture as a texture.
      g_autofree char* texture_err = nullptr;
      self->rust_texture = veylo_rust_gl_texture_attach(self->view, hooks, self->rust_fit,
                                                        &texture_err);
      if (self->rust_texture != nullptr) {
        g_printerr("veylo: Rust video as a Flutter GL texture (%s)\n",
                   err ? err : "no Wayland subsurface");
        ok = TRUE;
        path = "flutter-gl-texture-rust";
        texture_id = veylo_rust_gl_texture_get_id(self->rust_texture);
        g_clear_pointer(&err, g_free);
      } else {
        g_printerr("veylo: Rust video attach failed: Wayland: %s; texture: %s\n",
                   err ? err : "?", texture_err ? texture_err : "?");
        if (texture_err) {
          g_autofree char* both = g_strdup_printf("%s; %s", err ? err : "", texture_err);
          g_free(err);
          err = static_cast<char*>(g_steal_pointer(&both));
        }
      }
    }
    g_autoptr(FlValue) result = fl_value_new_map();
    fl_value_set_string_take(result, "ok", fl_value_new_bool(ok));
    fl_value_set_string_take(result, "path", fl_value_new_string(path));
    fl_value_set_string_take(result, "textureId", texture_id >= 0
                                                       ? fl_value_new_int(texture_id)
                                                       : fl_value_new_null());
    fl_value_set_string_take(result, "error",
                             err ? fl_value_new_string(err) : fl_value_new_null());
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(result));
  } else if (std::strcmp(method, "setFit") == 0) {
    // Args: 0 = Fit, 1 = Fill, 2 = Stretch, bare or as {"fit": int}.
    FlValue* args = fl_method_call_get_args(method_call);
    FlValue* fit_value = args;
    if (args && fl_value_get_type(args) == FL_VALUE_TYPE_MAP) {
      fit_value = fl_value_lookup_string(args, "fit");
    }
    int fit = fit_value && fl_value_get_type(fit_value) == FL_VALUE_TYPE_INT
                  ? static_cast<int>(fl_value_get_int(fit_value))
                  : 0;
    self->rust_fit = fit;
    veylo_wayland_video_set_fit(self->wayland_video, fit);
    veylo_rust_gl_texture_set_fit(self->rust_texture, fit);
    g_autoptr(FlValue) result = fl_value_new_bool(TRUE);
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(result));
  } else if (std::strcmp(method, "setRustColor") == 0) {
    // Args: {"hdr": bool, "transfer": "pq" | "hlg" | "sdr",
    //        "gamut": "auto" | "p3" | "bt709"}; no "gamut" means BT.709.
    FlValue* args = fl_method_call_get_args(method_call);
    gboolean hdr = FALSE;
    const char* transfer = "sdr";
    const char* gamut = nullptr;
    if (args && fl_value_get_type(args) == FL_VALUE_TYPE_MAP) {
      FlValue* hdr_value = fl_value_lookup_string(args, "hdr");
      if (hdr_value && fl_value_get_type(hdr_value) == FL_VALUE_TYPE_BOOL) {
        hdr = fl_value_get_bool(hdr_value);
      }
      FlValue* transfer_value = fl_value_lookup_string(args, "transfer");
      if (transfer_value && fl_value_get_type(transfer_value) == FL_VALUE_TYPE_STRING) {
        transfer = fl_value_get_string(transfer_value);
      }
      FlValue* gamut_value = fl_value_lookup_string(args, "gamut");
      if (gamut_value && fl_value_get_type(gamut_value) == FL_VALUE_TYPE_STRING) {
        gamut = fl_value_get_string(gamut_value);
      }
    }
    g_autoptr(FlValue) result = nullptr;
    if (self->rust_texture != nullptr) {
      // The texture is 8-bit SDR BT.709 (shown as BT.1886): the engine tone
      // maps for it and no wider gamut can be described.
      result = fl_value_new_map();
      fl_value_set_string_take(result, "hdrActive", fl_value_new_bool(FALSE));
      fl_value_set_string_take(result, "transfer", fl_value_new_string("bt.1886"));
      fl_value_set_string_take(result, "p3Active", fl_value_new_bool(FALSE));
      fl_value_set_string_take(result, "wideGamut", fl_value_new_bool(FALSE));
    } else {
      result = veylo_wayland_video_set_rust_color(self->wayland_video, hdr, transfer, gamut);
    }
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(result));
  } else if (std::strcmp(method, "refresh") == 0) {
    g_autoptr(FlValue) result =
        self->rust_texture != nullptr ? veylo_rust_gl_texture_refresh(self->rust_texture)
                                      : veylo_wayland_video_refresh(self->wayland_video);
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(result));
  } else if (std::strcmp(method, "setRect") == 0) {
    FlValue* args = fl_method_call_get_args(method_call);
    if (args != nullptr && fl_value_get_type(args) == FL_VALUE_TYPE_MAP) {
      auto get_i = [&](const char* k) -> int {
        FlValue* v = fl_value_lookup_string(args, k);
        if (!v) return 0;
        if (fl_value_get_type(v) == FL_VALUE_TYPE_INT) return static_cast<int>(fl_value_get_int(v));
        if (fl_value_get_type(v) == FL_VALUE_TYPE_FLOAT) return static_cast<int>(fl_value_get_float(v) + 0.5);
        return 0;
      };
      veylo_wayland_video_set_rect(self->wayland_video, TRUE, get_i("x"),
                                   get_i("y"), get_i("w"), get_i("h"));
    } else {
      veylo_wayland_video_set_rect(self->wayland_video, FALSE, 0, 0, 1, 1);
    }
    g_autoptr(FlValue) result = fl_value_new_bool(TRUE);
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(result));
  } else if (std::strcmp(method, "setSize") == 0) {
    // Args: {"width": int, "height": int}, the texture's size in physical pixels.
    FlValue* args = fl_method_call_get_args(method_call);
    gboolean ok = FALSE;
    if (args && fl_value_get_type(args) == FL_VALUE_TYPE_MAP && self->rust_texture) {
      auto get_i = [&](const char* k) -> int {
        FlValue* v = fl_value_lookup_string(args, k);
        if (!v) return 0;
        if (fl_value_get_type(v) == FL_VALUE_TYPE_INT) return static_cast<int>(fl_value_get_int(v));
        if (fl_value_get_type(v) == FL_VALUE_TYPE_FLOAT) return static_cast<int>(fl_value_get_float(v) + 0.5);
        return 0;
      };
      const int w = get_i("width");
      const int h = get_i("height");
      if (w > 0 && h > 0) {
        veylo_rust_gl_texture_set_size(self->rust_texture, w, h);
        ok = TRUE;
      }
    }
    g_autoptr(FlValue) result = fl_value_new_bool(ok);
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(result));
  } else if (std::strcmp(method, "detach") == 0) {
    detach_rust_texture(self);
    veylo_wayland_video_detach(self->wayland_video);
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(nullptr));
  } else {
    response = FL_METHOD_RESPONSE(fl_method_not_implemented_response_new());
  }

  fl_method_call_respond(method_call, response, nullptr);
}

// Called when first Flutter frame received.
static void first_frame_cb(MyApplication* self, FlView* view) {
  gtk_widget_show(gtk_widget_get_toplevel(GTK_WIDGET(view)));
}

// Implements GApplication::activate.
static void my_application_activate(GApplication* application) {
  MyApplication* self = MY_APPLICATION(application);

  GtkWindow* window =
      GTK_WINDOW(gtk_application_window_new(GTK_APPLICATION(application)));
  self->window = window;
  self->fullscreen = FALSE;
  g_signal_connect(window, "window-state-event",
                   G_CALLBACK(on_window_state_event), self);
  gtk_window_set_default_size(window, 1360, 860);
  gtk_window_set_title(window, "Veylo");

  g_autoptr(FlDartProject) project = fl_dart_project_new();
  // Work around Flutter 3.50.1 Impeller OpenGLESSDF FP16 gradient overflow (#196865)
  // on Linux ARM64/Asahi by defaulting to Skia unless VEYLO_RENDERER=impeller is set.
  // Note: media_kit's Linux GL video texture path is also verified on Skia; impeller is opt-in.
  const char* renderer = std::getenv("VEYLO_RENDERER");
  const gboolean use_impeller =
      (renderer != nullptr && std::strcmp(renderer, "impeller") == 0) ? TRUE
                                                                       : FALSE;
  fl_dart_project_set_enable_impeller(project, use_impeller);
  fl_dart_project_set_dart_entrypoint_arguments(
      project, self->dart_entrypoint_arguments);

  FlView* view = fl_view_new(project);
  self->view = view;
  GdkRGBA background_color;
  // Background defaults to black, override it here if necessary, e.g. #00000000
  // for transparent.
  gdk_rgba_parse(&background_color, "#000000");
  fl_view_set_background_color(view, &background_color);
  gtk_widget_show(GTK_WIDGET(view));
  gtk_container_add(GTK_CONTAINER(window), GTK_WIDGET(view));

  // Show the window when Flutter renders.
  // Requires the view to be realized so we can start rendering.
  g_signal_connect_swapped(view, "first-frame", G_CALLBACK(first_frame_cb),
                           self);
  gtk_widget_realize(GTK_WIDGET(view));

  // Register media_kit plugins directly and skip volume_controller_plugin,
  // which throws std::runtime_error on PipeWire/ALSA hosts without a Master mixer.
  // Veylo uses NoVideoControls and controls volume natively through libmpv.
  FlPluginRegistry* registry = FL_PLUGIN_REGISTRY(view);
  g_autoptr(FlPluginRegistrar) media_kit_libs_linux_registrar =
      fl_plugin_registry_get_registrar_for_plugin(registry,
                                                  "MediaKitLibsLinuxPlugin");
  media_kit_libs_linux_plugin_register_with_registrar(
      media_kit_libs_linux_registrar);
  g_autoptr(FlPluginRegistrar) media_kit_video_registrar =
      fl_plugin_registry_get_registrar_for_plugin(registry,
                                                  "MediaKitVideoPlugin");
  media_kit_video_plugin_register_with_registrar(media_kit_video_registrar);

  g_autoptr(FlStandardMethodCodec) codec = fl_standard_method_codec_new();
  self->window_channel = fl_method_channel_new(
      fl_engine_get_binary_messenger(fl_view_get_engine(view)), "veylo/window",
      FL_METHOD_CODEC(codec));
  fl_method_channel_set_method_call_handler(
      self->window_channel, window_channel_call_cb, self, nullptr);

  self->video_channel = fl_method_channel_new(
      fl_engine_get_binary_messenger(fl_view_get_engine(view)), "veylo/video",
      FL_METHOD_CODEC(codec));
  self->wayland_video = veylo_wayland_video_new(window, view, self->video_channel);
  fl_method_channel_set_method_call_handler(
      self->video_channel, video_channel_call_cb, self, nullptr);

  gtk_widget_grab_focus(GTK_WIDGET(view));
}

// Implements GApplication::local_command_line.
static gboolean my_application_local_command_line(GApplication* application,
                                                  gchar*** arguments,
                                                  int* exit_status) {
  MyApplication* self = MY_APPLICATION(application);
  // Strip out the first argument as it is the binary name.
  self->dart_entrypoint_arguments = g_strdupv(*arguments + 1);

  g_autoptr(GError) error = nullptr;
  if (!g_application_register(application, nullptr, &error)) {
    g_warning("Failed to register: %s", error->message);
    *exit_status = 1;
    return TRUE;
  }

  g_application_activate(application);
  *exit_status = 0;

  return TRUE;
}

// Implements GApplication::startup.
static void my_application_startup(GApplication* application) {
  // MyApplication* self = MY_APPLICATION(object);

  // Perform any actions required at application startup.

  G_APPLICATION_CLASS(my_application_parent_class)->startup(application);
}

// Implements GApplication::shutdown.
static void my_application_shutdown(GApplication* application) {
  // MyApplication* self = MY_APPLICATION(object);

  // Perform any actions required at application shutdown.

  G_APPLICATION_CLASS(my_application_parent_class)->shutdown(application);
}

// Implements GObject::dispose.
static void my_application_dispose(GObject* object) {
  MyApplication* self = MY_APPLICATION(object);
  detach_rust_texture(self);
  if (self->wayland_video != nullptr) {
    veylo_wayland_video_free(self->wayland_video);
    self->wayland_video = nullptr;
  }
  g_clear_object(&self->video_channel);
  g_clear_object(&self->window_channel);
  g_clear_pointer(&self->dart_entrypoint_arguments, g_strfreev);
  G_OBJECT_CLASS(my_application_parent_class)->dispose(object);
}

static void my_application_class_init(MyApplicationClass* klass) {
  G_APPLICATION_CLASS(klass)->activate = my_application_activate;
  G_APPLICATION_CLASS(klass)->local_command_line =
      my_application_local_command_line;
  G_APPLICATION_CLASS(klass)->startup = my_application_startup;
  G_APPLICATION_CLASS(klass)->shutdown = my_application_shutdown;
  G_OBJECT_CLASS(klass)->dispose = my_application_dispose;
}

static void my_application_init(MyApplication* self) {}

MyApplication* my_application_new() {
  // The program name is what desktops match to install.sh's veylo.desktop (StartupWMClass=veylo,
  // the name the DX app ran under, so existing launchers and pinned docks keep their icon): it
  // becomes the X11 WM_CLASS and, with no application id set, the Wayland app_id too (GTK
  // prefers a GApplication's id there). NON_UNIQUE apps need no id.
  g_set_prgname("veylo");

  return MY_APPLICATION(g_object_new(my_application_get_type(),
                                     "flags", G_APPLICATION_NON_UNIQUE, nullptr));
}
