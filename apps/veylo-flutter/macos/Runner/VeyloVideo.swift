import Cocoa
import CoreVideo
import Darwin
import FlutterMacOS
import OpenGL
import OpenGL.GL3
import QuartzCore

// libmpv v0.42.0 render.h and render_gl.h. Pass these by address through raw pointers
// because @convention(c) cannot take a pointer to a Swift-defined struct.
private enum MPVRenderParameter: CInt {
  case invalid = 0
  case apiType = 1
  case openGLInitParams = 2
  case openGLFBO = 3
  case flipY = 4
  case depth = 5
}

private struct MPVRenderParam {
  let type: CInt
  let data: UnsafeMutableRawPointer?

  init(_ type: MPVRenderParameter, _ data: UnsafeMutableRawPointer? = nil) {
    self.type = type.rawValue
    self.data = data
  }
}

private typealias MPVGetProcAddress = @convention(c) (
  UnsafeMutableRawPointer?, UnsafePointer<CChar>
) -> UnsafeMutableRawPointer?
private typealias MPVUpdateCallback = @convention(c) (UnsafeMutableRawPointer?) -> Void

private struct MPVOpenGLInitParams {
  let getProcAddress: MPVGetProcAddress
  let context: UnsafeMutableRawPointer? = nil
}

private struct MPVOpenGLFBO {
  let fbo: CInt
  let width: CInt
  let height: CInt
  let internalFormat: CInt = 0
}

private struct MPVError: Error {
  let message: String
  init(_ message: String) { self.message = message }
}

private final class MPV {
  typealias Create = @convention(c) (
    UnsafeMutablePointer<OpaquePointer?>, OpaquePointer, UnsafeMutableRawPointer
  ) -> CInt
  typealias SetUpdateCallback = @convention(c) (
    OpaquePointer, MPVUpdateCallback?, UnsafeMutableRawPointer?
  ) -> Void
  typealias Update = @convention(c) (OpaquePointer) -> UInt64
  typealias Render = @convention(c) (OpaquePointer, UnsafeMutableRawPointer) -> CInt
  typealias RenderAction = @convention(c) (OpaquePointer) -> Void
  typealias GetProperty = @convention(c) (OpaquePointer, UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>?
  typealias SetProperty = @convention(c) (OpaquePointer, UnsafePointer<CChar>, UnsafePointer<CChar>) -> CInt
  typealias Free = @convention(c) (UnsafeMutableRawPointer) -> Void
  typealias CommandString = @convention(c) (OpaquePointer, UnsafePointer<CChar>) -> CInt

  private let library: UnsafeMutableRawPointer
  let create: Create
  let setUpdateCallback: SetUpdateCallback
  let update: Update
  let render: Render
  let reportSwap: RenderAction
  let freeRender: RenderAction
  private let getProperty: GetProperty
  private let setProperty: SetProperty
  private let free: Free
  private let commandString: CommandString?

  init() throws {
    let url = Bundle.main.bundleURL.appendingPathComponent("Contents/Frameworks/libmpv.2.dylib")
    let flags = RTLD_NOW | RTLD_LOCAL
    guard let library = dlopen(url.path, flags | RTLD_NOLOAD) ?? dlopen(url.path, flags) else {
      throw MPVError("Could not open bundled libmpv")
    }
    func symbol<T>(_ name: String, as type: T.Type) throws -> T {
      guard let address = dlsym(library, name) else {
        throw MPVError("Bundled libmpv is missing \(name)")
      }
      return unsafeBitCast(address, to: type)
    }

    do {
      create = try symbol("mpv_render_context_create", as: Create.self)
      setUpdateCallback = try symbol("mpv_render_context_set_update_callback", as: SetUpdateCallback.self)
      update = try symbol("mpv_render_context_update", as: Update.self)
      render = try symbol("mpv_render_context_render", as: Render.self)
      reportSwap = try symbol("mpv_render_context_report_swap", as: RenderAction.self)
      freeRender = try symbol("mpv_render_context_free", as: RenderAction.self)
      getProperty = try symbol("mpv_get_property_string", as: GetProperty.self)
      setProperty = try symbol("mpv_set_property_string", as: SetProperty.self)
      free = try symbol("mpv_free", as: Free.self)
      commandString = dlsym(library, "mpv_command_string").map { unsafeBitCast($0, to: CommandString.self) }
    } catch {
      dlclose(library)
      throw error
    }
    self.library = library
  }

  deinit { dlclose(library) }

  func get(_ handle: OpaquePointer, _ name: String) -> String? {
    guard let value = getProperty(handle, name) else { return nil }
    defer { free(UnsafeMutableRawPointer(value)) }
    return String(cString: value)
  }

  @discardableResult
  func command(_ handle: OpaquePointer, _ command: String) -> Bool {
    guard let commandString else { return false }
    return commandString(handle, command) >= 0
  }

  @discardableResult
  func set(_ handle: OpaquePointer, _ name: String, _ value: String) -> Bool {
    setProperty(handle, name, value) >= 0
  }
}

// Dart keeps this handle alive until detach replies. The only off-main-thread
// use is in the detach task, while the main actor waits for it.
private struct AttachedPlayer: @unchecked Sendable {
  let api: MPV
  let handle: OpaquePointer
}

// CGL reference counts can cross threads. Outside Core Animation's draw callback,
// lock the context before making it current and restore the caller's context on exit.
private final class VideoGL: @unchecked Sendable {
  let format: CGLPixelFormatObj
  let context: CGLContextObj
  let float: Bool

  init?(attributes: [CGLPixelFormatAttribute], float: Bool) {
    var format: CGLPixelFormatObj?
    var count: GLint = 0
    guard CGLChoosePixelFormat(attributes, &format, &count) == kCGLNoError,
          let format else { return nil }
    var context: CGLContextObj?
    guard CGLCreateContext(format, nil, &context) == kCGLNoError, let context else {
      CGLReleasePixelFormat(format)
      return nil
    }
    self.format = format
    self.context = context
    self.float = float
  }

  deinit {
    CGLReleaseContext(context)
    CGLReleasePixelFormat(format)
  }

  func withCurrent<T>(_ body: () throws -> T) throws -> T {
    guard CGLLockContext(context) == kCGLNoError else {
      throw MPVError("Could not lock the OpenGL context")
    }
    defer { CGLUnlockContext(context) }
    let previous = CGLGetCurrentContext()
    guard CGLSetCurrentContext(context) == kCGLNoError else {
      throw MPVError("Could not make the OpenGL context current")
    }
    defer { CGLSetCurrentContext(previous) }
    return try body()
  }

  static func candidates() -> [([CGLPixelFormatAttribute], Bool)] {
    let core = CGLPixelFormatAttribute(kCGLOGLPVersion_3_2_Core.rawValue)
    let legacy = CGLPixelFormatAttribute(kCGLOGLPVersion_Legacy.rawValue)
    let accelerated = [kCGLPFAAccelerated, kCGLPFADoubleBuffer, kCGLPFAAllowOfflineRenderers]
    let acceleratedCore = [kCGLPFAOpenGLProfile, core] + accelerated
    let end = CGLPixelFormatAttribute(0)
    return [
      (acceleratedCore + [kCGLPFAColorSize, CGLPixelFormatAttribute(64), kCGLPFAColorFloat, end], true),
      (acceleratedCore + [end], false),
      ([kCGLPFAOpenGLProfile, legacy] + accelerated + [end], false),
      ([kCGLPFAOpenGLProfile, core, kCGLPFADoubleBuffer, end], false),
      ([kCGLPFAOpenGLProfile, core, kCGLPFARendererID,
        CGLPixelFormatAttribute(UInt32(kCGLRendererGenericFloatID)), kCGLPFADoubleBuffer, end], false),
    ]
  }
}

// The callback may run while libmpv holds its own locks. It only raises the pending bit.
// Use Darwin atomics because the Runner's macOS 12 target predates Synchronization.Atomic.
private final class VideoRenderState: @unchecked Sendable {
  private static let pending: UInt32 = 1
  private static let dirty: UInt32 = 2
  private static let updateFrame: UInt64 = 1 << 0 // MPV_RENDER_UPDATE_FRAME

  let gl: VideoGL
  private let flags = UnsafeMutablePointer<UInt32>.allocate(capacity: 1)
  private let lock = NSLock()
  private var renderer: (api: MPV, context: OpaquePointer)?
  private var frames: Int64 = 0

  init(gl: VideoGL) {
    self.gl = gl
    flags.initialize(to: 0)
  }

  deinit { flags.deallocate() }

  func start(api: MPV, handle: OpaquePointer) throws {
    try gl.withCurrent {
      lock.lock()
      defer { lock.unlock() }
      var initParams = MPVOpenGLInitParams(getProcAddress: { _, name in
        dlsym(UnsafeMutableRawPointer(bitPattern: -2), name) // Darwin RTLD_DEFAULT
      })
      var context: OpaquePointer?
      let status = "opengl".withCString { name in
        withUnsafeMutablePointer(to: &initParams) { initParams in
          var params = [
            MPVRenderParam(.apiType, UnsafeMutableRawPointer(mutating: name)),
            MPVRenderParam(.openGLInitParams, UnsafeMutableRawPointer(initParams)),
            MPVRenderParam(.invalid),
          ]
          return params.withUnsafeMutableBufferPointer {
            api.create(&context, handle, UnsafeMutableRawPointer($0.baseAddress!))
          }
        }
      }
      guard status >= 0, let context else {
        throw MPVError("Could not create the mpv OpenGL renderer (\(status))")
      }
      renderer = (api, context)
      frames = 0
      api.setUpdateCallback(context, { data in
        if let data {
          OSAtomicOr32OrigBarrier(VideoRenderState.pending, data.assumingMemoryBound(to: UInt32.self))
        }
      }, UnsafeMutableRawPointer(flags))
    }
  }

  func stop() throws {
    try gl.withCurrent {
      lock.lock()
      defer { lock.unlock() }
      guard let (api, context) = renderer else { return }
      api.setUpdateCallback(context, nil, nil)
      api.freeRender(context)
      renderer = nil
      frames = 0
      OSAtomicAnd32OrigBarrier(0, flags)
    }
  }

  func markDirty() { OSAtomicOr32OrigBarrier(Self.dirty, flags) }

  /// The OpenGL renderer's name (e.g. "Apple Software Renderer", "Apple Paravirtual device").
  var rendererName: String {
    (try? gl.withCurrent { () -> String in
      guard let name = glGetString(GLenum(GL_RENDERER)) else { return "" }
      return String(cString: UnsafeRawPointer(name).assumingMemoryBound(to: CChar.self))
    }) ?? ""
  }

  func canDraw(in context: CGLContextObj) -> Bool {
    guard context == gl.context else { return false }
    let requested = UInt32(bitPattern: OSAtomicOr32OrigBarrier(0, flags))
    if requested & Self.dirty != 0 { return true }
    guard requested & Self.pending != 0 else { return false }

    func checkForFrame() -> Bool {
      lock.lock()
      defer { lock.unlock() }
      let requested = UInt32(bitPattern: OSAtomicAnd32OrigBarrier(~Self.pending, flags))
      if requested & Self.dirty != 0 { return true }
      guard requested & Self.pending != 0, let (api, context) = renderer,
            api.update(context) & Self.updateFrame != 0 else { return false }
      // Keep the draw request if Core Animation defers drawing this frame.
      markDirty()
      return true
    }

    if CGLGetCurrentContext() == context { return checkForFrame() }
    return (try? gl.withCurrent(checkForFrame)) ?? false
  }

  var framesPresented: Int64 {
    lock.lock()
    defer { lock.unlock() }
    return frames
  }

  // Core Animation supplies the current GL context and its destination FBO.
  // Keep the same renderer locked through super.draw and report_swap.
  func draw(in context: CGLContextObj, present: () -> Void) {
    guard context == gl.context else { return }
    lock.lock()
    defer { lock.unlock() }

    let previous = CGLGetCurrentContext()
    guard previous == context || CGLSetCurrentContext(context) == kCGLNoError else { return }
    defer { if previous != context { CGLSetCurrentContext(previous) } }
    var fbo: GLint = 0
    var viewport: [GLint] = [0, 0, 0, 0]
    glGetIntegerv(GLenum(GL_DRAW_FRAMEBUFFER_BINDING), &fbo)
    glGetIntegerv(GLenum(GL_VIEWPORT), &viewport)
    guard viewport[2] > 0, viewport[3] > 0 else {
      present()
      return
    }

    OSAtomicAnd32OrigBarrier(0, flags)
    guard let (api, renderer) = renderer else {
      clear()
      present()
      return
    }

    let newFrame = api.update(renderer) & Self.updateFrame != 0
    var target = MPVOpenGLFBO(fbo: fbo, width: viewport[2], height: viewport[3])
    var flip: CInt = 1
    var depth: CInt = gl.float ? 16 : 8
    let status = withUnsafeMutablePointer(to: &target) { target in
      withUnsafeMutablePointer(to: &flip) { flip in
        withUnsafeMutablePointer(to: &depth) { depth in
          var params = [
            MPVRenderParam(.openGLFBO, UnsafeMutableRawPointer(target)),
            MPVRenderParam(.flipY, UnsafeMutableRawPointer(flip)),
            MPVRenderParam(.depth, UnsafeMutableRawPointer(depth)),
            MPVRenderParam(.invalid),
          ]
          return params.withUnsafeMutableBufferPointer {
            api.render(renderer, UnsafeMutableRawPointer($0.baseAddress!))
          }
        }
      }
    }
    if status < 0 { clear() }
    present()
    if status >= 0 {
      api.reportSwap(renderer)
      // The initial dirty draw can succeed before mpv has produced a frame.
      if newFrame { frames += 1 }
    }
  }

  private func clear() {
    glClearColor(0, 0, 0, 1)
    glClear(GLbitfield(GL_COLOR_BUFFER_BIT))
  }
}

private final class VeyloVideoLayer: CAOpenGLLayer {
  private nonisolated let state: VideoRenderState

  init(state: VideoRenderState, scale: CGFloat) {
    self.state = state
    super.init()
    needsDisplayOnBoundsChange = true
    contentsScale = scale
    backgroundColor = CGColor(gray: 0, alpha: 1)
    if state.gl.float { contentsFormat = .RGBA16Float }
  }

  override init(layer: Any) {
    state = (layer as! VeyloVideoLayer).state
    super.init(layer: layer)
  }

  required init?(coder: NSCoder) { return nil }

  override nonisolated func copyCGLPixelFormat(forDisplayMask mask: UInt32) -> CGLPixelFormatObj {
    CGLRetainPixelFormat(state.gl.format)
  }

  override nonisolated func releaseCGLPixelFormat(_ format: CGLPixelFormatObj) {
    CGLReleasePixelFormat(format)
  }

  override nonisolated func copyCGLContext(forPixelFormat pf: CGLPixelFormatObj) -> CGLContextObj {
    CGLRetainContext(state.gl.context)
  }

  override nonisolated func releaseCGLContext(_ context: CGLContextObj) {
    CGLReleaseContext(context)
  }

  override nonisolated func setNeedsDisplay() {
    state.markDirty()
    super.setNeedsDisplay()
  }

  override nonisolated func canDraw(
    inCGLContext context: CGLContextObj, pixelFormat: CGLPixelFormatObj,
    forLayerTime time: CFTimeInterval, displayTime: UnsafePointer<CVTimeStamp>?
  ) -> Bool {
    state.canDraw(in: context)
  }

  override nonisolated func draw(
    inCGLContext context: CGLContextObj, pixelFormat: CGLPixelFormatObj,
    forLayerTime time: CFTimeInterval, displayTime: UnsafePointer<CVTimeStamp>?
  ) {
    state.draw(in: context) {
      super.draw(inCGLContext: context, pixelFormat: pixelFormat, forLayerTime: time, displayTime: displayTime)
    }
  }
}

@MainActor
final class VeyloVideo: NSObject {
  let view = NSView()
  private weak var window: NSWindow?
  private let channel: FlutterMethodChannel
  private var layer: VeyloVideoLayer?
  private var state: VideoRenderState?
  private var player: AttachedPlayer?
  private var teardown: Task<Bool, Never>?
  private var hdrOutput = false
  private var primaries: String?
  private var peak = 0

  init(window: NSWindow, controller: FlutterViewController) {
    self.window = window
    channel = FlutterMethodChannel(name: "veylo/video", binaryMessenger: controller.engine.binaryMessenger)
    super.init()
    view.isHidden = true
    view.autoresizingMask = [.width, .height]
    channel.setMethodCallHandler { [weak self] call, result in
      // With the default task queue Flutter delivers macOS method calls on the platform thread.
      MainActor.assumeIsolated {
        guard let self else {
          result(FlutterMethodNotImplemented)
          return
        }
        self.handle(call, result: result)
      }
    }

    let center = NotificationCenter.default
    center.addObserver(self, selector: #selector(displayChanged), name: NSWindow.didChangeScreenNotification, object: window)
    center.addObserver(self, selector: #selector(displayChanged), name: NSWindow.didChangeBackingPropertiesNotification, object: window)
    center.addObserver(self, selector: #selector(displayChanged), name: NSApplication.didChangeScreenParametersNotification, object: nil)
    center.addObserver(self, selector: #selector(windowWillClose), name: NSWindow.willCloseNotification, object: window)
  }

  private func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    switch call.method {
    case "screen":
      let potential = headroom().potential
      result([
        "known": true, "hdr10": potential > 1, "hlg": potential > 1,
        "hdr10Plus": false, "dolbyVision": false, "peakNits": 0, "headroom": potential,
      ] as [String: Any])
    case "attach":
      result(attach(call.arguments))
    case "refresh":
      result(refresh())
    case "detach":
      detach(result: result)
    default:
      result(FlutterMethodNotImplemented)
    }
  }

  private func attach(_ arguments: Any?) -> [String: Any] {
    let path = "macos-layer"
    do {
      guard let args = arguments as? [String: Any],
            let address = args["handle"] as? Int64,
            let handle = OpaquePointer(bitPattern: Int(truncatingIfNeeded: address)),
            let hdrOutput = args["hdrOutput"] as? Bool else {
        throw MPVError("Invalid video attach arguments")
      }
      guard teardown == nil, player == nil else {
        throw MPVError("Another video is attached or detaching")
      }
      let api = try MPV()
      let previousVO = api.get(handle, "vo")
      guard api.set(handle, "vo", "libmpv") else {
        throw MPVError("Could not set the mpv video output")
      }
      do {
        try startRenderer(api: api, handle: handle)
      } catch {
        if let previousVO { api.set(handle, "vo", previousVO) }
        throw error
      }
      resetSDR(api, handle)
      // A software or virtual-machine OpenGL can't keep up with the player's scalers and passes
      // (CI's Macs dropped 70-250 frames in 5 s): mpv's lightweight built-in profile there.
      if let renderer = state?.rendererName, renderer.contains("Software") || renderer.contains("Paravirtual") {
        api.command(handle, "apply-profile fast")
        NSLog("veylo: OpenGL renderer %@: mpv's fast profile", renderer)
      }
      player = AttachedPlayer(api: api, handle: handle)
      self.hdrOutput = hdrOutput
      updateScale()
      layer?.isAsynchronous = true
      view.isHidden = false
      layer?.setNeedsDisplay()
      return ["ok": true, "path": path]
    } catch {
      return ["ok": false, "path": path, "error": (error as? MPVError)?.message ?? "Video attach failed"]
    }
  }

  private func startRenderer(api: MPV, handle: OpaquePointer) throws {
    // Reuse the working layer and context between sessions. If the renderer
    // fails to initialize on it, try the complete set of pixel formats again.
    if let state, (try? state.start(api: api, handle: handle)) != nil { return }
    var error = MPVError("No OpenGL context is available")
    for (attributes, float) in VideoGL.candidates() {
      guard let gl = VideoGL(attributes: attributes, float: float) else { continue }
      let candidate = VideoRenderState(gl: gl)
      do {
        try candidate.start(api: api, handle: handle)
      } catch let failure as MPVError {
        error = failure
        continue
      }
      let layer = VeyloVideoLayer(state: candidate, scale: window?.backingScaleFactor ?? 1)
      self.state = candidate
      self.layer = layer
      view.layer = layer
      view.wantsLayer = true
      return
    }
    throw error
  }

  private func headroom() -> (current: Double, potential: Double) {
    if let value = ProcessInfo.processInfo.environment["VEYLO_EDR"].flatMap(Double.init),
       value.isFinite, value >= 1 {
      return (value, value)
    }
    guard let screen = window?.screen else { return (1, 1) }
    return (
      Double(screen.maximumExtendedDynamicRangeColorComponentValue),
      Double(screen.maximumPotentialExtendedDynamicRangeColorComponentValue)
    )
  }

  private func refresh() -> [String: Any] {
    if teardown == nil, let player {
      let (api, handle) = (player.api, player.handle)
      let (current, potential) = headroom()
      let gamma = api.get(handle, "video-params/gamma")
      let source = api.get(handle, "video-params/primaries") ?? ""
      var output: String?
      var space: CGColorSpace?
      if hdrOutput, potential > 1, gamma == "pq" || gamma == "hlg" {
        switch source {
        case "bt.2020": space = CGColorSpace(name: CGColorSpace.itur_2100_PQ)
        case "display-p3": space = CGColorSpace(name: CGColorSpace.displayP3_PQ)
        default: break
        }
        if space != nil { output = source }
      }
      let target = current > 1 ? current : potential
      let nits = output == nil ? 0 : Int(min(10000, max(203, (target * 203).rounded())))
      if let output, let space {
        let sameMode = primaries == output
        if !sameMode || peak != nits {
          if (sameMode || (api.set(handle, "icc-profile", "")
            && api.set(handle, "target-prim", output)
            && api.set(handle, "target-trc", "pq")))
            && api.set(handle, "target-peak", String(nits)) {
            if !sameMode { setEDR(space) }
            primaries = output
            peak = nits
          } else {
            resetSDR(api, handle)
          }
        }
      } else if primaries != nil {
        resetSDR(api, handle)
      }
    }
    return [
      "hdr": primaries != nil,
      "transfer": primaries == nil ? "bt.1886" : "pq",
      "peakNits": peak,
      "framesPresented": teardown == nil ? state?.framesPresented ?? 0 : 0,
    ]
  }

  private func resetSDR(_ api: MPV, _ handle: OpaquePointer) {
    for property in ["target-trc", "target-prim", "target-peak"] {
      api.set(handle, property, "auto")
    }
    setEDR(nil)
    primaries = nil
    peak = 0
  }

  private func setEDR(_ space: CGColorSpace?) {
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    layer?.colorspace = space
    layer?.wantsExtendedDynamicRangeContent = space != nil
    CATransaction.commit()
  }

  private func detach(result: @escaping FlutterResult) {
    if teardown == nil, let state, let player {
      view.isHidden = true
      layer?.isAsynchronous = false
      setEDR(nil)
      primaries = nil
      peak = 0
      // Closing the VO can wait on mpv threads. Acknowledge detach only after
      // the update callback and renderer are gone, so Dart can dispose the core.
      teardown = Task.detached {
        player.api.set(player.handle, "vo", "null")
        do {
          try state.stop()
          return true
        } catch {
          return false
        }
      }
    }
    guard let teardown else {
      result(nil)
      return
    }
    Task { @MainActor in
      let stopped = await teardown.value
      // Several detach callers can await the same teardown. Clear state only once.
      if self.teardown == teardown {
        self.teardown = nil
        if stopped {
          player = nil
          layer?.contents = nil
          layer?.setNeedsDisplay()
        }
      }
      if stopped {
        result(nil)
      } else {
        result(FlutterError(code: "video-detach", message: "Could not release the mpv renderer", details: nil))
      }
    }
  }

  private func updateScale() {
    if let layer, let scale = window?.backingScaleFactor, layer.contentsScale != scale {
      CATransaction.begin()
      CATransaction.setDisableActions(true)
      layer.contentsScale = scale
      CATransaction.commit()
      layer.setNeedsDisplay()
    }
  }

  @objc private func displayChanged(_ notification: Notification) {
    updateScale()
    channel.invokeMethod("changed", arguments: nil)
  }

  @objc private func windowWillClose(_ notification: Notification) {
    detach { _ in }
  }
}
