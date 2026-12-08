import 'dart:async';

import 'package:cached_network_image/cached_network_image.dart';
import 'package:flutter/widgets.dart';

import '../bridge/veylo_bridge.dart';
import '../state/app_state.dart';
import '../theme/veylo_theme.dart';
import '../widgets/glass.dart';
import '../widgets/veylo_focus.dart';

/// Home on a TV, built for the remote. The top of the screen always describes the poster the
/// remote is on, over that title's own art, so the posters below need no small print; the shelves
/// are big enough to read from the sofa. Up/Down move shelf by shelf, Left/Right walk one, OK
/// opens the title, the remote's Play key plays it. Every slot has a fixed size, so nothing moves
/// as art and shelves arrive. Phones, tablets and desktops keep HomeScreen's own layout.
class TvHome extends StatefulWidget {
  const TvHome({super.key});

  @override
  State<TvHome> createState() => _TvHomeState();
}

class _TvHomeState extends State<TvHome> {
  static const _gutter = 48.0;
  static const _posterWidth = 118.0;
  static const _shelfHeight = _posterWidth * 1.5 + 30;
  // Title (14 top padding + 26) and the poster row: every shelf is exactly this tall.
  static const _shelfExtent = 40 + _shelfHeight;

  final ScrollController _rows = ScrollController();
  final ValueNotifier<MediaItem?> _focused = ValueNotifier<MediaItem?>(null);
  Timer? _settle;
  AppState? _app;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      _app = AppStateScope.read(context)
        ..attachPageScroll(VeyloTab.home, _rows);
    });
  }

  @override
  void dispose() {
    _settle?.cancel();
    _app?.detachPageScroll(VeyloTab.home, _rows);
    _rows.dispose();
    _focused.dispose();
    super.dispose();
  }

  /// The spotlight follows focus once it rests for a moment, so holding Right through a shelf
  /// doesn't swap the art on every step.
  void _onFocus(int shelf, MediaItem media, bool focused) {
    if (!focused) return;
    // The focused shelf sits at the top of the shelf area (shelves share one height), so the
    // one above never peeks out under the synopsis. This is the only thing that moves the
    // shelves up and down: VeyloOwnScroll keeps the traversal from also animating them.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || !_rows.hasClients) return;
      final target = (shelf * _shelfExtent).clamp(
        0.0,
        _rows.position.maxScrollExtent,
      );
      if ((_rows.offset - target).abs() > 1) {
        unawaited(
          _rows.animateTo(
            target,
            duration: const Duration(milliseconds: 200),
            curve: Curves.easeOutCubic,
          ),
        );
      }
    });
    _settle?.cancel();
    _settle = Timer(const Duration(milliseconds: 220), () {
      if (!mounted) return;
      _focused.value = media;
      unawaited(AppStateScope.read(context).fetchArtwork(media));
    });
  }

  @override
  Widget build(BuildContext context) {
    final app = AppStateScope.of(context);
    final size = MediaQuery.sizeOf(context);
    final insets = MediaQuery.viewPaddingOf(context);

    return ListenableBuilder(
      listenable: Listenable.merge([
        app.libraryItemsNotifier,
        app.tonightPicksNotifier,
        app.homeLoadingNotifier,
      ]),
      builder: (context, _) {
        final disliked = app.libraryItems
            .where((m) => m.liked < 0)
            .map((m) => m.id)
            .toSet();
        List<MediaItem> keep(Iterable<MediaItem> items) =>
            items.where((m) => !disliked.contains(m.id)).take(40).toList();
        final continuing = keep(app.libraryItems.where((m) => m.inProgress));
        final tonight = keep(app.tonightPicks);
        final rows = app.homeHasAddons == false
            ? const <CatalogRowModel>[]
            : app.homeRows;
        // Down from the tabs lands on the first poster of the first shelf that has one.
        final entryShelf = continuing.isNotEmpty
            ? 0
            : (tonight.isNotEmpty ? 1 : 2);

        Widget shelf(
          int index,
          String title,
          List<MediaItem>? items, {
          String empty = 'Nothing here yet',
        }) => _TvShelf(
          key: ValueKey('tv-shelf-$index'),
          title: title,
          items: items,
          empty: empty,
          gutter: _gutter,
          posterWidth: _posterWidth,
          height: _shelfHeight,
          index: index,
          autofocus: index == entryShelf && !app.dockFocused,
          entry: index == entryShelf ? app.pageEntryNode(VeyloTab.home) : null,
          contentKey: index == entryShelf
              ? const ValueKey('home.content')
              : null,
          onFocus: _onFocus,
        );

        final first = continuing.firstOrNull ?? tonight.firstOrNull;
        return Stack(
          fit: StackFit.expand,
          children: [
            ValueListenableBuilder<MediaItem?>(
              valueListenable: _focused,
              builder: (_, focused, _) =>
                  _Spotlight(media: focused ?? first, insets: insets),
            ),
            Positioned(
              left: 0,
              right: 0,
              bottom: 0,
              height: size.height * 0.48,
              child: VeyloOwnScroll(
                controller: _rows,
                child: ListView.builder(
                  controller: _rows,
                  padding: EdgeInsets.only(bottom: 40 + insets.bottom),
                  scrollCacheExtent: const ScrollCacheExtent.pixels(400),
                  itemExtent: _shelfExtent,
                  itemCount: 2 + rows.length,
                  itemBuilder: (_, idx) {
                    if (idx == 0) {
                      return shelf(
                        0,
                        'Continue watching',
                        app.homeLibraryReady ? continuing : null,
                        empty: 'Nothing to continue',
                      );
                    }
                    if (idx == 1) {
                      return shelf(
                        1,
                        'Tonight',
                        tonight.isNotEmpty || app.homeSettled ? tonight : null,
                        empty: 'Picks for tonight show up here',
                      );
                    }
                    final row = rows[idx - 2];
                    return ValueListenableBuilder<List<MediaItem>?>(
                      valueListenable: app.shelfNotifier(row.key),
                      builder: (_, items, _) => shelf(
                        idx,
                        row.title,
                        items == null ? null : keep(items),
                      ),
                    );
                  },
                ),
              ),
            ),
          ],
        );
      },
    );
  }
}

/// The focused title: its art behind everything, and logo, facts and synopsis in fixed slots.
class _Spotlight extends StatelessWidget {
  const _Spotlight({required this.media, required this.insets});

  final MediaItem? media;
  final EdgeInsets insets;

  @override
  Widget build(BuildContext context) {
    final m = media;
    if (m == null) return const SizedBox.expand();
    final app = AppStateScope.read(context);
    return ValueListenableBuilder<ArtworkModel?>(
      valueListenable: app.artworkNotifier(m.key),
      builder: (context, art, _) {
        final backdrop = [
          art?.backdrop,
          m.backdrop,
          m.background,
        ].firstWhere((u) => u != null && u.isNotEmpty, orElse: () => '')!;
        final logo = [
          art?.logo,
          m.logo,
        ].firstWhere((u) => u != null && u.isNotEmpty, orElse: () => '')!;
        final facts = [
          if (m.year.isNotEmpty) m.year,
          if (m.genres.isNotEmpty) m.genres.take(2).join(', '),
          if (m.runtime.isNotEmpty) m.runtime,
          if (m.rating.isNotEmpty) '★ ${m.rating}',
        ].join('   ');
        final about =
            (art?.tagline?.isNotEmpty == true && m.description.isEmpty)
            ? art!.tagline!
            : m.description;
        return Stack(
          fit: StackFit.expand,
          children: [
            AnimatedSwitcher(
              duration: const Duration(milliseconds: 420),
              child: backdrop.isEmpty
                  ? const SizedBox.expand(key: ValueKey('no-backdrop'))
                  : CachedNetworkImage(
                      key: ValueKey(backdrop),
                      imageUrl: backdrop,
                      fit: BoxFit.cover,
                      alignment: Alignment.topRight,
                      width: double.infinity,
                      height: double.infinity,
                      memCacheWidth: 1280,
                      fadeInDuration: Duration.zero,
                      errorWidget: (_, _, _) => const SizedBox.expand(),
                    ),
            ),
            // Dark where the words sit (left, bottom), the art clear on the right.
            const DecoratedBox(
              decoration: BoxDecoration(
                gradient: LinearGradient(
                  colors: [
                    Color.fromRGBO(6, 6, 8, 0.94),
                    Color.fromRGBO(6, 6, 8, 0.70),
                    Color.fromRGBO(6, 6, 8, 0.0),
                  ],
                  stops: [0.0, 0.42, 0.78],
                ),
              ),
            ),
            const DecoratedBox(
              decoration: BoxDecoration(
                gradient: LinearGradient(
                  begin: Alignment.topCenter,
                  end: Alignment.bottomCenter,
                  colors: [
                    Color.fromRGBO(6, 6, 8, 0.0),
                    Color.fromRGBO(6, 6, 8, 0.82),
                    Color.fromRGBO(6, 6, 8, 0.98),
                  ],
                  stops: [0.30, 0.56, 1.0],
                ),
              ),
            ),
            Positioned(
              key: const ValueKey('shift.home.hero-content'),
              top: insets.top + 76,
              left: 48,
              width: 520,
              height: 176,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  SizedBox(
                    height: 70,
                    width: 360,
                    child: Align(
                      alignment: Alignment.bottomLeft,
                      child: logo.isNotEmpty
                          ? CachedNetworkImage(
                              key: ValueKey(logo),
                              imageUrl: logo,
                              fit: BoxFit.contain,
                              alignment: Alignment.bottomLeft,
                              memCacheWidth: 720,
                              fadeInDuration: const Duration(milliseconds: 200),
                              placeholder: (_, _) => _title(m.name),
                              errorWidget: (_, _, _) => _title(m.name),
                            )
                          : _title(m.name),
                    ),
                  ),
                  const SizedBox(height: 10),
                  SizedBox(
                    height: 22,
                    child: Text(
                      facts,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: VeyloText.ui(
                        16,
                        weight: 600,
                        color: VeyloColors.bone,
                      ),
                    ),
                  ),
                  const SizedBox(height: 6),
                  SizedBox(
                    height: 44,
                    child: Text(
                      about,
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                      style: VeyloText.ui(
                        15,
                        weight: 500,
                        height: 1.45,
                        color: VeyloColors.dust,
                      ),
                    ),
                  ),
                  const SizedBox(height: 4),
                  SizedBox(
                    height: 20,
                    child: m.inProgress && m.resumeContext.isNotEmpty
                        ? Text(
                            m.resumeContext,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: VeyloText.ui(
                              14,
                              weight: 600,
                              color: VeyloColors.bone,
                            ),
                          )
                        : null,
                  ),
                ],
              ),
            ),
          ],
        );
      },
    );
  }

  Widget _title(String name) => Text(
    name,
    maxLines: 2,
    overflow: TextOverflow.ellipsis,
    style: VeyloText.display(34, weight: 800, height: 1.0),
  );
}

/// One shelf: a title and a row of posters at a size readable from across the room. Null items
/// mean still loading (placeholders of the same size), empty means a short note in their place.
class _TvShelf extends StatelessWidget {
  const _TvShelf({
    super.key,
    required this.title,
    required this.items,
    required this.empty,
    required this.gutter,
    required this.posterWidth,
    required this.height,
    required this.onFocus,
    required this.index,
    this.autofocus = false,
    this.entry,
    this.contentKey,
  });

  final int index;

  /// The first poster takes focus when Home opens (nothing else has it yet).
  final bool autofocus;

  final String title;
  final List<MediaItem>? items;
  final String empty;
  final double gutter;
  final double posterWidth;
  final double height;
  final FocusNode? entry;
  final Key? contentKey;
  final void Function(int shelf, MediaItem media, bool focused) onFocus;

  @override
  Widget build(BuildContext context) {
    final list = items;
    final Widget body;
    if (list == null) {
      body = ListView.separated(
        scrollDirection: Axis.horizontal,
        physics: const NeverScrollableScrollPhysics(),
        padding: EdgeInsets.symmetric(horizontal: gutter, vertical: 12),
        itemCount: 8,
        separatorBuilder: (_, _) => const SizedBox(width: 16),
        itemBuilder: (_, _) =>
            SkeletonBox(width: posterWidth, height: posterWidth * 1.5),
      );
    } else if (list.isEmpty) {
      body = Padding(
        padding: EdgeInsets.symmetric(horizontal: gutter),
        child: Align(
          alignment: Alignment.centerLeft,
          child: Text(
            empty,
            style: VeyloText.ui(15, weight: 500, color: VeyloColors.dust),
          ),
        ),
      );
    } else {
      body = KeyedSubtree(
        key: contentKey,
        child: ListView.separated(
          scrollDirection: Axis.horizontal,
          clipBehavior: Clip.none,
          padding: EdgeInsets.symmetric(horizontal: gutter, vertical: 12),
          itemCount: list.length,
          separatorBuilder: (_, _) => const SizedBox(width: 16),
          itemBuilder: (_, i) => PosterCard(
            key: ValueKey('tv-${list[i].key}'),
            media: list[i],
            width: posterWidth,
            animateMotion: false,
            lite: true,
            focusNode: i == 0 ? entry : null,
            autofocus: i == 0 && autofocus,
            onFocusChanged: (focused) => onFocus(index, list[i], focused),
          ),
        ),
      );
    }
    return RepaintBoundary(
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Padding(
            padding: EdgeInsets.fromLTRB(gutter, 14, gutter, 0),
            child: SizedBox(
              height: 26,
              child: Text(
                title,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: VeyloText.display(20, weight: 700),
              ),
            ),
          ),
          SizedBox(height: height, child: body),
        ],
      ),
    );
  }
}
