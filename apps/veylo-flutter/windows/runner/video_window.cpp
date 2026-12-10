#include "video_window.h"

#include <d3d11.h>
#include <dwmapi.h>
#include <dxgi1_6.h>
#include <flutter/standard_method_codec.h>
#include <flutter_windows.h>
#include <wrl/client.h>

#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <functional>
#include <limits>
#include <mutex>
#include <utility>
#include <variant>
#include <vector>

namespace {

using flutter::EncodableMap;
using flutter::EncodableValue;
using Microsoft::WRL::ComPtr;

constexpr wchar_t kWindowClass[] = L"VeyloVideo";
constexpr char kPath[] = "windows-window";
constexpr char kRustWindowPath[] = "windows-window-rust";
constexpr char kRustTexturePath[] = "windows-gpu-texture-rust";
// GWLP_USERDATA of the video window while the Rust presenter's swap chain owns its pixels: no
// GDI erase (a COLORREF never has the top byte set).
constexpr LONG_PTR kRustOwned = -1;
// The Rust presenter's detach: short waits, handling messages sent to this thread in between
// (its swap chain's window belongs to this thread), at most kDetachSteps * kDetachStepMs.
constexpr uint32_t kDetachStepMs = 50;
constexpr int kDetachSteps = 40;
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

double AsDouble(const EncodableValue* value) {
  if (!value) return 0.0;
  if (auto v = std::get_if<double>(value)) return *v;
  if (auto v = std::get_if<int32_t>(value)) return static_cast<double>(*v);
  if (auto v = std::get_if<int64_t>(value)) return static_cast<double>(*v);
  return 0.0;
}

std::string AsString(const EncodableValue* value) {
  if (!value) return {};
  if (auto v = std::get_if<std::string>(value)) return *v;
  return {};
}

int32_t ClampToInt32(int64_t value) {
  return static_cast<int32_t>(std::clamp<int64_t>(value, 0, std::numeric_limits<int32_t>::max()));
}

EncodableValue AttachResult(bool ok, const char* error = nullptr, const char* path = kPath) {
  EncodableMap map{{EncodableValue("ok"), EncodableValue(ok)},
                   {EncodableValue("path"), EncodableValue(path)}};
  if (error) map[EncodableValue("error")] = EncodableValue(error);
  return EncodableValue(map);
}

// The Rust presenter's transfer codes as the Dart side names them.
const char* TransferName(int32_t transfer) {
  switch (transfer) {
    case 1:
      return "pq";
    case 2:
      return "hlg";
    default:
      return "bt.1886";
  }
}

bool ValidPresenter(const VeyloRustWinPresenter* p) {
  return p && p->version >= 1 && p->attach_window && p->attach_texture && p->set_texture_wakeup &&
         p->texture_frame && p->set_size && p->set_fit && p->set_color && p->display_changed &&
         p->refresh && p->detach;
}

// VEYLO_WIN_FORCE_TEXTURE=1 skips the see-through window (developer aid, and CI's texture test).
bool ForceTexture() {
  wchar_t value[8] = {};
  const DWORD n = GetEnvironmentVariableW(L"VEYLO_WIN_FORCE_TEXTURE", value, 8);
  return n == 1 && value[0] == L'1';
}

// Stops the Rust presenter. It may need this thread meanwhile (DXGI sends messages to the swap
// chain's window, which this thread owns), so sent messages are handled between short waits.
// Returns true once the presenter has stopped and let go of any window or texture.
bool DetachPresenter(const VeyloRustWinPresenter* presenter) {
  for (int step = 0; step < kDetachSteps; ++step) {
    if (presenter->detach(kDetachStepMs) >= 0) return true;
    MSG msg;
    PeekMessageW(&msg, nullptr, 0, 0, PM_NOREMOVE | PM_QS_SENDMESSAGE);
  }
  return false;
}

// flutter::TextureRegistrar over the engine's C texture registrar (the wrapper's own
// implementation isn't part of the runner's include path).
class EngineTextureRegistrar : public flutter::TextureRegistrar {
 public:
  explicit EngineTextureRegistrar(FlutterDesktopTextureRegistrarRef ref) : ref_(ref) {}

  int64_t RegisterTexture(flutter::TextureVariant* texture) override {
    auto* gpu = std::get_if<flutter::GpuSurfaceTexture>(texture);
    if (!gpu) return -1;  // only GPU surfaces are registered here
    FlutterDesktopTextureInfo info = {};
    info.type = kFlutterDesktopGpuSurfaceTexture;
    info.gpu_surface_config.struct_size = sizeof(FlutterDesktopGpuSurfaceTextureConfig);
    info.gpu_surface_config.type = gpu->surface_type();
    info.gpu_surface_config.user_data = gpu;
    info.gpu_surface_config.callback = [](size_t width, size_t height,
                                          void* user_data) -> const FlutterDesktopGpuSurfaceDescriptor* {
      return static_cast<flutter::GpuSurfaceTexture*>(user_data)->ObtainDescriptor(width, height);
    };
    return FlutterDesktopTextureRegistrarRegisterExternalTexture(ref_, &info);
  }

  bool MarkTextureFrameAvailable(int64_t texture_id) override {
    return FlutterDesktopTextureRegistrarMarkExternalTextureFrameAvailable(ref_, texture_id);
  }

  void UnregisterTexture(int64_t texture_id, std::function<void()> callback) override {
    if (!callback) {
      FlutterDesktopTextureRegistrarUnregisterExternalTexture(ref_, texture_id, nullptr, nullptr);
      return;
    }
    auto* captured = new std::function<void()>(std::move(callback));
    FlutterDesktopTextureRegistrarUnregisterExternalTexture(
        ref_, texture_id,
        [](void* user_data) {
          auto* done = static_cast<std::function<void()>*>(user_data);
          (*done)();
          delete done;
        },
        captured);
  }

  bool UnregisterTexture(int64_t texture_id) override {
    UnregisterTexture(texture_id, nullptr);
    return true;
  }

 private:
  FlutterDesktopTextureRegistrarRef ref_;
};

// What Windows says about the monitor showing the runner: "Use HDR" is on when the output's
// colour space is PQ/BT.2020; its peak luminance comes with it (apps/veylo-dx/src/display.rs).
struct Output {
  bool found = false;
  bool hdr = false;
  int peak_nits = 0;
};

// The DXGI factory the platform thread reads outputs through: made once and again only when it
// went stale (IsCurrent() turns false once an adapter, a display or its HDR mode changed), not on
// every "screen" / "refresh" call. Platform thread only; never destroyed, so nothing is released
// during static destruction at exit.
IDXGIFactory1* CurrentFactory() {
  static auto* cached = new ComPtr<IDXGIFactory1>();
  if (*cached && (*cached)->IsCurrent()) return cached->Get();
  if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(cached->ReleaseAndGetAddressOf())))) {
    cached->Reset();
    return nullptr;
  }
  return cached->Get();
}

Output ReadOutput(HMONITOR monitor) {
  Output out;
  IDXGIFactory1* factory = monitor ? CurrentFactory() : nullptr;
  if (!factory) return out;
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
  IDXGIFactory1* factory = monitor ? CurrentFactory() : nullptr;
  if (!factory) return false;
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
      const LONG_PTR data = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
      if (data == kRustOwned) return 1;  // the Rust presenter's swap chain paints
      RECT rect;
      GetClientRect(hwnd, &rect);
      auto colour = static_cast<COLORREF>(data);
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

// The Rust presenter's Flutter texture. Shared with the engine: the descriptor callback (raster
// thread) and the unregistration callback keep it alive until Flutter lets go of the texture.
struct VideoWindow::RustTexture {
  std::mutex mutex;
  // Null once detached: the descriptor callback then has nothing to show.
  const VeyloRustWinPresenter* presenter = nullptr;
  flutter::TextureRegistrar* registrar = nullptr;
  std::atomic<int64_t> id{-1};
  FlutterDesktopGpuSurfaceDescriptor descriptor = {};
  bool has_frame = false;
  std::unique_ptr<flutter::TextureVariant> variant;

  // Raster thread: the presenter's latest shared texture for a width x height texture.
  const FlutterDesktopGpuSurfaceDescriptor* Obtain(size_t width, size_t height) {
    std::lock_guard<std::mutex> lock(mutex);
    if (!presenter) return nullptr;
    VeyloWinSharedTex frame = {};
    frame.size = sizeof(frame);
    const int32_t rc = presenter->texture_frame(ClampToInt32(static_cast<int64_t>(width)),
                                                ClampToInt32(static_cast<int64_t>(height)), &frame);
    if (rc >= 0 && frame.shared_handle && frame.width > 0 && frame.height > 0) {
      descriptor.struct_size = sizeof(descriptor);
      descriptor.handle = frame.shared_handle;
      descriptor.width = static_cast<size_t>(frame.width);
      descriptor.height = static_cast<size_t>(frame.height);
      descriptor.visible_width =
          static_cast<size_t>(frame.visible_w > 0 ? std::min(frame.visible_w, frame.width) : frame.width);
      descriptor.visible_height =
          static_cast<size_t>(frame.visible_h > 0 ? std::min(frame.visible_h, frame.height) : frame.height);
      descriptor.format = kFlutterDesktopPixelFormatBGRA8888;
      descriptor.release_callback = nullptr;
      descriptor.release_context = nullptr;
      has_frame = true;
    }
    // Without a new frame Flutter keeps showing the last one.
    return has_frame ? &descriptor : nullptr;
  }

  // Any thread: the presenter has a new frame.
  static void Wake(void* user) {
    auto* self = static_cast<RustTexture*>(user);
    const int64_t texture_id = self->id.load();
    if (texture_id >= 0 && self->registrar) self->registrar->MarkTextureFrameAvailable(texture_id);
  }
};

VideoWindow::VideoWindow(HWND runner, flutter::BinaryMessenger* messenger,
                         FlutterDesktopTextureRegistrarRef textures, uint64_t adapter_luid)
    : runner_(runner), adapter_luid_(adapter_luid) {
  if (textures) texture_registrar_ = std::make_unique<EngineTextureRegistrar>(textures);
  channel_ = std::make_unique<flutter::MethodChannel<EncodableValue>>(
      messenger, "veylo/video", &flutter::StandardMethodCodec::GetInstance());
  channel_->SetMethodCallHandler([this](const auto& call, auto result) {
    const std::string& method = call.method_name();
    if (method == "screen") {
      result->Success(Screen());
    } else if (method == "attach") {
      result->Success(Attach(call.arguments()));
    } else if (method == "attachRust") {
      result->Success(AttachRust(call.arguments()));
    } else if (method == "refresh") {
      if (rust_) {
        result->Success(RefreshRust());
      } else if (!mpv_) {
        result->Error("not_attached", "The Windows video window isn't attached.");
      } else {
        result->Success(Refresh());
      }
    } else if (method == "setFit") {
      fit_ = static_cast<int32_t>(std::clamp<int64_t>(AsInt(call.arguments()), 0, 2));
      if (rust_) rust_->set_fit(fit_);
      result->Success(EncodableValue(rust_ != nullptr));
    } else if (method == "setSize") {
      bool ok = false;
      if (const auto* map = call.arguments() ? std::get_if<EncodableMap>(call.arguments()) : nullptr) {
        const int32_t w = ClampToInt32(AsInt(Find(*map, "width")));
        const int32_t h = ClampToInt32(AsInt(Find(*map, "height")));
        if (rust_ && !rust_window_ && w > 0 && h > 0) {
          rust_->set_size(w, h);
          ok = true;
        }
      }
      result->Success(EncodableValue(ok));
    } else if (method == "setRustColor") {
      if (rust_) {
        result->Success(SetRustColor(call.arguments()));
      } else {
        result->Success(EncodableValue(false));
      }
    } else if (method == "setRect") {
      result->Success(EncodableValue(SetRect(call.arguments())));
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

// The Rust player's presenter: in the see-through window when this machine composes it
// (HDR10 there when allowed), else in a shared texture Flutter draws.
EncodableValue VideoWindow::AttachRust(const EncodableValue* arguments) {
  Detach();
  int64_t hooks = 0;
  bool hdr_output = true;
  if (arguments) {
    if (auto map = std::get_if<EncodableMap>(arguments)) {
      hooks = AsInt(Find(*map, "hooks"));
      hdr_output = AsBool(Find(*map, "hdrOutput"), true);
    } else {
      hooks = AsInt(arguments);
    }
  }
  const auto* presenter =
      reinterpret_cast<const VeyloRustWinPresenter*>(static_cast<uintptr_t>(hooks));
  if (!ValidPresenter(presenter)) {
    return AttachResult(false, "The Rust player's Windows presenter is missing.", kRustWindowPath);
  }
  std::string window_error;
  BOOL composition = FALSE;
  if (ForceTexture()) {
    window_error = "VEYLO_WIN_FORCE_TEXTURE=1.";
  } else if (FAILED(DwmIsCompositionEnabled(&composition)) || !composition) {
    window_error = "Desktop composition is off.";
  } else if (transparent_.has_value() && !*transparent_) {
    window_error = "The window isn't transparent on this machine. " + probe_detail_;
  } else if (!CreateVideoWindow()) {
    window_error = "Couldn't create the video window.";
  } else {
    ExtendFrame(true);
    PositionWindow();
    if (!transparent_.has_value()) transparent_ = ProbeTransparency();
    if (*transparent_) {
      // Black until the first frame, then the presenter's swap chain owns the window's pixels
      // (no GDI erase).
      SetWindowLongPtrW(video_, GWLP_USERDATA, static_cast<LONG_PTR>(RGB(0, 0, 0)));
      InvalidateRect(video_, nullptr, TRUE);
      UpdateWindow(video_);
      SetWindowLongPtrW(video_, GWLP_USERDATA, kRustOwned);
      rust_window_ = true;
      PositionWindow();
      const int32_t rc = presenter->attach_window(video_, adapter_luid_, hdr_output ? 1u : 0u);
      if (rc >= 0) {
        // The attach joined any presenter thread an earlier detach left running: the window it
        // drew into can go now.
        if (rust_detach_pending_) FinishPendingDetach();
        rust_ = presenter;
        rust_->set_fit(fit_);
        UpdateRustSize();
        monitor_ = MonitorFromWindow(runner_, MONITOR_DEFAULTTONEAREST);
        return AttachResult(true, nullptr, kRustWindowPath);
      }
      rust_window_ = false;
      window_error = "The Rust presenter couldn't draw into the window (" + std::to_string(rc) + ").";
    } else {
      window_error = "The window isn't transparent on this machine. " + probe_detail_;
    }
    DestroyVideoWindow();
    ExtendFrame(false);
  }
  return AttachRustTexture(presenter, window_error);
}

EncodableValue VideoWindow::AttachRustTexture(const VeyloRustWinPresenter* presenter,
                                              const std::string& window_error) {
  auto fail = [&window_error](const std::string& why) {
    const std::string error = window_error.empty() ? why : why + " Window: " + window_error;
    return AttachResult(false, error.c_str(), kRustTexturePath);
  };
  if (!texture_registrar_) return fail("Flutter's texture registrar isn't available.");
  const int32_t rc = presenter->attach_texture(adapter_luid_);
  if (rc < 0) return fail("The Rust presenter couldn't draw into a texture (" + std::to_string(rc) + ").");
  // As in the window mode: an earlier presenter thread is gone once an attach succeeded.
  if (rust_detach_pending_) FinishPendingDetach();
  auto texture = std::make_shared<RustTexture>();
  texture->presenter = presenter;
  texture->registrar = texture_registrar_.get();
  RustTexture* state = texture.get();
  texture->variant = std::make_unique<flutter::TextureVariant>(flutter::GpuSurfaceTexture(
      kFlutterDesktopGpuSurfaceTypeDxgiSharedHandle,
      [state](size_t width, size_t height) { return state->Obtain(width, height); }));
  const int64_t texture_id = texture_registrar_->RegisterTexture(texture->variant.get());
  if (texture_id < 0) {
    {
      std::lock_guard<std::mutex> lock(texture->mutex);
      texture->presenter = nullptr;
    }
    DetachPresenter(presenter);
    return fail("Flutter refused the video texture.");
  }
  texture->id.store(texture_id);
  presenter->set_texture_wakeup(&RustTexture::Wake, state);
  presenter->set_fit(fit_);
  rust_ = presenter;
  rust_window_ = false;
  rust_texture_ = std::move(texture);
  monitor_ = MonitorFromWindow(runner_, MONITOR_DEFAULTTONEAREST);
  EncodableMap map{{EncodableValue("ok"), EncodableValue(true)},
                   {EncodableValue("path"), EncodableValue(kRustTexturePath)},
                   {EncodableValue("textureId"), EncodableValue(texture_id)}};
  if (!window_error.empty()) map[EncodableValue("windowError")] = EncodableValue(window_error);
  return EncodableValue(map);
}

EncodableValue VideoWindow::RefreshRust() {
  VeyloWinPicture picture = {};
  picture.size = sizeof(picture);
  rust_->refresh(&picture);
  return EncodableValue(EncodableMap{
      {EncodableValue("hdr"), EncodableValue(picture.hdr != 0)},
      {EncodableValue("transfer"), EncodableValue(TransferName(picture.transfer))},
      {EncodableValue("peakNits"), EncodableValue(picture.peak_nits)},
      {EncodableValue("framesPresented"), EncodableValue(picture.frames_presented)},
  });
}

EncodableValue VideoWindow::SetRustColor(const EncodableValue* arguments) {
  VeyloWinColorReq request = {};
  request.size = sizeof(request);
  if (const auto* map = arguments ? std::get_if<EncodableMap>(arguments) : nullptr) {
    const std::string transfer = AsString(Find(*map, "transfer"));
    const std::string gamut = AsString(Find(*map, "gamut"));
    request.hdr = AsBool(Find(*map, "hdr"), false) ? 1 : 0;
    request.transfer = transfer == "pq" ? 1 : transfer == "hlg" ? 2 : 0;
    request.gamut = gamut == "bt709" ? 1 : gamut == "p3" ? 2 : 0;
  }
  VeyloWinColorRes response = {};
  response.size = sizeof(response);
  rust_->set_color(&request, &response);
  return EncodableValue(EncodableMap{
      {EncodableValue("hdrActive"), EncodableValue(response.hdr_active != 0)},
      {EncodableValue("p3Active"), EncodableValue(response.p3_active != 0)},
      {EncodableValue("wideGamut"), EncodableValue(response.wide_gamut != 0)},
      {EncodableValue("transfer"), EncodableValue(TransferName(response.transfer))},
  });
}

// The picture's area in logical pixels of the runner's client area (null: all of it). The
// see-through window follows it; the texture mode's size comes from "setSize".
bool VideoWindow::SetRect(const EncodableValue* arguments) {
  rect_.reset();
  if (const auto* map = arguments ? std::get_if<EncodableMap>(arguments) : nullptr) {
    const double w = AsDouble(Find(*map, "w"));
    const double h = AsDouble(Find(*map, "h"));
    if (w > 0.0 && h > 0.0) rect_ = LogicalRect{AsDouble(Find(*map, "x")), AsDouble(Find(*map, "y")), w, h};
  }
  if (!rust_) return false;
  if (rust_window_) {
    PositionWindow();
    UpdateRustSize();
  }
  return true;
}

// The see-through window's size in physical pixels, for the presenter's swap chain.
void VideoWindow::UpdateRustSize() {
  if (!rust_ || !rust_window_ || !video_) return;
  RECT rect;
  if (!GetClientRect(video_, &rect)) return;
  const int32_t w = static_cast<int32_t>(rect.right - rect.left);
  const int32_t h = static_cast<int32_t>(rect.bottom - rect.top);
  if (w > 0 && h > 0) rust_->set_size(w, h);
}

// Retries a window-mode detach that timed out earlier. True once no presenter thread can present
// into a window of ours any more.
bool VideoWindow::RetryPendingDetach() {
  if (!rust_detach_pending_) return true;
  if (pending_presenter_ && !DetachPresenter(pending_presenter_)) return false;
  FinishPendingDetach();
  return true;
}

// The presenter let go of the window its timed-out detach kept alive (a later detach finished, or
// an attach joined its thread): destroy that window, unless it is the current one again.
void VideoWindow::FinishPendingDetach() {
  HWND window = pending_window_;
  rust_detach_pending_ = false;
  pending_presenter_ = nullptr;
  pending_window_ = nullptr;
  if (window && window != video_) DestroyWindow(window);
}

// Stops the Rust presenter. False while its thread may still present into the video window (the
// window is then kept, hidden, until RetryPendingDetach or a later attach finds the thread gone).
bool VideoWindow::DetachRust() {
  if (!rust_) return RetryPendingDetach();
  const VeyloRustWinPresenter* presenter = rust_;
  const bool had_window = rust_window_;
  rust_ = nullptr;
  std::shared_ptr<RustTexture> texture = std::move(rust_texture_);
  if (texture) {
    presenter->set_texture_wakeup(nullptr, nullptr);
    std::lock_guard<std::mutex> lock(texture->mutex);
    texture->presenter = nullptr;
  }
  const bool stopped = DetachPresenter(presenter);
  if (texture) {
    const int64_t texture_id = texture->id.exchange(-1);
    if (texture_id >= 0 && texture_registrar_) {
      // The texture's state lives until the engine has let go of it.
      texture_registrar_->UnregisterTexture(texture_id, [texture]() {});
    }
  }
  rust_window_ = false;
  if (!stopped && had_window && video_) {
    // Keep the HWND alive while the presenter thread still holds its swap chain; just hide it.
    // Every later Attach / AttachRust / Detach / DestroyVideoWindow sees the pending detach and
    // leaves this window alone until the thread is known to be gone.
    rust_detach_pending_ = true;
    pending_presenter_ = presenter;
    pending_window_ = video_;
    ShowWindow(video_, SW_HIDE);
    return false;
  }
  return true;
}

void VideoWindow::Detach() {
  DetachRust();
  if (mpv_) {
    // mpv lets go of the window (and its swapchain) before the window goes away.
    mpv_->Set("vo", "null");
    mpv_->SetInt("wid", 0);
    mpv_->Set("target-peak", "auto");
    mpv_.reset();
  }
  // Destroys the window, or (a stopping presenter still draws into it) only hides it and lets go
  // of it, so the next attach makes a fresh one instead of sharing a swap chain's window.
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
  HWND window = video_;
  video_ = nullptr;
  if (rust_detach_pending_ && window == pending_window_) {
    // A presenter thread that hasn't stopped yet still presents into it: hidden now, destroyed
    // by FinishPendingDetach once that thread is gone (left to process exit otherwise).
    ShowWindow(window, SW_HIDE);
    return;
  }
  DestroyWindow(window);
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
  RECT area = client;
  if (rust_window_ && rect_) {
    // The Rust picture's area ("setRect"), logical pixels at the runner's DPI.
    const double scale = static_cast<double>(FlutterDesktopGetDpiForHWND(runner_)) / 96.0;
    // Each edge is rounded from its own logical position (not the left edge plus a rounded
    // width), as Flutter rounds the picture's edges: at fractional scales a rounded width could
    // end a pixel short of (or past) Flutter's right / bottom edge and leave a 1 px seam.
    const LONG left = client.left + static_cast<LONG>(std::lround(rect_->x * scale));
    const LONG top = client.top + static_cast<LONG>(std::lround(rect_->y * scale));
    const LONG right = client.left + static_cast<LONG>(std::lround((rect_->x + rect_->w) * scale));
    const LONG bottom = client.top + static_cast<LONG>(std::lround((rect_->y + rect_->h) * scale));
    area.left = std::max(left, client.left);
    area.top = std::max(top, client.top);
    area.right = std::min(right, client.right);
    area.bottom = std::min(bottom, client.bottom);
    if (area.right <= area.left || area.bottom <= area.top) {
      ShowWindow(video_, SW_HIDE);
      return;
    }
  }
  POINT origin{area.left, area.top};
  ClientToScreen(runner_, &origin);
  // Directly below the runner in z-order, over its client area (or the picture's part of it).
  SetWindowPos(video_, runner_, origin.x, origin.y, area.right - area.left,
               area.bottom - area.top, SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW);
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
  if (rust_ && !rust_window_) {
    // The texture mode follows the Flutter view; only the display matters here.
    if (message == WM_DISPLAYCHANGE) {
      rust_->display_changed();
      Changed();
      return;
    }
    if (message != WM_MOVE && message != WM_WINDOWPOSCHANGED && message != WM_DPICHANGED) return;
    HMONITOR monitor = MonitorFromWindow(runner_, MONITOR_DEFAULTTONEAREST);
    if (monitor != monitor_) {
      monitor_ = monitor;
      rust_->display_changed();
      Changed();
    }
    return;
  }
  if (!video_) return;
  switch (message) {
    case WM_DPICHANGED: {
      // The same logical picture rect at the new scale. The runner has applied the suggested
      // window rect by now; while its client area is still empty (mid-transition) the WM_SIZE
      // that follows positions the window instead.
      RECT client{};
      if (GetClientRect(runner_, &client) && client.right > client.left && client.bottom > client.top) {
        PositionWindow();
        UpdateRustSize();
      }
      break;
    }
    case WM_MOVE:
    case WM_SIZE:
    case WM_WINDOWPOSCHANGED:
    case WM_ACTIVATE:
    case WM_ACTIVATEAPP:
    case WM_SHOWWINDOW:
      PositionWindow();
      UpdateRustSize();
      break;
    case WM_DISPLAYCHANGE:
      PositionWindow();
      if (rust_) {
        UpdateRustSize();
        rust_->display_changed();
      }
      Changed();
      return;
    default:
      return;
  }
  HMONITOR monitor = MonitorFromWindow(runner_, MONITOR_DEFAULTTONEAREST);
  if (monitor != monitor_) {
    monitor_ = monitor;
    if (rust_) rust_->display_changed();
    Changed();
  }
}
