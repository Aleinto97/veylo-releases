import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import '../bridge/veylo_bridge.dart';

enum MediaCommandKind {
  play,
  pause,
  toggle,
  seekFwd,
  seekBack,
  seekTo,
  next,
  prev,
  stop,
}

class MediaCommand {
  const MediaCommand(this.kind, [this.positionMs]);

  final MediaCommandKind kind;
  final int? positionMs;

  static MediaCommand? parse(String raw) {
    final kind = switch (raw) {
      'play' => MediaCommandKind.play,
      'pause' => MediaCommandKind.pause,
      'toggle' => MediaCommandKind.toggle,
      'seek_fwd' => MediaCommandKind.seekFwd,
      'seek_back' => MediaCommandKind.seekBack,
      'next' => MediaCommandKind.next,
      'prev' => MediaCommandKind.prev,
      'stop' => MediaCommandKind.stop,
      _ => null,
    };
    if (kind != null) return MediaCommand(kind);
    if (!raw.startsWith('seek:')) return null;
    final position = int.tryParse(raw.substring(5), radix: 10);
    if (position == null) return null;
    return MediaCommand(MediaCommandKind.seekTo, position < 0 ? 0 : position);
  }
}

class MediaSession {
  MediaSession._(this._channel, {required this._bridge}) {
    _channel?.setMethodCallHandler((call) async {
      final args = call.arguments;
      if (call.method == 'command' &&
          args is Map &&
          _owner != null &&
          args['token'] == _owner) {
        _receive(args['command']);
      }
    });
  }

  @visibleForTesting
  MediaSession.withChannel(MethodChannel channel)
    : this._(channel, bridge: false);

  static final instance = MediaSession._(
    Platform.isAndroid || Platform.isMacOS
        ? const MethodChannel('veylo/media')
        : null,
    bridge: Platform.isLinux || Platform.isWindows,
  );

  final MethodChannel? _channel;
  final bool _bridge;
  final _commands = StreamController<MediaCommand>.broadcast(sync: true);
  Stream<MediaCommand> get commands => _commands.stream;

  int _nextToken = 0;
  int? _owner;
  int? _desktopOwner;
  Timer? _pollTimer;
  bool _polling = false;
  Future<void> _pending = Future<void>.value();

  bool isCurrent(int token) => _owner == token;

  int start({
    required String title,
    required String subtitle,
    required bool hasNext,
    required bool hasPrev,
  }) {
    final token = ++_nextToken;
    _owner = token;
    _pollTimer?.cancel();
    _pollTimer = null;
    _desktopOwner = null;
    _enqueue(() async {
      if (!isCurrent(token)) return;
      final response = await _invoke('start', {
        'token': token,
        'title': title,
        'subtitle': subtitle,
        'hasNext': hasNext,
        'hasPrev': hasPrev,
      });
      if (!isCurrent(token)) return;
      if (response['canPlay'] == false) _receive('pause');
      if (!_bridge || response['available'] != true) return;
      _desktopOwner = token;
      _pollTimer = Timer.periodic(
        const Duration(milliseconds: 250),
        (_) => unawaited(_poll(token)),
      );
    });
    return token;
  }

  // Android can return its initial audio-focus decision before mpv starts playing.
  Future<void> waitForStart() => _pending;

  void update(
    int token, {
    required bool playing,
    required int positionMs,
    required int durationMs,
    required double speed,
  }) {
    if (!isCurrent(token)) return;
    _enqueue(() async {
      if (!isCurrent(token) || (_bridge && _desktopOwner != token)) return;
      await _invoke('update', {
        'token': token,
        'playing': playing,
        'positionMs': positionMs,
        'durationMs': durationMs,
        'speed': speed,
      });
    });
  }

  void setFrameRate(int token, double fps) {
    if (_channel == null || !isCurrent(token)) return;
    _enqueue(() async {
      if (isCurrent(token)) {
        await _invoke('frameRate', {'token': token, 'fps': fps});
      }
    });
  }

  void stop(int token) {
    if (!isCurrent(token)) return;
    _owner = null;
    _desktopOwner = null;
    _pollTimer?.cancel();
    _pollTimer = null;
    _enqueue(() async {
      // Stop even if the replacement starts before this runs. It is queued after
      // every operation for the old owner and before the replacement's start.
      await _invoke('stop', {'token': token});
    });
  }

  void _enqueue(Future<void> Function() operation) {
    _pending = _pending.then((_) => operation()).catchError((_) {
      // OS integration is optional. Keep the queue usable after a failure.
    });
  }

  Future<Map<String, dynamic>> _invoke(
    String method,
    Map<String, dynamic> arguments,
  ) async {
    try {
      if (_bridge) {
        return await VeyloBridge.instance.call('media_$method', arguments);
      }
      if (method == 'start') {
        return {
          'canPlay': await _channel?.invokeMethod<bool>(method, arguments),
        };
      }
      await _channel?.invokeMethod<void>(method, arguments);
    } on MissingPluginException {
      // Some runners don't have media controls.
    } on PlatformException {
      // Playback can continue if the platform's media services are unavailable.
    }
    return const {};
  }

  Future<void> _poll(int token) async {
    if (_polling || !isCurrent(token)) return;
    _polling = true;
    try {
      final response = await _invoke('poll', {'token': token});
      if (!isCurrent(token)) return;
      final commands = response['commands'];
      if (commands is List) {
        for (final command in commands) {
          if (!isCurrent(token)) break;
          _receive(command);
        }
      }
    } catch (_) {
      // Older bridge builds or an unavailable desktop media service.
    } finally {
      _polling = false;
    }
  }

  void _receive(Object? raw) {
    if (raw is! String) return;
    final command = MediaCommand.parse(raw);
    if (command != null) _commands.add(command);
  }
}
