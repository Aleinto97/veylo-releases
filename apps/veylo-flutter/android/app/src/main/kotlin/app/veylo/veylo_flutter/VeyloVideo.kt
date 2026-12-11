package app.veylo.veylo_flutter

import android.app.Activity
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.hardware.display.DisplayManager
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.Display
import android.view.Gravity
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.widget.FrameLayout
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.Executors
import kotlin.math.roundToInt

/**
 * Owns the Android video surface below Flutter, including when the activity enters PiP.
 *
 * mpv is driven from one background thread ([mpvThread]), never from Android's main thread:
 * an mpv option that reconfigures the video output (surface size, vo) waits for mpv's render
 * thread, which can itself wait for the main thread while a SurfaceView resizes (its buffers sync
 * with the window's frame). Only [surfaceDestroyed] waits for that thread, because mpv must let
 * go of the Surface before the callback returns.
 *
 * The native Rust player ([rustMode], `attachRust`) uses the same SurfaceView and thread: its
 * `nativeRust*` calls attach, resize and release the Surface, and [surfaceDestroyed] waits for
 * `nativeRustDetach` the same way. mpv stays the default path and the fallback.
 */
internal class VeyloVideo(
    private val activity: Activity,
    messenger: BinaryMessenger,
) : SurfaceHolder.Callback, DisplayManager.DisplayListener {
    private val channel = MethodChannel(messenger, "veylo/video")
    private val displays = activity.getSystemService(DisplayManager::class.java)
    private val mainHandler = Handler(Looper.getMainLooper())
    private val mpvThread = Executors.newSingleThreadExecutor { Thread(it, "veylo-mpv-surface") }
    @Volatile private var mainBeat = 0L
    @Volatile private var watching = false
    @Volatile private var watchdogGeneration = 0
    private val attachReplies = mutableListOf<MethodChannel.Result>()
    private val attachTimeout = Runnable {
        Log.w(TAG, "surface not ready in time: texture fallback")
        detach()
    }
    private var frame: FrameLayout? = null
    private var view: SurfaceView? = null
    private var handle = 0L
    private var surfaceAttached = false
    private var attachFailed = false
    private var hdrOutput = false
    private var direct = false
    private var software = false
    private var aspect = 0.0
    private var fit = "contain"
    /** The native Rust player, not mpv, draws into the Surface. */
    private var rustMode = false
    /** The attach reply's path: [PATH] (mpv) or [RUST_PATH]. */
    private var path = PATH
    /** The Rust player holds the Surface (only touched on [mpvThread]). */
    @Volatile private var rustNative = false
    /** The Rust picture's fit (0 contain, 1 cover, 2 fill), applied after every attach. */
    @Volatile private var rustFit = 0
    /** Rust runs it (on any thread) when MediaCodec starts or stops rendering into the Surface. */
    private val rustDirectListener = Runnable { mainHandler.post { applyRustDirect() } }
    /** The last `setRustColor` (hdr, transfer, gamut), reapplied after every attach. */
    @Volatile private var rustColor: Triple<Boolean, String, String>? = null
    /** Theatre mode's video rectangle (x, y, w, h in logical pixels), or null for the whole window. */
    private var rect: DoubleArray? = null
    /**
     * A TV (television UI mode or Leanback), as MainActivity decides it: there the display mode
     * follows the video's frame rate even when the switch is not seamless.
     */
    private val tv: Boolean by lazy {
        val uiMode = activity.resources.configuration.uiMode and Configuration.UI_MODE_TYPE_MASK
        uiMode == Configuration.UI_MODE_TYPE_TELEVISION ||
            activity.packageManager.hasSystemFeature(PackageManager.FEATURE_LEANBACK)
    }

    init {
        current = java.lang.ref.WeakReference(this)
        displays.registerDisplayListener(this, mainHandler)
        // Warm the decoder catalog off the main thread so the first Rust attach doesn't pay for it.
        if (bridgeLoaded) onMpv { registerCodecsOnce() }
        // A channel without a task queue dispatches on Android's main thread, like SurfaceHolder.
        channel.setMethodCallHandler { call, result ->
            when (call.method) {
                "attach" -> {
                    val player = call.argument<Number>("handle")?.toLong() ?: 0L
                    attach(player, call.argument<Boolean>("hdrOutput") == true, result)
                }
                // Answered once mpv has let go of the surface (Dart then disposes the player).
                "detach" -> detach { result.success(null) }
                "setMode" -> setMode(
                    call.argument<Boolean>("direct") == true,
                    call.argument<Boolean>("software") == true,
                    result,
                )
                "layout" -> {
                    aspect = call.argument<Number>("aspect")?.toDouble()
                        ?.takeIf { it.isFinite() && it > 0 } ?: 0.0
                    fit = call.argument<String>("fit") ?: "contain"
                    relayout()
                    result.success(null)
                }
                "refresh" -> {
                    if (attachFailed) {
                        result.error("surface_unavailable", "Couldn't attach the Android video surface.", null)
                    } else if (rustMode) {
                        result.success(rustRefresh())
                    } else {
                        refresh(result)
                    }
                }
                "screen" -> result.success(screen().toMap())
                "attachRust" -> attachRust(call.argument<Boolean>("hdrOutput") == true, result)
                "setFit" -> {
                    rustFit = ((call.arguments as? Number)?.toInt() ?: 0).coerceIn(0, 2)
                    if (rustMode) onMpv { if (rustNative) rustCall(Unit) { nativeRustSetFit(rustFit) } }
                    // Direct-to-display output: the SurfaceView itself carries the fit.
                    if (rustMode) applyRustDirect()
                    result.success(true)
                }
                "setRustColor" -> setRustColor(
                    call.argument<Boolean>("hdr") == true,
                    call.argument<String>("transfer") ?: "sdr",
                    call.argument<String>("gamut") ?: "auto",
                    result,
                )
                "setRect" -> {
                    setRect(call.arguments)
                    result.success(true)
                }
                else -> result.notImplemented()
            }
        }
    }

    fun close() {
        displays.unregisterDisplayListener(this)
        channel.setMethodCallHandler(null)
        // Queued after any detach already under way; the executor finishes its work, then stops.
        detach()
        mpvThread.shutdown()
    }

    /**
     * While a video is attached: if Android's main thread (which also runs Flutter's Dart code)
     * stops answering for 8 s, log every Java thread's stack once (tag VeyloWatchdog), so a hang
     * on a device or emulator shows where it is without root.
     */
    private fun startWatchdog() {
        if (watching) return
        watching = true
        val generation = ++watchdogGeneration
        mainBeat = SystemClock.uptimeMillis()
        Thread({
            var reported = false
            while (watching && generation == watchdogGeneration) {
                mainHandler.post { mainBeat = SystemClock.uptimeMillis() }
                runCatching { Thread.sleep(2_000) }
                val now = SystemClock.uptimeMillis()
                val stalled = now - mainBeat
                val busy = mpvBusySince.let { if (it == 0L) 0L else now - it }
                if ((stalled > 8_000 || busy > 8_000) && !reported) {
                    reported = true
                    Log.e(WATCHDOG, "main thread stalled for $stalled ms, mpv call running for $busy ms")
                    for ((thread, stack) in Thread.getAllStackTraces()) {
                        if (stack.isEmpty()) continue
                        Log.e(WATCHDOG, "\"${thread.name}\" ${thread.state}\n" + stack.joinToString("\n") { "    at $it" })
                    }
                } else if (stalled < 4_000 && busy < 4_000) {
                    reported = false
                }
            }
        }, "veylo-watchdog").apply { isDaemon = true }.start()
    }

    @Volatile private var mpvBusySince = 0L

    private fun onMpvBusy(work: () -> Unit) {
        mpvBusySince = SystemClock.uptimeMillis()
        try { work() } finally { mpvBusySince = 0L }
    }

    /** Runs [work] on the mpv thread (in order, never on the main thread); false once it is shut down. */
    private fun onMpv(work: () -> Unit): Boolean =
        runCatching { mpvThread.execute { onMpvBusy(work) } }.isSuccess

    /** Runs [work] on the mpv thread and waits for it (and everything queued before it); false on timeout. */
    private fun onMpvThreadAndWait(timeoutMs: Long, work: () -> Unit): Boolean =
        runCatching {
            mpvThread.submit { onMpvBusy(work) }.get(timeoutMs, java.util.concurrent.TimeUnit.MILLISECONDS)
        }.onFailure { Log.w(TAG, "the video still holds the surface after $timeoutMs ms") }.isSuccess

    private fun attach(player: Long, hdr: Boolean, reply: MethodChannel.Result) {
        if (handle == player && player != 0L && hdrOutput == hdr && !attachFailed) {
            if (surfaceAttached) {
                reply.success(attachResult(true))
            } else {
                attachReplies.add(reply)
                scheduleAttachTimeout()
            }
            return
        }
        if (handle != 0L || rustMode) {
            // A previous video is still attached: release it first, then attach this one.
            detach { attach(player, hdr, reply) }
            return
        }
        val content = activity.findViewById<FrameLayout>(android.R.id.content)
        Log.i(TAG, "attach (hdrOutput=$hdr)")
        if (content == null || player == 0L || !prepare(player)) {
            Log.w(TAG, "attach refused: content=${content != null} prepared=false")
            reply.success(attachResult(false))
            return
        }

        attachReplies.add(reply)
        handle = player
        hdrOutput = hdr
        path = PATH
        startWatchdog()
        addSurface(content)
    }

    /** The black box and its SurfaceView, behind Flutter's view in [content]. */
    private fun addSurface(content: FrameLayout) {
        val box = FrameLayout(activity).apply { setBackgroundColor(Color.BLACK) }
        val surface = SurfaceView(activity)
        frame = box
        view = surface
        surface.holder.addCallback(this)
        box.addView(surface, FrameLayout.LayoutParams(MATCH, MATCH, Gravity.CENTER))
        box.addOnLayoutChangeListener { _, left, top, right, bottom, oldLeft, oldTop, oldRight, oldBottom ->
            if (right - left != oldRight - oldLeft || bottom - top != oldBottom - oldTop) relayout()
        }
        // Dart waits for this reply before opening the file. If Android can't create the
        // surface (for example, when the activity leaves the foreground), allow texture fallback.
        scheduleAttachTimeout()
        content.addView(box, 0, rectParams())
    }

    /**
     * Attaches the native Rust player (`attachRust`): the same SurfaceView below Flutter, handed to
     * Rust once it exists. Answers `{"ok", "path": "android-surface-rust"}` when Rust has it, or
     * `ok: false` (Dart falls back) if it can't attach in time.
     */
    private fun attachRust(hdr: Boolean, reply: MethodChannel.Result) {
        if (rustMode && hdrOutput == hdr && !attachFailed && !detaching) {
            if (surfaceAttached) {
                reply.success(attachResult(true))
            } else {
                attachReplies.add(reply)
                scheduleAttachTimeout()
            }
            return
        }
        if (handle != 0L || rustMode) {
            // A previous video (mpv or Rust) is still attached: release it first.
            detach { attachRust(hdr, reply) }
            return
        }
        val content = activity.findViewById<FrameLayout>(android.R.id.content)
        Log.i(TAG, "attach rust (hdrOutput=$hdr)")
        if (content == null || !bridgeLoaded) {
            Log.w(TAG, "rust attach refused: content=${content != null} bridge=$bridgeLoaded")
            reply.success(mapOf("ok" to false, "path" to RUST_PATH, "error" to "Android video output is unavailable."))
            return
        }
        // Off the main thread (MediaCodecList can take a while), and before the attach queued later.
        onMpv { registerCodecsOnce() }
        attachReplies.add(reply)
        rustMode = true
        hdrOutput = hdr
        path = RUST_PATH
        startWatchdog()
        addSurface(content)
    }

    private fun scheduleAttachTimeout() {
        val timeoutMs = if (rustMode) RUST_ATTACH_TIMEOUT_MS else ATTACH_TIMEOUT_MS
        if (attachReplies.size == 1) mainHandler.postDelayed(attachTimeout, timeoutMs)
    }

    private fun completeAttach(ok: Boolean) {
        mainHandler.removeCallbacks(attachTimeout)
        attachReplies.forEach { it.success(attachResult(ok)) }
        attachReplies.clear()
    }

    private fun attachResult(ok: Boolean): Map<String, Any> =
        if (ok) mapOf("ok" to true, "path" to path)
        else mapOf("ok" to false, "path" to path, "error" to "Android video output is unavailable.")

    private fun prepare(player: Long): Boolean = try {
        bridgeLoaded && nativePrepare(player)
    } catch (_: LinkageError) {
        false
    }

    private val detachWaiters = mutableListOf<() -> Unit>()

    /**
     * Releases the video. mpv's vo=null never finishes while its Surface is alive (mpv's render
     * thread waits on that Surface), so, as mpv-android does, the Surface goes first: removing the
     * SurfaceView destroys it, [surfaceDestroyed] releases mpv, and once mpv has let go (on the
     * mpv thread, never blocking the main thread for long) the state resets and [done] runs.
     */
    private fun detach(done: (() -> Unit)? = null) {
        if (handle == 0L && !rustMode) { done?.invoke(); return }
        if (done != null) detachWaiters.add(done)
        if (detaching) return
        detaching = true
        val player = handle
        val rust = rustMode
        Log.i(TAG, if (rust) "detach rust" else "detach")
        // surfaceDestroyed runs inside removeView (the holder callback is still registered).
        frame?.let { (it.parent as? FrameLayout)?.removeView(it) }
        onMpv {
            // Both are no-ops when surfaceDestroyed already released the Surface.
            if (rust) rustDetachNative() else nativeDetach(player)
            mainHandler.post { finishDetach(player, rust) }
        }
    }

    private var detaching = false

    private fun finishDetach(player: Long, rust: Boolean) {
        detaching = false
        if (handle == player && rustMode == rust) removeViews()
        val waiters = detachWaiters.toList()
        detachWaiters.clear()
        waiters.forEach { it() }
    }

    private fun removeViews() {
        view?.holder?.removeCallback(this)
        frame?.let { (it.parent as? FrameLayout)?.removeView(it) }
        view = null
        frame = null
        handle = 0L
        watching = false
        surfaceAttached = false
        attachFailed = false
        hdrOutput = false
        direct = false
        software = false
        aspect = 0.0
        fit = "contain"
        rustMode = false
        // The fit is the viewer's choice and carries over; the colour belongs to the last video.
        rustColor = null
        rect = null
        completeAttach(false)
    }

    private fun setMode(requestedDirect: Boolean, software: Boolean, reply: MethodChannel.Result) {
        if (handle == 0L || attachFailed) { reply.success(false); return }
        // Dart decides (HDR only to a panel that shows it, SDR whenever mpv needn't draw); the
        // emulator's virtual decoders can't take direct output.
        val direct = requestedDirect && !EMULATOR
        if (this.direct == direct && this.software == software) { reply.success(true); return }
        val (previousDirect, previousSoftware) = this.direct to this.software
        this.direct = direct
        this.software = software
        relayout()
        if (!surfaceAttached) { reply.success(true); return }
        val player = handle
        onMpv {
            val ok = nativeSetMode(player, direct, software || EMULATOR)
            if (!ok) nativeSetMode(player, previousDirect, previousSoftware || EMULATOR)
            mainHandler.post {
                if (!ok && handle == player) {
                    this.direct = previousDirect
                    this.software = previousSoftware
                    relayout()
                }
                reply.success(ok)
            }
        }
    }

    private fun relayout() {
        val box = frame ?: return
        val surface = view ?: return
        val params = surface.layoutParams as FrameLayout.LayoutParams
        var width = MATCH
        var height = MATCH
        // Only MediaCodec's direct output stretches to the Surface; mpv's renderer letterboxes
        // (keepaspect, panscan) itself, so the Surface keeps the window's size and rarely resizes.
        if (direct && aspect > 0 && box.width > 0 && box.height > 0 && fit != "fill") {
            val boxIsWider = box.width.toDouble() / box.height > aspect
            if (boxIsWider == (fit != "cover")) {
                height = box.height
                width = dimension(height * aspect)
            } else {
                width = box.width
                height = dimension(width / aspect)
            }
        }
        if (params.width != width || params.height != height) {
            params.width = width
            params.height = height
            surface.layoutParams = params
        }
    }

    private fun dimension(pixels: Double): Int = pixels.roundToInt().coerceIn(1, View.MEASURED_SIZE_MASK)

    override fun surfaceCreated(holder: SurfaceHolder) {
        if (holder === view?.holder) applyFrameRate()
        val size = holder.surfaceFrame
        attachSurface(holder, size.width(), size.height())
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        if (holder !== view?.holder) return
        // A resized or re-created buffer queue (PiP, the background, theatre mode) keeps the vote.
        applyFrameRate()
        if (surfaceAttached && rustMode) {
            onMpv { if (rustNative) rustCall(Unit) { nativeRustResize(width, height) } }
        } else if (surfaceAttached) {
            val player = handle
            onMpv { nativeResize(player, width, height) }
        } else {
            attachSurface(holder, width, height)
        }
    }

    private var attaching = false

    private fun attachSurface(holder: SurfaceHolder, width: Int, height: Int) {
        if (holder !== view?.holder || surfaceAttached || attaching || attachFailed || detaching ||
            width <= 0 || height <= 0 || !holder.surface.isValid
        ) return
        if (rustMode) {
            attachRustSurface(holder, width, height)
            return
        }
        attaching = true
        val player = handle
        val surface = holder.surface
        val direct = this.direct
        val software = this.software
        onMpv {
            val ok = nativeAttach(player, surface, width, height, direct, software || EMULATOR)
            Log.i(TAG, "surface ${width}x$height attached=$ok (direct=$direct software=$software)")
            mainHandler.post {
                attaching = false
                // Detached or replaced meanwhile: detach() already released mpv's hold on it.
                if (handle != player || holder !== view?.holder) return@post
                surfaceAttached = ok
                attachFailed = !ok
                if (attachFailed && attachReplies.isNotEmpty()) {
                    detach()
                    return@post
                }
                completeAttach(ok)
                // The mode may have changed while the surface attached.
                if (ok && (this.direct != direct || this.software != software)) {
                    val (d, s) = this.direct to this.software
                    onMpv { nativeSetMode(player, d, s || EMULATOR) }
                }
                changed()
            }
        }
    }

    /** Hands the Surface to the Rust player on [mpvThread]; answers the pending attach replies. */
    private fun attachRustSurface(holder: SurfaceHolder, width: Int, height: Int) {
        attaching = true
        val surface = holder.surface
        val hdr = hdrOutput
        val refreshHz = displayRefreshRate()
        val panel = screen()
        onMpv {
            val ok = rustCall(false) { nativeRustAttach(surface, width, height, hdr) }
            rustNative = ok
            if (ok) {
                // A new Surface (after PiP or the background) gets the current fit and colour.
                rustCall(Unit) { nativeRustSetFit(rustFit) }
                rustColor?.let { (h, t, g) -> rustCall(null) { nativeRustSetColor(h, t, g) } }
                rustCall(Unit) { nativeRustSetRefreshRate(refreshHz) }
                // For the choice of direct-to-display output, and its layout updates.
                rustCall(Unit) { nativeRustSetDisplayHdr(panel.hdr10, panel.hlg) }
                rustCall(Unit) { nativeRustSetDirectListener(rustDirectListener) }
            }
            Log.i(TAG, "rust surface ${width}x$height attached=$ok (hdrOutput=$hdr)")
            mainHandler.post {
                attaching = false
                // Detached or replaced meanwhile: detach() already released the Surface.
                if (!rustMode || holder !== view?.holder) return@post
                surfaceAttached = ok
                attachFailed = !ok
                if (attachFailed && attachReplies.isNotEmpty()) {
                    detach()
                    return@post
                }
                completeAttach(ok)
                // A resize during the attach (immersive mode hiding the nav bar) went to
                // attachSurface and was dropped: hand Rust the current size.
                val frame = holder.surfaceFrame
                if (ok && frame.width() > 0 && frame.height() > 0 &&
                    (frame.width() != width || frame.height() != height)
                ) {
                    onMpv { if (rustNative) rustCall(Unit) { nativeRustResize(frame.width(), frame.height()) } }
                }
                changed()
            }
        }
    }

    /**
     * Direct-to-display output (MediaCodec renders into the Surface, nothing is drawn): MediaCodec
     * scales its pictures to the whole Surface, so the SurfaceView takes the picture's aspect and
     * the fit, as for mpv's direct output; the whole box again once the GPU draws. Main thread.
     */
    private fun applyRustDirect() {
        if (!rustMode) return
        val status = rustCall<LongArray?>(null) { nativeRustStatus() }
        val on = (status?.getOrNull(4) ?: 0L) != 0L
        val width = status?.getOrNull(5) ?: 0L
        val height = status?.getOrNull(6) ?: 0L
        direct = on
        aspect = if (on && width > 0L && height > 0L) width.toDouble() / height.toDouble() else 0.0
        fit = when (rustFit) {
            1 -> "cover"
            2 -> "fill"
            else -> "contain"
        }
        relayout()
    }

    /** Releases the Surface from the Rust player (bounded on the Rust side); safe to repeat. */
    private fun rustDetachNative() {
        rustCall(Unit) { nativeRustDetach() }
        rustNative = false
    }

    /** Runs a `nativeRust*` call, or answers [fallback] if the bridge lacks it or it throws. */
    private inline fun <T> rustCall(fallback: T, call: () -> T): T = try {
        call()
    } catch (e: Throwable) {
        Log.w(TAG, "rust video call failed: ${e.javaClass.simpleName}")
        fallback
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        if (holder !== view?.holder) return
        if (rustMode) {
            Log.i(TAG, "rust surface destroyed")
            // Android may abandon the Surface once this returns: Rust lets go of it first (after
            // any attach still queued for it). If the thread is stuck, release it from here.
            if (!onMpvThreadAndWait(SURFACE_RELEASE_WAIT_MS) { rustDetachNative() }) rustDetachNative()
            surfaceAttached = false
            attachFailed = false
            return
        }
        Log.i(TAG, "surface destroyed")
        // Android can release the Surface as soon as this callback returns: wait until mpv (and
        // any attach still queued for this Surface) has let go of it, but not forever: if mpv's
        // render thread is still blocked on the Surface, it returns once Android abandons it.
        val player = handle
        onMpvThreadAndWait(SURFACE_RELEASE_WAIT_MS) { nativeDetach(player) }
        surfaceAttached = false
        attachFailed = false
    }

    override fun onDisplayAdded(displayId: Int) = changed()
    override fun onDisplayRemoved(displayId: Int) = changed()
    override fun onDisplayChanged(displayId: Int) {
        if (displayId != currentDisplay()?.displayId) return
        // A refresh rate switch (frame-rate matching) reaches the Rust player's stamps too.
        if (rustMode) {
            val hz = displayRefreshRate()
            onMpv { if (rustNative) rustCall(Unit) { nativeRustSetRefreshRate(hz) } }
        }
        changed()
    }

    /** The current display's refresh rate in Hz, or 0 when unknown. Main thread. */
    private fun displayRefreshRate(): Float =
        currentDisplay()?.refreshRate?.takeIf { it.isFinite() && it > 0f } ?: 0f

    private fun changed() = channel.invokeMethod("changed", null)

    @Suppress("DEPRECATION")
    private fun currentDisplay(): Display? =
        if (Build.VERSION.SDK_INT >= 30) activity.display else activity.windowManager.defaultDisplay

    @Suppress("DEPRECATION")
    private fun screen(): Screen {
        val capabilities = currentDisplay()?.hdrCapabilities
        val peak = capabilities?.desiredMaxLuminance ?: 0f
        return Screen(
            capabilities?.supportedHdrTypes ?: intArrayOf(),
            if (peak.isFinite() && peak > 0f) peak.roundToInt() else 0,
        )
    }

    private fun refresh(reply: MethodChannel.Result) {
        val screen = screen()
        val (player, direct, attached) = Triple(handle, this.direct, surfaceAttached)
        fun answer(transfer: String) {
            val hdr = attached && direct && when (transfer) {
                "pq" -> screen.hdr10
                "hlg" -> screen.hlg
                else -> false
            }
            reply.success(mapOf("hdr" to hdr, "transfer" to transfer, "peakNits" to screen.peakNits, "framesPresented" to -1))
        }
        if (!direct || !attached) { answer("bt.1886"); return }
        onMpv {
            val transfer = nativeTransfer(player).orEmpty()
            mainHandler.post { answer(transfer) }
        }
    }

    /** The Rust player's picture state: an atomic read on the Rust side, so no thread hop. */
    private fun rustRefresh(): Map<String, Any> {
        val status = rustCall<LongArray?>(null) { nativeRustStatus() }
        val hdr = (status?.getOrNull(0) ?: 0L) != 0L
        val transfer = when (status?.getOrNull(1)) {
            1L -> "pq"
            2L -> "hlg"
            else -> "bt.1886"
        }
        val peak = status?.getOrNull(2)?.takeIf { it > 0 }?.coerceAtMost(Int.MAX_VALUE.toLong())?.toInt()
            ?: screen().peakNits
        val frames = status?.getOrNull(3) ?: -1L
        return mapOf("hdr" to hdr, "transfer" to transfer, "peakNits" to peak, "framesPresented" to frames)
    }

    /** Tells the Rust player what the picture is; answers what the display now shows. */
    private fun setRustColor(hdr: Boolean, transfer: String, gamut: String, reply: MethodChannel.Result) {
        rustColor = Triple(hdr, transfer, gamut)
        if (!rustMode) { reply.success(SDR_COLOR); return }
        val queued = onMpv {
            val json = rustCall<String?>(null) { nativeRustSetColor(hdr, transfer, gamut) }
            val result = parseColor(json)
            mainHandler.post { reply.success(result) }
        }
        if (!queued) reply.success(SDR_COLOR)
    }

    private fun parseColor(json: String?): Map<String, Any> {
        if (json.isNullOrBlank()) return SDR_COLOR
        return try {
            val o = JSONObject(json)
            mapOf(
                "hdrActive" to o.optBoolean("hdrActive", false),
                "p3Active" to o.optBoolean("p3Active", false),
                "wideGamut" to o.optBoolean("wideGamut", false),
                "transfer" to o.optString("transfer", "bt.1886").ifEmpty { "bt.1886" },
            )
        } catch (_: Exception) {
            SDR_COLOR
        }
    }

    /** `setRect`: null for the whole window, else `{x, y, w, h}` in logical pixels (theatre mode). */
    private fun setRect(arguments: Any?) {
        val map = arguments as? Map<*, *>
        rect = map?.let {
            val values = listOf("x", "y", "w", "h").map { key -> (it[key] as? Number)?.toDouble() }
            val (x, y, w, h) = values
            if (x == null || y == null || w == null || h == null || values.any { v -> !v!!.isFinite() } ||
                w <= 0 || h <= 0
            ) null else doubleArrayOf(x, y, w, h)
        }
        val box = frame ?: return
        val params = rectParams()
        val old = box.layoutParams as? FrameLayout.LayoutParams
        if (old == null || old.width != params.width || old.height != params.height ||
            old.leftMargin != params.leftMargin || old.topMargin != params.topMargin
        ) {
            box.layoutParams = params
        }
    }

    /** The box's layout: the whole window, or [rect] scaled to physical pixels. */
    private fun rectParams(): FrameLayout.LayoutParams {
        val r = rect ?: return FrameLayout.LayoutParams(MATCH, MATCH)
        val density = activity.resources.displayMetrics.density.toDouble()
        return FrameLayout.LayoutParams(dimension(r[2] * density), dimension(r[3] * density)).apply {
            gravity = Gravity.TOP or Gravity.START
            leftMargin = (r[0] * density).roundToInt()
            topMargin = (r[1] * density).roundToInt()
        }
    }

    /**
     * Gives the Rust player the device's video decoders once per process (MediaCodecList, no
     * secure ones), so it picks a codec by name deterministically. Never throws.
     */
    private fun registerCodecsOnce() {
        if (codecsRegistered) return
        codecsRegistered = true
        try {
            val codecs = JSONArray()
            for (info in MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos) {
                if (info.isEncoder || info.name.endsWith(".secure", ignoreCase = true)) continue
                val hardware = isHardware(info)
                for (type in info.supportedTypes) {
                    if (!type.startsWith("video/", ignoreCase = true)) continue
                    val caps = try { info.getCapabilitiesForType(type) } catch (_: Exception) { continue }
                    val video = caps.videoCapabilities
                    codecs.put(
                        JSONObject()
                            .put("name", info.name)
                            .put("mime", type.lowercase())
                            .put("hardware", hardware)
                            .put("supports10bit", supports10Bit(type, caps))
                            .put("maxWidth", video?.supportedWidths?.upper ?: 0)
                            .put("maxHeight", video?.supportedHeights?.upper ?: 0),
                    )
                }
            }
            nativeRustRegisterCodecs(codecs.toString(), EMULATOR)
            Log.i(TAG, "registered ${codecs.length()} video decoders (emulator=$EMULATOR)")
        } catch (e: Throwable) {
            Log.w(TAG, "video decoder list unavailable: ${e.javaClass.simpleName}")
        }
    }

    private fun isHardware(info: MediaCodecInfo): Boolean {
        if (Build.VERSION.SDK_INT >= 29) return info.isHardwareAccelerated && !info.isSoftwareOnly
        val name = info.name.lowercase()
        return !(name.startsWith("omx.google.") || name.startsWith("c2.android.") ||
            name.startsWith("omx.ffmpeg.") || name.contains(".sw.") || name.endsWith(".sw") ||
            name.contains("ffmpeg") || name.contains("avcodec"))
    }

    /** A 10-bit profile for [mime] (numeric CodecProfileLevel values, valid on every API level). */
    private fun supports10Bit(mime: String, caps: MediaCodecInfo.CodecCapabilities): Boolean {
        val tenBit = when (mime.lowercase()) {
            "video/hevc" -> intArrayOf(0x2, 0x1000, 0x2000) // Main10, Main10HDR10, Main10HDR10Plus
            "video/x-vnd.on2.vp9" -> intArrayOf(0x4, 0x8, 0x1000, 0x2000, 0x4000, 0x8000) // Profile 2/3 (HDR)
            "video/av01" -> intArrayOf(0x2, 0x1000, 0x2000) // Main10, Main10HDR10, Main10HDR10Plus
            "video/avc" -> intArrayOf(0x10) // High10
            else -> return false
        }
        return caps.profileLevels.orEmpty().any { it.profile in tenBit }
    }

    private class Screen(types: IntArray, val peakNits: Int) {
        val hdr10 = Display.HdrCapabilities.HDR_TYPE_HDR10 in types
        val hlg = Display.HdrCapabilities.HDR_TYPE_HLG in types
        private val hdr10Plus = Display.HdrCapabilities.HDR_TYPE_HDR10_PLUS in types
        private val dolbyVision = Display.HdrCapabilities.HDR_TYPE_DOLBY_VISION in types

        fun toMap() = mapOf(
            "known" to true,
            "hdr10" to hdr10,
            "hlg" to hlg,
            "hdr10Plus" to hdr10Plus,
            "dolbyVision" to dolbyVision,
            "peakNits" to peakNits,
            "headroom" to 0.0,
        )
    }

    private external fun nativePrepare(handle: Long): Boolean
    private external fun nativeAttach(
        handle: Long,
        surface: Surface,
        width: Int,
        height: Int,
        direct: Boolean,
        software: Boolean,
    ): Boolean
    private external fun nativeResize(handle: Long, width: Int, height: Int)
    private external fun nativeDetach(handle: Long)
    private external fun nativeSetMode(handle: Long, direct: Boolean, software: Boolean): Boolean
    private external fun nativeTransfer(handle: Long): String?

    // The native Rust player (apps/veylo-flutter/rust/src/android_rust_video.rs).
    private external fun nativeRustRegisterCodecs(json: String, emulator: Boolean)
    private external fun nativeRustAttach(surface: Surface, width: Int, height: Int, hdrOutput: Boolean): Boolean
    private external fun nativeRustResize(width: Int, height: Int)
    private external fun nativeRustSetFit(fit: Int)
    /** JSON `{"hdrActive","p3Active","wideGamut","transfer"}`, or null. */
    private external fun nativeRustSetColor(hdr: Boolean, transfer: String, gamut: String): String?
    /**
     * `[hdr (0/1), transfer (0 sdr, 1 pq, 2 hlg), peakNits, framesPresented, direct (0/1),
     * pictureWidth, pictureHeight]`: an atomic read (an older bridge sends only the first four).
     */
    private external fun nativeRustStatus(): LongArray?
    private external fun nativeRustDetach()
    /** The display's refresh rate in Hz (0 = unknown) for presentation stamps and diagnostics. */
    private external fun nativeRustSetRefreshRate(hz: Float)
    /** The display's HDR formats, for the Rust player's choice of video output. */
    private external fun nativeRustSetDisplayHdr(hdr10: Boolean, hlg: Boolean)
    /** [listener] runs (on any thread) when MediaCodec takes or gives back the Surface; null clears. */
    private external fun nativeRustSetDirectListener(listener: Runnable?)

    /**
     * The video's frame rate for the display (Android 11+), so 24p content can get a 24 Hz mode.
     * TVs (Android 12+) switch even when the switch is not seamless (a brief blank on HDMI), the
     * way dedicated players match frame rates; the user's "match content frame rate" setting
     * still decides. Phones and tablets only take seamless switches. Applied whenever the Surface
     * appears or changes (surfaceCreated, surfaceChanged) and whenever the rate does; VeyloMedia
     * also asks the window for a matching display mode, for vendors that drop Surface votes.
     */
    private fun applyFrameRate() {
        val surface = view?.holder?.surface ?: return
        if (!surface.isValid || Build.VERSION.SDK_INT < 30) return
        val rate = frameRate
        runCatching {
            if (Build.VERSION.SDK_INT >= 31) {
                val strategy =
                    if (tv) Surface.CHANGE_FRAME_RATE_ALWAYS else Surface.CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS
                surface.setFrameRate(rate, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE, strategy)
            } else {
                surface.setFrameRate(rate, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
            }
        }
    }

    companion object {
        @Volatile private var frameRate = 0f
        private var current: java.lang.ref.WeakReference<VeyloVideo>? = null

        /** From VeyloMedia (the player's frame rate, 0 to clear): applied to the video's own Surface. */
        @JvmStatic
        fun setVideoFrameRate(rate: Float) {
            frameRate = if (rate.isFinite() && rate > 0f) rate else 0f
            current?.get()?.let { video -> video.mainHandler.post { video.applyFrameRate() } }
        }

        const val PATH = "android-surface"
        const val RUST_PATH = "android-surface-rust"
        private val SDR_COLOR: Map<String, Any> =
            mapOf("hdrActive" to false, "p3Active" to false, "wideGamut" to false, "transfer" to "bt.1886")
        /** The decoder list went to Rust (once per process; only touched on the video thread). */
        @Volatile private var codecsRegistered = false
        const val WATCHDOG = "VeyloWatchdog"
        const val TAG = "VeyloVideo"
        const val SURFACE_RELEASE_WAIT_MS = 1_500L

        /**
         * An Android emulator: its virtual MediaCodec decoders (goldfish/ranchu) hang on release and
         * lack 10-bit, AV1 and MPEG-2, so mpv decodes in software there, as media_kit's own video
         * output does on emulators. Real devices keep MediaCodec.
         */
        val EMULATOR: Boolean by lazy {
            Build.HARDWARE in setOf("goldfish", "ranchu") || Build.FINGERPRINT.startsWith("generic") ||
                Build.FINGERPRINT.contains("emulator") || Build.MODEL.contains("Android SDK built for") ||
                Build.PRODUCT.startsWith("sdk") || Build.PRODUCT.contains("_sdk")
        }
        const val ATTACH_TIMEOUT_MS = 2_000L
        /** Longer than Rust's 2 s EGL startup budget so slow devices don't time out mid-attach. */
        const val RUST_ATTACH_TIMEOUT_MS = 4_000L
        const val MATCH = FrameLayout.LayoutParams.MATCH_PARENT

        val bridgeLoaded = try {
            System.loadLibrary("veylo_bridge")
            true
        } catch (_: LinkageError) {
            false
        }
    }
}
