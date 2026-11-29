package app.veylo.veylo_flutter

import android.app.Activity
import android.graphics.Color
import android.hardware.display.DisplayManager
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

    init {
        current = java.lang.ref.WeakReference(this)
        displays.registerDisplayListener(this, mainHandler)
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
                    } else {
                        refresh(result)
                    }
                }
                "screen" -> result.success(screen().toMap())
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

    /** Runs [work] on the mpv thread (in order, never on the main thread). */
    private fun onMpv(work: () -> Unit) {
        runCatching { mpvThread.execute { onMpvBusy(work) } }
    }

    /** Runs [work] on the mpv thread and waits for it (and everything queued before it). */
    private fun onMpvThreadAndWait(timeoutMs: Long, work: () -> Unit) {
        runCatching {
            mpvThread.submit { onMpvBusy(work) }.get(timeoutMs, java.util.concurrent.TimeUnit.MILLISECONDS)
        }.onFailure { Log.w(TAG, "mpv still holds the surface after $timeoutMs ms") }
    }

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
        if (handle != 0L) {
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
        startWatchdog()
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
        content.addView(box, 0, FrameLayout.LayoutParams(MATCH, MATCH))
    }

    private fun scheduleAttachTimeout() {
        if (attachReplies.size == 1) mainHandler.postDelayed(attachTimeout, ATTACH_TIMEOUT_MS)
    }

    private fun completeAttach(ok: Boolean) {
        mainHandler.removeCallbacks(attachTimeout)
        attachReplies.forEach { it.success(attachResult(ok)) }
        attachReplies.clear()
    }

    private fun attachResult(ok: Boolean): Map<String, Any> =
        if (ok) mapOf("ok" to true, "path" to PATH)
        else mapOf("ok" to false, "path" to PATH, "error" to "Android video output is unavailable.")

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
        if (handle == 0L) { done?.invoke(); return }
        if (done != null) detachWaiters.add(done)
        if (detaching) return
        detaching = true
        val player = handle
        Log.i(TAG, "detach")
        // surfaceDestroyed runs inside removeView (the holder callback is still registered).
        frame?.let { (it.parent as? FrameLayout)?.removeView(it) }
        onMpv {
            nativeDetach(player) // a no-op when surfaceDestroyed already released it
            mainHandler.post { finishDetach(player) }
        }
    }

    private var detaching = false

    private fun finishDetach(player: Long) {
        detaching = false
        if (handle == player) removeViews()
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
        if (surfaceAttached) {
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
        attaching = true
        val player = handle
        val surface = holder.surface
        val direct = this.direct
        val software = this.software
        onMpv {
            val ok = nativeAttach(player, surface, width, height, direct, software || EMULATOR)
            if (ok && EMULATOR) nativeLightweight(player)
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

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        if (holder !== view?.holder) return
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
        if (displayId == currentDisplay()?.displayId) changed()
    }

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
    private external fun nativeLightweight(handle: Long)
    private external fun nativeDetach(handle: Long)
    private external fun nativeSetMode(handle: Long, direct: Boolean, software: Boolean): Boolean
    private external fun nativeTransfer(handle: Long): String?

    /** The video's frame rate for the display (Android 11+), so 24p content can get a 24 Hz mode. */
    private fun applyFrameRate() {
        val surface = view?.holder?.surface ?: return
        if (!surface.isValid || Build.VERSION.SDK_INT < 30) return
        val rate = frameRate
        runCatching {
            if (Build.VERSION.SDK_INT >= 31) {
                surface.setFrameRate(rate, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE, Surface.CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS)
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
        const val MATCH = FrameLayout.LayoutParams.MATCH_PARENT

        val bridgeLoaded = try {
            System.loadLibrary("veylo_bridge")
            true
        } catch (_: LinkageError) {
            false
        }
    }
}
