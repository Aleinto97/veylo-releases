import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_animate/flutter_animate.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:veylo_flutter/bridge/veylo_bridge.dart';
import 'package:veylo_flutter/state/app_state.dart';
import 'package:veylo_flutter/widgets/glass.dart';

void main() {
  testWidgets('a lamp change recolours poster cards without rebuilding them', (
    tester,
  ) async {
    final app = AppState();
    addTearDown(app.dispose);
    final media = MediaItem.fromJson(const {
      'id': 'tt0000001',
      'type': 'movie',
      'name': 'A film',
    });
    await tester.pumpWidget(
      AppStateScope(
        state: app,
        child: Directionality(
          textDirection: TextDirection.ltr,
          child: Center(
            child: SizedBox(
              width: 160,
              child: PosterCard(media: media, width: 160),
            ),
          ),
        ),
      ),
    );
    final image = tester.widget(find.byType(FallbackImage));

    app.lampColorNotifier.value = const Color(0xFF3366FF);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 300));

    // The card's content (artwork, badges, tap surface) is the same widget: only its rim and
    // glare follow the lamp, so a new hero or title doesn't rebuild every card on screen.
    expect(tester.widget(find.byType(FallbackImage)), same(image));
  });

  testWidgets('the lite TV card shows its poster and answers the remote', (
    tester,
  ) async {
    final app = AppState();
    addTearDown(app.dispose);
    final previous = FocusManager.instance.highlightStrategy;
    FocusManager.instance.highlightStrategy =
        FocusHighlightStrategy.alwaysTraditional;
    addTearDown(() => FocusManager.instance.highlightStrategy = previous);
    final media = MediaItem.fromJson(const {
      'id': 'tt0000002',
      'type': 'movie',
      'name': 'A TV film',
    });
    final focusChanges = <bool>[];
    var opened = 0;
    var played = 0;
    await tester.pumpWidget(
      AppStateScope(
        state: app,
        child: Directionality(
          textDirection: TextDirection.ltr,
          child: Center(
            child: PosterCard(
              media: media,
              width: 118,
              lite: true,
              autofocus: true,
              onTap: () => opened++,
              onPlay: () => played++,
              onFocusChanged: focusChanges.add,
            ),
          ),
        ),
      ),
    );
    await tester.pump();

    final card = find.byType(PosterCard);
    expect(
      find.descendant(of: card, matching: find.byType(FallbackImage)),
      findsOneWidget,
    );
    // The poster's name stands in while there's no artwork.
    expect(find.text('A TV film'), findsOneWidget);
    expect(tester.getSize(card).width, 118);

    // None of the pointer and lamp machinery of the desktop card.
    expect(
      find.descendant(
        of: card,
        matching: find.byWidgetPredicate(
          (w) => w is MouseRegion && w.cursor == SystemMouseCursors.click,
        ),
      ),
      findsNothing,
    );
    expect(
      find.descendant(
        of: card,
        matching: find.byType(TweenAnimationBuilder<Color?>),
      ),
      findsNothing,
    );
    expect(
      find.descendant(of: card, matching: find.byType(AnimatedSlide)),
      findsNothing,
    );
    expect(
      find.descendant(
        of: card,
        matching: find.byWidgetPredicate(
          (w) => w is CustomPaint && w.foregroundPainter is SpecularRimPainter,
        ),
      ),
      findsNothing,
    );
    expect(
      find.descendant(of: card, matching: find.byType(AnimatedScale)),
      findsOneWidget,
    );

    // Focus arrives with the highlight: the spotlight hears it and the card grows.
    expect(focusChanges, [true]);
    expect(
      tester
          .widget<AnimatedScale>(
            find.descendant(of: card, matching: find.byType(AnimatedScale)),
          )
          .scale,
      greaterThan(1),
    );

    await tester.sendKeyEvent(LogicalKeyboardKey.select);
    expect(opened, 1);
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    expect(opened, 2);
    await tester.sendKeyEvent(LogicalKeyboardKey.mediaPlay);
    expect(played, 1);
    expect(opened, 2);

    // Unmount before the focus prefetch's dwell runs (it calls into the Rust bridge).
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('on TV skeletons stand still and glass skips the backdrop blur', (
    tester,
  ) async {
    final app = AppState();
    addTearDown(app.dispose);
    Widget page() => AppStateScope(
      state: app,
      child: const Directionality(
        textDirection: TextDirection.ltr,
        child: Column(
          children: [
            SkeletonBox(width: 80, height: 120),
            GlassBox(child: SizedBox(width: 80, height: 40)),
          ],
        ),
      ),
    );

    app.isTv = false;
    await tester.pumpWidget(page());
    // Let the shimmer's start timer run, so unmounting it leaves no timer behind.
    await tester.pump(const Duration(milliseconds: 1));
    expect(find.byType(Animate), findsOneWidget);
    expect(find.byType(BackdropFilter), findsOneWidget);

    app.isTv = true;
    await tester.pumpWidget(const SizedBox());
    await tester.pumpWidget(page());
    expect(find.byType(Animate), findsNothing);
    expect(find.byType(BackdropFilter), findsNothing);
    expect(find.byType(GlassBox), findsOneWidget);
    expect(find.byType(SkeletonBox), findsOneWidget);
  });
}
