import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:veylo_flutter/player/native_video.dart';
import 'package:veylo_flutter/player/rust_player.dart';
import 'package:veylo_flutter/widgets/rust_stats_hud.dart';

Map<String, dynamic> _window(num p50, num p95, num max, num mean, int n) => {
  'p50': p50,
  'p95': p95,
  'max': max,
  'mean': mean,
  'n': n,
};

/// The full `diag` payload the native bridge sends (schema v1).
Map<String, dynamic> fullDiag({
  int presented = 1200,
  int lateSync = 0,
  int irregularHolds = 0,
  int underruns = 0,
  num lateP95 = 4,
  num currentRebufferMs = 0,
  int sparkSeq = 3,
  List<num> sparkInterval = const [41.7, 41.6, 41.8],
}) => {
  'v': 1,
  'seq': 42,
  'uptime_ms': 61234,
  'engine': {
    'content_frame_ms': 41.708,
    'decode_ms': _window(3.1, 6.4, 9.9, 3.5, 120),
    'late_ms': _window(1, lateP95, 12, 1.6, 120),
    'deliver_interval_ms': _window(41.7, 42.1, 44, 41.7, 120),
    'drops': {
      'late_sync': lateSync,
      'host_overflow': 1,
      'decode_error': 0,
      'fallback_flush': 2,
      'preroll_discarded': 5,
    },
    'rebuffer': {
      'count': 2,
      'total_ms': 830,
      'current_ms': currentRebufferMs,
      'last_cause': 'network',
      'startup_ms': 412.5,
      'last_seek_ms': null,
      'reconnect_attempts': 1,
      'reconnect_successes': 1,
    },
    'decoder': {
      'hw': true,
      'hw_faults': 0,
      'initial_hw_failures': 0,
      'fallback_reason': 'none',
      'fallback_at_secs': 0,
      'fallback_after_frames': 0,
      'zc_tight': false,
    },
    'audio': {
      'underruns': underruns,
      'short_callbacks': 1,
      'underrun_ms': 0,
      'clock_snaps': 3,
      'gap_fills': 0,
      'gap_fill_ms': 0,
      'device_latency_ms': 21.3,
      'output_latency_ms': 42.6,
      'buffered_ms': 610,
      'callback_interval_ms': _window(10.6, 10.7, 11.2, 10.6, 400),
      'server_near_underruns': 0,
    },
    'queues': {
      'video': 3,
      'video_max': 4,
      'pending_packets': 18,
      'pending_max': 72,
      'frame_channel': 1,
      'audio_ms': 610,
      'audio_high_water_ms': 1500,
      'http_ahead_secs': 22.5,
    },
    'net': {
      'retries': 1,
      'connection_resets': 0,
      'read_stalls': 2,
      'read_stall_ms': 140,
      'failed_requests': 0,
    },
    'source': {
      'bit_depth': 10,
      'range': 'limited',
      'primaries': 'bt2020',
      'transfer': 'pq',
      'max_cll': 1000,
      'max_fall': 400,
      'mastering_max_nits': 1000,
      'dolby_vision': false,
    },
  },
  'render': {
    'ms': _window(2.2, 3.9, 6.1, 2.4, 120),
    'gpu_ms': _window(1.1, 1.8, 2.5, 1.2, 120),
    'upload_ms': null,
    'import_ms': _window(0.2, 0.4, 0.9, 0.25, 120),
    'handoff_ms': _window(0.1, 0.2, 0.3, 0.1, 120),
    'path': 'dmabuf_p010',
    'tone_map': 'spline',
    'passthrough': false,
    'target_nits': 203,
    'source_peak_nits': 1000,
    'detected_peak_nits': 640,
    'output_gamut': 'bt709',
    'perceptual_gamut': true,
    'ten_bit_upload': true,
    'errors': 0,
  },
  'present': {
    'path': 'wayland',
    'feedback': true,
    'estimated': false,
    'swap_ms': _window(0.4, 0.9, 2.1, 0.5, 120),
    'interval_ms': _window(41.7, 50, 50.1, 41.7, 120),
    'display_interval_ms': _window(41.7, 50, 50.1, 41.71, 120),
    'refresh_ms': 16.667,
    'latency_ms': _window(18, 24, 31, 19, 120),
    'presented': presented,
    'discarded': 0,
    'superseded': 0,
    'swap_blocked': 1,
    'irregular_holds': irregularHolds,
    'vsync': true,
    'zero_copy_scanout': false,
  },
  'surface': {
    'depth': 10,
    'color_management': true,
    'hdr_active': false,
    'transfer': 'sdr',
    'peak_nits': 0,
    'p3_active': false,
    'wide_gamut': true,
    'can_pq': true,
    'can_hlg': false,
    'can_p3': true,
    'rejected_descriptions': 0,
  },
  'spark': {
    'seq': sparkSeq,
    'interval_ms': sparkInterval,
    'decode_ms': [3.0, 3.2, 3.1],
    'render_ms': [2.1, 2.3, 2.2],
  },
};

RustDiagnostics diagOf(Map<String, dynamic> json) =>
    RustDiagnostics.fromJson(json);

final _t0 = DateTime(2026, 12, 8, 20);
DateTime at(double secs) =>
    _t0.add(Duration(microseconds: (secs * 1e6).round()));

/// Feeds [history] a clean, playing sample every 250 ms from [from] to [to] (inclusive), with
/// [presented] frames growing 6 per sample. Returns the next presented count.
int feedClean(
  RustDiagHistory history, {
  required double from,
  required double to,
  required int presented,
  int lateSync = 0,
}) {
  for (var t = from; t <= to + 1e-9; t += 0.25) {
    presented += 6;
    history.add(
      diagOf(fullDiag(presented: presented, lateSync: lateSync)),
      decoded: presented,
      playing: true,
      at: at(t),
    );
  }
  return presented;
}

RustQualityLevel classifyAt(
  RustDiagHistory h,
  double secs, {
  bool playing = true,
  bool buffering = false,
  bool paused = false,
}) => classifyQuality(
  h,
  playing: playing,
  buffering: buffering,
  paused: paused,
  now: at(secs),
);

RustPlayerState hdrState() => RustPlayerState.fromJson({
  'loaded': true,
  'codec': 'hevc',
  'hwdec': 'vaapi-hevc',
  'width': 3840,
  'height': 2160,
  'pixel_format': 'p010',
  'transfer': 'pq',
  'zero_copy_active': true,
  'decoded_frames': 1200,
  'dropped_frames': 1,
  'fps': 23.97,
  'buffered_ahead_secs': 22.5,
  'audio_tracks': [
    {'id': 1, 'codec': 'eac3', 'channels': 6, 'sample_rate': 48000},
  ],
  'selected_audio_id': 1,
  'http_stats': {'throughput_bps': 12500000, 'disk_hits': 4},
});

void main() {
  group('RustDiagnostics.fromJson', () {
    test('reads the full v1 payload', () {
      final d = RustDiagnostics.fromResponse({
        'active': true,
        'state': {'loaded': true},
        'diag': fullDiag(lateSync: 2, irregularHolds: 1),
      })!;
      expect(d.version, 1);
      expect(d.seq, 42);
      expect(d.uptimeMs, 61234);
      expect(d.contentFrameMs, closeTo(41.708, 1e-9));
      expect(d.contentFps, closeTo(23.976, 0.001));
      expect(d.decodeMs.p95, 6.4);
      expect(d.decodeMs.n, 120);
      expect(d.drops.lateSync, 2);
      expect(d.drops.fallbackFlush, 2);
      expect(d.drops.prerollDiscarded, 5);
      expect(d.rebuffer.lastCause, 'network');
      expect(d.rebuffer.startupMs, 412.5);
      expect(d.rebuffer.lastSeekMs, isNull);
      expect(d.decoder.hw, isTrue);
      expect(d.decoder.fellBack, isFalse);
      expect(d.audio.clockSnaps, 3);
      expect(d.audio.callbackIntervalMs.p50, 10.6);
      expect(d.queues.pendingMax, 72);
      expect(d.queues.httpAheadSecs, 22.5);
      expect(d.net.readStallMs, 140);
      expect(d.source.bitDepth, 10);
      expect(d.source.primaries, 'bt2020');
      expect(d.source.transfer, 'pq');
      expect(d.render.gpuMs?.p95, 1.8);
      expect(d.render.uploadMs, isNull);
      expect(d.render.path, 'dmabuf_p010');
      expect(d.render.zeroCopy, isTrue);
      expect(d.render.toneMap, 'spline');
      expect(d.render.detectedPeakNits, 640);
      expect(d.present.path, 'wayland');
      expect(d.present.irregularHolds, 1);
      expect(d.present.latencyMs?.p50, 18);
      expect(d.present.presentedFps, closeTo(1000 / 41.71, 1e-6));
      expect(d.surface.canPq, isTrue);
      expect(d.surface.depth, 10);
      expect(d.spark.seq, 3);
      expect(d.spark.intervalMs, [41.7, 41.6, 41.8]);
      // late_sync 2 + host_overflow 1 (+ superseded 0, discarded 0, decode_error 0).
      expect(d.qualityDrops, 3);
    });

    test('also finds diag inside state', () {
      final d = RustDiagnostics.fromResponse({
        'active': true,
        'state': {'loaded': true, 'diag': fullDiag()},
      });
      expect(d?.seq, 42);
    });

    test('tolerates older native builds: missing, empty and null parts', () {
      expect(
        RustDiagnostics.fromResponse({'active': true, 'state': {}}),
        isNull,
      );
      expect(
        RustDiagnostics.fromResponse({'active': true, 'diag': null}),
        isNull,
      );

      final empty = RustDiagnostics.fromJson({});
      expect(empty.version, 1);
      expect(empty.contentFrameMs, 0);
      expect(empty.contentFps, 0);
      expect(empty.decodeMs.hasData, isFalse);
      expect(empty.rebuffer.lastCause, 'none');
      expect(empty.decoder.fallbackReason, 'none');
      expect(empty.render.path, 'none');
      expect(empty.render.gpuMs, isNull);
      expect(empty.present.displayIntervalMs, isNull);
      expect(empty.present.presentedFps, 0);
      expect(empty.spark.intervalMs, isEmpty);
      expect(empty.qualityDrops, 0);

      final partial = RustDiagnostics.fromJson({
        'v': 1,
        'engine': {
          'content_frame_ms': null,
          'decode_ms': null,
          'drops': {'late_sync': '3'},
          'rebuffer': {'last_cause': 'cosmic rays', 'startup_ms': 'soon'},
          'decoder': {
            'fallback_reason': {'Unknown': 'x'},
          },
          'source': {'primaries': 'https://evil.example/x', 'transfer': 'PQ'},
        },
        'render': {
          'path': 'https://private.host/stream.mkv',
          'gpu_ms': null,
          'tone_map': 'secret',
        },
        'present': {'path': '/home/user/movie.mkv', 'refresh_ms': 'NaN'},
        'surface': null,
        'spark': {
          'seq': 1,
          'interval_ms': [1, 'x', null],
        },
      });
      expect(partial.contentFrameMs, 0);
      expect(partial.decodeMs, same(RustWindowStats.empty));
      expect(partial.drops.lateSync, 3);
      expect(partial.rebuffer.lastCause, 'none');
      expect(partial.rebuffer.startupMs, isNull);
      expect(partial.decoder.fallbackReason, 'none');
      expect(partial.source.primaries, 'bt709');
      expect(partial.source.transfer, 'pq');
      expect(partial.render.path, 'other');
      expect(partial.render.toneMap, 'none');
      expect(partial.present.path, 'none');
      expect(partial.present.refreshMs, 0);
      expect(partial.surface.depth, 8);
      expect(partial.spark.intervalMs, [1, 0, 0]);
    });
  });

  group('RustDiagHistory', () {
    test('sparkline rings take only samples newer than spark.seq', () {
      final h = RustDiagHistory(sparkCapacity: 4);
      h.add(diagOf(fullDiag(sparkSeq: 3, sparkInterval: [1, 2, 3])), at: at(0));
      expect(h.intervalMs.length, 3);
      // The same samples again add nothing.
      h.add(
        diagOf(fullDiag(sparkSeq: 3, sparkInterval: [1, 2, 3])),
        at: at(0.1),
      );
      expect(h.intervalMs.length, 3);
      // Two new samples at the end of the slice.
      h.add(
        diagOf(fullDiag(sparkSeq: 5, sparkInterval: [2, 3, 4, 5])),
        at: at(0.2),
      );
      expect(h.intervalMs.length, 4);
      expect([for (var i = 0; i < 4; i++) h.intervalMs[i]], [2, 3, 4, 5]);
      expect(h.intervalMs.max, 5);
      h.reset();
      expect(h.intervalMs.isEmpty, isTrue);
      expect(h.latest, isNull);
      expect(h.samples, isEmpty);
    });
  });

  group('classifyQuality', () {
    test('smooth when frames keep coming and nothing drops', () {
      final h = RustDiagHistory();
      feedClean(h, from: 0, to: 6, presented: 0);
      expect(classifyAt(h, 6), RustQualityLevel.smooth);
    });

    test('an empty history is smooth, a waiting player stalled', () {
      final h = RustDiagHistory();
      expect(classifyAt(h, 0), RustQualityLevel.smooth);
      expect(classifyAt(h, 0, buffering: true), RustQualityLevel.stalled);
      // Paused while buffering is not a stall.
      expect(
        classifyAt(h, 0, buffering: true, paused: true, playing: false),
        RustQualityLevel.smooth,
      );
    });

    test(
      'minor judder from irregular holds, late frames or audio underruns',
      () {
        final holds = RustDiagHistory();
        var p = feedClean(holds, from: 0, to: 4, presented: 0);
        p += 6;
        holds.add(
          diagOf(fullDiag(presented: p, irregularHolds: 2)),
          decoded: p,
          playing: true,
          at: at(4.25),
        );
        expect(classifyAt(holds, 4.25), RustQualityLevel.minorJudder);

        final late = RustDiagHistory();
        late.add(
          diagOf(fullDiag(lateP95: 25)),
          decoded: 1,
          playing: true,
          at: at(0),
        );
        expect(classifyAt(late, 0), RustQualityLevel.minorJudder);

        final audio = RustDiagHistory();
        p = feedClean(audio, from: 0, to: 2, presented: 0);
        audio.add(
          diagOf(fullDiag(presented: p + 6, underruns: 1)),
          decoded: p + 6,
          playing: true,
          at: at(2.25),
        );
        expect(classifyAt(audio, 2.25), RustQualityLevel.minorJudder);
      },
    );

    test('minor judder when the display interval misses the cadence', () {
      final json = fullDiag();
      (json['present'] as Map<String, dynamic>)['display_interval_ms'] =
          _window(41.7, 66.7, 70, 45, 120);
      final h = RustDiagHistory()
        ..add(diagOf(json), decoded: 1, playing: true, at: at(0));
      expect(classifyAt(h, 0), RustQualityLevel.minorJudder);
    });

    test('dropping when two or more frames drop within 5 s', () {
      final h = RustDiagHistory();
      final p = feedClean(h, from: 0, to: 3, presented: 0);
      h.add(
        diagOf(fullDiag(presented: p + 6, lateSync: 2)),
        decoded: p + 6,
        playing: true,
        at: at(3.25),
      );
      expect(classifyAt(h, 3.25), RustQualityLevel.dropping);
    });

    test('stalled while buffering, rebuffering or when frames stop', () {
      final buffering = RustDiagHistory();
      feedClean(buffering, from: 0, to: 2, presented: 0);
      expect(
        classifyAt(buffering, 2, buffering: true),
        RustQualityLevel.stalled,
      );

      final rebuffer = RustDiagHistory()
        ..add(
          diagOf(fullDiag(currentRebufferMs: 250)),
          decoded: 1,
          playing: true,
          at: at(0),
        );
      expect(classifyAt(rebuffer, 0), RustQualityLevel.stalled);

      final frozen = RustDiagHistory();
      final p = feedClean(frozen, from: 0, to: 3, presented: 0);
      // Still "playing" but no new frame for 750 ms.
      for (final t in [3.25, 3.5, 3.75]) {
        frozen.add(
          diagOf(fullDiag(presented: p)),
          decoded: p,
          playing: true,
          at: at(t),
        );
      }
      expect(classifyAt(frozen, 3.75), RustQualityLevel.stalled);
    });

    test('degrades at once and recovers only after 3 s of clean samples', () {
      final h = RustDiagHistory();
      var p = feedClean(h, from: 0, to: 5, presented: 0);
      expect(classifyAt(h, 5), RustQualityLevel.smooth);

      // A buffering blip at 5.25 s: the badge turns red immediately.
      h.add(
        diagOf(fullDiag(presented: p)),
        decoded: p,
        playing: true,
        buffering: true,
        at: at(5.25),
      );
      expect(classifyAt(h, 5.25, buffering: true), RustQualityLevel.stalled);

      // Clean again from 5.5 s on.
      p = feedClean(h, from: 5.5, to: 6.25, presented: p);
      expect(classifyAt(h, 6.25), RustQualityLevel.stalled, reason: '+1 s');
      p = feedClean(h, from: 6.5, to: 7.25, presented: p);
      expect(classifyAt(h, 7.25), RustQualityLevel.stalled, reason: '+2 s');
      p = feedClean(h, from: 7.5, to: 8.25, presented: p);
      expect(classifyAt(h, 8.25), RustQualityLevel.smooth, reason: '+3 s');
    });

    test('a worse level replaces a better one held by hysteresis', () {
      final h = RustDiagHistory();
      var p = feedClean(h, from: 0, to: 3, presented: 0);
      p += 6;
      h.add(
        diagOf(fullDiag(presented: p, irregularHolds: 2)),
        decoded: p,
        playing: true,
        at: at(3.25),
      );
      expect(classifyAt(h, 3.25), RustQualityLevel.minorJudder);
      h.add(
        diagOf(fullDiag(presented: p, irregularHolds: 2)),
        decoded: p,
        playing: true,
        buffering: true,
        at: at(3.5),
      );
      expect(classifyAt(h, 3.5, buffering: true), RustQualityLevel.stalled);
    });
  });

  group('buildRedactedDiagnosticReport', () {
    const secretUrl = 'https://user:secret_tok@private.host/video?token=xyz';
    const secretPath = '/home/user/movie.mkv';

    RustPlayerState leakyState() => RustPlayerState.fromJson({
      'loaded': true,
      'codec': 'hevc',
      'hwdec': 'https://private.host/hw',
      'pixel_format': '/home/user/fmt',
      'width': 1920,
      'height': 1080,
      'transfer': 'pq',
      'fps': 23.976,
      'error': 'open failed: $secretUrl ($secretPath)',
      'audio_error': 'audio died at $secretUrl and $secretPath',
      'subtitle_text': 'A secret subtitle line',
      'audio_tracks': [
        {
          'id': 1,
          'codec': 'eac3',
          'title': 'Director commentary $secretUrl',
          'lang': 'eng',
          'channels': 6,
          'sample_rate': 48000,
        },
      ],
      'selected_audio_id': 1,
      'chapters': [
        {'time': 0, 'title': 'Secret Chapter Title'},
      ],
      'http_stats': {'throughput_bps': 1000000},
    });

    test('never carries errors, URLs, paths, titles or subtitle text', () {
      final report = buildRedactedDiagnosticReport(
        stats: leakyState(),
        diag: diagOf(fullDiag()),
        quality: RustQualityLevel.dropping,
        appVersion: '0.14.8',
      );
      for (final secret in [
        'https://',
        'secret_tok',
        'private.host',
        'token=',
        '/home/',
        'movie.mkv',
        'subtitle line',
        'Chapter Title',
        'commentary',
        'open failed',
        'audio died',
      ]) {
        expect(report, isNot(contains(secret)), reason: secret);
      }
      final lines = report.split('\n');
      expect(
        lines.first,
        startsWith('Veylo 0.14.8 | Dropping | HEVC 1920x1080'),
      );
      expect(lines.first, contains('drops 1'));
      final json = jsonDecode(lines.skip(1).join('\n')) as Map<String, dynamic>;
      final player = json['player'] as Map<String, dynamic>;
      expect(player['hwdec'], 'other');
      expect(player['pixel_format'], 'other');
      expect(player['has_error'], isTrue);
      expect(player['has_audio_error'], isTrue);
      expect(json['quality'], 'dropping');
      expect((json['diag'] as Map)['render']['path'], 'dmabuf_p010');
      expect((json['audio_track'] as Map).keys, {
        'codec',
        'channels',
        'sample_rate',
      });
    });

    test('works without diagnostics and sanitises the app version', () {
      final report = buildRedactedDiagnosticReport(
        stats: leakyState(),
        appVersion: 'https://x.invalid/v',
      );
      expect(report, isNot(contains('x.invalid')));
      expect(report, startsWith('Veylo other | Unknown |'));
      final json = jsonDecode(
        report.split('\n').skip(1).join('\n'),
      ) as Map<String, dynamic>;
      expect(json['diag'], isNull);
    });
  });

  group('RustStatsHud quality mode', () {
    late ValueNotifier<RustDiagnostics?> diagnostics;
    late RustDiagHistoryNotifier history;
    String? clipboard;

    setUp(() {
      final d = diagOf(fullDiag());
      diagnostics = ValueNotifier(d);
      final h = RustDiagHistory();
      feedClean(h, from: 0, to: 2, presented: 0);
      history = RustDiagHistoryNotifier(h);
      clipboard = null;
    });

    Future<void> pumpHud(
      WidgetTester tester, {
      bool expanded = false,
      RustPlayerState? state,
      double width = 460,
    }) async {
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        (call) async {
          if (call.method == 'Clipboard.setData') {
            clipboard = (call.arguments as Map)['text'] as String?;
          }
          return null;
        },
      );
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          SystemChannels.platform,
          null,
        ),
      );
      await tester.pumpWidget(
        Directionality(
          textDirection: TextDirection.ltr,
          child: Align(
            alignment: Alignment.topLeft,
            child: SizedBox(
              width: width,
              child: RustStatsHud(
                state: state ?? hdrState(),
                diagnosticsListenable: diagnostics,
                historyListenable: history,
                initialExpanded: expanded,
                appVersion: '0.14.8',
                clock: () => at(2),
              ),
            ),
          ),
        ),
      );
    }

    testWidgets(
      'compact bar shows quality, fps, drops, buffer, decoder, colour',
      (tester) async {
        await pumpHud(tester);
        expect(tester.takeException(), isNull);
        expect(find.text('Smooth'), findsOneWidget);
        expect(find.text('FPS 23.98→23.98'), findsOneWidget);
        expect(find.text('Drops 1'), findsOneWidget);
        expect(find.text('Buf 22.5s'), findsOneWidget);
        expect(find.text('HW'), findsOneWidget);
        expect(find.text('HDR PQ→SDR 203n'), findsOneWidget);
        // Compact: no tabs.
        expect(find.text('Timing'), findsNothing);
      },
    );

    testWidgets('compact bar falls back to the state without diagnostics', (
      tester,
    ) async {
      diagnostics.value = null;
      history = RustDiagHistoryNotifier(RustDiagHistory());
      await pumpHud(tester);
      expect(tester.takeException(), isNull);
      expect(find.text('FPS 23.97'), findsOneWidget);
      expect(find.text('Drops 1'), findsOneWidget);
      expect(find.text('HDR PQ'), findsOneWidget);
      await tester.tap(find.text('Smooth'));
      await tester.pump();
      expect(find.text('Timing'), findsOneWidget);
      expect(
        find.text('No detailed diagnostics from the native player yet.'),
        findsOneWidget,
      );
      for (final tab in ['Drops', 'Buffers', 'Pipeline']) {
        await tester.tap(find.text(tab));
        await tester.pump();
        expect(tester.takeException(), isNull, reason: tab);
      }
    });

    testWidgets('expands on tap and renders all four tabs', (tester) async {
      await pumpHud(tester);
      await tester.tap(find.text('Smooth'));
      await tester.pump();
      expect(tester.takeException(), isNull);

      // Timing.
      expect(find.text('Frame interval (display)'), findsOneWidget);
      expect(find.text('Decode + render'), findsOneWidget);
      expect(find.byType(CustomPaint), findsWidgets);
      expect(find.text('Render CPU'), findsOneWidget);
      expect(find.text('Render GPU'), findsOneWidget);
      expect(find.text('Latency'), findsOneWidget);

      await tester.tap(find.text('Drops').first);
      await tester.pump();
      expect(tester.takeException(), isNull);
      expect(find.text('Compositor discarded'), findsOneWidget);
      expect(find.text('Sync late'), findsOneWidget);
      expect(find.text('Network'), findsOneWidget); // last rebuffer cause
      expect(find.text('Irregular holds'), findsOneWidget);

      await tester.tap(find.text('Buffers'));
      await tester.pump();
      expect(tester.takeException(), isNull);
      expect(find.text('Video queue'), findsOneWidget);
      expect(find.text('3/4'), findsOneWidget);
      expect(find.text('18/72'), findsOneWidget);
      expect(find.text('100.0 Mbps'), findsOneWidget);
      expect(find.text('Near-xruns'), findsOneWidget);

      await tester.tap(find.text('Pipeline'));
      await tester.pump();
      expect(tester.takeException(), isNull);
      expect(find.text('SOURCE'), findsOneWidget);
      expect(find.text('DECODER'), findsOneWidget);
      expect(find.text('RENDERER'), findsOneWidget);
      expect(find.text('SURFACE'), findsOneWidget);
      expect(find.text('DMA-BUF p010'), findsOneWidget);
      expect(find.text('Spline · target 203 nits'), findsOneWidget);
      expect(find.text('wp_presentation on'), findsOneWidget);
      expect(find.text('Limited · BT.2020 · PQ'), findsOneWidget);

      await tester.tap(find.text('Compact'));
      await tester.pump();
      expect(find.text('Pipeline'), findsNothing);
    });

    testWidgets('renders expanded at a narrow width without overflow', (
      tester,
    ) async {
      await pumpHud(tester, expanded: true, width: 300);
      for (final tab in ['Timing', 'Drops', 'Buffers', 'Pipeline']) {
        await tester.tap(find.text(tab).first);
        await tester.pump();
        expect(tester.takeException(), isNull, reason: tab);
      }
    });

    testWidgets('remote keys: OK expands, Left/Right switch tabs', (
      tester,
    ) async {
      await pumpHud(tester);
      final focus = Focus.of(tester.element(find.text('Smooth')));
      focus.requestFocus();
      await tester.pump();

      await tester.sendKeyEvent(LogicalKeyboardKey.select);
      await tester.pump();
      expect(find.text('Render CPU'), findsOneWidget);

      await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
      await tester.pump();
      expect(find.text('Compositor discarded'), findsOneWidget);

      await tester.sendKeyEvent(LogicalKeyboardKey.arrowLeft);
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowLeft);
      await tester.pump();
      expect(find.text('SOURCE'), findsOneWidget, reason: 'wraps to Pipeline');

      // Down to Copy Report, OK copies.
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowDown);
      await tester.pump();
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await tester.pump();
      expect(clipboard, isNotNull);
      expect(find.text('Copied'), findsOneWidget);
      await tester.pump(const Duration(seconds: 3));
      expect(find.text('Copied'), findsNothing);
    });

    testWidgets('Copy Report copies a redacted report and says so', (
      tester,
    ) async {
      final leaky = RustPlayerState.fromJson({
        'loaded': true,
        'codec': 'hevc',
        'error': 'https://user:secret_tok@private.host/video?token=xyz',
        'audio_error': '/home/user/movie.mkv',
      });
      await pumpHud(tester, expanded: true, state: leaky);
      await tester.tap(find.text('Copy Report'));
      await tester.pump();
      expect(tester.takeException(), isNull);
      expect(find.text('Copied'), findsOneWidget);
      expect(clipboard, startsWith('Veylo 0.14.8 | Smooth |'));
      for (final secret in [
        'https://',
        'secret_tok',
        'private.host',
        'token=',
        '/home/',
      ]) {
        expect(clipboard, isNot(contains(secret)), reason: secret);
      }
      await tester.pump(const Duration(seconds: 3));
      expect(find.text('Copied'), findsNothing);
    });

    testWidgets('the badge follows the history', (tester) async {
      await pumpHud(tester);
      expect(find.text('Smooth'), findsOneWidget);
      history.value.add(
        diagOf(fullDiag(presented: 100)),
        decoded: 100,
        playing: true,
        buffering: true,
        at: at(2),
      );
      history.touch();
      await tester.pump();
      expect(find.text('Stalled'), findsOneWidget);
    });

    testWidgets('a controlled HUD reports toggles to its owner', (
      tester,
    ) async {
      var toggles = 0;
      await tester.pumpWidget(
        Directionality(
          textDirection: TextDirection.ltr,
          child: Align(
            alignment: Alignment.topLeft,
            child: SizedBox(
              width: 460,
              child: RustStatsHud(
                state: hdrState(),
                diagnosticsListenable: diagnostics,
                historyListenable: history,
                expanded: false,
                onToggleExpanded: () => toggles++,
                clock: () => at(2),
              ),
            ),
          ),
        ),
      );
      await tester.tap(find.text('Smooth'));
      await tester.pump();
      expect(toggles, 1);
      // The owner keeps it compact.
      expect(find.text('Timing'), findsNothing);
    });

    testWidgets('pipeline tab displays cross-OS surface paths', (tester) async {
      const cases = <(String, String)>[
        ('macos_layer', 'macOS layer · 10-bit'),
        ('windows_window', 'Windows D3D11 · 10-bit'),
        ('android_surface', 'Android Surface · 10-bit'),
        ('windows_texture', 'Windows texture · 10-bit'),
      ];
      for (final (path, expected) in cases) {
        final raw = fullDiag();
        (raw['present'] as Map<String, dynamic>)['path'] = path;
        final parsed = diagOf(raw);
        expect(parsed.present.path, path);
        diagnostics.value = parsed;
        await pumpHud(tester, expanded: true);
        await tester.tap(find.text('Pipeline'));
        await tester.pump();
        expect(find.text(expected), findsOneWidget, reason: path);
        expect(find.text('Active'), findsOneWidget, reason: path);
      }
    });
  });

  group('RustPlayerController diagnostics', () {
    test('asks for diag only while wanted and records history', () async {
      final backend = _DiagBackend();
      final controller = RustPlayerController(
        backend: backend,
        pollInterval: const Duration(hours: 1),
      );
      await controller.open(url: 'https://example.invalid/v.mkv');
      await controller.refresh();
      expect(backend.diagFlags.last, isFalse);
      expect(controller.diagnostics.value, isNull);

      controller.wantDiagnostics = true;
      await controller.refresh();
      expect(backend.diagFlags.last, isTrue);
      expect(controller.diagnostics.value?.seq, 42);
      expect(controller.diagHistory.value.samples, isNotEmpty);
      expect(controller.diagHistory.value.intervalMs.length, 3);

      controller.wantDiagnostics = false;
      expect(controller.diagnostics.value, isNull);
      expect(controller.diagHistory.value.samples, isEmpty);
      await controller.refresh();
      expect(backend.diagFlags.last, isFalse);

      controller.wantDiagnostics = true;
      await controller.refresh();
      await controller.close();
      expect(controller.diagnostics.value, isNull);
      expect(controller.diagHistory.value.samples, isEmpty);
      controller.dispose();
    });
  });
}

/// A minimal backend: open succeeds and each state poll carries `diag` when asked.
class _DiagBackend implements RustPlayerBackend {
  final diagFlags = <bool>[];

  @override
  int? renderHooksPtr() => 1;

  @override
  Future<NativeAttach> attach(int hooksPtr, {required bool hdrOutput}) async =>
      const NativeAttach(ok: true, path: 'wayland-subsurface-rust');

  @override
  Future<void> detach() async {}

  @override
  Future<bool> setFit(BoxFit fit) async => true;

  @override
  Future<Map<String, dynamic>> probe() async => {'supported': true};

  @override
  Future<Map<String, dynamic>> open({
    required String url,
    required Map<String, String> headers,
    required double startSecs,
    String? externalSub,
    String? audioUrl,
    bool preferHwdec = true,
    bool preferDmaBuf = true,
    int diskCacheBytes = 0,
    int parallelConnections = 1,
  }) async => {'opened': true};

  @override
  Future<Map<String, dynamic>> state({bool diag = false}) async {
    diagFlags.add(diag);
    return {
      'active': true,
      'state': {'loaded': true, 'decoded_frames': diagFlags.length},
      if (diag) 'diag': fullDiag(),
    };
  }

  @override
  Future<Map<String, dynamic>> subtitleBitmap() async => const {};

  @override
  Future<Map<String, dynamic>> prewarm({
    required String url,
    required Map<String, String> headers,
    required int bytes,
  }) async => {'ok': true};

  @override
  Future<Map<String, dynamic>> command(
    String cmd, [
    Map<String, dynamic>? extra,
  ]) async => {'ok': true};

  @override
  Future<void> close() async {}
}
