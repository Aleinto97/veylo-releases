import 'dart:async';
import 'dart:io' show Platform;
import 'dart:ui' show PlatformDispatcher;

import 'package:flutter/foundation.dart' show kReleaseMode;
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';
import 'package:media_kit/media_kit.dart';

import 'bridge/veylo_bridge.dart';
import 'platform/app_channel.dart';
import 'player/mpv_profile.dart';
import 'screens/home_screen.dart';
import 'screens/library_screen.dart';
import 'screens/picks_screen.dart';
import 'screens/player_screen.dart';
import 'screens/search_screen.dart';
import 'screens/settings_screen.dart';
import 'screens/theatre_screen.dart';
import 'screens/title_screen.dart';
import 'state/app_state.dart';
import 'theme/veylo_theme.dart';
import 'widgets/deep_link_modal.dart';
import 'widgets/finding_runner.dart';
import 'widgets/glass.dart';
import 'widgets/shortcuts_modal.dart';
import 'widgets/top_bar.dart';
import 'widgets/update_notice.dart';
import 'widgets/veylo_icons.dart';
import 'widgets/veylo_focus.dart';

Future<void> main(List<String> args) async {
  WidgetsFlutterBinding.ensureInitialized();
  // Known before the first frame: TV overscan must not shift Home once it is on screen.
  await AppChannel.isTv();
  if (Platform.isAndroid) {
    unawaited(SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge));
    SystemChrome.setSystemUIOverlayStyle(
      SystemUiOverlayStyle.light.copyWith(
        statusBarColor: Colors.transparent,
        systemNavigationBarColor: Colors.transparent,
        systemNavigationBarDividerColor: Colors.transparent,
        systemStatusBarContrastEnforced: false,
        systemNavigationBarContrastEnforced: false,
      ),
    );
  }
  _installErrorReporting();
  // Linux plays everything through the native Rust engine: libmpv is never loaded there.
  if (!Platform.isLinux) MediaKit.ensureInitialized(libmpv: bundledLibmpv());
  runApp(VeyloApp(args: args));
}

/// Every uncaught Flutter/Dart error goes to the Rust bridge, which redacts it, keeps it in the
/// diagnostic report, and sends it to Sentry only when Opt-in diagnostics is on.
void _installErrorReporting() {
  final bridge = VeyloBridge.instance;
  final previous = FlutterError.onError;
  FlutterError.onError = (details) {
    previous?.call(details);
    // Network image misses (dead poster/logo URLs) are expected and handled by fallbacks.
    if (details.library == 'image resource service') return;
    unawaited(
      bridge.reportError(
        'flutter:${details.library ?? 'framework'}',
        details.exceptionAsString(),
        details.stack,
      ),
    );
  };
  PlatformDispatcher.instance.onError = (error, stack) {
    unawaited(bridge.reportError('dart:uncaught', error, stack, fatal: true));
    return true;
  };
  // A part of a screen that fails to build is already reported above; in release it leaves a
  // quiet gap instead of Flutter's flat grey slab over the dark UI. Debug keeps the red details.
  if (kReleaseMode) {
    ErrorWidget.builder = (_) => const SizedBox.shrink();
  }
}

class VeyloApp extends StatefulWidget {
  /// [args]: the command line on desktop; its first entry may be a `stremio://` / `veylo://` link.
  const VeyloApp({super.key, this.args = const []});
  final List<String> args;

  @override
  State<VeyloApp> createState() => _VeyloAppState();
}

class _VeyloAppState extends State<VeyloApp> {
  final AppState _state = AppState();
  FocusHighlightStrategy? _previousHighlightStrategy;

  @override
  void initState() {
    super.initState();
    AppChannel.attach(_state);
    unawaited(
      _state.bootstrap().then<void>((_) async {
        if (!mounted) return;
        if (_state.isTv) {
          final focus = FocusManager.instance;
          _previousHighlightStrategy = focus.highlightStrategy;
          focus.highlightStrategy = FocusHighlightStrategy.alwaysTraditional;
        }
        await _openLaunchLink();
      }),
    );
  }

  /// A link the app was started with: the first command-line argument (desktop) or the launching
  /// intent / URL event (Android, macOS). It only opens the confirmation dialog.
  Future<void> _openLaunchLink() async {
    final raw = widget.args.isNotEmpty
        ? widget.args.first
        : await AppChannel.initialLink();
    if (raw != null && raw.isNotEmpty) await _state.openDeepLink(raw);
  }

  @override
  void dispose() {
    if (_previousHighlightStrategy case final previous?) {
      FocusManager.instance.highlightStrategy = previous;
    }
    _state.dispose();
    super.dispose();
  }

  ThemeData _buildTheme() {
    return ThemeData(
      brightness: Brightness.dark,
      fontFamily: VeyloText.uiFont,
      scaffoldBackgroundColor: Colors.transparent,
      canvasColor: Colors.transparent,
      splashFactory: NoSplash.splashFactory,
      splashColor: Colors.transparent,
      highlightColor: Colors.transparent,
      hoverColor: Colors.transparent,
      focusColor: Colors.transparent,
      colorScheme: const ColorScheme.dark(
        surface: VeyloColors.screen,
        primary: VeyloColors.bone,
        onPrimary: Color(0xFF000000),
        onSurface: VeyloColors.bone,
      ),
      tooltipTheme: TooltipThemeData(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
        decoration: BoxDecoration(
          color: const Color.fromRGBO(16, 17, 22, 0.94),
          borderRadius: BorderRadius.circular(10),
          border: Border.all(color: VeyloColors.edge),
          boxShadow: const [
            BoxShadow(
              color: Color.fromRGBO(0, 0, 0, 0.5),
              blurRadius: 14,
              offset: Offset(0, 4),
            ),
          ],
        ),
        textStyle: VeyloText.ui(12.5, weight: 600, color: VeyloColors.bone),
      ),
      textSelectionTheme: const TextSelectionThemeData(
        cursorColor: VeyloColors.bone,
        selectionColor: Color.fromRGBO(242, 239, 234, 0.24),
        selectionHandleColor: VeyloColors.bone,
      ),
      scrollbarTheme: ScrollbarThemeData(
        thickness: const WidgetStatePropertyAll(5),
        radius: const Radius.circular(3),
        thumbColor: WidgetStateProperty.resolveWith((states) {
          if (states.contains(WidgetState.hovered) ||
              states.contains(WidgetState.dragged)) {
            return const Color.fromRGBO(242, 239, 234, 0.34);
          }
          return const Color.fromRGBO(242, 239, 234, 0.14);
        }),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    return AppStateScope(
      state: _state,
      child: MaterialApp(
        title: 'Veylo',
        debugShowCheckedModeBanner: false,
        theme: _buildTheme(),
        home: const Scaffold(
          backgroundColor: Colors.transparent,
          body: _VeyloShell(),
        ),
      ),
    );
  }
}

class _VeyloShell extends StatelessWidget {
  const _VeyloShell();

  bool _canLeaveHome(AppState app, {required bool updateVisible}) =>
      !app.isTv &&
      app.tab == VeyloTab.home &&
      app.openedTitle == null &&
      app.activePlayer == null &&
      app.activeTheatre == null &&
      app.pendingPlayerTitle == null &&
      app.deepLinkUrl == null &&
      !app.shortcutsOpen &&
      !app.searchOpen &&
      !updateVisible;

  /// TV remote on the tab pages: Up never dead-ends (with nothing above, it reaches the tabs) and
  /// Down from the tabs lands on the page's entry control (Home's Play, Picks' Keep) instead of
  /// whatever happens to sit nearest. Title pages, overlays, dialogs and playback keep their own
  /// keys.
  KeyEventResult? _tvRemote(AppState app, LogicalKeyboardKey key) {
    if (app.activePlayer != null ||
        app.activeTheatre != null ||
        app.openedTitle != null ||
        app.searchOpen ||
        app.shortcutsOpen ||
        app.deepLinkUrl != null ||
        app.pendingPlayerTitle != null) {
      return null;
    }
    final focus = FocusManager.instance.primaryFocus;
    if (focus == null ||
        focus.context?.findAncestorWidgetOfExactType<VeyloModalFocus>() !=
            null) {
      return null;
    }
    if (key == LogicalKeyboardKey.arrowUp && !app.dockFocused) {
      if (!focus.focusInDirection(TraversalDirection.up)) app.focusDock();
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.arrowDown && app.dockFocused) {
      if (!app.focusPageEntry()) {
        focus.focusInDirection(TraversalDirection.down);
      }
      return KeyEventResult.handled;
    }
    return null;
  }

  bool _back(AppState app, {required bool updateVisible}) {
    if (app.deepLinkUrl != null) {
      app.closeDeepLink();
    } else if (app.shortcutsOpen) {
      app.setShortcutsOpen(false);
    } else if (app.searchOpen) {
      app.closeSearch();
    } else if (app.pendingPlayerTitle != null) {
      app.cancelPendingPlay();
    } else if (app.activePlayer != null) {
      final back = app.onPlayerBack;
      if (back != null) {
        back();
      } else {
        unawaited(app.closePlayer());
      }
    } else if (app.activeTheatre != null) {
      (app.onTheatreBack ?? app.closeTheatre)();
    } else if (VeyloModalFocus.dismissFocused()) {
      return true;
    } else if (updateVisible) {
      AppUpdater.instance.later();
    } else if (app.openedTitle != null) {
      app.closeTitle();
    } else if (app.isTv && !app.dockFocused && app.focusDock()) {
      // TV remote: the first Back goes up to the tabs, wherever the page was.
    } else if (app.tab != VeyloTab.home) {
      app.setTab(VeyloTab.home);
      if (app.isTv) {
        WidgetsBinding.instance.addPostFrameCallback((_) => app.focusDock());
      }
    } else {
      if (app.isTv) unawaited(SystemNavigator.pop());
      return app.isTv;
    }
    return true;
  }

  @override
  Widget build(BuildContext context) {
    final app = AppStateScope.of(context);
    final updater = AppUpdater.instance;
    if (app.initialized) unawaited(updater.checkOnce());
    return ListenableBuilder(
      listenable: Listenable.merge([app.pipNotifier, updater.state]),
      builder: (context, _) {
        final inPip = app.pipNotifier.value;
        final update = updater.state.value;
        final updateVisible =
            update != null &&
            update.step != UpdateStep.later &&
            !inPip &&
            app.activePlayer == null &&
            app.activeTheatre == null &&
            app.pendingPlayerTitle == null &&
            !app.searchOpen &&
            !app.shortcutsOpen &&
            app.deepLinkUrl == null;
        final media = MediaQuery.of(context);
        final overscan = app.isTv ? media.size.height * 0.03 : 0.0;
        final insets =
            media.viewPadding + EdgeInsets.symmetric(vertical: overscan);
        return PopScope(
          // TV: Back walks tabs -> Home -> leave in _back, so the route never pops by itself.
          canPop: !app.isTv && _canLeaveHome(app, updateVisible: updateVisible),
          onPopInvokedWithResult: (didPop, _) {
            if (!didPop) _back(app, updateVisible: updateVisible);
          },
          child: MediaQuery(
            data: media.copyWith(
              viewPadding: insets,
              padding: media.padding + EdgeInsets.symmetric(vertical: overscan),
            ),
            child: Builder(
              builder: (context) => _buildShell(
                context,
                app,
                inPip: inPip,
                updateVisible: updateVisible,
              ),
            ),
          ),
        );
      },
    );
  }

  Widget _buildShell(
    BuildContext context,
    AppState app, {
    required bool inPip,
    required bool updateVisible,
  }) {
    if (app.initError != null) {
      return ColoredBox(
        color: VeyloColors.screen,
        child: Center(
          child: GlassBox(
            borderRadius: 24,
            strong: true,
            padding: const EdgeInsets.all(28),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                const VeyloIcon('Alert', size: 32, color: VeyloColors.amber),
                const SizedBox(height: 12),
                const Text(
                  'Failed to start Veylo backend',
                  style: VeyloText.section,
                ),
                const SizedBox(height: 6),
                Text(app.initError!, style: VeyloText.credit),
              ],
            ),
          ),
        ),
      );
    }

    final Key pageKey = ValueKey('tab-${app.tab.name}');
    final Widget pageChild = switch (app.tab) {
      VeyloTab.home => HomeScreen(key: pageKey),
      VeyloTab.picks => PicksScreen(key: pageKey),
      VeyloTab.library => LibraryScreen(key: pageKey),
      VeyloTab.settings => SettingsScreen(key: pageKey),
    };
    final Widget activePage = AnimatedSwitcher(
      duration: const Duration(milliseconds: 260),
      reverseDuration: const Duration(milliseconds: 200),
      switchInCurve: VeyloCurves.out,
      switchOutCurve: Curves.easeIn,
      transitionBuilder: (child, anim) {
        if (child.key == const ValueKey('tab-home')) {
          // Keep Home and title pages stationary for the entire transition.
          return FadeTransition(opacity: anim, child: child);
        }
        final isEntering = child.key == pageKey;
        final sign = (isEntering ? 1.0 : -1.0) * app.tabDirection.toDouble();
        return FadeTransition(
          opacity: anim,
          child: AnimatedBuilder(
            animation: anim,
            child: child,
            builder: (_, c) => Transform.translate(
              offset: Offset((1.0 - anim.value) * 16.0 * sign, 0),
              child: c,
            ),
          ),
        );
      },
      layoutBuilder: (current, previous) => Stack(
        fit: StackFit.expand,
        children: [
          for (final page in previous) ExcludeFocus(child: page),
          ?current,
        ],
      ),
      child: VeyloTraversal(key: pageKey, child: pageChild),
    );

    return Focus(
      skipTraversal: true,
      autofocus: true,
      onKeyEvent: (node, event) {
        if (app.isTv && (event is KeyDownEvent || event is KeyRepeatEvent)) {
          final handled = _tvRemote(app, event.logicalKey);
          if (handled != null) return handled;
        }
        if (event is! KeyDownEvent) return KeyEventResult.ignored;
        final ctrl =
            HardwareKeyboard.instance.isControlPressed ||
            HardwareKeyboard.instance.isMetaPressed;
        final k = event.logicalKey;

        if (k == LogicalKeyboardKey.escape) {
          return _back(app, updateVisible: updateVisible)
              ? KeyEventResult.handled
              : KeyEventResult.ignored;
        }
        if (app.shortcutsOpen && event.character == '?') {
          app.setShortcutsOpen(false);
          return KeyEventResult.handled;
        }
        if (app.deepLinkUrl != null ||
            app.shortcutsOpen ||
            app.activePlayer != null ||
            app.activeTheatre != null ||
            app.pendingPlayerTitle != null) {
          return KeyEventResult.ignored;
        }
        if (ctrl && k == LogicalKeyboardKey.keyK) {
          app.openSearch();
          return KeyEventResult.handled;
        }
        if (ctrl && k == LogicalKeyboardKey.digit1) {
          app.closeSearch();
          app.setTab(VeyloTab.home);
          return KeyEventResult.handled;
        }
        if (ctrl && k == LogicalKeyboardKey.digit2) {
          app.closeSearch();
          app.setTab(VeyloTab.picks);
          return KeyEventResult.handled;
        }
        if (ctrl && k == LogicalKeyboardKey.digit3) {
          app.closeSearch();
          app.setTab(VeyloTab.library);
          return KeyEventResult.handled;
        }
        if (ctrl && k == LogicalKeyboardKey.digit4) {
          app.closeSearch();
          app.setTab(VeyloTab.settings);
          return KeyEventResult.handled;
        }

        final focusCtx = FocusManager.instance.primaryFocus?.context;
        final editingText =
            focusCtx != null &&
            (focusCtx.widget is EditableText ||
                focusCtx.findAncestorWidgetOfExactType<EditableText>() != null);
        if (!editingText && !app.searchOpen && event.character == '?') {
          app.setShortcutsOpen(true);
          return KeyEventResult.handled;
        }
        if (!editingText && !app.searchOpen && event.character == '/') {
          app.openSearch();
          return KeyEventResult.handled;
        }
        return KeyEventResult.ignored;
      },
      child: DefaultTextStyle(
        style: VeyloText.body,
        child: Stack(
          fit: StackFit.expand,
          children: [
            // Retain the page and its focus history under titles and playback.
            Offstage(
              offstage: app.activePlayer != null || app.activeTheatre != null,
              child: TickerMode(
                enabled: app.activePlayer == null && app.activeTheatre == null,
                child: FocusScope(
                  descendantsAreTraversable:
                      app.activePlayer == null && app.activeTheatre == null,
                  child: ColoredBox(
                    color: VeyloColors.screen,
                    child: Column(
                      children: [
                        Expanded(
                          child: Stack(
                            fit: StackFit.expand,
                            children: [
                              Offstage(
                                offstage:
                                    app.isTv &&
                                    app.tab == VeyloTab.home &&
                                    app.openedTitle == null,
                                child: const AmbientBackground(),
                              ),
                              Offstage(
                                offstage: app.openedTitle != null,
                                child: TickerMode(
                                  enabled: app.openedTitle == null,
                                  child: VeyloPageScope(
                                    traversable: app.openedTitle == null,
                                    child: activePage,
                                  ),
                                ),
                              ),
                              AnimatedSwitcher(
                                duration: const Duration(milliseconds: 220),
                                layoutBuilder: (current, previous) => Stack(
                                  fit: StackFit.expand,
                                  children: [
                                    for (final page in previous)
                                      ExcludeFocus(child: page),
                                    ?current,
                                  ],
                                ),
                                child: app.openedTitle == null
                                    ? const SizedBox.shrink()
                                    : VeyloPageScope(
                                        key: ValueKey(
                                          'title-${app.openedTitle!.key}',
                                        ),
                                        autofocus: true,
                                        child: VeyloTraversal(
                                          child: TitleScreen(
                                            media: app.openedTitle!,
                                          ),
                                        ),
                                      ),
                              ),
                              const Positioned(
                                top: 0,
                                left: 0,
                                right: 0,
                                child: VeyloTopBarHost(),
                              ),
                              if (!inPip && updateVisible)
                                ValueListenableBuilder<ToastState?>(
                                  valueListenable: app.toastNotifier,
                                  builder: (context, toast, _) => toast == null
                                      ? const Positioned(
                                          left: 0,
                                          top: 0,
                                          child: SizedBox.shrink(),
                                        )
                                      : _buildToast(context, app, toast),
                                ),
                            ],
                          ),
                        ),
                        if (updateVisible)
                          UpdateNotice(state: AppUpdater.instance.state.value!),
                      ],
                    ),
                  ),
                ),
              ),
            ),
            if (app.activeTheatre != null)
              FocusScope(
                autofocus: true,
                child: VeyloTraversal(
                  child: TheatreScreen(
                    key: ValueKey(app.activeTheatre),
                    session: app.activeTheatre!,
                  ),
                ),
              ),
            if (app.activePlayer != null)
              FocusScope(
                autofocus: true,
                child: VeyloTraversal(
                  child: BackdropGroup(
                    child: PlayerScreen(
                      key: ObjectKey(app.activePlayer),
                      session: app.activePlayer!,
                    ),
                  ),
                ),
              ),
            if (!inPip && app.pendingPlayerTitle != null)
              _PendingOverlay(
                title: app.pendingPlayerTitle!,
                media: app.pendingPlayerMedia,
                onCancel: app.cancelPendingPlay,
              ),
            if (app.searchOpen &&
                app.activeTheatre == null &&
                app.activePlayer == null)
              BackdropGroup(child: const Stack(children: [SearchOverlay()])),
            if (app.shortcutsOpen &&
                app.activeTheatre == null &&
                app.activePlayer == null)
              SafeArea(
                maintainBottomViewPadding: true,
                child: BackdropGroup(
                  child: const Stack(children: [ShortcutsModal()]),
                ),
              ),
            if (app.deepLinkUrl != null)
              SafeArea(
                maintainBottomViewPadding: true,
                child: BackdropGroup(
                  child: Stack(
                    children: [
                      DeepLinkInstallModal(
                        key: ObjectKey(app.deepLinkIdentity),
                        url: app.deepLinkUrl!,
                        host: app.deepLinkHost,
                      ),
                    ],
                  ),
                ),
              ),
            if (!inPip && !updateVisible)
              ValueListenableBuilder<ToastState?>(
                valueListenable: app.toastNotifier,
                builder: (context, toast, _) => toast == null
                    ? const Positioned(
                        left: 0,
                        top: 0,
                        child: SizedBox.shrink(),
                      )
                    : _buildToast(context, app, toast),
              ),
          ],
        ),
      ),
    );
  }

  Widget _buildToast(BuildContext context, AppState app, ToastState toast) {
    final insets = MediaQuery.viewPaddingOf(context);
    return Positioned(
      left: 16 + insets.left,
      right: 16 + insets.right,
      bottom: 24 + insets.bottom,
      child: Center(
        child: BackdropGroup(
          child: GlassBox(
            borderRadius: 28,
            strong: true,
            padding: const EdgeInsets.fromLTRB(18, 6, 8, 6),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                VeyloIcon(
                  toast.isError ? 'Alert' : 'Sparkles',
                  size: 19,
                  color: toast.isError ? VeyloColors.amber : app.lampColor,
                  filled: !toast.isError,
                ),
                const SizedBox(width: 12),
                Flexible(
                  child: Text(
                    toast.message,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: VeyloText.ui(15, weight: 600),
                  ),
                ),
                const SizedBox(width: 8),
                VeyloOrb(
                  icon: 'Close',
                  size: 36,
                  glass: false,
                  onTap: app.dismissToast,
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

class _PendingOverlay extends StatefulWidget {
  const _PendingOverlay({
    required this.title,
    this.media,
    required this.onCancel,
  });
  final String title;
  final MediaItem? media;
  final VoidCallback onCancel;

  @override
  State<_PendingOverlay> createState() => _PendingOverlayState();
}

class _PendingOverlayState extends State<_PendingOverlay>
    with SingleTickerProviderStateMixin {
  late final AnimationController _breathe = AnimationController(
    vsync: this,
    duration: const Duration(milliseconds: 3200),
  )..repeat(reverse: true);

  @override
  void dispose() {
    _breathe.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final app = AppStateScope.read(context);
    final insets = MediaQuery.viewPaddingOf(context);
    return Positioned.fill(
      child: VeyloModalFocus(
        child: ValueListenableBuilder<Color>(
          valueListenable: app.lampColorNotifier,
          builder: (_, lamp, _) => ColoredBox(
            color: const Color(0xFF050506),
            child: Stack(
              fit: StackFit.expand,
              children: [
                FadeTransition(
                  opacity: Tween<double>(begin: 0.55, end: 1.0).animate(
                    CurvedAnimation(parent: _breathe, curve: Curves.easeInOut),
                  ),
                  child: DecoratedBox(
                    decoration: BoxDecoration(
                      gradient: RadialGradient(
                        center: const Alignment(0, -0.1),
                        radius: 0.75,
                        colors: [
                          lamp.withValues(alpha: 0.20),
                          const Color(0x00000000),
                        ],
                      ),
                    ),
                  ),
                ),
                Positioned(
                  top: 20 + insets.top,
                  left: 20 + insets.left,
                  right: 20 + insets.right,
                  child: Row(
                    children: [
                      VeyloOrb(
                        icon: 'ArrowLeft',
                        glass: false,
                        onTap: widget.onCancel,
                      ),
                      const SizedBox(width: 10),
                      Flexible(
                        child: Text(
                          widget.title,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: VeyloText.display(22, weight: 700),
                        ),
                      ),
                    ],
                  ),
                ),
                Center(
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      FindingRunner(
                        lamp: lamp,
                        genres: widget.media?.genres ?? const [],
                        mediaKind: widget.media?.kind ?? 'movie',
                        title: widget.title,
                      ),
                      const SizedBox(height: 20),
                      VeyloPill(
                        label: 'Cancel',
                        icon: 'Close',
                        small: true,
                        autofocus: true,
                        onTap: widget.onCancel,
                      ),
                    ],
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
