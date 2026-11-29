import Cocoa
import FlutterMacOS
import MediaPlayer

class MainFlutterWindow: NSWindow {
  private var mediaSession: VeyloMediaSession?
  private var veyloVideo: VeyloVideo?
  private var windowChannel: FlutterMethodChannel?

  override func awakeFromNib() {
    let flutterViewController = FlutterViewController()
    let windowFrame = self.frame
    let video = VeyloVideo(window: self, controller: flutterViewController)
    veyloVideo = video

    let container = NSViewController()
    container.view = NSView(frame: self.contentView?.bounds ?? .zero)
    container.view.wantsLayer = true
    video.view.frame = container.view.bounds
    container.view.addSubview(video.view)
    flutterViewController.backgroundColor = .clear
    container.addChild(flutterViewController)
    let flutterView = flutterViewController.view
    flutterView.frame = container.view.bounds
    flutterView.autoresizingMask = [.width, .height]
    container.view.addSubview(flutterView)
    self.backgroundColor = .black
    self.isOpaque = true
    self.contentViewController = container

    // Flutter handles pointer events in its controller. Keep it in the
    // responder chain if AppKit linked the wrapper straight to the container.
    if flutterView.nextResponder === container.view {
      flutterViewController.nextResponder = container.view
      flutterView.nextResponder = flutterViewController
    }
    // Flutter exposes its wrapper view here. Its rendering view is a child
    // whose AppKit isOpaque override remains true even with a clear background.
    let renderView = flutterView.subviews.first
    flutterView.layer?.isOpaque = false
    renderView?.layer?.isOpaque = false
    self.initialFirstResponder = renderView
    self.setFrame(windowFrame, display: true)

    RegisterGeneratedPlugins(registry: flutterViewController)
    mediaSession = VeyloMediaSession(messenger: flutterViewController.engine.binaryMessenger)
    // "veylo/window": the player's fullscreen (F, double-click, the button), as macOS's own.
    let windowChannel = FlutterMethodChannel(
      name: "veylo/window", binaryMessenger: flutterViewController.engine.binaryMessenger)
    windowChannel.setMethodCallHandler { [weak self] call, result in
      guard let self = self else { result(FlutterMethodNotImplemented); return }
      let isFullscreen = self.styleMask.contains(.fullScreen)
      switch call.method {
      case "setFullscreen":
        let enable = call.arguments as? Bool ?? false
        if enable != isFullscreen { self.toggleFullScreen(nil) }
        result(enable)
      case "isFullscreen":
        result(isFullscreen)
      default:
        result(FlutterMethodNotImplemented)
      }
    }
    self.windowChannel = windowChannel
    (NSApp.delegate as? AppDelegate)?.attachLinks(flutterViewController)

    super.awakeFromNib()
  }
}

private final class VeyloMediaSession {
  private let channel: FlutterMethodChannel
  private let nowPlaying = MPNowPlayingInfoCenter.default()
  private let remote = MPRemoteCommandCenter.shared()
  private var targets: [(MPRemoteCommand, Any)] = []
  private var owner: Int?
  private var title = ""
  private var subtitle = ""

  init(messenger: FlutterBinaryMessenger) {
    channel = FlutterMethodChannel(name: "veylo/media", binaryMessenger: messenger)
    channel.setMethodCallHandler { [weak self] call, result in
      guard let self = self else {
        result(FlutterMethodNotImplemented)
        return
      }
      self.handle(call, result: result)
    }
  }

  deinit {
    channel.setMethodCallHandler(nil)
    stop()
  }

  private func handle(_ call: FlutterMethodCall, result: FlutterResult) {
    guard let args = call.arguments as? [String: Any],
          let token = (args["token"] as? NSNumber)?.intValue else {
      result(FlutterError(code: "invalid_arguments", message: "A media session token is required.", details: nil))
      return
    }

    switch call.method {
    case "start":
      stop()
      owner = token
      title = args["title"] as? String ?? ""
      subtitle = args["subtitle"] as? String ?? ""
      startCommands(hasNext: args["hasNext"] as? Bool == true, hasPrev: args["hasPrev"] as? Bool == true)
      publish(playing: false, position: 0, duration: 0, speed: 1)
    case "update":
      if owner == token {
        publish(
          playing: args["playing"] as? Bool == true,
          position: (args["positionMs"] as? NSNumber)?.doubleValue ?? 0,
          duration: (args["durationMs"] as? NSNumber)?.doubleValue ?? 0,
          speed: (args["speed"] as? NSNumber)?.doubleValue ?? 1
        )
      }
    case "stop":
      if owner == token { stop() }
    case "frameRate":
      break
    default:
      result(FlutterMethodNotImplemented)
      return
    }
    result(nil)
  }

  private func publish(playing: Bool, position: Double, duration: Double, speed: Double) {
    var info: [String: Any] = [
      MPMediaItemPropertyTitle: title,
      MPMediaItemPropertyArtist: subtitle,
      MPNowPlayingInfoPropertyElapsedPlaybackTime: position / 1000,
      MPNowPlayingInfoPropertyPlaybackRate: playing ? speed : 0.0,
      MPNowPlayingInfoPropertyDefaultPlaybackRate: 1.0,
    ]
    if duration > 0 { info[MPMediaItemPropertyPlaybackDuration] = duration / 1000 }
    nowPlaying.nowPlayingInfo = info
    nowPlaying.playbackState = playing ? .playing : .paused
  }

  private func bind(_ command: MPRemoteCommand, _ name: String) {
    bind(command) { _ in name }
  }

  private func bind(_ command: MPRemoteCommand, format: @escaping (MPRemoteCommandEvent) -> String?) {
    let token = owner
    command.isEnabled = true
    let target = command.addTarget { [weak self] event in
      guard let name = format(event) else { return .commandFailed }
      DispatchQueue.main.async { [weak self] in
        guard let self = self, let token = token, self.owner == token else { return }
        self.channel.invokeMethod("command", arguments: ["token": token, "command": name])
      }
      return .success
    }
    targets.append((command, target))
  }

  private func startCommands(hasNext: Bool, hasPrev: Bool) {
    bind(remote.playCommand, "play")
    bind(remote.pauseCommand, "pause")
    bind(remote.togglePlayPauseCommand, "toggle")
    bind(remote.stopCommand, "stop")
    remote.nextTrackCommand.isEnabled = hasNext
    remote.previousTrackCommand.isEnabled = hasPrev
    if hasNext { bind(remote.nextTrackCommand, "next") }
    if hasPrev { bind(remote.previousTrackCommand, "prev") }
    remote.skipForwardCommand.preferredIntervals = [10]
    remote.skipBackwardCommand.preferredIntervals = [10]
    bind(remote.skipForwardCommand, "seek_fwd")
    bind(remote.skipBackwardCommand, "seek_back")
    bind(remote.changePlaybackPositionCommand) { event in
      guard let seek = event as? MPChangePlaybackPositionCommandEvent,
            let milliseconds = Int(exactly: (seek.positionTime * 1000).rounded()) else { return nil }
      return "seek:\(max(0, milliseconds))"
    }
  }

  private func stop() {
    guard owner != nil else { return }
    owner = nil
    for (command, target) in targets {
      command.removeTarget(target)
      command.isEnabled = false
    }
    targets.removeAll()
    nowPlaying.playbackState = .stopped
    nowPlaying.nowPlayingInfo = nil
  }
}
