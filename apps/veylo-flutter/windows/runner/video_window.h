#ifndef RUNNER_VIDEO_WINDOW_H_
#define RUNNER_VIDEO_WINDOW_H_

#include <flutter/binary_messenger.h>
#include <flutter/encodable_value.h>
#include <flutter/method_channel.h>
#include <windows.h>

#include <cstdint>
#include <memory>
#include <optional>
#include <string>

// The HDR picture path on Windows ("windows-window", channel "veylo/video").
//
// Flutter draws through ANGLE into a bitblt swapchain on its child window and clears to
// transparent, so a sibling child window can't show through it. What can: the runner's
// top-level window with its frame extended into the client area (DwmExtendFrameIntoClientArea
// with -1 margins) composes its client pixels with their alpha, so a separate top-level window
// kept directly behind it shows wherever the player paints alpha 0. mpv renders into that
// window with vo=gpu-next on Direct3D 11 and asks Windows for an HDR10 swapchain when the video
// and the screen are HDR (target-colorspace-hint); otherwise it tone-maps to SDR.
//
// A one-time probe checks that the runner really is see-through on this machine; if not, attach
// fails and the app uses media_kit's texture path.
class VideoWindow {
 public:
  VideoWindow(HWND runner, flutter::BinaryMessenger* messenger);
  ~VideoWindow();

  VideoWindow(const VideoWindow&) = delete;
  VideoWindow& operator=(const VideoWindow&) = delete;

  // Called with every message the runner window handled (platform thread).
  void OnWindowMessage(UINT message);

 private:
  class Mpv;

  flutter::EncodableValue Screen() const;
  flutter::EncodableValue Attach(const flutter::EncodableValue* arguments);
  flutter::EncodableValue Refresh();
  void Detach();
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
};

#endif  // RUNNER_VIDEO_WINDOW_H_
