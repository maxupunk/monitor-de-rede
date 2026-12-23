import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/legacy.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/latest_request.dart';
import 'package:netmonitor_app/features/network/models/device_models.dart';
import 'package:netmonitor_app/features/network/models/link_test_models.dart';

const int linkTestSampleLimit = 120;
const int linkTestHealthLimit = 480;
const int linkTestHistoryPerPage = 20;

/// O que a página do histórico mostra: o mesmo recorte pedido à API.
@immutable
class LinkTestPageFilter {
  const LinkTestPageFilter({
    this.deviceId,
    this.linkId,
    this.status,
    this.kind,
  });

  final int? deviceId;
  final int? linkId;
  final String? status;
  final String? kind;

  bool matches(LinkTestModel test) {
    if (status != null && status!.isNotEmpty && test.status != status) {
      return false;
    }
    if (kind != null && kind!.isNotEmpty && test.kind != kind) return false;
    final wantedDevice = deviceId;
    if (wantedDevice != null &&
        test.sourceDeviceId != wantedDevice &&
        test.targetDeviceId != wantedDevice &&
        !test.legs.any(
          (l) => l.a.deviceId == wantedDevice || l.b.deviceId == wantedDevice,
        )) {
      return false;
    }
    final wantedLink = linkId;
    return wantedLink == null ||
        test.linkId == wantedLink ||
        test.legs.any(
          (l) => l.edgeId == wantedLink || l.edgeIds.contains(wantedLink),
        );
  }
}

String formatLinkTestApiError(Object err) => describeError(err);

@immutable
class LinkTestPluginRunResult {
  const LinkTestPluginRunResult({
    required this.id,
    required this.status,
    this.error,
  });

  final int id;
  final String status;
  final String? error;

  bool get isFinished =>
      status == 'succeeded' || status == 'failed' || status == 'cancelled';

  factory LinkTestPluginRunResult.fromJson(Map<String, dynamic> json) {
    final inner = json['run'] is Map ? asJsonMap(json['run']) : json;
    return LinkTestPluginRunResult(
      id: parseIntOrNull(inner['id'] ?? inner['runId']) ?? 0,
      status: (inner['status'] as String?) ?? 'running',
      error: inner['error'] as String?,
    );
  }
}

String linkTestSampleKey(int testId, int legSeq, String flow) =>
    '$testId:$legSeq:$flow';
String linkTestHealthKey(int testId, int legSeq) => '$testId:$legSeq';

@immutable
class LinkTestsState {
  const LinkTestsState({
    this.tests = const <int, LinkTestModel>{},
    this.samples = const <String, List<LinkTestSampleModel>>{},
    this.health = const <String, List<LinkTestHealthSampleModel>>{},
    this.pageItems = const <LinkTestModel>[],
    this.page = 1,
    this.total = 0,
    this.pageLoading = false,
    this.pageError,
    this.schedules = const <LinkTestScheduleModel>[],
    this.schedulesLoaded = false,
    this.schedulesLoading = false,
    this.schedulesError,
    this.detailError,
    this.focusedId,
  });

  final Map<int, LinkTestModel> tests;
  final Map<String, List<LinkTestSampleModel>> samples;
  final Map<String, List<LinkTestHealthSampleModel>> health;
  final List<LinkTestModel> pageItems;
  final int page;
  final int total;
  final bool pageLoading;
  final String? pageError;
  final List<LinkTestScheduleModel> schedules;
  final bool schedulesLoaded;
  final bool schedulesLoading;
  final String? schedulesError;

  /// Falha ao abrir um teste; vale para o último que se tentou abrir.
  final String? detailError;
  final int? focusedId;

  List<LinkTestModel> get allSorted {
    final list = tests.values.toList()
      ..sort((a, b) {
        final cmp = b.createdAt.compareTo(a.createdAt);
        return cmp != 0 ? cmp : b.id.compareTo(a.id);
      });
    return list;
  }

  List<LinkTestModel> get activeTests =>
      allSorted.where((t) => t.isActive).toList(growable: false);

  LinkTestModel? get focused => focusedId != null ? tests[focusedId!] : null;

  List<LinkTestSampleModel> samplesFor(int testId, int legSeq, String flow) =>
      samples[linkTestSampleKey(testId, legSeq, flow)] ??
      const <LinkTestSampleModel>[];

  List<LinkTestHealthSampleModel> healthFor(int testId, int legSeq) =>
      health[linkTestHealthKey(testId, legSeq)] ??
      const <LinkTestHealthSampleModel>[];

  LinkTestsState copyWith({
    Map<int, LinkTestModel>? tests,
    Map<String, List<LinkTestSampleModel>>? samples,
    Map<String, List<LinkTestHealthSampleModel>>? health,
    List<LinkTestModel>? pageItems,
    int? page,
    int? total,
    bool? pageLoading,
    String? pageError,
    bool clearPageError = false,
    List<LinkTestScheduleModel>? schedules,
    bool? schedulesLoaded,
    bool? schedulesLoading,
    String? schedulesError,
    bool clearSchedulesError = false,
    String? detailError,
    bool clearDetailError = false,
    int? focusedId,
    bool clearFocusedId = false,
  }) {
    return LinkTestsState(
      tests: tests ?? this.tests,
      samples: samples ?? this.samples,
      health: health ?? this.health,
      pageItems: pageItems ?? this.pageItems,
      page: page ?? this.page,
      total: total ?? this.total,
      pageLoading: pageLoading ?? this.pageLoading,
      pageError: clearPageError ? null : (pageError ?? this.pageError),
      schedules: schedules ?? this.schedules,
      schedulesLoaded: schedulesLoaded ?? this.schedulesLoaded,
      schedulesLoading: schedulesLoading ?? this.schedulesLoading,
      schedulesError: clearSchedulesError
          ? null
          : (schedulesError ?? this.schedulesError),
      detailError: clearDetailError ? null : (detailError ?? this.detailError),
      focusedId: clearFocusedId ? null : (focusedId ?? this.focusedId),
    );
  }
}

class LinkTestsNotifier extends Notifier<LinkTestsState> {
  final LatestRequest _pageRequest = LatestRequest();
  final LatestRequest _scheduleRequest = LatestRequest();
  LinkTestPageFilter _pageFilter = const LinkTestPageFilter();

  @override
  LinkTestsState build() {
    _pageFilter = const LinkTestPageFilter();
    return const LinkTestsState();
  }

  void focus(int? id) {
    state = id == null
        ? state.copyWith(clearFocusedId: true)
        : state.copyWith(focusedId: id);
  }

  Future<LinkTestPlanModel> plan(Map<String, dynamic> request) async {
    final body = Map<String, dynamic>.from(request)..remove('confirm');
    final raw = await ref
        .read(apiClientProvider)
        .post<dynamic>(
          '/link-tests/plan',
          data: body,
          timeout: const Duration(seconds: 30),
        );
    return LinkTestPlanModel.fromJson(asJsonMap(raw));
  }

  Future<int> start(Map<String, dynamic> request) async {
    final body = <String, dynamic>{...request, 'confirm': true};
    final raw = await ref
        .read(apiClientProvider)
        .post<dynamic>(
          '/link-tests',
          data: body,
          timeout: const Duration(seconds: 30),
        );
    final map = asJsonMap(raw);
    final parsed = LinkTestModel.tryFromJson(map);
    if (parsed != null) {
      _upsert(parsed);
      focus(parsed.id);
      return parsed.id;
    }
    final id = parseIntOrNull(map['id']) ?? 0;
    if (id > 0) focus(id);
    return id;
  }

  Future<void> cancel(int id) async {
    try {
      await ref
          .read(apiClientProvider)
          .post<dynamic>(
            '/link-tests/$id/cancel',
            data: const <String, dynamic>{},
          );
    } on ApiException catch (err) {
      if (err.statusCode != 404 && err.statusCode != 409) rethrow;
    }
  }

  Future<void> fetchPage({
    int page = 1,
    int perPage = linkTestHistoryPerPage,
    int? deviceId,
    int? linkId,
    String? status,
    String? kind,
  }) async {
    final request = _pageRequest.begin();
    _pageFilter = LinkTestPageFilter(
      deviceId: deviceId,
      linkId: linkId,
      status: status,
      kind: kind,
    );
    state = state.copyWith(pageLoading: true, clearPageError: true);
    try {
      final query = <String, dynamic>{
        'page': page,
        'perPage': perPage,
        'deviceId': ?deviceId,
        'linkId': ?linkId,
        if (status != null && status.isNotEmpty) 'status': status,
        if (kind != null && kind.isNotEmpty) 'kind': kind,
      };
      final raw = await ref
          .read(apiClientProvider)
          .get<dynamic>('/link-tests', queryParameters: query);
      if (!_pageRequest.isCurrent(request)) return;
      final map = asJsonMap(raw);
      final merged = Map<int, LinkTestModel>.from(state.tests);
      final items = asJsonMapList(map['items'])
          .map(LinkTestModel.tryFromJson)
          .whereType<LinkTestModel>()
          .map((item) => merged[item.id] = _newest(merged[item.id], item))
          .toList(growable: false);
      state = state.copyWith(
        tests: merged,
        pageItems: items,
        page: parseIntOrNull(map['page']) ?? page,
        total: parseIntOrNull(map['total']) ?? items.length,
        pageLoading: false,
      );
    } catch (err) {
      if (!_pageRequest.isCurrent(request)) return;
      state = state.copyWith(
        pageLoading: false,
        pageError: formatLinkTestApiError(err),
      );
    }
  }

  Future<LinkTestModel?> fetchDetail(int id) async {
    state = state.copyWith(clearDetailError: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<dynamic>('/link-tests/$id');
      final parsed = LinkTestModel.tryFromJson(raw);
      if (parsed == null) return null;
      _seedSamples(parsed);
      // Abrir um teste antigo não o traz para a página que está na tela.
      _upsert(parsed, listed: false);
      return parsed;
    } catch (err) {
      state = state.copyWith(
        detailError:
            'Não foi possível abrir o teste #$id: '
            '${formatLinkTestApiError(err)}',
      );
      return null;
    }
  }

  void clearDetailError() => state = state.copyWith(clearDetailError: true);

  /// Relê, uma vez, os testes em andamento: o fim de um teste não é reenviado
  /// pelo SSE, e quem estava desconectado ficaria com ele "em execução".
  Future<void> resyncActive() async {
    await Future.wait(<Future<void>>[
      for (final test in state.activeTests) fetchDetail(test.id),
    ]);
  }

  Future<void> fetchSchedules() async {
    final request = _scheduleRequest.begin();
    state = state.copyWith(schedulesLoading: true, clearSchedulesError: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<dynamic>('/link-test-schedules');
      if (!_scheduleRequest.isCurrent(request)) return;
      final list = asJsonMapList(
        raw,
      ).map(LinkTestScheduleModel.fromJson).toList(growable: false);
      state = state.copyWith(
        schedules: list,
        schedulesLoaded: true,
        schedulesLoading: false,
      );
    } catch (err) {
      if (!_scheduleRequest.isCurrent(request)) return;
      state = state.copyWith(
        schedulesLoading: false,
        schedulesError: formatLinkTestApiError(err),
      );
    }
  }

  Future<bool> createSchedule(Map<String, dynamic> input) async {
    state = state.copyWith(clearSchedulesError: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .post<dynamic>('/link-test-schedules', data: input);
      final saved = LinkTestScheduleModel.fromJson(asJsonMap(raw));
      state = state.copyWith(
        schedules: <LinkTestScheduleModel>[...state.schedules, saved],
      );
      return true;
    } catch (err) {
      state = state.copyWith(schedulesError: formatLinkTestApiError(err));
      return false;
    }
  }

  Future<bool> updateSchedule(int id, Map<String, dynamic> input) async {
    state = state.copyWith(clearSchedulesError: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .put<dynamic>('/link-test-schedules/$id', data: input);
      final saved = LinkTestScheduleModel.fromJson(asJsonMap(raw));
      state = state.copyWith(
        schedules: state.schedules
            .map((s) => s.id == id ? saved : s)
            .toList(growable: false),
      );
      return true;
    } catch (err) {
      state = state.copyWith(schedulesError: formatLinkTestApiError(err));
      return false;
    }
  }

  Future<bool> deleteSchedule(int id) async {
    state = state.copyWith(clearSchedulesError: true);
    try {
      await ref
          .read(apiClientProvider)
          .delete<dynamic>('/link-test-schedules/$id');
      state = state.copyWith(
        schedules: state.schedules
            .where((s) => s.id != id)
            .toList(growable: false),
      );
      return true;
    } catch (err) {
      state = state.copyWith(schedulesError: formatLinkTestApiError(err));
      return false;
    }
  }

  Future<int?> runScheduleNow(LinkTestScheduleModel schedule) async {
    final raw = await ref
        .read(apiClientProvider)
        .post<dynamic>(
          '/link-test-schedules/${schedule.id}/run',
          data: const <String, dynamic>{},
        );
    final id = parseIntOrNull(asJsonMap(raw)['id']);
    if (id != null) focus(id);
    return id;
  }

  /// Um teste terminado não volta a andar por causa de uma leitura atrasada.
  static LinkTestModel _newest(LinkTestModel? known, LinkTestModel incoming) =>
      known != null && !known.isActive && incoming.isActive ? known : incoming;

  void _upsert(LinkTestModel test, {bool listed = true}) {
    final prev = state.tests[test.id];
    if (_newest(prev, test) != test) return;
    final nextTests = Map<int, LinkTestModel>.from(state.tests)
      ..[test.id] = test;
    final nextPage = List<LinkTestModel>.from(state.pageItems);
    final idx = nextPage.indexWhere((t) => t.id == test.id);
    var total = state.total;
    final belongs = _pageFilter.matches(test);
    if (idx >= 0 && belongs) {
      nextPage[idx] = test;
    } else if (idx >= 0) {
      nextPage.removeAt(idx);
      total = total > 0 ? total - 1 : 0;
    } else if (listed &&
        belongs &&
        (prev == null || !_pageFilter.matches(prev))) {
      total += 1;
      if (state.page == 1) {
        nextPage
          ..add(test)
          ..sort((a, b) => b.id.compareTo(a.id));
        if (nextPage.length > linkTestHistoryPerPage) {
          nextPage.length = linkTestHistoryPerPage;
        }
      }
    }
    state = state.copyWith(tests: nextTests, pageItems: nextPage, total: total);
  }

  void _seedSamples(LinkTestModel test) {
    final nextSamples = Map<String, List<LinkTestSampleModel>>.from(
      state.samples,
    );
    final nextHealth = Map<String, List<LinkTestHealthSampleModel>>.from(
      state.health,
    );
    for (final leg in test.legs) {
      for (final flow in const <String>['forward', 'reverse']) {
        final loaded = leg.samples.where((s) => s.flow == flow).toList();
        if (loaded.isNotEmpty) {
          final key = linkTestSampleKey(test.id, leg.seq, flow);
          // As que chegaram pelo SSE durante a carga continuam.
          final known = loaded.map((s) => s.tMs).toSet();
          final list = <LinkTestSampleModel>[
            ...loaded,
            ...?state.samples[key]?.where((s) => !known.contains(s.tMs)),
          ]..sort((a, b) => a.tMs.compareTo(b.tMs));
          nextSamples[key] = list.length > linkTestSampleLimit
              ? list.sublist(list.length - linkTestSampleLimit)
              : list;
        }
      }
      if (leg.health.isNotEmpty) {
        final key = linkTestHealthKey(test.id, leg.seq);
        final known = leg.health.map((h) => (h.deviceId, h.atMs)).toSet();
        final sorted = <LinkTestHealthSampleModel>[
          ...leg.health,
          ...?state.health[key]?.where(
            (h) => !known.contains((h.deviceId, h.atMs)),
          ),
        ]..sort((a, b) => a.atMs.compareTo(b.atMs));
        nextHealth[key] = sorted.length > linkTestHealthLimit
            ? sorted.sublist(sorted.length - linkTestHealthLimit)
            : sorted;
      }
    }
    state = state.copyWith(samples: nextSamples, health: nextHealth);
  }

  /// SSE `link_test:updated`
  void applyUpdated(Map<String, dynamic> data) {
    final parsed = LinkTestModel.tryFromJson(data);
    if (parsed == null) return;
    _upsert(parsed);
  }

  /// SSE `link_test:sample` (anel de 120 amostras por perna/sentido)
  void applySample(Map<String, dynamic> data) {
    final testId = parseIntOrNull(data['testId']);
    final legSeq = parseIntOrNull(data['legSeq']);
    final flow = data['flow'] as String?;
    final bps = parseDoubleOrNull(data['bps']);
    final tMs = parseIntOrNull(data['tMs']);
    if (testId == null ||
        legSeq == null ||
        (flow != 'forward' && flow != 'reverse') ||
        bps == null ||
        tMs == null) {
      return;
    }
    final key = linkTestSampleKey(testId, legSeq, flow!);
    final existing = state.samples[key] ?? const <LinkTestSampleModel>[];
    if (existing.isNotEmpty && tMs <= existing.last.tMs) return;
    final updated = <LinkTestSampleModel>[
      ...existing,
      LinkTestSampleModel(
        flow: flow,
        bps: bps,
        tMs: tMs,
        atMs: parseIntOrNull(data['atMs']),
      ),
    ];
    final capped = updated.length > linkTestSampleLimit
        ? updated.sublist(updated.length - linkTestSampleLimit)
        : updated;
    state = state.copyWith(
      samples: <String, List<LinkTestSampleModel>>{
        ...state.samples,
        key: capped,
      },
    );
  }

  /// SSE `link_test:health` (anel de 480 amostras por perna)
  void applyHealth(Map<String, dynamic> data) {
    final testId = parseIntOrNull(data['testId']);
    final legSeq = parseIntOrNull(data['legSeq']);
    final deviceId = parseIntOrNull(data['deviceId']);
    final atMs = parseIntOrNull(data['atMs']);
    if (testId == null || legSeq == null || deviceId == null || atMs == null) {
      return;
    }
    final key = linkTestHealthKey(testId, legSeq);
    final existing = state.health[key] ?? const <LinkTestHealthSampleModel>[];
    if (existing.any((e) => e.deviceId == deviceId && e.atMs >= atMs)) return;
    final updated = <LinkTestHealthSampleModel>[
      ...existing,
      LinkTestHealthSampleModel(
        deviceId: deviceId,
        atMs: atMs,
        cpu: parseDoubleOrNull(data['cpu']),
        memory: parseDoubleOrNull(data['memory']),
        phase: (data['phase'] as String?) ?? 'during',
      ),
    ];
    final capped = updated.length > linkTestHealthLimit
        ? updated.sublist(updated.length - linkTestHealthLimit)
        : updated;
    state = state.copyWith(
      health: <String, List<LinkTestHealthSampleModel>>{
        ...state.health,
        key: capped,
      },
    );
  }

  /// SSE `link_test_schedule:updated`
  void applyScheduleUpdated(Map<String, dynamic> _) {
    if (!state.schedulesLoaded) return;
    fetchSchedules();
  }

  /// Instala plugin de preparação no equipamento sem acoplar `features/plugins` (ADR 017).
  Future<void> installDevicePlugin(int deviceId, int pluginId) async {
    await ref
        .read(apiClientProvider)
        .post<dynamic>(
          '/devices/$deviceId/plugins/$pluginId/install',
          timeout: const Duration(seconds: 60),
          data: const <String, dynamic>{},
        );
  }

  /// Dispara ação de preparação de plugin no equipamento e devolve o `runId`.
  Future<int> runDevicePluginAction({
    required int deviceId,
    required int pluginId,
    required String action,
    Map<String, dynamic> params = const <String, dynamic>{},
    bool confirmWrite = false,
  }) async {
    final raw = await ref
        .read(apiClientProvider)
        .post<dynamic>(
          '/devices/$deviceId/plugins/$pluginId/actions/$action',
          timeout: const Duration(seconds: 45),
          data: <String, dynamic>{
            'params': params,
            'confirmWrite': confirmWrite,
          },
        );
    final map = asJsonMap(raw);
    return parseIntOrNull(map['runId'] ?? map['id']) ?? 0;
  }

  /// Aguarda conclusão de execução de plugin via SSE (`plugin:run_finished`)
  /// + leitura única sob demanda (zero polling — AGENTS.md §9).
  Future<LinkTestPluginRunResult> waitForPluginRun(int runId) async {
    final completer = Completer<LinkTestPluginRunResult>();
    late final VoidCallback unsub;
    unsub = ref.read(sseServiceProvider.notifier).onEvent(
      const <String>['plugin:run_finished', 'plugin:run', 'plugin:run_updated'],
      (data, _) {
        final parsed = LinkTestPluginRunResult.fromJson(data);
        if (parsed.id == runId && parsed.isFinished && !completer.isCompleted) {
          completer.complete(parsed);
        }
      },
    );
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<dynamic>('/plugin-runs/$runId');
      final current = LinkTestPluginRunResult.fromJson(asJsonMap(raw));
      if (current.isFinished && !completer.isCompleted) {
        completer.complete(current);
      }
      return await completer.future;
    } finally {
      unsub();
    }
  }
}

final linkTestsProvider = NotifierProvider<LinkTestsNotifier, LinkTestsState>(
  LinkTestsNotifier.new,
);

/// Handoff efêmero em memória de Topology / DeviceDetail para o wizard de LinkTests.
final pendingLinkTestDraftProvider = StateProvider<LinkTestRequestDraft?>(
  (ref) => null,
);
