package app.veylo.veylo_flutter

import android.app.PictureInPictureParams
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.net.Uri
import android.os.Build
import android.os.CancellationSignal
import android.util.Rational
import androidx.credentials.CredentialManager
import androidx.credentials.CredentialManagerCallback
import androidx.credentials.CustomCredential
import androidx.credentials.GetCredentialRequest
import androidx.credentials.GetCredentialResponse
import androidx.credentials.exceptions.GetCredentialCancellationException
import androidx.credentials.exceptions.GetCredentialException
import androidx.credentials.exceptions.GetCredentialProviderConfigurationException
import androidx.credentials.exceptions.GetCredentialUnsupportedException
import androidx.credentials.exceptions.NoCredentialException
import com.google.android.libraries.identity.googleid.GetGoogleIdOption
import com.google.android.libraries.identity.googleid.GoogleIdTokenCredential
import com.google.mlkit.common.MlKitException
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.android.RenderMode
import io.flutter.embedding.android.TransparencyMode
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.io.IOException
import java.util.concurrent.Executor

class MainActivity : FlutterActivity() {
    private var appChannel: MethodChannel? = null
    private var media: VeyloMedia? = null
    private var video: VeyloVideo? = null
    private var pipPlaying = false
    private var pipAspect = 16.0 / 9.0

    /**
     * 32-bit devices draw with Skia. On the TCL Android TV (armeabi-v7a, PowerVR, Vulkan 1.1 that
     * Impeller still declines) Impeller's OpenGL ES backend corrupted the app's memory within
     * seconds of drawing: Scudo "corrupted chunk header" aborts on whichever thread touched it
     * next. Skia drew the same app, on the same data, for minutes. 32-bit processes only run on
     * the armeabi-v7a APK's low-end TVs and old phones; every 64-bit device keeps Impeller. An
     * explicit `enable-impeller` launch extra (testing) still wins.
     */
    override fun getFlutterEngineFlags(): List<String> {
        val flags = super.getFlutterEngineFlags()
        if (android.os.Process.is64Bit() || flags.any { it.startsWith("--enable-impeller") }) return flags
        return flags + "--enable-impeller=false"
    }

    override fun getRenderMode() = RenderMode.surface

    override fun getTransparencyMode() = TransparencyMode.transparent

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        // The HDR picture: a SurfaceView below the transparent Flutter surface (VeyloVideo.kt).
        video?.close()
        video = VeyloVideo(this, flutterEngine.dartExecutor.binaryMessenger)
        // Add-on links (stremio:// and veylo://) and picture-in-picture, shared with the Dart side.
        val app = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "veylo/app")
        appChannel = app
        app.setMethodCallHandler { call, result ->
            when (call.method) {
                "initialLink" -> result.success(takeLink(intent))
                "isTv" -> result.success(isTv())
                "openExternal" -> {
                    val url = call.arguments as? String
                    val uri = url?.let(Uri::parse)
                    if (uri == null || uri.scheme != "https" || uri.host.isNullOrBlank()) {
                        result.error("invalid_url", "A secure web link is required.", null)
                    } else {
                        try {
                            startActivity(Intent(Intent.ACTION_VIEW, uri))
                            result.success(null)
                        } catch (_: ActivityNotFoundException) {
                            result.error("unavailable", "No app can open this link.", null)
                        } catch (_: SecurityException) {
                            result.error("unavailable", "The link could not be opened.", null)
                        }
                    }
                }
                "pipSupported" -> result.success(pipSupported())
                "playback" -> {
                    pipPlaying = call.argument<Boolean>("playing") == true
                    val aspect = call.argument<Double>("aspect") ?: 0.0
                    if (aspect > 0.0) pipAspect = aspect
                    updatePipParams()
                    result.success(null)
                }
                "enterPip" -> {
                    val aspect = call.argument<Double>("aspect") ?: 0.0
                    if (aspect > 0.0) pipAspect = aspect
                    result.success(enterPip())
                }
                else -> result.notImplemented()
            }
        }
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "veylo/account").setMethodCallHandler { call, result ->
            when (call.method) {
                "googleIdToken" -> {
                    val webClientId = call.argument<String>("webClientId")
                    if (webClientId.isNullOrBlank()) {
                        result.error("error", "Google sign-in isn't set up in this build.", null)
                    } else {
                        googleIdToken(webClientId, result)
                    }
                }
                "scanCode" -> scanCode(result)
                else -> result.notImplemented()
            }
        }
        // In-app updates: the verified APK goes to Android's installer (VeyloUpdate.kt).
        VeyloUpdate.attach(flutterEngine, this)
        media?.destroy()
        media = VeyloMedia.attach(flutterEngine, this, ::isTv)
        // Picks AI: the shared Rust backend needs a real model folder and the ONNX Runtime path.
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "veylo/picks").setMethodCallHandler { call, result ->
            if (call.method != "paths") { result.notImplemented(); return@setMethodCallHandler }
            Thread {
                try {
                    val paths = mapOf("model" to modelDir(), "runtime" to runtimePath())
                    runOnUiThread { result.success(paths) }
                } catch (e: Exception) {
                    runOnUiThread { result.error("picks", e.message, null) }
                }
            }.start()
        }
    }

    /** The add-on link carried by [source] (stremio:// or veylo://), cleared so it is handled once. */
    private fun takeLink(source: Intent?): String? {
        val data = source?.data ?: return null
        source.data = null
        val scheme = data.scheme?.lowercase()
        return if (scheme == "stremio" || scheme == "veylo") data.toString() else null
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        takeLink(intent)?.let { appChannel?.invokeMethod("link", it) }
    }

    private fun isTv(): Boolean {
        val uiMode = resources.configuration.uiMode and Configuration.UI_MODE_TYPE_MASK
        return uiMode == Configuration.UI_MODE_TYPE_TELEVISION ||
            packageManager.hasSystemFeature(PackageManager.FEATURE_LEANBACK)
    }

    private fun pipSupported(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O || isTv()) return false
        return packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)
    }

    private fun pipParams(): PictureInPictureParams.Builder {
        // Android only accepts ratios within [1/2.39, 2.39].
        val ratio = pipAspect.coerceIn(0.42, 2.38)
        val builder = PictureInPictureParams.Builder().setAspectRatio(Rational((ratio * 1000).toInt(), 1000))
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            builder.setAutoEnterEnabled(pipPlaying)
            builder.setSeamlessResizeEnabled(false)
        }
        return builder
    }

    /** Keep the system informed so leaving the app while a video plays shrinks it into a window. */
    private fun updatePipParams() {
        if (!pipSupported() || Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
        runCatching { setPictureInPictureParams(pipParams().build()) }
    }

    private fun enterPip(): Boolean {
        if (!pipSupported()) return false
        return runCatching { enterPictureInPictureMode(pipParams().build()) }.getOrDefault(false)
    }

    override fun onUserLeaveHint() {
        super.onUserLeaveHint()
        // API 26-30 have no auto-enter: leaving while a video plays enters picture-in-picture.
        if (pipPlaying && Build.VERSION.SDK_INT < Build.VERSION_CODES.S && pipSupported()) enterPip()
    }

    override fun onPictureInPictureModeChanged(isInPictureInPictureMode: Boolean, newConfig: Configuration) {
        super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
        appChannel?.invokeMethod("pipChanged", isInPictureInPictureMode)
    }

    override fun onStop() {
        // The PiP window was closed (an expand returns to the activity without stopping it).
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N && isInPictureInPictureMode) {
            appChannel?.invokeMethod("pipDismissed", null)
        }
        super.onStop()
    }

    override fun onDestroy() {
        media?.destroy()
        media = null
        video?.close()
        video = null
        super.onDestroy()
    }

    private fun googleIdToken(webClientId: String, reply: MethodChannel.Result) {
        val unavailable = "Google sign-in isn't available on this device — use a sign-in code from another device instead."
        val uiMode = resources.configuration.uiMode and Configuration.UI_MODE_TYPE_MASK
        if (uiMode == Configuration.UI_MODE_TYPE_TELEVISION ||
            packageManager.hasSystemFeature(PackageManager.FEATURE_LEANBACK)
        ) {
            reply.error("unavailable", unavailable, null)
            return
        }
        val retry = "Google sign-in couldn't open. Try again."
        try {
            val option = GetGoogleIdOption.Builder()
                .setServerClientId(webClientId)
                .setFilterByAuthorizedAccounts(false)
                .setAutoSelectEnabled(false)
                .build()
            val request = GetCredentialRequest.Builder().addCredentialOption(option).build()
            CredentialManager.create(this).getCredentialAsync(
                this, request, CancellationSignal(), Executor { runOnUiThread(it) },
                object : CredentialManagerCallback<GetCredentialResponse, GetCredentialException> {
                    override fun onResult(result: GetCredentialResponse) {
                        val credential = result.credential
                        val token = if (credential is CustomCredential &&
                            credential.type == GoogleIdTokenCredential.TYPE_GOOGLE_ID_TOKEN_CREDENTIAL
                        ) {
                            runCatching { GoogleIdTokenCredential.createFrom(credential.data).idToken }.getOrNull()
                        } else {
                            null
                        }
                        if (token.isNullOrBlank()) {
                            reply.error("error", "Google didn't return an account. Try signing in again.", null)
                        } else {
                            reply.success(token)
                        }
                    }

                    override fun onError(e: GetCredentialException) {
                        when (e) {
                            is GetCredentialCancellationException -> reply.error("cancel", null, null)
                            is GetCredentialUnsupportedException,
                            is GetCredentialProviderConfigurationException -> reply.error("unavailable", unavailable, null)
                            is NoCredentialException -> reply.error(
                                "error", "No Google account was offered. Try again or use a sign-in code.", null,
                            )
                            else -> reply.error("error", retry, null)
                        }
                    }
                },
            )
        } catch (_: Exception) {
            reply.error("error", retry, null)
        }
    }

    private fun scanCode(result: MethodChannel.Result) {
        val unavailable = "QR scanning isn't available on this device. Enter the sign-in code instead."
        try {
            val options = GmsBarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).build()
            GmsBarcodeScanning.getClient(this, options).startScan()
                .addOnSuccessListener { barcode ->
                    val code = barcode.rawValue
                    if (code.isNullOrBlank()) {
                        result.error("error", "The QR code was empty. Try scanning it again.", null)
                    } else {
                        result.success(code)
                    }
                }
                .addOnCanceledListener { result.error("cancel", null, null) }
                .addOnFailureListener { error ->
                    when ((error as? MlKitException)?.errorCode) {
                        MlKitException.CANCELLED,
                        MlKitException.CODE_SCANNER_CANCELLED -> result.error("cancel", null, null)
                        MlKitException.NETWORK_ISSUE -> result.error("error", "Couldn't open the QR scanner. Check your connection and try again.", null)
                        else -> result.error("error", unavailable, null)
                    }
                }
        } catch (_: Exception) {
            result.error("error", unavailable, null)
        }
    }

    /** Unpack the shipped model assets into private storage once (same layout as the DX app). */
    private fun modelDir(): String {
        val root = File(filesDir, "picks-ai/bge-ea104dac-v1")
        root.mkdirs()
        val files = arrayOf("model.onnx", "tokenizer.json", "LICENSE", "NOTICE")
        val ready = File(root, "ready")
        val needsUnpack = !ready.isFile || files.any { val f = File(root, it); !f.isFile || f.length() == 0L }
        if (needsUnpack) {
            ready.delete()
            for (name in files) {
                val dest = File(root, name)
                val tmp = File(root, "$name.tmp")
                tmp.delete()
                assets.open("picks-ai/$name").use { input -> tmp.outputStream().use { output -> input.copyTo(output) } }
                if (tmp.length() == 0L) { tmp.delete(); throw IOException("Empty unpacked asset: $name") }
                if (dest.exists()) dest.delete()
                if (!tmp.renameTo(dest)) { tmp.delete(); throw IOException("Failed to place asset: $name") }
            }
            ready.writeText("bge-ea104dac-v1")
        }
        return root.absolutePath
    }

    private fun runtimePath(): String = File(applicationInfo.nativeLibraryDir, "libonnxruntime.so").absolutePath
}
