import 'dart:io';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:veylo_flutter/player/mpv_profile.dart';

void main() {
  late Directory dir;
  final bundled = Uint8List.fromList(
    '-----BEGIN CERTIFICATE-----\ntrusted root\n-----END CERTIFICATE-----\n'
        .codeUnits,
  );

  setUp(() => dir = Directory.systemTemp.createTempSync('veylo-ca-test-'));
  tearDown(() => dir.deleteSync(recursive: true));

  test('writes the bundled CA list when none is there', () async {
    final path = await writeCaBundle(dir, bundled);
    expect(File(path).readAsBytesSync(), bundled);
  });

  test('replaces a same-size copy whose contents differ', () async {
    final file = File('${dir.path}${Platform.pathSeparator}cacert.pem');
    final tampered = Uint8List.fromList(bundled)..[30] ^= 0x20;
    file.writeAsBytesSync(tampered);
    expect(file.lengthSync(), bundled.length);

    await writeCaBundle(dir, bundled);
    expect(file.readAsBytesSync(), bundled);
  });

  test('leaves an identical copy untouched', () async {
    final path = await writeCaBundle(dir, bundled);
    final written = File(path).statSync().modified;
    await Future<void>.delayed(const Duration(milliseconds: 20));
    await writeCaBundle(dir, bundled);
    expect(File(path).statSync().modified, written);
    expect(
      dir.listSync().map((e) => e.path.split(Platform.pathSeparator).last),
      ['cacert.pem'],
    );
  });
}
