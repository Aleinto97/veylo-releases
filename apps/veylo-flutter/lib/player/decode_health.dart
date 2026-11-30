/// Whether the device keeps up with decoding a source, from mpv's frame-drop counters.
///
/// Fed every few seconds while the picture plays: the dropped-frame total
/// (`frame-drop-count` + `decoder-frame-drop-count`), the media position and the file's
/// frame rate. A window counts once at least [windowSeconds] of film played; the source is
/// struggling after [strikes] windows in a row each lost more than [maxDropRatio] of their
/// frames. A seek, a pause or a counter reset starts a fresh window.
class DecodeHealth {
  DecodeHealth({
    this.windowSeconds = 8,
    this.maxDropRatio = 0.35,
    this.strikes = 2,
  });

  final double windowSeconds;
  final double maxDropRatio;
  final int strikes;

  int? _baseDrops;
  double? _basePosition;
  int _badWindows = 0;

  /// Forget the current window (a seek, a pause, a new source).
  void reset() {
    _baseDrops = null;
    _basePosition = null;
    _badWindows = 0;
  }

  /// One reading; true once the source is struggling.
  bool sample({
    required int dropped,
    required double positionSeconds,
    required double fps,
  }) {
    final baseDrops = _baseDrops;
    final basePosition = _basePosition;
    if (baseDrops == null ||
        basePosition == null ||
        !fps.isFinite ||
        fps <= 0) {
      _start(dropped, positionSeconds);
      return false;
    }
    final played = positionSeconds - basePosition;
    // Backwards, or far more film than wall time allows: a seek happened in between.
    if (dropped < baseDrops || played < 0 || played > windowSeconds * 4) {
      _start(dropped, positionSeconds);
      _badWindows = 0;
      return false;
    }
    if (played < windowSeconds) return false;
    final ratio = (dropped - baseDrops) / (played * fps);
    _badWindows = ratio > maxDropRatio ? _badWindows + 1 : 0;
    _start(dropped, positionSeconds);
    return _badWindows >= strikes;
  }

  void _start(int dropped, double positionSeconds) {
    _baseDrops = dropped;
    _basePosition = positionSeconds;
  }
}
