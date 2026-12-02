import 'dart:async';
import 'dart:math' as math;

import 'package:cached_network_image/cached_network_image.dart';
import 'package:material_ui/material_ui.dart' show InputDecoration, TextField;
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import '../bridge/veylo_bridge.dart';
import '../state/app_state.dart';
import '../theme/veylo_theme.dart';
import '../widgets/finding_runner.dart';
import '../widgets/glass.dart';
import '../widgets/veylo_focus.dart';
import '../widgets/veylo_icons.dart';

enum _PicksSlot { mood, filters }

class PicksScreen extends StatefulWidget {
  const PicksScreen({super.key});

  @override
  State<PicksScreen> createState() => _PicksScreenState();
}

class _PicksScreenState extends State<PicksScreen> {
  Map<String, dynamic>? _data;
  bool _loading = true;
  bool _busy = false;
  _PicksSlot? _slot;
  bool _armNight = false;
  String? _keepingSide; // 'left' | 'right'
  int _voteSpin = 0;
  final _duelController = PageController();
  int _duelPage = 0;

  final TextEditingController _moodCtrl = TextEditingController();
  final TextEditingController _fromCtrl = TextEditingController();
  final TextEditingController _toCtrl = TextEditingController();
  final FocusNode _keyFocus = FocusNode();
  final FocusNode _moodFocus = FocusNode();
  final FocusNode _fromFocus = FocusNode();
  final FocusNode _toFocus = FocusNode();

  @override
  void initState() {
    super.initState();
    _moodFocus.addListener(_onFieldFocus);
    _fromFocus.addListener(_onFieldFocus);
    _toFocus.addListener(_onFieldFocus);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      unawaited(_load());
      if (mounted && showsKeyboardHints(context)) _keyFocus.requestFocus();
    });
  }

  void _onFieldFocus() {
    if (mounted) setState(() {});
  }

  @override
  void dispose() {
    _moodFocus.removeListener(_onFieldFocus);
    _fromFocus.removeListener(_onFieldFocus);
    _toFocus.removeListener(_onFieldFocus);
    _moodCtrl.dispose();
    _fromCtrl.dispose();
    _toCtrl.dispose();
    _keyFocus.dispose();
    _duelController.dispose();
    _moodFocus.dispose();
    _fromFocus.dispose();
    _toFocus.dispose();
    super.dispose();
  }

  Future<void> _load({bool force = false}) async {
    final app = AppStateScope.read(context);
    setState(() => _loading = true);
    try {
      final res = await app.bridge.picksLoad(
        savedOnly: app.picksSavedOnly,
        force: force,
      );
      if (!mounted) return;
      _applyData(res);
    } catch (e) {
      if (mounted) {
        setState(() => _loading = false);
        app.showToast('Picks error: $e', isError: true);
      }
    }
  }

  void _applyData(Map<String, dynamic> res) {
    final nextFrom = res['from']?.toString() ?? '';
    final nextTo = res['to']?.toString() ?? '';
    setState(() {
      _data = res;
      _loading = false;
      _busy = false;
      _keepingSide = null;
      if (!_fromFocus.hasFocus) _fromCtrl.text = nextFrom;
      if (!_toFocus.hasFocus) _toCtrl.text = nextTo;
    });
    _syncLamp(res);
  }

  void _syncLamp(Map<String, dynamic> res) {
    final app = AppStateScope.read(context);
    final left = res['left'] as Map<String, dynamic>?;
    final right = res['right'] as Map<String, dynamic>?;
    final card = left ?? right;
    if (card == null) {
      unawaited(app.setLampSource(''));
      return;
    }
    final m = MediaItem.fromJson(card['media'] as Map<String, dynamic>);
    final art = app.cachedArtwork(m.key);
    final bg = (art?.backdrop?.isNotEmpty == true)
        ? art!.backdrop!
        : m.backdrop;
    if (bg.isNotEmpty) unawaited(app.setLampSource(bg));
    if (left != null) {
      unawaited(
        app.fetchArtwork(
          MediaItem.fromJson(left['media'] as Map<String, dynamic>),
        ),
      );
    }
    if (right != null) {
      unawaited(
        app.fetchArtwork(
          MediaItem.fromJson(right['media'] as Map<String, dynamic>),
        ),
      );
    }
  }

  /// A Picks action that failed: the backend drops its session after an internal error, so
  /// start a fresh one; anything else is said once instead of the tap silently doing nothing.
  void _actionFailed(Object error) {
    if (error.toString().contains('no picks session')) {
      unawaited(_load());
      return;
    }
    AppStateScope.read(context)
        .showToast("Picks couldn't update. Try again.", isError: true);
  }

  Future<void> _choose(bool left) async {
    if (_busy || _data == null) return;
    setState(() {
      _busy = true;
      _keepingSide = left ? 'left' : 'right';
      _voteSpin++;
    });
    final bridge = AppStateScope.read(context).bridge;
    await Future.delayed(const Duration(milliseconds: 165));
    if (!mounted) return;
    try {
      final res = await bridge.picksChoose(left: left);
      if (mounted) _applyData(res);
    } catch (e) {
      if (mounted) {
        setState(() {
          _busy = false;
          _keepingSide = null;
        });
        _actionFailed(e);
      }
    }
  }

  Future<void> _skip(bool neither) async {
    if (_busy || _data == null) return;
    setState(() {
      _busy = true;
      _voteSpin++;
    });
    try {
      final res = await AppStateScope.read(context).bridge
          .picksSkip(neither: neither);
      if (mounted) _applyData(res);
    } catch (e) {
      if (mounted) {
        setState(() => _busy = false);
        _actionFailed(e);
      }
    }
  }

  Future<void> _toggleMood(
    String label, {
    String? phrase,
    bool clear = false,
  }) async {
    if (_busy) return;
    setState(() => _busy = true);
    try {
      final res = await AppStateScope.read(context).bridge
          .picksMood(label: label, phrase: phrase, clear: clear);
      if (mounted) _applyData(res);
    } catch (e) {
      if (mounted) {
        setState(() => _busy = false);
        _actionFailed(e);
      }
    }
  }

  String? _yearValidationError(String from, String to) {
    final f = from.trim();
    final t = to.trim();
    if (f.isNotEmpty && !RegExp(r'^\d{4}$').hasMatch(f)) {
      return 'Enter 4 digits';
    }
    if (t.isNotEmpty && !RegExp(r'^\d{4}$').hasMatch(t)) {
      return 'Enter 4 digits';
    }
    if (f.isNotEmpty && t.isNotEmpty) {
      final fi = int.parse(f);
      final ti = int.parse(t);
      if (fi > ti) return 'From must be ≤ To';
    }
    return null;
  }

  void _maybeApplyYears() {
    final f = _fromCtrl.text.trim();
    final t = _toCtrl.text.trim();
    if (_yearValidationError(f, t) != null) return;
    final curFrom = _data?['from']?.toString() ?? '';
    final curTo = _data?['to']?.toString() ?? '';
    if (f != curFrom || t != curTo) {
      unawaited(_updateFilters(from: f, to: t));
    }
  }

  Future<void> _updateFilters({
    String? kind,
    bool setKind = false,
    String? style,
    List<String>? genres,
    String? from,
    String? to,
    bool? savedOnly,
  }) async {
    final d = _data;
    if (d == null) return;
    final app = AppStateScope.read(context);
    final nextSaved = savedOnly ?? (d['saved_only'] as bool? ?? false);
    app.picksSavedOnly = nextSaved;
    setState(() => _busy = true);
    try {
      final res = await app.bridge.picksFilters(
        kind: setKind ? kind : d['kind'] as String?,
        style: style ?? (d['style'] as String? ?? 'both'),
        genres:
            genres ??
            (d['genres'] as List<dynamic>? ?? [])
                .map((e) => e.toString())
                .toList(),
        from: from ?? (d['from'] as String? ?? ''),
        to: to ?? (d['to'] as String? ?? ''),
        savedOnly: nextSaved,
      );
      if (mounted) _applyData(res);
    } catch (e) {
      if (mounted) {
        setState(() => _busy = false);
        _actionFailed(e);
      }
    }
  }

  Future<void> _rateCard(MediaItem m, int value) async {
    final app = AppStateScope.read(context);
    try {
      final res = await app.bridge.picksRate(m, value);
      if (!mounted) return;
      _applyData(res);
      app.bumpPicksDirty();
      if (value > 0) {
        app.showToast('Liked ${m.name}: more like it from now on');
      } else if (value == 0) {
        app.showToast('Removed like from ${m.name}');
      } else {
        app.showToast("${m.name} won't come back");
      }
    } catch (_) {
      if (mounted) {
        app.showToast("Couldn't save that. Try again.", isError: true);
      }
    }
  }

  Future<void> _playCard(MediaItem m) async {
    final app = AppStateScope.read(context);
    unawaited(
      app.bridge
          .picksPlayed(m)
          .then((res) {
            if (mounted && res.containsKey('votes')) _applyData(res);
          })
          .catchError((_) {}),
    );
    await app.autoplayMedia(m);
  }

  Future<void> _newNight() async {
    setState(() {
      _armNight = false;
      _slot = null;
      _busy = true;
    });
    try {
      final res = await AppStateScope.read(context).bridge.picksNewNight();
      if (mounted) _applyData(res);
    } catch (e) {
      if (mounted) {
        setState(() => _busy = false);
        _actionFailed(e);
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final app = AppStateScope.read(context);
    final size = MediaQuery.sizeOf(context);
    final gutter = VeyloLayout.gutter(size.width);
    final insets = MediaQuery.viewPaddingOf(context);
    final d = _data;

    final votes = (d?['votes'] as num?)?.toInt() ?? 0;
    final lamps = (d?['lamps'] as num?)?.toInt() ?? 0;
    final leaning = (d?['leaning'] as List<dynamic>? ?? [])
        .map((e) => e.toString())
        .toList();
    final moods = (d?['moods'] as List<dynamic>? ?? [])
        .map((e) => e.toString())
        .toList();
    final shortlist = (d?['shortlist'] as List<dynamic>? ?? [])
        .cast<Map<String, dynamic>>();
    final savedOnly = d?['saved_only'] as bool? ?? app.picksSavedOnly;
    final aiFailed = d?['ai_failed'] as bool? ?? app.aiFailed;
    final leftCard = d?['left'] as Map<String, dynamic>?;
    final rightCard = d?['right'] as Map<String, dynamic>?;
    final nightHasState = votes > 0 || moods.isNotEmpty || shortlist.isNotEmpty;

    final kindVal = d?['kind'] as String?;
    final styleVal = d?['style'] as String? ?? 'both';
    final chosenGenres = (d?['genres'] as List<dynamic>? ?? [])
        .map((e) => e.toString())
        .toList();
    final fromVal = d?['from']?.toString() ?? '';
    final toVal = d?['to']?.toString() ?? '';
    final yearPart = (fromVal.isNotEmpty || toVal.isNotEmpty)
        ? '${fromVal.isEmpty ? '…' : fromVal}–${toVal.isEmpty ? 'now' : toVal}'
        : null;
    final filterParts = <String>[
      if (kindVal == 'movie') 'Films' else if (kindVal == 'series') 'Series',
      if (styleVal == 'live')
        'Live'
      else if (styleVal == 'animation')
        'Animation',
      ...chosenGenres.take(2),
      ?yearPart,
    ];
    final filterLabel = filterParts.isEmpty
        ? 'Filters'
        : filterParts.join(' · ');

    final compact = size.width < 700;
    final keyboardHints = showsKeyboardHints(context);
    Widget duelCard(Map<String, dynamic> card, bool left) {
      final side = left ? 'left' : 'right';
      return _DuelCard(
        key: ValueKey('$side-${card['media']['key']}'),
        data: card,
        isLeft: left,
        compact: compact,
        state: _keepingSide == null ? 0 : (_keepingSide == side ? 1 : -1),
        onKeep: () => _choose(left),
        onRate: _rateCard,
        onPlay: _playCard,
      );
    }

    final cards = [
      if (leftCard != null) duelCard(leftCard, true),
      if (rightCard != null) duelCard(rightCard, false),
    ];
    final shortlistItems = shortlist.isEmpty
        ? null
        : ListView.separated(
            scrollDirection: Axis.horizontal,
            itemCount: shortlist.length,
            separatorBuilder: (_, _) => const SizedBox(width: 10),
            itemBuilder: (_, i) => _ShortItem(
              entry: shortlist[i],
              onPlay: _playCard,
              onRemove: () async {
                final m = MediaItem.fromJson(
                  shortlist[i]['media'] as Map<String, dynamic>,
                );
                final res = await app.bridge.picksUnstar(m.key);
                if (mounted) _applyData(res);
              },
            ),
          );
    final footActions = [
      VeyloPill(
        label: 'Skip',
        icon: 'Next',
        small: compact,
        disabled: _loading,
        trailing: keyboardHints && !compact
            ? const Keycap('S', small: true)
            : null,
        onTap: () => _skip(false),
      ),
      VeyloPill(
        label: 'Neither',
        icon: 'Close',
        small: compact,
        disabled: _loading,
        trailing: keyboardHints && !compact
            ? const Keycap('N', small: true)
            : null,
        onTap: () => _skip(true),
      ),
    ];
    final shortlistLabel = Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        const VeyloIcon('Trophy', size: 18, color: VeyloColors.amber),
        const SizedBox(width: 7),
        Text(
          'Shortlist',
          style: VeyloText.ui(15, weight: 700, color: VeyloColors.dust),
        ),
      ],
    );

    return Focus(
      focusNode: _keyFocus,
      skipTraversal: true,
      onKeyEvent: (node, event) {
        if (event is! KeyDownEvent) return KeyEventResult.ignored;
        if (!keyboardHints || compact || _slot != null) {
          return KeyEventResult.ignored;
        }
        if (event.logicalKey == LogicalKeyboardKey.arrowLeft) {
          unawaited(_choose(true));
          return KeyEventResult.handled;
        }
        if (event.logicalKey == LogicalKeyboardKey.arrowRight) {
          unawaited(_choose(false));
          return KeyEventResult.handled;
        }
        if (event.logicalKey == LogicalKeyboardKey.keyS) {
          unawaited(_skip(false));
          return KeyEventResult.handled;
        }
        if (event.logicalKey == LogicalKeyboardKey.keyN) {
          unawaited(_skip(true));
          return KeyEventResult.handled;
        }
        return KeyEventResult.ignored;
      },
      child: Stack(
        fit: StackFit.expand,
        children: [
          Padding(
            padding: EdgeInsets.fromLTRB(gutter, 88, gutter, 18) + insets,
            child: Column(
              children: [
                // duel-bar
                KeyedSubtree(
                  key: const ValueKey('shift.picks.bar'),
                  child: ValueListenableBuilder<Color>(
                    valueListenable: app.lampColorNotifier,
                    builder: (_, lamp, _) {
                      // Fixed-height heading: the vote count, leaning and mood chips change as
                      // the night goes on, but never the heading's size, so the cards and the
                      // pills beside it stay put.
                      final heading = Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Row(
                            spacing: 12,
                            children: [
                              Text(
                                'Tonight',
                                style: VeyloText.display(
                                  34,
                                  weight: 800,
                                  height: 1.02,
                                ),
                              ),
                              Row(
                                mainAxisSize: MainAxisSize.min,
                                children: [
                                  for (int i = 0; i < 5; i++) ...[
                                    if (i > 0) const SizedBox(width: 4),
                                    AnimatedContainer(
                                      duration: const Duration(
                                        milliseconds: 450,
                                      ),
                                      curve: VeyloCurves.out,
                                      width: 18,
                                      height: 6,
                                      decoration: BoxDecoration(
                                        borderRadius: BorderRadius.circular(3),
                                        color: i < lamps
                                            ? lamp
                                            : const Color.fromRGBO(
                                                255,
                                                255,
                                                255,
                                                0.14,
                                              ),
                                        boxShadow: i < lamps
                                            ? [
                                                BoxShadow(
                                                  color: lamp.withValues(
                                                    alpha: 0.6,
                                                  ),
                                                  blurRadius: 10,
                                                ),
                                              ]
                                            : null,
                                      ),
                                    ),
                                  ],
                                ],
                              ),
                              if (votes > 0)
                                Flexible(
                                  child: Text(
                                    '$votes ${votes == 1 ? 'vote' : 'votes'}',
                                    maxLines: 1,
                                    overflow: TextOverflow.ellipsis,
                                    style: VeyloText.ui(
                                      14.5,
                                      weight: 600,
                                      color: VeyloColors.dust,
                                      tabular: true,
                                    ),
                                  ),
                                ),
                            ],
                          ),
                          const SizedBox(height: 8),
                          SizedBox(
                            height: 30,
                            child: SingleChildScrollView(
                              scrollDirection: Axis.horizontal,
                              child: Row(
                                spacing: 8,
                                children: [
                                  if (leaning.isNotEmpty) ...[
                                    Text(
                                      'Leaning',
                                      style: VeyloText.ui(
                                        14.5,
                                        weight: 500,
                                        color: VeyloColors.dust,
                                      ),
                                    ),
                                    for (final l in leaning)
                                      Container(
                                        height: 30,
                                        padding: const EdgeInsets.symmetric(
                                          horizontal: 12,
                                        ),
                                        decoration: BoxDecoration(
                                          color: VeyloColors.mixLamp(
                                            lamp,
                                            const Color.fromRGBO(
                                              255,
                                              255,
                                              255,
                                              0.08,
                                            ),
                                            0.18,
                                          ),
                                          borderRadius: BorderRadius.circular(
                                            15,
                                          ),
                                          border: Border.all(
                                            color: const Color.fromRGBO(
                                              255,
                                              255,
                                              255,
                                              0.14,
                                            ),
                                          ),
                                        ),
                                        child: Text(
                                          l,
                                          style: VeyloText.ui(
                                            13,
                                            weight: 600,
                                            color: VeyloColors.bone,
                                          ),
                                        ),
                                      ),
                                  ] else
                                    Text(
                                      votes == 0
                                          ? 'Keep the one you\'d rather watch. Picks learns as you go.'
                                          : 'Getting to know tonight…',
                                      style: VeyloText.ui(
                                        14.5,
                                        weight: 500,
                                        color: VeyloColors.dust,
                                      ),
                                    ),
                                  for (final mood in moods)
                                    VeyloFocus(
                                      radius: 15,
                                      onActivate: () => _toggleMood(mood),
                                      child: GestureDetector(
                                        onTap: () => _toggleMood(mood),
                                        child: MouseRegion(
                                          cursor: SystemMouseCursors.click,
                                          child: Container(
                                            height: 30,
                                            padding: const EdgeInsets.symmetric(
                                              horizontal: 12,
                                            ),
                                            decoration: BoxDecoration(
                                              color: VeyloColors.bone,
                                              borderRadius:
                                                  BorderRadius.circular(15),
                                            ),
                                            child: Row(
                                              mainAxisSize: MainAxisSize.min,
                                              children: [
                                                const VeyloIcon(
                                                  'Sparkles',
                                                  size: 14,
                                                  color: Color(0xFF000000),
                                                  filled: true,
                                                ),
                                                const SizedBox(width: 6),
                                                Text(
                                                  mood,
                                                  style: VeyloText.ui(
                                                    13,
                                                    weight: 700,
                                                    color: const Color(
                                                      0xFF000000,
                                                    ),
                                                  ),
                                                ),
                                                const SizedBox(width: 6),
                                                const VeyloIcon(
                                                  'Close',
                                                  size: 14,
                                                  color: Color(0xFF000000),
                                                ),
                                              ],
                                            ),
                                          ),
                                        ),
                                      ),
                                    ),
                                ],
                              ),
                            ),
                          ),
                        ],
                      );
                      final pills = Wrap(
                        spacing: compact ? 6 : 10,
                        runSpacing: 6,
                        crossAxisAlignment: WrapCrossAlignment.center,
                        children: [
                          if (savedOnly)
                            VeyloPill(
                              label: 'Saved only',
                              small: compact,
                              icon: 'Bookmark',
                              active: true,
                              onTap: () => _updateFilters(savedOnly: false),
                            ),
                          VeyloPill(
                            label: 'Mood',
                            small: compact,
                            icon: 'Sparkles',
                            active:
                                _slot == _PicksSlot.mood || moods.isNotEmpty,
                            disabled: aiFailed,
                            onTap: () => setState(
                              () => _slot = _slot == _PicksSlot.mood
                                  ? null
                                  : _PicksSlot.mood,
                            ),
                          ),
                          if (!savedOnly)
                            VeyloPill(
                              label: compact ? 'Filters' : filterLabel,
                              small: compact,
                              icon: 'Sliders',
                              active:
                                  _slot == _PicksSlot.filters ||
                                  filterParts.isNotEmpty,
                              onTap: () => setState(
                                () => _slot = _slot == _PicksSlot.filters
                                    ? null
                                    : _PicksSlot.filters,
                              ),
                            ),
                          if (_armNight) ...[
                            VeyloPill(
                              label: 'Reset tonight',
                              small: compact,
                              icon: 'Moon',
                              confirmRed: true,
                              onTap: _newNight,
                            ),
                            VeyloOrb(
                              icon: 'Close',
                              size: 42,
                              onTap: () => setState(() => _armNight = false),
                            ),
                          ] else
                            VeyloPill(
                              label: 'New night',
                              small: compact,
                              icon: 'Moon',
                              onTap: () {
                                if (!nightHasState) {
                                  unawaited(_newNight());
                                } else {
                                  setState(() {
                                    _slot = null;
                                    _armNight = true;
                                  });
                                }
                              },
                            ),
                        ],
                      );
                      if (size.width < 960) {
                        return Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            heading,
                            const SizedBox(height: 10),
                            pills,
                          ],
                        );
                      }
                      return Row(
                        crossAxisAlignment: CrossAxisAlignment.end,
                        children: [
                          Expanded(child: heading),
                          const SizedBox(width: 16),
                          pills,
                        ],
                      );
                    },
                  ),
                ),

                const SizedBox(height: 16),

                Expanded(
                  key: const ValueKey('shift.picks.cards'),
                  child: _loading
                      ? compact
                            ? const SkeletonBox(borderRadius: 28)
                            : Row(
                                children: [
                                  const Expanded(
                                    child: SkeletonBox(borderRadius: 28),
                                  ),
                                  const SizedBox(width: 16),
                                  _vsMedallion(),
                                  const SizedBox(width: 16),
                                  const Expanded(
                                    child: SkeletonBox(borderRadius: 28),
                                  ),
                                ],
                              )
                      : cards.isEmpty
                      ? Center(
                          child: Column(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              ValueListenableBuilder<Color>(
                                valueListenable: app.lampColorNotifier,
                                builder: (_, lamp, _) => FindingRunner(
                                  lamp: lamp,
                                  scene: CinemaScene.projector,
                                  width: 240,
                                  height: 84,
                                ),
                              ),
                              const SizedBox(height: 12),
                              Text(
                                'Nothing matches these filters',
                                style: VeyloText.ui(
                                  15,
                                  weight: 600,
                                  color: VeyloColors.dust,
                                ),
                              ),
                              const SizedBox(height: 16),
                              VeyloPill(
                                label: 'Clear filters',
                                icon: 'Undo',
                                onTap: () => _updateFilters(
                                  kind: null,
                                  setKind: true,
                                  style: 'both',
                                  genres: [],
                                  from: '',
                                  to: '',
                                  savedOnly: false,
                                ),
                              ),
                            ],
                          ),
                        )
                      : compact && cards.length == 2
                      ? PageView(
                          controller: _duelController,
                          onPageChanged: (page) =>
                              setState(() => _duelPage = page),
                          children: cards,
                        )
                      : cards.length == 1
                      ? cards.single
                      : Row(
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            Expanded(child: cards.first),
                            const SizedBox(width: 16),
                            _vsMedallion(),
                            const SizedBox(width: 16),
                            Expanded(child: cards.last),
                          ],
                        ),
                ),
                const SizedBox(height: 12),
                if (compact) ...[
                  SizedBox(
                    width: double.infinity,
                    child: Wrap(
                      alignment: WrapAlignment.spaceBetween,
                      spacing: 6,
                      runSpacing: 6,
                      children: [
                        Wrap(spacing: 6, children: footActions),
                        if (cards.length == 2 && !_loading)
                          VeyloPill(
                            label: '${_duelPage + 1} / 2',
                            icon: _duelPage == 0 ? 'ArrowRight' : 'ArrowLeft',
                            small: true,
                            tooltip: 'Compare the other title',
                            onTap: () => _duelController.animateToPage(
                              1 - _duelPage,
                              duration: const Duration(milliseconds: 220),
                              curve: Curves.easeOut,
                            ),
                          ),
                      ],
                    ),
                  ),
                  const SizedBox(height: 8),
                  SizedBox(
                    key: const ValueKey('shift.picks.shortlist'),
                    height: 64,
                    child: Row(
                      children: [
                        shortlistLabel,
                        const SizedBox(width: 8),
                        Expanded(
                          child:
                              shortlistItems ??
                              Text(
                                'Titles you keep land here.',
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                style: VeyloText.ui(
                                  14,
                                  weight: 500,
                                  color: VeyloColors.dust,
                                ),
                              ),
                        ),
                      ],
                    ),
                  ),
                ] else
                  SizedBox(
                    key: const ValueKey('shift.picks.footer'),
                    height: 70,
                    child: Row(
                      children: [
                        Wrap(spacing: 10, children: footActions),
                        const SizedBox(width: 20),
                        shortlistLabel,
                        const SizedBox(width: 12),
                        Expanded(
                          child:
                              shortlistItems ??
                              Text(
                                'Titles you keep land here, best first.',
                                style: VeyloText.ui(
                                  14,
                                  weight: 500,
                                  color: VeyloColors.dust,
                                ),
                              ),
                        ),
                      ],
                    ),
                  ),
              ],
            ),
          ),

          // Popover backdrop & popovers
          if (_slot != null)
            Positioned.fill(
              child: GestureDetector(
                onTap: _dismissPopover,
                child: const ColoredBox(color: Color(0x01000000)),
              ),
            ),
          if (_slot != null)
            Positioned(
              left: gutter + insets.left,
              right: gutter + insets.right,
              top: (compact ? 206 : 158) + insets.top,
              bottom: 18 + insets.bottom,
              child: Align(
                alignment: Alignment.topRight,
                child: VeyloModalFocus(
                  onBack: _dismissPopover,
                  child: LiftIn(
                    offsetY: -6,
                    duration: const Duration(milliseconds: 180),
                    child: _slot == _PicksSlot.mood
                        ? _buildMoodPopover(app, moods)
                        : _buildFiltersPopover(app),
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }

  void _dismissPopover() {
    _maybeApplyYears();
    setState(() => _slot = null);
  }

  /// VS medallion with CSS `versus-spin` 180° flip on vote.
  Widget _vsMedallion() {
    return Center(
      child: TweenAnimationBuilder<double>(
        tween: Tween(begin: 0, end: _voteSpin.toDouble()),
        duration: const Duration(milliseconds: 520),
        curve: VeyloCurves.out,
        builder: (_, turns, child) =>
            Transform.rotate(angle: turns * math.pi, child: child),
        child: GlassBox(
          borderRadius: 26,
          strong: true,
          child: SizedBox(
            width: 52,
            height: 52,
            child: Center(
              child: Text(
                'VS',
                style: VeyloText.display(16, weight: 800, letterSpacing: 0.7),
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildMoodPopover(AppState app, List<String> activeMoods) {
    final available = (_data?['available_moods'] as List<dynamic>? ?? [])
        .cast<Map<String, dynamic>>();
    return ConstrainedBox(
      constraints: const BoxConstraints(maxWidth: 580, maxHeight: 480),
      child: GlassBox(
        borderRadius: 22,
        strong: true,
        padding: const EdgeInsets.all(18),
        child: SingleChildScrollView(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: [
              Text(
                'Pick a mood or describe one. Picks leans toward it all night; tap again to drop it.',
                style: VeyloText.ui(14, weight: 500, color: VeyloColors.dust),
              ),
              const SizedBox(height: 14),
              Wrap(
                spacing: 6,
                runSpacing: 6,
                children: [
                  for (final m in available)
                    _OptionChip(
                      label: m['label']?.toString() ?? '',
                      active: activeMoods.contains(m['label']?.toString()),
                      onTap: () => _toggleMood(
                        m['label'].toString(),
                        phrase: m['phrase']?.toString(),
                      ),
                    ),
                ],
              ),
              const SizedBox(height: 14),
              Row(
                children: [
                  Expanded(
                    child: ValueListenableBuilder<Color>(
                      valueListenable: app.lampColorNotifier,
                      builder: (_, lamp, _) => Container(
                        height: 46,
                        padding: const EdgeInsets.symmetric(horizontal: 16),
                        alignment: Alignment.centerLeft,
                        decoration: BoxDecoration(
                          color: const Color.fromRGBO(255, 255, 255, 0.08),
                          borderRadius: BorderRadius.circular(23),
                          border: Border.all(
                            color: _moodFocus.hasFocus
                                ? lamp
                                : const Color.fromRGBO(255, 255, 255, 0.12),
                            width: _moodFocus.hasFocus ? 1.5 : 1,
                          ),
                        ),
                        child: TextField(
                          controller: _moodCtrl,
                          focusNode: _moodFocus,
                          style: VeyloText.ui(14.5, weight: 500),
                          cursorColor: lamp,
                          decoration: InputDecoration.collapsed(
                            hintText: 'Describe a mood: “slow-burn heist in the snow”',
                            hintStyle: VeyloText.ui(
                              14,
                              weight: 500,
                              color: VeyloColors.dust,
                            ),
                          ),
                          onChanged: (_) => setState(() {}),
                          onSubmitted: (v) {
                            if (v.trim().isNotEmpty) {
                              final t = v.trim();
                              _moodCtrl.clear();
                              unawaited(_toggleMood(t, phrase: t));
                            }
                          },
                        ),
                      ),
                    ),
                  ),
                  const SizedBox(width: 10),
                  VeyloPill(
                    label: 'Add',
                    icon: 'Sparkles',
                    accent: true,
                    disabled: _moodCtrl.text.trim().isEmpty,
                    onTap: () {
                      final t = _moodCtrl.text.trim();
                      if (t.isNotEmpty) {
                        _moodCtrl.clear();
                        unawaited(_toggleMood(t, phrase: t));
                      }
                    },
                  ),
                ],
              ),
              const SizedBox(height: 14),
              Row(
                mainAxisAlignment: MainAxisAlignment.end,
                children: [
                  if (activeMoods.isNotEmpty) ...[
                    VeyloPill(
                      label: 'Clear moods',
                      icon: 'Undo',
                      onTap: () => _toggleMood('', clear: true),
                    ),
                    const SizedBox(width: 10),
                  ],
                  VeyloPill(
                    label: 'Done',
                    icon: 'Check',
                    accent: true,
                    autofocus: true,
                    onTap: () => setState(() => _slot = null),
                  ),
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildFiltersPopover(AppState app) {
    final d = _data!;
    final kind = d['kind'] as String?;
    final style = d['style'] as String? ?? 'both';
    final chosenGenres = (d['genres'] as List<dynamic>? ?? [])
        .map((e) => e.toString())
        .toList();
    final allGenres = (d['available_genres'] as List<dynamic>? ?? [])
        .map((e) => e.toString())
        .toList();
    final hideWatched = d['hide_watched'] as bool? ?? true;
    final yearErr = _yearValidationError(_fromCtrl.text, _toCtrl.text);

    return ConstrainedBox(
      constraints: const BoxConstraints(maxWidth: 600, maxHeight: 540),
      child: GlassBox(
        borderRadius: 22,
        strong: true,
        padding: const EdgeInsets.all(18),
        child: SingleChildScrollView(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: [
              Wrap(
                spacing: 10,
                runSpacing: 10,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  VeyloSegmented<String?>(
                    autofocus: true,
                    value: kind,
                    options: const [
                      (null, '', 'Grid'),
                      ('movie', '', 'Film'),
                      ('series', '', 'Tv'),
                    ],
                    onChanged: (v) => _updateFilters(kind: v, setKind: true),
                  ),
                  VeyloSegmented<String>(
                    value: style,
                    options: const [
                      ('both', '', 'Layers'),
                      ('live', '', 'Camera'),
                      ('animation', '', 'Blossom'),
                    ],
                    onChanged: (v) => _updateFilters(style: v),
                  ),
                  VeyloPill(
                    label: 'Hide watched',
                    icon: 'EyeOff',
                    active: hideWatched,
                    small: true,
                    onTap: () async {
                      await app.bridge.settingsUpdate({
                        'picks_hide_watched': !hideWatched,
                      });
                      await _updateFilters();
                    },
                  ),
                ],
              ),
              const SizedBox(height: 14),
              // Years filter row (From – To)
              ValueListenableBuilder<Color>(
                valueListenable: app.lampColorNotifier,
                builder: (_, lamp, _) => Wrap(
                  spacing: 10,
                  runSpacing: 8,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    Text(
                      'Years',
                      style: VeyloText.ui(
                        13.5,
                        weight: 600,
                        color: VeyloColors.dust,
                      ),
                    ),
                    _yearInput(_fromCtrl, _fromFocus, 'From', lamp),
                    Text(
                      '–',
                      style: VeyloText.ui(
                        15,
                        weight: 600,
                        color: VeyloColors.dust,
                      ),
                    ),
                    _yearInput(_toCtrl, _toFocus, 'To', lamp),
                    if (yearErr != null)
                      Text(
                        yearErr,
                        style: VeyloText.ui(
                          12.5,
                          weight: 600,
                          color: VeyloColors.amber,
                        ),
                      )
                    else if (_fromCtrl.text.isNotEmpty ||
                        _toCtrl.text.isNotEmpty)
                      VeyloOrb(
                        icon: 'Close',
                        size: 32,
                        iconSize: 14,
                        tooltip: 'Clear years',
                        onTap: () {
                          _fromCtrl.clear();
                          _toCtrl.clear();
                          unawaited(_updateFilters(from: '', to: ''));
                        },
                      ),
                  ],
                ),
              ),
              const SizedBox(height: 14),
              Wrap(
                spacing: 6,
                runSpacing: 6,
                children: [
                  _OptionChip(
                    label: 'Any genre',
                    active: chosenGenres.isEmpty,
                    onTap: () => _updateFilters(genres: []),
                  ),
                  for (final g in allGenres)
                    _OptionChip(
                      label: g,
                      active: chosenGenres.contains(g),
                      onTap: () {
                        final next = List<String>.from(chosenGenres);
                        if (next.contains(g)) {
                          next.remove(g);
                        } else {
                          next.add(g);
                        }
                        unawaited(_updateFilters(genres: next));
                      },
                    ),
                ],
              ),
              const SizedBox(height: 14),
              Row(
                mainAxisAlignment: MainAxisAlignment.end,
                children: [
                  VeyloPill(
                    label: 'Clear filters',
                    icon: 'Undo',
                    onTap: () {
                      _fromCtrl.clear();
                      _toCtrl.clear();
                      unawaited(
                        _updateFilters(
                          kind: null,
                          setKind: true,
                          style: 'both',
                          genres: [],
                          from: '',
                          to: '',
                        ),
                      );
                    },
                  ),
                  const SizedBox(width: 10),
                  VeyloPill(
                    label: 'Done',
                    icon: 'Check',
                    accent: true,
                    onTap: () {
                      _maybeApplyYears();
                      setState(() => _slot = null);
                    },
                  ),
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _yearInput(
    TextEditingController ctrl,
    FocusNode focus,
    String hint,
    Color lamp,
  ) {
    return Container(
      width: 82,
      height: 36,
      padding: const EdgeInsets.symmetric(horizontal: 12),
      alignment: Alignment.center,
      decoration: BoxDecoration(
        color: const Color.fromRGBO(255, 255, 255, 0.08),
        borderRadius: BorderRadius.circular(18),
        border: Border.all(
          color: focus.hasFocus
              ? lamp
              : const Color.fromRGBO(255, 255, 255, 0.12),
          width: focus.hasFocus ? 1.5 : 1,
        ),
      ),
      child: TextField(
        controller: ctrl,
        focusNode: focus,
        textAlign: TextAlign.center,
        keyboardType: TextInputType.number,
        inputFormatters: [
          FilteringTextInputFormatter.digitsOnly,
          LengthLimitingTextInputFormatter(4),
        ],
        style: VeyloText.ui(14, weight: 600, tabular: true),
        cursorColor: lamp,
        decoration: InputDecoration.collapsed(
          hintText: hint,
          hintStyle: VeyloText.ui(13.5, weight: 500, color: VeyloColors.dust),
        ),
        onChanged: (_) {
          setState(() {});
          if (_fromCtrl.text.length == 4 || _fromCtrl.text.isEmpty) {
            if (_toCtrl.text.length == 4 || _toCtrl.text.isEmpty) {
              _maybeApplyYears();
            }
          }
        },
        onSubmitted: (_) => _maybeApplyYears(),
      ),
    );
  }
}

class _OptionChip extends StatefulWidget {
  const _OptionChip({
    required this.label,
    required this.active,
    required this.onTap,
  });
  final String label;
  final bool active;
  final VoidCallback onTap;

  @override
  State<_OptionChip> createState() => _OptionChipState();
}

class _OptionChipState extends State<_OptionChip> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    return VeyloFocus(
      radius: 20,
      onActivate: widget.onTap,
      child: MouseRegion(
        cursor: SystemMouseCursors.click,
        onEnter: (_) => setState(() => _hovered = true),
        onExit: (_) => setState(() => _hovered = false),
        child: GestureDetector(
          onTap: widget.onTap,
          child: AnimatedContainer(
            duration: const Duration(milliseconds: 140),
            height: 40,
            padding: const EdgeInsets.symmetric(horizontal: 15),
            alignment: Alignment.center,
            decoration: BoxDecoration(
              color: widget.active
                  ? VeyloColors.bone
                  : (_hovered
                        ? const Color.fromRGBO(255, 255, 255, 0.12)
                        : const Color.fromRGBO(255, 255, 255, 0.06)),
              borderRadius: BorderRadius.circular(20),
            ),
            child: Text(
              widget.label,
              style: VeyloText.ui(
                14,
                weight: 600,
                color: widget.active
                    ? const Color(0xFF000000)
                    : (_hovered ? VeyloColors.bone : VeyloColors.dust),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _DuelCard extends StatefulWidget {
  const _DuelCard({
    super.key,
    required this.data,
    required this.isLeft,
    required this.compact,
    required this.state,
    required this.onKeep,
    required this.onRate,
    required this.onPlay,
  });

  final Map<String, dynamic> data;
  final bool isLeft;
  final bool compact;
  final int state; // 1 = kept, -1 = fading out, 0 = idle
  final VoidCallback onKeep;
  final Future<void> Function(MediaItem media, int value) onRate;
  final Future<void> Function(MediaItem media) onPlay;

  @override
  State<_DuelCard> createState() => _DuelCardState();
}

class _DuelCardState extends State<_DuelCard> {
  final ValueNotifier<Offset> _tilt = ValueNotifier<Offset>(Offset.zero);
  final ValueNotifier<double> _dragX = ValueNotifier<double>(0.0);
  bool _hovered = false;
  bool _dragging = false;
  late bool _liked;
  late bool _saved;
  int _likeSpark = 0;
  int _saveSpark = 0;
  Color? _cardLamp;
  String? _metaLogo;
  String? _metaRating;
  String? _metaRuntime;
  String? _director;
  int? _tomatometer;
  int? _metascore;
  List<Map<String, dynamic>> _metaTrailers = const [];

  /// The card's copy (title, facts, director, actions) shows once its extras, artwork and
  /// colour are in, all at once, instead of building up line by line; a slow answer doesn't
  /// hold it back longer than [_revealAfter].
  bool _ready = false;
  Timer? _revealTimer;

  /// Whether the copy has a director line, settled when it is revealed: Tonight's picks arrive
  /// with Home's lighter artwork (no crew), and a director landing seconds later must not
  /// grow the card under the user's eyes. A line already shown may still update its name.
  bool? _directorLine;
  static const _revealAfter = Duration(milliseconds: 900);

  @override
  void initState() {
    super.initState();
    _liked = widget.data['liked'] as bool? ?? false;
    _saved = widget.data['saved'] as bool? ?? false;
    _revealTimer = Timer(_revealAfter, _reveal);
    WidgetsBinding.instance.addPostFrameCallback((_) => _loadCardExtras());
  }

  void _reveal() {
    _revealTimer?.cancel();
    if (mounted && !_ready) setState(() => _ready = true);
  }

  @override
  void didUpdateWidget(covariant _DuelCard oldWidget) {
    super.didUpdateWidget(oldWidget);
    final nextLiked = widget.data['liked'] as bool? ?? false;
    final nextSaved = widget.data['saved'] as bool? ?? false;
    if (nextLiked != _liked) _liked = nextLiked;
    if (nextSaved != _saved) _saved = nextSaved;
  }

  @override
  void dispose() {
    _revealTimer?.cancel();
    _tilt.dispose();
    _dragX.dispose();
    super.dispose();
  }

  void _updateTilt(BuildContext ctx, Offset localPos) {
    final box = ctx.findRenderObject() as RenderBox?;
    if (box == null || box.size.width <= 0 || box.size.height <= 0) return;
    final nx = ((localPos.dx / box.size.width) * 2.0 - 1.0).clamp(-1.0, 1.0);
    final ny = ((localPos.dy / box.size.height) * 2.0 - 1.0).clamp(-1.0, 1.0);
    _tilt.value = Offset(nx, ny);
  }

  Future<void> _loadCardExtras() async {
    final app = AppStateScope.read(context);
    final m = MediaItem.fromJson(widget.data['media'] as Map<String, dynamic>);
    final results = await Future.wait<dynamic>([
      app.fetchArtwork(m).catchError((_) => null),
      app.bridge.picksCardExtras(m).catchError((_) => <String, dynamic>{}),
    ]);
    if (!mounted) return;
    final art = results[0] as ArtworkModel?;
    final ex = (results[1] as Map<String, dynamic>?) ?? const {};
    final scores = (ex['scores'] as Map<String, dynamic>?) ?? const {};
    final bg = (art?.backdrop?.isNotEmpty == true)
        ? art!.backdrop!
        : m.backdrop;
    final lamp = bg.isEmpty
        ? null
        : await app.fetchAccent(bg).catchError((_) => null);
    if (!mounted) return;
    setState(() {
      if (lamp != null) _cardLamp = lamp;
      final logo = ex['logo']?.toString() ?? '';
      final rating = ex['rating']?.toString() ?? '';
      final runtime = ex['runtime']?.toString() ?? '';
      _metaLogo = logo.isNotEmpty ? logo : null;
      _metaRating = rating.isNotEmpty ? rating : null;
      _metaRuntime = runtime.isNotEmpty ? runtime : null;
      _director = (ex['director'] as String?)?.trim().isNotEmpty == true
          ? ex['director'] as String
          : null;
      _tomatometer = (scores['tomatometer'] as num?)?.toInt();
      _metascore = (scores['metascore'] as num?)?.toInt();
      _metaTrailers = (ex['trailers'] as List<dynamic>? ?? const [])
          .whereType<Map<String, dynamic>>()
          .toList();
    });
    _reveal();
  }

  /// Official artwork videos & trailers first, then add-on YouTube/direct trailers (matching DX Picks).
  List<TrailerClip> _cardClips(ArtworkModel? art) {
    final clips = <TrailerClip>[];
    final seenYt = <String>{};
    final seenUrl = <String>{};

    for (final v in (art?.videos ?? const [])) {
      final yt =
          v['youtube']?.toString() ??
          v['key']?.toString() ??
          v['id']?.toString() ??
          '';
      if (yt.isEmpty || !seenYt.add(yt)) continue;
      final kind = v['kind']?.toString() ?? v['type']?.toString() ?? 'Trailer';
      final name = v['name']?.toString() ?? v['title']?.toString() ?? kind;
      clips.add(
        TrailerClip(
          youtube: yt,
          name: name.isNotEmpty ? name : kind,
          kind: kind.isNotEmpty ? kind : 'Trailer',
          official: v['official'] == true,
        ),
      );
    }

    int trailerNum = clips.where((c) => c.kind == 'Trailer').length;
    void addYt(String yt) {
      if (yt.isEmpty || !seenYt.add(yt)) return;
      trailerNum++;
      clips.add(
        TrailerClip(
          youtube: yt,
          name: trailerNum == 1 ? 'Trailer' : 'Trailer $trailerNum',
          kind: 'Trailer',
        ),
      );
    }

    for (final yt in (art?.trailers ?? const <String>[])) {
      addYt(yt);
    }
    for (final t in _metaTrailers) {
      final yt = t['youtube']?.toString() ?? '';
      if (yt.isNotEmpty) addYt(yt);
    }
    // Direct URL trailer from an add-on only when no YouTube video exists (matches `official_first`).
    if (clips.isEmpty) {
      for (final t in _metaTrailers) {
        final url = t['url']?.toString() ?? '';
        if (url.isNotEmpty && seenUrl.add(url)) {
          trailerNum++;
          clips.add(
            TrailerClip(
              url: url,
              name: trailerNum == 1 ? 'Trailer' : 'Trailer $trailerNum',
              kind: 'Trailer',
            ),
          );
        }
      }
    }
    return clips;
  }

  String? _directorName(ArtworkModel? art) {
    if (_director != null && _director!.isNotEmpty) return _director;
    for (final g in (art?.crew ?? const [])) {
      final role = g['role']?.toString() ?? '';
      if (role.startsWith('Directed') || role.startsWith('Created')) {
        final people = g['people'] as List<dynamic>? ?? const [];
        if (people.isNotEmpty) {
          final first = (people.first as Map?)?['name']?.toString() ?? '';
          if (first.isNotEmpty) return first;
        }
      }
    }
    return null;
  }

  @override
  Widget build(BuildContext context) {
    final app = AppStateScope.read(context);
    final m = MediaItem.fromJson(widget.data['media'] as Map<String, dynamic>);
    final matching = (widget.data['matching'] as num?)?.toInt();
    final wins = (widget.data['wins'] as num?)?.toInt() ?? 0;
    final why = widget.data['why'] as String?;
    final feels = (widget.data['feels'] as List<dynamic>? ?? [])
        .map((e) => e.toString())
        .toList();
    final arrow = widget.isLeft ? '←' : '→';

    return LiftIn(
      offsetY: 0,
      duration: const Duration(milliseconds: 280),
      child: RepaintBoundary(
        child: ValueListenableBuilder<Color>(
          valueListenable: app.lampColorNotifier,
          builder: (_, appLamp, _) {
            final lamp = _cardLamp ?? appLamp;
            return ValueListenableBuilder<ArtworkModel?>(
              valueListenable: app.artworkNotifier(m.key),
              builder: (_, art, _) {
                final bgSources = <String>[
                  if (art?.backdrop != null && art!.backdrop!.isNotEmpty)
                    art.backdrop!,
                  if (m.backdrop.isNotEmpty) m.backdrop,
                  if (m.poster.isNotEmpty) m.poster,
                ];
                final logo = (art?.logo?.isNotEmpty == true)
                    ? art!.logo!
                    : (_metaLogo ?? (m.logo.isNotEmpty ? m.logo : null));
                final imdb = _metaRating ?? m.rating;
                final runtime = _metaRuntime ?? m.runtime;
                final named = _directorName(art);
                if (_ready) _directorLine ??= named != null;
                final director = (_directorLine ?? true) ? named : null;
                final clips = _cardClips(art);

                final loseDx = widget.isLeft ? -36.0 : 36.0;
                final loseRot = widget.isLeft ? -0.028 : 0.028;

                return MouseRegion(
                  cursor: SystemMouseCursors.click,
                  onEnter: (_) => setState(() => _hovered = true),
                  onHover: (e) => _updateTilt(context, e.localPosition),
                  onExit: (_) {
                    _tilt.value = Offset.zero;
                    setState(() => _hovered = false);
                  },
                  child: GestureDetector(
                    onHorizontalDragStart: widget.compact
                        ? null
                        : (_) => setState(() => _dragging = true),
                    onHorizontalDragUpdate: widget.compact
                        ? null
                        : (d) => _dragX.value = (_dragX.value + d.delta.dx)
                              .clamp(-140.0, 140.0),
                    onHorizontalDragEnd: widget.compact
                        ? null
                        : (_) {
                            final dx = _dragX.value;
                            setState(() => _dragging = false);
                            _dragX.value = 0.0;
                            if (dx.abs() >= 72.0) {
                              widget.onKeep();
                            }
                          },
                    onHorizontalDragCancel: widget.compact
                        ? null
                        : () {
                            setState(() => _dragging = false);
                            _dragX.value = 0.0;
                          },
                    child: ValueListenableBuilder<Offset>(
                      valueListenable: _tilt,
                      builder: (_, tilt, child) =>
                          ValueListenableBuilder<double>(
                            valueListenable: _dragX,
                            builder: (_, dragX, inner) {
                              final m4 = Matrix4.identity()
                                ..setEntry(3, 2, 0.0007)
                                ..rotateX(-tilt.dy * 0.024)
                                ..rotateY(tilt.dx * 0.024)
                                ..translateByDouble(dragX * 0.35, 0.0, 0.0, 1.0)
                                ..rotateZ(dragX * 0.00045);
                              return AnimatedContainer(
                                duration: Duration(
                                  milliseconds: _dragging ? 0 : 220,
                                ),
                                curve: _dragging
                                    ? Curves.linear
                                    : VeyloCurves.spring,
                                transform: m4,
                                transformAlignment: Alignment.center,
                                child: inner,
                              );
                            },
                            child: child,
                          ),
                      child: AnimatedOpacity(
                        duration: const Duration(milliseconds: 200),
                        curve: Curves.easeInCubic,
                        opacity: widget.state == -1 ? 0.0 : 1.0,
                        child: AnimatedContainer(
                          duration: Duration(
                            milliseconds: widget.state == 1 ? 240 : 200,
                          ),
                          curve: widget.state == 1
                              ? VeyloCurves.spring
                              : VeyloCurves.out,
                          transform: Matrix4.identity()
                            ..translateByDouble(
                              widget.state == -1 ? loseDx : 0.0,
                              _hovered ? -4.0 : 0.0,
                              0.0,
                              1.0,
                            )
                            ..rotateZ(widget.state == -1 ? loseRot : 0.0)
                            ..scaleByDouble(
                              widget.state == 1 ? 1.024 : 1.0,
                              widget.state == 1 ? 1.024 : 1.0,
                              1.0,
                              1.0,
                            ),
                          transformAlignment: Alignment.center,
                          decoration: BoxDecoration(
                            borderRadius: BorderRadius.circular(28),
                            boxShadow: const [
                              BoxShadow(
                                color: Color.fromRGBO(0, 0, 0, 0.56),
                                blurRadius: 48,
                                offset: Offset(0, 22),
                              ),
                            ],
                          ),
                          child: ClipRRect(
                            borderRadius: BorderRadius.circular(28),
                            child: Stack(
                              fit: StackFit.expand,
                              children: [
                                GestureDetector(
                                  onTap: widget.onKeep,
                                  child: Stack(
                                    fit: StackFit.expand,
                                    children: [
                                      AnimatedScale(
                                        scale: _hovered ? 1.035 : 1.0,
                                        duration: const Duration(
                                          milliseconds: 450,
                                        ),
                                        curve: VeyloCurves.out,
                                        child: FallbackImage(
                                          sources: bgSources,
                                          cacheWidth: 900,
                                        ),
                                      ),
                                      const DecoratedBox(
                                        decoration: BoxDecoration(
                                          gradient: LinearGradient(
                                            begin: Alignment.topCenter,
                                            end: Alignment.bottomCenter,
                                            stops: [0.0, 0.24, 0.52, 1.0],
                                            colors: [
                                              Color.fromRGBO(0, 0, 0, 0.38),
                                              Color.fromRGBO(0, 0, 0, 0.04),
                                              Color.fromRGBO(0, 0, 0, 0.42),
                                              Color.fromRGBO(0, 0, 0, 0.92),
                                            ],
                                          ),
                                        ),
                                      ),
                                    ],
                                  ),
                                ),

                                // Top bar: rolling match badge + streak on left, Save / Like / Dislike orbs on right
                                Positioned(
                                  top: 16,
                                  left: 16,
                                  right: 16,
                                  child: Row(
                                    mainAxisAlignment:
                                        MainAxisAlignment.spaceBetween,
                                    children: [
                                      Flexible(
                                        child: Wrap(
                                          spacing: 8,
                                          runSpacing: 4,
                                          children: [
                                            if (matching != null)
                                              TweenAnimationBuilder<double>(
                                                tween: Tween(
                                                  begin: 0,
                                                  end: matching.toDouble(),
                                                ),
                                                duration: const Duration(
                                                  milliseconds: 600,
                                                ),
                                                curve: VeyloCurves.out,
                                                builder: (_, val, _) => ClipRRect(
                                                  borderRadius:
                                                      BorderRadius.circular(18),
                                                  child: GlassBox(
                                                    borderRadius: 18,
                                                    lamp: lamp,
                                                    child: Stack(
                                                      children: [
                                                        Padding(
                                                          padding:
                                                              const EdgeInsets.symmetric(
                                                                horizontal: 14,
                                                                vertical: 7,
                                                              ),
                                                          child: Row(
                                                            mainAxisSize:
                                                                MainAxisSize
                                                                    .min,
                                                            children: [
                                                              Text(
                                                                '${val.round()}%',
                                                                style:
                                                                    VeyloText.ui(
                                                                      17,
                                                                      weight:
                                                                          800,
                                                                      tabular:
                                                                          true,
                                                                      height:
                                                                          1.0,
                                                                    ),
                                                              ),
                                                              const SizedBox(
                                                                width: 5,
                                                              ),
                                                              Text(
                                                                'match',
                                                                style: VeyloText.ui(
                                                                  13,
                                                                  weight: 600,
                                                                  color:
                                                                      VeyloColors
                                                                          .dust,
                                                                ),
                                                              ),
                                                            ],
                                                          ),
                                                        ),
                                                        Positioned(
                                                          left: 0,
                                                          right: 0,
                                                          bottom: 0,
                                                          child: SizedBox(
                                                            height: 3,
                                                            child: Align(
                                                              alignment: Alignment
                                                                  .centerLeft,
                                                              child: FractionallySizedBox(
                                                                widthFactor:
                                                                    (val /
                                                                            100.0)
                                                                        .clamp(
                                                                          0.0,
                                                                          1.0,
                                                                        ),
                                                                child:
                                                                    ColoredBox(
                                                                      color:
                                                                          lamp,
                                                                    ),
                                                              ),
                                                            ),
                                                          ),
                                                        ),
                                                      ],
                                                    ),
                                                  ),
                                                ),
                                              ),
                                            if (wins > 0)
                                              Container(
                                                height: 36,
                                                padding:
                                                    const EdgeInsets.symmetric(
                                                      horizontal: 13,
                                                    ),
                                                decoration: BoxDecoration(
                                                  color: VeyloColors.amber,
                                                  borderRadius:
                                                      BorderRadius.circular(18),
                                                ),
                                                child: Row(
                                                  mainAxisSize:
                                                      MainAxisSize.min,
                                                  children: [
                                                    const VeyloIcon(
                                                      'Trophy',
                                                      size: 17,
                                                      color: Color(0xFF000000),
                                                    ),
                                                    const SizedBox(width: 6),
                                                    Text(
                                                      '$wins',
                                                      style: VeyloText.ui(
                                                        15,
                                                        weight: 800,
                                                        color: const Color(
                                                          0xFF000000,
                                                        ),
                                                        tabular: true,
                                                      ),
                                                    ),
                                                  ],
                                                ),
                                              ),
                                          ],
                                        ),
                                      ),
                                      Row(
                                        mainAxisSize: MainAxisSize.min,
                                        children: [
                                          LampSparkBurst(
                                            trigger: _saveSpark,
                                            lamp: lamp,
                                            child: VeyloOrb(
                                              icon: 'Bookmark',
                                              size: 44,
                                              active: _saved,
                                              tooltip: _saved
                                                  ? 'Saved to Library'
                                                  : 'Save to Library',
                                              onTap: () async {
                                                final next = !_saved;
                                                setState(() {
                                                  _saved = next;
                                                  if (next) _saveSpark++;
                                                });
                                                await app.bridge.setSaved(
                                                  m,
                                                  _saved,
                                                );
                                                app.bumpPicksDirty();
                                              },
                                            ),
                                          ),
                                          const SizedBox(width: 8),
                                          LampSparkBurst(
                                            trigger: _likeSpark,
                                            lamp: lamp,
                                            child: VeyloOrb(
                                              icon: 'ThumbUp',
                                              size: 44,
                                              active: _liked,
                                              tooltip: _liked
                                                  ? 'Liked: tap to undo'
                                                  : 'Like',
                                              onTap: () {
                                                final next = !_liked;
                                                setState(() {
                                                  _liked = next;
                                                  if (next) _likeSpark++;
                                                });
                                                unawaited(
                                                  widget.onRate(
                                                    m,
                                                    next ? 1 : 0,
                                                  ),
                                                );
                                              },
                                            ),
                                          ),
                                          const SizedBox(width: 8),
                                          VeyloOrb(
                                            icon: 'ThumbDown',
                                            size: 44,
                                            tooltip: 'Not for me: never show it again',
                                            onTap: () =>
                                                unawaited(widget.onRate(m, -1)),
                                          ),
                                        ],
                                      ),
                                    ],
                                  ),
                                ),

                                // Bottom copy & actions (.duel-copy)
                                Positioned(
                                  left: 26,
                                  right: 26,
                                  bottom: 24,
                                  child: IgnorePointer(
                                    ignoring: !_ready,
                                    child: AnimatedOpacity(
                                      opacity: _ready ? 1 : 0,
                                      duration: const Duration(
                                        milliseconds: 220,
                                      ),
                                      curve: VeyloCurves.out,
                                      child: Column(
                                        key: ValueKey(
                                          'shift.picks.copy-${widget.isLeft ? 'left' : 'right'}',
                                        ),
                                        crossAxisAlignment:
                                            CrossAxisAlignment.start,
                                        mainAxisSize: MainAxisSize.min,
                                        children: [
                                          if (why != null &&
                                              why.isNotEmpty) ...[
                                            Row(
                                              children: [
                                                const VeyloIcon(
                                                  'Sparkles',
                                                  size: 16,
                                                  color: VeyloColors.bone,
                                                  filled: true,
                                                ),
                                                const SizedBox(width: 7),
                                                Expanded(
                                                  child: Text(
                                                    why,
                                                    maxLines: 1,
                                                    overflow:
                                                        TextOverflow.ellipsis,
                                                    style: VeyloText.ui(
                                                      14.5,
                                                      weight: 600,
                                                    ),
                                                  ),
                                                ),
                                              ],
                                            ),
                                            const SizedBox(height: 10),
                                          ],
                                          // Fixed slot (two title lines or the logo):
                                          // the logo replacing the title never moves
                                          // the lines above it.
                                          SizedBox(
                                            height: 72,
                                            child: Align(
                                              alignment: Alignment.bottomLeft,
                                              child: logo != null
                                                  ? ConstrainedBox(
                                                      constraints:
                                                          const BoxConstraints(
                                                            maxHeight: 68,
                                                            maxWidth: 320,
                                                          ),
                                                      child: CachedNetworkImage(
                                                        imageUrl: logo,
                                                        fit: BoxFit.contain,
                                                        alignment: Alignment
                                                            .bottomLeft,
                                                        memCacheWidth: 640,
                                                        fadeInDuration:
                                                            const Duration(
                                                              milliseconds: 220,
                                                            ),
                                                        placeholder: (_, _) =>
                                                            _titleText(m.name),
                                                        errorWidget: (
                                                          _,
                                                          _,
                                                          _,
                                                        ) => _titleText(m.name),
                                                      ),
                                                    )
                                                  : _titleText(m.name),
                                            ),
                                          ),
                                          const SizedBox(height: 12),
                                          // Single-row facts matching CSS `.facts`; chips
                                          // past the card edge fade out instead of being cut.
                                          ShaderMask(
                                            blendMode: BlendMode.dstIn,
                                            shaderCallback: (r) =>
                                                const LinearGradient(
                                                  colors: [
                                                    Color(0xFFFFFFFF),
                                                    Color(0xFFFFFFFF),
                                                    Color(0x00FFFFFF),
                                                  ],
                                                  stops: [0.0, 0.9, 1.0],
                                                ).createShader(r),
                                            child: SingleChildScrollView(
                                              scrollDirection: Axis.horizontal,
                                              child: Row(
                                                children: [
                                                  if (imdb.isNotEmpty ||
                                                      _tomatometer != null ||
                                                      _metascore != null) ...[
                                                    ScoresPill(
                                                      imdb: imdb,
                                                      tomatometer: _tomatometer,
                                                      metascore: _metascore,
                                                    ),
                                                    const SizedBox(width: 8),
                                                  ],
                                                  if (runtime.isNotEmpty) ...[
                                                    FactPill(
                                                      child: Row(
                                                        mainAxisSize:
                                                            MainAxisSize.min,
                                                        children: [
                                                          const VeyloIcon(
                                                            'Clock',
                                                            size: 16,
                                                            color: VeyloColors
                                                                .dust,
                                                          ),
                                                          const SizedBox(
                                                            width: 6,
                                                          ),
                                                          Text(runtime),
                                                        ],
                                                      ),
                                                    ),
                                                    const SizedBox(width: 8),
                                                  ],
                                                  if (m.year.isNotEmpty) ...[
                                                    FactPill(
                                                      child: Row(
                                                        mainAxisSize:
                                                            MainAxisSize.min,
                                                        children: [
                                                          const VeyloIcon(
                                                            'Calendar',
                                                            size: 16,
                                                            color: VeyloColors
                                                                .dust,
                                                          ),
                                                          const SizedBox(
                                                            width: 6,
                                                          ),
                                                          Text(
                                                            m.year,
                                                            style:
                                                                const TextStyle(
                                                                  fontFeatures:
                                                                      VeyloText
                                                                          .tnum,
                                                                ),
                                                          ),
                                                        ],
                                                      ),
                                                    ),
                                                    const SizedBox(width: 8),
                                                  ],
                                                  if (m.genres.isNotEmpty)
                                                    FactPill(
                                                      child: Row(
                                                        mainAxisSize:
                                                            MainAxisSize.min,
                                                        children: [
                                                          const VeyloIcon(
                                                            'Tag',
                                                            size: 16,
                                                            color: VeyloColors
                                                                .dust,
                                                          ),
                                                          const SizedBox(
                                                            width: 6,
                                                          ),
                                                          Text(
                                                            m.genres
                                                                .take(2)
                                                                .join(', '),
                                                          ),
                                                        ],
                                                      ),
                                                    ),
                                                ],
                                              ),
                                            ),
                                          ),
                                          if (!widget.compact &&
                                              feels.isNotEmpty) ...[
                                            const SizedBox(height: 10),
                                            Wrap(
                                              spacing: 6,
                                              crossAxisAlignment:
                                                  WrapCrossAlignment.center,
                                              children: [
                                                Text(
                                                  'Feels',
                                                  style: VeyloText.ui(
                                                    13,
                                                    weight: 500,
                                                    color: VeyloColors.dust,
                                                  ),
                                                ),
                                                for (final f in feels.take(3))
                                                  Container(
                                                    height: 26,
                                                    padding:
                                                        const EdgeInsets.symmetric(
                                                          horizontal: 10,
                                                        ),
                                                    alignment: Alignment.center,
                                                    decoration: BoxDecoration(
                                                      color:
                                                          const Color.fromRGBO(
                                                            255,
                                                            255,
                                                            255,
                                                            0.12,
                                                          ),
                                                      borderRadius:
                                                          BorderRadius.circular(
                                                            13,
                                                          ),
                                                    ),
                                                    child: Text(
                                                      f,
                                                      style: VeyloText.ui(
                                                        13,
                                                        weight: 600,
                                                        color: VeyloColors.bone,
                                                      ),
                                                    ),
                                                  ),
                                              ],
                                            ),
                                          ],
                                          if (!widget.compact &&
                                              director != null) ...[
                                            const SizedBox(height: 8),
                                            Row(
                                              mainAxisSize: MainAxisSize.min,
                                              children: [
                                                const VeyloIcon(
                                                  'Clapper',
                                                  size: 15,
                                                  color: VeyloColors.dust,
                                                ),
                                                const SizedBox(width: 6),
                                                Flexible(
                                                  child: Text(
                                                    director,
                                                    maxLines: 1,
                                                    overflow:
                                                        TextOverflow.ellipsis,
                                                    style: VeyloText.ui(
                                                      13.5,
                                                      weight: 500,
                                                      color:
                                                          const Color.fromRGBO(
                                                            242,
                                                            239,
                                                            234,
                                                            0.78,
                                                          ),
                                                    ),
                                                  ),
                                                ),
                                              ],
                                            ),
                                          ],
                                          const SizedBox(height: 16),
                                          Wrap(
                                            spacing: 10,
                                            runSpacing: 8,
                                            children: [
                                              VeyloPill(
                                                focusNode: widget.isLeft
                                                    ? app.pageEntryNode(
                                                        VeyloTab.picks,
                                                      )
                                                    : null,
                                                label: 'Keep',
                                                icon: 'Check',
                                                accent: true,
                                                lamp: lamp,
                                                small: widget.compact,
                                                trailing:
                                                    showsKeyboardHints(
                                                          context,
                                                        ) &&
                                                        !widget.compact
                                                    ? Keycap(
                                                        arrow,
                                                        dark: true,
                                                        small: true,
                                                      )
                                                    : null,
                                                onTap: widget.onKeep,
                                              ),
                                              VeyloPill(
                                                label: m.inProgress
                                                    ? 'Resume'
                                                    : 'Play',
                                                small: widget.compact,
                                                icon: 'Play',
                                                onTap: () =>
                                                    unawaited(widget.onPlay(m)),
                                              ),
                                              if (clips.isNotEmpty)
                                                VeyloOrb(
                                                  icon: 'Clapper',
                                                  tooltip: 'Trailer',
                                                  onTap: () => app.openTheatre(
                                                    TheatreSession(
                                                      about: TheatreAbout(
                                                        title: m.name,
                                                        backdrop:
                                                            (art
                                                                    ?.backdrop
                                                                    ?.isNotEmpty ==
                                                                true)
                                                            ? art!.backdrop!
                                                            : m.backdrop,
                                                        logo: logo,
                                                        facts: [
                                                          if (m.year.isNotEmpty)
                                                            m.year,
                                                          if (runtime
                                                              .isNotEmpty)
                                                            runtime,
                                                          if (art
                                                                  ?.certificate
                                                                  ?.isNotEmpty ==
                                                              true)
                                                            art!.certificate!,
                                                          if (m
                                                              .genres
                                                              .isNotEmpty)
                                                            m.genres
                                                                .take(2)
                                                                .join(', '),
                                                        ],
                                                        rating: imdb.isNotEmpty
                                                            ? imdb
                                                            : null,
                                                        tagline: art?.tagline,
                                                        directorRole:
                                                            director != null
                                                            ? 'Directed by'
                                                            : null,
                                                        directors:
                                                            director != null
                                                            ? [director]
                                                            : const [],
                                                        cast: (art?.cast ?? const [])
                                                            .map(
                                                              (p) =>
                                                                  p['name']
                                                                      ?.toString() ??
                                                                  '',
                                                            )
                                                            .where(
                                                              (n) =>
                                                                  n.isNotEmpty,
                                                            )
                                                            .take(4)
                                                            .toList(),
                                                      ),
                                                      clips: clips,
                                                      initialIndex: 0,
                                                    ),
                                                  ),
                                                ),
                                              VeyloOrb(
                                                icon: 'Info',
                                                tooltip: 'Details',
                                                onTap: () => app.openTitle(m),
                                              ),
                                            ],
                                          ),
                                        ],
                                      ),
                                    ),
                                  ),
                                ),

                                // Specular glass rim
                                IgnorePointer(
                                  child: AnimatedContainer(
                                    duration: const Duration(milliseconds: 200),
                                    curve: VeyloCurves.out,
                                    decoration: BoxDecoration(
                                      borderRadius: BorderRadius.circular(28),
                                      border: Border.all(
                                        color: widget.state == 1
                                            ? VeyloColors.mixLamp(
                                                lamp,
                                                VeyloColors.bone,
                                                0.7,
                                              )
                                            : (_hovered
                                                  ? VeyloColors.mixLamp(
                                                      lamp,
                                                      VeyloColors.bone,
                                                      0.55,
                                                    )
                                                  : const Color.fromRGBO(
                                                      255,
                                                      255,
                                                      255,
                                                      0.12,
                                                    )),
                                        width: (widget.state == 1 || _hovered)
                                            ? 1.5
                                            : 1,
                                      ),
                                    ),
                                  ),
                                ),
                              ],
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
                );
              },
            );
          },
        ),
      ),
    );
  }

  Widget _titleText(String name) => Text(
    name,
    maxLines: 2,
    overflow: TextOverflow.ellipsis,
    style: VeyloText.display(36, weight: 800, height: 0.98),
  );
}

class _ShortItem extends StatefulWidget {
  const _ShortItem({
    required this.entry,
    required this.onPlay,
    required this.onRemove,
  });
  final Map<String, dynamic> entry;
  final Future<void> Function(MediaItem media) onPlay;
  final VoidCallback onRemove;

  @override
  State<_ShortItem> createState() => _ShortItemState();
}

class _ShortItemState extends State<_ShortItem> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final app = AppStateScope.read(context);
    final m = MediaItem.fromJson(widget.entry['media'] as Map<String, dynamic>);
    final star = widget.entry['star'] as bool? ?? false;
    final pct = (widget.entry['pct'] as num?)?.toInt() ?? 50;

    return MouseRegion(
      cursor: SystemMouseCursors.click,
      onEnter: (_) => setState(() => _hovered = true),
      onExit: (_) => setState(() => _hovered = false),
      child: SurfaceBox(
        borderRadius: 18,
        hover: _hovered,
        padding: const EdgeInsets.fromLTRB(6, 6, 8, 6),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            GestureDetector(
              onTap: () => app.openTitle(m),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  SizedBox(
                    width: 92,
                    height: 52,
                    child: Stack(
                      fit: StackFit.expand,
                      children: [
                        ClipRRect(
                          borderRadius: BorderRadius.circular(12),
                          child: FallbackImage(
                            sources: [m.backdrop, ...m.posters],
                            cacheWidth: 220,
                          ),
                        ),
                        Positioned(
                          left: 6,
                          right: 6,
                          bottom: 3,
                          child: Container(
                            height: 4,
                            decoration: BoxDecoration(
                              color: const Color.fromRGBO(0, 0, 0, 0.55),
                              borderRadius: BorderRadius.circular(2),
                            ),
                            alignment: Alignment.centerLeft,
                            child: ValueListenableBuilder<Color>(
                              valueListenable: app.lampColorNotifier,
                              builder: (_, lamp, _) =>
                                  TweenAnimationBuilder<double>(
                                    tween: Tween(
                                      begin: 0,
                                      end: (pct / 100.0).clamp(0.0, 1.0),
                                    ),
                                    duration: const Duration(milliseconds: 450),
                                    curve: VeyloCurves.out,
                                    builder: (_, v, _) => FractionallySizedBox(
                                      widthFactor: v,
                                      child: Container(
                                        decoration: BoxDecoration(
                                          color: lamp,
                                          borderRadius: BorderRadius.circular(
                                            2,
                                          ),
                                        ),
                                      ),
                                    ),
                                  ),
                            ),
                          ),
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(width: 10),
                  ConstrainedBox(
                    constraints: const BoxConstraints(maxWidth: 130),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        if (star) ...[
                          const VeyloIcon(
                            'Star',
                            size: 14,
                            color: VeyloColors.amber,
                            filled: true,
                          ),
                          const SizedBox(width: 5),
                        ],
                        Flexible(
                          child: Text(
                            m.name,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: VeyloText.ui(14, weight: 600),
                          ),
                        ),
                      ],
                    ),
                  ),
                ],
              ),
            ),
            const SizedBox(width: 8),
            VeyloOrb(
              icon: 'Play',
              size: 36,
              iconSize: 15,
              backgroundOverride: const Color.fromRGBO(255, 255, 255, 0.09),
              onTap: () => unawaited(widget.onPlay(m)),
            ),
            const SizedBox(width: 4),
            VeyloOrb(
              icon: 'Close',
              size: 36,
              iconSize: 15,
              backgroundOverride: const Color.fromRGBO(255, 255, 255, 0.09),
              onTap: widget.onRemove,
            ),
          ],
        ),
      ),
    );
  }
}
