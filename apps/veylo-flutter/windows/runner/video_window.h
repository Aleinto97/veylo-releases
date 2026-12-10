#ifndef RUNNER_VIDEO_WINDOW_H_
#define RUNNER_VIDEO_WINDOW_H_

#include <flutter/binary_messenger.h>
#include <flutter/encodable_value.h>
#include <flutter/method_channel.h>
#include <flutter/texture_registrar.h>
#include <flutter_texture_registrar.h>
#include <windows.h>

#include <cstddef>
#include <cstdint>
#include <memory>
#include <optional>
#include <string>

// The native Rust player's Windows presenter (`veylo_rust_player_win_presenter` in
// apps/veylo-flutter/rust/src/rust_player.rs). Dart hands its address to "attachRust". Every
// struct starts with its own size; `transfer` is 0 SDR, 1 PQ, 2 HLG; `gamut` 0 auto, 1 BT.709,
// 2 Display P3. Calls returning int32_t fail with a negative value.
extern "C" {
struct VeyloWinSharedTex {
  uint32_t size;
  void* shared_handle;  // DXGI shared handle of a BGRA8 texture (D3D11_RESOURCE_MISC_SHARED)
  int32_t width;
  int32_t height;
  int32_t visible_w;
  int32_t visible_h;
};
struct VeyloWinColorReq {
  uint32_t size;
  int32_t hdr;       // 0 or 1
  int32_t transfer;  // 0 = sdr, 1 = pq, 2 = hlg
  int32_t gamut;     // 0 = auto, 1 = bt709, 2 = p3
};
struct VeyloWinColorRes {
  uint32_t size;
  uint8_t hdr_active;
  uint8_t p3_active;
  uint8_t wide_gamut;
  uint8_t _pad;
  int32_t transfer;  // 0 = sdr, 1 = pq, 2 = hlg
};
struct VeyloWinPicture {
  uint32_t size;
  uint8_t hdr;
  uint8_t _pad[3];
  int32_t transfer;  // 0 = sdr, 1 = pq, 2 = hlg
  int32_t peak_nits;
  int64_t frames_presented;
};
struct VeyloRustWinPresenter {
  uint32_t version;  // 1
  // Draw into `hwnd` (a top-level window of this process) on the adapter with
  // `adapter_luid` (HighPart << 32 | LowPart; 0 = default). flags bit 0: HDR output allowed.
  int32_t (*attach_window)(void* hwnd, uint64_t adapter_luid, uint32_t flags);
  // Draw into a shared texture Flutter samples instead.
  int32_t (*attach_texture)(uint64_t adapter_luid);
  // `cb(user)` from any thread when a new texture frame is ready; (nullptr, nullptr) stops it.
  void (*set_texture_wakeup)(void (*cb)(void*), void* user);
  // The latest texture frame for a `w` x `h` (physical px) Flutter texture (raster thread).
  int32_t (*texture_frame)(int32_t w, int32_t h, VeyloWinSharedTex* out);
  void (*set_size)(int32_t w, int32_t h);
  void (*set_fit)(int32_t fit);  // 0 contain, 1 cover, 2 fill
  void (*set_color)(const VeyloWinColorReq* req, VeyloWinColorRes* res);
  void (*display_changed)(void);
  void (*refresh)(VeyloWinPicture* out);
  // Stops drawing and lets go of the window / texture; negative while still busy after
  // `timeout_ms` (call again).
  int32_t (*detach)(uint32_t timeout_ms);
};
}  // extern "C"

static_assert(sizeof(void*) == 8, "the presenter ABI is 64-bit only");
static_assert(sizeof(VeyloWinSharedTex) == 32, "VeyloWinSharedTex layout");
static_assert(offsetof(VeyloWinSharedTex, shared_handle) == 8, "VeyloWinSharedTex layout");
static_assert(offsetof(VeyloWinSharedTex, width) == 16, "VeyloWinSharedTex layout");
static_assert(offsetof(VeyloWinSharedTex, visible_h) == 28, "VeyloWinSharedTex layout");
static_assert(sizeof(VeyloWinColorReq) == 16, "VeyloWinColorReq layout");
static_assert(offsetof(VeyloWinColorReq, gamut) == 12, "VeyloWinColorReq layout");
static_assert(sizeof(VeyloWinColorRes) == 12, "VeyloWinColorRes layout");
static_assert(offsetof(VeyloWinColorRes, hdr_active) == 4, "VeyloWinColorRes layout");
static_assert(offsetof(VeyloWinColorRes, transfer) == 8, "VeyloWinColorRes layout");
static_assert(sizeof(VeyloWinPicture) == 24, "VeyloWinPicture layout");
static_assert(offsetof(VeyloWinPicture, hdr) == 4, "VeyloWinPicture layout");
static_assert(offsetof(VeyloWinPicture, transfer) == 8, "VeyloWinPicture layout");
static_assert(offsetof(VeyloWinPicture, peak_nits) == 12, "VeyloWinPicture layout");
static_assert(offsetof(VeyloWinPicture, frames_presented) == 16, "VeyloWinPicture layout");
static_assert(offsetof(VeyloRustWinPresenter, attach_window) == 8, "VeyloRustWinPresenter layout");
static_assert(offsetof(VeyloRustWinPresenter, texture_frame) == 32, "VeyloRustWinPresenter layout");
static_assert(offsetof(VeyloRustWinPresenter, detach) == 80, "VeyloRustWinPresenter layout");
static_assert(sizeof(VeyloRustWinPresenter) == 88, "VeyloRustWinPresenter layout");

// The HDR picture paths on Windows (channel "veylo/video").
//
// Flutter draws through ANGLE into a bitblt swapchain on its child window and clears to
// transparent, so a sibling child window can't show through it. What can: the runner's
// top-level window with DWM blur-behind on an empty region composes its client pixels with their
// alpha (no blur, no frame colour), so a separate top-level window
// kept directly behind it shows wherever the player paints alpha 0.
//
// * mpv ("attach", "windows-window"): mpv renders into that window with vo=gpu-next on
//   Direct3D 11 and asks Windows for an HDR10 swapchain when the video and the screen are HDR
//   (target-colorspace-hint); otherwise it tone-maps to SDR.
// * The Rust player ("attachRust"): its Direct3D 11 presenter draws into that window
//   ("windows-window-rust", HDR10 when allowed), or, where the window isn't see-through (or
//   VEYLO_WIN_FORCE_TEXTURE=1), into a shared texture Flutter shows as a GPU surface texture
//   ("windows-gpu-texture-rust").
//
// A one-time probe checks that the runner really is see-through on this machine; if not, the
// mpv attach fails and the app uses media_kit's texture path.
class VideoWindow {
 public:
  // `textures` is the engine's texture registrar (may be null: no texture path);
  // `adapter_luid` the DXGI adapter Flutter renders on (HighPart << 32 | LowPart, 0 unknown).
  VideoWindow(HWND runner, flutter::BinaryMessenger* messenger,
              FlutterDesktopTextureRegistrarRef textures = nullptr,
              uint64_t adapter_luid = 0);
  ~VideoWindow();

  VideoWindow(const VideoWindow&) = delete;
  VideoWindow& operator=(const VideoWindow&) = delete;

  // Called with every message the runner window handled (platform thread).
  void OnWindowMessage(UINT message);

 private:
  class Mpv;
  struct RustTexture;

  flutter::EncodableValue Screen() const;
  flutter::EncodableValue Attach(const flutter::EncodableValue* arguments);
  flutter::EncodableValue AttachRust(const flutter::EncodableValue* arguments);
  flutter::EncodableValue AttachRustTexture(const VeyloRustWinPresenter* presenter,
                                            const std::string& window_error);
  flutter::EncodableValue Refresh();
  flutter::EncodableValue RefreshRust();
  flutter::EncodableValue SetRustColor(const flutter::EncodableValue* arguments);
  bool SetRect(const flutter::EncodableValue* arguments);
  void Detach();
  bool DetachRust();
  bool RetryPendingDetach();
  void FinishPendingDetach();
  void UpdateRustSize();
  bool CreateVideoWindow();
  void DestroyVideoWindow();
  void ExtendFrame(bool extend);
  void PositionWindow();
  bool ProbeTransparency();
  void Changed();

  HWND runner_;
  HMONITOR monitor_ = nullptr;
  HWND video_ = nullptr;
  bool frame_extended_ = false;
  std::optional<bool> transparent_;
  std::string probe_detail_;  // the probe's samples, for the attach error
  std::unique_ptr<Mpv> mpv_;
  std::string peak_;
  std::unique_ptr<flutter::MethodChannel<flutter::EncodableValue>> channel_;

  // The Rust presenter while attached, in the window or the texture mode.
  const VeyloRustWinPresenter* rust_ = nullptr;
  bool rust_window_ = false;
  // A window-mode detach timed out: the presenter's thread may still present into
  // `pending_window_` through its swap chain, so that HWND is kept (hidden) and never destroyed
  // until a later detach (or a successful attach, which joins that thread) says it stopped. A new
  // attach meanwhile gets a fresh window.
  bool rust_detach_pending_ = false;
  const VeyloRustWinPresenter* pending_presenter_ = nullptr;
  HWND pending_window_ = nullptr;
  std::unique_ptr<flutter::TextureRegistrar> texture_registrar_;
  std::shared_ptr<RustTexture> rust_texture_;
  uint64_t adapter_luid_ = 0;
  int32_t fit_ = 0;
  // setRect's picture area in logical pixels of the runner's client area (none: all of it).
  struct LogicalRect {
    double x, y, w, h;
  };
  std::optional<LogicalRect> rect_;
};

#endif  // RUNNER_VIDEO_WINDOW_H_
