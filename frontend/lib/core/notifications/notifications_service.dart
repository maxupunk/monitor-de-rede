import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/notifications/web_notifications_interop.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:shared_preferences/shared_preferences.dart';

const String pwaNotificationsEnabledPrefKey = 'pwa_notifications_enabled';

/// Para quem (usuário, chave da central e endpoint) a inscrição deste navegador
/// foi registrada pela última vez.
const String pushRegisteredForPrefKey = 'pwa_push_registered_for';

/// De quem era o push que o "Sair" desligou neste navegador.
const String pushRestoreOfferPrefKey = 'pwa_push_restore_offer_for';

/// Resultado do endpoint `POST /api/push/test`.
@immutable
class TestPushResult {
  const TestPushResult({
    required this.success,
    required this.sent,
    required this.expiredPruned,
    required this.message,
  });

  final bool success;
  final int sent;
  final int expiredPruned;
  final String message;

  factory TestPushResult.fromJson(Map<String, dynamic> json) {
    final success = json['success'] == true;
    return TestPushResult(
      success: success,
      sent: parseIntOrNull(json['sent']) ?? 0,
      expiredPruned: parseIntOrNull(json['expiredPruned']) ?? 0,
      message:
          (json['message'] ??
                  (success
                      ? 'Notificação Web Push enviada com sucesso!'
                      : 'Nenhum dispositivo recebeu a notificação de teste.'))
              .toString(),
    );
  }
}

/// Estado centralizado de notificações PWA (Web Push + avisos locais via SSE).
@immutable
class NotificationsState {
  const NotificationsState({
    this.isSupported = false,
    this.permissionState = NotificationPermissionState.unsupported,
    this.isWebPushSupported = false,
    this.isSubscribed = false,
    this.isSubscribing = false,
    this.localNotificationsEnabled = true,
    this.serverConfigured = false,
    this.subscriptionCount = 0,
    this.vapidPublicKey,
    this.statusLoaded = false,
    this.restoreOffered = false,
    this.error,
  });

  final bool isSupported;
  final NotificationPermissionState permissionState;
  final bool isWebPushSupported;
  final bool isSubscribed;
  final bool isSubscribing;
  final bool localNotificationsEnabled;
  final bool serverConfigured;
  final int subscriptionCount;
  final String? vapidPublicKey;
  final bool statusLoaded;

  /// Este aparelho recebia os alertas da conta até ela sair.
  final bool restoreOffered;
  final String? error;

  /// Oferecer religar o push. Com a permissão negada no navegador, um toque
  /// aqui não a traz de volta.
  bool get canRestorePush =>
      restoreOffered &&
      statusLoaded &&
      isWebPushSupported &&
      !isSubscribed &&
      permissionState != NotificationPermissionState.denied;

  NotificationsState copyWith({
    bool? isSupported,
    NotificationPermissionState? permissionState,
    bool? isWebPushSupported,
    bool? isSubscribed,
    bool? isSubscribing,
    bool? localNotificationsEnabled,
    bool? serverConfigured,
    int? subscriptionCount,
    String? vapidPublicKey,
    bool clearVapidPublicKey = false,
    bool? statusLoaded,
    bool? restoreOffered,
    String? error,
    bool clearError = false,
  }) {
    return NotificationsState(
      isSupported: isSupported ?? this.isSupported,
      permissionState: permissionState ?? this.permissionState,
      isWebPushSupported: isWebPushSupported ?? this.isWebPushSupported,
      isSubscribed: isSubscribed ?? this.isSubscribed,
      isSubscribing: isSubscribing ?? this.isSubscribing,
      localNotificationsEnabled:
          localNotificationsEnabled ?? this.localNotificationsEnabled,
      serverConfigured: serverConfigured ?? this.serverConfigured,
      subscriptionCount: subscriptionCount ?? this.subscriptionCount,
      vapidPublicKey: clearVapidPublicKey
          ? null
          : (vapidPublicKey ?? this.vapidPublicKey),
      statusLoaded: statusLoaded ?? this.statusLoaded,
      restoreOffered: restoreOffered ?? this.restoreOffered,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

/// Gerencia permissão do navegador, subscrição Web Push (`/api/push/*`)
/// e disparo de notificações locais reativas via SSE (zero polling).
class NotificationsNotifier extends Notifier<NotificationsState> {
  final List<VoidCallback> _sseUnsubscribers = <VoidCallback>[];
  bool _sseAttached = false;
  bool _disposed = false;
  bool _registering = false;

  WebNotificationsBridge get _bridge =>
      ref.read(webNotificationsBridgeProvider);

  @override
  NotificationsState build() {
    _disposed = false;
    final supported = _bridge.isSupported();
    final webPushSupported = _bridge.isWebPushSupported();
    final permission = supported
        ? _bridge.getPermission()
        : NotificationPermissionState.unsupported;

    ref.listen<bool>(authProvider.select((auth) => auth.isAuthenticated), (
      prev,
      isAuthenticated,
    ) {
      if (isAuthenticated) {
        _attachSseListeners();
        Future<void>.microtask(refreshStatus);
      } else {
        _detachSseListeners();
        _registering = false;
        state = state.copyWith(
          isSubscribing: false,
          serverConfigured: false,
          subscriptionCount: 0,
          clearVapidPublicKey: true,
          statusLoaded: false,
          restoreOffered: false,
          clearError: true,
        );
      }
    });

    ref.onDispose(
      ref.read(authProvider.notifier).onSigningOut(_releaseThisDevice),
    );
    ref.onDispose(() {
      _disposed = true;
      _detachSseListeners();
    });

    if (ref.read(authProvider).isAuthenticated) {
      _attachSseListeners();
    }

    Future<void>.microtask(_hydrateInitialState);

    return NotificationsState(
      isSupported: supported,
      permissionState: permission,
      isWebPushSupported: webPushSupported,
      localNotificationsEnabled: true,
    );
  }

  Future<void> _hydrateInitialState() async {
    await _loadLocalPreference();
    if (_disposed) return;
    if (ref.read(authProvider).isAuthenticated) {
      _attachSseListeners();
      await refreshStatus();
    } else if (state.isWebPushSupported) {
      await _syncBrowserSubscription();
    }
  }

  /// Garante listeners SSE anexados e status sincronizado ao montar o shell autenticado.
  Future<void> ensureInitialized() async {
    if (_disposed) return;
    if (ref.read(authProvider).isAuthenticated) {
      _attachSseListeners();
    }
    await refreshStatus();
  }

  Future<void> _loadLocalPreference() async {
    try {
      final prefs = await SharedPreferences.getInstance();
      final stored = prefs.getBool(pwaNotificationsEnabledPrefKey);
      if (!_disposed && stored != null) {
        state = state.copyWith(localNotificationsEnabled: stored);
      }
    } catch (_) {}
  }

  Future<void> _persistLocalPreference(bool enabled) async {
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.setBool(pwaNotificationsEnabledPrefKey, enabled);
    } catch (_) {}
  }

  void _refreshSupportSnapshot() {
    final supported = _bridge.isSupported();
    final webPushSupported = _bridge.isWebPushSupported();
    final permission = supported
        ? _bridge.getPermission()
        : NotificationPermissionState.unsupported;
    state = state.copyWith(
      isSupported: supported,
      isWebPushSupported: webPushSupported,
      permissionState: permission,
    );
  }

  Future<void> _syncBrowserSubscription() async {
    if (_disposed) return;
    if (!state.isWebPushSupported) {
      if (state.isSubscribed) {
        state = state.copyWith(isSubscribed: false);
      }
      return;
    }
    try {
      final sub = await _bridge.getSubscription();
      if (!_disposed) {
        state = state.copyWith(isSubscribed: sub != null);
      }
    } catch (_) {
      if (!_disposed) {
        state = state.copyWith(isSubscribed: false);
      }
    }
  }

  String? _registrationMarker(String endpoint) {
    final userId = ref.read(authProvider).user?.id;
    final vapidKey = state.vapidPublicKey;
    if (userId == null || vapidKey == null) return null;
    return '$userId|$vapidKey|$endpoint';
  }

  /// Registra a inscrição na central e lembra para quem foi.
  Future<void> _registerOnServer(BrowserPushSubscription subscription) async {
    await ref
        .read(apiClientProvider)
        .post<dynamic>(
          '/push/subscriptions',
          data: subscription.toApiPayload(),
        );
    final marker = _registrationMarker(subscription.endpoint);
    if (marker == null) return;
    final prefs = await SharedPreferences.getInstance();
    await prefs.setString(pushRegisteredForPrefKey, marker);
  }

  /// O navegador estar inscrito não quer dizer que a central saiba disso.
  ///
  /// Uma central restaurada ou reinstalada perde as inscrições, e outra conta
  /// no mesmo navegador herda a da anterior: nos dois casos a tela dizia
  /// "ativado" e nenhum alerta chegava. Confere só quando há sinal de
  /// divergência, para não regravar a cada abertura do app.
  Future<void> _ensureRegisteredOnServer() async {
    if (_disposed || _registering || state.isSubscribing) return;
    if (!state.isSubscribed ||
        state.permissionState != NotificationPermissionState.granted) {
      return;
    }
    final vapidKey = state.vapidPublicKey;
    if (vapidKey == null || vapidKey.isEmpty) return;

    _registering = true;
    try {
      final current = await _bridge.getSubscription();
      if (current == null) return;
      final marker = _registrationMarker(current.endpoint);
      if (marker == null) return;
      final prefs = await SharedPreferences.getInstance();
      if (state.subscriptionCount > 0 &&
          prefs.getString(pushRegisteredForPrefKey) == marker) {
        return;
      }
      if (_disposed || state.isSubscribing) return;
      // Devolve a inscrição atual, ou a refaz se a chave da central mudou.
      final subscription = await _bridge.subscribe(vapidKey);
      if (_disposed) return;
      if (subscription == null) {
        state = state.copyWith(isSubscribed: false);
        return;
      }
      await _registerOnServer(subscription);
      if (_disposed) return;
      if (state.subscriptionCount == 0) {
        state = state.copyWith(subscriptionCount: 1);
      }
    } on ApiException catch (err) {
      if (!err.isForbidden) return;
      // É de outra conta que usou este navegador: os alertas dela não podem
      // continuar chegando aqui. Quem entrou agora decide se quer os seus.
      try {
        await _bridge.unsubscribe();
        if (!_disposed) state = state.copyWith(isSubscribed: false);
      } catch (_) {
        // O navegador recusou agora: a próxima abertura tenta de novo.
      }
    } catch (_) {
      // Sem rede ou serviço de push fora: a próxima abertura confere de novo.
    } finally {
      _registering = false;
    }
  }

  /// Sincroniza status do servidor (`GET /push/status`, `GET /push/vapid-public-key`)
  /// e verifica a assinatura ativa no navegador.
  Future<void> refreshStatus() async {
    if (_disposed) return;
    _refreshSupportSnapshot();

    var statusFetched = false;
    if (ref.read(authProvider).isAuthenticated) {
      final api = ref.read(apiClientProvider);
      try {
        final raw = await api.get<Map<String, dynamic>>('/push/status');
        var vapidKey = (raw['publicKey'] as String?)?.trim();
        if (vapidKey == null || vapidKey.isEmpty) {
          try {
            final keyRaw = await api.get<Map<String, dynamic>>(
              '/push/vapid-public-key',
            );
            vapidKey = (keyRaw['publicKey'] as String?)?.trim();
          } catch (_) {}
        }
        final count =
            parseIntOrNull(
              raw['userSubscriptions'] ??
                  raw['totalSubscriptions'] ??
                  raw['subscriptionCount'],
            ) ??
            0;
        if (!_disposed) {
          state = state.copyWith(
            serverConfigured: raw['configured'] == true,
            subscriptionCount: count,
            vapidPublicKey: (vapidKey != null && vapidKey.isNotEmpty)
                ? vapidKey
                : state.vapidPublicKey,
            statusLoaded: true,
            clearError: true,
          );
          statusFetched = true;
        }
      } catch (err) {
        if (!_disposed) {
          state = state.copyWith(statusLoaded: true, error: describeError(err));
        }
      }
    }

    await _syncBrowserSubscription();
    if (statusFetched) await _ensureRegisteredOnServer();
    await _loadRestoreOffer();
  }

  Future<void> _loadRestoreOffer() async {
    if (_disposed) return;
    final userId = ref.read(authProvider).user?.id;
    if (userId == null || !state.isWebPushSupported) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      final offered = prefs.getInt(pushRestoreOfferPrefKey) == userId;
      // Saiu, ou trocou de conta, enquanto lia.
      if (_disposed || ref.read(authProvider).user?.id != userId) return;
      if (offered && state.isSubscribed) {
        await dismissRestoreOffer();
      } else if (offered != state.restoreOffered) {
        state = state.copyWith(restoreOffered: offered);
      }
    } catch (_) {}
  }

  /// Não oferece mais: a pessoa religou, ou preferiu deixar para depois (em
  /// Configurações).
  Future<void> dismissRestoreOffer() async {
    if (state.restoreOffered) state = state.copyWith(restoreOffered: false);
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.remove(pushRestoreOfferPrefKey);
    } catch (_) {}
  }

  /// Solicita permissão de notificação ao navegador e inscreve Web Push se suportado.
  Future<bool> requestPermission() async {
    _refreshSupportSnapshot();
    if (!state.isSupported) {
      state = state.copyWith(
        permissionState: NotificationPermissionState.unsupported,
      );
      return false;
    }

    try {
      final permission = await _bridge.requestPermission();
      if (_disposed) return false;
      state = state.copyWith(permissionState: permission, clearError: true);

      if (permission == NotificationPermissionState.granted) {
        state = state.copyWith(localNotificationsEnabled: true);
        await _persistLocalPreference(true);
        if (state.isWebPushSupported) {
          await subscribeToWebPush();
        } else {
          await sendLocalNotification(
            'Notificações Ativadas',
            body:
                'Você receberá alertas de rede em tempo real no seu dispositivo.',
            tag: 'netmonitor-notifications-enabled',
            url: '/settings',
          );
        }
        return true;
      }
      return false;
    } catch (err) {
      if (!_disposed) {
        state = state.copyWith(error: describeError(err));
      }
      return false;
    }
  }

  Future<String?> _resolveVapidPublicKey() async {
    final cached = state.vapidPublicKey?.trim();
    if (cached != null && cached.isNotEmpty) {
      return cached;
    }
    final raw = await ref
        .read(apiClientProvider)
        .get<Map<String, dynamic>>('/push/vapid-public-key');
    final key = (raw['publicKey'] as String?)?.trim();
    if (!_disposed && key != null && key.isNotEmpty) {
      state = state.copyWith(vapidPublicKey: key);
    }
    return key;
  }

  /// Inscreve o navegador no Web Push e registra a assinatura no backend.
  Future<bool> subscribeToWebPush() async {
    _refreshSupportSnapshot();
    if (!state.isWebPushSupported) {
      return false;
    }

    state = state.copyWith(isSubscribing: true, clearError: true);
    try {
      if (state.permissionState != NotificationPermissionState.granted) {
        final permission = await _bridge.requestPermission();
        if (_disposed) return false;
        state = state.copyWith(permissionState: permission);
        if (permission != NotificationPermissionState.granted) {
          state = state.copyWith(isSubscribing: false);
          return false;
        }
      }

      final vapidKey = await _resolveVapidPublicKey();
      if (vapidKey == null || vapidKey.isEmpty) {
        throw StateError('Chave pública VAPID não recebida do servidor.');
      }

      await _bridge.registerServiceWorker();
      final subscription = await _bridge.subscribe(vapidKey);
      if (subscription == null) {
        throw StateError(
          'Chaves da subscrição Web Push inválidas ou ausentes.',
        );
      }

      await _registerOnServer(subscription);

      if (_disposed) return false;
      state = state.copyWith(
        isSubscribed: true,
        isSubscribing: false,
        localNotificationsEnabled: true,
        clearError: true,
      );
      await _persistLocalPreference(true);
      await refreshStatus();
      return true;
    } catch (err) {
      if (!_disposed) {
        state = state.copyWith(isSubscribing: false, error: describeError(err));
      }
      return false;
    }
  }

  /// Cancela a assinatura Web Push no navegador e remove o endpoint no backend.
  Future<bool> unsubscribeFromWebPush() async {
    _refreshSupportSnapshot();
    if (!state.isWebPushSupported) {
      return false;
    }

    state = state.copyWith(isSubscribing: true, clearError: true);
    try {
      final endpoint = await _bridge.unsubscribe();
      if (endpoint != null && endpoint.trim().isNotEmpty) {
        await _unregisterOnServer(endpoint.trim());
      }

      if (_disposed) return false;
      state = state.copyWith(
        isSubscribed: false,
        isSubscribing: false,
        clearError: true,
      );
      await refreshStatus();
      return true;
    } catch (err) {
      if (!_disposed) {
        state = state.copyWith(isSubscribing: false, error: describeError(err));
      }
      return false;
    }
  }

  /// "Sair": este aparelho deixa de receber os alertas da conta.
  ///
  /// O navegador e a central são desfeitos em separado, porque um só já basta:
  /// sem rede, a inscrição cancelada aqui faz o serviço de push recusar o
  /// próximo envio, e a central a descarta.
  Future<void> _releaseThisDevice() async {
    final userId = ref.read(authProvider).user?.id;
    if (!_bridge.isWebPushSupported()) return;
    final subscription = await _bridge.getSubscription();
    if (subscription == null) return;
    final prefs = await SharedPreferences.getInstance();
    // Outra conta, noutra aba deste navegador, é a dona da inscrição.
    final owner = prefs.getString(pushRegisteredForPrefKey);
    if (owner != null && !owner.startsWith('$userId|')) return;

    // Antes de desligar: a saída não espera o fim disto.
    if (userId != null) await prefs.setInt(pushRestoreOfferPrefKey, userId);

    Future<bool> done(Future<Object?> step) =>
        step.then((_) => true, onError: (Object _) => false);
    final results = await Future.wait<bool>(<Future<bool>>[
      done(_bridge.unsubscribe()),
      done(_unregisterOnServer(subscription.endpoint)),
    ]);
    await prefs.remove(pushRegisteredForPrefKey);
    if (!_disposed && results.first) {
      state = state.copyWith(isSubscribed: false);
    }
  }

  Future<void> _unregisterOnServer(String endpoint) => ref
      .read(apiClientProvider)
      .delete<dynamic>(
        '/push/subscriptions',
        data: <String, String>{'endpoint': endpoint},
      );

  Future<bool> toggleWebPush(bool enable) {
    return enable ? subscribeToWebPush() : unsubscribeFromWebPush();
  }

  Future<void> setLocalNotificationsEnabled(bool enabled) async {
    if (_disposed) return;
    state = state.copyWith(localNotificationsEnabled: enabled);
    await _persistLocalPreference(enabled);
  }

  /// Dispara notificação Web Push de teste pelo backend (`POST /api/push/test`).
  Future<TestPushResult> sendTestPush() async {
    final res = await ref
        .read(apiClientProvider)
        .post<Map<String, dynamic>>('/push/test');
    final parsed = TestPushResult.fromJson(res);
    if (parsed.expiredPruned > 0) {
      await refreshStatus();
    }
    return parsed;
  }

  /// Exibe notificação local do navegador (quando permissão concedida e ativa).
  Future<bool> sendLocalNotification(
    String title, {
    String? body,
    String? tag,
    String? url,
  }) async {
    if (state.permissionState != NotificationPermissionState.granted ||
        !state.localNotificationsEnabled) {
      return false;
    }
    return _bridge.showLocalNotification(
      title: title,
      body: body ?? '',
      tag: tag,
      url: url ?? '/alerts',
    );
  }

  void _attachSseListeners() {
    if (_sseAttached || _disposed) return;
    _sseAttached = true;

    final sse = ref.read(sseServiceProvider.notifier);

    _sseUnsubscribers.add(
      sse.onEvent(const <String>['alert:triggered'], (data, _) {
        final title =
            (data['title'] ?? data['ruleName'] ?? 'Novo Alerta de Rede')
                .toString();
        final message =
            (data['message'] ?? 'Um novo alerta foi gerado no monitoramento.')
                .toString();
        final tag =
            'alert-${data['id'] ?? DateTime.now().millisecondsSinceEpoch}';
        sendLocalNotification(
          '🚨 $title',
          body: message,
          tag: tag,
          url: '/alerts',
        );
      }),
    );

    _sseUnsubscribers.add(
      sse.onEvent(const <String>['monitor:result'], (data, _) {
        // Um aviso por queda: sem isto, cada verificação de um monitor que
        // continua fora repetia a notificação.
        if (data['statusChanged'] == false) return;
        final status = data['status']?.toString();
        if (status == 'down' || status == 'offline') {
          final monitorName =
              (data['monitorName'] ?? data['name'] ?? 'Monitor de Rede')
                  .toString();
          final tag =
              'monitor-down-${data['monitorId'] ?? DateTime.now().millisecondsSinceEpoch}';
          sendLocalNotification(
            '🔴 Monitor Fora do Ar: $monitorName',
            body: 'O monitor $monitorName não respondeu ao teste.',
            tag: tag,
            url: '/monitors',
          );
        }
      }),
    );

    _sseUnsubscribers.add(
      sse.onEvent(const <String>['device:status'], (data, _) {
        if (data['status']?.toString() == 'offline') {
          final deviceName =
              (data['name'] ?? data['deviceName'] ?? 'Dispositivo').toString();
          final tag =
              'device-offline-${data['id'] ?? DateTime.now().millisecondsSinceEpoch}';
          sendLocalNotification(
            '⚠️ Dispositivo Offline: $deviceName',
            body: 'O dispositivo $deviceName perdeu conexão com a rede.',
            tag: tag,
            url: '/devices',
          );
        }
      }),
    );

    _sseUnsubscribers.add(
      sse.onEvent(const <String>['backup:failed'], (data, _) {
        final isRestore = data['kind']?.toString() == 'database_restore';
        final target = (data['name'] ?? 'NetMonitor').toString();
        final message =
            (data['message'] ?? 'Verifique os detalhes na tela de Backup.')
                .toString();
        final tag = 'backup-failed-${data['connectionId'] ?? 'system'}';
        sendLocalNotification(
          isRestore
              ? '🔴 Falha na restauração: $target'
              : '🔴 Falha no backup: $target',
          body: message,
          tag: tag,
          url: '/backup',
        );
      }),
    );
  }

  void _detachSseListeners() {
    for (final unsub in _sseUnsubscribers) {
      unsub();
    }
    _sseUnsubscribers.clear();
    _sseAttached = false;
  }
}

final notificationsProvider =
    NotifierProvider<NotificationsNotifier, NotificationsState>(
      NotificationsNotifier.new,
    );
