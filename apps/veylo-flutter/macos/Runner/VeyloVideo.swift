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
    // Every candidate allows offline renderers: on dual-GPU Macs a context without it pins the
    // discrete GPU on (and keeps it from switching with the display), together with the
    // Info.plist's NSSupportsAutomaticGraphicsSwitching.
    let offline = kCGLPFAAllowOfflineRenderers
    let accelerated = [kCGLPFAAccelerated, kCGLPFADoubleBuffer, offline]
    let acceleratedCore = [kCGLPFAOpenGLProfile, core] + accelerated
    let end = CGLPixelFormatAttribute(0)
    return [
      (acceleratedCore + [kCGLPFAColorSize, CGLPixelFormatAttribute(64), kCGLPFAColorFloat, end], true),
      (acceleratedCore + [end], false),
      ([kCGLPFAOpenGLProfile, legacy] + accelerated + [end], false),
      ([kCGLPFAOpenGLProfile, core, kCGLPFADoubleBuffer, offline, end], false),
      ([kCGLPFAOpenGLProfile, core, kCGLPFARendererID,
        CGLPixelFormatAttribute(UInt32(kCGLRendererGenericFloatID)), kCGLPFADoubleBuffer, offline, end], false),
    ]
  }
}

// Bits of VideoRenderState's flags word. The update / wakeup callbacks run on the
// player's threads (possibly while it holds its own locks) and only raise `videoPending`.
// Darwin atomics because the Runner's macOS 12 target predates Synchronization.Atomic.
private let videoPending: UInt32 = 1
private let videoDirty: UInt32 = 2
// Nothing was asked of the layer for a while (a paused or stalled picture): its per-refresh
// polling is off until the next wakeup.
private let videoIdle: UInt32 = 4

private func monotonicNanos() -> Int64 {
  Int64(bitPattern: clock_gettime_nsec_np(CLOCK_MONOTONIC))
}

// What the layer draws: libmpv's render context or Veylo's own (Rust) renderer.
// VideoRenderState calls start, stop, hasNewFrame, draw and didPresent with the shared
// GL context current and its lock held; draw and didPresent on Core Animation's thread.
private protocol VideoSource: AnyObject {
  /// Attach to the current GL context and start raising the pending bit for new pictures.
  func start() throws
  /// Stop the wakeups, then release the GL resources.
  func stop()
  /// After a wakeup: whether there is a new picture to draw.
  func hasNewFrame() -> Bool
  /// Draw into the bound framebuffer: 1 a new picture, 0 cleared or the same picture,
  /// -1 an error, -2 nothing new to draw.
  func draw(width: Int32, height: Int32) -> Int32
  /// The frame Core Animation presented after `draw` returned `rc`.
  func didPresent(_ rc: Int32)
  /// 0 contain, 1 cover (crop), 2 fill (stretch).
  func setFit(_ fit: Int32)
}

// libmpv's OpenGL render context (mpv scales and fits the picture itself).
private final class MPVSource: VideoSource {
  private static let updateFrame: UInt64 = 1 << 0 // MPV_RENDER_UPDATE_FRAME

  let api: MPV
  private let handle: OpaquePointer
  private let wakeData: UnsafeMutableRawPointer
  private let depth: CInt
  private var context: OpaquePointer?

  init(api: MPV, handle: OpaquePointer, wakeData: UnsafeMutableRawPointer, float: Bool) {
    self.api = api
    self.handle = handle
    self.wakeData = wakeData
    depth = float ? 16 : 8
  }

  func start() throws {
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
    self.context = context
    api.setUpdateCallback(context, { data in
      if let data { VideoRenderState.wake(data) }
    }, wakeData)
  }

  func stop() {
    guard let context else { return }
    api.setUpdateCallback(context, nil, nil)
    api.freeRender(context)
    self.context = nil
  }

  func hasNewFrame() -> Bool {
    guard let context else { return false }
    return api.update(context) & Self.updateFrame != 0
  }

  func draw(width: Int32, height: Int32) -> Int32 {
    guard let renderer = context else { return -1 }
    // The initial dirty draw can succeed before mpv has produced a frame.
    let newFrame = api.update(renderer) & Self.updateFrame != 0
    var fbo: GLint = 0
    glGetIntegerv(GLenum(GL_DRAW_FRAMEBUFFER_BINDING), &fbo)
    var target = MPVOpenGLFBO(fbo: fbo, width: width, height: height)
    var flip: CInt = 1
    var depth = self.depth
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
    if status < 0 { return -1 }
    return newFrame ? 1 : 0
  }

  func didPresent(_ rc: Int32) {
    if rc >= 0, let context { api.reportSwap(context) }
  }

  func setFit(_ fit: Int32) {}
}

// The C vtable `veylo_rust_player_render_hooks()` returns (VeyloRustRenderHooks in
// rust_player.rs): `version` at 0, then one function pointer every 8 bytes. Version 2
// appends the report_* telemetry hooks.
private struct RustHooks: @unchecked Sendable {
  typealias Wakeup = @convention(c) (UnsafeMutableRawPointer?) -> Void
  typealias SetWakeup = @convention(c) (Wakeup?, UnsafeMutableRawPointer?) -> Void
  typealias InitGL = @convention(c) (UnsafeMutableRawPointer?) -> Int32
  typealias RenderGL = @convention(c) (Int32, Int32, Int32) -> Int32
  typealias ShutdownGL = @convention(c) () -> Void
  typealias Report = @convention(c) (UnsafeRawPointer?) -> Void

  let version: UInt32
  let setWakeup: SetWakeup
  let initGL: InitGL
  let renderGL: RenderGL
  let shutdownGL: ShutdownGL
  let reportPresent: Report?
  let reportFeedback: Report?
  let reportSurface: Report?

  init(address: Int64) throws {
    guard address != 0, address % 8 == 0,
          let base = UnsafeRawPointer(bitPattern: Int(truncatingIfNeeded: address)) else {
      throw MPVError("Invalid Rust render hooks")
    }
    let version = base.load(fromByteOffset: 0, as: UInt32.self)
    guard version >= 1 else { throw MPVError("Unsupported Rust render hooks version \(version)") }
    func function<T>(_ offset: Int, _ type: T.Type) -> T? {
      base.load(fromByteOffset: offset, as: UnsafeRawPointer?.self).map { unsafeBitCast($0, to: type) }
    }
    guard let setWakeup = function(8, SetWakeup.self),
          let initGL = function(16, InitGL.self),
          let renderGL = function(24, RenderGL.self),
          let shutdownGL = function(32, ShutdownGL.self) else {
      throw MPVError("Incomplete Rust render hooks")
    }
    self.version = version
    self.setWakeup = setWakeup
    self.initGL = initGL
    self.renderGL = renderGL
    self.shutdownGL = shutdownGL
    reportPresent = version >= 2 ? function(40, Report.self) : nil
    reportFeedback = version >= 2 ? function(48, Report.self) : nil
    reportSurface = version >= 2 ? function(56, Report.self) : nil
  }
}

// Veylo's own player: the Rust renderer draws into Core Animation's framebuffer.
private final class RustSource: VideoSource {
  let hooks: RustHooks
  private let wakeData: UnsafeMutableRawPointer
  private var fit: Int32 = 0
  private var started = false
  private var renderStart: Int64 = 0
  private var renderEnd: Int64 = 0
  private var commitSeq: UInt64 = 0

  init(hooks: RustHooks, wakeData: UnsafeMutableRawPointer, fit: Int32) {
    self.hooks = hooks
    self.wakeData = wakeData
    self.fit = fit
  }

  func start() throws {
    guard hooks.initGL(nil) == 0 else {
      throw MPVError("The Rust renderer could not start on this OpenGL context")
    }
    started = true
    hooks.setWakeup({ data in
      if let data { VideoRenderState.wake(data) }
    }, wakeData)
  }

  func stop() {
    hooks.setWakeup(nil, nil)
    if started {
      hooks.shutdownGL()
      started = false
    }
    commitSeq = 0
  }

  // The Rust player wakes the layer only when a new picture is due.
  func hasNewFrame() -> Bool { started }

  func draw(width: Int32, height: Int32) -> Int32 {
    guard started else { return -1 }
    renderStart = monotonicNanos()
    let rc = hooks.renderGL(width, height, fit)
    renderEnd = monotonicNanos()
    return rc
  }

  func didPresent(_ rc: Int32) {
    // -2 drew nothing (Core Animation still presented the cleared buffer).
    guard rc != -2, hooks.version >= 2, let report = hooks.reportPresent else { return }
    let swapEnd = monotonicNanos()
    var seq: UInt64 = 0
    if rc >= 0 {
      commitSeq &+= 1
      seq = commitSeq
    }
    // VeyloPresentSample: size, rc, commit_seq, render_start_ns, render_end_ns, swap_end_ns.
    withUnsafeTemporaryAllocation(byteCount: 40, alignment: 8) { sample in
      sample.storeBytes(of: UInt32(40), toByteOffset: 0, as: UInt32.self)
      sample.storeBytes(of: rc, toByteOffset: 4, as: Int32.self)
      sample.storeBytes(of: seq, toByteOffset: 8, as: UInt64.self)
      sample.storeBytes(of: renderStart, toByteOffset: 16, as: Int64.self)
      sample.storeBytes(of: renderEnd, toByteOffset: 24, as: Int64.self)
      sample.storeBytes(of: swapEnd, toByteOffset: 32, as: Int64.self)
      report(UnsafeRawPointer(sample.baseAddress!))
    }
  }

  func setFit(_ fit: Int32) { self.fit = fit }
}

// Owns the GL context, the flags word the player's callbacks raise, and the active
// source. Core Animation's draw callbacks and the main thread meet under `lock`.
//
// An asynchronous CAOpenGLLayer asks `canDraw` on every display refresh. After `idleAfter`
// with nothing to draw (paused, or a stalled stream) the state raises `videoIdle` and
// `onIdle` turns that polling off; the next player wakeup clears the bit and `onWake`
// turns it back on. Explicit `setNeedsDisplay` redraws work either way.
private final class VideoRenderState: @unchecked Sendable {
  private static let idleAfter: Int64 = 500_000_000

  let gl: VideoGL
  let flags = UnsafeMutablePointer<UInt32>.allocate(capacity: 1)
  private let lock = NSLock()
  private var source: VideoSource?
  private var frames: Int64 = 0
  // When `canDraw` last saw a request (Core Animation's thread).
  private var lastRequest: Int64 = 0
  private let onIdle: @Sendable () -> Void
  private let onWake: @Sendable () -> Void

  init(gl: VideoGL, onIdle: @escaping @Sendable () -> Void, onWake: @escaping @Sendable () -> Void) {
    self.gl = gl
    self.onIdle = onIdle
    self.onWake = onWake
    flags.initialize(to: 0)
  }

  deinit { flags.deallocate() }

  /// The player callbacks' context pointer. The state outlives them: the sources clear their
  /// callbacks in `stop` (or never install them when `start` throws), and the owner keeps
  /// the state alive while a source is started.
  var wakeData: UnsafeMutableRawPointer { Unmanaged.passUnretained(self).toOpaque() }

  /// The player's update / wakeup callbacks (any thread, possibly under the player's locks).
  static func wake(_ data: UnsafeMutableRawPointer) {
    Unmanaged<VideoRenderState>.fromOpaque(data).takeUnretainedValue().wake()
  }

  private func wake() {
    let previous = UInt32(bitPattern: OSAtomicOr32OrigBarrier(videoPending, flags))
    guard previous & videoIdle != 0 else { return }
    // Exactly one waker restarts the polling.
    if UInt32(bitPattern: OSAtomicAnd32OrigBarrier(~videoIdle, flags)) & videoIdle != 0 {
      onWake()
    }
  }

  var isIdle: Bool { UInt32(bitPattern: OSAtomicOr32OrigBarrier(0, flags)) & videoIdle != 0 }

  func start(_ source: VideoSource) throws {
    try gl.withCurrent {
      lock.lock()
      defer { lock.unlock() }
      try source.start()
      self.source = source
      frames = 0
      lastRequest = monotonicNanos()
      OSAtomicAnd32OrigBarrier(~videoIdle, flags)
    }
  }

  func stop() throws {
    try gl.withCurrent {
      lock.lock()
      defer { lock.unlock() }
      guard let source else { return }
      source.stop()
      self.source = nil
      frames = 0
      OSAtomicAnd32OrigBarrier(0, flags)
    }
  }

  func setFit(_ fit: Int32) {
    lock.lock()
    source?.setFit(fit)
    lock.unlock()
    markDirty()
  }

  func markDirty() { OSAtomicOr32OrigBarrier(videoDirty, flags) }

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
    guard requested & (videoDirty | videoPending) != 0 else {
      if requested & videoIdle == 0, monotonicNanos() - lastRequest > Self.idleAfter,
         UInt32(bitPattern: OSAtomicOr32OrigBarrier(videoIdle, flags)) & videoIdle == 0 {
        onIdle()
      }
      return false
    }
    lastRequest = monotonicNanos()
    if requested & videoDirty != 0 { return true }

    func checkForFrame() -> Bool {
      lock.lock()
      defer { lock.unlock() }
      let requested = UInt32(bitPattern: OSAtomicAnd32OrigBarrier(~videoPending, flags))
      if requested & videoDirty != 0 { return true }
      guard requested & videoPending != 0, let source, source.hasNewFrame() else { return false }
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
  // Keep the same source locked through super.draw and didPresent.
  func draw(in context: CGLContextObj, present: () -> Void) {
    guard context == gl.context else { return }
    lock.lock()
    defer { lock.unlock() }

    let previous = CGLGetCurrentContext()
    guard previous == context || CGLSetCurrentContext(context) == kCGLNoError else { return }
    defer { if previous != context { CGLSetCurrentContext(previous) } }
    var viewport: [GLint] = [0, 0, 0, 0]
    glGetIntegerv(GLenum(GL_VIEWPORT), &viewport)
    guard viewport[2] > 0, viewport[3] > 0 else {
      present()
      return
    }

    // Keep only `videoIdle`: an explicit redraw while idle must not lose the bit, or the
    // next wakeup would not restart the polling.
    OSAtomicAnd32OrigBarrier(videoIdle, flags)
    guard let source else {
      clear()
      present()
      return
    }

    let rc = source.draw(width: viewport[2], height: viewport[3])
    // Core Animation always presents this buffer: never leave it undefined.
    if rc < 0 { clear() }
    present()
    source.didPresent(rc)
    if rc == 1 { frames += 1 }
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
  private var rust: RustHooks?
  private var teardown: Task<Bool, Never>?
  private var hdrOutput = false
  private var primaries: String?
  private var peak = 0
  private var fit: Int32 = 0
  // The Rust player's output, as setRustColor last described it.
  private var rustHdrActive = false
  private var rustTransfer = "sdr"
  private var rustPeakNits = 0
  private var rustP3Active = false
  private var rustWideGamut = false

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
    case "attachRust":
      result(attachRust(call.arguments))
    case "setFit":
      result(setFit(call.arguments))
    case "setRustColor":
      result(setRustColor(call.arguments))
    case "setRect":
      result(setRect(call.arguments))
    case "setSize":
      // The picture is a layer behind Flutter, not a Flutter texture.
      result(false)
    case "refresh":
      result(refresh())
    case "detach":
      detach(result: result)
    default:
      result(FlutterMethodNotImplemented)
    }
  }

  private var isAttached: Bool { player != nil || rust != nil }

  private func attach(_ arguments: Any?) -> [String: Any] {
    let path = "macos-layer"
    do {
      guard let args = arguments as? [String: Any],
            let address = args["handle"] as? Int64,
            let handle = OpaquePointer(bitPattern: Int(truncatingIfNeeded: address)),
            let hdrOutput = args["hdrOutput"] as? Bool else {
        throw MPVError("Invalid video attach arguments")
      }
      guard teardown == nil, !isAttached else {
        throw MPVError("Another video is attached or detaching")
      }
      let api = try MPV()
      let previousVO = api.get(handle, "vo")
      guard api.set(handle, "vo", "libmpv") else {
        throw MPVError("Could not set the mpv video output")
      }
      do {
        try startSource { MPVSource(api: api, handle: handle, wakeData: $0.wakeData, float: $0.gl.float) }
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
      setLayerFloat(true)
      updateScale()
      layer?.isAsynchronous = true
      view.isHidden = false
      layer?.setNeedsDisplay()
      return ["ok": true, "path": path]
    } catch {
      return ["ok": false, "path": path, "error": (error as? MPVError)?.message ?? "Video attach failed"]
    }
  }

  /// Veylo's own player: `hooks` is the address of its render hooks vtable.
  private func attachRust(_ arguments: Any?) -> [String: Any] {
    let path = "macos-layer-rust"
    do {
      guard let args = arguments as? [String: Any],
            let address = args["hooks"] as? Int64,
            let hdrOutput = args["hdrOutput"] as? Bool else {
        throw MPVError("Invalid video attach arguments")
      }
      guard teardown == nil, !isAttached else {
        throw MPVError("Another video is attached or detaching")
      }
      let hooks = try RustHooks(address: address)
      let fit = self.fit
      try startSource { RustSource(hooks: hooks, wakeData: $0.wakeData, fit: fit) }
      rust = hooks
      self.hdrOutput = hdrOutput
      setLayerColor(nil, edr: false)
      setLayerFloat(false)
      rustHdrActive = false
      rustTransfer = "sdr"
      rustPeakNits = 0
      rustP3Active = false
      rustWideGamut = false
      updateScale()
      layer?.isAsynchronous = true
      view.isHidden = false
      layer?.setNeedsDisplay()
      reportRustSurface()
      return ["ok": true, "path": path]
    } catch {
      return ["ok": false, "path": path, "error": (error as? MPVError)?.message ?? "Video attach failed"]
    }
  }

  private func startSource(_ makeSource: (VideoRenderState) -> VideoSource) throws {
    // Reuse the working layer and context between sessions. If the source fails to
    // initialize on it, try the complete set of pixel formats again.
    if let state, (try? state.start(makeSource(state))) != nil { return }
    var error = MPVError("No OpenGL context is available")
    for (attributes, float) in VideoGL.candidates() {
      guard let gl = VideoGL(attributes: attributes, float: float) else { continue }
      let candidate = VideoRenderState(
        gl: gl,
        onIdle: { [weak self] in
          let video = self
          DispatchQueue.main.async { MainActor.assumeIsolated { video?.setPolling(false) } }
        },
        onWake: { [weak self] in
          let video = self
          DispatchQueue.main.async { MainActor.assumeIsolated { video?.setPolling(true) } }
        })
      do {
        try candidate.start(makeSource(candidate))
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

  private func setFit(_ arguments: Any?) -> Bool {
    let value = (arguments as? Int) ?? ((arguments as? [String: Any])?["fit"] as? Int)
    guard let value, (0...2).contains(value) else { return false }
    fit = Int32(value)
    state?.setFit(fit)
    layer?.setNeedsDisplay()
    return true
  }

  /// How the Rust player's picture is described to Core Animation: native HDR (PQ / HLG in
  /// an extended-range float layer), Display P3, or sRGB.
  private func setRustColor(_ arguments: Any?) -> [String: Any] {
    let args = arguments as? [String: Any] ?? [:]
    let hdr = args["hdr"] as? Bool ?? false
    let transfer = (args["transfer"] as? String)?.lowercased() ?? "sdr"
    let gamut = (args["gamut"] as? String)?.lowercased() ?? "auto"
    guard rust != nil, teardown == nil, let state else {
      return ["hdrActive": false, "transfer": "sdr", "p3Active": false, "wideGamut": false]
    }
    let (current, potential) = headroom()
    let hlg = transfer == "hlg"
    if hdr, hdrOutput, potential > 1, state.gl.float,
       let space = CGColorSpace(name: hlg ? CGColorSpace.itur_2100_HLG : CGColorSpace.itur_2100_PQ) {
      setLayerColor(space, edr: true)
      setLayerFloat(true)
      rustHdrActive = true
      rustTransfer = hlg ? "hlg" : "pq"
      rustPeakNits = peakNits(current: current, potential: potential)
      rustP3Active = false
      rustWideGamut = true
    } else if gamut == "p3" || gamut == "auto", window?.screen?.canRepresent(.p3) == true,
              let space = CGColorSpace(name: CGColorSpace.displayP3) {
      setLayerColor(space, edr: false)
      setLayerFloat(false)
      rustHdrActive = false
      rustTransfer = "sdr"
      rustPeakNits = 0
      rustP3Active = true
      rustWideGamut = true
    } else {
      setLayerColor(CGColorSpace(name: CGColorSpace.sRGB), edr: false)
      setLayerFloat(false)
      rustHdrActive = false
      rustTransfer = "sdr"
      rustPeakNits = 0
      rustP3Active = false
      rustWideGamut = false
    }
    reportRustSurface()
    return [
      "hdrActive": rustHdrActive, "transfer": rustTransfer,
      "p3Active": rustP3Active, "wideGamut": rustWideGamut,
    ]
  }

  /// Places the video view: `nil` fills the window, otherwise a rect in Flutter's logical
  /// pixels (AppKit points) from the window's top-left corner.
  private func setRect(_ arguments: Any?) -> Bool {
    guard let container = view.superview else { return false }
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    defer { CATransaction.commit() }
    guard let args = arguments as? [String: Any] else {
      guard arguments == nil || arguments is NSNull else { return false }
      resetRect()
      return true
    }
    func number(_ key: String) -> CGFloat? {
      guard let value = (args[key] as? NSNumber)?.doubleValue, value.isFinite else { return nil }
      return CGFloat(value)
    }
    guard let x = number("x"), let y = number("y"), let w = number("w"), let h = number("h"),
          w >= 0, h >= 0 else { return false }
    let bounds = container.bounds
    // The container is not flipped: AppKit's origin is its bottom-left corner. Keep the
    // distance to the top fixed when the window resizes (Flutter lays out from the top).
    view.autoresizingMask = container.isFlipped ? [.maxYMargin] : [.minYMargin]
    view.frame = NSRect(x: x, y: container.isFlipped ? y : bounds.height - y - h, width: w, height: h)
    layer?.setNeedsDisplay()
    return true
  }

  private func resetRect() {
    guard let container = view.superview else { return }
    view.autoresizingMask = [.width, .height]
    view.frame = container.bounds
    layer?.setNeedsDisplay()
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

  private func peakNits(current: Double, potential: Double) -> Int {
    let target = current > 1 ? current : potential
    return Int(min(10000, max(203, (target * 203).rounded())))
  }

  private func refresh() -> [String: Any] {
    if rust != nil {
      if teardown == nil, rustHdrActive {
        let (current, potential) = headroom()
        let nits = peakNits(current: current, potential: potential)
        if nits != rustPeakNits {
          rustPeakNits = nits
          reportRustSurface()
        }
      }
      return [
        "hdr": rustHdrActive,
        "transfer": rustTransfer,
        "peakNits": rustPeakNits,
        "framesPresented": teardown == nil ? state?.framesPresented ?? 0 : 0,
      ]
    }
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
      let nits = output == nil ? 0 : peakNits(current: current, potential: potential)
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
    setLayerColor(space, edr: space != nil)
  }

  private func setLayerColor(_ space: CGColorSpace?, edr: Bool) {
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    layer?.colorspace = space
    layer?.wantsExtendedDynamicRangeContent = edr
    CATransaction.commit()
  }

  /// The layer's backing store: half-float for EDR and for mpv (which renders at depth 16), 8-bit
  /// for the Rust player's SDR. Its SDR output is dithered to 8 bits already, and an 8-bit
  /// layer halves the bytes Core Animation composites every frame.
  private func setLayerFloat(_ float: Bool) {
    guard let layer, let state else { return }
    let format: CALayerContentsFormat = float && state.gl.float ? .RGBA16Float : .RGBA8Uint
    guard layer.contentsFormat != format else { return }
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    layer.contentsFormat = format
    CATransaction.commit()
    layer.setNeedsDisplay()
  }

  private var layerIsFloat: Bool { layer?.contentsFormat == .RGBA16Float }

  /// Core Animation's per-refresh polling: off while the state is idle, back on at the
  /// player's next wakeup (VideoRenderState raises both; either may arrive after the other).
  private func setPolling(_ on: Bool) {
    guard teardown == nil, isAttached, let state, let layer, state.isIdle != on else { return }
    layer.isAsynchronous = on
    if on { layer.setNeedsDisplay() }
  }

  /// Describes the layer to the Rust player's diagnostics (a 32-byte VeyloSurfaceInfo).
  private func reportRustSurface() {
    guard let rust, rust.version >= 2, let report = rust.reportSurface, let state else { return }
    let canHDR = headroom().potential > 1 && state.gl.float
    let canP3 = window?.screen?.canRepresent(.p3) == true
    let transfer: Int32 = rustHdrActive ? (rustTransfer == "hlg" ? 2 : 1) : 0
    func flag(_ value: Bool) -> UInt8 { value ? 1 : 0 }
    withUnsafeTemporaryAllocation(byteCount: 32, alignment: 8) { info in
      info.initializeMemory(as: UInt8.self, repeating: 0)
      info.storeBytes(of: UInt32(32), toByteOffset: 0, as: UInt32.self) // size
      info.storeBytes(of: Int32(layerIsFloat ? 16 : 8), toByteOffset: 4, as: Int32.self) // depth
      info.storeBytes(of: transfer, toByteOffset: 8, as: Int32.self)
      info.storeBytes(of: UInt32(clamping: rustPeakNits), toByteOffset: 12, as: UInt32.self)
      info.storeBytes(of: UInt8(2), toByteOffset: 16, as: UInt8.self) // path: macOS layer
      info.storeBytes(of: UInt8(1), toByteOffset: 17, as: UInt8.self) // color_management
      info.storeBytes(of: UInt8(0), toByteOffset: 18, as: UInt8.self) // presentation_feedback
      info.storeBytes(of: flag(rustHdrActive), toByteOffset: 19, as: UInt8.self)
      info.storeBytes(of: flag(rustP3Active), toByteOffset: 20, as: UInt8.self)
      info.storeBytes(of: flag(rustWideGamut), toByteOffset: 21, as: UInt8.self)
      info.storeBytes(of: flag(canHDR), toByteOffset: 22, as: UInt8.self) // can_pq
      info.storeBytes(of: flag(canHDR), toByteOffset: 23, as: UInt8.self) // can_hlg
      info.storeBytes(of: flag(canP3), toByteOffset: 24, as: UInt8.self)
      info.storeBytes(of: UInt32(0), toByteOffset: 28, as: UInt32.self) // rejected_descriptions
      report(UnsafeRawPointer(info.baseAddress!))
    }
  }

  private func resetRustColor() {
    rustHdrActive = false
    rustTransfer = "sdr"
    rustPeakNits = 0
    rustP3Active = false
    rustWideGamut = false
  }

  private func detach(result: @escaping FlutterResult) {
    if teardown == nil, let state, isAttached {
      let player = self.player
      view.isHidden = true
      layer?.isAsynchronous = false
      setEDR(nil)
      primaries = nil
      peak = 0
      resetRustColor()
      // Closing mpv's VO can wait on its threads. Acknowledge detach only after the
      // wakeup callback and the renderer are gone, so Dart can dispose the player.
      teardown = Task.detached {
        if let player { player.api.set(player.handle, "vo", "null") }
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
    let renderer = rust != nil ? "Rust" : "mpv"
    Task { @MainActor in
      let stopped = await teardown.value
      // Several detach callers can await the same teardown. Always clear state so a failed
      // stop never leaves `isAttached` stuck true for the rest of the session.
      if self.teardown == teardown {
        self.teardown = nil
        player = nil
        rust = nil
        layer?.contents = nil
        resetRect()
        layer?.setNeedsDisplay()
      }
      if stopped {
        result(nil)
      } else {
        result(FlutterError(code: "video-detach", message: "Could not release the \(renderer) renderer", details: nil))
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
    if rust != nil, teardown == nil { reportRustSurface() }
    channel.invokeMethod("changed", arguments: nil)
  }

  @objc private func windowWillClose(_ notification: Notification) {
    detach { _ in }
  }
}
