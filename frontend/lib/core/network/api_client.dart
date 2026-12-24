import 'dart:async';
import 'dart:convert';

import 'package:dio/dio.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/legacy.dart';
import 'package:http/http.dart' as http;
import 'package:netmonitor_app/core/config/server_config.dart';
import 'package:netmonitor_app/core/network/client_failure_reporter.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';

/// Código de negócio retornado pelo backend quando falta credencial de dispositivo.
const String missingCredentialCode = 'missing_credential';

/// Mensagem padrão em PT-BR quando um equipamento remoto recusa login/senha (HTTP 401)
/// sem corpo detalhado.
const String defaultDeviceAuthRejectedMessage =
    'Usuário ou senha recusados pelo equipamento.';

/// Padrões de rotas onde um HTTP 401 indica falha de credencial no alvo remoto,
/// chave externa ou tentativa de login/setup — e NUNCA expiração do JWT da sessão NetMonitor.
final List<RegExp> _nonSession401Patterns = <RegExp>[
  RegExp(r'^/auth/(login|setup|magic-link|verify)(/|$)'),
  RegExp(r'^/devices/[^/]+/access(/|$)'),
  RegExp(r'^/devices/[^/]+/credentials(/|$)'),
  RegExp(r'^/devices/[^/]+/plugins(/|$)'),
  RegExp(r'^/logs/devices/[^/]+/provision'),
  RegExp(r'^/plugins(/|$)'),
  RegExp(r'^/plugin-(batches|runs|approvals)(/|$)'),
  RegExp(r'^/snmp(/|$)'),
  RegExp(r'^/(network-tools|tools)(/|$)'),
  RegExp(r'^/databases(/|$)'),
  RegExp(r'^/storages(/|$)'),
  RegExp(r'^/ai/(ollama|decider|providers)(/|$)'),
  RegExp(r'^/ai/settings/test'),
  RegExp(r'^/deploys(/|$)'),
];

/// Subconjunto de rotas cujo alvo direto é um equipamento gerenciado (SSH/Telnet/HTTP).
final List<RegExp> _deviceTargetAuthPatterns = <RegExp>[
  RegExp(r'^/devices/[^/]+/access(/|$)'),
  RegExp(r'^/devices/[^/]+/credentials(/|$)'),
  RegExp(r'^/devices/[^/]+/plugins(/|$)'),
  RegExp(r'^/logs/devices/[^/]+/provision'),
  RegExp(r'^/plugins(/|$)'),
  RegExp(r'^/(network-tools|tools)(/|$)'),
];

String _normalizeApiPath(String rawPath) {
  var clean = rawPath.trim();
  final queryIndex = clean.indexOf('?');
  if (queryIndex != -1) clean = clean.substring(0, queryIndex);
  final hashIndex = clean.indexOf('#');
  if (hashIndex != -1) clean = clean.substring(0, hashIndex);
  if (!clean.startsWith('/')) clean = '/$clean';
  if (clean == '/api') {
    clean = '/';
  } else if (clean.startsWith('/api/')) {
    clean = clean.substring(4);
  }
  return clean;
}

/// Retorna `true` se um HTTP 401 nesta rota nunca deve deslogar a sessão do operador.
bool isNonSession401Path(String rawPath) {
  final clean = _normalizeApiPath(rawPath);
  return _nonSession401Patterns.any((pattern) => pattern.hasMatch(clean));
}

bool _isDeviceTargetAuthPath(String rawPath) {
  final clean = _normalizeApiPath(rawPath);
  return _deviceTargetAuthPatterns.any((pattern) => pattern.hasMatch(clean));
}

bool _isGenericUnauthorizedText(String text) {
  final lower = text.trim().toLowerCase();
  return lower.isEmpty ||
      lower == 'unauthorized' ||
      lower == '401 unauthorized' ||
      lower == '401: unauthorized' ||
      lower == 'unauthenticated' ||
      lower == 'invalid credentials' ||
      lower == 'erro http 401' ||
      lower == 'erro http 401: unauthorized' ||
      lower.startsWith('<!doctype html') ||
      lower.startsWith('<html');
}

const Duration _defaultTimeout = Duration(seconds: 15);
const Duration _transferTimeout = Duration(minutes: 10);

/// Prazo de conexão de um pedido que pode esperar [responseTimeout].
///
/// No navegador, o `connectTimeout` do Dio não mede a conexão: ele cancela o
/// pedido se os **cabeçalhos** não chegarem no prazo. Sem acompanhar o prazo da
/// resposta, um `GET` (ou `POST` sem corpo) de 60 s caía sempre aos 15 s.
Duration connectTimeoutFor(Duration responseTimeout, {bool isWeb = kIsWeb}) {
  return isWeb && responseTimeout > _defaultTimeout
      ? responseTimeout
      : _defaultTimeout;
}

/// Páginas e textos prontos de proxy (Nginx, Traefik), que nada dizem a quem usa.
const Set<String> _proxyErrorTexts = <String>{
  'bad gateway',
  'service unavailable',
  'gateway timeout',
  'request entity too large',
  'payload too large',
};

bool _isProxyErrorBody(String body) {
  final text = body.trim().toLowerCase();
  return text.startsWith('<') || _proxyErrorTexts.contains(text);
}

String? _asText(Object? value) => value is String ? value : null;

/// O que dizer quando a resposta de erro não traz mensagem da central.
String? _messageForStatus(int statusCode) => switch (statusCode) {
  413 =>
    'O arquivo é maior do que o servidor (ou o proxy na frente dele) aceita.',
  502 || 503 || 504 =>
    'A central não está respondendo no momento (HTTP $statusCode). '
        'Ela pode estar reiniciando: tente de novo em instantes.',
  _ => null,
};

/// Nome do arquivo no `Content-Disposition` (RFC 6266): prefere `filename*`,
/// que preserva acentos, ao `filename` só ASCII.
String? filenameFromDisposition(String? disposition) {
  if (disposition == null) return null;
  final encoded = RegExp(
    r"filename\*\s*=\s*UTF-8''([^;]+)",
    caseSensitive: false,
  ).firstMatch(disposition)?.group(1);
  if (encoded != null) {
    try {
      return Uri.decodeComponent(encoded.trim());
    } catch (_) {
      // Codificação inválida: vale o `filename` simples.
    }
  }
  return RegExp(r'filename="?([^";]+)"?').firstMatch(disposition)?.group(1);
}

/// Token Bearer mantido em memória para o `ApiClient` e o `SseClient` sem ciclo com `AuthNotifier`.
final sessionTokenProvider = StateProvider<String?>((ref) => null);

/// Muda quando outra sessão começa (outra conta ou outro servidor).
final sessionEpochProvider = StateProvider<int>((ref) => 0);

/// Contador incrementado quando a API responde 401 em rota protegida.
final sessionExpiredSignalProvider = StateProvider<int>((ref) => 0);

/// A pessoa está trocando a própria senha: entre a central gravar a nova e a
/// resposta chegar, o token desta tela já não vale e o novo ainda não veio.
final passwordChangingProvider = StateProvider<bool>((ref) => false);

/// A central recusou a sessão desta tela (401). Quem a encerra é o
/// `AuthNotifier`, que antes confere se outra aba não a renovou.
void expireSession(Ref ref) {
  if (ref.read(passwordChangingProvider)) return;
  ref.read(sessionExpiredSignalProvider.notifier).state++;
}

@immutable
class ApiFieldError {
  const ApiFieldError({this.field, required this.message});

  final String? field;
  final String message;

  factory ApiFieldError.fromJson(Map<String, dynamic> json) {
    return ApiFieldError(
      field: _asText(json['field']),
      message: _asText(json['message']) ?? 'Valor inválido.',
    );
  }
}

@immutable
class ApiErrorPayload {
  const ApiErrorPayload({
    this.message,
    this.error,
    this.description,
    this.code,
    this.deviceId,
    this.transport,
    this.errors = const <ApiFieldError>[],
  });

  final String? message;
  final String? error;
  final String? description;
  final String? code;
  final int? deviceId;
  final String? transport;
  final List<ApiFieldError> errors;

  static ApiErrorPayload? tryFromDynamic(Object? raw) {
    if (raw is String && raw.trim().isNotEmpty) {
      try {
        final decoded = jsonDecode(raw);
        return tryFromDynamic(decoded);
      } catch (_) {
        return _isProxyErrorBody(raw)
            ? null
            : ApiErrorPayload(message: raw.trim());
      }
    }
    if (raw is! Map) return null;
    final json = Map<String, dynamic>.from(raw);
    final rawErrors = json['errors'];
    final fieldErrors = <ApiFieldError>[];
    if (rawErrors is List) {
      for (final item in rawErrors) {
        if (item is Map) {
          fieldErrors.add(
            ApiFieldError.fromJson(Map<String, dynamic>.from(item)),
          );
        }
      }
    }
    final rawDeviceId = json['deviceId'];
    return ApiErrorPayload(
      message: _asText(json['message']),
      error: _asText(json['error']),
      description: _asText(json['description']),
      code: _asText(json['code']),
      deviceId: rawDeviceId is num ? rawDeviceId.toInt() : null,
      transport: _asText(json['transport']),
      errors: List.unmodifiable(fieldErrors),
    );
  }
}

/// Erro estruturado de resposta HTTP (>= 400), espelhando `ApiError` do Vue.
class ApiException implements Exception {
  const ApiException({
    required this.message,
    required this.statusCode,
    this.payload,
  });

  final String message;
  final int statusCode;
  final ApiErrorPayload? payload;

  bool get isUnauthorized => statusCode == 401;
  bool get isForbidden => statusCode == 403;
  bool get isNotFound => statusCode == 404;
  bool get isConflict => statusCode == 409;
  bool get isMissingCredential => payload?.code == missingCredentialCode;
  String? get code => payload?.code;
  int? get deviceId => payload?.deviceId;
  String? get transport => payload?.transport;
  List<ApiFieldError> get fieldErrors =>
      payload?.errors ?? const <ApiFieldError>[];

  String? fieldError(String field) {
    for (final err in fieldErrors) {
      if (err.field == field) return err.message;
    }
    return null;
  }

  @override
  String toString() => message;
}

/// Erro de rede ou timeout antes de receber resposta HTTP.
class NetworkException implements Exception {
  const NetworkException([this.message = 'Falha de conexão com o servidor.'])
    : timedOut = false;

  /// O navegador desistiu de esperar: a central pode ter concluído o pedido.
  NetworkException.timeout(Duration limit)
    : message = 'O servidor não respondeu em ${limit.inSeconds} s.',
      timedOut = true;

  final String message;
  final bool timedOut;

  @override
  String toString() => message;
}

/// Requisição que terminou sem resposta, do jeito que o navegador a viu.
@immutable
class ClientFailure {
  const ClientFailure({
    required this.method,
    required this.path,
    required this.timedOut,
    required this.elapsed,
  });

  final String method;
  final String path;
  final bool timedOut;
  final Duration elapsed;
}

/// Cabeçalho com o código que liga a resposta de erro à linha do log.
const String incidentHeader = 'x-incident-id';

/// Cabeçalho em que a central devolve o token renovado da sessão em uso.
const String renewedTokenHeader = 'x-session-token';

/// A mensagem com o código do incidente, quando o corpo ainda não o cita (o
/// 500 já vem com ele; 502/503/504 trazem só o cabeçalho).
String withIncidentCode(String message, String? incident) {
  final code = incident?.trim() ?? '';
  if (code.isEmpty || message.contains(code)) return message;
  return '$message (incidente $code)';
}

/// Rota em que a central recebe os avisos — que nunca se avisam a si mesmos.
const String clientFailuresPath = '/me/client-failures';

/// Onde se pede o bilhete que abre um stream no navegador.
const String streamTicketPath = '/auth/stream-ticket';

/// Rotas cuja falha de rede não vira aviso: a do próprio aviso, e a do bilhete,
/// que se repete a cada tentativa de reconexão durante uma queda.
const Set<String> _unreportedPaths = <String>{
  clientFailuresPath,
  streamTicketPath,
};

@immutable
class DownloadResult {
  const DownloadResult({
    required this.bytes,
    required this.contentType,
    this.filename,
  });

  final Uint8List bytes;
  final String contentType;
  final String? filename;
}

/// Resultado da drenagem de linhas NDJSON completas (`frontend/src/services/ndjson.ts`).
@immutable
class NdjsonDrainResult {
  const NdjsonDrainResult({required this.events, required this.remainder});

  final List<Map<String, dynamic>> events;
  final String remainder;
}

/// Consome apenas linhas completas de um fluxo NDJSON sem perder objetos partidos entre chunks.
NdjsonDrainResult drainNdjson(String buffer, {bool isFinal = false}) {
  final lines = buffer.split(RegExp(r'\r?\n'));
  final remainder = isFinal ? '' : (lines.isNotEmpty ? lines.removeLast() : '');
  final events = <Map<String, dynamic>>[];

  for (final line in lines) {
    final trimmed = line.trim();
    if (trimmed.isEmpty) continue;
    try {
      final decoded = jsonDecode(trimmed);
      if (decoded is Map) {
        events.add(Map<String, dynamic>.from(decoded));
      }
    } catch (_) {
      // Ignora linhas corrompidas ou parciais no fechamento sem derrubar o stream.
    }
  }

  return NdjsonDrainResult(events: events, remainder: remainder);
}

/// Cliente HTTP centralizado com Dio (REST, upload, download) + `http` (NDJSON/SSE POST).
class ApiClient {
  ApiClient({
    required this.baseUrlProvider,
    required this.tokenProvider,
    required this.onUnauthorized,
    this.onNetworkFailure,
    this.onSessionRenewed,
    this.sessionEpoch,
    this.isWeb = kIsWeb,
    Dio? dio,
  }) : _dio =
           dio ??
           Dio(
             BaseOptions(
               connectTimeout: _defaultTimeout,
               receiveTimeout: _defaultTimeout,
               sendTimeout: _defaultTimeout,
               headers: const <String, String>{'Accept': 'application/json'},
               validateStatus: (_) => true,
             ),
           ) {
    _dio.interceptors.add(
      InterceptorsWrapper(
        onRequest: (options, handler) {
          final token = tokenProvider();
          if (token != null && token.isNotEmpty) {
            options.headers['Authorization'] = 'Bearer $token';
          }
          handler.next(options);
        },
      ),
    );
  }

  final String Function() baseUrlProvider;
  final String? Function() tokenProvider;
  final VoidCallback onUnauthorized;

  /// Chamado quando uma requisição termina sem resposta (ver [ClientFailure]).
  final void Function(ClientFailure failure)? onNetworkFailure;

  /// Chamado com o token renovado que a central mandou na resposta.
  final void Function(String token)? onSessionRenewed;

  /// Qual sessão está aberta (ver [_ofThisSession]).
  final int Function()? sessionEpoch;
  final bool isWeb;
  final Dio _dio;

  String _buildUrl(String path) {
    final normalizedPath = path.startsWith('/') ? path : '/$path';
    return '${baseUrlProvider()}$normalizedPath';
  }

  String _normalizeWhitespace(String text) {
    return text.replaceAll(RegExp(r'[ \t]{2,}'), ' ').trim();
  }

  String? _extractPayloadMessage(ApiErrorPayload? payload) {
    if (payload?.message != null && payload!.message!.trim().isNotEmpty) {
      return _normalizeWhitespace(payload.message!);
    }
    if (payload?.description != null &&
        payload!.description!.trim().isNotEmpty) {
      final desc = _normalizeWhitespace(payload.description!);
      if (payload.error != null && payload.error!.trim().isNotEmpty) {
        final err = _normalizeWhitespace(payload.error!);
        if (err.toLowerCase() != desc.toLowerCase() &&
            !_isGenericUnauthorizedText(err)) {
          return '$err: $desc';
        }
      }
      return desc;
    }
    if (payload?.error != null && payload!.error!.trim().isNotEmpty) {
      return _normalizeWhitespace(payload.error!);
    }
    if (payload != null && payload.errors.isNotEmpty) {
      return payload.errors
          .map((e) => _normalizeWhitespace(e.message))
          .join(', ');
    }
    return null;
  }

  String _extractErrorMessage(
    int statusCode,
    String? statusMessage,
    ApiErrorPayload? payload, {
    String? path,
  }) {
    final payloadMessage = _extractPayloadMessage(payload);
    if (statusCode == 401 && path != null && _isDeviceTargetAuthPath(path)) {
      if (payloadMessage == null ||
          _isGenericUnauthorizedText(payloadMessage)) {
        return defaultDeviceAuthRejectedMessage;
      }
    }
    if (payloadMessage != null && payloadMessage.isNotEmpty) {
      return payloadMessage;
    }
    final known = _messageForStatus(statusCode);
    if (known != null) return known;
    return 'Erro HTTP $statusCode${statusMessage != null && statusMessage.isNotEmpty ? ': $statusMessage' : ''}';
  }

  bool _isSessionGuardMessage(String combined) {
    return combined.contains('não autenticado') ||
        combined.contains('nao autenticado') ||
        combined.contains('usuário está desativado') ||
        combined.contains('usuario esta desativado') ||
        combined.contains('sessão expirada') ||
        combined.contains('sessao expirada');
  }

  bool _shouldExpireSessionOn401(String path, ApiErrorPayload? payload) {
    final isPublicAuthPath = RegExp(
      r'^/auth/(login|setup|magic-link|verify)(/|$)',
    ).hasMatch(path);
    if (isPublicAuthPath) {
      return false;
    }
    final combined = <String?>[
      payload?.message,
      payload?.description,
      payload?.error,
    ].whereType<String>().join(' ').toLowerCase();
    // Resposta explícita do guard JWT do NetMonitor sempre invalida a sessão,
    // mesmo em rotas cujo prefixo também conversa com equipamentos/serviços.
    if (_isSessionGuardMessage(combined)) {
      return true;
    }
    if (isNonSession401Path(path)) {
      return false;
    }
    final code = payload?.code?.toLowerCase();
    if (code == 'auth_failed' ||
        code == 'invalid_credentials' ||
        code == missingCredentialCode) {
      return false;
    }
    if (combined.contains('equipamento') ||
        combined.contains('chave de api') ||
        combined.contains('token do github') ||
        combined.contains('assinatura do github')) {
      return false;
    }
    return true;
  }

  ApiException _buildApiException(
    int statusCode,
    String? statusMessage,
    String path,
    Object? rawData, {
    String? incident,
    required String? sentToken,
  }) {
    final normalizedPath = _normalizeApiPath(path);
    final payload = ApiErrorPayload.tryFromDynamic(rawData);
    // Só a sessão que fez o pedido expira: um 401 atrasado, de antes de entrar
    // de novo ou de trocar de servidor, não derruba a sessão atual.
    if (statusCode == 401 &&
        sentToken == tokenProvider() &&
        _shouldExpireSessionOn401(normalizedPath, payload)) {
      onUnauthorized();
    }
    return ApiException(
      message: withIncidentCode(
        _extractErrorMessage(
          statusCode,
          statusMessage,
          payload,
          path: normalizedPath,
        ),
        incident,
      ),
      statusCode: statusCode,
      payload: payload,
    );
  }

  T _handleResponse<T>(
    Response<dynamic> response,
    String path,
    String? sentToken,
  ) {
    final renewed = response.headers.value(renewedTokenHeader);
    // Só a sessão que fez o pedido se renova: quem já saiu não volta.
    if (renewed != null && renewed.isNotEmpty && sentToken == tokenProvider()) {
      onSessionRenewed?.call(renewed);
    }
    final statusCode = response.statusCode ?? 0;
    if (statusCode < 200 || statusCode >= 300) {
      throw _buildApiException(
        statusCode,
        response.statusMessage,
        path,
        response.data,
        incident: response.headers.value(incidentHeader),
        sentToken: sentToken,
      );
    }

    if (statusCode == 204 || response.data == null) {
      return _emptyOrCast<T>();
    }

    final data = response.data;
    if (data is String) {
      if (data.trim().isEmpty) return _emptyOrCast<T>();
      if (T == String) return data as T;
      try {
        final decoded = jsonDecode(data);
        if (decoded == null) return _emptyOrCast<T>();
        return decoded as T;
      } on FormatException {
        if (data is T) return data as T;
        throw const FormatException(
          'A resposta não veio da central NetMonitor. Confira o endereço do '
          'servidor e se há um proxy ou portal de acesso no caminho.',
        );
      }
    }
    return data as T;
  }

  T _emptyOrCast<T>() {
    if (<String, dynamic>{} is T) {
      return <String, dynamic>{} as T;
    }
    if (<dynamic>[] is T) {
      return <dynamic>[] as T;
    }
    if ('' is T) {
      return '' as T;
    }
    return null as T;
  }

  /// A resposta de um pedido da sessão anterior não chega a ninguém: quem
  /// esperava não existe mais, e tanto o dado quanto o erro (um servidor antigo
  /// fora do ar) apareceriam na tela da conta que entrou depois.
  Future<T> _ofThisSession<T>(Future<T> request) {
    final epoch = sessionEpoch?.call();
    final completer = Completer<T>();
    bool current() => epoch == sessionEpoch?.call();
    request.then(
      (value) {
        if (current()) completer.complete(value);
      },
      onError: (Object err, StackTrace stack) {
        if (current()) completer.completeError(err, stack);
      },
    );
    return completer.future;
  }

  Future<T> _runRequest<T>(
    String method,
    String path,
    Future<Response<dynamic>> Function(String url) executor,
  ) => _ofThisSession<T>(_perform<T>(method, path, executor));

  Future<T> _perform<T>(
    String method,
    String path,
    Future<Response<dynamic>> Function(String url) executor,
  ) async {
    final watch = Stopwatch()..start();
    final sentToken = tokenProvider();
    try {
      final response = await executor(_buildUrl(path));
      return _handleResponse<T>(response, path, sentToken);
    } on ApiException {
      rethrow;
    } on DioException catch (err) {
      if (err.type == DioExceptionType.cancel) rethrow;
      if (err.response != null) {
        throw _buildApiException(
          err.response!.statusCode ?? 500,
          err.response!.statusMessage,
          path,
          err.response!.data,
          incident: err.response!.headers.value(incidentHeader),
          sentToken: sentToken,
        );
      }
      throw _networkFailure(method, path, err, watch.elapsed);
    }
  }

  /// Traduz a falha sem resposta e avisa quem registra (a central).
  NetworkException _networkFailure(
    String method,
    String path,
    DioException err,
    Duration elapsed,
  ) {
    final timedOut = switch (err.type) {
      DioExceptionType.connectionTimeout ||
      DioExceptionType.sendTimeout ||
      DioExceptionType.receiveTimeout => true,
      _ => false,
    };
    final apiPath = _normalizeApiPath(path);
    if (!_unreportedPaths.contains(apiPath)) {
      onNetworkFailure?.call(
        ClientFailure(
          method: method,
          path: apiPath,
          timedOut: timedOut,
          elapsed: elapsed,
        ),
      );
    }
    if (!timedOut) return const NetworkException();
    final limit = switch (err.type) {
      DioExceptionType.connectionTimeout => err.requestOptions.connectTimeout,
      DioExceptionType.sendTimeout => err.requestOptions.sendTimeout,
      _ => err.requestOptions.receiveTimeout,
    };
    return NetworkException.timeout(limit ?? elapsed);
  }

  Options _jsonOptions({Duration? timeout}) {
    final limit = timeout ?? _defaultTimeout;
    return Options(
      contentType: Headers.jsonContentType,
      connectTimeout: connectTimeoutFor(limit, isWeb: isWeb),
      receiveTimeout: limit,
      sendTimeout: limit,
    );
  }

  Future<T> get<T>(
    String path, {
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    CancelToken? cancelToken,
  }) {
    return _runRequest<T>(
      'GET',
      path,
      (url) => _dio.get<dynamic>(
        url,
        queryParameters: queryParameters,
        options: _jsonOptions(timeout: timeout),
        cancelToken: cancelToken,
      ),
    );
  }

  Future<T> post<T>(
    String path, {
    Object? data,
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    CancelToken? cancelToken,
  }) {
    return _runRequest<T>(
      'POST',
      path,
      (url) => _dio.post<dynamic>(
        url,
        data: data,
        queryParameters: queryParameters,
        options: _jsonOptions(timeout: timeout),
        cancelToken: cancelToken,
      ),
    );
  }

  Future<T> put<T>(
    String path, {
    Object? data,
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    CancelToken? cancelToken,
  }) {
    return _runRequest<T>(
      'PUT',
      path,
      (url) => _dio.put<dynamic>(
        url,
        data: data,
        queryParameters: queryParameters,
        options: _jsonOptions(timeout: timeout),
        cancelToken: cancelToken,
      ),
    );
  }

  Future<T> patch<T>(
    String path, {
    Object? data,
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    CancelToken? cancelToken,
  }) {
    return _runRequest<T>(
      'PATCH',
      path,
      (url) => _dio.patch<dynamic>(
        url,
        data: data,
        queryParameters: queryParameters,
        options: _jsonOptions(timeout: timeout),
        cancelToken: cancelToken,
      ),
    );
  }

  Future<T> delete<T>(
    String path, {
    Object? data,
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    CancelToken? cancelToken,
  }) {
    return _runRequest<T>(
      'DELETE',
      path,
      (url) => _dio.delete<dynamic>(
        url,
        data: data,
        queryParameters: queryParameters,
        options: _jsonOptions(timeout: timeout),
        cancelToken: cancelToken,
      ),
    );
  }

  /// Alias explícito para POST de bytes crus (backup preview/restore, speedtest LAN upload).
  Future<T> postRawBytes<T>(
    String path,
    Uint8List bytes, {
    String contentType = 'application/octet-stream',
    ProgressCallback? onSendProgress,
    CancelToken? cancelToken,
  }) => uploadRaw<T>(
    path,
    bytes,
    contentType: contentType,
    onSendProgress: onSendProgress,
    cancelToken: cancelToken,
  );

  /// Envia corpo binário cru (paridade com `apiService.upload` do Vue).
  Future<T> uploadRaw<T>(
    String path,
    Uint8List bytes, {
    String contentType = 'application/octet-stream',
    ProgressCallback? onSendProgress,
    CancelToken? cancelToken,
  }) {
    return _runRequest<T>(
      'POST',
      path,
      (url) => _dio.post<dynamic>(
        url,
        data: bytes,
        onSendProgress: onSendProgress,
        cancelToken: cancelToken,
        options: Options(
          contentType: contentType,
          sendTimeout: _transferTimeout,
          receiveTimeout: _transferTimeout,
        ),
      ),
    );
  }

  /// Envia payload `multipart/form-data`.
  Future<T> uploadMultipart<T>(
    String path,
    FormData formData, {
    ProgressCallback? onSendProgress,
    CancelToken? cancelToken,
  }) {
    return _runRequest<T>(
      'POST',
      path,
      (url) => _dio.post<dynamic>(
        url,
        data: formData,
        onSendProgress: onSendProgress,
        cancelToken: cancelToken,
        options: Options(
          sendTimeout: _transferTimeout,
          receiveTimeout: _transferTimeout,
        ),
      ),
    );
  }

  /// Baixa arquivo binário com progresso e detecção de `Content-Disposition`.
  Future<DownloadResult> downloadBytes(
    String path, {
    Map<String, dynamic>? queryParameters,
    ProgressCallback? onReceiveProgress,
    CancelToken? cancelToken,
  }) async {
    final watch = Stopwatch()..start();
    final sentToken = tokenProvider();
    try {
      final response = await _dio.get<List<int>>(
        _buildUrl(path),
        queryParameters: queryParameters,
        onReceiveProgress: onReceiveProgress,
        cancelToken: cancelToken,
        options: Options(
          responseType: ResponseType.bytes,
          connectTimeout: connectTimeoutFor(_transferTimeout, isWeb: isWeb),
          receiveTimeout: _transferTimeout,
        ),
      );
      final statusCode = response.statusCode ?? 0;
      if (statusCode < 200 || statusCode >= 300) {
        final rawText = response.data != null
            ? utf8.decode(response.data!, allowMalformed: true)
            : null;
        throw _buildApiException(
          statusCode,
          response.statusMessage,
          path,
          rawText,
          incident: response.headers.value(incidentHeader),
          sentToken: sentToken,
        );
      }

      final contentType =
          response.headers.value('content-type') ?? 'application/octet-stream';
      return DownloadResult(
        bytes: Uint8List.fromList(response.data ?? const <int>[]),
        contentType: contentType,
        filename: filenameFromDisposition(
          response.headers.value('content-disposition'),
        ),
      );
    } on ApiException {
      rethrow;
    } on DioException catch (err) {
      if (err.type == DioExceptionType.cancel) rethrow;
      throw _networkFailure('GET', path, err, watch.elapsed);
    }
  }

  /// POST com resposta em streaming NDJSON (Chat IA, varreduras, pull de modelos).
  Stream<Map<String, dynamic>> streamNdjson(
    String path, {
    Object? body,
    void Function(VoidCallback cancel)? onCancelAvailable,
  }) async* {
    final client = http.Client();
    onCancelAvailable?.call(client.close);

    try {
      final request = http.Request('POST', Uri.parse(_buildUrl(path)))
        ..headers['Content-Type'] = 'application/json'
        ..headers['Accept'] = 'application/x-ndjson, application/json';

      final token = tokenProvider();
      if (token != null && token.isNotEmpty) {
        request.headers['Authorization'] = 'Bearer $token';
      }
      if (body != null) {
        request.body = jsonEncode(body);
      }

      final response = await client.send(request);
      if (response.statusCode < 200 || response.statusCode >= 300) {
        final errorBody = await response.stream.bytesToString();
        throw _buildApiException(
          response.statusCode,
          response.reasonPhrase,
          path,
          errorBody,
          incident: response.headers[incidentHeader],
          sentToken: token,
        );
      }

      var buffer = '';
      await for (final chunk in response.stream.transform(utf8.decoder)) {
        buffer += chunk;
        final drained = drainNdjson(buffer);
        buffer = drained.remainder;
        for (final event in drained.events) {
          yield event;
        }
      }
      if (buffer.trim().isNotEmpty) {
        final drained = drainNdjson(buffer, isFinal: true);
        for (final event in drained.events) {
          yield event;
        }
      }
    } on ApiException {
      rethrow;
    } catch (err) {
      if (err is http.ClientException) {
        throw const NetworkException();
      }
      rethrow;
    } finally {
      client.close();
    }
  }

  /// POST com resposta `text/event-stream` (`data: {...}` — paridade com `sseReader.ts`).
  Stream<Map<String, dynamic>> streamSsePost(
    String path, {
    Object? body,
    void Function(VoidCallback cancel)? onCancelAvailable,
  }) async* {
    final client = http.Client();
    onCancelAvailable?.call(client.close);

    try {
      final request = http.Request('POST', Uri.parse(_buildUrl(path)))
        ..headers['Content-Type'] = 'application/json'
        ..headers['Accept'] = 'text/event-stream';

      final token = tokenProvider();
      if (token != null && token.isNotEmpty) {
        request.headers['Authorization'] = 'Bearer $token';
      }
      if (body != null) {
        request.body = jsonEncode(body);
      }

      final response = await client.send(request);
      if (response.statusCode < 200 || response.statusCode >= 300) {
        final errorBody = await response.stream.bytesToString();
        throw _buildApiException(
          response.statusCode,
          response.reasonPhrase,
          path,
          errorBody,
          incident: response.headers[incidentHeader],
          sentToken: token,
        );
      }

      final parser = SseLineParser();
      await for (final chunk in response.stream.transform(utf8.decoder)) {
        for (final rawPayload in parser.feed(chunk)) {
          final parsed = _parseSseJsonPayload(rawPayload);
          if (parsed != null) yield parsed;
        }
      }
      for (final rawPayload in parser.flush()) {
        final parsed = _parseSseJsonPayload(rawPayload);
        if (parsed != null) yield parsed;
      }
    } on ApiException {
      rethrow;
    } catch (err) {
      if (err is http.ClientException) {
        throw const NetworkException();
      }
      rethrow;
    } finally {
      client.close();
    }
  }

  Map<String, dynamic>? _parseSseJsonPayload(String rawPayload) {
    final trimmed = rawPayload.trim();
    if (trimmed.isEmpty) return null;
    try {
      final decoded = jsonDecode(trimmed);
      return decoded is Map ? Map<String, dynamic>.from(decoded) : null;
    } catch (_) {
      return null;
    }
  }
}

final Provider<ApiClient> apiClientProvider = Provider<ApiClient>((ref) {
  return ApiClient(
    baseUrlProvider: () => ref.read(serverConfigProvider).apiBaseUrl,
    tokenProvider: () => ref.read(sessionTokenProvider),
    sessionEpoch: () => ref.read(sessionEpochProvider),
    onUnauthorized: () => expireSession(ref),
    onSessionRenewed: (token) =>
        ref.read(sessionTokenProvider.notifier).state = token,
    onNetworkFailure: (failure) =>
        ref.read(clientFailureReporterProvider).report(failure),
  );
});
