import 'package:flutter_test/flutter_test.dart';
import 'package:veylo_flutter/player/decode_health.dart';

/// Readings every 4 s of wall time; [speed] film seconds per wall second, [dropsPer4s] each.
List<bool> run(
  DecodeHealth h, {
  required int readings,
  double speed = 1,
  int Function(int i)? dropsPer4s,
  double fps = 24,
}) {
  var drops = 0;
  final out = <bool>[];
  for (var i = 0; i < readings; i++) {
    final wall = i * 4.0;
    out.add(
      h.sample(
        dropped: drops,
        positionSeconds: wall * speed,
        wallSeconds: wall,
        fps: fps,
      ),
    );
    drops += dropsPer4s?.call(i) ?? 1;
  }
  return out;
}

void main() {
  test('smooth playback never struggles', () {
    expect(run(DecodeHealth(), readings: 40), everyElement(isFalse));
  });

  test('two heavy windows in a row struggle', () {
    final r = run(DecodeHealth(), readings: 7, dropsPer4s: (_) => 50);
    expect(r.take(4), everyElement(isFalse));
    expect(r.last, isTrue);
  });

  test('one heavy window alone does not', () {
    final r = run(
      DecodeHealth(),
      readings: 14,
      dropsPer4s: (i) => i >= 2 && i < 4 ? 80 : 1,
    );
    expect(r, everyElement(isFalse));
  });

  test('a film crawling at a fifth of real time struggles', () {
    final r = run(DecodeHealth(), readings: 7, speed: 0.2);
    expect(r.last, isTrue);
  });

  test('a film at 80% speed (a brief hiccup) does not', () {
    expect(
      run(DecodeHealth(), readings: 20, speed: 0.8),
      everyElement(isFalse),
    );
  });

  test('a seek or a counter reset starts over', () {
    final h = DecodeHealth();
    double t = 0;
    bool s(int d, double p) =>
        h.sample(dropped: d, positionSeconds: p, wallSeconds: t += 4, fps: 24);
    expect(s(0, 0), isFalse);
    expect(s(400, 4), isFalse);
    // Seek far ahead: no verdict from the jump.
    expect(s(800, 600), isFalse);
    // New source: counters back at zero.
    expect(s(0, 604), isFalse);
    expect(s(2, 608), isFalse);
    expect(s(3, 612), isFalse);
  });

  test('an unknown frame rate gives no verdict', () {
    expect(
      run(DecodeHealth(), readings: 10, fps: 0, dropsPer4s: (_) => 500),
      everyElement(isFalse),
    );
  });
}
