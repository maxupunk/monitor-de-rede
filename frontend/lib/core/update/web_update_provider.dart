import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/pwa/pwa_interop_stub.dart'
    if (dart.library.js_interop) 'package:netmonitor_app/core/pwa/pwa_interop_web.dart'
    as interop;
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/update/app_update_provider.dart';

/// Quanto o "Depois" cala o aviso. Sem temporizador: o prazo é conferido na
/// próxima vez que o stream abrir.
const Duration kWebUpdateSnooze = Duration(hours: 4);

/// A versão com que este app foi compilado (`v1.2.3 (abc1234)`, do Dockerfile).
/// Vazia num build local: vale a primeira que a central informar.
final loadedBuildVersionProvider = Provider<String>(
  (_) => const String.fromEnvironment('APP_BUILD_VERSION'),
);

/// Recarregar a página é coisa do navegador; o app Android se atualiza pelo APK
/// ([appUpdateProvider]).
class WebUpdatePlatform {
  const WebUpdatePlatform();

  bool get isSupported => kIsWeb;

  /// `false` quando a central não respondeu e a página ficou como estava.
  Future<bool> reload() => interop.reloadFreshPwa();
}

final webUpdatePlatformProvider = Provider<WebUpdatePlatform>(
  (_) => const WebUpdatePlatform(),
);

@immutable
class WebUpdateState {
  const WebUpdateState({
    this.version,
    this.snoozed = false,
    this.reloading = false,
    this.failed = false,
  });

  /// A versão da central, quando não é a deste app.
  final String? version;
  final bool snoozed;
  final bool reloading;
  final bool failed;

  bool get shouldShowBanner => version != null && !snoozed;

  /// `v1.2.3 (abc1234)` → `v1.2.3`.
  String get versionLabel => (version ?? '').split(' ').first;
}

/// Avisa que a central foi atualizada com o painel aberto.
///
/// Atualizar derruba o stream; ao reabrir, a central informa a versão dela
/// (`system:version`), que é comparada com a deste app. Nada é consultado
/// (AGENTS.md §9) e a página só recarrega quando a pessoa pede.
class WebUpdateNotifier extends Notifier<WebUpdateState> {
  String _loaded = '';
  DateTime? _snoozedAt;

  @override
  WebUpdateState build() {
    _loaded = ref.read(loadedBuildVersionProvider);
    _snoozedAt = null;
    final supported = ref.watch(webUpdatePlatformProvider).isSupported;
    // A rota existe também no Android: sem ela o evento iria para o feed.
    ref.onDispose(
      ref.read(sseServiceProvider.notifier).registerRoutes(<String, SseRoute>{
        'system:version': SseRoute(
          ephemeral: true,
          handle: (data, _, _) {
            final version = data['version'];
            if (supported && version is String) _onCentralVersion(version);
          },
        ),
      }),
    );
    return const WebUpdateState();
  }

  void _onCentralVersion(String version) {
    if (version.isEmpty) return;
    if (_loaded.isEmpty) _loaded = version;
    if (version == _loaded) {
      if (state.version != null) state = const WebUpdateState();
      return;
    }
    final snoozedAt = _snoozedAt;
    final snoozed =
        version == state.version &&
        snoozedAt != null &&
        ref.read(appUpdateClockProvider)().difference(snoozedAt) <
            kWebUpdateSnooze;
    state = WebUpdateState(
      version: version,
      snoozed: snoozed,
      reloading: state.reloading,
    );
  }

  void snooze() {
    _snoozedAt = ref.read(appUpdateClockProvider)();
    state = WebUpdateState(version: state.version, snoozed: true);
  }

  Future<void> reload() async {
    if (state.reloading) return;
    state = WebUpdateState(version: state.version, reloading: true);
    final reloaded = await ref.read(webUpdatePlatformProvider).reload();
    if (!ref.mounted || reloaded) return;
    state = WebUpdateState(version: state.version, failed: true);
  }
}

final webUpdateProvider = NotifierProvider<WebUpdateNotifier, WebUpdateState>(
  WebUpdateNotifier.new,
);
