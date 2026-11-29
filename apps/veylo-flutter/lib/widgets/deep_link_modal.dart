import 'dart:async';
import 'dart:ui';

import 'package:flutter/widgets.dart';

import '../state/app_state.dart';
import '../theme/veylo_theme.dart';
import 'glass.dart';
import 'veylo_icons.dart';
import 'veylo_focus.dart';

/// "Install add-on?" confirmation for a `stremio://` / `veylo://` link opened from outside the app.
/// Shows only the host and never fetches the link until the user presses "Inspect add-on".
class DeepLinkInstallModal extends StatefulWidget {
  const DeepLinkInstallModal({
    super.key,
    required this.url,
    required this.host,
  });

  /// Normalized manifest URL (kept in memory only; never displayed or logged).
  final String url;

  /// Host of [url]: the only part of the link shown before the user inspects it.
  final String host;

  @override
  State<DeepLinkInstallModal> createState() => _DeepLinkInstallModalState();
}

class _DeepLinkInstallModalState extends State<DeepLinkInstallModal> {
  Map<String, dynamic>? _preview;
  String? _problem;
  bool _inspecting = false;

  Future<void> _inspect() async {
    if (_inspecting) return;
    final app = AppStateScope.read(context);
    setState(() {
      _inspecting = true;
      _preview = null;
      _problem = null;
    });
    try {
      final res = await app.bridge.addonPreview(widget.url);
      if (mounted) setState(() => _preview = res);
    } catch (e) {
      if (mounted) setState(() => _problem = _clean(e));
    } finally {
      if (mounted) setState(() => _inspecting = false);
    }
  }

  Future<void> _install(String target) async {
    final app = AppStateScope.read(context);
    if (app.installingDeepLink) return;
    setState(() {
      app.installingDeepLink = true;
      _problem = null;
    });
    try {
      await app.bridge.addonInstall(target);
      unawaited(app.loadHome(force: true));
      app.addonsRevision.value++;
      app.installingDeepLink = false;
      app.closeDeepLink();
    } catch (e) {
      app.installingDeepLink = false;
      if (mounted) {
        setState(() {
          _problem = _clean(e);
        });
      }
    }
  }

  String _clean(Object e) => e
      .toString()
      .replaceFirst(RegExp(r'^Exception: '), '')
      .replaceAll(widget.url, widget.host);

  Widget _alert(String text) => Padding(
    padding: const EdgeInsets.only(top: 12),
    child: Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        const VeyloIcon('Alert', size: 17, color: Color(0xFFFFD2C8)),
        const SizedBox(width: 8),
        Expanded(
          child: Text(
            text,
            style: VeyloText.body.copyWith(color: const Color(0xFFFFD2C8)),
          ),
        ),
      ],
    ),
  );

  @override
  Widget build(BuildContext context) {
    final app = AppStateScope.read(context);
    final installing = app.installingDeepLink;
    final preview = _preview;
    final host = preview != null
        ? (preview['host'] as String? ?? widget.host)
        : widget.host;
    final dim = VeyloText.credit;

    final List<Widget> body;
    final List<Widget> actions;
    if (preview != null) {
      final version = preview['version'] as String? ?? '';
      final offers = preview['offers'] as String? ?? '';
      final description = preview['description'] as String? ?? '';
      body = [
        Row(
          children: [
            Flexible(
              child: Text(
                preview['name'] as String? ?? '',
                style: VeyloText.bodyStrong,
              ),
            ),
            if (version.isNotEmpty) ...[
              const SizedBox(width: 8),
              Text('v$version', style: dim),
            ],
          ],
        ),
        const SizedBox(height: 4),
        Text('Host: $host${offers.isNotEmpty ? ' · $offers' : ''}', style: dim),
        if (description.isNotEmpty) ...[
          const SizedBox(height: 6),
          Text(
            description,
            style: VeyloText.body.copyWith(color: VeyloColors.synopsis),
          ),
        ],
        if (_problem != null) _alert(_problem!),
      ];
      actions = [
        VeyloPill(
          label: 'Cancel',
          small: true,
          disabled: installing,
          onTap: app.closeDeepLink,
        ),
        VeyloPill(
          key: const ValueKey('deep-link-install'),
          label: installing ? 'Installing…' : 'Install',
          autofocus: true,
          icon: 'Plus',
          accent: true,
          small: true,
          disabled: installing,
          onTap: () =>
              unawaited(_install(preview['url'] as String? ?? widget.url)),
        ),
      ];
    } else if (_problem != null) {
      body = [_alert(_problem!)];
      actions = [
        VeyloPill(
          autofocus: true,
          label: 'Close',
          small: true,
          onTap: app.closeDeepLink,
        ),
      ];
    } else if (_inspecting) {
      body = [Text('Reading add-on manifest from $host…', style: dim)];
      actions = [
        VeyloPill(
          key: const ValueKey('deep-link-reading'),
          autofocus: true,
          label: 'Cancel',
          small: true,
          onTap: app.closeDeepLink,
        ),
      ];
    } else {
      body = [
        Text('Host: $host', style: dim),
        const SizedBox(height: 6),
        Text(
          "Inspect the add-on's manifest before deciding whether to install it.",
          style: VeyloText.body.copyWith(color: VeyloColors.synopsis),
        ),
      ];
      actions = [
        VeyloPill(label: 'Cancel', small: true, onTap: app.closeDeepLink),
        VeyloPill(
          key: const ValueKey('deep-link-inspect'),
          label: 'Inspect add-on',
          autofocus: true,
          icon: 'Search',
          accent: true,
          small: true,
          onTap: () => unawaited(_inspect()),
        ),
      ];
    }

    return Positioned.fill(
      child: VeyloModalFocus(
        child: GestureDetector(
          onTap: installing ? null : app.closeDeepLink,
          child: BackdropFilter.grouped(
            filter: ImageFilter.blur(
              sigmaX: 12,
              sigmaY: 12,
              tileMode: TileMode.clamp,
            ),
            child: Container(
              key: const ValueKey('deep-link-modal'),
              color: const Color.fromRGBO(0, 0, 0, 0.62),
              alignment: Alignment.center,
              padding: const EdgeInsets.all(24),
              child: GestureDetector(
                onTap: () {},
                child: ConstrainedBox(
                  constraints: const BoxConstraints(maxWidth: 520),
                  child: GlassBox(
                    borderRadius: 28,
                    strong: true,
                    padding: const EdgeInsets.all(20),
                    child: SingleChildScrollView(
                      child: Column(
                        mainAxisSize: MainAxisSize.min,
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Row(
                            children: [
                              Container(
                                width: 34,
                                height: 34,
                                decoration: const BoxDecoration(
                                  shape: BoxShape.circle,
                                  color: Color.fromRGBO(255, 255, 255, 0.08),
                                ),
                                alignment: Alignment.center,
                                child: const VeyloIcon(
                                  'Stack',
                                  size: 18,
                                  color: VeyloColors.bone,
                                ),
                              ),
                              const SizedBox(width: 12),
                              Expanded(
                                child: Column(
                                  crossAxisAlignment: CrossAxisAlignment.start,
                                  children: [
                                    const Text(
                                      'Install add-on?',
                                      style: VeyloText.groupName,
                                    ),
                                    const SizedBox(height: 2),
                                    Text(
                                      'An external link asked Veylo to add an add-on from $host.',
                                      style: dim,
                                    ),
                                  ],
                                ),
                              ),
                            ],
                          ),
                          const SizedBox(height: 14),
                          ...body,
                          const SizedBox(height: 16),
                          Align(
                            alignment: Alignment.centerRight,
                            child: Wrap(
                              spacing: 8,
                              runSpacing: 8,
                              children: actions,
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
