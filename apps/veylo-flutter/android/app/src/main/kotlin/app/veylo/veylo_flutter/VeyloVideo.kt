package app.veylo.veylo_flutter

import android.app.Activity
import android.graphics.Color
import android.hardware.display.DisplayManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.view.Display
import android.view.Gravity
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.widget.FrameLayout
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel
import kotlin.math.roundToInt

/** Owns the Android video surface below Flutter, including when the activity enters PiP. */
internal class VeyloVideo(
    private val activity: Activity,
    messenger: BinaryMessenger,
) : SurfaceHolder.Callback, DisplayManager.DisplayListener {
    private val channel = MethodChannel(messenger, "veylo/video")
    private val displays = activity.getSystemService(DisplayManager::class.java)
    private val mainHandler = Handler(Looper.getMainLooper())
    private val attachReplies = mutableListOf<MethodChannel.Result>()
    private val attachTimeout = Runnable { detach() }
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
        displays.registerDisplayListener(this, mainHandler)
        // A channel without a task queue dispatches on Android's main thread, like SurfaceHolder.
        channel.setMethodCallHandler { call, result ->
            when (call.method) {
                "attach" -> {
                    val player = call.argument<Number>("handle")?.toLong() ?: 0L
                    attach(player, call.argument<Boolean>("hdrOutput") == true, result)
                }
                "detach" -> {
                    detach()
                    result.success(null)
                }
                "setMode" -> result.success(
                    setMode(
                        call.argument<Boolean>("direct") == true,
                        call.argument<Boolean>("software") == true,
                    ),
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
                        result.success(refresh())
                    }
                }
                "screen" -> result.success(screen().toMap())
                else -> result.notImplemented()
            }
        }
    }

    fun close() {
        detach()
        displays.unregisterDisplayListener(this)
        channel.setMethodCallHandler(null)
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
        detach()
        val content = activity.findViewById<FrameLayout>(android.R.id.content)
        if (content == null || player == 0L || !prepare(player)) {
            reply.success(attachResult(false))
            return
        }

        attachReplies.add(reply)
        handle = player
        hdrOutput = hdr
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

    private fun detach() {
        if (handle == 0L) return
        nativeDetach(handle)
        view?.holder?.removeCallback(this)
        frame?.let { (it.parent as? FrameLayout)?.removeView(it) }
        view = null
        frame = null
        handle = 0L
        surfaceAttached = false
        attachFailed = false
        hdrOutput = false
        direct = false
        software = false
        aspect = 0.0
        fit = "contain"
        completeAttach(false)
    }

    private fun setMode(requestedDirect: Boolean, software: Boolean): Boolean {
        if (handle == 0L || attachFailed) return false
        val direct = requestedDirect && hdrOutput
        if (this.direct == direct && this.software == software) return true
        if (surfaceAttached && !nativeSetMode(handle, direct, software)) {
            nativeSetMode(handle, this.direct, this.software)
            return false
        }
        this.direct = direct
        this.software = software
        return true
    }

    private fun relayout() {
        val box = frame ?: return
        val surface = view ?: return
        val params = surface.layoutParams as FrameLayout.LayoutParams
        var width = MATCH
        var height = MATCH
        if (aspect > 0 && box.width > 0 && box.height > 0 && fit != "fill") {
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
        val size = holder.surfaceFrame
        attachSurface(holder, size.width(), size.height())
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        if (holder !== view?.holder) return
        if (surfaceAttached) nativeResize(handle, width, height)
        else attachSurface(holder, width, height)
    }

    private fun attachSurface(holder: SurfaceHolder, width: Int, height: Int) {
        if (holder !== view?.holder || surfaceAttached || attachFailed ||
            width <= 0 || height <= 0 || !holder.surface.isValid
        ) return
        surfaceAttached = nativeAttach(handle, holder.surface, width, height, direct, software)
        attachFailed = !surfaceAttached
        if (attachFailed && attachReplies.isNotEmpty()) {
            // Leave SurfaceHolder's callback before removing the view.
            mainHandler.post(attachTimeout)
            return
        }
        completeAttach(surfaceAttached)
        changed()
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        if (holder !== view?.holder) return
        // Android can release the Surface as soon as this callback returns.
        nativeDetach(handle)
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

    private fun refresh(): Map<String, Any> {
        val screen = screen()
        val transfer = if (direct) nativeTransfer(handle).orEmpty() else "bt.1886"
        val hdr = surfaceAttached && direct && when (transfer) {
            "pq" -> screen.hdr10
            "hlg" -> screen.hlg
            else -> false
        }
        return mapOf("hdr" to hdr, "transfer" to transfer, "peakNits" to screen.peakNits, "framesPresented" to -1)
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

    private companion object {
        const val PATH = "android-surface"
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
