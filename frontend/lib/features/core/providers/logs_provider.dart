import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/utils/debouncer.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/core/utils/latest_request.dart';
import 'package:netmonitor_app/features/core/models/log_models.dart';

const int _liveTailMaxLines = 5000;

/// Teto de linhas do arquivo exportado (`MAX_EXPORT_LIMIT` no servidor).
const int logExportMaxLines = 10000;

@immutable
class LogsState {
  const LogsState({
    this.filters = const LogFilters(),
    this.entries = const <LogEntry>[],
    this.templates = const <String, LogTemplateInfo>{},
    this.sources = const <LogSourceEntry>[],
    this.unknownCount = 0,
    this.nat,
    this.metrics = const LogIngestMetrics(),
    this.sourcesError,
    this.setupGuide,
    this.nextCursor,
    this.hasMore = false,
    this.loading = false,
    this.loadingMore = false,
    this.tailing = false,
    this.tailReconnecting = false,
    this.error,
  });

  final LogFilters filters;
  final List<LogEntry> entries;
  final Map<String, LogTemplateInfo> templates;
  final List<LogSourceEntry> sources;
  final int unknownCount;
  final LogNatDiagnostics? nat;
  final LogIngestMetrics metrics;
  final String? sourcesError;
  final SetupGuide? setupGuide;
  final String? nextCursor;
  final bool hasMore;
  final bool loading;
  final bool loadingMore;
  final bool tailing;

  /// O ao vivo está ligado, mas a conexão caiu e está voltando: silêncio aqui
  /// não quer dizer que nada aconteceu.
  final bool tailReconnecting;
  final String? error;

  bool get natMasking => (nat?.unresolvedMaskedCount ?? 0) > 0;

  LogTemplateInfo? templateOf(LogEntry entry) =>
      entry.templateHash != null ? templates[entry.templateHash!] : null;

  LogsState copyWith({
    LogFilters? filters,
    List<LogEntry>? entries,
    Map<String, LogTemplateInfo>? templates,
    List<LogSourceEntry>? sources,
    int? unknownCount,
    LogNatDiagnostics? nat,
    LogIngestMetrics? metrics,
    String? sourcesError,
    bool clearSourcesError = false,
    SetupGuide? setupGuide,
    String? nextCursor,
    bool clearNextCursor = false,
    bool? hasMore,
    bool? loading,
    bool? loadingMore,
    bool? tailing,
    bool? tailReconnecting,
    String? error,
    bool clearError = false,
  }) {
    return LogsState(
      filters: filters ?? this.filters,
      entries: entries ?? this.entries,
      templates: templates ?? this.templates,
      sources: sources ?? this.sources,
      unknownCount: unknownCount ?? this.unknownCount,
      nat: nat ?? this.nat,
      metrics: metrics ?? this.metrics,
      sourcesError: clearSourcesError
          ? null
          : (sourcesError ?? this.sourcesError),
      setupGuide: setupGuide ?? this.setupGuide,
      nextCursor: clearNextCursor ? null : (nextCursor ?? this.nextCursor),
      hasMore: hasMore ?? this.hasMore,
      loading: loading ?? this.loading,
      loadingMore: loadingMore ?? this.loadingMore,
      tailing: tailing ?? this.tailing,
      tailReconnecting: tailReconnecting ?? this.tailReconnecting,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

/// Uma página de `GET /api/logs`.
class _LogPage {
  const _LogPage({
    required this.entries,
    required this.templates,
    required this.nextCursor,
    required this.hasMore,
  });

  final List<LogEntry> entries;
  final List<LogTemplateInfo> templates;
  final String? nextCursor;
  final bool hasMore;

  factory _LogPage.fromJson(Map<String, dynamic> raw) {
    final meta = raw['meta'] is Map
        ? asJsonMap(raw['meta'])
        : const <String, dynamic>{};
    final templates = raw['templates'];
    return _LogPage(
      entries: asJsonList<LogEntry>(raw['data'], LogEntry.fromJson),
      templates: templates is List
          ? templates
                .map(LogTemplateInfo.tryFromJson)
                .whereType<LogTemplateInfo>()
                .toList(growable: false)
          : const <LogTemplateInfo>[],
      nextCursor: meta['nextCursor'] as String?,
      hasMore: meta['hasMore'] == true,
    );
  }
}

class LogsNotifier extends Notifier<LogsState> {
  SseClient? _tailClient;
  StreamSubscription<SseEvent>? _tailSub;
  StreamSubscription<SseConnectionState>? _tailStateSub;

  final LatestRequest _listRequest = LatestRequest();
  final Debouncer _searchDebounce = Debouncer();

  /// Os filtros a que as linhas da tela pertencem.
  LogFilters? _loadedFilters;
  bool _catchingUp = false;

  @override
  LogsState build() {
    _loadedFilters = null;
    _catchingUp = false;
    ref.onDispose(() {
      _searchDebounce.cancel();
      _closeTail();
    });
    return const LogsState();
  }

  Map<String, dynamic> _filterParams() {
    final f = state.filters;
    return <String, dynamic>{
      if (f.deviceId != null) 'deviceId': f.deviceId,
      if (f.severity != null) 'severity': f.severity,
      if (f.hours != null)
        'from': DateTime.now()
            .toUtc()
            .subtract(Duration(hours: f.hours!))
            .toIso8601String(),
      if (f.search.trim().isNotEmpty) 'q': f.search.trim(),
      if (f.category != null && f.category!.isNotEmpty) 'category': f.category,
    };
  }

  Future<_LogPage> _requestPage({String? cursor}) async {
    final raw = await ref
        .read(apiClientProvider)
        .get<Map<String, dynamic>>(
          '/logs',
          queryParameters: <String, dynamic>{
            'limit': 100,
            'cursor': ?cursor,
            ..._filterParams(),
          },
        );
    return _LogPage.fromJson(raw);
  }

  Map<String, LogTemplateInfo> _withTemplates(_LogPage page) =>
      <String, LogTemplateInfo>{
        ...state.templates,
        for (final info in page.templates) info.templateHash: info,
      };

  Future<void> fetchLogs({bool reset = true}) async {
    if (reset) {
      state = state.copyWith(
        loading: true,
        loadingMore: false,
        clearError: true,
      );
    } else {
      if (!state.hasMore ||
          state.loading ||
          state.loadingMore ||
          state.nextCursor == null) {
        return;
      }
      state = state.copyWith(loadingMore: true, clearError: true);
    }

    final ticket = _listRequest.begin();
    final filters = state.filters;
    try {
      final page = await _requestPage(cursor: reset ? null : state.nextCursor);
      if (!_listRequest.isCurrent(ticket)) return;
      _loadedFilters = filters;
      state = state.copyWith(
        entries: reset
            ? page.entries
            : <LogEntry>[...state.entries, ...page.entries],
        templates: _withTemplates(page),
        nextCursor: page.nextCursor,
        clearNextCursor: page.nextCursor == null,
        hasMore: page.hasMore,
        loading: false,
        loadingMore: false,
      );
    } catch (err) {
      if (!_listRequest.isCurrent(ticket)) return;
      // As linhas de outro filtro não ficam na tela como se fossem deste.
      final stale = reset && !identical(_loadedFilters, filters);
      state = state.copyWith(
        entries: stale ? const <LogEntry>[] : null,
        hasMore: stale ? false : null,
        clearNextCursor: stale,
        loading: false,
        loadingMore: false,
        error: describeError(err),
      );
    }
  }

  Future<void> applyFilters(LogFilters next) async {
    _searchDebounce.cancel();
    _closeTail();
    final otherDevice = next.deviceId != state.filters.deviceId;
    state = state.copyWith(
      filters: next,
      entries: otherDevice ? const <LogEntry>[] : null,
      hasMore: otherDevice ? false : null,
      clearNextCursor: otherDevice,
    );
    await fetchLogs(reset: true);
    if (state.tailing) _openTail();
  }

  /// A busca espera a digitação parar: uma consulta por palavra, não por tecla.
  void searchChanged(String text) => _searchDebounce.run(
    () => applyFilters(state.filters.copyWith(search: text)),
  );

  Future<void> clearFilters() => applyFilters(const LogFilters());

  void applyTemplateClassified(Map<String, dynamic> data) {
    final info = LogTemplateInfo.tryFromJson(data);
    if (info == null) return;
    state = state.copyWith(
      templates: <String, LogTemplateInfo>{
        ...state.templates,
        info.templateHash: info,
      },
    );
  }

  Future<String?> confirmTemplate(String templateHash, String category) async {
    try {
      final raw = await ref
          .read(apiClientProvider)
          .put<Map<String, dynamic>>(
            '/logs/templates/$templateHash',
            data: <String, dynamic>{'category': category},
          );
      applyTemplateClassified(raw);
      return null;
    } catch (err) {
      return describeError(err);
    }
  }

  /// Liga o acompanhamento ao vivo (`GET /api/logs/stream`, zero polling).
  void startTail() {
    if (state.tailing && _tailClient != null) return;
    state = state.copyWith(tailing: true);
    _openTail();
  }

  void _openTail() {
    if (_tailClient != null) return;
    final f = state.filters;
    final client = ref
        .read(sseServiceProvider.notifier)
        .openCustomStream(
          path: '/logs/stream',
          queryParameters: <String, String>{
            if (f.deviceId != null) 'deviceId': '${f.deviceId}',
            if (f.severity != null) 'severity': '${f.severity}',
            if (f.search.trim().isNotEmpty) 'q': f.search.trim(),
            if (f.category != null && f.category!.isNotEmpty)
              'category': f.category!,
          },
        );
    _tailClient = client;
    _tailSub = client.events.listen(_onTailEvent);
    _tailStateSub = client.connectionStates.listen((connection) {
      switch (connection) {
        case SseConnectionState.connected:
          state = state.copyWith(tailReconnecting: false);
        case SseConnectionState.reconnecting:
          state = state.copyWith(tailReconnecting: true);
        case SseConnectionState.disconnected:
          stopTail();
        case SseConnectionState.connecting:
          break;
      }
    });
  }

  void _onTailEvent(SseEvent event) {
    // Primeiro quadro de cada conexão e aviso de rajada perdida: o que chegou
    // sem ninguém ouvir está na paginação.
    if (event.type == 'stream:connected' || event.type == 'stream:resync') {
      _catchUp();
      return;
    }
    final entry = LogEntry.fromJson(event.data);
    if (entry.id == 0 && entry.message.isEmpty) return;
    if (state.entries.any((e) => e.id == entry.id && entry.id != 0)) return;
    state = state.copyWith(
      entries: _capped(<LogEntry>[entry, ...state.entries]),
    );
  }

  static List<LogEntry> _capped(List<LogEntry> entries) =>
      entries.length > _liveTailMaxLines
      ? entries.sublist(0, _liveTailMaxLines)
      : entries;

  /// Junta à lista o que chegou entre a última linha conhecida e agora.
  Future<void> _catchUp() async {
    if (_catchingUp || state.loading) return;
    _catchingUp = true;
    final filters = state.filters;
    final newestKnown = state.entries.fold<int>(
      0,
      (newest, e) => e.id > newest ? e.id : newest,
    );
    try {
      final page = await _requestPage();
      if (!identical(filters, state.filters) || page.entries.isEmpty) return;
      // A página não alcançou o que já estava na tela: juntar as duas deixaria
      // um buraco no meio, então a lista recomeça nela.
      final reachesKnown =
          newestKnown > 0 &&
          (!page.hasMore || page.entries.last.id <= newestKnown);
      if (!reachesKnown) _listRequest.invalidate();
      final byId = <int, LogEntry>{
        for (final e in state.entries)
          if (reachesKnown || e.id > newestKnown) e.id: e,
        for (final e in page.entries) e.id: e,
      };
      state = state.copyWith(
        entries: _capped(
          byId.values.toList()..sort((a, b) => b.id.compareTo(a.id)),
        ),
        templates: _withTemplates(page),
        nextCursor: reachesKnown ? null : page.nextCursor,
        clearNextCursor: !reachesKnown && page.nextCursor == null,
        hasMore: reachesKnown ? null : page.hasMore,
        loadingMore: reachesKnown ? null : false,
      );
    } catch (err) {
      if (!identical(filters, state.filters)) return;
      state = state.copyWith(
        error: 'Pode faltar linha na lista: ${describeError(err)}',
      );
    } finally {
      _catchingUp = false;
    }
  }

  void stopTail() {
    _closeTail();
    if (state.tailing || state.tailReconnecting) {
      state = state.copyWith(tailing: false, tailReconnecting: false);
    }
  }

  /// Fecha o stream sem tocar no `state` (seguro no `onDispose`).
  void _closeTail() {
    _tailSub?.cancel();
    _tailStateSub?.cancel();
    _tailClient?.dispose();
    _tailSub = null;
    _tailStateSub = null;
    _tailClient = null;
  }

  void toggleTail() {
    if (state.tailing) {
      stopTail();
    } else {
      startTail();
    }
  }

  Future<void> fetchSources() async {
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<Map<String, dynamic>>('/logs/sources');
      state = state.copyWith(
        sources: asJsonList<LogSourceEntry>(
          raw['data'],
          LogSourceEntry.fromJson,
        ),
        unknownCount: parseIntOrNull(raw['unknownCount']) ?? 0,
        nat: raw['nat'] is Map
            ? LogNatDiagnostics.fromJson(asJsonMap(raw['nat']))
            : null,
        metrics: raw['metrics'] is Map
            ? LogIngestMetrics.fromJson(asJsonMap(raw['metrics']))
            : null,
        clearSourcesError: true,
      );
    } catch (err) {
      state = state.copyWith(sourcesError: describeError(err));
    }
  }

  Future<void> bindSource(String bindKey, int? deviceId) async {
    await ref
        .read(apiClientProvider)
        .post<dynamic>(
          '/logs/sources/${Uri.encodeComponent(bindKey)}/bind',
          data: <String, dynamic>{'deviceId': deviceId},
        );
    await fetchSources();
  }

  Future<SetupGuide?> fetchSetupGuide({String? address}) async {
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<Map<String, dynamic>>(
            '/logs/setup-snippet',
            queryParameters: address != null && address.isNotEmpty
                ? <String, dynamic>{'address': address}
                : null,
          );
      final guide = SetupGuide.fromJson(raw);
      state = state.copyWith(setupGuide: guide);
      return guide;
    } catch (_) {
      return null;
    }
  }

  Future<ProvisionHintsResponse?> fetchProvisionHints(int deviceId) async {
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<Map<String, dynamic>>('/logs/devices/$deviceId/provision-hints');
      return ProvisionHintsResponse.fromJson(raw);
    } catch (_) {
      return null;
    }
  }

  Future<ProvisionLoggingResponse> provisionDevice(
    int deviceId,
    Map<String, dynamic> payload,
  ) async {
    final raw = await ref
        .read(apiClientProvider)
        .post<Map<String, dynamic>>(
          '/logs/devices/$deviceId/provision',
          data: payload,
          timeout: const Duration(seconds: 90),
        );
    final result = ProvisionLoggingResponse.fromJson(raw);
    await fetchSources();
    await fetchLogs(reset: true);
    return result;
  }

  Future<DownloadResult> exportLogs({String format = 'txt'}) {
    final params = _filterParams();
    if (format != 'txt') params['format'] = format;
    return ref
        .read(apiClientProvider)
        .downloadBytes('/logs/export', queryParameters: params);
  }
}

final logsProvider = NotifierProvider<LogsNotifier, LogsState>(
  LogsNotifier.new,
);
