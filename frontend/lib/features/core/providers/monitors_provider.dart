import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/models/pagination.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/core/utils/latest_request.dart';
import 'package:netmonitor_app/features/core/models/alert_models.dart';
import 'package:netmonitor_app/features/core/models/dashboard_models.dart';
import 'package:netmonitor_app/features/core/models/monitor_models.dart';

const int _historyLimit = 100;
const int _gaugeHistoryLimit = 20;

@immutable
class MonitorsState {
  const MonitorsState({
    this.monitors = const <MonitorModel>[],
    this.currentMonitor,
    this.devices = const <DeviceRefOption>[],
    this.probes = const <ProbeRefOption>[],
    this.sites = const <SiteRefOption>[],
    this.loading = false,
    this.loaded = false,
    this.catalogsLoaded = false,
    this.listError,
    this.runningId,
    this.error,
  });

  final List<MonitorModel> monitors;
  final MonitorModel? currentMonitor;
  final List<DeviceRefOption> devices;
  final List<ProbeRefOption> probes;
  final List<SiteRefOption> sites;
  final bool loading;

  /// A lista já foi lida ao menos uma vez: só então vazio é "nenhum monitor".
  final bool loaded;
  final bool catalogsLoaded;

  /// Falha ao ler a lista; [error] é o da última ação.
  final String? listError;
  final int? runningId;
  final String? error;

  int get totalCount => monitors.length;
  int get upCount => monitors.where((m) => m.normalizedStatus == 'up').length;
  int get warningCount =>
      monitors.where((m) => m.normalizedStatus == 'warning').length;
  int get downCount =>
      monitors.where((m) => m.normalizedStatus == 'down').length;
  int get disabledCount => monitors.where((m) => !m.isEnabled).length;
  int get unknownCount =>
      monitors.where((m) => m.normalizedStatus == 'unknown').length;

  MonitorsState copyWith({
    List<MonitorModel>? monitors,
    MonitorModel? currentMonitor,
    bool clearCurrent = false,
    List<DeviceRefOption>? devices,
    List<ProbeRefOption>? probes,
    List<SiteRefOption>? sites,
    bool? loading,
    bool? loaded,
    bool? catalogsLoaded,
    String? listError,
    bool clearListError = false,
    int? runningId,
    bool clearRunningId = false,
    String? error,
    bool clearError = false,
  }) {
    return MonitorsState(
      monitors: monitors ?? this.monitors,
      currentMonitor: clearCurrent
          ? null
          : (currentMonitor ?? this.currentMonitor),
      devices: devices ?? this.devices,
      probes: probes ?? this.probes,
      sites: sites ?? this.sites,
      loading: loading ?? this.loading,
      loaded: loaded ?? this.loaded,
      catalogsLoaded: catalogsLoaded ?? this.catalogsLoaded,
      listError: clearListError ? null : (listError ?? this.listError),
      runningId: clearRunningId ? null : (runningId ?? this.runningId),
      error: clearError ? null : (error ?? this.error),
    );
  }
}

class MonitorsNotifier extends Notifier<MonitorsState> {
  final LatestRequest _listRequest = LatestRequest();
  final LatestRequest _detailRequest = LatestRequest();

  @override
  MonitorsState build() => const MonitorsState();

  /// Depois de uma queda do SSE, relê só o que alguma tela já tinha aberto.
  Future<void> refreshLoaded() async {
    final current = state.currentMonitor?.id;
    await Future.wait<void>(<Future<void>>[
      if (state.loaded || state.listError != null) fetchMonitors(),
      if (state.catalogsLoaded) fetchReferenceCatalogs(),
      if (current != null) fetchMonitorById(current),
    ]);
  }

  /// A resposta foi lida antes de um resultado que já chegou pelo SSE: fica a
  /// configuração da resposta com o estado mais novo.
  MonitorModel _keepNewerState(MonitorModel fetched, MonitorModel? known) {
    if (known == null ||
        fetched.recentResults.isEmpty ||
        known.latestResultId <= fetched.latestResultId) {
      return fetched;
    }
    return fetched.copyWith(
      status: known.status,
      lastCheckedAt: known.lastCheckedAt,
      lastLatencyMs: known.lastLatencyMs,
      clearLastLatency: known.lastLatencyMs == null,
      recentResults: known.recentResults,
      stats: known.stats,
    );
  }

  Future<List<MonitorModel>> fetchMonitors({
    int? deviceId,
    String? status,
    String? type,
    bool? enabled,
  }) async {
    final params = <String, dynamic>{
      'deviceId': ?deviceId,
      if (status != null && status.isNotEmpty) 'status': status,
      if (type != null && type.isNotEmpty) 'type': type,
      'enabled': ?enabled,
    };
    // Só a lista completa mora no estado; o recorte volta para quem pediu,
    // com a falha junto.
    final ticket = params.isEmpty ? _listRequest.begin() : null;
    bool current() => ticket != null && _listRequest.isCurrent(ticket);
    if (current()) state = state.copyWith(loading: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<dynamic>(
            '/monitors',
            queryParameters: params.isEmpty ? null : params,
          );
      final list = PaginatedResult<MonitorModel>.fromDynamic(
        raw,
        MonitorModel.fromJson,
      ).data;
      if (current()) {
        final known = <int, MonitorModel>{
          for (final m in state.monitors) m.id: m,
        };
        state = state.copyWith(
          monitors: list
              .map((m) => _keepNewerState(m, known[m.id]))
              .toList(growable: false),
          loading: false,
          loaded: true,
          clearListError: true,
        );
      }
      return list;
    } catch (err) {
      if (ticket == null) rethrow;
      if (current()) {
        state = state.copyWith(loading: false, listError: describeError(err));
      }
      return const <MonitorModel>[];
    }
  }

  /// O que não pôde ser lido fica como estava: uma falha não é "nenhum
  /// dispositivo cadastrado".
  Future<void> fetchReferenceCatalogs() async {
    final api = ref.read(apiClientProvider);
    Future<List<T>?> read<T>(
      String path,
      T Function(Map<String, dynamic>) fromJson,
    ) async {
      try {
        final raw = await api.get<dynamic>(path);
        return PaginatedResult<T>.fromDynamic(raw, fromJson).data;
      } catch (_) {
        return null;
      }
    }

    final (devices, probes, sites) = await (
      read('/devices', DeviceRefOption.fromJson),
      read('/probes', ProbeRefOption.fromJson),
      read('/sites', SiteRefOption.fromJson),
    ).wait;
    state = state.copyWith(
      devices: devices,
      probes: probes,
      sites: sites,
      catalogsLoaded: devices != null ? true : null,
    );
  }

  /// Aplica `device:status` na lista de dispositivos do dashboard.
  void applyDeviceStatus(Map<String, dynamic> data) {
    final id = parseIntOrNull(data['deviceId'] ?? data['id']);
    final status = data['status']?.toString();
    if (id == null || status == null) return;
    if (!state.devices.any((d) => d.id == id)) return;
    state = state.copyWith(
      devices: state.devices
          .map((d) => d.id == id ? d.copyWith(status: status) : d)
          .toList(growable: false),
    );
  }

  Future<MonitorModel?> fetchMonitorById(int id) async {
    final ticket = _detailRequest.begin();
    state = state.copyWith(loading: true, clearError: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<Map<String, dynamic>>('/monitors/$id');
      final known = state.currentMonitor?.id == id
          ? state.currentMonitor
          : null;
      final monitor = _keepNewerState(MonitorModel.fromJson(raw), known);
      // Outro monitor pode ter sido aberto enquanto esta resposta vinha.
      if (_detailRequest.isCurrent(ticket)) {
        state = state.copyWith(currentMonitor: monitor, loading: false);
      }
      return monitor;
    } catch (err) {
      if (_detailRequest.isCurrent(ticket)) {
        state = state.copyWith(loading: false, error: describeError(err));
      }
      return null;
    }
  }

  Future<bool> createMonitor(Map<String, dynamic> payload) async {
    state = state.copyWith(clearError: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .post<Map<String, dynamic>>('/monitors', data: payload);
      final created = MonitorModel.fromJson(raw);
      state = state.copyWith(
        monitors: <MonitorModel>[
          ...state.monitors.where((m) => m.id != created.id),
          created,
        ],
      );
      return true;
    } catch (err) {
      state = state.copyWith(error: describeError(err));
      return false;
    }
  }

  Future<bool> updateMonitor(int id, Map<String, dynamic> payload) async {
    state = state.copyWith(clearError: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .put<Map<String, dynamic>>('/monitors/$id', data: payload);
      final updated = MonitorModel.fromJson(raw);
      state = state.copyWith(
        monitors: state.monitors
            .map((m) => m.id == id ? updated : m)
            .toList(growable: false),
        currentMonitor: state.currentMonitor?.id == id
            ? updated
            : state.currentMonitor,
      );
      return true;
    } catch (err) {
      state = state.copyWith(error: describeError(err));
      return false;
    }
  }

  Future<bool> deleteMonitor(int id) async {
    state = state.copyWith(clearError: true);
    try {
      await ref.read(apiClientProvider).delete<dynamic>('/monitors/$id');
      state = state.copyWith(
        monitors: state.monitors
            .where((m) => m.id != id)
            .toList(growable: false),
        clearCurrent: state.currentMonitor?.id == id,
      );
      return true;
    } catch (err) {
      state = state.copyWith(error: describeError(err));
      return false;
    }
  }

  /// `pending`: quem mede é um agente, e a resposta dele ainda vem.
  Future<({bool ok, bool pending})> runMonitor(int id) async {
    state = state.copyWith(runningId: id, clearError: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .post<dynamic>('/monitors/$id/run');
      final result = raw is Map ? asJsonMap(raw['result']) : null;
      final pending =
          asJsonMap(result?['data'])['reason'] == 'dispatched_to_probe';
      if (pending) return (ok: true, pending: true);
      await Future.wait<void>(<Future<void>>[
        if (state.currentMonitor?.id == id) fetchMonitorById(id),
        if (state.loaded || state.currentMonitor?.id != id) fetchMonitors(),
      ]);
      return (ok: true, pending: false);
    } catch (err) {
      state = state.copyWith(error: describeActionError(err));
      return (ok: false, pending: false);
    } finally {
      if (state.runningId == id) state = state.copyWith(clearRunningId: true);
    }
  }

  Future<bool> toggleEnabled(int id, bool enable) async {
    state = state.copyWith(clearError: true);
    try {
      final path = enable ? '/monitors/$id/enable' : '/monitors/$id/disable';
      final raw = await ref
          .read(apiClientProvider)
          .post<Map<String, dynamic>>(path);
      final updated = MonitorModel.fromJson(raw);
      state = state.copyWith(
        monitors: state.monitors
            .map((m) => m.id == id ? updated : m)
            .toList(growable: false),
        currentMonitor: state.currentMonitor?.id == id
            ? updated
            : state.currentMonitor,
      );
      return true;
    } catch (err) {
      state = state.copyWith(error: describeError(err));
      return false;
    }
  }

  Future<MonitorUptimeResponse> fetchUptime(int id, {int hours = 24}) async {
    final raw = await ref
        .read(apiClientProvider)
        .get<Map<String, dynamic>>(
          '/monitors/$id/uptime',
          queryParameters: <String, dynamic>{'hours': hours},
        );
    return MonitorUptimeResponse.fromJson(raw);
  }

  Future<Map<String, dynamic>?> fetchBaseline(int id) async {
    try {
      return await ref
          .read(apiClientProvider)
          .get<Map<String, dynamic>>('/monitors/$id/baseline');
    } catch (_) {
      return null;
    }
  }

  /// Consulta paginada de resultados históricos de um monitor (`/monitors/:id/results`).
  Future<({List<MonitorResult> data, PaginationMeta? meta})>
  fetchMonitorResultsPage(int monitorId, {int page = 1, int limit = 30}) async {
    final raw = await ref
        .read(apiClientProvider)
        .get<dynamic>(
          '/monitors/$monitorId/results',
          queryParameters: <String, dynamic>{'page': page, 'limit': limit},
        );
    final paginated = PaginatedResult<MonitorResult>.fromDynamic(
      raw,
      MonitorResult.fromJson,
      fallbackPerPage: limit,
    );
    return (
      data: paginated.data,
      meta: raw is Map && raw['meta'] is Map ? paginated.meta : null,
    );
  }

  /// Consulta paginada de alertas associados a um monitor (`/monitors/:id/alerts`).
  Future<({List<AlertEvent> data, PaginationMeta? meta})>
  fetchMonitorAlertsPage(int monitorId, {int page = 1, int limit = 25}) async {
    final raw = await ref
        .read(apiClientProvider)
        .get<dynamic>(
          '/monitors/$monitorId/alerts',
          queryParameters: <String, dynamic>{'page': page, 'limit': limit},
        );
    final paginated = PaginatedResult<AlertEvent>.fromDynamic(
      raw,
      AlertEvent.fromJson,
      fallbackPerPage: limit,
    );
    return (
      data: paginated.data,
      meta: raw is Map && raw['meta'] is Map ? paginated.meta : null,
    );
  }

  /// Leituras de uma métrica do dispositivo, da mais antiga à mais nova (a
  /// central devolve ao contrário).
  Future<List<({DateTime at, double value})>> fetchDeviceMetricSeries(
    int deviceId,
    String metricName,
  ) async {
    final raw = await ref
        .read(apiClientProvider)
        .get<dynamic>(
          '/devices/$deviceId/metrics',
          queryParameters: <String, dynamic>{'name': metricName},
        );
    final series = <({DateTime at, double value})>[];
    for (final item in asJsonMapList(raw is Map ? raw['data'] : raw)) {
      if (item['metricName'] != metricName) continue;
      final at = parseDateOrNull(isoFromCentralTimestamp(item['createdAt']));
      final value = parseDoubleOrNull(item['metricValue']);
      if (at != null && value != null) series.add((at: at, value: value));
    }
    return series..sort((a, b) => a.at.compareTo(b.at));
  }

  /// A falha sobe para o formulário: lista vazia diria "sem interfaces".
  Future<List<DeviceInterfaceRef>> fetchDeviceInterfaces(int deviceId) async {
    final raw = await ref
        .read(apiClientProvider)
        .get<dynamic>('/devices/$deviceId/interfaces');
    return PaginatedResult<DeviceInterfaceRef>.fromDynamic(
      raw,
      DeviceInterfaceRef.fromJson,
    ).data;
  }

  Future<List<DeviceInterfaceRef>> scanDeviceInterfaces(int deviceId) async {
    await ref
        .read(apiClientProvider)
        .post<dynamic>('/devices/$deviceId/snmp/scan');
    return fetchDeviceInterfaces(deviceId);
  }

  Future<List<SaasPresetItem>> fetchSaasPresets() async {
    final raw = await ref
        .read(apiClientProvider)
        .get<Map<String, dynamic>>('/monitors/saas/presets');
    return asJsonList<SaasPresetItem>(
      raw['presets'] ?? raw['data'],
      SaasPresetItem.fromJson,
    );
  }

  Future<Map<String, dynamic>> provisionSaasPresets(
    List<String> presetIds, {
    int? intervalSeconds,
    int? timeoutSeconds,
  }) async {
    final res = await ref
        .read(apiClientProvider)
        .post<Map<String, dynamic>>(
          '/monitors/saas/provision',
          data: <String, dynamic>{
            'presetIds': presetIds,
            'intervalSeconds': ?intervalSeconds,
            'timeoutSeconds': ?timeoutSeconds,
          },
        );
    await fetchMonitors();
    return res;
  }

  Future<MonitorTimeSeriesResponse> fetchTimeSeries({
    int? monitorId,
    String timeframe = '1h',
  }) async {
    final res = await ref
        .read(apiClientProvider)
        .get<Map<String, dynamic>>(
          '/monitors/timeseries',
          queryParameters: <String, dynamic>{
            'monitorId': ?monitorId,
            'timeframe': timeframe,
          },
        );
    return MonitorTimeSeriesResponse.fromJson(res);
  }

  /// Aplica `monitor:result` vindo do SSE em memória (zero polling).
  ///
  /// Um resultado que a lista já tem, ou anterior ao mais novo, é ignorado.
  /// `true` quando mudou algum monitor da tela.
  bool applyRealtimeResult(Map<String, dynamic> data) {
    final id = parseIntOrNull(data['monitorId'] ?? data['id']);
    if (id == null) return false;
    final resultId = parseIntOrNull(data['resultId']);
    final status = data['status']?.toString();
    // Sem resposta não há latência: a anterior passaria por atual.
    final latency = status == 'down'
        ? null
        : parseDoubleOrNull(data['latencyMs']);
    final finishedAt =
        data['finishedAt']?.toString() ??
        DateTime.now().toUtc().toIso8601String();
    final result = MonitorResult(
      // Sem id, negativo: não pode parecer mais novo que os da central.
      id: resultId ?? -DateTime.now().microsecondsSinceEpoch,
      monitorId: id,
      status: status ?? 'unknown',
      startedAt: data['startedAt']?.toString() ?? finishedAt,
      finishedAt: finishedAt,
      durationMs: parseIntOrNull(data['durationMs']) ?? 0,
      latencyMs: latency,
      message: data['message'] as String?,
    );

    var changed = false;
    MonitorModel patch(MonitorModel target, {required bool withStats}) {
      if (resultId != null && resultId <= target.latestResultId) return target;
      changed = true;
      final combined = <MonitorResult>[...target.recentResults, result];
      final trimmed = combined.length > _historyLimit
          ? combined.sublist(combined.length - _historyLimit)
          : combined;
      return target.copyWith(
        status: status ?? target.status,
        lastLatencyMs: latency,
        clearLastLatency: latency == null,
        lastCheckedAt: finishedAt,
        recentResults: trimmed,
        stats: withStats ? MonitorStats.compute(trimmed) : target.stats,
      );
    }

    final nextList = state.monitors
        .map((m) => m.id == id ? patch(m, withStats: false) : m)
        .toList(growable: false);
    final nextCurrent = state.currentMonitor?.id == id
        ? patch(state.currentMonitor!, withStats: true)
        : state.currentMonitor;

    if (changed) {
      state = state.copyWith(monitors: nextList, currentMonitor: nextCurrent);
    }
    return changed;
  }

  /// Aplica `metric:recorded` nos monitores SNMP gauge/tráfego.
  void applyRealtimeMetrics(Map<String, dynamic> data) {
    final deviceId = parseIntOrNull(data['deviceId']);
    final metrics = asJsonMapList(data['metrics']);
    if (metrics.isEmpty) return;
    // Dentro de um `monitor:result`, as medidas são só daquele monitor: o
    // tráfego de uma interface não é o das outras do mesmo equipamento.
    final monitorId = parseIntOrNull(data['monitorId']);

    MonitorModel patch(MonitorModel target) {
      if (!target.isSnmpGauge) return target;
      if (monitorId != null
          ? target.id != monitorId
          : (deviceId == null || target.deviceId != deviceId)) {
        return target;
      }
      if (target.isTrafficMonitor) {
        final ifName = target.configuration['ifName']?.toString().toLowerCase();
        Map<String, dynamic>? findSample(String metricName) {
          for (final m in metrics.reversed) {
            if (m['name'] != metricName) continue;
            if (ifName != null &&
                m['interfaceName'] != null &&
                m['interfaceName'].toString().toLowerCase() != ifName) {
              continue;
            }
            return m;
          }
          return null;
        }

        final inSample = findSample('inBps');
        final outSample = findSample('outBps');
        if (inSample == null && outSample == null) return target;
        final recordedAt =
            (inSample?['recordedAt'] ??
                    outSample?['recordedAt'] ??
                    DateTime.now().toUtc().toIso8601String())
                .toString();
        final inVal = parseDoubleOrNull(inSample?['value']);
        final outVal = parseDoubleOrNull(outSample?['value']);
        List<MonitorGaugeSample> append(
          List<MonitorGaugeSample> list,
          double? val,
        ) {
          if (val == null) return list;
          final next = <MonitorGaugeSample>[
            ...list,
            MonitorGaugeSample(value: val, recordedAt: recordedAt),
          ];
          return next.length > _gaugeHistoryLimit
              ? next.sublist(next.length - _gaugeHistoryLimit)
              : next;
        }

        final nextIn = append(target.inHistory, inVal);
        final nextOut = append(target.outHistory, outVal);
        return target.copyWith(
          inBps: inVal ?? target.inBps,
          outBps: outVal ?? target.outBps,
          inHistory: nextIn,
          outHistory: nextOut,
          gaugeHistory: nextIn.isNotEmpty ? nextIn : nextOut,
        );
      }

      final mode = target.snmpMode;
      final queryName = mode == 'memory' || mode == 'memory_usage'
          ? 'memory_usage'
          : (mode == 'cpu'
                ? 'cpu_usage'
                // A central nomeia a medida do sensor pela chave dele.
                : (mode == 'sensor'
                      ? (target.configuration['sensorKey'] ?? 'sensor_value')
                            .toString()
                      : mode));
      final match = metrics.reversed.cast<Map<String, dynamic>?>().firstWhere(
        (m) => m?['name'] == queryName || m?['name'] == mode,
        orElse: () => null,
      );
      if (match == null) return target;
      final measured = parseDoubleOrNull(match['value']);
      if (measured == null) return target;
      final known = target.gaugeMetric;
      final measuredUnit = (match['unit'] ?? '%').toString();
      var val = measured;
      var unit = measuredUnit;
      if (known?.unit == 'bytes' && measuredUnit != 'bytes') {
        // A central mostra a memória em bytes e o evento traz o percentual:
        // misturar os dois no mesmo gráfico faria a linha despencar.
        final usedBytes = metrics
            .where((m) => m['name'] == 'memory_used_bytes')
            .map((m) => parseDoubleOrNull(m['value']))
            .whereType<double>()
            .firstOrNull;
        final total = known!.totalBytes;
        final bytes =
            usedBytes ?? (total == null ? null : total * measured / 100);
        if (bytes == null) return target;
        val = bytes;
        unit = 'bytes';
      }
      final recordedAt =
          (match['recordedAt'] ?? DateTime.now().toUtc().toIso8601String())
              .toString();
      final nextHistory = <MonitorGaugeSample>[
        ...target.gaugeHistory,
        MonitorGaugeSample(value: val, recordedAt: recordedAt),
      ];
      return target.copyWith(
        gaugeMetric: MonitorGaugeMetric(
          name: queryName,
          value: val,
          unit: unit,
          recordedAt: recordedAt,
          usagePercent: unit == 'bytes' && measuredUnit != 'bytes'
              ? measured
              : known?.usagePercent,
          totalBytes: known?.totalBytes,
        ),
        gaugeHistory: nextHistory.length > _gaugeHistoryLimit
            ? nextHistory.sublist(nextHistory.length - _gaugeHistoryLimit)
            : nextHistory,
      );
    }

    state = state.copyWith(
      monitors: state.monitors.map(patch).toList(growable: false),
      currentMonitor: state.currentMonitor != null
          ? patch(state.currentMonitor!)
          : null,
    );
  }

  /// Aplica `interface:traffic` efêmero em memória.
  void applyInterfaceTraffic(Map<String, dynamic> data) {
    final deviceId = parseIntOrNull(data['deviceId']);
    final interfaces = asJsonMapList(data['interfaces']);
    if (deviceId == null || interfaces.isEmpty) return;

    MonitorModel patch(MonitorModel target) {
      if (target.deviceId != deviceId || !target.isTrafficMonitor) {
        return target;
      }
      final ifIndex = parseIntOrNull(target.configuration['ifIndex']);
      final ifName = target.configuration['ifName']?.toString().toLowerCase();
      final match = interfaces.cast<Map<String, dynamic>?>().firstWhere((intf) {
        if (intf == null) return false;
        if (ifIndex != null && parseIntOrNull(intf['ifIndex']) == ifIndex) {
          return true;
        }
        if (ifName != null && intf['name'] != null) {
          return intf['name'].toString().toLowerCase() == ifName;
        }
        return false;
      }, orElse: () => null);
      if (match == null) return target;
      final nowIso = DateTime.now().toUtc().toIso8601String();
      final inVal = parseDoubleOrNull(match['inBps']);
      final outVal = parseDoubleOrNull(match['outBps']);
      List<MonitorGaugeSample> append(
        List<MonitorGaugeSample> list,
        double? val,
      ) {
        if (val == null) return list;
        final next = <MonitorGaugeSample>[
          ...list,
          MonitorGaugeSample(value: val, recordedAt: nowIso),
        ];
        return next.length > _gaugeHistoryLimit
            ? next.sublist(next.length - _gaugeHistoryLimit)
            : next;
      }

      return target.copyWith(
        inBps: inVal ?? target.inBps,
        outBps: outVal ?? target.outBps,
        inHistory: append(target.inHistory, inVal),
        outHistory: append(target.outHistory, outVal),
      );
    }

    state = state.copyWith(
      monitors: state.monitors.map(patch).toList(growable: false),
      currentMonitor: state.currentMonitor != null
          ? patch(state.currentMonitor!)
          : null,
    );
  }
}

final monitorsProvider = NotifierProvider<MonitorsNotifier, MonitorsState>(
  MonitorsNotifier.new,
);
