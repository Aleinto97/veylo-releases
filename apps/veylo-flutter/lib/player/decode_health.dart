/// Whether the device keeps up with decoding a source, from mpv's frame-drop counters.
///
/// Fed every few seconds while the picture plays: the dropped-frame total
/// (`frame-drop-count` + `decoder-frame-drop-count`), the media position, the wall clock and
/// the file's frame rate. A window closes after [windowSeconds] of wall time; it is bad when it
/// lost more than [maxDropRatio] of its frames, or when the film moved less than [minSpeed] of
/// real time (a decoder so slow that, with no audio to keep time, the film itself crawls). The
/// source is struggling after [strikes] bad windows in a row. A seek, a pause or a counter reset
/// starts a fresh window.
class DecodeHealth {
  DecodeHealth({
    this.windowSeconds = 8,
    this.maxDropRatio = 0.35,
    this.strikes = 2,
    this.minSpeed = 0.5,
  });

  final double windowSeconds;
  final double maxDropRatio;
  final int strikes;
  final double minSpeed;

  int? _baseDrops;
  double? _basePosition;
  double? _baseWall;
  int _badWindows = 0;

  /// Forget the current window (a seek, a pause, a new source).
  void reset() {
    _baseDrops = null;
    _basePosition = null;
    _baseWall = null;
    _badWindows = 0;
  }

  /// One reading; true once the source is struggling.
  bool sample({
    required int dropped,
    required double positionSeconds,
    required double wallSeconds,
    required double fps,
  }) {
    final baseDrops = _baseDrops;
    final basePosition = _basePosition;
    final baseWall = _baseWall;
    if (baseDrops == null ||
        basePosition == null ||
        baseWall == null ||
        !fps.isFinite ||
        fps <= 0) {
      _start(dropped, positionSeconds, wallSeconds);
      return false;
    }
    final played = positionSeconds - basePosition;
    final elapsed = wallSeconds - baseWall;
    // Backwards, or far more film than wall time allows: a seek happened in between.
    if (dropped < baseDrops ||
        played < 0 ||
        elapsed <= 0 ||
        played > elapsed * 2 + 1) {
      _start(dropped, positionSeconds, wallSeconds);
      _badWindows = 0;
      return false;
    }
    if (elapsed < windowSeconds) return false;
    final crawling = played < elapsed * minSpeed;
    final expected = played * fps;
    final dropping =
        expected >= fps && (dropped - baseDrops) / expected > maxDropRatio;
    _badWindows = crawling || dropping ? _badWindows + 1 : 0;
    _start(dropped, positionSeconds, wallSeconds);
    return _badWindows >= strikes;
  }

  void _start(int dropped, double positionSeconds, double wallSeconds) {
    _baseDrops = dropped;
    _basePosition = positionSeconds;
    _baseWall = wallSeconds;
  }
}
