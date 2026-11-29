import 'package:flutter_test/flutter_test.dart';
import 'package:veylo_flutter/player/mpv_profile.dart';

void main() {
  test('decoder fallbacks and missing audio are not fatal', () {
    // mpv tries the device's hardware decoder, logs these, then decodes in software.
    expect(isFatalPlayerError('Could not open codec.'), isFalse);
    expect(isFatalPlayerError('Falling back to software decoding.'), isFalse);
    expect(isFatalPlayerError('Failed to initialize decoder'), isFalse);
    expect(isFatalPlayerError('Could not open audio device'), isFalse);
  });

  test('a stream that cannot be opened is fatal', () {
    expect(isFatalPlayerError('Failed to open https://example.invalid/x.mkv.'), isTrue);
    expect(isFatalPlayerError('Failed to recognize file format.'), isTrue);
  });
}
