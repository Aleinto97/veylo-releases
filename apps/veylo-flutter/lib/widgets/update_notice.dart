import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/foundation.dart' show kReleaseMode;
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/veylo_bridge.dart';
import '../state/app_state.dart';
import '../theme/veylo_theme.dart';
import 'glass.dart';
import 'veylo_icons.dart';
import 'veylo_focus.dart';

/// Where an offered update stands (the DX app's updater.rs `Step`).
enum UpdateStep { offer, later, working, permission, failed }

class UpdateState {
  const UpdateState(this.version, this.step, [this.error]);
  final String version;
  final UpdateStep step;
  final String? error;
  UpdateState to(UpdateStep step, [String? error]) =>
      UpdateState(version, step, error);
}

/// In-app updates from the public releases repo, as in the DX app: at launch the Rust bridge asks
/// GitHub for the latest release (public metadata only: no account, key or setting is sent); a
/// newer one with this platform's file and a verified SHA-256 is offered. Update downloads and
/// verifies it, then the desktop apps swap their files and restart, and Android hands the APK to
/// the system installer (VeyloUpdate.kt). Only release builds that were installed the way releases
/// install ask (`updater::installed`, apps/veylo-dx/src/updater/release.rs).
class AppUpdater {
  AppUpdater._();
  static final AppUpdater instance = AppUpdater._();
  static const MethodChannel _channel = MethodChannel('veylo/update');

  /// Null while there is nothing to offer. Kept here, not in the notice, so "Later" and a running
  /// download survive the player, Search or Theatre covering the notice.
  final ValueNotifier<UpdateState?> state = ValueNotifier(null);
  bool _checked = false;

  /// Once per launch, after the backend started.
  Future<void> checkOnce() async {
    if (_checked || !kReleaseMode) return;
    _checked = true;
    if (Platform.isAndroid) {
      // Android's installer can still stop after the hand-off (wrong signature, no space...).
      _channel.setMethodCallHandler((call) async {
        if (call.method == 'error') {
          final message = call.arguments is String
              ? call.arguments as String
              : "The update wasn't installed.";
          final s = state.value;
          if (s != null) state.value = s.to(UpdateStep.failed, message);
        }
        return null;
      });
    }
    try {
      final res = await VeyloBridge.instance.call('update_check');
      final version = res['version'];
      if (res['available'] == true && version is String && version.isNotEmpty) {
        state.value = UpdateState(version, UpdateStep.offer);
      }
    } catch (_) {
      // Offline or GitHub unavailable: no notice this launch.
    }
  }

  Future<void> install() async {
    final s = state.value;
    if (s == null || s.step == UpdateStep.working) return;
    state.value = s.to(UpdateStep.working);
    try {
      // Desktop: downloads, verifies, swaps the installed bundle and restarts; this app quits.
      final res = await VeyloBridge.instance.call('update_install');
      if (!Platform.isAndroid) return;
      final status = await _channel.invokeMethod<String>('install', {
        'path': res['apk'],
      });
      // Android's installer takes over the screen; the notice steps aside.
      state.value = s.to(
        status == 'permission' ? UpdateStep.permission : UpdateStep.later,
      );
    } on PlatformException catch (e) {
      state.value = s.to(
        UpdateStep.failed,
        e.message ?? "Couldn't start Android's installer.",
      );
    } on MissingPluginException {
      state.value = s.to(
        UpdateStep.failed,
        "This build can't install updates.",
      );
    } catch (e) {
      final text = e.toString().replaceFirst(RegExp(r'^Exception: '), '');
      state.value = s.to(
        UpdateStep.failed,
        text.isEmpty ? "Couldn't download the update" : text,
      );
    }
  }

  void later() {
    final s = state.value;
    if (s != null) state.value = s.to(UpdateStep.later);
  }
}

/// Update actions sit below the page so they cannot cover its last row.
class UpdateNotice extends StatelessWidget {
  const UpdateNotice({super.key, required this.state});
  final UpdateState state;

  @override
  Widget build(BuildContext context) {
    final app = AppStateScope.read(context);
    final s = state;
    final working = s.step == UpdateStep.working;
    final (warn, line, action) = switch (s.step) {
      UpdateStep.failed => (
        true,
        s.error ?? "Couldn't download the update",
        'Try again',
      ),
      UpdateStep.permission => (
        false,
        'Allow Veylo to install updates, then press Update again',
        'Update',
      ),
      UpdateStep.working => (
        false,
        'Downloading Veylo ${s.version}…',
        'Updating…',
      ),
      _ => (false, 'Veylo ${s.version} is available', 'Update'),
    };
    final insets = MediaQuery.viewPaddingOf(context);
    return Padding(
      padding: EdgeInsets.fromLTRB(
        16 + insets.left,
        6,
        16 + insets.right,
        12 + insets.bottom,
      ),
      child: Align(
        alignment: Alignment.center,
        child: VeyloModalFocus(
          child: BackdropGroup(
            child: Semantics(
              liveRegion: true,
              child: GlassBox(
                borderRadius: 28,
                strong: true,
                padding: const EdgeInsets.fromLTRB(18, 6, 8, 6),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    VeyloIcon(
                      warn ? 'Alert' : 'Refresh',
                      size: 19,
                      color: warn ? VeyloColors.amber : app.lampColor,
                    ),
                    const SizedBox(width: 12),
                    Flexible(
                      child: Text(
                        line,
                        maxLines: 3,
                        overflow: TextOverflow.ellipsis,
                        style: VeyloText.ui(15, weight: 600),
                      ),
                    ),
                    const SizedBox(width: 12),
                    VeyloPill(
                      autofocus: true,
                      label: action,
                      accent: true,
                      small: true,
                      disabled: working,
                      onTap: working ? null : AppUpdater.instance.install,
                      trailing: working
                          ? const SizedBox.square(
                              dimension: 14,
                              child: CircularProgressIndicator(
                                strokeWidth: 2,
                                semanticsLabel: 'Downloading the update',
                              ),
                            )
                          : null,
                    ),
                    if (!working) ...[
                      const SizedBox(width: 4),
                      VeyloOrb(
                        icon: 'Close',
                        size: 36,
                        glass: false,
                        tooltip: 'Later',
                        onTap: AppUpdater.instance.later,
                      ),
                    ],
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
