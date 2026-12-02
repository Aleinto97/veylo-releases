// Android only updates an app to a higher versionCode. Releases use the DX app's scheme,
// major*10000 + minor*100 + patch of pubspec.yaml's version (0.14.0 -> 1400; DX's last was 0.13.7 -> 1307),
// for every ABI's APK alike (tools/release.sh), so a DX install updates in place to this app.
fun veyloVersionCode(name: String?): Int {
    val parts = (name ?: "0.0.0").substringBefore('-').substringBefore('+').split('.').map { it.toIntOrNull() ?: 0 }
    return parts.getOrElse(0) { 0 } * 10000 + parts.getOrElse(1) { 0 } * 100 + parts.getOrElse(2) { 0 }
}

plugins {
    id("com.android.application")
    // The Flutter Gradle Plugin must be applied after the Android and Kotlin Gradle plugins.
    id("dev.flutter.flutter-gradle-plugin")
}

android {
    namespace = "app.veylo.veylo_flutter"
    compileSdk = flutter.compileSdkVersion
    ndkVersion = flutter.ndkVersion

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    defaultConfig {
        // The DX app's id: the same app to Android, so it updates in place and keeps getFilesDir()
        // (library, settings, history), with the same release key. Kotlin keeps its own package.
        applicationId = "dev.veylo.dx"
        // Android 8.0, the DX app's floor: the in-app updater (VeyloUpdate.kt) needs API 26.
        minSdk = 26
        targetSdk = flutter.targetSdkVersion
        versionCode = veyloVersionCode(flutter.versionName)
        versionName = flutter.versionName
    }

    // Picks AI (on-device synopsis embeddings), from the pinned assets prepared by
    // `python3 tools/picks-ai/fetch.py android-arm64 android-armv7` (same files as the DX app):
    // the model + tokenizer as APK assets (unpacked by MainActivity), ONNX Runtime as a native lib.
    // Plain paths: AGP refuses Provider instances in the SourceSet API.
    sourceSets["main"].assets.srcDir(layout.buildDirectory.get().asFile.resolve("picks-ai/assets"))
    sourceSets["main"].jniLibs.srcDir(layout.buildDirectory.get().asFile.resolve("picks-ai/jni"))
    // Every licence the app ships, as plain APK assets (assets/licenses/, see stageLicenses).
    sourceSets["main"].assets.srcDir(layout.buildDirectory.get().asFile.resolve("licenses/assets"))

    // Extract native libs to nativeLibraryDir: the shared backend checks for a real
    // libonnxruntime.so file there (Picks AI), and modern APKs otherwise keep them compressed.
    packaging {
        jniLibs { useLegacyPackaging = true }
    }

    // Release builds are signed with Veylo's release key when this machine has it (VEYLO_KEYSTORE,
    // default ~/.config/veylo/release.jks, alias "veylo"; password from VEYLO_KEYSTORE_PASS or
    // VEYLO_KEYSTORE_PASS_FILE, default ~/.config/veylo/release.pass), so a local release build
    // updates installed copies. Without it (CI) they're debug-signed here and tools/release.sh /
    // release.yml re-sign them with apksigner.
    val home = System.getProperty("user.home")
    val releaseKey = File(System.getenv("VEYLO_KEYSTORE") ?: "$home/.config/veylo/release.jks")
    val releasePass = System.getenv("VEYLO_KEYSTORE_PASS")?.takeIf { it.isNotEmpty() }
        ?: File(System.getenv("VEYLO_KEYSTORE_PASS_FILE") ?: "$home/.config/veylo/release.pass")
            .takeIf { it.isFile }?.readLines()?.firstOrNull()
    if (releaseKey.isFile && !releasePass.isNullOrEmpty()) {
        signingConfigs.create("veyloRelease") {
            storeFile = releaseKey
            storePassword = releasePass
            keyAlias = "veylo"
            // PKCS12: the key's password is the keystore's.
            keyPassword = releasePass
        }
    }

    buildTypes {
        release {
            signingConfig = signingConfigs.findByName("veyloRelease") ?: signingConfigs.getByName("debug")
        }
    }
}

// --split-per-abi would add 1000 * ABI to each APK's versionCode; keep the release scheme instead
// (this runs after the Flutter plugin's own onVariants, so it wins).
androidComponents {
    onVariants { variant ->
        val code = veyloVersionCode(flutter.versionName)
        variant.outputs.forEach { it.versionCode.set(code) }
        // Debug and profile builds (debug-signed, `flutter run` / CI's emulator tests) keep the
        // development id: on a device with the released Veylo they would otherwise clash with its
        // signature, and `flutter run` answers that by uninstalling it, library and all.
        // android-diag.yml's VEYLO_DIAG_RELEASE_ID keeps the released id for a release-signed
        // diagnosis build that installs over Veylo and runs on its real data.
        if (variant.buildType != "release" && System.getenv("VEYLO_DIAG_RELEASE_ID") != "1") {
            variant.applicationId.set("app.veylo.veylo_flutter")
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

dependencies {
    implementation("androidx.credentials:credentials:1.3.0")
    implementation("androidx.credentials:credentials-play-services-auth:1.3.0")
    implementation("com.google.android.libraries.identity.googleid:googleid:1.1.1")
    implementation("com.google.android.gms:play-services-code-scanner:16.1.0")
}

flutter {
    source = "../.."
}

val picksAiRoot = rootProject.file("../../veylo-dx/picks-ai")
val stagePicksAi by tasks.registering(Sync::class) {
    description = "Stage Picks AI model assets and ONNX Runtime for the APK"
    into(layout.buildDirectory.dir("picks-ai"))
    from(File(picksAiRoot, "model")) {
        include("model.onnx", "tokenizer.json", "LICENSE", "NOTICE")
        into("assets/picks-ai")
    }
    from(File(picksAiRoot, "android-arm64")) {
        include("LICENSE", "ThirdPartyNotices.txt")
        into("assets/picks-ai/runtime")
    }
    from(File(picksAiRoot, "android-arm64")) { include("libonnxruntime.so"); into("jni/arm64-v8a") }
    from(File(picksAiRoot, "android-armv7")) { include("libonnxruntime.so"); into("jni/armeabi-v7a") }
    from(File(picksAiRoot, "android-x86_64")) { include("libonnxruntime.so"); into("jni/x86_64") }
    doFirst {
        if (!File(picksAiRoot, "model/model.onnx").isFile) {
            logger.warn("Picks AI assets missing: run python3 tools/picks-ai/fetch.py android-arm64 android-armv7 android-x86_64 (Picks falls back to rules)")
        }
    }
}
tasks.named("preBuild") { dependsOn(stagePicksAi) }

// The licence texts (apps/veylo-flutter/assets/licenses, listed in INDEX.txt: Veylo's MIT licence,
// the privacy policy, third-party notices, the Rust crate notices, LGPL/GPL texts for libmpv and
// FFmpeg, the fonts' OFL, Lucide's ISC, Apache-2.0, MPL-2.0) at assets/licenses/ in the APK, where
// anyone unpacking it finds them; the Flutter asset copy feeds the in-app licence page.
val licensesRoot = rootProject.file("../assets/licenses")
val stageLicenses by tasks.registering(Sync::class) {
    description = "Stage the licence texts as APK assets"
    into(layout.buildDirectory.dir("licenses/assets/licenses"))
    from(licensesRoot)
    doFirst {
        val index = File(licensesRoot, "INDEX.txt")
        val missing = index.readLines().map { it.trim() }.filter { it.isNotEmpty() && !File(licensesRoot, it).isFile }
        if (missing.isNotEmpty()) throw GradleException("Licence files missing from assets/licenses: $missing")
    }
}
tasks.named("preBuild") { dependsOn(stageLicenses) }
