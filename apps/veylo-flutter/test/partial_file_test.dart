import 'package:flutter_test/flutter_test.dart';
import 'package:veylo_flutter/player/partial_file.dart';

void main() {
  test('runtime formats', () {
    expect(parseRuntimeSeconds('179 min'), 179 * 60);
    expect(parseRuntimeSeconds('2h 59min'), 179 * 60);
    expect(parseRuntimeSeconds('2h59m'), 179 * 60);
    expect(parseRuntimeSeconds('2:59:00'), 179 * 60);
    expect(parseRuntimeSeconds('1 h 47'), 107 * 60);
    expect(parseRuntimeSeconds('95'), 95 * 60);
    expect(parseRuntimeSeconds(''), isNull);
    expect(parseRuntimeSeconds('N/A'), isNull);
  });

  test('a second disc is partial; full and extended cuts are not', () {
    bool partial(int minutes, String runtime) => isPartialFilm(
      duration: Duration(minutes: minutes),
      expectedSeconds: parseRuntimeSeconds(runtime),
      kind: 'movie',
    );
    expect(partial(128, '179 min'), isTrue); // The Two Towers Extended, part 2
    expect(partial(107, '179 min'), isTrue); // part 1
    expect(partial(1, '179 min'), isTrue); // a sample
    expect(partial(179, '179 min'), isFalse);
    expect(partial(172, '179 min'), isFalse); // PAL speed-up
    expect(partial(235, '179 min'), isFalse); // Extended in one file
    expect(partial(100, ''), isFalse);
  });

  test('episodes and short films are never judged', () {
    expect(
      isPartialFilm(
        duration: const Duration(minutes: 20),
        expectedSeconds: 3600,
        kind: 'series',
      ),
      isFalse,
    );
    expect(
      isPartialFilm(
        duration: const Duration(minutes: 10),
        expectedSeconds: 1800,
        kind: 'movie',
      ),
      isFalse,
    );
  });
}
