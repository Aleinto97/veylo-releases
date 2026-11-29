import 'dart:convert';

class NativeScreen {
  const NativeScreen({
    this.known = false,
    this.hdr10 = false,
    this.hlg = false,
    this.hdr10Plus = false,
    this.dolbyVision = false,
    this.peakNits = 0,
    this.headroom = 0,
  });

  final bool known;
  final bool hdr10;
  final bool hlg;
  final bool hdr10Plus;
  final bool dolbyVision;
  final int peakNits;
  final double headroom;

  @override
  bool operator ==(Object other) =>
      other is NativeScreen &&
      other.known == known &&
      other.hdr10 == hdr10 &&
      other.hlg == hlg &&
      other.hdr10Plus == hdr10Plus &&
      other.dolbyVision == dolbyVision &&
      other.peakNits == peakNits &&
      other.headroom == headroom;

  @override
  int get hashCode =>
      Object.hash(known, hdr10, hlg, hdr10Plus, dolbyVision, peakNits, headroom);
}

typedef AndroidModeDecision = ({bool direct, bool software});

/// How Android shows the picture. Direct: MediaCodec decodes straight onto the SurfaceView, zero
/// copy (HDR10/HLG/HDR10+ reach an HDR panel untouched; the least power, the fewest dropped
/// frames). Rendered: mpv draws (libass and image subtitles, picture adjustments, its own HDR
/// tone mapping) from a copied-back decode; software: decoded on the CPU (Dolby Vision profile 5's
/// reshaping only survives FFmpeg's own decoder). [directAllowed] is false once direct output
/// failed for this title.
AndroidModeDecision androidMode({
  required String transfer,
  required int dvProfile,
  required NativeScreen screen,
  required bool hdrOutput,
  required bool imageSubtitle,
  bool pictureAdjusted = false,
  bool directAllowed = true,
  bool styledSubtitle = false,
  bool softwareDecoding = false,
}) {
  final software = softwareDecoding || (dvProfile == 5 && !screen.dolbyVision);
  if (software) return (direct: false, software: true);
  // Only mpv can draw image subtitles and brightness/contrast/... adjustments.
  if (!directAllowed || imageSubtitle || pictureAdjusted) {
    return (direct: false, software: false);
  }
  final hdrTransfer = switch (dvProfile) {
    5 => 'pq',
    7 || 8 when transfer != 'hlg' => 'pq',
    _ => transfer,
  };
  final hdr = hdrTransfer == 'pq' || hdrTransfer == 'hlg';
  // A styled (ASS/SSA) subtitle needs libass, so SDR keeps mpv drawing it; on HDR the HDR
  // wins and Flutter draws its text plainly (as the DX app does).
  if (!hdr) return (direct: !styledSubtitle, software: false);
  // HDR goes direct only to a panel that shows it (and isn't set to Always SDR); otherwise mpv
  // tone-maps, more evenly than a system's fallback.
  final supported = switch (hdrTransfer) {
    'pq' => screen.hdr10,
    'hlg' => screen.hlg,
    _ => false,
  };
  return (direct: hdrOutput && supported, software: false);
}

/// Names the actual picture and, where it differs, the source format.
String pictureLabel(
  String transfer, {
  String? label,
  int dvProfile = 0,
  NativeScreen screen = const NativeScreen(),
  bool direct = false,
  String target = '',
}) {
  final source = label ?? '';
  final plus = source.contains('10+');
  final dv =
      dvProfile > 0 ||
      source.toLowerCase().contains('dolby') ||
      source.contains('DV');
  if (dvProfile == 5 && transfer.isNotEmpty) transfer = 'pq';

  if (!direct && target == 'pq' && (transfer == 'pq' || transfer == 'hlg')) {
    if (dv) return 'HDR10 (Dolby Vision source)';
    if (plus) return 'HDR10 (HDR10+ source)';
    if (transfer == 'hlg') return 'HDR10 (HLG source)';
    return 'HDR10';
  }
  final toneMapping = direct ? 'by the system' : 'to SDR';
  switch (transfer) {
    case 'pq':
      if (direct && screen.hdr10) {
        if (dv) {
          return screen.dolbyVision
              ? 'Dolby Vision'
              : 'HDR10 (Dolby Vision source)';
        }
        if (plus) return screen.hdr10Plus ? 'HDR10+' : 'HDR10 (HDR10+ source)';
        return 'HDR10';
      }
      final name = dv ? 'Dolby Vision' : (plus ? 'HDR10+' : 'HDR10');
      return '$name, tone-mapped $toneMapping';
    case 'hlg':
      return direct && screen.hlg ? 'HLG' : 'HLG, tone-mapped $toneMapping';
    case '':
      return '';
    default:
      return 'SDR';
  }
}

List<Map<String, dynamic>> decodeMpvTracks(String json) {
  try {
    final decoded = jsonDecode(json);
    return decoded is List
        ? decoded.whereType<Map<String, dynamic>>().toList()
        : [];
  } on FormatException {
    return [];
  }
}

int dolbyVisionProfile(
  Iterable<Map<String, dynamic>> tracks,
  String? colorMatrix,
) {
  for (final track in tracks) {
    if (track['type'] == 'video' && track['selected'] == true) {
      final profile = track['dolby-vision-profile'];
      if (profile is int && profile > 0) return profile;
      break;
    }
  }
  return colorMatrix == 'dolbyvision' ? 5 : 0;
}

bool isStyledSubtitleCodec(String? codec) {
  final name = codec?.toLowerCase() ?? '';
  return name == 'ass' || name == 'ssa';
}

bool isImageSubtitleCodec(String? codec) {
  final name = codec?.toLowerCase() ?? '';
  return const ['pgs', 'hdmv', 'dvd', 'vobsub', 'dvb'].any(name.contains);
}
