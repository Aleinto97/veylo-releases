import 'package:flutter_test/flutter_test.dart';
import 'package:veylo_flutter/state/app_state.dart';

void main() {
  testWidgets('showing a toast notifies only toast listeners', (tester) async {
    final app = AppState();
    addTearDown(app.dispose);
    var appNotifications = 0;
    var toastNotifications = 0;
    app.addListener(() => appNotifications++);
    app.toastNotifier.addListener(() => toastNotifications++);

    app.showToast('Playback failed', isError: true, durationMs: 100);

    expect(appNotifications, 0);
    expect(toastNotifications, 1);
    expect(app.toastNotifier.value?.message, 'Playback failed');
    expect(app.toastMessage, 'Playback failed');
    expect(app.toastIsError, isTrue);

    await tester.pump(const Duration(milliseconds: 100));
    expect(appNotifications, 0);
    expect(toastNotifications, 2);
    expect(app.toastNotifier.value, isNull);
  });

  testWidgets('a toast stays visible until its duration elapses', (
    tester,
  ) async {
    final app = AppState();
    addTearDown(app.dispose);

    app.showToast('Saved', durationMs: 100);
    await tester.pump(const Duration(milliseconds: 99));
    expect(app.toastNotifier.value?.message, 'Saved');

    await tester.pump(const Duration(milliseconds: 1));
    expect(app.toastNotifier.value, isNull);
    expect(app.toastMessage, isNull);
    expect(app.toastIsError, isFalse);
  });

  testWidgets('showing the same message restarts its duration', (tester) async {
    final app = AppState();
    addTearDown(app.dispose);

    app.showToast('Saved', durationMs: 100);
    final first = app.toastNotifier.value;
    await tester.pump(const Duration(milliseconds: 50));
    app.showToast('Saved', durationMs: 100);
    final second = app.toastNotifier.value;
    expect(second, isNot(same(first)));

    await tester.pump(const Duration(milliseconds: 50));
    expect(app.toastNotifier.value, same(second));

    await tester.pump(const Duration(milliseconds: 50));
    expect(app.toastNotifier.value, isNull);
  });

  testWidgets('dismissing clears the toast and cancels its timer', (
    tester,
  ) async {
    final app = AppState();
    addTearDown(app.dispose);
    var appNotifications = 0;
    var toastNotifications = 0;
    app.addListener(() => appNotifications++);
    app.toastNotifier.addListener(() => toastNotifications++);

    app.showToast('Saved');
    app.dismissToast();
    expect(app.toastNotifier.value, isNull);
    expect(toastNotifications, 2);

    app.dismissToast();
    expect(toastNotifications, 2);
    expect(appNotifications, 0);
  });
}
