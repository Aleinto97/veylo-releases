// Runtime test of the whole Veylo Flutter app, run by CI on Linux, macOS, Windows, Android and
// Android TV (`.github/workflows/app-runtime.yml`). Every step reports to Sentry: a transaction
// with its timing (and, for clips, decode metrics), an error event on failure, plus a screenshot
// sent back to the driver for Sentry's snapshot comparison.
//
//   flutter drive --profile --driver=test_driver/integration_test.dart \
//     --target=integration_test/runtime_test.dart -d <device> \
//     --dart-define=SENTRY_DSN=... --dart-define=VEYLO_TARGET=linux \
//     --dart-define=CLIP_BASE=http://127.0.0.1:8765
import 'dart:async';
import 'dart:convert';
import 'dart:developer' show Timeline;
import 'dart:ffi' show DynamicLibrary;
import 'dart:io' show File, HttpClient, Platform;
import 'dart:math' show min;
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:media_kit/media_kit.dart';
import 'package:sentry/sentry.dart';
import 'package:veylo_flutter/bridge/veylo_bridge.dart';
import 'package:veylo_flutter/main.dart';
import 'package:veylo_flutter/platform/app_channel.dart';
import 'package:veylo_flutter/player/mpv_profile.dart';
import 'package:veylo_flutter/player/native_video.dart';
import 'package:veylo_flutter/player/rust_player.dart';
import 'package:veylo_flutter/screens/home_screen.dart';
import 'package:veylo_flutter/screens/player_screen.dart';
import 'package:veylo_flutter/screens/picks_screen.dart';
import 'package:veylo_flutter/screens/title_screen.dart';
import 'package:veylo_flutter/state/app_state.dart';
import 'package:veylo_flutter/widgets/glass.dart';
import 'package:veylo_flutter/widgets/veylo_icons.dart';

const _dsn = String.fromEnvironment('SENTRY_DSN');
const _target = String.fromEnvironment('VEYLO_TARGET', defaultValue: 'local');
const _clipBase = String.fromEnvironment('CLIP_BASE');
const _release = String.fromEnvironment(
  'VEYLO_RELEASE',
  defaultValue: 'veylo-flutter@dev',
);
const _runId = String.fromEnvironment('RUN_ID', defaultValue: 'local');
const _onlyScreens = bool.fromEnvironment('ONLY_SCREENS');

final _shots = <String, String>{}; // name -> base64 PNG, for Sentry snapshots
final _results = <Map<String, Object?>>[];
final _shotKey = GlobalKey();

/// Same scrubbing idea as the app's Rust `redact_diagnostic`: URLs (incl. tokens) and home paths.
String _redact(String s) => s
    .replaceAll(RegExp(r'(?:https?|wss?)://[^\s"<>]+'), '[URL]')
    .replaceAll(RegExp(r'/(?:home|Users)/[^/\s"<>]+'), '[HOME]')
    .replaceAll(
      RegExp(r'[A-Z]:\\Users\\[^\\\s"<>]+', caseSensitive: false),
      '[HOME]',
    );

Future<void> _initSentry() async {
  if (_dsn.isEmpty) return;
  await Sentry.init((o) {
    o.dsn = _dsn;
    o.release = _release;
    o.environment = 'ci-runtime';
    o.tracesSampleRate = 1.0;
    // SDK 10 defaults to streamed spans, where startTransaction (one per step) does nothing.
    o.traceLifecycle = SentryTraceLifecycle.static;
    o.sendDefaultPii = false;
    o.beforeSend = (event, hint) {
      event.serverName = null;
      final msg = event.message;
      if (msg != null) event.message = SentryMessage(_redact(msg.formatted));
      for (final e in event.exceptions ?? const <SentryException>[]) {
        if (e.value != null) e.value = _redact(e.value!);
      }
      return event;
    };
  });
  await Sentry.configureScope((s) async {
    await s.setTag('test_target', _target);
    await s.setTag('os', Platform.operatingSystem);
    await s.setTag('run_id', _runId);
  });
}

/// One reported step: a Sentry transaction, a result row, failures captured but never fatal to
/// the rest of the walkthrough (so one broken screen still lets every other part be tested).
Future<bool> _step(
  String name,
  Future<Map<String, Object?>?> Function(ISentrySpan tx) body, {
  Map<String, String> tags = const {},
}) async {
  final tx = Sentry.startTransaction(
    'runtime.$name',
    'test.step',
    bindToScope: true,
  );
  tags.forEach(tx.setTag);
  final sw = Stopwatch()..start();
  final row = <String, Object?>{'step': name, ...tags};
  // A hung step becomes a failure with context instead of stalling the whole matrix; a heartbeat
  // shows whether the app is still running (Dart's event loop) while a step waits.
  final heartbeat = Timer.periodic(const Duration(seconds: 60), (_) {
    final video = PlayerScreen.debugVideo;
    debugPrint(
      'HEARTBEAT $name ${sw.elapsed.inSeconds}s player=${PlayerScreen.debugActivePlayer.value != null} '
      'native=${video?.attachedPath}/${video?.path} picture=${video?.picture?.toJson()}',
    );
  });
  try {
    final extra = await body(tx).timeout(
      const Duration(minutes: 3),
      onTimeout: () => throw TimeoutException(
        'step did not finish in 3 minutes (native ${PlayerScreen.debugVideo?.attachedPath}/'
        '${PlayerScreen.debugVideo?.path}, player open: ${PlayerScreen.debugActivePlayer.value != null})',
      ),
    );
    if (extra != null) row.addAll(extra);
    row['ok'] = true;
    await tx.finish(status: const SpanStatus.ok());
  } catch (e, st) {
    row['ok'] = false;
    row['error'] = _redact(e.toString());
    await Sentry.captureException(
      e,
      stackTrace: st,
      withScope: (s) async {
        await s.setTag('step', name);
        for (final t in tags.entries) {
          await s.setTag(t.key, t.value);
        }
      },
    );
    await tx.finish(status: const SpanStatus.internalError());
    debugPrint('RUNTIME FAIL $name: ${row['error']}');
  } finally {
    heartbeat.cancel();
  }
  row['ms'] = sw.elapsedMilliseconds;
  _results.add(row);
  debugPrint(
    'RUNTIME ${row['ok'] == true ? 'ok  ' : 'FAIL'} $name ${row['ms']}ms',
  );
  return row['ok'] == true;
}

/// Pump real frames until [done] or [timeout] (the app does real network I/O).
Future<void> _until(
  WidgetTester t,
  bool Function() done,
  Duration timeout,
  String what,
) async {
  final end = DateTime.now().add(timeout);
  while (!done()) {
    if (DateTime.now().isAfter(end)) {
      throw TimeoutException('timed out waiting for $what', timeout);
    }
    await t.pump(const Duration(milliseconds: 100));
  }
}

Future<void> _settle(
  WidgetTester t, [
  Duration d = const Duration(milliseconds: 1500),
]) async {
  final end = DateTime.now().add(d);
  while (DateTime.now().isBefore(end)) {
    await t.pump(const Duration(milliseconds: 100));
  }
}

// Nearest rank in a sorted, nonempty sample.
double _percentile(List<double> sorted, int percentile) =>
    sorted[(sorted.length * percentile / 100).ceil() - 1];

/// Reports UI frame timings without enforcing a performance threshold.
Future<Map<String, Object?>> _frames(
  WidgetTester t,
  ISentrySpan tx,
  String label,
  Future<void> Function() action,
) async {
  final refreshRate =
      t.binding.platformDispatcher.views.firstOrNull?.display.refreshRate ?? 0;
  final budget = refreshRate.isFinite && refreshRate >= 30
      ? 1000 / refreshRate
      : 16.67;
  final budgetLabel = budget.toStringAsFixed(1);
  tx.setTag('ui_budget_ms', budgetLabel);

  await _settle(t, const Duration(milliseconds: 500));
  final timings = <ui.FrameTiming>[];
  final collector = timings.addAll;
  final scheduler = SchedulerBinding.instance;
  scheduler.addTimingsCallback(collector);
  final start = Timeline.now;
  final int end;
  try {
    await action();
    end = Timeline.now;
    // Timings arrive in batches. Give the engine time to report the final frames.
    await _settle(t, const Duration(seconds: 1));
  } finally {
    scheduler.removeTimingsCallback(collector);
  }

  // The engine's build timestamps share the timeline clock. Count scenario
  // frames even if they arrive during the drain, and exclude idle frames.
  final inWindow = timings.where((frame) {
    final builtAt = frame.timestampInMicroseconds(ui.FramePhase.buildStart);
    return builtAt >= start && builtAt < end;
  }).toList();
  // Should a platform's engine clock not match Dart's timeline clock, keep every frame (the
  // drain adds a few idle ones) rather than report none, and say so.
  final clockMatched = inWindow.isNotEmpty || timings.isEmpty;
  tx.setTag('ui_clock_matched', '$clockMatched');
  if (clockMatched) {
    timings
      ..clear()
      ..addAll(inWindow);
  }
  tx.setMeasurement('ui_frames', timings.length);
  if (timings.isEmpty) {
    debugPrint(
      'RUNTIME FRAMES $label frames=0 janky=0 build p90/p99/worst=n/a ms '
      'raster p90/p99/worst=n/a ms budget=$budgetLabel ms',
    );
    return {'ui_frames': 0};
  }

  final build = <double>[];
  final raster = <double>[];
  var janky = 0;
  for (final frame in timings) {
    final buildMs = frame.buildDuration.inMicroseconds / 1000;
    final rasterMs = frame.rasterDuration.inMicroseconds / 1000;
    build.add(buildMs);
    raster.add(rasterMs);
    if (buildMs > budget || rasterMs > budget) janky++;
  }
  build.sort();
  raster.sort();

  double roundMs(double ms) => (ms * 10).round() / 10;
  final durations = {
    'ui_build_p50': roundMs(_percentile(build, 50)),
    'ui_build_p90': roundMs(_percentile(build, 90)),
    'ui_build_p99': roundMs(_percentile(build, 99)),
    'ui_build_worst': roundMs(build.last),
    'ui_raster_p90': roundMs(_percentile(raster, 90)),
    'ui_raster_p99': roundMs(_percentile(raster, 99)),
    'ui_raster_worst': roundMs(raster.last),
  };
  tx.setMeasurement('ui_janky_frames', janky);
  durations.forEach((name, value) {
    tx.setMeasurement(
      name,
      value,
      unit: DurationSentryMeasurementUnit.milliSecond,
    );
  });

  String formatTimings(String phase) => ['p90', 'p99', 'worst']
      .map((metric) => durations['ui_${phase}_$metric']!.toStringAsFixed(1))
      .join('/');
  debugPrint(
    'RUNTIME FRAMES $label frames=${timings.length} janky=$janky '
    'build p90/p99/worst=${formatTimings('build')} ms '
    'raster p90/p99/worst=${formatTimings('raster')} ms budget=$budgetLabel ms',
  );
  return {
    'ui_frames': timings.length,
    'ui_janky_frames': janky,
    ...durations,
    'ui_budget_ms': roundMs(budget),
  };
}

ScrollPosition? _scrollPosition(WidgetTester t, Finder screen, Axis axis) {
  final scrollables = find.descendant(
    of: screen,
    matching: find.byType(Scrollable),
  );
  for (final state in t.stateList<ScrollableState>(scrollables)) {
    final position = state.position;
    if (position.axis == axis &&
        position.hasContentDimensions &&
        position.maxScrollExtent > 0) {
      return position;
    }
  }
  return null;
}

Future<void> _scrollRoundTrip(
  WidgetTester t,
  ScrollPosition position,
  double distance,
  Duration duration,
) async {
  for (final offset in [min(position.maxScrollExtent, distance), 0.0]) {
    unawaited(
      position.animateTo(offset, duration: duration, curve: Curves.easeInOut),
    );
    await _settle(t, duration + const Duration(milliseconds: 200));
  }
}

/// PNG of the app, scaled to at most 1280 px wide, kept for Sentry snapshots.
Future<void> _shot(WidgetTester t, String name) async {
  final boundary =
      _shotKey.currentContext?.findRenderObject() as RenderRepaintBoundary?;
  if (boundary == null) return;
  await t.runAsync(() async {
    final w = boundary.size.width;
    final ratio = w > 1280 ? 1280 / w : 1.0;
    final img = await boundary.toImage(pixelRatio: ratio);
    final data = await img.toByteData(format: ui.ImageByteFormat.png);
    img.dispose();
    if (data != null) {
      _shots['$_target/$name'] = base64Encode(data.buffer.asUint8List());
    }
  });
}

/// mpv's own decoded frame (independent of how the platform composites video) downscaled to PNG,
/// plus a check that it isn't a blank/black frame.
Future<bool> _frameShot(WidgetTester t, Player p, String name) async {
  var varied = false;
  await t.runAsync(() async {
    final raw = await p.screenshot(format: 'image/png');
    if (raw == null) return;
    final codec = await ui.instantiateImageCodec(raw, targetWidth: 640);
    final frame = (await codec.getNextFrame()).image;
    final rgba = await frame.toByteData(format: ui.ImageByteFormat.rawRgba);
    if (rgba != null) varied = _isVaried(rgba.buffer.asUint8List());
    final png = await frame.toByteData(format: ui.ImageByteFormat.png);
    frame.dispose();
    if (png != null) {
      _shots['$_target/frames/$name'] = base64Encode(png.buffer.asUint8List());
    }
  });
  return varied;
}

bool _isVaried(Uint8List rgba) {
  final seen = <int>{};
  for (var i = 0; i < rgba.length; i += 4 * 97) {
    seen.add(
      (rgba[i] >> 4) << 8 | (rgba[i + 1] >> 4) << 4 | (rgba[i + 2] >> 4),
    );
    if (seen.length > 24) return true;
  }
  return false;
}

Future<String> _prop(Player p, String name) async {
  final n = p.platform;
  if (n is! NativePlayer) return '';
  try {
    return await n.getProperty(name);
  } catch (_) {
    return '';
  }
}

/// Plays one session through the real PlayerScreen (native Rust player or libmpv fallback)
/// and measures it.
Future<Map<String, Object?>> _play(
  WidgetTester t,
  AppState app,
  ISentrySpan tx,
  PlaySession session, {
  required String shotName,
  int? expectW,
  int? expectH,
  bool reportPicture = false,
  bool expectUnsupported = false,
  Duration openTimeout = const Duration(seconds: 30),
}) async {
  final sw = Stopwatch()..start();
  String? playerError;
  final notices = <String>[];
  final mpvLog = <String>[];
  StreamSubscription<String>? errSub;
  StreamSubscription<PlayerLog>? logSub;
  PlayerScreen.debugEngineLog.clear();
  PlayerScreen.debugFatalError.value = null;
  app.startPlaySession(session);
  try {
    await _until(
      t,
      () =>
          PlayerScreen.debugRust.value != null ||
          PlayerScreen.debugActivePlayer.value != null ||
          PlayerScreen.debugFatalError.value != null,
      openTimeout,
      'player screen',
    );
    if (expectUnsupported) {
      await _until(
        t,
        () =>
            PlayerScreen.debugFatalError.value != null ||
            PlayerScreen.debugActivePlayer.value != null,
        const Duration(seconds: 15),
        'unsupported error',
      );
      if (PlayerScreen.debugFatalError.value != null) {
        return {
          'engine': 'rust',
          'expected_unsupported': true,
          'error_shown': _redact(PlayerScreen.debugFatalError.value!),
          'fallback_reason': PlayerScreen.debugEngineLog.join('; '),
        };
      }
    }

    // Native Rust player path (may hand over to libmpv before its first picture on Windows/macOS/Android).
    if (PlayerScreen.debugRust.value != null) {
      final rust = PlayerScreen.debugRust.value!;
      rust.wantDiagnostics = true;
      await _until(
        t,
        () =>
            PlayerScreen.debugRust.value == null ||
            PlayerScreen.debugFatalError.value != null ||
            (rust.state.value.width > 0 && rust.state.value.decodedFrames > 0),
        openTimeout,
        'rust first video frame',
      );
      if (PlayerScreen.debugRust.value != null &&
          PlayerScreen.debugFatalError.value == null) {
        final ttff = sw.elapsedMilliseconds;
        final startPos = rust.state.value.position;
        final startDecoded = rust.state.value.decodedFrames;
        await _settle(t, const Duration(seconds: 3));
        // Still on Rust (didn't hand over to mpv during the 3 s watch).
        if (PlayerScreen.debugRust.value != null &&
            PlayerScreen.debugFatalError.value == null) {
          await rust.refresh();
          var s = rust.state.value;
          var diag = rust.diagnostics.value;
          if (reportPicture &&
              diag != null &&
              diag.present.path != 'none' &&
              diag.present.presented == 0) {
            await _settle(t, const Duration(seconds: 2));
            await rust.refresh();
            s = rust.state.value;
            diag = rust.diagnostics.value;
          }
          final advanced = s.position - startPos;
          final decodedDelta = s.decodedFrames - startDecoded;
          final selAudio = s.selectedAudio;
          final presentPath =
              diag != null && diag.present.path != 'none'
                  ? diag.present.path
                  : (NativeVideo.textureId != null ? 'texture' : 'rust');
          final m = <String, Object?>{
            'engine': 'rust',
            'ttff_ms': ttff,
            'advanced_ms': advanced.inMilliseconds,
            'width': s.width,
            'height': s.height,
            'video_codec': s.codec,
            'pixfmt': s.pixelFormat,
            'hwdec': s.hwdec,
            'audio_codec': selAudio?.codec ?? '',
            'channels': selAudio?.channels ?? 0,
            'audio_error': s.audioError,
            'fps_out': s.fps.toStringAsFixed(1),
            'decoded_frames': decodedDelta,
            'dropped_vo': 0,
            'dropped_dec': s.droppedFrames,
            'active_path': presentPath,
            'render_path': diag?.render.path ?? 'none',
            'frames_presented': diag?.present.presented ?? 0,
            'hdr_active': diag?.surface.hdrActive ?? false,
            'tone_map': diag?.render.toneMap ?? 'none',
            'picture_label': diag == null
                ? s.hwdec
                : '${diag.render.path} ${diag.surface.hdrActive ? diag.surface.transfer : diag.render.toneMap}',
            if (PlayerScreen.debugEngineLog.isNotEmpty)
              'fallback_reason': PlayerScreen.debugEngineLog.join('; '),
          };
          await _shot(t, 'player/$shotName');
          tx.setMeasurement(
            'ttff',
            ttff,
            unit: DurationSentryMeasurementUnit.milliSecond,
          );
          tx.setMeasurement(
            'advanced',
            advanced.inMilliseconds,
            unit: DurationSentryMeasurementUnit.milliSecond,
          );
          tx.setMeasurement('frames_dropped', s.droppedFrames);
          tx.setTag('engine', 'rust');
          tx.setTag('hwdec', s.hwdec.isEmpty ? 'none' : s.hwdec);
          if (expectW != null && s.width != expectW) {
            throw StateError('rust decoded width ${s.width} != $expectW');
          }
          if (expectH != null && s.height != expectH) {
            throw StateError('rust decoded height ${s.height} != $expectH');
          }
          String diagSummary() =>
              'pos=${s.position.inMilliseconds}ms '
              'dur=${s.duration.inMilliseconds}ms '
              'ended=${s.ended} buf=${s.buffering} '
              'dec=${s.decodedFrames}(+$decodedDelta) '
              'hw=${s.hwdec} audErr=${s.audioError} '
              'pres=${diag?.present.presented ?? -1} '
              'sup=${diag?.present.superseded ?? -1} '
              'rErr=${diag?.render.errors ?? -1} '
              'late=${diag?.drops.lateSync ?? -1} '
              'rebuf=${diag?.rebuffer.count ?? -1}(${diag?.rebuffer.lastCause ?? ""})';
          final playedToEnd =
              s.ended &&
              s.duration.inMilliseconds >= 1000 &&
              s.position.inMilliseconds >= s.duration.inMilliseconds - 500 &&
              s.decodedFrames >= 24;
          if (!playedToEnd && advanced.inMilliseconds < 500) {
            throw StateError(
              'rust playback stalled (advanced ${advanced.inMilliseconds} ms in 3 s; ${diagSummary()})',
            );
          }
          if (!playedToEnd && decodedDelta <= 0) {
            throw StateError(
              'rust decoded no new frames in 3 s (${diagSummary()})',
            );
          }
          if (reportPicture &&
              diag != null &&
              diag.present.path != 'none' &&
              diag.present.presented == 0) {
            throw StateError(
              'rust native presenter (${diag.present.path}) presented 0 frames (${diagSummary()})',
            );
          }
          return m;
        }
      }
      // Rust handed over to libmpv or failed fatally: wait briefly for libmpv if handing over.
      if (PlayerScreen.debugActivePlayer.value == null &&
          PlayerScreen.debugFatalError.value == null) {
        await _until(
          t,
          () =>
              PlayerScreen.debugActivePlayer.value != null ||
              PlayerScreen.debugFatalError.value != null,
          const Duration(seconds: 15),
          'fallback player screen',
        );
      }
    }

    if (PlayerScreen.debugFatalError.value != null) {
      throw StateError(
        'player fatal error: ${PlayerScreen.debugFatalError.value} '
        '(log: ${PlayerScreen.debugEngineLog.join('; ')})',
      );
    }

    final p = PlayerScreen.debugActivePlayer.value!;
    logSub = p.stream.log.listen((l) {
      mpvLog.add(_redact('[${l.level}] ${l.prefix}: ${l.text.trim()}'));
      if (mpvLog.length > 25) mpvLog.removeAt(0);
    });
    errSub = p.stream.error.listen((e) {
      if (isFatalPlayerError(e)) {
        playerError ??= e;
      } else if (notices.length < 5) {
        notices.add(_redact(e));
      }
    });
    try {
      await _until(
        t,
        () => playerError != null || (p.state.width ?? 0) > 0,
        openTimeout,
        'first video frame',
      );
    } on Object catch (e) {
      final video = PlayerScreen.debugVideo;
      throw StateError(
        '$e (native ${video?.attachedPath}/${video?.path}, '
        'player open: ${PlayerScreen.debugActivePlayer.value != null})',
      );
    }
    if (playerError != null) throw StateError('player error: $playerError');
    final ttff = sw.elapsedMilliseconds;
    final startPos = p.state.position;
    // Watch ~3 s of wall time and measure how far playback really got.
    await _settle(t, const Duration(seconds: 3));
    final advanced = p.state.position - startPos;
    if (playerError != null) throw StateError('player error: $playerError');
    final m = <String, Object?>{
      'engine': 'mpv',
      if (PlayerScreen.debugEngineLog.isNotEmpty)
        'fallback_reason': PlayerScreen.debugEngineLog.join('; '),
      'ttff_ms': ttff,
      'advanced_ms': advanced.inMilliseconds,
      'width': p.state.width,
      'height': p.state.height,
      'video_codec': await _prop(p, 'video-codec'),
      'pixfmt': await _prop(p, 'video-params/pixelformat'),
      'hwdec': await _prop(p, 'hwdec-current'),
      'audio_codec': await _prop(p, 'audio-codec-name'),
      'channels': await _prop(p, 'audio-params/channel-count'),
      'fps_out': await _prop(p, 'estimated-vf-fps'),
      'dropped_vo': int.tryParse(await _prop(p, 'frame-drop-count')) ?? -1,
      'dropped_dec':
          int.tryParse(await _prop(p, 'decoder-frame-drop-count')) ?? -1,
      'notices': notices,
    };
    if (reportPicture) {
      final video = PlayerScreen.debugVideo!;
      await video.refresh();
      // Give a slow native renderer another polling interval after playback starts.
      if (video.path != null && video.picture?.framesPresented == 0) {
        await _settle(t, const Duration(seconds: 2));
        await video.refresh();
      }
      final hdr = {
        'native_path': video.attachedPath,
        'native_error': video.attachError,
        'active_path': video.path ?? 'texture',
        'native_picture': video.picture?.toJson(),
        'frames_presented': video.picture?.framesPresented ?? 0,
        'picture_label': video.label,
      };
      m.addAll(hdr);
      hdr.forEach(tx.setData);
      if (video.attachedPath != null && video.picture?.framesPresented == 0) {
        throw StateError(
          'Native video (${video.attachedPath}) presented no frames after playback started',
        );
      }
    }
    await _shot(t, 'player/$shotName');
    // Real streams often open on black (a trailer's fade-in): look again before calling it blank.
    var varied = await _frameShot(t, p, shotName);
    for (var i = 0; i < 3 && !varied; i++) {
      await _settle(t, const Duration(milliseconds: 1500));
      varied = await _frameShot(t, p, shotName);
    }
    m['frame_varied'] = varied;
    tx.setMeasurement(
      'ttff',
      ttff,
      unit: DurationSentryMeasurementUnit.milliSecond,
    );
    tx.setMeasurement(
      'advanced',
      advanced.inMilliseconds,
      unit: DurationSentryMeasurementUnit.milliSecond,
    );
    tx.setMeasurement(
      'frames_dropped',
      ((m['dropped_vo'] as int).clamp(0, 1 << 30)) +
          ((m['dropped_dec'] as int).clamp(0, 1 << 30)),
    );
    tx.setTag('engine', 'mpv');
    tx.setTag('hwdec', '${m['hwdec']}'.isEmpty ? 'none' : '${m['hwdec']}');
    if (expectW != null && m['width'] != expectW) {
      throw StateError('decoded width ${m['width']} != $expectW');
    }
    if (expectH != null && m['height'] != expectH) {
      throw StateError('decoded height ${m['height']} != $expectH');
    }
    if (advanced.inMilliseconds < 500) {
      throw StateError(
        'playback stalled (advanced ${advanced.inMilliseconds} ms in 3 s)',
      );
    }
    // Android decodes straight onto the display surface (MediaCodec): mpv's screenshot can't read
    // those frames and returns black, so there the pixel check is informational — first frame,
    // decoded size and advancing playback above still prove the video plays.
    final hw = '${m['hwdec']}';
    final hardwareFrames = Platform.isAndroid || (hw.isNotEmpty && hw != 'no');
    if (m['frame_varied'] == false) {
      // Hardware-decoded frames (MediaCodec surfaces, VA-API dma-bufs) can't be read back by
      // mpv's screenshot ("Input image format vaapi not supported by libswscale").
      if (hardwareFrames) {
        m['frame_check'] = 'unavailable (hardware surface)';
      } else {
        throw StateError('decoded frame is blank');
      }
    }
    return m;
  } catch (e) {
    // The last mpv log lines say *why* (TLS, demuxer, decoder…): keep them with the failure.
    throw StateError(
      '$e${mpvLog.isEmpty ? '' : '\nmpv log:\n${mpvLog.join('\n')}'}',
    );
  } finally {
    await logSub?.cancel();
    await errSub?.cancel();
    // How long the player takes to let go (native decoder and picture teardown): a slow close
    // shows up as the next clip's slow first frame.
    final closing = Stopwatch()..start();
    await app.closePlayer();
    await _until(
      t,
      () =>
          PlayerScreen.debugActivePlayer.value == null &&
          PlayerScreen.debugRust.value == null &&
          PlayerScreen.debugPendingShutdowns == 0,
      const Duration(seconds: 10),
      'player close',
    );
    final st = await t.runAsync(
      () => VeyloBridge.instance.rustPlayerState().catchError(
        (_) => <String, dynamic>{'active': false},
      ),
    );
    if (st?['active'] == true) {
      throw StateError('rust_player_state still active after closePlayer()');
    }
    tx.setMeasurement(
      'close',
      closing.elapsedMilliseconds,
      unit: DurationSentryMeasurementUnit.milliSecond,
    );
    tx.setTag('close_ms', '${closing.elapsedMilliseconds}');
    await _settle(t, const Duration(milliseconds: 600));
  }
}

/// Plays a 4K VP9 file with a light 720p one behind it. Where the device can't decode the heavy
/// one in time (CI's emulators), decode health must switch to the light one and play it; where it
/// can, the heavy one must play on without a switch. Either way, a struggling file left playing
/// fails the step.
Future<Map<String, Object?>> _slowDecodeSwitch(
  WidgetTester t,
  AppState app,
  Map<String, dynamic> f,
) async {
  SourceItem source(String file, String quality, String codec) => SourceItem(
    addon: 'Runtime test',
    name: file,
    description: '',
    url: '$_clipBase/$file',
    filename: file,
    quality: quality,
    kind: 'direct',
    headers: const {},
    offTitle: false,
    verified: true,
    videoCodec: codec,
  );
  final heavy = source(f['heavy'] as String, '2160p', 'vp9');
  final light = source(f['light'] as String, '720p', 'avc');
  final lightWidth = (f['light_width'] as num).toInt();
  final seconds = (f['seconds'] as num).toInt();
  PlayerScreen.debugFailovers.clear();
  PlayerScreen.debugDecodeLog.clear();
  app.startPlaySession(
    PlaySession(
      title: 'Slow decode',
      subtitle: 'Runtime test',
      url: heavy.url,
      sources: [heavy, light],
    ),
  );
  final m = <String, Object?>{
    'lifecycle': '${WidgetsBinding.instance.lifecycleState}',
  };
  try {
    int currentWidth() =>
        PlayerScreen.debugRust.value?.state.value.width ??
        PlayerScreen.debugActivePlayer.value?.state.width ??
        0;
    Duration currentPos() =>
        PlayerScreen.debugRust.value?.state.value.position ??
        PlayerScreen.debugActivePlayer.value?.state.position ??
        Duration.zero;
    Future<int> currentDrops() async {
      final r = PlayerScreen.debugRust.value;
      if (r != null) return r.state.value.droppedFrames;
      final p = PlayerScreen.debugActivePlayer.value;
      if (p == null) return 0;
      return (int.tryParse(await _prop(p, 'frame-drop-count')) ?? 0) +
          (int.tryParse(await _prop(p, 'decoder-frame-drop-count')) ?? 0);
    }

    await _until(
      t,
      () =>
          PlayerScreen.debugRust.value != null ||
          PlayerScreen.debugActivePlayer.value != null,
      const Duration(seconds: 20),
      'player screen',
    );
    await _until(
      t,
      () => currentWidth() > 0,
      const Duration(seconds: 45),
      'first video frame',
    );
    m['engine'] = PlayerScreen.debugEngine;
    final clock = Stopwatch()..start();
    final start = currentPos();
    var drops = 0;
    var advanced = Duration.zero;
    bool switched() =>
        PlayerScreen.debugFailovers.contains('too slow to decode');
    // Two 8 s windows with readings every 4 s rule within ~20 s once frames
    // flow; on a software-decoded VM the heavy clip's startup or engine
    // handover can eat 15+ s before DecodeHealth starts its first window, so
    // keep watching until either the film nears its end or a wall cap hits.
    final maxFilm = Duration(seconds: (seconds * 0.85).round());
    final maxWall = Duration(seconds: seconds + 20);
    while (clock.elapsed < maxWall && advanced < maxFilm && !switched()) {
      await _settle(t, const Duration(seconds: 1));
      if (switched()) break;
      advanced = currentPos() - start;
      drops = await currentDrops();
    }
    m['watched_ms'] = clock.elapsedMilliseconds;
    m['heavy_advanced_ms'] = advanced.inMilliseconds;
    m['heavy_dropped'] = drops;
    m['switched'] = switched();
    m['failovers'] = List<String>.of(PlayerScreen.debugFailovers);
    m['decode_log'] = List<String>.of(PlayerScreen.debugDecodeLog);
    if (switched()) {
      await _until(
        t,
        () => currentWidth() == lightWidth,
        const Duration(seconds: 30),
        'the light source after the switch',
      );
      final at = currentPos();
      await _settle(t, const Duration(seconds: 3));
      m['light_advanced_ms'] = (currentPos() - at).inMilliseconds;
      if ((m['light_advanced_ms'] as int) < 1000) {
        throw StateError('switched, but the light source did not play: $m');
      }
      return m;
    }
    // No switch: the heavy file must really have kept up.
    final wall = clock.elapsedMilliseconds / 1000;
    final film = advanced.inMilliseconds / 1000;
    final dropRatio = film > 0 ? drops / (film * 30) : 0.0;
    if (wall > 20 && (film < wall * 0.5 || dropRatio > 0.35)) {
      throw StateError(
        'the heavy file struggled (${film.toStringAsFixed(1)} s of film in '
        '${wall.toStringAsFixed(1)} s, ${(dropRatio * 100).round()}% dropped) '
        'and no switch happened: $m',
      );
    }
    m['switch_needed'] = false;
    return m;
  } finally {
    await app.closePlayer();
    await _until(
      t,
      () =>
          PlayerScreen.debugActivePlayer.value == null &&
          PlayerScreen.debugRust.value == null &&
          PlayerScreen.debugPendingShutdowns == 0,
      const Duration(seconds: 10),
      'player close',
    );
    await _settle(t, const Duration(milliseconds: 600));
  }
}

/// Verifies pause, resume and seek on the active Rust player (or records mpv fallback).
Future<Map<String, Object?>> _rustSeekAndPause(
  WidgetTester t,
  AppState app,
  String file,
) async {
  PlayerScreen.debugEngineLog.clear();
  PlayerScreen.debugFatalError.value = null;
  app.startPlaySession(
    PlaySession(
      title: 'Seek & Pause',
      subtitle: 'Runtime test',
      url: '$_clipBase/$file',
    ),
  );
  try {
    await _until(
      t,
      () =>
          PlayerScreen.debugRust.value != null ||
          PlayerScreen.debugActivePlayer.value != null,
      const Duration(seconds: 20),
      'player screen',
    );
    final rust = PlayerScreen.debugRust.value;
    if (rust == null) {
      return {
        'engine': 'mpv',
        'skipped': 'fell back to libmpv',
        'fallback_reason': PlayerScreen.debugEngineLog.join('; '),
      };
    }
    rust.wantDiagnostics = true;
    await _until(
      t,
      () => rust.state.value.width > 0 && rust.state.value.decodedFrames > 0,
      const Duration(seconds: 30),
      'rust first frame',
    );
    await _settle(t, const Duration(seconds: 1));
    await rust.pause();
    await _until(
      t,
      () => rust.state.value.paused,
      const Duration(seconds: 4),
      'rust pause state',
    );
    await _settle(t, const Duration(milliseconds: 300));
    await rust.refresh();
    final pausedAt = rust.state.value.position;
    await _settle(t, const Duration(milliseconds: 1200));
    await rust.refresh();
    final pausedDrift = (rust.state.value.position - pausedAt).abs();
    if (pausedDrift > const Duration(milliseconds: 350)) {
      throw StateError(
        'rust position drifted ${pausedDrift.inMilliseconds} ms while paused',
      );
    }
    await rust.play();
    // Wait up to 4 s for position to advance at least 500 ms past pausedAt.
    // On a loaded CI VM the audio reopen + first post-resume poll can consume
    // most of a fixed 1.5 s window (we saw 484 ms on Linux Xvfb).
    final resumeDeadline = DateTime.now().add(const Duration(seconds: 4));
    var resumedDelta = Duration.zero;
    while (DateTime.now().isBefore(resumeDeadline)) {
      await _settle(t, const Duration(milliseconds: 300));
      await rust.refresh();
      resumedDelta = rust.state.value.position - pausedAt;
      if (resumedDelta >= const Duration(milliseconds: 500)) break;
    }
    if (resumedDelta < const Duration(milliseconds: 500)) {
      final s = rust.state.value;
      throw StateError(
        'rust did not resume (advanced ${resumedDelta.inMilliseconds} ms; '
        'pos=${s.position.inMilliseconds}ms paused=${s.paused} ended=${s.ended} dec=${s.decodedFrames})',
      );
    }
    await rust.seekTo(const Duration(seconds: 15));
    await _until(
      t,
      () => rust.state.value.position >= const Duration(seconds: 13),
      const Duration(seconds: 8),
      'rust seek to 15 s',
    );
    final afterSeekDecoded = rust.state.value.decodedFrames;
    await _settle(t, const Duration(seconds: 2));
    await rust.refresh();
    final postSeekPos = rust.state.value.position;
    final postSeekDecoded = rust.state.value.decodedFrames - afterSeekDecoded;
    if (postSeekPos < const Duration(seconds: 13) ||
        postSeekPos > const Duration(seconds: 24)) {
      throw StateError(
        'rust seek landed out of range (${postSeekPos.inMilliseconds} ms)',
      );
    }
    if (postSeekDecoded <= 0) {
      throw StateError('rust stopped decoding after seek');
    }
    return {
      'engine': 'rust',
      'paused_drift_ms': pausedDrift.inMilliseconds,
      'resumed_ms': resumedDelta.inMilliseconds,
      'post_seek_ms': postSeekPos.inMilliseconds,
      'post_seek_decoded': postSeekDecoded,
    };
  } finally {
    await app.closePlayer();
    await _until(
      t,
      () =>
          PlayerScreen.debugActivePlayer.value == null &&
          PlayerScreen.debugRust.value == null &&
          PlayerScreen.debugPendingShutdowns == 0,
      const Duration(seconds: 10),
      'player close',
    );
    await _settle(t, const Duration(milliseconds: 600));
  }
}

/// Opens clip A then quickly replaces it with clip B: verifies no stale close/detach kills B.
Future<Map<String, Object?>> _rustRapidSwitch(
  WidgetTester t,
  AppState app,
  String fileA,
  String fileB,
) async {
  PlayerScreen.debugEngineLog.clear();
  PlayerScreen.debugFatalError.value = null;
  app.startPlaySession(
    PlaySession(title: 'Switch A', subtitle: 'Runtime test', url: '$_clipBase/$fileA'),
  );
  await _settle(t, const Duration(milliseconds: 250));
  final firstRust = PlayerScreen.debugRust.value;
  final firstMpv = PlayerScreen.debugActivePlayer.value;
  app.startPlaySession(
    PlaySession(title: 'Switch B', subtitle: 'Runtime test', url: '$_clipBase/$fileB'),
  );
  try {
    // The engine is read afresh on every tick: a controller seen once may be a replaced
    // screen's that is already closing, while the one that matters is the successor's.
    RustPlayerController? playing;
    bool secondRustPlaying() {
      final r = PlayerScreen.debugRust.value;
      final ready =
          r != null &&
          !identical(r, firstRust) &&
          r.active &&
          r.state.value.width > 0 &&
          r.state.value.decodedFrames > 0;
      if (ready) playing = r;
      return ready;
    }

    await _until(
      t,
      () {
        final r = PlayerScreen.debugRust.value;
        final m = PlayerScreen.debugActivePlayer.value;
        return (r != null && !identical(r, firstRust) && r.active) ||
            (m != null && !identical(m, firstMpv));
      },
      const Duration(seconds: 20),
      'second player screen',
    );
    final rust = PlayerScreen.debugRust.value;
    if (rust != null && !identical(rust, firstRust)) {
      try {
        await _until(
          t,
          secondRustPlaying,
          const Duration(seconds: 30),
          'second clip first frame',
        );
      } on TimeoutException {
        final r = PlayerScreen.debugRust.value;
        throw StateError(
          'second clip first frame timed out: '
          'rust=${r == null ? 'null' : 'set'} '
          'active=${r?.active} '
          'sameAsFirst=${identical(r, firstRust)} '
          'width=${r?.state.value.width} '
          'decoded=${r?.state.value.decodedFrames} '
          'engineLog=${PlayerScreen.debugEngineLog}',
        );
      }
      final live = playing!;
      final before = live.state.value.decodedFrames;
      await _settle(t, const Duration(seconds: 2));
      await live.refresh();
      final s = live.state.value;
      final delta = s.decodedFrames - before;
      final playedToEnd = s.ended && s.decodedFrames >= 24;
      if (!playedToEnd && delta <= 0) {
        throw StateError('second clip decoded 0 frames after rapid switch');
      }
      return {'engine': 'rust', 'decoded_frames': playedToEnd ? s.decodedFrames : delta};
    }
    final p = PlayerScreen.debugActivePlayer.value!;
    await _until(
      t,
      () => (p.state.width ?? 0) > 0,
      const Duration(seconds: 30),
      'second clip first frame (mpv)',
    );
    return {'engine': 'mpv', 'width': p.state.width};
  } finally {
    await app.closePlayer();
    await _until(
      t,
      () =>
          PlayerScreen.debugActivePlayer.value == null &&
          PlayerScreen.debugRust.value == null &&
          PlayerScreen.debugPendingShutdowns == 0,
      const Duration(seconds: 10),
      'player close',
    );
    final st = await t.runAsync(
      () => VeyloBridge.instance.rustPlayerState().catchError(
        (_) => <String, dynamic>{'active': false},
      ),
    );
    if (st?['active'] == true) {
      throw StateError('rust engine left active after rapid-switch close');
    }
    await _settle(t, const Duration(milliseconds: 600));
  }
}

/// Layout-shift detector (like the web's CLS): samples every `shift.*`-keyed widget of [root]
/// every 100 ms and reports any that moves or resizes by more than 2 px after it first appeared
/// — data or images landing late and pushing the page around.
/// When the title's logo slot first became visible (ms after opening): time-to-reveal.
int? _lastRevealMs;
int? _lastHomeContentMs;

Future<List<String>> _watchShifts(
  WidgetTester t,
  Finder root,
  Duration window, {
  Stopwatch? clock,
  bool home = false,
}) async {
  _lastRevealMs = null;
  _lastHomeContentMs = null;
  final first = <String, Rect>{};
  final firstAt = <String, int>{};
  final shifts = <String, String>{};
  final sw = clock ?? (Stopwatch()..start());
  while (sw.elapsed < window) {
    if (home) {
      await t.pump();
    } else {
      await t.pump(const Duration(milliseconds: 100));
    }
    if (root.evaluate().isEmpty) {
      if (home) {
        await Future<void>.delayed(
          Duration(milliseconds: _lastHomeContentMs == null ? 16 : 100),
        );
      }
      continue;
    }
    if (home && _lastHomeContentMs == null) {
      // A poster shelf, or the hero's title and text: on a short screen (TV at 960x540 dp) the
      // hero fills the view and the lazily built shelves below it don't exist yet.
      final content = find.descendant(
        of: root.first,
        matching: find.byWidgetPredicate(
          (w) =>
              w.key == const ValueKey('home.content') ||
              w.key == const ValueKey('shift.home.hero-content'),
        ),
      );
      if (content.evaluate().any((e) {
        final ro = e.renderObject;
        return ro != null && _effectiveOpacity(ro) >= 0.01;
      })) {
        _lastHomeContentMs = sw.elapsedMilliseconds;
      }
    }
    final keyed = find.descendant(
      of: root.first,
      matching: find.byWidgetPredicate(
        (w) =>
            w.key is ValueKey<String> &&
            (w.key! as ValueKey<String>).value.startsWith('shift.'),
      ),
    );
    for (final e in keyed.evaluate()) {
      final name = ((e.widget.key! as ValueKey<String>).value).substring(6);
      final ro = e.renderObject;
      if (ro is! RenderBox || !ro.hasSize || !ro.attached) continue;
      // Only what the user can see: content still hidden behind the reveal may settle freely.
      if (_effectiveOpacity(ro) < 0.01) continue;
      // Painted corners on screen (all ancestor transforms applied): catches slides and scales
      // from entrance animations or page transitions, not only layout moves.
      final tl = ro.localToGlobal(Offset.zero);
      final br = ro.localToGlobal(ro.size.bottomRight(Offset.zero));
      final r = Rect.fromPoints(tl, br);
      if (const bool.fromEnvironment('SHIFT_TRACE') &&
          name == 'title.actions') {
        debugPrint('TRACE ${sw.elapsedMilliseconds} actions=$r');
      }
      final base = first[name];
      if (base == null) {
        first[name] = r;
        firstAt[name] = sw.elapsedMilliseconds;
        if (name == (home ? 'home.hero-content' : 'title.logo')) {
          _lastRevealMs = sw.elapsedMilliseconds;
          if (home) _lastHomeContentMs ??= _lastRevealMs;
        }
        continue;
      }
      final dy = r.top - base.top,
          dx = r.left - base.left,
          dh = r.height - base.height,
          dw = r.width - base.width;
      if ((dy.abs() > 1.5 ||
              dx.abs() > 1.5 ||
              dh.abs() > 1.5 ||
              dw.abs() > 1.5) &&
          !shifts.containsKey(name)) {
        shifts[name] =
            '$name moved dy=${dy.round()} dx=${dx.round()} dh=${dh.round()} dw=${dw.round()} at ${sw.elapsedMilliseconds} ms '
            '(appeared at ${firstAt[name]} ms)';
      }
    }
    if (home) {
      await Future<void>.delayed(
        Duration(milliseconds: _lastHomeContentMs == null ? 16 : 100),
      );
    }
  }
  return shifts.values.toList();
}

/// Product of every ancestor opacity (Opacity / AnimatedOpacity / FadeTransition).
double _effectiveOpacity(RenderObject ro) {
  var o = 1.0;
  RenderObject? n = ro;
  while (n != null) {
    if (n is RenderOpacity) o *= n.opacity;
    if (n is RenderAnimatedOpacity) o *= n.opacity.value;
    n = n.parent;
  }
  return o;
}

MediaItem? _firstOf(Map<String, dynamic> res, String type) {
  for (final r in (res['results'] as List<dynamic>? ?? [])) {
    final m = (r as Map<String, dynamic>)['media'] as Map<String, dynamic>?;
    if (m != null && m['type'] == type) return MediaItem.fromJson(m);
  }
  return null;
}

void main() {
  final binding = IntegrationTestWidgetsFlutterBinding.ensureInitialized();
  binding.framePolicy = LiveTestWidgetsFlutterBindingFramePolicy.fullyLive;

  testWidgets('Veylo runtime: whole app + player matrix ($_target)', (t) async {
    await _initSentry();
    final frameworkErrors = <String>[];
    final previousOnError = FlutterError.onError;
    // Collect framework errors (overflows, build exceptions) per step instead of aborting the run.
    FlutterError.onError = (d) {
      if (d.library == 'image resource service') {
        return; // dead poster URLs are expected
      }
      final text = _redact(d.exceptionAsString());
      frameworkErrors.add(text);
      unawaited(
        Sentry.captureException(
          d.exception,
          stackTrace: d.stack,
          withScope: (s) async {
            await s.setTag('kind', 'flutter-error');
            await s.setTag('library', d.library ?? 'framework');
          },
        ),
      );
    };

    if (Platform.isMacOS) {
      // Say why libmpv doesn't load, which media_kit's own error doesn't.
      final contents = File(Platform.resolvedExecutable).parent.parent;
      final path = '${contents.path}/Frameworks/libmpv.2.dylib';
      try {
        DynamicLibrary.open(path);
        debugPrint('libmpv: $path loads');
      } catch (e) {
        debugPrint(
          'libmpv: $path (exists: ${File(path).existsSync()}) does not load: $e',
        );
      }
    }
    // Linux plays strictly through Veylo's own Rust engine and never loads libmpv.
    if (!Platform.isLinux) {
      MediaKit.ensureInitialized(libmpv: bundledLibmpv());
    }
    Future<void> watchHome(
      String pass,
      Duration window,
      Future<void> Function() enter,
    ) async {
      await _step('shift.home-$pass', (tx) async {
        final before = frameworkErrors.length;
        final clock = Stopwatch()..start();
        await enter();
        final shifts = await _watchShifts(
          t,
          find.byType(HomeScreen),
          window,
          clock: clock,
          home: true,
        );
        final reveal = _lastHomeContentMs;
        tx.setMeasurement('layout_shifts', shifts.length);
        if (reveal != null) {
          tx.setMeasurement(
            'home_reveal',
            reveal,
            unit: DurationSentryMeasurementUnit.milliSecond,
          );
        }
        await _shot(t, 'home-$pass');
        if (shifts.isNotEmpty) {
          throw StateError('layout shifts: ${shifts.join(' | ')}');
        }
        if (frameworkErrors.length > before) {
          throw StateError(
            'framework errors: ${frameworkErrors.sublist(before).take(3).join(' | ')}',
          );
        }
        if (reveal == null) {
          // Say what Home had, so a failure in CI explains itself in Sentry.
          var state = 'app state not found';
          final scope = find.byType(AppStateScope);
          if (scope.evaluate().isNotEmpty) {
            final inside = find.descendant(
              of: scope,
              matching: find.byWidgetPredicate((_) => true),
            );
            final a = AppStateScope.read(t.element(inside.first));
            final loaded = a.homeRows
                .where((r) => a.shelfNotifier(r.key).value?.isNotEmpty == true)
                .length;
            final failed = a.homeRows
                .where((r) => a.shelfErrorNotifier(r.key).value != null)
                .length;
            state =
                'initialized=${a.initialized} loading=${a.homeLoading} rows=${a.homeRows.length} '
                'shelves_loaded=$loaded shelves_failed=$failed tonight=${a.tonightPicks.length} '
                'error=${a.homeError == null ? 'none' : _redact(a.homeError!)} '
                'view=${t.view.physicalSize}/${t.view.devicePixelRatio}';
          }
          throw StateError('Home showed no content during the watch ($state)');
        }
        return {
          'shifts': 0,
          'home_reveal_ms': reveal,
          'home_hero_reveal_ms': _lastRevealMs,
        };
      });
    }

    // Pin the boot viewport on Linux so the compositor's initial window
    // configure cannot be mistaken for content shifting inside a viewport.
    // Pin it at the window's own physical size: Flutter discards every frame
    // whose size differs from the view's, so on X11 (where the Rust video is a
    // Flutter texture) a mismatched size prevents populate() from ever running.
    if (Platform.isLinux) {
      final windowSize = t.view.physicalSize;
      t.view.devicePixelRatio = 1;
      t.view.physicalSize =
          windowSize.isEmpty ? const Size(1280, 800) : windowSize;
      addTearDown(t.view.resetPhysicalSize);
      addTearDown(t.view.resetDevicePixelRatio);
    }
    // As main() does: know whether this is a TV before the first frame.
    await AppChannel.isTv();
    await watchHome('cold', const Duration(seconds: 8), () async {
      await t.pumpWidget(
        RepaintBoundary(key: _shotKey, child: const VeyloApp()),
      );
    });
    late AppState app;

    await _step('boot', (tx) async {
      final inside = find.descendant(
        of: find.byType(AppStateScope),
        matching: find.byWidgetPredicate((_) => true),
      );
      app = AppStateScope.read(t.element(inside.first));
      await _until(
        t,
        () => app.initialized || app.initError != null,
        const Duration(seconds: 60),
        'backend init',
      );
      if (app.initError != null) {
        throw StateError('init failed: ${app.initError}');
      }
      final f = await VeyloBridge.instance.call('force_reports', {
        'target': _target,
      });
      return {'version': app.version, 'rust_sentry': f['available']};
    });
    if (!app.initialized) {
      FlutterError.onError = previousOnError;
      fail('backend did not start; see Sentry for details');
    }

    await _step('picks.ai', (tx) async {
      final res = await VeyloBridge.instance.call('picks_ai_check');
      if (res['ok'] != true || res['ai_failed'] == true) {
        throw StateError('Picks AI unavailable: $res');
      }
      return {
        'dim': res['dim'],
        'near': (res['near'] as num?)?.toStringAsFixed(3),
        'far': (res['far'] as num?)?.toStringAsFixed(3),
      };
    });

    // An add-on link opens the "Install add-on?" dialog showing only the host, and nothing is
    // fetched until the user presses Inspect (no network here: the host does not resolve).
    await _step('deeplink.dialog', (tx) async {
      final bridge = VeyloBridge.instance;
      final before = bridge.previewCalls;
      await app.openDeepLink('junk');
      if (app.deepLinkUrl != null) {
        throw StateError('a non-add-on link opened the dialog');
      }
      await app.openDeepLink(
        'stremio://deeplink-test.invalid/secret-path/manifest.json',
      );
      await _until(
        t,
        () =>
            find.byKey(const ValueKey('deep-link-modal')).evaluate().isNotEmpty,
        const Duration(seconds: 10),
        'deep link dialog',
      );
      await _settle(t, const Duration(milliseconds: 600));
      if (find.text('Install add-on?').evaluate().isEmpty) {
        throw StateError('dialog title missing');
      }
      if (find.textContaining('deeplink-test.invalid').evaluate().isEmpty) {
        throw StateError('host not shown');
      }
      if (find.text('Inspect add-on').evaluate().isEmpty) {
        throw StateError('Inspect button missing');
      }
      if (find.textContaining('secret-path').evaluate().isNotEmpty) {
        throw StateError('dialog shows the link path');
      }
      if (bridge.previewCalls != before) {
        throw StateError('the link was fetched before Inspect');
      }
      await _shot(t, 'deeplink-dialog');
      app.closeDeepLink();
      await _settle(t, const Duration(milliseconds: 400));
      if (find.byKey(const ValueKey('deep-link-modal')).evaluate().isNotEmpty) {
        throw StateError('dialog did not close');
      }
      return null;
    });

    Future<void> screen(
      String name,
      Future<void> Function() go, {
      Duration settle = const Duration(seconds: 3),
    }) => _step('screen.$name', (tx) async {
      final before = frameworkErrors.length;
      await go();
      await _settle(t, settle);
      await _shot(t, name);
      if (frameworkErrors.length > before) {
        throw StateError(
          'framework errors: ${frameworkErrors.sublist(before).take(3).join(' | ')}',
        );
      }
      return null;
    });

    await screen('home', () async {
      await _until(
        t,
        () => app.homeRows.isNotEmpty,
        const Duration(seconds: 45),
        'home rows',
      );
    }, settle: const Duration(seconds: 5));

    app.setTab(VeyloTab.library);
    await _settle(t, const Duration(milliseconds: 600));
    await watchHome(
      'warm',
      const Duration(seconds: 6),
      () async => app.setTab(VeyloTab.home),
    );

    await _step('navigation.home-directional-focus', (tx) async {
      final homeTabIcon = find.descendant(
        of: find.byKey(const ValueKey('dock-tab-home')),
        matching: find.byType(VeyloIcon),
      );
      Focus.of(t.element(homeTabIcon)).requestFocus();
      await t.pump();
      bool onHomeContent() {
        final focused = FocusManager.instance.primaryFocus?.context;
        final poster = focused?.findAncestorWidgetOfExactType<PosterCard>();
        final play = focused?.findAncestorWidgetOfExactType<VeyloPill>();
        return focused?.findAncestorWidgetOfExactType<HomeScreen>() != null &&
            (poster != null || play?.key == const ValueKey('home-hero-play'));
      }

      for (var step = 0; step < 8 && !onHomeContent(); step++) {
        // Give the physical key too: the simulator can't map it on every host platform.
        await simulateKeyDownEvent(
          LogicalKeyboardKey.arrowDown,
          physicalKey: PhysicalKeyboardKey.arrowDown,
        );
        await simulateKeyUpEvent(
          LogicalKeyboardKey.arrowDown,
          physicalKey: PhysicalKeyboardKey.arrowDown,
        );
        await t.pump();
        await _settle(t, const Duration(milliseconds: 220));
      }
      expect(onHomeContent(), isTrue);
      return null;
    });

    // The remote's Play key on a poster plays that title (Veylo starts finding a source).
    await _step('navigation.play-key-on-poster', (tx) async {
      final poster = find.descendant(
        of: find.byType(HomeScreen),
        matching: find.byType(PosterCard),
      );
      if (poster.evaluate().isEmpty) return {'skipped': 'no poster on Home'};
      final card = t.widget<PosterCard>(poster.first);
      // The poster's image sits inside its focus wrapper.
      final focusNode = Focus.maybeOf(
        t.element(
          find
              .descendant(
                of: poster.first,
                matching: find.byType(FallbackImage),
              )
              .first,
        ),
      );
      if (focusNode == null) {
        throw StateError('PosterCard for "${card.media.name}" has no Focus ancestor');
      }
      focusNode.requestFocus();
      await t.pump();
      // Latch synchronously: with zero configured add-ons on CI, autoplay can finish and clear
      // pendingPlayerTitle in ~3 ms (faster than the next frame pump) and fall back to opening
      // the title page.
      var sawPending = false;
      var pendingTitle = '';
      void onAppChanged() {
        if (app.pendingPlayerTitle != null || app.activePlayer != null) {
          sawPending = true;
          pendingTitle = app.pendingPlayerTitle ?? pendingTitle;
        }
      }
      app.addListener(onAppChanged);
      try {
        // Use platform: 'android' for media keys because flutter_test's Linux/macOS key maps lack
        // mediaPlayPause and throw a null check in profile mode; HardwareKeyboard dispatch itself
        // is platform-independent.
        await simulateKeyDownEvent(
          LogicalKeyboardKey.mediaPlayPause,
          physicalKey: PhysicalKeyboardKey.mediaPlayPause,
          platform: 'android',
        );
        await simulateKeyUpEvent(
          LogicalKeyboardKey.mediaPlayPause,
          physicalKey: PhysicalKeyboardKey.mediaPlayPause,
          platform: 'android',
        );
        await t.pump();
      } finally {
        app.removeListener(onAppChanged);
      }
      final started =
          sawPending ||
          app.pendingPlayerTitle != null ||
          app.activePlayer != null ||
          app.openedTitle?.key == card.media.key;
      final title = pendingTitle.isNotEmpty
          ? pendingTitle
          : (app.pendingPlayerTitle ?? '');
      app.cancelPendingPlay();
      if (app.activePlayer != null) await app.closePlayer();
      if (app.openedTitle != null) app.closeTitle();
      app.dismissToast();
      await _settle(t, const Duration(milliseconds: 600));
      if (!started) {
        throw StateError('Play key on "${card.media.name}" started nothing');
      }
      return {'started': title.isNotEmpty || started};
    });

    // Picks AI on this platform: a vibe (plot) search only works with the on-device model loaded.
    await _step('ai.vibe-search', (tx) async {
      final res = await t.runAsync(
        () => VeyloBridge.instance.search(
          'a crew of thieves plans an elaborate heist',
          vibe: true,
        ),
      );
      final items = (res?['items'] as List<dynamic>? ?? []);
      tx.setMeasurement('vibe_results', items.length);
      if (items.isEmpty) {
        throw StateError('vibe search returned nothing (Picks AI not loaded?)');
      }
      return {'vibe_results': items.length};
    });

    MediaItem? movie;
    MediaItem? series;
    await screen('search', () async {
      app.openSearch(query: 'The Matrix');
      final res = await VeyloBridge.instance.search('The Matrix');
      movie = _firstOf(res, 'movie');
      series = _firstOf(
        await VeyloBridge.instance.search('Breaking Bad'),
        'series',
      );
      if (movie == null) throw StateError('search found no film');
    }, settle: const Duration(seconds: 5));

    // Title pages: opened cold (first visit) and again (disk/session cache), watched for layout
    // shifts while their data and images land.
    Future<void> titlePage(String name, MediaItem m) async {
      for (final pass in ['cold', 'reopen']) {
        await _step('shift.$name-$pass', (tx) async {
          app.closeSearch();
          app.closeTitle();
          await _settle(t, const Duration(milliseconds: 600));
          app.openTitle(m);
          final shifts = await _watchShifts(
            t,
            find.byType(TitleScreen),
            const Duration(seconds: 7),
          );
          tx.setMeasurement('layout_shifts', shifts.length);
          if (_lastRevealMs != null) {
            tx.setMeasurement(
              'reveal',
              _lastRevealMs!,
              unit: DurationSentryMeasurementUnit.milliSecond,
            );
          }
          await _shot(t, '$name-$pass');
          if (shifts.isNotEmpty) {
            throw StateError('layout shifts: ${shifts.join(' | ')}');
          }
          return {'shifts': 0, 'reveal_ms': _lastRevealMs};
        });
      }
    }

    if (movie != null) await titlePage('title-movie', movie!);
    if (series != null) await titlePage('title-series', series!);
    if (movie != null) {
      await _step('navigation.back-from-title', (tx) async {
        app.closeSearch();
        app.setTab(VeyloTab.home);
        app.openTitle(movie!);
        await _settle(t, const Duration(milliseconds: 350));
        expect(find.byType(TitleScreen), findsOneWidget);
        expect(await t.binding.handlePopRoute(), isTrue);
        await _settle(t, const Duration(milliseconds: 350));
        expect(app.openedTitle, isNull);
        expect(app.tab, VeyloTab.home);
        expect(find.byType(VeyloApp), findsOneWidget);
        expect(find.byType(HomeScreen), findsOneWidget);
        return null;
      });
    }

    // Picks holds still while its pair, the cards' extras, artwork and colours land: first
    // visit (cold), then the next pair after a real vote.
    String? picksPair() {
      final keys = find
          .descendant(
            of: find.byType(PicksScreen),
            matching: find.byWidgetPredicate((w) {
              final k = w.key;
              return k is ValueKey<String> &&
                  (k.value.startsWith('left-') || k.value.startsWith('right-'));
            }),
          )
          .evaluate()
          .map((e) => (e.widget.key! as ValueKey<String>).value)
          .toList();
      return keys.isEmpty ? null : (keys..sort()).join('|');
    }

    Future<void> watchPicks(String pass, Future<String?> Function() enter) =>
        _step('shift.picks-$pass', (tx) async {
          final skipped = await enter();
          if (skipped != null) return {'skipped': skipped};
          final shifts = await _watchShifts(
            t,
            find.byType(PicksScreen),
            const Duration(seconds: 7),
          );
          tx.setMeasurement('layout_shifts', shifts.length);
          await _shot(t, 'picks-$pass');
          if (shifts.isNotEmpty) {
            throw StateError('layout shifts: ${shifts.join(' | ')}');
          }
          return {'shifts': 0};
        });

    await watchPicks('cold', () async {
      app.closeSearch();
      app.closeTitle();
      app.setTab(VeyloTab.picks);
      // Past the tab's own entrance (fade and 16 px slide) before watching.
      await _settle(t, const Duration(milliseconds: 400));
      return null;
    });
    // The heading's vote count: it changes once the vote has brought the next pair (on a
    // phone only the visible card of the pair is built, so the cards can't tell).
    String? picksVotes() {
      final count = find.descendant(
        of: find.byType(PicksScreen),
        matching: find.byWidgetPredicate(
          (w) => w is Text && RegExp(r'^\d+ votes?$').hasMatch(w.data ?? ''),
        ),
      );
      return count.evaluate().isEmpty
          ? null
          : (count.evaluate().first.widget as Text).data;
    }

    await watchPicks('vote', () async {
      final before = picksVotes();
      final keep = find.descendant(
        of: find.byType(PicksScreen),
        matching: find.text('Keep'),
      );
      if (picksPair() == null || keep.evaluate().isEmpty) {
        return 'no pair on Picks';
      }
      await t.tap(keep.first);
      await _until(
        t,
        () => picksVotes() != null && picksVotes() != before,
        const Duration(seconds: 20),
        'the vote to land',
      );
      // The kept card's spring back from its "kept" scale is intended feedback.
      await _settle(t, const Duration(milliseconds: 400));
      return null;
    });
    app.setTab(VeyloTab.home);
    await _settle(t, const Duration(milliseconds: 600));

    await _step('screen.picks-390x844-no-overflow', (tx) async {
      final size = t.view.physicalSize;
      final ratio = t.view.devicePixelRatio;
      final errorsBefore = frameworkErrors.length;
      try {
        t.view.devicePixelRatio = 1;
        t.view.physicalSize = const Size(390, 844);
        app.setTab(VeyloTab.picks);
        await _settle(t, const Duration(seconds: 4));
        expect(find.byType(PicksScreen), findsOneWidget);
        expect(frameworkErrors.skip(errorsBefore), isEmpty);
      } finally {
        t.view.physicalSize = size;
        t.view.devicePixelRatio = ratio;
        app.setTab(VeyloTab.home);
        await _settle(t);
      }
      return null;
    });
    for (final tab in [
      VeyloTab.picks,
      VeyloTab.library,
      VeyloTab.settings,
      VeyloTab.home,
    ]) {
      await screen('tab-${tab.name}', () async {
        app.closeTitle();
        app.setTab(tab);
      }, settle: const Duration(seconds: 4));
    }

    void restoreHome() {
      if (app.searchOpen) app.closeSearch();
      if (app.openedTitle != null) app.closeTitle();
      if (app.tab != VeyloTab.home) app.setTab(VeyloTab.home);
    }

    Future<void> frameStep(
      String scenario,
      Future<String?> Function() action,
    ) => _step('frames.$scenario', (tx) async {
      final before = frameworkErrors.length;
      restoreHome();
      String? skipped;
      final Map<String, Object?> metrics;
      try {
        metrics = await _frames(t, tx, scenario, () async {
          skipped = await action();
        });
      } finally {
        restoreHome();
      }
      if (frameworkErrors.length > before) {
        throw StateError(
          'framework errors: ${frameworkErrors.sublist(before).take(3).join(' | ')}',
        );
      }
      return {...metrics, 'skipped': ?skipped};
    });

    const transitionSettle = Duration(milliseconds: 900);
    await frameStep('home-scroll', () async {
      final home = find.byType(HomeScreen);
      final skipped = <String>[];
      final vertical = _scrollPosition(t, home, Axis.vertical);
      if (vertical == null) {
        skipped.add('Home has no vertical scroll extent');
      } else {
        await _scrollRoundTrip(
          t,
          vertical,
          2400,
          const Duration(milliseconds: 1400),
        );
      }
      final shelf = _scrollPosition(t, home, Axis.horizontal);
      if (shelf == null) {
        skipped.add('Home has no scrollable shelf in the widget tree');
      } else {
        await _scrollRoundTrip(t, shelf, 1600, transitionSettle);
      }
      return skipped.isEmpty ? null : skipped.join(' | ');
    });

    // One step per tab (each opened from Home), so a slow first build points at its screen.
    for (final tab in [VeyloTab.picks, VeyloTab.library, VeyloTab.settings]) {
      await frameStep('tab-${tab.name}', () async {
        app.setTab(tab);
        await _settle(t, transitionSettle);
        return null;
      });
    }

    if (movie case final selectedMovie?) {
      await frameStep('title-open', () async {
        app.openTitle(selectedMovie);
        await _settle(t, const Duration(milliseconds: 2500));
        final title = _scrollPosition(
          t,
          find.byType(TitleScreen),
          Axis.vertical,
        );
        if (title != null) {
          await _scrollRoundTrip(
            t,
            title,
            1800,
            const Duration(milliseconds: 1200),
          );
        }
        app.closeTitle();
        await _settle(t, transitionSettle);
        return title == null ? 'Title has no vertical scroll extent' : null;
      });
    }

    await frameStep('search-open', () async {
      app.openSearch(query: 'The Matrix');
      await _settle(t, const Duration(milliseconds: 2500));
      app.closeSearch();
      await _settle(t, transitionSettle);
      return null;
    });

    await frameStep('toast', () async {
      try {
        for (var i = 1; i <= 3; i++) {
          app.showToast('Frame test $i', durationMs: 600);
          await _settle(t, transitionSettle);
        }
      } finally {
        app.dismissToast();
      }
      return null;
    });

    if (!Platform.isAndroid) {
      final original = t.view.physicalSize;
      final originalRatio = t.view.devicePixelRatio;
      final lastPlayed = app.lastPlayed;
      addTearDown(t.platformDispatcher.clearTextScaleFactorTestValue);
      addTearDown(t.view.resetViewPadding);
      final viewPadding = t.view.viewPadding;
      expect([
        viewPadding.left,
        viewPadding.top,
        viewPadding.right,
        viewPadding.bottom,
      ], everyElement(0));
      app.lastPlayedNotifier.value = SeenItem(
        media: MediaItem.fromJson(const {
          'id': 'dock-test',
          'type': 'movie',
          'name': 'A feature film with a long title for the Last Played pill',
        }),
        at: 0,
        whenLabel: '',
      );
      try {
        app.closeTitle();
        app.setTab(VeyloTab.home);
        for (final (width, scale) in const [
          (320, 1.0),
          (390, 1.0),
          (390, 1.3),
          (560, 1.0),
          (608, 1.0),
          (760, 1.0),
          (1280, 1.0),
          (2560, 1.0),
          (2560, 1.3),
          (608, 1.3),
          (320, 1.3),
        ]) {
          final name = 'dock-$width-${scale.toStringAsFixed(1)}';
          await _step('screen.$name', (tx) async {
            final before = frameworkErrors.length;
            t.view.devicePixelRatio = 1.0;
            t.view.physicalSize = Size(width.toDouble(), 800);
            t.platformDispatcher.textScaleFactorTestValue = scale;
            await _settle(t, const Duration(milliseconds: 350));

            Finder tab(VeyloTab tab) =>
                find.byKey(ValueKey('dock-tab-${tab.name}'));
            List<Rect> controls() => [
              for (final id in ['last-played', 'shortcuts', 'search'])
                t.getRect(find.byKey(ValueKey('topbar-$id'))),
            ];
            void checkGeometry(List<Rect> trailing) {
              final rects = [
                for (final item in VeyloTab.values) t.getRect(tab(item)),
                ...trailing,
              ];
              expect(rects.first.left, greaterThanOrEqualTo(0));
              expect(rects.last.right, lessThanOrEqualTo(width));
              for (var i = 1; i < rects.length; i++) {
                expect(rects[i - 1].right, lessThanOrEqualTo(rects[i].left));
              }
            }

            final trailing = controls();
            checkGeometry(trailing);
            if (width >= 560) {
              final active = tab(VeyloTab.home);
              final label = find.descendant(
                of: active,
                matching: find.text('Home'),
              );
              expect(label, findsOneWidget);
              expect(
                t.getRect(label).right,
                lessThanOrEqualTo(t.getRect(active).right),
              );
            }
            await _shot(t, name);

            final mouse = await t.createGesture(
              kind: ui.PointerDeviceKind.mouse,
            );
            await mouse.addPointer(location: const Offset(2, 2));
            try {
              await mouse.moveTo(t.getCenter(tab(VeyloTab.picks)));
              await _settle(t, const Duration(milliseconds: 350));
              expect(controls(), trailing);
              checkGeometry(trailing);
              expect(find.text('Picks'), findsOneWidget);
              await _shot(t, '$name-hover');
            } finally {
              await mouse.removePointer();
            }
            if (frameworkErrors.length > before) {
              throw StateError(
                'framework errors: ${frameworkErrors.sublist(before).take(3).join(' | ')}',
              );
            }
            return null;
          });
        }
        await screen('dock-608-insets', () async {
          const insets = FakeViewPadding(
            top: 32,
            left: 24,
            right: 18,
            bottom: 24,
          );
          t.view.physicalSize = const Size(608, 800);
          t.view.viewPadding = insets;
          t.platformDispatcher.textScaleFactorTestValue = 1.3;
          await _settle(t, const Duration(milliseconds: 350));

          final active = find.byKey(const ValueKey('dock-tab-home'));
          final settings = find.byKey(const ValueKey('dock-tab-settings'));
          final search = find.byKey(const ValueKey('topbar-search'));
          final activeRect = t.getRect(active);
          expect(activeRect.center.dy, insets.top + 42);
          expect(activeRect.left, greaterThan(insets.left));
          expect(t.getRect(search).right, lessThan(608 - insets.right));

          final strategy = FocusManager.instance.highlightStrategy;
          FocusManager.instance.highlightStrategy =
              FocusHighlightStrategy.alwaysTraditional;
          final button = find.descendant(
            of: settings,
            matching: find.byType(GestureDetector),
          );
          final focus = Focus.of(t.element(button));
          try {
            focus.requestFocus();
            await _settle(t, const Duration(milliseconds: 350));
            expect(find.text('Settings'), findsOneWidget);
            await _shot(t, 'dock-608-insets-focus');
          } finally {
            focus.unfocus();
            FocusManager.instance.highlightStrategy = strategy;
          }
        }, settle: const Duration(milliseconds: 350));
      } finally {
        t.view.resetViewPadding();
        app.lastPlayedNotifier.value = lastPlayed;
        t.view.physicalSize = original;
        t.view.devicePixelRatio = originalRatio;
        t.platformDispatcher.clearTextScaleFactorTestValue();
        await _settle(t);
      }
    }

    // Window/viewport sizes (desktop): phone-ish, laptop, 1080p, 1440p, TV 4K-scaled.
    if (!Platform.isAndroid) {
      final original = t.view.physicalSize;
      final originalRatio = t.view.devicePixelRatio;
      for (final s in const [
        Size(1024, 640),
        Size(1280, 720),
        Size(1920, 1080),
        Size(2560, 1440),
      ]) {
        final label = '${s.width.toInt()}x${s.height.toInt()}';
        await screen('size-$label-home', () async {
          t.view.devicePixelRatio = 1.0;
          t.view.physicalSize = s;
          app.setTab(VeyloTab.home);
        });
        if (movie != null) {
          await screen(
            'size-$label-title',
            () async => app.openTitle(movie!),
            settle: const Duration(seconds: 4),
          );
          app.closeTitle();
        }
      }
      await screen('size-390x844-home', () async {
        t.view.devicePixelRatio = 1.0;
        t.view.physicalSize = const Size(390, 844);
        app.setTab(VeyloTab.home);
      });
      t.view.physicalSize = original;
      t.view.devicePixelRatio = originalRatio;
      await _settle(t);
    }

    // Real streaming: the app's demo stream over the internet.
    if (app.demoStream.isNotEmpty && !_onlyScreens) {
      await _step(
        'player.demo-stream',
        (tx) => _play(
          t,
          app,
          tx,
          PlaySession(
            title: 'Runtime test',
            subtitle: 'Demo stream',
            url: app.demoStream,
          ),
          shotName: 'demo-stream',
          openTimeout: const Duration(seconds: 45),
        ),
      );
    }

    // Codec × size matrix over HTTP from the runner (like a real stream).
    Map<String, dynamic>? manifest;
    if (_clipBase.isNotEmpty && !_onlyScreens) {
      await _step('player.manifest', (tx) async {
        // The clip server is reached through adb reverse on emulators: retry a passing hiccup,
        // and name the error (runAsync swallows it).
        Object? lastError;
        for (var attempt = 0; attempt < 3 && manifest == null; attempt++) {
          if (attempt > 0) await _settle(t, const Duration(seconds: 2));
          manifest = await t.runAsync<Map<String, dynamic>?>(() async {
            final client = HttpClient();
            try {
              final req = await client.getUrl(
                Uri.parse('$_clipBase/manifest.json'),
              );
              final resp = await req.close();
              return jsonDecode(await resp.transform(utf8.decoder).join())
                  as Map<String, dynamic>;
            } catch (e) {
              lastError = e;
              return null;
            } finally {
              client.close();
            }
          });
        }
        if (manifest == null) {
          throw StateError(
            'clip manifest unavailable: ${_redact('$lastError')}',
          );
        }
        return {
          'clips': (manifest!['clips'] as List).length,
          'skipped': manifest!['skipped'],
        };
      });
      for (final c
          in (manifest?['clips'] as List<dynamic>? ?? [])
              .cast<Map<String, dynamic>>()) {
        final name = c['name'] as String;
        final isMpeg2OnLinux =
            Platform.isLinux && c['vcodec']?.toString() == 'mpeg2video';
        await _step(
          'clip.$name',
          (tx) => _play(
            t,
            app,
            tx,
            PlaySession(
              title: name,
              subtitle: 'Runtime matrix',
              hdr: c['hdr'] as String?,
              url: '$_clipBase/${c['file']}',
            ),
            shotName: name,
            expectW: (c['width'] as num).toInt(),
            expectH: (c['height'] as num).toInt(),
            // Every clip: the native picture path (HDR or SDR) must show frames, never black.
            reportPicture: true,
            expectUnsupported: isMpeg2OnLinux,
          ),
          tags: {
            'vcodec': '${c['vcodec']}',
            'acodec': '${c['acodec']}',
            'resolution': '${c['width']}x${c['height']}',
            if (c['hdr'] != null) 'hdr': '${c['hdr']}',
          },
        );
      }
    }

    // Native Rust player probe + behavioral checks (seek, pause/resume, rapid switch, HLS).
    if (!_onlyScreens) {
      await _step('rust.probe', (tx) async {
        final p = await t.runAsync(() => VeyloBridge.instance.rustPlayerProbe());
        if (p == null) throw StateError('rust_player_probe returned null');
        if (p['supported'] != true) {
          throw StateError('rust_player_probe unsupported: $p');
        }
        return {
          'engine': 'rust',
          'supported': p['supported'],
          'hw_codecs': p['hw_codecs'] ?? p['profiles'],
          'sw_codecs': p['sw_codecs'],
          'zero_copy_ready': p['zero_copy_ready'],
        };
      });
    }
    final hls = manifest?['hls'] as Map<String, dynamic>?;
    if (_clipBase.isNotEmpty && !_onlyScreens && hls != null) {
      await _step(
        'rust.hls-separate-audio',
        (tx) => _play(
          t,
          app,
          tx,
          PlaySession(
            title: 'HLS trailer path',
            subtitle: 'Separate fMP4 audio rendition',
            url: '$_clipBase/${hls['file']}',
          ),
          shotName: 'hls-yt',
          expectW: (hls['width'] as num).toInt(),
          expectH: (hls['height'] as num).toInt(),
          reportPicture: true,
        ),
      );
    }

    // Decode health: a file this device can't decode in time gives way to the next source.
    final failover = manifest?['failover'] as Map<String, dynamic>?;
    if (_clipBase.isNotEmpty && !_onlyScreens && failover != null) {
      await _step(
        'rust.seek-and-pause',
        (tx) => _rustSeekAndPause(t, app, failover['light'] as String),
      );
      await _step(
        'rust.rapid-switch',
        (tx) => _rustRapidSwitch(
          t,
          app,
          'h264-720p.mp4',
          failover['light'] as String,
        ),
      );
      await _step(
        'player.slow-decode-switch',
        (tx) => _slowDecodeSwitch(t, app, failover),
      );
    }

    FlutterError.onError = previousOnError;
    final failed = _results.where((r) => r['ok'] != true).toList();
    binding.reportData = {
      'target': _target,
      'results': _results,
      'screenshots': _shots,
    };
    await t.runAsync(() async {
      await VeyloBridge.instance.flushReports();
      await Sentry.close();
    });
    expect(
      failed,
      isEmpty,
      reason: failed.map((r) => '${r['step']}: ${r['error']}').join('\n'),
    );
  }, timeout: const Timeout(Duration(minutes: 25)));
}
