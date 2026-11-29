#include "video_window.h"

#include <d3d11.h>
#include <dwmapi.h>
#include <dxgi1_6.h>
#include <flutter/standard_method_codec.h>
#include <wrl/client.h>

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <variant>
#include <vector>

namespace {

using flutter::EncodableMap;
using flutter::EncodableValue;
using Microsoft::WRL::ComPtr;

constexpr wchar_t kWindowClass[] = L"VeyloVideo";
constexpr char kPath[] = "windows-window";
// A colour nothing else in the player paints, read back from the composed screen. Nearly black,
// so the one-frame probe isn't seen; an opaque window shows black (Flutter clears to 0,0,0,0),
// which the tolerance still tells apart (HDR desktops scale SDR colours a little).
constexpr COLORREF kProbeColour = RGB(24, 0, 24);
constexpr int kProbeTolerance = 10;
// mpv's client.h: MPV_FORMAT_INT64.
constexpr int kMpvFormatInt64 = 4;

const EncodableValue* Find(const EncodableMap& map, const char* key) {
  auto it = map.find(EncodableValue(key));
  return it == map.end() ? nullptr : &it->second;
}

int64_t AsInt(const EncodableValue* value) {
  if (!value) return 0;
  if (auto v = std::get_if<int32_t>(value)) return *v;
  if (auto v = std::get_if<int64_t>(value)) return *v;
  return 0;
}

bool AsBool(const EncodableValue* value, bool fallback) {
  if (!value) return fallback;
  if (auto v = std::get_if<bool>(value)) return *v;
  return fallback;
}

EncodableValue AttachResult(bool ok, const char* error = nullptr) {
  EncodableMap map{{EncodableValue("ok"), EncodableValue(ok)},
                   {EncodableValue("path"), EncodableValue(kPath)}};
  if (error) map[EncodableValue("error")] = EncodableValue(error);
  return EncodableValue(map);
}

// What Windows says about the monitor showing the runner: "Use HDR" is on when the output's
// colour space is PQ/BT.2020; its peak luminance comes with it (apps/veylo-dx/src/display.rs).
struct Output {
  bool found = false;
  bool hdr = false;
  int peak_nits = 0;
};

Output ReadOutput(HMONITOR monitor) {
  Output out;
  ComPtr<IDXGIFactory1> factory;
  if (!monitor || FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) return out;
  ComPtr<IDXGIAdapter1> adapter;
  for (UINT a = 0; factory->EnumAdapters1(a, &adapter) != DXGI_ERROR_NOT_FOUND; ++a) {
    ComPtr<IDXGIOutput> output;
    for (UINT o = 0; adapter->EnumOutputs(o, &output) != DXGI_ERROR_NOT_FOUND; ++o) {
      ComPtr<IDXGIOutput6> output6;
      DXGI_OUTPUT_DESC1 desc{};
      if (FAILED(output.As(&output6)) || FAILED(output6->GetDesc1(&desc))) continue;
      if (desc.Monitor != monitor) continue;
      out.found = true;
      out.hdr = desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
      out.peak_nits = out.hdr ? static_cast<int>(std::lround(desc.MaxLuminance)) : 0;
      return out;
    }
  }
  return out;
}

// Whether the monitor's DXGI adapter renders in software (WARP / Microsoft Basic Render Driver:
// VMs, remote sessions, GPU-less machines such as CI's).
bool SoftwareAdapter(HMONITOR monitor) {
  ComPtr<IDXGIFactory1> factory;
  if (!monitor || FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) return false;
  ComPtr<IDXGIAdapter1> adapter;
  for (UINT a = 0; factory->EnumAdapters1(a, &adapter) != DXGI_ERROR_NOT_FOUND; ++a) {
    ComPtr<IDXGIOutput> output;
    for (UINT o = 0; adapter->EnumOutputs(o, &output) != DXGI_ERROR_NOT_FOUND; ++o) {
      DXGI_OUTPUT_DESC desc{};
      if (FAILED(output->GetDesc(&desc)) || desc.Monitor != monitor) continue;
      DXGI_ADAPTER_DESC1 adapter_desc{};
      if (FAILED(adapter->GetDesc1(&adapter_desc))) return false;
      return (adapter_desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) != 0 ||
             (adapter_desc.VendorId == 0x1414 && adapter_desc.DeviceId == 0x8c);
    }
  }
  return false;
}

LRESULT CALLBACK VideoWindowProc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam) {
  switch (message) {
    case WM_ERASEBKGND: {
      RECT rect;
      GetClientRect(hwnd, &rect);
      auto colour = static_cast<COLORREF>(GetWindowLongPtrW(hwnd, GWLP_USERDATA));
      HBRUSH brush = CreateSolidBrush(colour);
      FillRect(reinterpret_cast<HDC>(wparam), &rect, brush);
      DeleteObject(brush);
      return 1;
    }
    case WM_MOUSEACTIVATE:
      return MA_NOACTIVATE;
    case WM_NCHITTEST:
      return HTTRANSPARENT;
    default:
      return DefWindowProcW(hwnd, message, wparam, lparam);
  }
}

bool RegisterVideoClass() {
  static bool registered = false;
  if (registered) return true;
  WNDCLASSEXW wc{};
  wc.cbSize = sizeof(wc);
  wc.lpfnWndProc = VideoWindowProc;
  wc.hInstance = GetModuleHandleW(nullptr);
  wc.hCursor = LoadCursorW(nullptr, IDC_ARROW);
  wc.lpszClassName = kWindowClass;
  registered = RegisterClassExW(&wc) != 0 || GetLastError() == ERROR_CLASS_ALREADY_EXISTS;
  return registered;
}

bool Near(COLORREF a, COLORREF b) {
  return std::abs(GetRValue(a) - GetRValue(b)) <= kProbeTolerance &&
         std::abs(GetGValue(a) - GetGValue(b)) <= kProbeTolerance &&
         std::abs(GetBValue(a) - GetBValue(b)) <= kProbeTolerance;
}

// One pixel of the composed desktop (GDI reads DWM's output on Windows 8 and later).
COLORREF ScreenPixel(int x, int y) {
  HDC screen = GetDC(nullptr);
  HDC memory = CreateCompatibleDC(screen);
  HBITMAP bitmap = CreateCompatibleBitmap(screen, 1, 1);
  HGDIOBJ old = SelectObject(memory, bitmap);
  BitBlt(memory, 0, 0, 1, 1, screen, x, y, SRCCOPY | CAPTUREBLT);
  COLORREF pixel = GetPixel(memory, 0, 0);
  SelectObject(memory, old);
  DeleteObject(bitmap);
  DeleteDC(memory);
  ReleaseDC(nullptr, screen);
  return pixel;
}

// The composed desktop as DWM shows it (DXGI Desktop Duplication: DirectX content included, which
// a GDI read of the screen misses on some setups, e.g. GPU-less CI machines read it as white).
// Fills `out` with the colours at `points` (screen coordinates); false if duplication isn't
// available here.
// Developer aid: VEYLO_PROBE_DUMP=<file.bmp> saves the duplicated desktop around the window
// (rect in desktop coordinates), so a failed probe on a machine can be looked at.
void DumpRegion(const uint8_t* data, UINT pitch, UINT width, UINT height, RECT rect) {
  wchar_t path[MAX_PATH];
  if (!GetEnvironmentVariableW(L"VEYLO_PROBE_DUMP", path, MAX_PATH)) return;
  rect.left = std::max<LONG>(rect.left, 0);
  rect.top = std::max<LONG>(rect.top, 0);
  rect.right = std::min<LONG>(rect.right, static_cast<LONG>(width));
  rect.bottom = std::min<LONG>(rect.bottom, static_cast<LONG>(height));
  const LONG w = rect.right - rect.left, h = rect.bottom - rect.top;
  if (w <= 0 || h <= 0) return;
  BITMAPFILEHEADER file{};
  BITMAPINFOHEADER info{};
  info.biSize = sizeof(info);
  info.biWidth = w;
  info.biHeight = -h;  // top-down
  info.biPlanes = 1;
  info.biBitCount = 32;
  info.biCompression = BI_RGB;
  const DWORD bytes = static_cast<DWORD>(w * h * 4);
  file.bfType = 0x4D42;
  file.bfOffBits = sizeof(file) + sizeof(info);
  file.bfSize = file.bfOffBits + bytes;
  HANDLE out = CreateFileW(path, GENERIC_WRITE, 0, nullptr, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr);
  if (out == INVALID_HANDLE_VALUE) return;
  DWORD written = 0;
  WriteFile(out, &file, sizeof(file), &written, nullptr);
  WriteFile(out, &info, sizeof(info), &written, nullptr);
  for (LONG y = rect.top; y < rect.bottom; ++y) {
    WriteFile(out, data + y * pitch + rect.left * 4, static_cast<DWORD>(w * 4), &written, nullptr);
  }
  CloseHandle(out);
}

bool DuplicatedPixels(HMONITOR monitor, const std::vector<POINT>& points, std::vector<COLORREF>* out,
                      RECT dump_rect) {
  ComPtr<IDXGIFactory1> factory;
  if (!monitor || FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) return false;
  ComPtr<IDXGIAdapter1> adapter;
  for (UINT a = 0; factory->EnumAdapters1(a, &adapter) != DXGI_ERROR_NOT_FOUND; ++a) {
    ComPtr<IDXGIOutput> output;
    for (UINT o = 0; adapter->EnumOutputs(o, &output) != DXGI_ERROR_NOT_FOUND; ++o) {
      DXGI_OUTPUT_DESC desc{};
      ComPtr<IDXGIOutput1> output1;
      if (FAILED(output->GetDesc(&desc)) || desc.Monitor != monitor || FAILED(output.As(&output1))) continue;
      ComPtr<ID3D11Device> device;
      ComPtr<ID3D11DeviceContext> context;
      if (FAILED(D3D11CreateDevice(adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr, 0, nullptr, 0,
                                   D3D11_SDK_VERSION, &device, nullptr, &context))) {
        return false;
      }
      ComPtr<IDXGIOutputDuplication> duplication;
      if (FAILED(output1->DuplicateOutput(device.Get(), &duplication))) return false;
      // The first frames can carry only a pointer update: wait for one with a desktop image.
      for (int attempt = 0; attempt < 8; ++attempt) {
        DXGI_OUTDUPL_FRAME_INFO info{};
        ComPtr<IDXGIResource> resource;
        if (FAILED(duplication->AcquireNextFrame(250, &info, &resource))) continue;
        bool done = false;
        ComPtr<ID3D11Texture2D> frame;
        if (info.LastPresentTime.QuadPart != 0 && SUCCEEDED(resource.As(&frame))) {
          D3D11_TEXTURE2D_DESC td{};
          frame->GetDesc(&td);
          td.Usage = D3D11_USAGE_STAGING;
          td.BindFlags = 0;
          td.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
          td.MiscFlags = 0;
          ComPtr<ID3D11Texture2D> staging;
          D3D11_MAPPED_SUBRESOURCE mapped{};
          if (td.Format == DXGI_FORMAT_B8G8R8A8_UNORM && SUCCEEDED(device->CreateTexture2D(&td, nullptr, &staging))) {
            context->CopyResource(staging.Get(), frame.Get());
            if (SUCCEEDED(context->Map(staging.Get(), 0, D3D11_MAP_READ, 0, &mapped))) {
              out->clear();
              for (const POINT& pt : points) {
                const LONG x = pt.x - desc.DesktopCoordinates.left;
                const LONG y = pt.y - desc.DesktopCoordinates.top;
                if (x < 0 || y < 0 || x >= static_cast<LONG>(td.Width) || y >= static_cast<LONG>(td.Height)) {
                  out->push_back(RGB(0, 0, 0));
                  continue;
                }
                const auto* pixel = static_cast<const uint8_t*>(mapped.pData) + y * mapped.RowPitch + x * 4;
                out->push_back(RGB(pixel[2], pixel[1], pixel[0]));
              }
              RECT local = dump_rect;
              OffsetRect(&local, -desc.DesktopCoordinates.left, -desc.DesktopCoordinates.top);
              DumpRegion(static_cast<const uint8_t*>(mapped.pData), mapped.RowPitch, td.Width, td.Height, local);
              context->Unmap(staging.Get(), 0);
              done = true;
            }
          }
        }
        duplication->ReleaseFrame();
        if (done) return true;
      }
      return false;
    }
  }
  return false;
}

}  // namespace

// mpv's C API from the libmpv-2.dll the app already loaded (Dart's media_kit and its plugin
// share it): never a second copy.
class VideoWindow::Mpv {
 public:
  using SetString = int (*)(void*, const char*, const char*);
  using SetProperty = int (*)(void*, const char*, int, void*);
  using GetString = char* (*)(void*, const char*);
  using Free = void (*)(void*);
  using CommandString = int (*)(void*, const char*);

  static std::unique_ptr<Mpv> Load(void* handle) {
    HMODULE module = GetModuleHandleW(L"libmpv-2.dll");
    if (!module || !handle) return nullptr;
    auto mpv = std::unique_ptr<Mpv>(new Mpv());
    mpv->handle_ = handle;
    mpv->set_string_ = reinterpret_cast<SetString>(GetProcAddress(module, "mpv_set_property_string"));
    mpv->set_property_ = reinterpret_cast<SetProperty>(GetProcAddress(module, "mpv_set_property"));
    mpv->get_string_ = reinterpret_cast<GetString>(GetProcAddress(module, "mpv_get_property_string"));
    mpv->free_ = reinterpret_cast<Free>(GetProcAddress(module, "mpv_free"));
    mpv->command_ = reinterpret_cast<CommandString>(GetProcAddress(module, "mpv_command_string"));
    if (!mpv->set_string_ || !mpv->set_property_ || !mpv->get_string_ || !mpv->free_) return nullptr;
    return mpv;
  }

  bool Set(const char* name, const char* value) const { return set_string_(handle_, name, value) >= 0; }

  bool SetInt(const char* name, int64_t value) const {
    return set_property_(handle_, name, kMpvFormatInt64, &value) >= 0;
  }

  bool Command(const char* command) const { return command_ && command_(handle_, command) >= 0; }

  std::string Get(const char* name) const {
    char* value = get_string_(handle_, name);
    if (!value) return {};
    std::string out(value);
    free_(value);
    return out;
  }

 private:
  Mpv() = default;
  void* handle_ = nullptr;
  SetString set_string_ = nullptr;
  SetProperty set_property_ = nullptr;
  GetString get_string_ = nullptr;
  Free free_ = nullptr;
  CommandString command_ = nullptr;
};

VideoWindow::VideoWindow(HWND runner, flutter::BinaryMessenger* messenger) : runner_(runner) {
  channel_ = std::make_unique<flutter::MethodChannel<EncodableValue>>(
      messenger, "veylo/video", &flutter::StandardMethodCodec::GetInstance());
  channel_->SetMethodCallHandler([this](const auto& call, auto result) {
    const std::string& method = call.method_name();
    if (method == "screen") {
      result->Success(Screen());
    } else if (method == "attach") {
      result->Success(Attach(call.arguments()));
    } else if (method == "refresh") {
      if (!mpv_) {
        result->Error("not_attached", "The Windows video window isn't attached.");
      } else {
        result->Success(Refresh());
      }
    } else if (method == "detach") {
      Detach();
      result->Success();
    } else {
      result->NotImplemented();
    }
  });
  monitor_ = MonitorFromWindow(runner_, MONITOR_DEFAULTTONEAREST);
}

VideoWindow::~VideoWindow() {
  Detach();
  channel_->SetMethodCallHandler(nullptr);
}

EncodableValue VideoWindow::Screen() const {
  Output out = ReadOutput(MonitorFromWindow(runner_, MONITOR_DEFAULTTONEAREST));
  return EncodableValue(EncodableMap{
      {EncodableValue("known"), EncodableValue(out.found)},
      {EncodableValue("hdr10"), EncodableValue(out.hdr)},
      // HLG reaches an HDR10 screen as HDR10: mpv converts it.
      {EncodableValue("hlg"), EncodableValue(out.hdr)},
      {EncodableValue("hdr10Plus"), EncodableValue(false)},
      {EncodableValue("dolbyVision"), EncodableValue(false)},
      {EncodableValue("peakNits"), EncodableValue(out.peak_nits)},
      {EncodableValue("headroom"), EncodableValue(0.0)},
  });
}

EncodableValue VideoWindow::Attach(const EncodableValue* arguments) {
  Detach();
  int64_t handle = 0;
  bool hdr_output = true;
  if (arguments) {
    if (auto map = std::get_if<EncodableMap>(arguments)) {
      handle = AsInt(Find(*map, "handle"));
      hdr_output = AsBool(Find(*map, "hdrOutput"), true);
    } else {
      handle = AsInt(arguments);
    }
  }
  BOOL composition = FALSE;
  if (FAILED(DwmIsCompositionEnabled(&composition)) || !composition) {
    return AttachResult(false, "Desktop composition is off.");
  }
  if (transparent_.has_value() && !*transparent_) {
    return AttachResult(false, ("The window isn't transparent on this machine. " + probe_detail_).c_str());
  }
  auto mpv = Mpv::Load(reinterpret_cast<void*>(handle));
  if (!mpv) return AttachResult(false, "libmpv isn't loaded.");
  if (!CreateVideoWindow()) return AttachResult(false, "Couldn't create the video window.");

  ExtendFrame(true);
  PositionWindow();
  if (!transparent_.has_value()) transparent_ = ProbeTransparency();
  if (!*transparent_) {
    DestroyVideoWindow();
    ExtendFrame(false);
    return AttachResult(false, ("The window isn't transparent on this machine. " + probe_detail_).c_str());
  }
  SetWindowLongPtrW(video_, GWLP_USERDATA, static_cast<LONG_PTR>(RGB(0, 0, 0)));
  InvalidateRect(video_, nullptr, TRUE);
  UpdateWindow(video_);

  // mpv draws into its own child window of ours with Direct3D 11 (apps/veylo-dx/src/engine.rs).
  bool ok = mpv->SetInt("wid", reinterpret_cast<int64_t>(video_)) &&
            mpv->Set("gpu-api", "d3d11") && mpv->Set("gpu-context", "d3d11") &&
            mpv->Set("vo", "gpu-next");
  if (!ok) {
    mpv->Set("vo", "null");
    mpv->SetInt("wid", 0);
    DestroyVideoWindow();
    ExtendFrame(false);
    return AttachResult(false, "mpv refused the Direct3D 11 output.");
  }
  // Optional on some builds: a missing one doesn't stop the picture.
  mpv->Set("d3d11-flip", "yes");
  mpv->Set("force-window", "yes");
  mpv->Set("keepaspect", "yes");
  mpv->Set("input-cursor", "no");
  mpv->Set("cursor-autohide", "no");
  mpv->Set("input-vo-keyboard", "no");
  mpv->Set("cursor-passthrough", "yes");
  // HDR10 swapchain only when the video and the screen are HDR; "Always SDR" says no explicitly.
  mpv->Set("target-colorspace-hint", hdr_output ? "yes" : "no");
  mpv->Set("target-peak", "auto");
  peak_ = "auto";
  // Without a GPU, Direct3D 11 renders on the CPU (WARP): the player's scalers and passes can't
  // keep up with 4K there, so use mpv's own lightweight profile (no such screen shows HDR).
  if (SoftwareAdapter(MonitorFromWindow(runner_, MONITOR_DEFAULTTONEAREST))) mpv->Command("apply-profile fast");
  mpv_ = std::move(mpv);
  monitor_ = MonitorFromWindow(runner_, MONITOR_DEFAULTTONEAREST);
  return AttachResult(true);
}

EncodableValue VideoWindow::Refresh() {
  std::string target = mpv_->Get("video-target-params/gamma");
  Output out = ReadOutput(MonitorFromWindow(runner_, MONITOR_DEFAULTTONEAREST));
  // HDR10 output is mapped to the panel's peak (read again: the window may have moved), SDR
  // output goes back to mpv's own (apply_windows_target_peak in apps/veylo-dx/src/engine.rs).
  std::string peak = "auto";
  if (target == "pq" && out.hdr && out.peak_nits >= 300 && out.peak_nits <= 10000) {
    peak = std::to_string(out.peak_nits);
  }
  if (peak != peak_ && mpv_->Set("target-peak", peak.c_str())) peak_ = peak;
  return EncodableValue(EncodableMap{
      {EncodableValue("hdr"), EncodableValue(target == "pq")},
      {EncodableValue("transfer"), EncodableValue(target)},
      {EncodableValue("peakNits"), EncodableValue(target == "pq" ? out.peak_nits : 0)},
      {EncodableValue("framesPresented"), EncodableValue(-1)},
  });
}

void VideoWindow::Detach() {
  if (mpv_) {
    // mpv lets go of the window (and its swapchain) before the window goes away.
    mpv_->Set("vo", "null");
    mpv_->SetInt("wid", 0);
    mpv_->Set("target-peak", "auto");
    mpv_.reset();
  }
  DestroyVideoWindow();
  ExtendFrame(false);
}

bool VideoWindow::CreateVideoWindow() {
  if (video_) return true;
  if (!RegisterVideoClass()) return false;
  video_ = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, kWindowClass, L"Veylo video",
                           WS_POPUP | WS_CLIPCHILDREN, 0, 0, 1, 1, nullptr, nullptr,
                           GetModuleHandleW(nullptr), nullptr);
  if (!video_) return false;
  SetWindowLongPtrW(video_, GWLP_USERDATA, static_cast<LONG_PTR>(kProbeColour));
  // Never takes input or focus: the Flutter window above keeps every click and key.
  EnableWindow(video_, FALSE);
  return true;
}

void VideoWindow::DestroyVideoWindow() {
  if (!video_) return;
  DestroyWindow(video_);
  video_ = nullptr;
}

// Per-pixel alpha for the runner's client area. Extending the frame into it (with or without an
// accent policy) made DWM paint the frame colour behind transparent pixels (white on CI's
// Windows; the probe's capture showed the player's scrims over white). Blur-behind with an empty
// region instead has DWM compose the window's alpha with no blur and no frame colour: GLFW's way
// to transparent framebuffers rendered through a bitblt swapchain, as Flutter's ANGLE one is.
void VideoWindow::ExtendFrame(bool extend) {
  if (frame_extended_ == extend) return;
  DWM_BLURBEHIND blur{};
  HRGN region = nullptr;
  if (extend) {
    region = CreateRectRgn(0, 0, -1, -1);
    blur.dwFlags = DWM_BB_ENABLE | DWM_BB_BLURREGION;
    blur.hRgnBlur = region;
    blur.fEnable = TRUE;
  } else {
    blur.dwFlags = DWM_BB_ENABLE;
    blur.fEnable = FALSE;
  }
  if (SUCCEEDED(DwmEnableBlurBehindWindow(runner_, &blur))) frame_extended_ = extend;
  if (region) DeleteObject(region);
}

void VideoWindow::PositionWindow() {
  if (!video_) return;
  if (IsIconic(runner_) || !IsWindowVisible(runner_)) {
    ShowWindow(video_, SW_HIDE);
    return;
  }
  RECT client;
  GetClientRect(runner_, &client);
  POINT origin{client.left, client.top};
  ClientToScreen(runner_, &origin);
  // Directly below the runner in z-order, over its client area.
  SetWindowPos(video_, runner_, origin.x, origin.y, client.right - client.left,
               client.bottom - client.top, SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW);
}

bool VideoWindow::ProbeTransparency() {
  SetWindowLongPtrW(video_, GWLP_USERDATA, static_cast<LONG_PTR>(kProbeColour));
  InvalidateRect(video_, nullptr, TRUE);
  UpdateWindow(video_);
  // Let DWM compose the probe colour with the (transparent) player above it.
  for (int i = 0; i < 3; ++i) DwmFlush();
  RECT client;
  GetClientRect(runner_, &client);
  const int w = client.right - client.left;
  const int h = client.bottom - client.top;
  if (w < 8 || h < 8) return false;
  // Several points: the player's spinner or controls may cover some of them.
  const double points[][2] = {{0.1, 0.5}, {0.9, 0.5}, {0.5, 0.3}, {0.3, 0.7}, {0.7, 0.3}};
  std::vector<POINT> screen_points;
  for (const auto& p : points) {
    POINT pt{client.left + static_cast<LONG>(w * p[0]), client.top + static_cast<LONG>(h * p[1])};
    ClientToScreen(runner_, &pt);
    screen_points.push_back(pt);
  }
  std::vector<COLORREF> colours;
  RECT around;
  GetWindowRect(runner_, &around);
  InflateRect(&around, 40, 40);
  const bool duplicated =
      DuplicatedPixels(MonitorFromWindow(runner_, MONITOR_DEFAULTTONEAREST), screen_points, &colours, around);
  if (!duplicated) {
    colours.clear();
    for (const POINT& pt : screen_points) colours.push_back(ScreenPixel(pt.x, pt.y));
  }
  int matches = 0;
  std::string detail = duplicated ? "duplication: " : "gdi: ";
  for (const COLORREF seen : colours) {
    if (Near(seen, kProbeColour)) ++matches;
    char sample[24];
    snprintf(sample, sizeof(sample), "%02x%02x%02x ", GetRValue(seen), GetGValue(seen), GetBValue(seen));
    detail += sample;
  }
  // With Windows' "Transparency effects" off, DWM paints the extended frame solid (white or the
  // accent colour) instead of composing the window's alpha.
  DWORD transparency = 0, size = sizeof(transparency);
  const bool effects = RegGetValueW(HKEY_CURRENT_USER, L"Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
                                    L"EnableTransparency", RRF_RT_REG_DWORD, nullptr, &transparency, &size) == ERROR_SUCCESS &&
                       transparency != 0;
  probe_detail_ = "(probe 180018, saw " + detail + "on " + std::to_string(w) + "x" + std::to_string(h) +
                  (GetForegroundWindow() == runner_ ? ", foreground" : ", not foreground") +
                  (effects ? ", transparency effects on)" : ", transparency effects off)");
  return matches >= 2;
}

void VideoWindow::Changed() { channel_->InvokeMethod("changed", nullptr); }

void VideoWindow::OnWindowMessage(UINT message) {
  if (!video_) return;
  switch (message) {
    case WM_MOVE:
    case WM_SIZE:
    case WM_WINDOWPOSCHANGED:
    case WM_DPICHANGED:
    case WM_ACTIVATE:
    case WM_ACTIVATEAPP:
    case WM_SHOWWINDOW:
      PositionWindow();
      break;
    case WM_DISPLAYCHANGE:
      PositionWindow();
      Changed();
      return;
    default:
      return;
  }
  HMONITOR monitor = MonitorFromWindow(runner_, MONITOR_DEFAULTTONEAREST);
  if (monitor != monitor_) {
    monitor_ = monitor;
    Changed();
  }
}
