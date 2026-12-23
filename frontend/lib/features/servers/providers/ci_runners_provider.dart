import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/core/realtime/stream_resync.dart';

/// Conferir, criar e diagnosticar falam com o GitHub várias vezes (até 15 s
/// cada) e com o agente, antes de responder.
const Duration _githubTimeout = Duration(seconds: 90);

/// Estado em memória dos pools e limites por servidor de runners (ADR 029).
///
/// Atualizações ao vivo chegam exclusivamente via SSE (`deploys:runner-pool` e
/// `deploys:runner-host`). Zero polling.
@immutable
class CiRunnersState {
  const CiRunnersState({
    this.pools = const <RunnerPoolView>[],
    this.hosts = const <RunnerHostView>[],
    this.loading = false,
    this.loaded = false,
    this.error,
  });

  final List<RunnerPoolView> pools;
  final List<RunnerHostView> hosts;
  final bool loading;
  final bool loaded;
  final String? error;

  RunnerPoolView? byId(int id) {
    for (final pool in pools) {
      if (pool.id == id) return pool;
    }
    return null;
  }

  RunnerHostView? hostFor(int agentId) {
    for (final host in hosts) {
      if (host.agentId == agentId) return host;
    }
    return null;
  }

  CiRunnersState copyWith({
    List<RunnerPoolView>? pools,
    List<RunnerHostView>? hosts,
    bool? loading,
    bool? loaded,
    String? error,
    bool clearError = false,
  }) {
    return CiRunnersState(
      pools: pools ?? this.pools,
      hosts: hosts ?? this.hosts,
      loading: loading ?? this.loading,
      loaded: loaded ?? this.loaded,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

/// Gerencia pools de runners do GitHub e limites por servidor (ADR 029).
///
/// HTTP ocorre apenas na carga inicial e em ações explícitas do usuário;
/// snapshots e remoções chegam pelo barramento SSE (`deploys:runner-pool` e
/// `deploys:runner-host`).
class CiRunnersNotifier extends Notifier<CiRunnersState> {
  @override
  CiRunnersState build() {
    // A remoção de um pool que passou com o SSE caído não é reenviada.
    onSseReconnected(ref, () {
      if (state.loaded) fetchPools();
    });
    return const CiRunnersState();
  }

  ApiClient get _api => ref.read(apiClientProvider);

  List<RunnerPoolView> _upsertSorted(
    List<RunnerPoolView> current,
    RunnerPoolView pool,
  ) {
    final next = <RunnerPoolView>[
      for (final item in current)
        if (item.id != pool.id) item,
      pool,
    ]..sort((a, b) => a.id.compareTo(b.id));
    return List<RunnerPoolView>.unmodifiable(next);
  }

  List<RunnerHostView> _upsertHostSorted(
    List<RunnerHostView> current,
    RunnerHostView host,
  ) {
    final next = <RunnerHostView>[
      for (final item in current)
        if (item.agentId != host.agentId) item,
      host,
    ]..sort(_compareHostsByName);
    return List<RunnerHostView>.unmodifiable(next);
  }

  static int _compareHostsByName(RunnerHostView a, RunnerHostView b) {
    final byName = a.agentName.toLowerCase().compareTo(
      b.agentName.toLowerCase(),
    );
    return byName != 0 ? byName : a.agentId.compareTo(b.agentId);
  }

  /// Carga pontual da lista de pools e limites por servidor.
  Future<void> load() => fetchPools();

  /// Carga pontual da lista de pools e limites ao abrir a página ou atualizar.
  Future<void> fetchPools() async {
    state = state.copyWith(loading: true, clearError: true);
    try {
      final raw = await _api.get<Map<String, dynamic>>('/deploys/runners');
      final parsedPools = asJsonList(raw['pools'], RunnerPoolView.fromJson)
        ..sort((a, b) => a.id.compareTo(b.id));
      final parsedHosts = asJsonList(raw['hosts'], RunnerHostView.fromJson)
        ..sort(_compareHostsByName);
      state = state.copyWith(
        pools: List<RunnerPoolView>.unmodifiable(parsedPools),
        hosts: List<RunnerHostView>.unmodifiable(parsedHosts),
        loading: false,
        loaded: true,
      );
    } catch (err) {
      state = state.copyWith(
        loading: false,
        error: describeError(
          err,
          fallback: 'Não foi possível carregar os pools de runners.',
        ),
      );
    }
  }

  /// Aplica diretamente o payload SSE de `deploys:runner-host` sem chamar a API.
  void applyHostPayload(Map<String, dynamic> payload) {
    final parsed = RunnerHostView.tryFromJson(payload);
    if (parsed == null) return;
    state = state.copyWith(
      hosts: _upsertHostSorted(state.hosts, parsed),
      loaded: true,
    );
  }

  /// Atualiza os limites de runners de um servidor (`PUT /deploys/runners/github/hosts/{agentId}`).
  Future<RunnerHostView> updateHostLimits(
    int agentId,
    RunnerHostLimitsInput input,
  ) async {
    final raw = await _api.put<Map<String, dynamic>>(
      '/deploys/runners/github/hosts/$agentId',
      data: input.toJson(),
    );
    final updated = RunnerHostView.fromJson(raw);
    state = state.copyWith(
      hosts: _upsertHostSorted(state.hosts, updated),
      loaded: true,
      clearError: true,
    );
    return updated;
  }

  /// Aplica diretamente o payload SSE de `deploys:runner-pool` sem chamar a API.
  ///
  /// Aceita tanto um snapshot completo (`RunnerPoolView`) quanto o marcador de
  /// remoção (`{id, deleted: true}`).
  void applyPoolPayload(Map<String, dynamic> data) {
    final id = parseIntOrNull(data['id']);
    if (parseBool(data['deleted']) && id != null) {
      final remaining = state.pools
          .where((p) => p.id != id)
          .toList(growable: false);
      state = state.copyWith(
        pools: List<RunnerPoolView>.unmodifiable(remaining),
        loaded: true,
      );
      return;
    }

    final parsed = RunnerPoolView.tryFromJson(data);
    if (parsed == null) return;
    state = state.copyWith(
      pools: _upsertSorted(state.pools, parsed),
      loaded: true,
    );
  }

  /// Conferência ao vivo de prontidão antes de criar um pool.
  Future<RunnerReadinessView> checkReadiness(RunnerPoolInput input) async {
    final raw = await _api.post<Map<String, dynamic>>(
      '/deploys/runners/github/readiness',
      data: input.toJson(),
      timeout: _githubTimeout,
    );
    return RunnerReadinessView.fromJson(raw);
  }

  /// Cria um novo pool e insere o retorno imediatamente no estado em memória.
  Future<RunnerPoolView> createPool(RunnerPoolInput input) async {
    final raw = await _api.post<Map<String, dynamic>>(
      '/deploys/runners/github/pools',
      data: input.toJson(),
      timeout: _githubTimeout,
    );
    final created = RunnerPoolView.fromJson(raw);
    state = state.copyWith(
      pools: _upsertSorted(state.pools, created),
      loaded: true,
      clearError: true,
    );
    return created;
  }

  /// Atualiza configurações/quantidade/pausa de um pool existente.
  Future<RunnerPoolView> updatePool(int id, RunnerPoolPatch patch) async {
    final raw = await _api.patch<Map<String, dynamic>>(
      '/deploys/runners/github/pools/$id',
      data: patch.toJson(),
    );
    final updated = RunnerPoolView.fromJson(raw);
    state = state.copyWith(
      pools: _upsertSorted(state.pools, updated),
      loaded: true,
      clearError: true,
    );
    return updated;
  }

  /// Solicita a remoção do pool (retorna 202; some definitivamente pelo SSE).
  Future<void> deletePool(int id) async {
    await _api.delete<dynamic>('/deploys/runners/github/pools/$id');
    final existing = state.byId(id);
    if (existing != null) {
      state = state.copyWith(
        pools: _upsertSorted(
          state.pools,
          existing.copyWith(status: 'removing', enabled: false),
        ),
      );
    }
  }

  /// Solicita parada imediata de um runner efêmero específico.
  Future<void> stopRunner(int poolId, int runnerId) async {
    await _api.post<dynamic>(
      '/deploys/runners/github/pools/$poolId/runners/$runnerId/stop',
      data: const <String, dynamic>{},
    );
  }

  /// Ativa a política `all_external_contributors` para PRs de fork no repositório.
  Future<void> enableForkApproval({
    required int connectionId,
    required String repository,
  }) async {
    await _api.post<dynamic>(
      '/deploys/runners/github/fork-approval',
      data: <String, dynamic>{
        'connectionId': connectionId,
        'repository': repository,
      },
      timeout: _githubTimeout,
    );
  }

  /// Consulta paginada do histórico de runners executados em um pool.
  Future<RunnerHistoryPage> fetchHistory(
    int poolId, {
    int page = 1,
    int perPage = 20,
  }) async {
    final raw = await _api.get<Map<String, dynamic>>(
      '/deploys/runners/$poolId/history',
      queryParameters: <String, dynamic>{'page': page, 'perPage': perPage},
    );
    return RunnerHistoryPage.fromJson(raw);
  }

  /// Consulta o diagnóstico somente leitura dos workflows e execuções recentes
  /// no GitHub Actions para um pool (`GET /deploys/runners/pools/{id}/diagnostics`).
  Future<RunnerPoolDiagnostics> fetchDiagnostics(int poolId) async {
    final raw = await _api.get<Map<String, dynamic>>(
      '/deploys/runners/pools/$poolId/diagnostics',
      timeout: _githubTimeout,
    );
    return RunnerPoolDiagnostics.fromJson(raw);
  }
}

final ciRunnersProvider = NotifierProvider<CiRunnersNotifier, CiRunnersState>(
  CiRunnersNotifier.new,
);
