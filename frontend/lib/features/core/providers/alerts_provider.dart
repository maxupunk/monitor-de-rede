import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/models/pagination.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/core/utils/latest_request.dart';
import 'package:netmonitor_app/features/core/models/alert_models.dart';

/// Marca "não mexer" do `copyWith`: nulo é um valor (a busca deu certo).
const Object _keep = Object();

@immutable
class AlertsState {
  const AlertsState({
    this.alertEvents = const <AlertEvent>[],
    this.alertRules = const <AlertRule>[],
    this.ruleTemplates = const <AlertRuleTemplate>[],
    this.ruleCategories = const <String, String>{},
    this.historyItems = const <AlertEvent>[],
    this.historyMeta,
    this.rcaSummary,
    this.loading = false,
    this.loaded = false,
    this.listError,
    this.rulesLoading = false,
    this.rulesLoaded = false,
    this.rulesError,
    this.catalogLoading = false,
    this.catalogError,
    this.rcaLoading = false,
    this.historyLoading = false,
    this.historyLoaded = false,
    this.historyError,
    this.error,
  });

  final List<AlertEvent> alertEvents;
  final List<AlertRule> alertRules;
  final List<AlertRuleTemplate> ruleTemplates;
  final Map<String, String> ruleCategories;
  final List<AlertEvent> historyItems;
  final PaginationMeta? historyMeta;
  final RootCauseAnalysisSummary? rcaSummary;
  final bool loading;

  /// A lista de alertas já foi lida ao menos uma vez. Antes disso, vazio não
  /// quer dizer "sem alertas".
  final bool loaded;

  /// Cada busca tem o seu erro: a de regras não apaga a falha da de alertas.
  final String? listError;
  final bool rulesLoading;
  final bool rulesLoaded;
  final String? rulesError;
  final bool catalogLoading;
  final String? catalogError;
  final bool rcaLoading;
  final bool historyLoading;
  final bool historyLoaded;
  final String? historyError;

  /// Falha da última ação (silenciar, salvar regra...).
  final String? error;

  List<AlertEvent> get activeAlerts =>
      alertEvents.where((a) => !a.isResolved).toList(growable: false);

  List<AlertEvent> get resolvedAlerts =>
      alertEvents.where((a) => a.isResolved).toList(growable: false);

  /// O resumo do dashboard (KPI e card de alertas), de uma regra só.
  AlertsAttention attention(DateTime now) =>
      AlertsAttention.of(activeAlerts, now);

  AlertsState copyWith({
    List<AlertEvent>? alertEvents,
    List<AlertRule>? alertRules,
    List<AlertRuleTemplate>? ruleTemplates,
    Map<String, String>? ruleCategories,
    List<AlertEvent>? historyItems,
    PaginationMeta? historyMeta,
    RootCauseAnalysisSummary? rcaSummary,
    bool? loading,
    bool? loaded,
    Object? listError = _keep,
    bool? rulesLoading,
    bool? rulesLoaded,
    Object? rulesError = _keep,
    bool? catalogLoading,
    Object? catalogError = _keep,
    bool? rcaLoading,
    bool? historyLoading,
    bool? historyLoaded,
    Object? historyError = _keep,
    String? error,
    bool clearError = false,
  }) {
    return AlertsState(
      alertEvents: alertEvents ?? this.alertEvents,
      alertRules: alertRules ?? this.alertRules,
      ruleTemplates: ruleTemplates ?? this.ruleTemplates,
      ruleCategories: ruleCategories ?? this.ruleCategories,
      historyItems: historyItems ?? this.historyItems,
      historyMeta: historyMeta ?? this.historyMeta,
      rcaSummary: rcaSummary ?? this.rcaSummary,
      loading: loading ?? this.loading,
      loaded: loaded ?? this.loaded,
      listError: identical(listError, _keep)
          ? this.listError
          : listError as String?,
      rulesLoading: rulesLoading ?? this.rulesLoading,
      rulesLoaded: rulesLoaded ?? this.rulesLoaded,
      rulesError: identical(rulesError, _keep)
          ? this.rulesError
          : rulesError as String?,
      catalogLoading: catalogLoading ?? this.catalogLoading,
      catalogError: identical(catalogError, _keep)
          ? this.catalogError
          : catalogError as String?,
      rcaLoading: rcaLoading ?? this.rcaLoading,
      historyLoading: historyLoading ?? this.historyLoading,
      historyLoaded: historyLoaded ?? this.historyLoaded,
      historyError: identical(historyError, _keep)
          ? this.historyError
          : historyError as String?,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

class AlertsNotifier extends Notifier<AlertsState> {
  final LatestRequest _listRequest = LatestRequest();
  final LatestRequest _rulesRequest = LatestRequest();
  final LatestRequest _historyRequest = LatestRequest();

  /// Alertas que mudaram com a lista em voo: a resposta foi lida antes da
  /// mudança e não pode desfazê-la.
  final Set<int> _changedDuringFetch = <int>{};

  /// O recorte da última busca de regras, para refazê-la na reconexão.
  Map<String, dynamic> _rulesQuery = const <String, dynamic>{};

  @override
  AlertsState build() {
    _changedDuringFetch.clear();
    _rulesQuery = const <String, dynamic>{};
    return const AlertsState();
  }

  Future<void> fetchActiveAlerts() async {
    final ticket = _listRequest.begin();
    _changedDuringFetch.clear();
    state = state.copyWith(loading: true);
    try {
      final raw = await ref.read(apiClientProvider).get<dynamic>('/alerts');
      if (!_listRequest.isCurrent(ticket)) return;
      final fetched = PaginatedResult<AlertEvent>.fromDynamic(
        raw,
        AlertEvent.fromJson,
      ).data;
      final changed = <int, AlertEvent>{
        for (final a in state.alertEvents)
          if (_changedDuringFetch.contains(a.id)) a.id: a,
      };
      final ids = fetched.map((a) => a.id).toSet();
      // Mudou no meio da busca e a tela ainda não o conhecia: a resposta traz
      // o estado de antes, e o evento não volta.
      final stale = ids.any(
        (id) => _changedDuringFetch.contains(id) && !changed.containsKey(id),
      );
      state = state.copyWith(
        alertEvents: <AlertEvent>[
          ...changed.values.where((a) => !ids.contains(a.id)),
          ...fetched.map((a) => changed[a.id] ?? a),
        ],
        loading: false,
        loaded: true,
        listError: null,
      );
      if (stale) await fetchActiveAlerts();
    } catch (err) {
      if (!_listRequest.isCurrent(ticket)) return;
      state = state.copyWith(loading: false, listError: describeError(err));
    }
  }

  /// Depois de uma queda do SSE, refaz só o que alguma tela já tinha aberto:
  /// o que mudou no intervalo não será reenviado.
  Future<void> refreshLoaded() async {
    await Future.wait<void>(<Future<void>>[
      if (state.loaded || state.listError != null) fetchActiveAlerts(),
      if (state.rulesLoaded) _loadRules(),
      if (state.rcaSummary != null) fetchRootCauseAnalysis(),
      if (state.historyLoaded) fetchHistory(),
    ]);
  }

  /// A causa raiz é calculada na central: muda quando um alerta abre ou fecha.
  Future<void> refreshRootCauseIfLoaded() async {
    if (state.rcaSummary != null) await fetchRootCauseAnalysis();
  }

  Future<void> fetchHistory({int page = 1, bool append = false}) async {
    final ticket = _historyRequest.begin();
    state = state.copyWith(historyLoading: true, historyError: null);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<dynamic>(
            '/alerts',
            queryParameters: <String, dynamic>{'page': page, 'limit': 30},
          );
      final paginated = PaginatedResult<AlertEvent>.fromDynamic(
        raw,
        AlertEvent.fromJson,
        fallbackPerPage: 30,
      );
      if (!_historyRequest.isCurrent(ticket)) return;
      state = state.copyWith(
        historyItems: append
            ? appendPage(state.historyItems, paginated.data, (a) => a.id)
            : paginated.data,
        historyMeta: raw is Map && raw['meta'] is Map ? paginated.meta : null,
        historyLoading: false,
        historyLoaded: true,
      );
    } catch (err) {
      if (!_historyRequest.isCurrent(ticket)) return;
      state = state.copyWith(
        historyLoading: false,
        historyError: describeError(err),
      );
    }
  }

  Future<void> fetchRootCauseAnalysis() async {
    state = state.copyWith(rcaLoading: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<Map<String, dynamic>>('/alerts/root-cause-analysis');
      state = state.copyWith(
        rcaSummary: RootCauseAnalysisSummary.fromJson(raw),
        rcaLoading: false,
      );
    } catch (_) {
      state = state.copyWith(rcaLoading: false);
    }
  }

  /// A falha sobe para a folha: nulo ali diria "sem correlação".
  Future<AlertCorrelation> fetchCorrelation(int alertId) async {
    final raw = await ref
        .read(apiClientProvider)
        .get<Map<String, dynamic>>('/alerts/$alertId/correlation');
    return AlertCorrelation.fromJson(raw);
  }

  /// A falha sobe para o card: lista vazia diria "nenhuma oscilação".
  Future<List<ScopeInstability>> fetchInstability({
    String? scopeKey,
    int hours = 24,
  }) async {
    final raw = await ref
        .read(apiClientProvider)
        .get<dynamic>(
          '/alerts/instability',
          queryParameters: <String, dynamic>{
            'scopeKey': ?scopeKey,
            'hours': hours,
          },
        );
    return asJsonList<ScopeInstability>(raw, ScopeInstability.fromJson);
  }

  /// A central repete a checagem antes de reconhecer: o alerta pode voltar
  /// resolvido, e a resposta pode levar alguns segundos.
  Future<({bool ok, String? message})> acknowledgeAlert(int alertId) async {
    try {
      final res = await ref
          .read(apiClientProvider)
          .post<Map<String, dynamic>>('/alerts/$alertId/acknowledge');
      if (res['event'] is Map) {
        upsertAlertEvent(AlertEvent.fromJson(asJsonMap(res['event'])));
      } else {
        patchAlertEvent(
          alertId,
          status: res['resolved'] == true ? 'resolved' : 'acknowledged',
        );
      }
      return (ok: true, message: res['message'] as String?);
    } catch (err) {
      return (ok: false, message: describeActionError(err));
    }
  }

  /// Repete a checagem do alvo. `checkable` falso: o alerta é de evento (sem
  /// monitor) e não havia o que checar — a tela oferece encerrar.
  Future<({bool ok, bool resolved, bool checkable, String? message})>
  verifyAlert(int alertId) async {
    try {
      final res = await ref
          .read(apiClientProvider)
          .post<Map<String, dynamic>>('/alerts/$alertId/verify');
      if (res['event'] is Map) {
        upsertAlertEvent(AlertEvent.fromJson(asJsonMap(res['event'])));
      }
      return (
        ok: true,
        resolved: res['resolved'] == true,
        checkable: res['checkable'] != false,
        message: res['message'] as String?,
      );
    } catch (err) {
      return (
        ok: false,
        resolved: false,
        checkable: true,
        message: describeError(err),
      );
    }
  }

  /// Encerra o alerta à mão (a condição já passou e a volta não chegou).
  Future<({bool ok, String? message})> closeAlert(int alertId) async {
    try {
      final res = await ref
          .read(apiClientProvider)
          .post<Map<String, dynamic>>('/alerts/$alertId/close');
      if (res['event'] is Map) {
        upsertAlertEvent(AlertEvent.fromJson(asJsonMap(res['event'])));
      }
      return (ok: true, message: res['message'] as String?);
    } catch (err) {
      return (ok: false, message: describeError(err));
    }
  }

  Future<({bool ok, int resolvedCount, String? message})>
  verifyAllAlerts() async {
    try {
      final res = await ref
          .read(apiClientProvider)
          .post<Map<String, dynamic>>('/alerts/verify-all');
      await fetchActiveAlerts();
      return (
        ok: true,
        resolvedCount: parseIntOrNull(res['resolvedCount']) ?? 0,
        message: res['message'] as String?,
      );
    } catch (err) {
      return (ok: false, resolvedCount: 0, message: describeActionError(err));
    }
  }

  Future<bool> silenceAlert(int alertId, int durationMinutes) async {
    try {
      final res = await ref
          .read(apiClientProvider)
          .post<Map<String, dynamic>>(
            '/alerts/$alertId/silence',
            data: <String, dynamic>{
              'minutes': durationMinutes,
              'durationMinutes': durationMinutes,
            },
          );
      if (res['event'] is Map) {
        upsertAlertEvent(AlertEvent.fromJson(asJsonMap(res['event'])));
      } else {
        patchAlertEvent(
          alertId,
          status: 'silenced',
          silencedUntil: DateTime.now()
              .toUtc()
              .add(Duration(minutes: durationMinutes))
              .toIso8601String(),
        );
      }
      return true;
    } catch (err) {
      state = state.copyWith(error: describeError(err));
      return false;
    }
  }

  /// Encerra o silêncio antes do prazo: o alerta volta a avisar.
  Future<bool> unsilenceAlert(int alertId) async {
    try {
      final res = await ref
          .read(apiClientProvider)
          .delete<Map<String, dynamic>>('/alerts/$alertId/silence');
      upsertAlertEvent(AlertEvent.fromJson(asJsonMap(res['event'])));
      return true;
    } catch (err) {
      state = state.copyWith(error: describeError(err));
      return false;
    }
  }

  Future<List<AlertRule>> fetchAlertRules({
    int? siteId,
    int? deviceId,
    int? monitorId,
    bool includeGlobal = false,
  }) {
    _rulesQuery = <String, dynamic>{
      'siteId': ?siteId,
      'deviceId': ?deviceId,
      'monitorId': ?monitorId,
      if (includeGlobal) 'includeGlobal': 'true',
    };
    return _loadRules();
  }

  Future<List<AlertRule>> _loadRules() async {
    final ticket = _rulesRequest.begin();
    state = state.copyWith(rulesLoading: true, rulesError: null);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<dynamic>(
            '/alert-rules',
            queryParameters: _rulesQuery.isEmpty ? null : _rulesQuery,
          );
      final rules = asJsonList<AlertRule>(raw, AlertRule.fromJson);
      if (_rulesRequest.isCurrent(ticket)) {
        state = state.copyWith(
          alertRules: rules,
          rulesLoading: false,
          rulesLoaded: true,
        );
      }
      return rules;
    } catch (err) {
      if (_rulesRequest.isCurrent(ticket)) {
        state = state.copyWith(
          rulesLoading: false,
          rulesError: describeError(err),
        );
      }
      return const <AlertRule>[];
    }
  }

  /// Aplica `alert_rule:created|updated`. O evento pode não trazer o escopo:
  /// a regra conhecida o mantém, e a desconhecida é buscada na central.
  /// `true` quando é preciso recarregar.
  bool applyRealtimeRule(Map<String, dynamic> data) {
    final id = parseIntOrNull(data['id']);
    if (id == null || !state.rulesLoaded) return false;
    final index = state.alertRules.indexWhere((r) => r.id == id);
    if (index == -1) return true;
    upsertAlertRule(state.alertRules[index].mergeRealtime(data));
    return !data.containsKey('deviceId');
  }

  Future<void> refreshRulesIfLoaded() async {
    if (state.rulesLoaded) await _loadRules();
  }

  Future<void> fetchRuleCatalog({
    int? siteId,
    int? deviceId,
    int? monitorId,
  }) async {
    state = state.copyWith(catalogLoading: true, catalogError: null);
    try {
      final params = <String, dynamic>{
        'siteId': ?siteId,
        'deviceId': ?deviceId,
        'monitorId': ?monitorId,
      };
      final raw = await ref
          .read(apiClientProvider)
          .get<Map<String, dynamic>>(
            '/alert-rules/catalog',
            queryParameters: params.isEmpty ? null : params,
          );
      state = state.copyWith(
        ruleTemplates: asJsonList<AlertRuleTemplate>(
          raw['templates'],
          AlertRuleTemplate.fromJson,
        ),
        ruleCategories: asStringMap(raw['categories']),
        catalogLoading: false,
      );
    } catch (err) {
      state = state.copyWith(
        catalogLoading: false,
        catalogError: describeError(err),
      );
    }
  }

  Future<({bool ok, int created, int skipped, String? message})>
  applyCatalogRules(
    List<String> keys, {
    int? siteId,
    int? deviceId,
    int? monitorId,
  }) async {
    try {
      final res = await ref
          .read(apiClientProvider)
          .post<Map<String, dynamic>>(
            '/alert-rules/catalog',
            data: <String, dynamic>{
              'keys': keys,
              'siteId': siteId,
              'deviceId': deviceId,
              'monitorId': monitorId,
            },
          );
      final created = asJsonList<AlertRule>(res['created'], AlertRule.fromJson);
      for (final rule in created) {
        upsertAlertRule(rule);
      }
      await fetchRuleCatalog(
        siteId: siteId,
        deviceId: deviceId,
        monitorId: monitorId,
      );
      return (
        ok: true,
        created: created.length,
        skipped: res['skipped'] is List ? (res['skipped'] as List).length : 0,
        message: null,
      );
    } catch (err) {
      return (
        ok: false,
        created: 0,
        skipped: 0,
        message: describeActionError(err),
      );
    }
  }

  Future<bool> createAlertRule(Map<String, dynamic> payload) async {
    try {
      final raw = await ref
          .read(apiClientProvider)
          .post<Map<String, dynamic>>('/alert-rules', data: payload);
      upsertAlertRule(AlertRule.fromJson(raw));
      return true;
    } catch (err) {
      state = state.copyWith(error: describeError(err));
      return false;
    }
  }

  Future<bool> updateAlertRule(int id, Map<String, dynamic> payload) async {
    try {
      final raw = await ref
          .read(apiClientProvider)
          .put<Map<String, dynamic>>('/alert-rules/$id', data: payload);
      upsertAlertRule(AlertRule.fromJson(raw));
      return true;
    } catch (err) {
      state = state.copyWith(error: describeError(err));
      return false;
    }
  }

  Future<bool> deleteAlertRule(int id) async {
    try {
      await ref.read(apiClientProvider).delete<dynamic>('/alert-rules/$id');
      removeAlertRule(id);
      return true;
    } catch (err) {
      state = state.copyWith(error: describeError(err));
      return false;
    }
  }

  /// Aplica `alert:triggered|updated` sobre o que já se sabe do alerta.
  void applyRealtimeAlert(Map<String, dynamic> data, {String? receivedAt}) {
    final id = parseIntOrNull(data['id'] ?? data['alertEventId']);
    if (id == null) return;
    final known = state.alertEvents
        .where((a) => a.id == id)
        .followedBy(state.historyItems.where((a) => a.id == id))
        .firstOrNull;
    upsertAlertEvent(
      known?.mergeRealtime(data) ??
          AlertEvent.fromJson(<String, dynamic>{
            ...data,
            'createdAt': data['createdAt'] ?? data['startedAt'] ?? receivedAt,
          }),
    );
  }

  /// Muda o alerta em todas as listas da tela (recentes e histórico).
  void _change(int id, AlertEvent Function(AlertEvent alert) change) {
    _changedDuringFetch.add(id);
    List<AlertEvent> apply(List<AlertEvent> list) =>
        list.map((a) => a.id == id ? change(a) : a).toList(growable: false);
    state = state.copyWith(
      alertEvents: apply(state.alertEvents),
      historyItems: apply(state.historyItems),
    );
  }

  void upsertAlertEvent(AlertEvent event) {
    _change(event.id, (_) => event);
    final index = state.alertEvents.indexWhere((a) => a.id == event.id);
    if (index == -1) {
      state = state.copyWith(
        alertEvents: <AlertEvent>[event, ...state.alertEvents],
      );
    }
  }

  void patchAlertEvent(
    int id, {
    String? status,
    String? resolvedAt,
    String? silencedUntil,
  }) {
    _change(
      id,
      (a) => a.copyWith(
        status: status,
        resolvedAt: resolvedAt,
        silencedUntil: silencedUntil,
      ),
    );
  }

  void applyAiSummary(int id, Map<String, dynamic> summary) => _change(
    id,
    (a) =>
        a.copyWith(data: <String, dynamic>{...?a.data, 'aiSummary': summary}),
  );

  void applyDeciderTriage(int id, Map<String, dynamic> triage) => _change(
    id,
    (a) => a.copyWith(
      data: <String, dynamic>{...?a.data, 'deciderTriage': triage},
    ),
  );

  void upsertAlertRule(AlertRule rule) {
    final index = state.alertRules.indexWhere((r) => r.id == rule.id);
    if (index == -1) {
      state = state.copyWith(
        alertRules: <AlertRule>[...state.alertRules, rule],
      );
    } else {
      final copy = List<AlertRule>.from(state.alertRules);
      copy[index] = rule;
      state = state.copyWith(alertRules: copy);
    }
  }

  /// A central apaga os alertas junto com a regra: nenhum outro evento os
  /// tiraria da tela.
  void removeAlertRule(int id) {
    List<AlertEvent> others(List<AlertEvent> list) =>
        list.where((a) => a.alertRuleId != id).toList(growable: false);
    state = state.copyWith(
      alertEvents: others(state.alertEvents),
      historyItems: others(state.historyItems),
      alertRules: state.alertRules
          .where((r) => r.id != id)
          .toList(growable: false),
    );
  }
}

final alertsProvider = NotifierProvider<AlertsNotifier, AlertsState>(
  AlertsNotifier.new,
);
