import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/services.dart';

import '../state/app_state.dart';

/// Native <-> Dart link for the host activity/app: add-on links (`stremio://`, `veylo://`) and
/// Android picture-in-picture. Absent on platforms whose runner does not implement it.
class AppChannel {
  AppChannel._();
  static const MethodChannel _channel = MethodChannel('veylo/app');
  static bool _attached = false;

  /// Wire the native callbacks into [app]. Safe to call once at start-up.
  static void attach(AppState app) {
    if (_attached) return;
    _attached = true;
    _channel.setMethodCallHandler((call) async {
      switch (call.method) {
        case 'link':
          final raw = call.arguments as String?;
          if (raw != null && raw.isNotEmpty) unawaited(app.openDeepLink(raw));
        case 'pipChanged':
          app.pipNotifier.value = call.arguments == true;
        case 'pipDismissed':
          app.pipDismissedNotifier.value++;
      }
      return null;
    });
  }

  static Future<void> openExternal(String url) =>
      _channel.invokeMethod<void>('openExternal', url);

  /// Whether this is a TV, once known (main() asks before the first frame, so layout that
  /// depends on it, like TV overscan, never moves after Home appears).
  static bool? knownTv;

  static Future<bool> isTv() async {
    if (!Platform.isAndroid) return false;
    if (knownTv case final tv?) return tv;
    try {
      return knownTv = await _channel.invokeMethod<bool>('isTv') ?? false;
    } on MissingPluginException {
      return false;
    } on PlatformException {
      return false;
    }
  }

  /// A link the app was launched with (Android intent data, macOS URL event), once.
  static Future<String?> initialLink() async {
    if (!(Platform.isAndroid || Platform.isMacOS)) return null;
    try {
      return await _channel.invokeMethod<String>('initialLink');
    } on MissingPluginException {
      return null;
    } on PlatformException {
      return null;
    }
  }

  /// Tell the activity whether a video is playing (so leaving the app can enter picture-in-picture)
  /// and the picture's display aspect ratio (width / height; <= 0 when unknown).
  static Future<void> setPlayback({
    required bool playing,
    double aspect = 0,
  }) async {
    if (!Platform.isAndroid) return;
    try {
      await _channel.invokeMethod<void>('playback', {
        'playing': playing,
        'aspect': aspect,
      });
    } on PlatformException {
      // No picture-in-picture on this device.
    } on MissingPluginException {
      // Older host.
    }
  }

  /// Whether this Android device can show a picture-in-picture window (phones and tablets only).
  static Future<bool> pipSupported() async {
    if (!Platform.isAndroid) return false;
    try {
      return await _channel.invokeMethod<bool>('pipSupported') ?? false;
    } on PlatformException {
      return false;
    } on MissingPluginException {
      return false;
    }
  }

  /// Enter picture-in-picture now (the manual button). False when the system refused.
  static Future<bool> enterPip(double aspect) async {
    if (!Platform.isAndroid) return false;
    try {
      return await _channel.invokeMethod<bool>('enterPip', {
            'aspect': aspect,
          }) ??
          false;
    } on PlatformException {
      return false;
    } on MissingPluginException {
      return false;
    }
  }
}
