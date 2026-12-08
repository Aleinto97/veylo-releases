import 'package:flutter/foundation.dart'
    show TargetPlatform, defaultTargetPlatform;
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import '../state/app_state.dart';
import '../theme/veylo_theme.dart';

/// The same activation and keyboard highlight for glass and custom controls.
class VeyloFocus extends StatefulWidget {
  const VeyloFocus({
    super.key,
    required this.onActivate,
    required this.child,
    this.autofocus = false,
    this.radius = 18,
    this.focusNode,
    this.onHighlight,
    this.onPlay,
  });

  final VoidCallback? onActivate;

  /// What the remote's Play (or Play/Pause) key does here: a poster plays its title directly.
  final VoidCallback? onPlay;
  final Widget child;
  final bool autofocus;
  final double radius;
  final FocusNode? focusNode;
  final ValueChanged<bool>? onHighlight;

  @override
  State<VeyloFocus> createState() => _VeyloFocusState();
}

class _VeyloFocusState extends State<VeyloFocus> {
  bool _highlight = false;

  @override
  Widget build(BuildContext context) {
    return FocusableActionDetector(
      enabled: widget.onActivate != null,
      autofocus: widget.autofocus,
      focusNode: widget.focusNode,
      shortcuts: {
        const SingleActivator(LogicalKeyboardKey.select):
            const ActivateIntent(),
        const SingleActivator(LogicalKeyboardKey.enter): const ActivateIntent(),
        const SingleActivator(LogicalKeyboardKey.numpadEnter):
            const ActivateIntent(),
        const SingleActivator(LogicalKeyboardKey.gameButtonA):
            const ActivateIntent(),
        const SingleActivator(LogicalKeyboardKey.space): const ActivateIntent(),
        if (widget.onPlay != null) ...{
          const SingleActivator(LogicalKeyboardKey.mediaPlay):
              const _PlayIntent(),
          const SingleActivator(LogicalKeyboardKey.mediaPlayPause):
              const _PlayIntent(),
        },
      },
      actions: {
        ActivateIntent: CallbackAction<ActivateIntent>(
          onInvoke: (_) => widget.onActivate?.call(),
        ),
        _PlayIntent: CallbackAction<_PlayIntent>(
          onInvoke: (_) => widget.onPlay?.call(),
        ),
      },
      onShowFocusHighlight: (show) {
        if (!mounted) return;
        setState(() => _highlight = show);
        widget.onHighlight?.call(show);
      },
      child: AnimatedScale(
        scale: _highlight && widget.onActivate != null ? 1.035 : 1,
        duration: const Duration(milliseconds: 140),
        child: DecoratedBox(
          position: DecorationPosition.foreground,
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(widget.radius),
            border: _highlight && widget.onActivate != null
                ? Border.all(color: VeyloColors.bone, width: 2)
                : null,
          ),
          child: widget.child,
        ),
      ),
    );
  }
}

class _PlayIntent extends Intent {
  const _PlayIntent();
}

/// Spatial navigation, with visibility in both the page and any nested shelf.
class VeyloTraversal extends StatefulWidget {
  const VeyloTraversal({super.key, required this.child});
  final Widget child;

  @override
  State<VeyloTraversal> createState() => _VeyloTraversalState();
}

class _VeyloTraversalState extends State<VeyloTraversal> {
  final _policy = ReadingOrderTraversalPolicy(
    requestFocusCallback:
        (node, {alignmentPolicy, alignment, duration, curve}) {
          node.requestFocus();
          if (node.context case final context?) {
            _reveal(
              context,
              alignmentPolicy:
                  alignmentPolicy ?? ScrollPositionAlignmentPolicy.explicit,
              alignment: alignment ?? 0.5,
            );
          }
        },
  );

  /// Scrolls every scrollable around [context] to show it, like [Scrollable.ensureVisible], but
  /// leaves alone any scrollable a [VeyloOwnScroll] says its page moves itself: two animations
  /// on one list (ours and the page's) fight and the list visibly jitters.
  static void _reveal(
    BuildContext context, {
    required ScrollPositionAlignmentPolicy alignmentPolicy,
    required double alignment,
  }) {
    const duration = Duration(milliseconds: 160);
    const curve = Curves.easeOut;
    var owned = false;
    for (
      var s = Scrollable.maybeOf(context);
      s != null;
      s = Scrollable.maybeOf(s.context)
    ) {
      if (VeyloOwnScroll._owns(s)) {
        owned = true;
        break;
      }
    }
    if (!owned) {
      Scrollable.ensureVisible(
        context,
        alignmentPolicy: alignmentPolicy,
        alignment: alignment,
        duration: duration,
        curve: curve,
      );
      return;
    }
    final target = context.findRenderObject();
    if (target == null || !target.attached) return;
    for (
      var s = Scrollable.maybeOf(context);
      s != null;
      s = Scrollable.maybeOf(s.context)
    ) {
      if (VeyloOwnScroll._owns(s)) continue;
      s.position.ensureVisible(
        target,
        alignment: alignment,
        alignmentPolicy: alignmentPolicy,
        duration: duration,
        curve: curve,
      );
    }
  }

  @override
  Widget build(BuildContext context) =>
      FocusTraversalGroup(policy: _policy, child: widget.child);
}

/// Marks the list driven by [controller] as scrolled by its page itself (TV Home puts the
/// focused shelf at a fixed place), so focus traversal doesn't also animate it. Scrollables
/// inside it (a shelf's own row) are still revealed as focus moves along them.
class VeyloOwnScroll extends InheritedWidget {
  const VeyloOwnScroll({
    super.key,
    required this.controller,
    required super.child,
  });

  final ScrollController controller;

  static bool _owns(ScrollableState scrollable) {
    final marker = scrollable.context
        .getInheritedWidgetOfExactType<VeyloOwnScroll>();
    return marker != null &&
        marker.controller.hasClients &&
        marker.controller.positions.contains(scrollable.position);
  }

  @override
  bool updateShouldNotify(VeyloOwnScroll oldWidget) => false;
}

/// Page scopes remember their last control and can reach the dock at an edge.
class VeyloPageScope extends StatefulWidget {
  const VeyloPageScope({
    super.key,
    this.autofocus = false,
    this.traversable = true,
    required this.child,
  });

  final bool autofocus;
  final bool traversable;
  final Widget child;

  @override
  State<VeyloPageScope> createState() => _VeyloPageScopeState();
}

class _VeyloPageScopeState extends State<VeyloPageScope> {
  final _scope = FocusScopeNode(
    skipTraversal: true,
    traversalEdgeBehavior: TraversalEdgeBehavior.parentScope,
    directionalTraversalEdgeBehavior: TraversalEdgeBehavior.parentScope,
  );

  @override
  void dispose() {
    _scope.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => FocusScope(
    node: _scope,
    skipTraversal: true,
    autofocus: widget.autofocus,
    descendantsAreTraversable: widget.traversable,
    child: widget.child,
  );
}

/// A modal owns directional and tab traversal until it closes.
class VeyloModalFocus extends StatelessWidget {
  const VeyloModalFocus({super.key, required this.child, this.onBack});

  final Widget child;
  final VoidCallback? onBack;

  static bool dismissFocused() {
    final modal = FocusManager.instance.primaryFocus?.context
        ?.findAncestorWidgetOfExactType<VeyloModalFocus>();
    final dismiss = modal?.onBack;
    if (dismiss == null) return false;
    dismiss();
    return true;
  }

  @override
  Widget build(BuildContext context) => FocusScope(
    autofocus: true,
    skipTraversal: true,
    child: VeyloTraversal(child: child),
  );
}

bool showsKeyboardHints(BuildContext context) {
  final app = AppStateScope.of(context);
  return !app.isTv &&
      defaultTargetPlatform != TargetPlatform.android &&
      defaultTargetPlatform != TargetPlatform.iOS;
}

/// On TV a text field starts typing (and raises the on-screen keyboard) only after OK, so moving
/// through a page with the remote never pops the keyboard up on the way past. Elsewhere, and once
/// OK was pressed until focus leaves, [builder] gets `readOnly: false`.
class TvTextGate extends StatefulWidget {
  const TvTextGate({super.key, required this.focusNode, required this.builder});

  final FocusNode focusNode;
  final Widget Function(BuildContext context, bool readOnly) builder;

  @override
  State<TvTextGate> createState() => _TvTextGateState();
}

class _TvTextGateState extends State<TvTextGate> {
  bool _typing = false;

  @override
  void initState() {
    super.initState();
    widget.focusNode.addListener(_onFocus);
  }

  @override
  void didUpdateWidget(covariant TvTextGate oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.focusNode != widget.focusNode) {
      oldWidget.focusNode.removeListener(_onFocus);
      widget.focusNode.addListener(_onFocus);
    }
  }

  @override
  void dispose() {
    widget.focusNode.removeListener(_onFocus);
    super.dispose();
  }

  void _onFocus() {
    if (!widget.focusNode.hasFocus && _typing && mounted) {
      setState(() => _typing = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    if (!AppStateScope.of(context).isTv) return widget.builder(context, false);
    return Focus(
      canRequestFocus: false,
      skipTraversal: true,
      onKeyEvent: (node, event) {
        final key = event.logicalKey;
        if (_typing ||
            event is! KeyDownEvent ||
            (key != LogicalKeyboardKey.select &&
                key != LogicalKeyboardKey.enter &&
                key != LogicalKeyboardKey.numpadEnter)) {
          return KeyEventResult.ignored;
        }
        setState(() => _typing = true);
        // The field is editable from this frame on: ask it for the keyboard (that opens the text
        // input connection a read-only field never had; a bare TextInput.show does nothing).
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (!mounted || !widget.focusNode.hasFocus) return;
          widget.focusNode.context
              ?.findAncestorStateOfType<EditableTextState>()
              ?.requestKeyboard();
        });
        return KeyEventResult.handled;
      },
      child: widget.builder(context, !_typing),
    );
  }
}
