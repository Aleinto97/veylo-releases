package app.veylo.veylo_flutter

import android.app.Activity
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.os.Build
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import io.flutter.embedding.android.FlutterSurfaceView
import io.flutter.embedding.android.FlutterTextureView
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import kotlin.math.abs
import kotlin.math.roundToInt

internal class VeyloMedia private constructor(
    private val activity: Activity,
    private val channel: MethodChannel,
    private val isTv: () -> Boolean,
) {
    companion object {
        fun attach(engine: FlutterEngine, activity: Activity, isTv: () -> Boolean): VeyloMedia {
            val channel = MethodChannel(engine.dartExecutor.binaryMessenger, "veylo/media")
            val media = VeyloMedia(activity, channel, isTv)
            channel.setMethodCallHandler(media::onCall)
            return media
        }
    }

    private val context = activity.applicationContext
    private val audioManager = context.getSystemService(AudioManager::class.java)
    private var owner: Long? = null
    private var focusRequest: AudioFocusRequest? = null
    private var hasFocus = false
    private var pausedByFocus = false
    private var lastPlaying = false
    private var noisyReceiver: BroadcastReceiver? = null
    private var session: MediaSession? = null
    private var title = ""
    private var subtitle = ""
    private var duration = 0L
    private var hasNext = false
    private var hasPrev = false

    private var fps = 0f
    private var surfaceView: SurfaceView? = null
    private var originalDisplayMode: Int? = null

    private val surfaceCallback = object : SurfaceHolder.Callback {
        override fun surfaceCreated(holder: SurfaceHolder) = applySurfaceRate(holder.surface, fps)
        override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) = Unit
        override fun surfaceDestroyed(holder: SurfaceHolder) = Unit
    }

    private fun onCall(call: MethodCall, result: MethodChannel.Result) {
        val token = call.argument<Number>("token")?.toLong()
        if (token == null) {
            result.error("invalid_arguments", "A media session token is required.", null)
            return
        }
        runCatching {
            when (call.method) {
                "start" -> {
                    result.success(start(token, call))
                    return
                }
                "update" -> if (owner == token) update(call)
                "frameRate" -> if (owner == token) {
                    val rate = call.argument<Number>("fps")?.toFloat() ?: 0f
                    setFrameRate(if (rate.isFinite() && rate > 0f) rate else 0f)
                }
                "stop" -> if (owner == token) stop()
                else -> {
                    result.notImplemented()
                    return
                }
            }
        }.onSuccess { result.success(null) }
            .onFailure { result.error("media_unavailable", "Media controls are unavailable.", null) }
    }

    private fun send(command: String) {
        val token = owner ?: return
        channel.invokeMethod("command", mapOf("token" to token, "command" to command))
    }

    private fun onFocusChanged(change: Int) {
        when (change) {
            AudioManager.AUDIOFOCUS_LOSS -> {
                hasFocus = false
                pausedByFocus = false
                send("pause")
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                hasFocus = false
                if (lastPlaying) {
                    pausedByFocus = true
                    send("pause")
                }
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                hasFocus = true
                if (pausedByFocus) {
                    pausedByFocus = false
                    send("play")
                }
            }
        }
        // Android handles ducking and restoring volume with setWillPauseWhenDucked(false).
    }

    private fun requestFocus(): Boolean {
        val manager = audioManager
        hasFocus = if (manager == null) true else runCatching {
            val token = owner
            val request = focusRequest ?: AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                        .build()
                )
                .setWillPauseWhenDucked(false)
                .setOnAudioFocusChangeListener { if (owner == token) onFocusChanged(it) }
                .build()
                .also { focusRequest = it }
            manager.requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
        }.getOrDefault(true)
        return hasFocus
    }

    private fun start(token: Long, call: MethodCall): Boolean {
        stop()
        owner = token
        title = call.argument<String>("title").orEmpty()
        subtitle = call.argument<String>("subtitle").orEmpty()
        duration = 0L
        hasNext = call.argument<Boolean>("hasNext") == true
        hasPrev = call.argument<Boolean>("hasPrev") == true
        lastPlaying = requestFocus()

        runCatching {
            val receiver = object : BroadcastReceiver() {
                override fun onReceive(context: Context, intent: Intent) {
                    if (owner == token && intent.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY) {
                        pausedByFocus = false
                        send("pause")
                    }
                }
            }
            val filter = IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY)
            if (Build.VERSION.SDK_INT >= 33) {
                context.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
            } else {
                context.registerReceiver(receiver, filter)
            }
            noisyReceiver = receiver
        }

        runCatching { startMediaControls(token) }
        return lastPlaying
    }

    private fun startMediaControls(token: Long) {
        val controls = MediaSession(context, "Veylo")
        session = controls
        controls.setCallback(object : MediaSession.Callback() {
            private fun command(value: String, clearsFocusPause: Boolean = false) {
                if (owner != token) return
                if (clearsFocusPause) pausedByFocus = false
                send(value)
            }

            override fun onPlay() {
                if (owner != token) return
                if (hasFocus || requestFocus()) command("play", clearsFocusPause = true)
                else command("pause")
            }
            override fun onPause() = command("pause", clearsFocusPause = true)
            override fun onStop() = command("stop", clearsFocusPause = true)
            override fun onSkipToNext() { if (hasNext) command("next") }
            override fun onSkipToPrevious() { if (hasPrev) command("prev") }
            override fun onSeekTo(pos: Long) = command("seek:${pos.coerceAtLeast(0L)}")
            override fun onFastForward() = command("seek_fwd")
            override fun onRewind() = command("seek_back")
        })
        publishMetadata()
        publishPlaybackState(false, 0, 0f)
        controls.isActive = true
    }

    private fun update(call: MethodCall) {
        val playing = call.argument<Boolean>("playing") == true
        val position = call.argument<Number>("positionMs")?.toLong()?.coerceAtLeast(0L) ?: 0L
        val speed = call.argument<Number>("speed")?.toFloat() ?: 1f
        val newDuration = call.argument<Number>("durationMs")?.toLong()?.coerceAtLeast(0L) ?: 0L
        val starting = playing && !lastPlaying
        lastPlaying = playing
        if (starting) {
            if (hasFocus || requestFocus()) pausedByFocus = false
            else send("pause")
        }
        if (newDuration != duration) {
            duration = newDuration
            publishMetadata()
        }
        publishPlaybackState(playing && hasFocus, position, speed)
    }

    private fun publishMetadata() {
        session?.setMetadata(
            MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, title)
                .putString(MediaMetadata.METADATA_KEY_DISPLAY_SUBTITLE, subtitle)
                .putLong(MediaMetadata.METADATA_KEY_DURATION, duration)
                .build()
        )
    }

    private fun publishPlaybackState(playing: Boolean, position: Long, speed: Float) {
        var actions = PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE or
            PlaybackState.ACTION_PLAY_PAUSE or PlaybackState.ACTION_STOP or
            PlaybackState.ACTION_FAST_FORWARD or PlaybackState.ACTION_REWIND or
            PlaybackState.ACTION_SEEK_TO
        if (hasNext) actions = actions or PlaybackState.ACTION_SKIP_TO_NEXT
        if (hasPrev) actions = actions or PlaybackState.ACTION_SKIP_TO_PREVIOUS
        val state = if (playing) PlaybackState.STATE_PLAYING else PlaybackState.STATE_PAUSED
        session?.setPlaybackState(
            PlaybackState.Builder()
                .setActions(actions)
                .setState(state, position, if (playing) speed else 0f)
                .build()
        )
    }

    private fun findFlutterRenderView(view: View): View? {
        if (view is FlutterSurfaceView || view is FlutterTextureView) return view
        if (view is ViewGroup) {
            for (index in 0 until view.childCount) {
                findFlutterRenderView(view.getChildAt(index))?.let { return it }
            }
        }
        return null
    }

    /**
     * [rate] for [surface]'s frame rate vote. TVs (Android 12+) switch display modes even when the
     * switch is not seamless (the user's "match content frame rate" setting still decides); phones
     * and tablets only take seamless switches.
     */
    private fun applySurfaceRate(surface: Surface, rate: Float) {
        if (!surface.isValid) return
        runCatching {
            if (Build.VERSION.SDK_INT >= 31) {
                val strategy = if (isTv()) {
                    Surface.CHANGE_FRAME_RATE_ALWAYS
                } else {
                    Surface.CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS
                }
                surface.setFrameRate(rate, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE, strategy)
            } else if (Build.VERSION.SDK_INT >= 30) {
                surface.setFrameRate(rate, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
            }
        }
    }

    @Suppress("DEPRECATION")
    private fun setFrameRate(rate: Float) {
        fps = rate
        // The native picture's own Surface (VeyloVideo.kt) is what the display mode follows.
        VeyloVideo.setVideoFrameRate(rate)
        val renderView = if (Build.VERSION.SDK_INT >= 30 && rate > 0f) {
            findFlutterRenderView(activity.window.decorView)
        } else null
        val view = renderView as? FlutterSurfaceView
        if (surfaceView !== view) {
            surfaceView?.holder?.let {
                it.removeCallback(surfaceCallback)
                applySurfaceRate(it.surface, 0f)
            }
            surfaceView = view
            view?.holder?.addCallback(surfaceCallback)
        }
        if (rate <= 0f) {
            restoreDisplayMode()
        } else if (Build.VERSION.SDK_INT < 31 && isTv()) {
            // Before Android 12 a Surface's vote only ever switches seamlessly, which a TV's
            // HDMI modes rarely are: pick the display mode outright, whatever Flutter renders in.
            preferDisplayMode(rate)
            view?.let { applySurfaceRate(it.holder.surface, rate) }
        } else if (view != null) {
            restoreDisplayMode()
            applySurfaceRate(view.holder.surface, rate)
        } else if (renderView is FlutterTextureView && isTv()) {
            preferDisplayMode(rate)
        } else {
            restoreDisplayMode()
        }
    }

    /**
     * Asks the window for the display mode at the current resolution whose refresh rate is a
     * whole multiple of [rate] (the one closest to the current refresh rate), or restores the
     * original mode when none fits.
     */
    @Suppress("DEPRECATION")
    private fun preferDisplayMode(rate: Float) {
        val display = activity.windowManager.defaultDisplay
        val current = display.mode
        val mode = display.supportedModes
            .filter { candidate ->
                val multiple = (candidate.refreshRate / rate).roundToInt()
                candidate.physicalWidth == current.physicalWidth &&
                    candidate.physicalHeight == current.physicalHeight &&
                    multiple >= 1 && abs(candidate.refreshRate - rate * multiple) < 0.15f
            }
            .minByOrNull { abs(it.refreshRate - current.refreshRate) }
        if (mode != null) {
            val attributes = activity.window.attributes
            if (originalDisplayMode == null) originalDisplayMode = attributes.preferredDisplayModeId
            if (attributes.preferredDisplayModeId != mode.modeId) {
                attributes.preferredDisplayModeId = mode.modeId
                activity.window.attributes = attributes
            }
        } else {
            restoreDisplayMode()
        }
    }

    private fun restoreDisplayMode() {
        val original = originalDisplayMode ?: return
        originalDisplayMode = null
        val attributes = activity.window.attributes
        attributes.preferredDisplayModeId = original
        activity.window.attributes = attributes
    }

    private fun stop() {
        owner = null
        runCatching { setFrameRate(0f) }
        noisyReceiver?.let { receiver -> runCatching { context.unregisterReceiver(receiver) } }
        noisyReceiver = null
        focusRequest?.let { request -> runCatching { audioManager?.abandonAudioFocusRequest(request) } }
        focusRequest = null
        hasFocus = false
        pausedByFocus = false
        lastPlaying = false
        session?.let { controls ->
            runCatching { controls.isActive = false }
            runCatching { controls.release() }
        }
        session = null
    }

    fun destroy() {
        channel.setMethodCallHandler(null)
        stop()
    }
}
