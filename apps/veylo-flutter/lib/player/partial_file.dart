/// Spotting a film file that holds only part of the film: releases split across two discs
/// ("The Two Towers" Extended as 1:47 + 2:08), samples, or a wrong file picked from a pack.
library;

/// A listed runtime ("179 min", "2h 59min", "2:59:00", "1 h 47") in seconds, or null.
double? parseRuntimeSeconds(String raw) {
  final text = raw.trim().toLowerCase();
  if (text.isEmpty) return null;
  double? inRange(double secs) => secs >= 60 && secs <= 12 * 3600 ? secs : null;
  final clock = RegExp(r'^(\d{1,2}):(\d{2})(?::(\d{2}))?$').firstMatch(text);
  if (clock != null) {
    int part(int i) => int.tryParse(clock.group(i) ?? '') ?? 0;
    return inRange(part(1) * 3600.0 + part(2) * 60 + part(3));
  }
  var secs = 0.0;
  var unitSeen = false;
  double? bare;
  for (final m in RegExp(r'(\d+(?:[.,]\d+)?)\s*([a-z]*)').allMatches(text)) {
    final value = double.tryParse(m.group(1)!.replaceAll(',', '.'));
    if (value == null) continue;
    final unit = m.group(2)!;
    if (unit.startsWith('h')) {
      secs += value * 3600;
      unitSeen = true;
    } else if (unit.startsWith('min') || unit == 'm') {
      secs += value * 60;
      unitSeen = true;
    } else if (unit.startsWith('s')) {
      secs += value;
      unitSeen = true;
    } else if (unit.isEmpty) {
      // "1 h 47": a bare number after hours is minutes; a lone bare number is minutes.
      if (unitSeen) {
        secs += value * 60;
      } else {
        bare ??= value;
      }
    }
  }
  if (unitSeen) return inRange(secs);
  return bare == null ? null : inRange(bare * 60);
}

/// Whether a film file of [duration] is only part of a film listed at [expectedSeconds]: under
/// 80% of it. Real cuts land well above (PAL speed-up is 4%, credits a few minutes); a second
/// disc or a sample lands well below. Unknown runtimes and episodes are never judged.
bool isPartialFilm({
  required Duration duration,
  required double? expectedSeconds,
  required String kind,
}) {
  if (kind != 'movie' || duration <= Duration.zero) return false;
  final expected = expectedSeconds;
  if (expected == null || expected < 40 * 60) return false;
  return duration.inMilliseconds / 1000 < expected * 0.8;
}
