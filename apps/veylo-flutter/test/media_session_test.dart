import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:veylo_flutter/platform/media_session.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('parses playback commands and seek positions in milliseconds', () {
    const commands = {
      'play': MediaCommandKind.play,
      'pause': MediaCommandKind.pause,
      'toggle': MediaCommandKind.toggle,
      'seek_fwd': MediaCommandKind.seekFwd,
      'seek_back': MediaCommandKind.seekBack,
      'next': MediaCommandKind.next,
      'prev': MediaCommandKind.prev,
      'stop': MediaCommandKind.stop,
    };
    for (final entry in commands.entries) {
      final command = MediaCommand.parse(entry.key);
      expect(command?.kind, entry.value);
      expect(command?.positionMs, isNull);
    }
    final seek = MediaCommand.parse('seek:12345');
    expect(seek?.kind, MediaCommandKind.seekTo);
    expect(seek?.positionMs, 12345);
    expect(MediaCommand.parse('seek:-1')?.positionMs, 0);
    for (final invalid in ['', 'PLAY', 'seek:', 'seek:abc', 'seek:1.25']) {
      expect(MediaCommand.parse(invalid), isNull);
    }
  });

  const channel = MethodChannel('veylo/media/test');
  const codec = StandardMethodCodec();
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;

  test('stale owners cannot update or stop a replacement session', () async {
    final calls = <MethodCall>[];
    messenger.setMockMethodCallHandler(channel, (call) async {
      calls.add(call);
      return null;
    });
    final session = MediaSession.withChannel(channel);
    final commands = <MediaCommand>[];
    final subscription = session.commands.listen(commands.add);
    addTearDown(subscription.cancel);
    addTearDown(() {
      channel.setMethodCallHandler(null);
      messenger.setMockMethodCallHandler(channel, null);
    });

    int start(String title) => session.start(
      title: title,
      subtitle: '',
      hasNext: true,
      hasPrev: false,
    );
    void update(int token) => session.update(
      token,
      playing: true,
      positionMs: 2000,
      durationMs: 5000,
      speed: 1.25,
    );
    Future<void> send(int token, String command) async {
      final message = codec.encodeMethodCall(
        MethodCall('command', {'token': token, 'command': command}),
      );
      await messenger.handlePlatformMessage(channel.name, message, null);
    }

    final old = start('First episode');
    await session.waitForStart();
    final current = start('Second episode');
    expect(session.isCurrent(old), isFalse);
    expect(session.isCurrent(current), isTrue);
    session.stop(old);
    update(old);
    session.setFrameRate(old, 24);
    update(current);
    await session.waitForStart();
    await send(old, 'pause');
    await send(current, 'seek:3000');
    expect(commands.single.positionMs, 3000);

    session.stop(current);
    await session.waitForStart();
    await send(current, 'play');
    expect(commands, hasLength(1));
    expect(session.isCurrent(current), isFalse);
    expect(calls.map((call) => call.method), [
      'start',
      'start',
      'update',
      'stop',
    ]);
    expect(calls.map((call) => call.arguments['token']), [
      old,
      current,
      current,
      current,
    ]);
  });

  test('only the active start can report audio-focus denial', () async {
    final previousRequested = Completer<void>();
    final previousReply = Completer<bool>();
    messenger.setMockMethodCallHandler(channel, (call) async {
      if (call.method != 'start') return null;
      if (call.arguments['title'] == 'Previous') {
        previousRequested.complete();
        return await previousReply.future;
      }
      return false;
    });
    final session = MediaSession.withChannel(channel);
    final commands = <MediaCommand>[];
    final subscription = session.commands.listen(commands.add);
    addTearDown(subscription.cancel);
    addTearDown(() {
      channel.setMethodCallHandler(null);
      messenger.setMockMethodCallHandler(channel, null);
    });

    session.start(
      title: 'Previous',
      subtitle: '',
      hasNext: true,
      hasPrev: false,
    );
    await previousRequested.future;
    final current = session.start(
      title: 'Current',
      subtitle: '',
      hasNext: false,
      hasPrev: true,
    );
    previousReply.complete(false);
    await session.waitForStart();
    expect(commands.single.kind, MediaCommandKind.pause);
    session.stop(current);
    await session.waitForStart();
  });
}
