import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/network/sse_transport.dart';

/// Máximo de espera no backoff exponencial (30s — igual a `events.ts`).
const int maxSseReconnectDelayMs = 30000;

/// A cada quantas falhas seguidas a sessão é conferida: a primeira vez, quando a
/// queda já passou de um reinício rápido da central (1 + 2 + 4 + 8 + 16 s).
const int sessionCheckAttempt = 6;

enum SseConnectionState { disconnected, connecting, connected, reconnecting }

/// Erro HTTP retornado ao tentar abrir um stream SSE (ex.: 401 token expirado).
class SseHttpException implements Exception {
  const SseHttpException(this.statusCode);

  final int statusCode;

  bool get isUnauthorized => statusCode == 401;

  @override
  String toString() => 'SSE HTTP $statusCode';
}

/// Evento SSE tipado entregue pelo barramento (`GET /api/events/stream`).
@immutable
class SseEvent {
  const SseEvent({
    required this.type,
    required this.data,
    required this.timestamp,
  });

  final String type;
  final Map<String, dynamic> data;
  final String timestamp;

  static SseEvent? tryParseJson(String rawData, {DateTime? now}) {
    if (rawData.trim().isEmpty) return null;
    try {
      final decoded = jsonDecode(rawData);
      if (decoded is! Map) return null;
      final map = Map<String, dynamic>.from(decoded);
      final hasEnvelopeType =
          map.containsKey('type') || map.containsKey('event');
      final type = (map['type'] ?? map['event'] ?? 'unknown').toString();
      final rawPayload = map['data'];
      // Streams dedicados como `GET /api/logs/stream` enviam o objeto JSON
      // diretamente no nível raiz (sem envelope `{ type, data }`).
      final data = rawPayload is Map
          ? Map<String, dynamic>.from(rawPayload)
          : (!hasEnvelopeType && !map.containsKey('data')
                ? map
                : <String, dynamic>{});
      final timestamp =
          (map['timestamp'] ??
                  (now ?? DateTime.now().toUtc()).toIso8601String())
              .toString();
      return SseEvent(type: type, data: data, timestamp: timestamp);
    } catch (_) {
      return null;
    }
  }
}

/// Parser incremental de fluxo `text/event-stream` (RFC / WHATWG SSE).
/// Suporta chunks parciais, múltiplas linhas `data:`, comentários `:`, `\r\n` e `\n`.
class SseLineParser {
  String _remainder = '';
  final List<String> _dataLines = <String>[];

  List<String> feed(String chunk) {
    final messages = <String>[];
    _remainder += chunk;
    final lines = _remainder.split('\n');
    _remainder = lines.isNotEmpty ? lines.removeLast() : '';

    for (final rawLine in lines) {
      final line = rawLine.endsWith('\r')
          ? rawLine.substring(0, rawLine.length - 1)
          : rawLine;
      _processLine(line, messages);
    }
    return messages;
  }

  List<String> flush() {
    final messages = <String>[];
    if (_remainder.isNotEmpty) {
      final line = _remainder.endsWith('\r')
          ? _remainder.substring(0, _remainder.length - 1)
          : _remainder;
      _remainder = '';
      _processLine(line, messages);
    }
    if (_dataLines.isNotEmpty) {
      messages.add(_dataLines.join('\n'));
      _dataLines.clear();
    }
    return messages;
  }

  void _processLine(String line, List<String> messages) {
    if (line.isEmpty) {
      if (_dataLines.isNotEmpty) {
        messages.add(_dataLines.join('\n'));
        _dataLines.clear();
      }
      return;
    }
    if (line.startsWith(':')) {
      // Comentário / keep-alive SSE.
      return;
    }
    if (line.startsWith('data:')) {
      var value = line.substring(5);
      if (value.startsWith(' ')) value = value.substring(1);
      _dataLines.add(value);
    }
  }
}

/// Calcula o atraso de reconexão exponencial: 1s, 2s, 4s, 8s, 16s, máx 30s.
Duration computeSseBackoffDelay(int attempt) {
  final clampedAttempt = attempt.clamp(0, 10);
  final ms = math.min(
    1000 * math.pow(2, clampedAttempt).toInt(),
    maxSseReconnectDelayMs,
  );
  return Duration(milliseconds: ms);
}

/// Cliente SSE multiplataforma com reconexão por backoff exponencial (ZERO polling).
class SseClient {
  SseClient({
    SseTransport Function()? transportFactory,
    Duration Function(int attempt)? backoffCalculator,
    this.onUnauthorized,
    this.isCredentialChanging,
    this.onOutageProlonged,
  }) : _transportFactory = transportFactory ?? createPlatformSseTransport,
       _backoffCalculator = backoffCalculator ?? computeSseBackoffDelay;

  final SseTransport Function() _transportFactory;
  final Duration Function(int attempt) _backoffCalculator;
  final VoidCallback? onUnauthorized;

  /// A credencial está sendo trocada agora: a recusa da atual não diz nada
  /// sobre a que vem.
  final bool Function()? isCredentialChanging;

  /// Chamado a cada [sessionCheckAttempt] falhas seguidas (uns 3 min, depois da
  /// primeira): numa queda longa, a central pode só voltar depois da primeira
  /// conferência.
  ///
  /// O `EventSource` do navegador não diz o status HTTP: um 401 (sessão que
  /// venceu enquanto o painel ficou aberto) parece queda de rede e reconectaria
  /// para sempre. Aqui quem usa o stream confere a sessão por HTTP.
  final VoidCallback? onOutageProlonged;

  final StreamController<SseEvent> _eventController =
      StreamController<SseEvent>.broadcast();
  final StreamController<SseConnectionState> _stateController =
      StreamController<SseConnectionState>.broadcast();

  SseTransport? _transport;
  Timer? _reconnectTimer;
  FutureOr<Uri> Function()? _urlBuilder;

  /// Muda a cada abertura e a cada fechamento: o endereço que ficou pronto
  /// depois disso (o bilhete demorou) é de uma tentativa que já não vale.
  int _attempt = 0;
  bool _preparing = false;
  Map<String, String> Function()? _headersBuilder;

  int _reconnectAttempts = 0;
  bool _manualDisconnect = true;
  SseConnectionState _state = SseConnectionState.disconnected;

  Stream<SseEvent> get events => _eventController.stream;
  Stream<SseConnectionState> get connectionStates => _stateController.stream;
  SseConnectionState get state => _state;
  bool get isConnected => _state == SseConnectionState.connected;
  int get reconnectAttempts => _reconnectAttempts;

  void _setState(SseConnectionState next) {
    if (_state == next) return;
    _state = next;
    if (!_stateController.isClosed) {
      _stateController.add(next);
    }
  }

  /// Abre (ou mantém aberta) a conexão SSE para a URL informada.
  ///
  /// [urlBuilder] é chamado a **cada** tentativa: no navegador a URL leva um
  /// bilhete de uso único, e repetir a anterior seria recusado.
  void connect({
    required FutureOr<Uri> Function() urlBuilder,
    Map<String, String> Function()? headersBuilder,
  }) {
    _urlBuilder = urlBuilder;
    _headersBuilder = headersBuilder;
    _manualDisconnect = false;
    _reconnectTimer?.cancel();
    _reconnectTimer = null;
    if (_transport != null || _preparing) return;
    _openTransport();
  }

  /// Reabre o stream imediatamente (ex.: mudança no conjunto de `interest`).
  void reconnectNow() {
    if (_manualDisconnect || _urlBuilder == null) return;
    _reconnectTimer?.cancel();
    _reconnectTimer = null;
    _closeTransport();
    _openTransport();
  }

  void _openTransport() {
    if (_manualDisconnect || _urlBuilder == null) return;
    _setState(
      _reconnectAttempts == 0
          ? SseConnectionState.connecting
          : SseConnectionState.reconnecting,
    );

    final attempt = ++_attempt;
    final FutureOr<Uri> url;
    try {
      url = _urlBuilder!();
    } catch (_) {
      _scheduleReconnect();
      return;
    }
    if (url is Uri) {
      _connectTransport(url);
      return;
    }
    _preparing = true;
    url.then(
      (ready) {
        if (attempt != _attempt) return;
        _preparing = false;
        _connectTransport(ready);
      },
      onError: (Object _) {
        if (attempt != _attempt) return;
        _preparing = false;
        _scheduleReconnect();
      },
    );
  }

  void _connectTransport(Uri url) {
    final transport = _transportFactory();
    _transport = transport;
    final headers = _headersBuilder?.call() ?? const <String, String>{};
    transport.connect(
      url: url,
      headers: headers,
      onOpen: () {
        if (_transport != transport) return;
        _reconnectAttempts = 0;
        _setState(SseConnectionState.connected);
      },
      onMessage: (rawData) {
        if (_transport != transport) return;
        final event = SseEvent.tryParseJson(rawData);
        if (event != null && !_eventController.isClosed) {
          _eventController.add(event);
        }
      },
      onError: (err) {
        if (_transport != transport) return;
        _closeTransport();
        // Recusada a credencial de antes, e não a atual: é uma queda comum.
        final refusedCurrent =
            isCredentialChanging?.call() != true &&
            mapEquals(headers, _headersBuilder?.call() ?? headers);
        if (err is SseHttpException && err.isUnauthorized && refusedCurrent) {
          _manualDisconnect = true;
          _reconnectTimer?.cancel();
          _reconnectTimer = null;
          _reconnectAttempts = 0;
          _setState(SseConnectionState.disconnected);
          onUnauthorized?.call();
          return;
        }
        if (!_manualDisconnect) {
          _scheduleReconnect();
        }
      },
    );
  }

  void _scheduleReconnect() {
    if (_reconnectTimer != null || _manualDisconnect) return;
    _setState(SseConnectionState.reconnecting);
    final delay = _backoffCalculator(_reconnectAttempts);
    _reconnectAttempts += 1;
    // Timer one-shot de reconexão após queda (AGENTS.md §9 — nunca Timer.periodic).
    _reconnectTimer = Timer(delay, () {
      _reconnectTimer = null;
      _openTransport();
    });
    if (_reconnectAttempts % sessionCheckAttempt == 0) {
      onOutageProlonged?.call();
    }
  }

  void _closeTransport() {
    _attempt++;
    _preparing = false;
    _transport?.close();
    _transport = null;
  }

  void disconnect() {
    _manualDisconnect = true;
    _reconnectTimer?.cancel();
    _reconnectTimer = null;
    _closeTransport();
    _reconnectAttempts = 0;
    _setState(SseConnectionState.disconnected);
  }

  void dispose() {
    disconnect();
    _eventController.close();
    _stateController.close();
  }
}
