import 'dart:ffi' show IntPtr, sizeOf;
import 'dart:io';
import 'dart:typed_data' show Uint8List;

import 'package:flutter/foundation.dart' show listEquals, visibleForTesting;
import 'package:flutter/services.dart' show rootBundle;
import 'package:flutter/widgets.dart' show BoxFit;
import 'package:media_kit/media_kit.dart';
import 'package:path_provider/path_provider.dart';

String? _caPath;

/// The libmpv media_kit must load. macOS: Homebrew's, bundled in Veylo.app/Contents/Frameworks by
/// macos/bundle-mpv.sh (media_kit's own macOS libraries aren't used); elsewhere media_kit's
/// default lookup (null).
String? bundledLibmpv() {
  if (!Platform.isMacOS) return null;
  final contents = File(Platform.resolvedExecutable).parent.parent;
  final bundled = File('${contents.path}/Frameworks/libmpv.2.dylib');
  return bundled.existsSync() ? bundled.path : null;
}

/// mpv's TLS on Android, Windows and macOS (media_kit's libmpv builds) has no system certificate
/// store, so with `tls-verify=yes` every HTTPS stream fails to open. Like the DX app on Android,
/// hand it Mozilla's CA bundle (curl's cacert.pem, assets/tls/), written once to app support.
/// Linux uses the distro's mpv, which reads the system store.
Future<String?> caBundlePath() async {
  if (Platform.isLinux) return null;
  if (_caPath != null) return _caPath;
  try {
    final dir = await getApplicationSupportDirectory();
    final data = await rootBundle.load('assets/tls/cacert.pem');
    return _caPath = await writeCaBundle(
      dir,
      data.buffer.asUint8List(data.offsetInBytes, data.lengthInBytes),
    );
  } catch (_) {
    // No CA file: mpv keeps tls-verify=yes, so HTTPS streams fail closed rather than unchecked.
    return null;
  }
}

/// Puts the bundled CA list in [dir] unless an identical copy is already there, and returns its
/// path. mpv trusts every root in that file, so the whole file is compared, not its size: an
/// update's new list of the same length, or a copy altered on disk, is always replaced (written
/// beside it and renamed over it, so mpv never reads half a file).
@visibleForTesting
Future<String> writeCaBundle(Directory dir, Uint8List bundled) async {
  final file = File('${dir.path}${Platform.pathSeparator}cacert.pem');
  if (file.existsSync() && listEquals(await file.readAsBytes(), bundled)) {
    return file.path;
  }
  await dir.create(recursive: true);
  final temp = File('${file.path}.new');
  await temp.writeAsBytes(bundled, flush: true);
  await temp.rename(file.path);
  return file.path;
}

/// The mpv properties every Veylo playback uses (buffering, HTTP resilience, scaling, HDR
/// tone-mapping, libass subtitles). Shared by the player screen and the runtime player tests so
/// CI exercises exactly what users run.
Future<void> applyMpvProfile(
  NativePlayer platform, {
  String hwdecMode = 'auto',
  BoxFit fit = BoxFit.contain,
  String subColor = '#F2EFEA',
  double subScale = 1.0,
  int subPos = 95,
  bool subBg = false,
}) async {
  final mpvHwdec = switch (hwdecMode) {
    'copy' => 'auto-copy',
    'no' => 'no',
    _ => 'auto-safe',
  };
  Future<void> setProp(String k, String v) async {
    try {
      await platform.setProperty(k, v);
    } catch (_) {}
  }

  // Enable video decoding when using native Wayland subsurface (no VideoController).
  // Android/iOS: media_kit's video controller owns vo/wid/hwdec (vo=gpu on the Android surface);
  // forcing vo=libmpv there left every video black (found by the runtime CI on the emulators).
  final mobile = Platform.isAndroid || Platform.isIOS;
  final lowEnd = Platform.isAndroid && sizeOf<IntPtr>() == 4;
  if (!mobile) await setProp('vo', 'libmpv');
  await setProp('vid', 'auto');
  await setProp('panscan', fit == BoxFit.cover ? '1.0' : '0.0');

  // Disable user config & Lua scripts (prevents lua/stats LuaJIT unwind crash on Linux ARM64).
  await setProp('config', 'no');
  await setProp('load-scripts', 'no');
  await setProp('load-stats-overlay', 'no');
  await setProp('load-osd-console', 'no');
  await setProp('ytdl', 'no');
  await setProp('osc', 'no');
  await setProp('hr-seek', 'yes');

  // Match apps/veylo-dx/src/engine.rs buffering & resilient HTTP streaming.
  await setProp('cache', 'yes');
  // In-memory cache only, like the DX app: media_kit turns on mpv's cache-on-disk without a
  // writable cache dir, so every playback logged "Failed to create file cache".
  await setProp('cache-on-disk', 'no');
  // Phones/TVs (as little as 1.8 GB RAM) get DX's Android budget instead of the desktop's.
  await setProp(
    'demuxer-max-bytes',
    lowEnd ? '48MiB' : (mobile ? '96MiB' : '256MiB'),
  );
  await setProp(
    'demuxer-max-back-bytes',
    lowEnd ? '16MiB' : (mobile ? '32MiB' : '64MiB'),
  );
  await setProp('demuxer-readahead-secs', '60');
  await setProp('network-timeout', '20');
  await setProp(
    'stream-lavf-o',
    'reconnect=1,reconnect_streamed=1,reconnect_on_network_error=1,reconnect_on_http_error=5xx,reconnect_delay_max=5',
  );
  await setProp('tls-verify', 'yes');
  final ca = await caBundlePath();
  if (ca != null) await setProp('tls-ca-file', ca);

  // Keep the desktop GPU profile and use cheaper passes on mobile GPUs.
  if (!mobile || hwdecMode == 'no') await setProp('hwdec', mpvHwdec);
  final gpuPasses = mobile ? 'no' : 'yes';
  await setProp('hdr-compute-peak', gpuPasses);
  await setProp('scale', mobile ? 'bilinear' : 'lanczos');
  await setProp('dscale', mobile ? 'bilinear' : 'hermite');
  if (mobile) {
    await setProp('dither-depth', 'no');
  } else {
    await setProp('dither', 'auto');
  }
  await setProp('correct-downscaling', gpuPasses);
  await setProp('linear-downscaling', gpuPasses);
  await setProp('sigmoid-upscaling', gpuPasses);

  // Native GPU-composited libass subtitles matching DX.
  await setProp('sid', 'no');
  await setProp('sub-font', 'sans-serif');
  await setProp('sub-color', subColor);
  await setProp('sub-border-color', '#DD000000');
  await setProp('sub-scale', subScale.toStringAsFixed(2));
  await setProp('sub-pos', '$subPos');
  await setProp('sub-back-color', subBg ? '#A8000000' : '#00000000');
}

/// mpv reports some problems on its error stream that don't stop playback: no audio device
/// (video still plays, silently), a non-seekable stream, a missing subtitle font. Only the
/// others mean the file can't be played. Shared by the player screen and the runtime tests.
bool isFatalPlayerError(String message) {
  final m = message.toLowerCase();
  const nonFatal = [
    // No audio output: video plays silently.
    'audio device', 'no sound', 'audio output', 'ao: ',
    // Not seekable: playback from the start still works.
    'cannot seek', 'seek',
    // Hardware decoding unavailable: mpv falls back to software decoding.
    'avhwdevicecontext',
    'hwdec',
    'hardware decod',
    'vaapi',
    'vdpau',
    'cuda',
    'nvdec',
    'd3d11va', 'dxva', 'videotoolbox', 'mediacodec', 'vulkan', 'imgutils',
    'picture size 0x0', 'failed to initialize decoder',
    // A hardware decoder that can't take this stream (no 10-bit HEVC, AV1 or MPEG-2 in the
    // device's MediaCodec): mpv logs this, then falls back to software decoding. If software
    // decoding fails too, the first-frame watchdog fails the source.
    'could not open codec', 'falling back to software',
    // HLS keepalive / transient transport chatter while playback continues.
    'keepalive',
    'packet corrupt',
    'pes packet',
    'tls packet',
    'error reading http response',
    // Subtitles/fonts: the picture is unaffected.
    'subtitle', 'libass', 'font',
  ];
  return !nonFatal.any(m.contains);
}
