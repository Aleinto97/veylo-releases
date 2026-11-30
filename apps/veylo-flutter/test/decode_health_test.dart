import 'package:flutter_test/flutter_test.dart';
import 'package:veylo_flutter/player/decode_health.dart';

void main() {
  test('smooth playback never struggles', () {
    final h = DecodeHealth();
    for (var t = 0; t <= 120; t += 4) {
      expect(
        h.sample(dropped: t ~/ 4, positionSeconds: t.toDouble(), fps: 24),
        isFalse,
      );
    }
  });

  test('two heavy windows in a row struggle', () {
    final h = DecodeHealth();
    var drops = 0;
    final results = <bool>[];
    for (var t = 0; t <= 24; t += 4) {
      results.add(
        h.sample(dropped: drops, positionSeconds: t.toDouble(), fps: 24),
      );
      drops += 50; // 50 of 96 frames every 4 s
    }
    expect(results.last, isTrue);
    expect(results.take(3), everyElement(isFalse));
  });

  test('one heavy window alone does not', () {
    final h = DecodeHealth();
    var drops = 0;
    for (var t = 0; t <= 48; t += 4) {
      final heavy = t >= 8 && t < 16;
      expect(
        h.sample(dropped: drops, positionSeconds: t.toDouble(), fps: 24),
        isFalse,
      );
      drops += heavy ? 80 : 1;
    }
  });

  test('a seek or a counter reset starts over', () {
    final h = DecodeHealth();
    expect(h.sample(dropped: 0, positionSeconds: 0, fps: 24), isFalse);
    expect(h.sample(dropped: 400, positionSeconds: 8, fps: 24), isFalse);
    // Seek far ahead: no verdict from the jump.
    expect(h.sample(dropped: 800, positionSeconds: 600, fps: 24), isFalse);
    // New source: counters back at zero.
    expect(h.sample(dropped: 0, positionSeconds: 604, fps: 24), isFalse);
    expect(h.sample(dropped: 2, positionSeconds: 612, fps: 24), isFalse);
  });

  test('an unknown frame rate gives no verdict', () {
    final h = DecodeHealth();
    expect(h.sample(dropped: 0, positionSeconds: 0, fps: 0), isFalse);
    expect(h.sample(dropped: 1000, positionSeconds: 10, fps: 0), isFalse);
    expect(
      h.sample(dropped: 5000, positionSeconds: 20, fps: double.nan),
      isFalse,
    );
  });
}
