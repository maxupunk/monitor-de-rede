import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/auth/session_token.dart';
import 'package:netmonitor_app/core/config/server_config.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';

const int _feedLimit = 50;
const Duration _refreshDebounce = Duration(milliseconds: 800);
const Duration _interestDebounce = Duration(milliseconds: 300);

/// Tempo em segundo plano depois do qual, no Android, a conexão não é mais de
/// confiança: o sistema congela o app e a rede pode ter mudado sem avisar.
const Duration _staleAfterBackground = Duration(seconds: 30);

/// Barramento auxiliar recebido pelos handlers de domínio SSE.
abstract class SseBus {
  /// Agrupa recargas disparadas em rajada numa chamada só por recurso.
  void scheduleRefresh(String key, VoidCallback action);
}

typedef SseRouteHandler =
    void Function(Map<String, dynamic> data, SseEvent event, SseBus bus);

typedef SseEventListener =
    void Function(Map<String, dynamic> data, SseEvent event);

/// Definição de rota SSE de um domínio (ex.: `alert:triggered` ou `docker:*`).
class SseRoute {
  const SseRoute({
    required this.handle,
    this.ephemeral = false,
    this.isEphemeral,
  });

  final SseRouteHandler handle;
  final bool ephemeral;
  final bool Function(Map<String, dynamic> data)? isEphemeral;

  bool evaluatesAsEphemeral(Map<String, dynamic> data) {
    if (isEphemeral != null) return isEphemeral!(data);
    return ephemeral;
  }
}

class _RegisteredSseRoute {
  const _RegisteredSseRoute({
    required this.pattern,
    required this.isPrefix,
    required this.route,
  });

  final String pattern;
  final bool isPrefix;
  final SseRoute route;

  bool matches(String type) =>
      isPrefix ? type.startsWith(pattern) : type == pattern;
}

@immutable
class RealtimeState {
  const RealtimeState({
    this.connectionState = SseConnectionState.disconnected,
    this.recentEvents = const <SseEvent>[],
    this.lastEventAt,
    this.interrupted = false,
    this.losses = 0,
  });

  final SseConnectionState connectionState;
  final List<SseEvent> recentEvents;
  final String? lastEventAt;

  /// O stream caiu e ainda não voltou. Reabri-lo de propósito (trocar os
  /// interesses ao mudar de tela) não é queda.
  final bool interrupted;

  /// Quantas vezes eventos se perderam: cada volta de uma queda e cada lote que
  /// a central descartou (`stream:resync`).
  final int losses;

  bool get isConnected => connectionState == SseConnectionState.connected;

  RealtimeState copyWith({
    SseConnectionState? connectionState,
    List<SseEvent>? recentEvents,
    String? lastEventAt,
    bool? interrupted,
    int? losses,
  }) {
    final wasInterrupted = interrupted ?? this.interrupted;
    final recovered =
        wasInterrupted && connectionState == SseConnectionState.connected;
    return RealtimeState(
      connectionState: connectionState ?? this.connectionState,
      recentEvents: recentEvents ?? this.recentEvents,
      lastEventAt: lastEventAt ?? this.lastEventAt,
      interrupted:
          !recovered &&
          (wasInterrupted ||
              connectionState == SseConnectionState.reconnecting),
      losses: (losses ?? this.losses) + (recovered ? 1 : 0),
    );
  }
}

/// Serviço global SSE compartilhado (`GET /api/events/stream`).
///
/// Sem polling (`Timer.periodic` proibido — AGENTS.md §9).
/// Cada área registra suas rotas enquanto visível; telas podem assinar pontualmente
/// com `onEvent` e declarar interesses sob demanda com `acquireInterest`.
class SseService extends Notifier<RealtimeState> implements SseBus {
  SseService({this.usesTicket = kIsWeb});

  /// O `EventSource` do navegador não manda cabeçalho: a URL leva um bilhete de
  /// uso único, pedido a cada conexão. No Android a sessão vai no cabeçalho.
  final bool usesTicket;

  late final SseClient _client;
  StreamSubscription<SseEvent>? _eventSub;
  StreamSubscription<SseConnectionState>? _stateSub;

  final Set<_RegisteredSseRoute> _routes = <_RegisteredSseRoute>{};
  final Map<String, Set<SseEventListener>> _listeners =
      <String, Set<SseEventListener>>{};
  final Map<String, Timer> _pendingRefreshes = <String, Timer>{};
  final Map<String, VoidCallback> _refreshActions = <String, VoidCallback>{};
  final Map<String, int> _interests = <String, int>{};
  final Set<SseClient> _customClients = <SseClient>{};

  DateTime? _backgroundedAt;
  String _connectedInterests = '';
  Timer? _interestTimer;

  @override
  RealtimeState build() {
    _client = SseClient(
      onUnauthorized: () => expireSession(ref),
      isCredentialChanging: () => ref.read(passwordChangingProvider),
      onOutageProlonged: _checkSession,
    );
    _stateSub = _client.connectionStates.listen((connectionState) {
      state = state.copyWith(connectionState: connectionState);
    });
    _eventSub = _client.events.listen(_handleIncomingEvent);

    ref.listen<String?>(sessionTokenProvider, (prev, next) {
      if (next == null || next.isEmpty) {
        disconnect(clearFeed: true);
      } else if (prev != null &&
          prev != next &&
          // Token novo da mesma sessão: o stream aberto continua valendo, e o
          // que caiu (a troca da senha) volta já, sem esperar o backoff.
          (!isSameAccount(prev, next) || !_client.isConnected) &&
          _client.state != SseConnectionState.disconnected) {
        _client.reconnectNow();
      }
    });
    ref.listen<ServerConfigState>(serverConfigProvider, (prev, next) {
      if (prev != null &&
          prev.apiBaseUrl != next.apiBaseUrl &&
          _client.state != SseConnectionState.disconnected) {
        _client.reconnectNow();
      }
    });

    ref.onDispose(() {
      // No descarte o `state` não pode mais ser lido nem escrito (Riverpod 3):
      // solta os ouvintes antes e só então fecha as conexões.
      _eventSub?.cancel();
      _stateSub?.cancel();
      _closeConnections();
      _client.dispose();
    });

    return const RealtimeState();
  }

  /// Registra rotas de um domínio (tipo exato ou prefixo `x:*`).
  VoidCallback registerRoutes(Map<String, SseRoute> table) {
    final added = <_RegisteredSseRoute>[];
    table.forEach((key, route) {
      final isPrefix = key.endsWith('*');
      final entry = _RegisteredSseRoute(
        pattern: isPrefix ? key.substring(0, key.length - 1) : key,
        isPrefix: isPrefix,
        route: route,
      );
      added.add(entry);
      _routes.add(entry);
    });
    return () {
      for (final entry in added) {
        _routes.remove(entry);
      }
    };
  }

  /// Assinatura pontual para widgets/telas com estado local (ex.: gráficos ao vivo).
  VoidCallback onEvent(List<String> types, SseEventListener listener) {
    for (final type in types) {
      _listeners.putIfAbsent(type, () => <SseEventListener>{}).add(listener);
    }
    return () {
      for (final type in types) {
        _listeners[type]?.remove(listener);
      }
    };
  }

  bool hasRoute(String type) => _routes.any((entry) => entry.matches(type));

  @override
  void scheduleRefresh(String key, VoidCallback action) {
    // O prazo conta do primeiro evento: reiniciá-lo a cada um deixaria a tela
    // parada enquanto os eventos chegassem sem pausa.
    _refreshActions[key] = action;
    _pendingRefreshes[key] ??= Timer(_refreshDebounce, () {
      _pendingRefreshes.remove(key);
      _refreshActions.remove(key)?.call();
    });
  }

  String _interestKey() {
    final keys = _interests.keys.toList()..sort();
    return keys.join(',');
  }

  void _scheduleInterestSync() {
    _interestTimer?.cancel();
    _interestTimer = Timer(_interestDebounce, () {
      _interestTimer = null;
      if (_client.state == SseConnectionState.disconnected) return;
      final next = _interestKey();
      if (next == _connectedInterests) return;
      _connectedInterests = next;
      _client.reconnectNow();
    });
  }

  /// Declara interesse sob demanda (ex.: `docker`) com contagem de referências.
  VoidCallback acquireInterest(String name) {
    _interests[name] = (_interests[name] ?? 0) + 1;
    _scheduleInterestSync();
    var released = false;
    return () {
      if (released) return;
      released = true;
      final remaining = (_interests[name] ?? 1) - 1;
      if (remaining > 0) {
        _interests[name] = remaining;
      } else {
        _interests.remove(name);
      }
      _scheduleInterestSync();
    };
  }

  FutureOr<Uri> _streamUri(String path, Map<String, String> parameters) {
    final base = Uri.parse('${ref.read(serverConfigProvider).apiBaseUrl}$path');
    Uri withQuery(Map<String, String> query) =>
        base.replace(queryParameters: query.isEmpty ? null : query);
    if (!usesTicket) return withQuery(parameters);
    return _requestTicket().then(
      (ticket) => withQuery(<String, String>{...parameters, 'ticket': ticket}),
    );
  }

  Future<String> _requestTicket() async {
    final response = await ref
        .read(apiClientProvider)
        .post<Map<String, dynamic>>(streamTicketPath);
    final ticket = response['ticket'];
    if (ticket is! String || ticket.isEmpty) {
      throw const FormatException('A central não devolveu o bilhete.');
    }
    return ticket;
  }

  FutureOr<Uri> _buildStreamUri() =>
      _streamUri('/events/stream', <String, String>{
        if (_connectedInterests.isNotEmpty) 'interest': _connectedInterests,
      });

  Map<String, String> _buildStreamHeaders() {
    final token = ref.read(sessionTokenProvider);
    if (token == null || token.isEmpty) return const <String, String>{};
    return <String, String>{'Authorization': 'Bearer $token'};
  }

  void connect() {
    final token = ref.read(sessionTokenProvider);
    if (token == null || token.isEmpty) return;
    _connectedInterests = _interestKey();
    _client.connect(
      urlBuilder: _buildStreamUri,
      headersBuilder: _buildStreamHeaders,
    );
  }

  /// Numa queda longa: se a sessão venceu, o 401 leva ao login em vez de deixar o painel reconectando para sempre com dado velho.
  Future<void> _checkSession() async {
    try {
      await ref.read(apiClientProvider).get<dynamic>('/auth/me');
    } catch (_) {
      // O 401 já encerra a sessão no `ApiClient`; o resto é a própria queda.
    }
  }

  /// O app saiu da frente (Android).
  void onAppBackgrounded(DateTime now) => _backgroundedAt ??= now;

  /// O app voltou: não espera o próximo prazo do backoff para reconectar e, no
  /// Android, troca a conexão que ficou parada em segundo plano.
  void onAppResumed(DateTime now, {bool isWeb = kIsWeb}) {
    final since = _backgroundedAt;
    _backgroundedAt = null;
    final frozen =
        !isWeb &&
        since != null &&
        now.difference(since) >= _staleAfterBackground;
    // Congelado, o que chegou nesse meio se perdeu: conta como queda.
    if (frozen && _client.isConnected) {
      state = state.copyWith(interrupted: true);
    }
    if (frozen || !_client.isConnected) _client.reconnectNow();
  }

  void disconnect({bool clearFeed = false}) {
    _closeConnections();
    if (clearFeed && state.recentEvents.isNotEmpty) {
      state = const RealtimeState();
    }
  }

  void _closeConnections() {
    _interestTimer?.cancel();
    _interestTimer = null;
    for (final timer in _pendingRefreshes.values) {
      timer.cancel();
    }
    _pendingRefreshes.clear();
    _refreshActions.clear();
    for (final custom in List<SseClient>.from(_customClients)) {
      custom.dispose();
    }
    _customClients.clear();
    _client.disconnect();
  }

  /// Cria um `SseClient` dedicado para streams secundários autorizados (ex.: `GET /api/logs/stream`).
  SseClient openCustomStream({
    required String path,
    Map<String, String> queryParameters = const <String, String>{},
  }) {
    final normalizedPath = path.startsWith('/') ? path : '/$path';
    final customClient = SseClient(
      onUnauthorized: () => expireSession(ref),
      isCredentialChanging: () => ref.read(passwordChangingProvider),
    );
    _customClients.add(customClient);
    customClient.connectionStates.listen(
      (_) {},
      onDone: () => _customClients.remove(customClient),
    );
    customClient.connect(
      urlBuilder: () => _streamUri(normalizedPath, queryParameters),
      headersBuilder: _buildStreamHeaders,
    );
    return customClient;
  }

  @visibleForTesting
  Future<Uri> streamUriForTest(
    String path,
    Map<String, String> parameters,
  ) async => _streamUri(path, parameters);

  /// Injeta evento diretamente (útil em testes de contrato SSE).
  @visibleForTesting
  void dispatchForTest(SseEvent event) => _handleIncomingEvent(event);

  void _handleIncomingEvent(SseEvent event) {
    final matched = _routes
        .where((entry) => entry.matches(event.type))
        .toList();
    final isEphemeral = matched.any(
      (entry) => entry.route.evaluatesAsEphemeral(event.data),
    );

    var updatedFeed = state.recentEvents;
    if (event.type != 'stream:connected' && !isEphemeral) {
      updatedFeed = <SseEvent>[event, ...state.recentEvents];
      if (updatedFeed.length > _feedLimit) {
        updatedFeed = updatedFeed.sublist(0, _feedLimit);
      }
      updatedFeed = List<SseEvent>.unmodifiable(updatedFeed);
    }

    state = state.copyWith(
      recentEvents: updatedFeed,
      lastEventAt: event.timestamp,
      losses: event.type == 'stream:resync' ? state.losses + 1 : null,
    );

    for (final entry in matched) {
      try {
        entry.route.handle(event.data, event, this);
      } catch (_) {
        // Isolamento entre domínios.
      }
    }

    _notifyListeners(event);
  }

  void _notifyListeners(SseEvent event) {
    for (final listener in List<SseEventListener>.from(
      _listeners[event.type] ?? const <SseEventListener>[],
    )) {
      try {
        listener(event.data, event);
      } catch (_) {}
    }

    // Alias local (`events.ts`): métricas de `monitor:result` chegam também como `metric:recorded`.
    if (event.type == 'monitor:result' && event.data['metrics'] is List) {
      final metricEvent = SseEvent(
        type: 'metric:recorded',
        data: event.data,
        timestamp: event.timestamp,
      );
      for (final listener in List<SseEventListener>.from(
        _listeners['metric:recorded'] ?? const <SseEventListener>[],
      )) {
        try {
          listener(metricEvent.data, metricEvent);
        } catch (_) {}
      }
    }
  }
}

final sseServiceProvider = NotifierProvider<SseService, RealtimeState>(
  SseService.new,
);
