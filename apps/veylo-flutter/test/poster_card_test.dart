import 'package:flutter/widgets.dart';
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
}
