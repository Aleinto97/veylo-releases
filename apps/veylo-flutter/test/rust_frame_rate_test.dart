import 'package:flutter_test/flutter_test.dart';
import 'package:veylo_flutter/player/rust_player.dart';

void main() {
  group('snapVideoFrameRate', () {
    test('lands near-standard rates on the rate a display mode has', () {
      expect(snapVideoFrameRate(23.976), 24000 / 1001);
      expect(snapVideoFrameRate(23.98), 24000 / 1001);
      expect(snapVideoFrameRate(24.0004), 24);
      expect(snapVideoFrameRate(25.05), 25);
      expect(snapVideoFrameRate(29.97), 30000 / 1001);
      expect(snapVideoFrameRate(30), 30);
      expect(snapVideoFrameRate(49.9), 50);
      expect(snapVideoFrameRate(59.94), 60000 / 1001);
      expect(snapVideoFrameRate(60.1), 60);
    });

    test('keeps other rates and refuses unknown ones', () {
      expect(snapVideoFrameRate(15), 15);
      expect(snapVideoFrameRate(48), 48);
      expect(snapVideoFrameRate(120), 120);
      // More than 0.5 % off every standard rate.
      expect(snapVideoFrameRate(26), 26);
      for (final junk in [
        0.0,
        -24.0,
        0.5,
        5000.0,
        double.nan,
        double.infinity,
      ]) {
        expect(snapVideoFrameRate(junk), 0, reason: '$junk');
      }
    });
  });

  group('RustPlayerState.videoFps', () {
    test('is read from video_fps and takes part in equality', () {
      final a = RustPlayerState.fromJson({'loaded': true, 'video_fps': 23.976});
      expect(a.videoFps, 23.976);
      expect(RustPlayerState.fromJson({'loaded': true}).videoFps, 0);
      final b = RustPlayerState.fromJson({'loaded': true, 'video_fps': 23.976});
      final c = RustPlayerState.fromJson({'loaded': true, 'video_fps': 25});
      expect(a, b);
      expect(a.hashCode, b.hashCode);
      expect(a == c, isFalse);
      expect(const RustPlayerState().videoFps, 0);
    });
  });
}
