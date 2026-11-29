import 'package:flutter_test/flutter_test.dart';
import 'package:veylo_flutter/player/hdr_policy.dart';

void main() {
  const hdr = NativeScreen(
    known: true,
    hdr10: true,
    hdr10Plus: true,
    hlg: true,
  );
  const hdr10 = NativeScreen(known: true, hdr10: true);
  const dv = NativeScreen(known: true, hdr10: true, dolbyVision: true);

  test('direct picture names the HDR format the screen can show', () {
    expect(
      pictureLabel('pq', label: 'HDR10+', screen: hdr, direct: true),
      'HDR10+',
    );
    expect(
      pictureLabel('pq', label: 'HDR10+', screen: hdr10, direct: true),
      'HDR10 (HDR10+ source)',
    );
    expect(
      pictureLabel('pq', label: 'HDR10+', screen: hdr),
      'HDR10+, tone-mapped to SDR',
    );
    expect(
      pictureLabel('pq', direct: true),
      'HDR10, tone-mapped by the system',
    );
    expect(pictureLabel('hlg', screen: hdr, direct: true), 'HLG');
    expect(
      pictureLabel('bt.1886', label: 'HDR10', screen: hdr, direct: true),
      'SDR',
    );
    expect(pictureLabel('', screen: hdr, direct: true), '');
    expect(
      pictureLabel(
        'pq',
        label: 'Dolby Vision',
        dvProfile: 8,
        screen: hdr,
        direct: true,
      ),
      'HDR10 (Dolby Vision source)',
    );
    expect(
      pictureLabel('pq', dvProfile: 8, screen: dv, direct: true),
      'Dolby Vision',
    );
    expect(
      pictureLabel('bt.1886', dvProfile: 5, screen: hdr),
      'Dolby Vision, tone-mapped to SDR',
    );
  });

  test('rendered picture names the conversion from the source', () {
    expect(
      pictureLabel('bt.1886', dvProfile: 5, target: 'pq'),
      'HDR10 (Dolby Vision source)',
    );
    expect(
      pictureLabel('pq', label: 'HDR10+', target: 'pq'),
      'HDR10 (HDR10+ source)',
    );
    expect(pictureLabel('hlg', target: 'pq'), 'HDR10 (HLG source)');
    expect(pictureLabel('pq', target: 'bt.1886'), 'HDR10, tone-mapped to SDR');
    expect(pictureLabel('bt.1886', target: 'pq'), 'SDR');
  });

  test('Android direct mode requires matching display support', () {
    AndroidModeDecision mode(
      String transfer,
      NativeScreen screen, {
      int profile = 0,
      bool hdrOutput = true,
      bool imageSubtitle = false,
      bool adjusted = false,
      bool allowed = true,
      bool styled = false,
      bool noHardware = false,
    }) => androidMode(
      transfer: transfer,
      dvProfile: profile,
      screen: screen,
      hdrOutput: hdrOutput,
      imageSubtitle: imageSubtitle,
      pictureAdjusted: adjusted,
      directAllowed: allowed,
      styledSubtitle: styled,
      softwareDecoding: noHardware,
    );

    const direct = (direct: true, software: false);
    const rendered = (direct: false, software: false);
    const software = (direct: false, software: true);
    expect(mode('pq', hdr), direct);
    expect(mode('hlg', hdr), direct);
    expect(mode('hlg', hdr10), rendered);
    expect(mode('pq', const NativeScreen(hdr10Plus: true)), rendered);
    expect(mode('pq', hdr, hdrOutput: false), rendered);
    expect(mode('pq', hdr, imageSubtitle: true), rendered);
    // SDR plays direct (zero copy) unless mpv must draw something.
    expect(mode('bt.1886', hdr), direct);
    expect(mode('bt.1886', const NativeScreen()), direct);
    expect(mode('bt.1886', hdr, imageSubtitle: true), rendered);
    expect(mode('bt.1886', hdr, adjusted: true), rendered);
    expect(mode('bt.1886', hdr, allowed: false), rendered);
    expect(mode('bt.1886', hdr, styled: true), rendered);
    expect(mode('pq', hdr, styled: true), direct);
    // The user's "no hardware decoding" setting decodes on the CPU, mpv drawing.
    expect(mode('bt.1886', hdr, noHardware: true), software);
    expect(mode('pq', hdr, noHardware: true), software);
    expect(mode('pq', hdr, adjusted: true), rendered);
    // HDR on a panel that can't show it: mpv tone-maps.
    expect(mode('pq', const NativeScreen()), rendered);
    expect(mode('bt.1886', hdr10, profile: 5), software);
    expect(mode('bt.1886', hdr10, profile: 5, hdrOutput: false), software);
    expect(mode('bt.1886', dv, profile: 5), direct);
    expect(mode('pq', hdr10, profile: 7), direct);
    expect(mode('pq', hdr10, profile: 8), direct);
  });

  test('reads Dolby Vision metadata for the selected video', () {
    final tracks = decodeMpvTracks('''[
      {"type":"video","selected":false,"dolby-vision-profile":7},
      {"type":"video","selected":true,"dolby-vision-profile":8},
      {"type":"audio","selected":true}
    ]''');
    expect(dolbyVisionProfile(tracks, 'dolbyvision'), 8);
    expect(dolbyVisionProfile([], 'dolbyvision'), 5);
    expect(dolbyVisionProfile(tracks.take(1), 'bt.2020-ncl'), 0);
    expect(decodeMpvTracks('unavailable'), isEmpty);
    expect(isImageSubtitleCodec('hdmv_pgs_subtitle'), isTrue);
    expect(isImageSubtitleCodec('dvd_subtitle'), isTrue);
    expect(isImageSubtitleCodec('vobsub'), isTrue);
    expect(isImageSubtitleCodec('dvb_subtitle'), isTrue);
    expect(isImageSubtitleCodec('ass'), isFalse);
  });
}
