import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show ProviderBase;
import 'package:netmonitor_app/app/router.dart';
import 'package:netmonitor_app/areas/area_registry.dart';
import 'package:netmonitor_app/core/areas/areas_provider.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/config/server_config.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/notifications/notifications_service.dart';
import 'package:netmonitor_app/core/notifications/web_notifications_interop.dart';
import 'package:netmonitor_app/core/pwa/pwa_install_service.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/update/app_update_provider.dart';
import 'package:netmonitor_app/core/update/web_update_provider.dart';
import 'package:netmonitor_app/core/utils/theme_preference.dart';

/// O que é do aplicativo, e não da conta: atravessa a troca de sessão. Cada um
/// destes que guarda algo da conta já se limpa sozinho quando o token some.
final Set<ProviderBase<Object?>> _appScopedProviders = <ProviderBase<Object?>>{
  serverConfigProvider,
  sessionTokenProvider,
  sessionEpochProvider,
  sessionExpiredSignalProvider,
  authProvider,
  postLogoutLocationProvider,
  appRouterProvider,
  apiClientProvider,
  sseServiceProvider,
  areasProvider,
  visibleAreasProvider,
  areaRealtimeCoordinatorProvider,
  notificationsProvider,
  webNotificationsBridgeProvider,
  pwaInstallProvider,
  themePreferenceProvider,
  appUpdateClockProvider,
  appUpdatePlatformProvider,
  appUpdateServiceProvider,
  appUpdateProvider,
  webUpdatePlatformProvider,
  loadedBuildVersionProvider,
  webUpdateProvider,
};

/// Sabe quais providers existem para esvaziar os da sessão anterior.
///
/// Os providers das telas são globais: sem isto, quem entrasse com outra conta
/// (ou trocasse de servidor no Android) via, até a tela recarregar, os
/// dispositivos, alertas e containers da conta — ou da central — anterior.
final class SessionScopedProviders extends ProviderObserver {
  final Set<ProviderBase<Object?>> _known = <ProviderBase<Object?>>{};

  @override
  void didAddProvider(ProviderObserverContext context, Object? value) {
    if (!_appScopedProviders.contains(context.provider)) {
      _known.add(context.provider);
    }
  }

  /// Descarta o estado guardado; cada provider recomeça na próxima leitura.
  ///
  /// O Riverpod refaz o `state`, mas **reaproveita a instância** do `Notifier`:
  /// os campos dela são zerados no próprio `build()` (convenção travada em
  /// `test/conventions/session_state_conventions_test.dart`).
  void reset(ProviderContainer container) {
    container.read(sessionEpochProvider.notifier).state++;
    _known.toList(growable: false).forEach(container.invalidate);
  }
}
