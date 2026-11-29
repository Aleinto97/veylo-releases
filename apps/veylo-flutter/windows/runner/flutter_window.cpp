#include "flutter_window.h"

#include <optional>

#include <flutter/standard_method_codec.h>

#include <variant>

#include "flutter/generated_plugin_registrant.h"
#include "video_window.h"

FlutterWindow::FlutterWindow(const flutter::DartProject& project)
    : project_(project) {}

FlutterWindow::~FlutterWindow() {}

bool FlutterWindow::OnCreate() {
  if (!Win32Window::OnCreate()) {
    return false;
  }

  RECT frame = GetClientArea();

  // The size here must match the window dimensions to avoid unnecessary surface
  // creation / destruction in the startup path.
  flutter_controller_ = std::make_unique<flutter::FlutterViewController>(
      frame.right - frame.left, frame.bottom - frame.top, project_);
  // Ensure that basic setup of the controller was successful.
  if (!flutter_controller_->engine() || !flutter_controller_->view()) {
    return false;
  }
  RegisterPlugins(flutter_controller_->engine());
  SetChildContent(flutter_controller_->view()->GetNativeWindow());
  video_window_ = std::make_unique<VideoWindow>(
      GetHandle(), flutter_controller_->engine()->messenger());
  window_channel_ =
      std::make_unique<flutter::MethodChannel<flutter::EncodableValue>>(
          flutter_controller_->engine()->messenger(), "veylo/window",
          &flutter::StandardMethodCodec::GetInstance());
  window_channel_->SetMethodCallHandler(
      [this](const flutter::MethodCall<flutter::EncodableValue>& call,
             std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>>
                 result) {
        if (call.method_name() == "setFullscreen") {
          const auto* enable = std::get_if<bool>(call.arguments());
          result->Success(
              flutter::EncodableValue(SetFullscreen(enable && *enable)));
        } else if (call.method_name() == "isFullscreen") {
          result->Success(flutter::EncodableValue(fullscreen_));
        } else {
          result->NotImplemented();
        }
      });

  flutter_controller_->engine()->SetNextFrameCallback([&]() {
    this->Show();
  });

  // Flutter can complete the first frame before the "show window" callback is
  // registered. The following call ensures a frame is pending to ensure the
  // window is shown. It is a no-op if the first frame hasn't completed yet.
  flutter_controller_->ForceRedraw();

  return true;
}

// Borderless over the whole monitor the window is on; the previous frame, size and
// maximized state come back on exit. The video window follows through WM_SIZE/WM_MOVE.
bool FlutterWindow::SetFullscreen(bool enable) {
  HWND hwnd = GetHandle();
  if (hwnd == nullptr || enable == fullscreen_) return fullscreen_;
  if (enable) {
    MONITORINFO monitor{sizeof(monitor)};
    if (!GetMonitorInfo(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                        &monitor)) {
      return false;
    }
    restore_maximized_ = IsZoomed(hwnd) != FALSE;
    if (restore_maximized_) ShowWindow(hwnd, SW_RESTORE);
    GetWindowRect(hwnd, &restore_rect_);
    restore_style_ = GetWindowLong(hwnd, GWL_STYLE);
    SetWindowLong(hwnd, GWL_STYLE, restore_style_ & ~WS_OVERLAPPEDWINDOW);
    const RECT& area = monitor.rcMonitor;
    SetWindowPos(hwnd, HWND_TOP, area.left, area.top, area.right - area.left,
                 area.bottom - area.top, SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
    fullscreen_ = true;
  } else {
    SetWindowLong(hwnd, GWL_STYLE, restore_style_);
    SetWindowPos(hwnd, nullptr, restore_rect_.left, restore_rect_.top,
                 restore_rect_.right - restore_rect_.left,
                 restore_rect_.bottom - restore_rect_.top,
                 SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
    if (restore_maximized_) ShowWindow(hwnd, SW_MAXIMIZE);
    fullscreen_ = false;
  }
  return fullscreen_;
}

void FlutterWindow::OnDestroy() {
  window_channel_.reset();
  video_window_.reset();
  if (flutter_controller_) {
    flutter_controller_ = nullptr;
  }

  Win32Window::OnDestroy();
}

LRESULT
FlutterWindow::MessageHandler(HWND hwnd, UINT const message,
                              WPARAM const wparam,
                              LPARAM const lparam) noexcept {
  // Give Flutter, including plugins, an opportunity to handle window messages.
  std::optional<LRESULT> result;
  if (flutter_controller_) {
    result = flutter_controller_->HandleTopLevelWindowProc(hwnd, message, wparam,
                                                           lparam);
    if (!result && message == WM_FONTCHANGE) {
      flutter_controller_->engine()->ReloadSystemFonts();
    }
  }

  if (!result) {
    result = Win32Window::MessageHandler(hwnd, message, wparam, lparam);
  }
  if (video_window_) {
    video_window_->OnWindowMessage(message);
  }
  return *result;
}
