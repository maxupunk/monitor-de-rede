import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/servers/models/database_models.dart';
import 'package:netmonitor_app/features/servers/utils/collection_helpers.dart';
import 'package:netmonitor_app/features/servers/utils/latest_request.dart';

export 'system_database_provider.dart';

/// Alcançar o banco passa pelo agente, que pode estar reconectando: o servidor
/// espera até cerca de um minuto. O limite padrão (15 s) desistiria antes e
/// mostraria como falha o que ainda está em andamento.
const Duration _reachTimeout = Duration(minutes: 2);

String databaseJobKey(String kind, int connectionId) => '$kind:$connectionId';

@immutable
class DatabasesState {
  const DatabasesState({
    this.connections = const <DatabaseConnectionResponse>[],
    this.jobs = const <String, DatabaseJobSnapshot>{},
    this.agents = const <AgentRouteOption>[],
    this.containers = const DatabaseContainersResponse(),
    this.containersLoading = false,
    this.containersError,
    this.loading = false,
    this.loaded = false,
    this.error,
  });

  final List<DatabaseConnectionResponse> connections;
  final Map<String, DatabaseJobSnapshot> jobs;
  final List<AgentRouteOption> agents;
  final DatabaseContainersResponse containers;
  final bool containersLoading;
  final String? containersError;
  final bool loading;
  final bool loaded;
  final String? error;

  DatabaseJobSnapshot? jobFor(String kind, int connectionId) =>
      jobs[databaseJobKey(kind, connectionId)];

  DatabasesState copyWith({
    List<DatabaseConnectionResponse>? connections,
    Map<String, DatabaseJobSnapshot>? jobs,
    List<AgentRouteOption>? agents,
    DatabaseContainersResponse? containers,
    bool? containersLoading,
    String? containersError,
    bool clearContainersError = false,
    bool? loading,
    bool? loaded,
    String? error,
    bool clearError = false,
  }) {
    return DatabasesState(
      connections: connections ?? this.connections,
      jobs: jobs ?? this.jobs,
      agents: agents ?? this.agents,
      containers: containers ?? this.containers,
      containersLoading: containersLoading ?? this.containersLoading,
      containersError: clearContainersError
          ? null
          : (containersError ?? this.containersError),
      loading: loading ?? this.loading,
      loaded: loaded ?? this.loaded,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

/// Estado de conexões de banco de dados & jobs de backup/restauração (ADR 013).
/// Andamento em tempo real exclusivamente por SSE (`database_jobs:updated`).
class DatabasesNotifier extends Notifier<DatabasesState> {
  final LatestRequest _connectionsRequest = LatestRequest();

  @override
  DatabasesState build() {
    // Ao (re)conectar, o servidor manda de novo os jobs que existem. O que
    // ficou "em andamento" aqui pode ter acabado enquanto a conexão estava
    // fora, ou sumido num reinício: sai, e volta só se ainda existir.
    ref.onDispose(
      ref.read(sseServiceProvider.notifier).onEvent(<String>[
        'stream:connected',
      ], (_, _) => _catchUp()),
    );
    // Eventos perdidos com a conexão de pé, ou o NetMonitor restaurado.
    ref.onDispose(
      ref.read(sseServiceProvider.notifier).onEvent(<String>[
        'stream:resync',
      ], (_, _) => refreshIfLoaded()),
    );
    return const DatabasesState();
  }

  /// O que mudou com a conexão fora do ar não é reenviado: além dos jobs, as
  /// conexões que já estão na tela são lidas de novo, uma vez.
  void _catchUp() {
    _dropRunningJobs();
    refreshIfLoaded();
  }

  void _dropRunningJobs() {
    if (!state.jobs.values.any((job) => job.isRunning)) return;
    state = state.copyWith(
      jobs: Map<String, DatabaseJobSnapshot>.unmodifiable(
        <String, DatabaseJobSnapshot>{
          for (final entry in state.jobs.entries)
            if (!entry.value.isRunning) entry.key: entry.value,
        },
      ),
    );
  }

  ApiClient get _api => ref.read(apiClientProvider);

  Future<bool> fetchConnections() async {
    final ticket = _connectionsRequest.begin();
    state = state.copyWith(loading: true, clearError: true);
    try {
      final raw = await _api.get<List<dynamic>>('/databases');
      if (!_connectionsRequest.isCurrent(ticket)) return true;
      final parsed = asJsonList(raw, DatabaseConnectionResponse.fromJson);
      state = state.copyWith(
        connections: List<DatabaseConnectionResponse>.unmodifiable(parsed),
        loading: false,
        loaded: true,
      );
      return true;
    } catch (err) {
      if (!_connectionsRequest.isCurrent(ticket)) return false;
      state = state.copyWith(
        loading: false,
        error: describeError(
          err,
          fallback: 'Erro ao carregar as conexões de banco',
        ),
      );
      return false;
    }
  }

  void refreshIfLoaded() {
    if (state.loaded) {
      fetchConnections();
    }
  }

  Future<void> fetchAgents() async {
    try {
      final raw = await _api.get<List<dynamic>>('/databases/agents');
      final parsed = asJsonList(raw, AgentRouteOption.fromJson);
      state = state.copyWith(
        agents: List<AgentRouteOption>.unmodifiable(parsed),
      );
    } catch (_) {
      state = state.copyWith(agents: const <AgentRouteOption>[]);
    }
  }

  Future<void> fetchContainers() async {
    state = state.copyWith(containersLoading: true, clearContainersError: true);
    try {
      final raw = await _api.get<Map<String, dynamic>>(
        '/databases/containers',
        timeout: _reachTimeout,
      );
      state = state.copyWith(
        containers: DatabaseContainersResponse.fromJson(raw),
        containersLoading: false,
      );
    } catch (err) {
      state = state.copyWith(
        containers: const DatabaseContainersResponse(),
        containersLoading: false,
        containersError: describeError(
          err,
          fallback: 'Não foi possível consultar os contêineres',
        ),
      );
    }
  }

  Future<DatabaseContainerResolution> resolveContainer(
    String hostKey,
    String containerId,
  ) async {
    final raw = await _api.post<Map<String, dynamic>>(
      '/databases/containers/resolve',
      data: <String, dynamic>{'hostKey': hostKey, 'containerId': containerId},
      timeout: _reachTimeout,
    );
    return DatabaseContainerResolution.fromJson(raw);
  }

  void applyJob(Map<String, dynamic> payload) {
    final snapshot = DatabaseJobSnapshot.tryFromJson(payload);
    if (snapshot == null) return;
    _applyJobSnapshot(snapshot);
  }

  void _applyJobSnapshot(DatabaseJobSnapshot snapshot) {
    final key = databaseJobKey(snapshot.kind, snapshot.connectionId);
    final current = state.jobs[key];
    if (current != null && _isStaleSnapshot(current, snapshot)) return;
    state = state.copyWith(
      jobs: Map<String, DatabaseJobSnapshot>.unmodifiable(
        <String, DatabaseJobSnapshot>{...state.jobs, key: snapshot},
      ),
    );
  }

  /// A resposta HTTP que iniciou o job pode chegar depois do SSE que já o
  /// terminou: um job encerrado não volta a "em andamento".
  static bool _isStaleSnapshot(
    DatabaseJobSnapshot current,
    DatabaseJobSnapshot incoming,
  ) {
    if (current.id == incoming.id) {
      return !current.isRunning && incoming.isRunning;
    }
    final currentAt = DateTime.tryParse(current.startedAt);
    final incomingAt = DateTime.tryParse(incoming.startedAt);
    return currentAt != null &&
        incomingAt != null &&
        currentAt.isAfter(incomingAt);
  }

  Future<DatabaseConnectionResponse> save(
    int? id,
    DatabaseConnectionInput input,
  ) async {
    final raw = id == null
        ? await _api.post<Map<String, dynamic>>(
            '/databases',
            data: input.toJson(),
          )
        : await _api.put<Map<String, dynamic>>(
            '/databases/$id',
            data: input.toJson(),
          );
    return _upsert(raw, clearFailedBackupJob: id != null);
  }

  /// Troca a conexão gravada pela que o servidor devolveu e, opcionalmente,
  /// limpa o snapshot local de falha antiga de backup (sem tocar em jobs ativos).
  DatabaseConnectionResponse _upsert(
    Map<String, dynamic> raw, {
    bool clearFailedBackupJob = false,
  }) {
    final saved = DatabaseConnectionResponse.fromJson(raw);
    Map<String, DatabaseJobSnapshot>? nextJobs;
    if (clearFailedBackupJob) {
      final key = databaseJobKey('backup', saved.id);
      final currentJob = state.jobs[key];
      if (currentJob != null &&
          !currentJob.isRunning &&
          currentJob.status == 'failed') {
        nextJobs = Map<String, DatabaseJobSnapshot>.unmodifiable(
          Map<String, DatabaseJobSnapshot>.from(state.jobs)..remove(key),
        );
      }
    }
    state = state.copyWith(
      connections: upsertSortedByName<DatabaseConnectionResponse>(
        state.connections,
        saved,
        idOf: (c) => c.id,
        nameOf: (c) => c.name,
      ),
      jobs: nextJobs,
    );
    return saved;
  }

  /// "Vincular a um contêiner": o endereço passa a acompanhá-lo.
  Future<DatabaseConnectionResponse> linkContainer(
    int id,
    DatabaseContainer container,
  ) async {
    final raw = await _api.put<Map<String, dynamic>>(
      '/databases/$id/container',
      data: <String, dynamic>{
        'hostKey': container.hostKey,
        'containerId': container.containerId,
      },
      timeout: _reachTimeout,
    );
    return _upsert(raw, clearFailedBackupJob: true);
  }

  /// Desfaz o vínculo: o endereço salvo fica fixo.
  Future<DatabaseConnectionResponse> unlinkContainer(int id) async {
    final raw = await _api.delete<Map<String, dynamic>>(
      '/databases/$id/container',
    );
    return _upsert(raw);
  }

  /// "Reencontrar endereço agora".
  Future<DatabaseConnectionResponse> followContainer(int id) async {
    final raw = await _api.post<Map<String, dynamic>>(
      '/databases/$id/container/follow',
      timeout: _reachTimeout,
    );
    return _upsert(raw, clearFailedBackupJob: true);
  }

  Future<void> remove(int id) async {
    await _api.delete<dynamic>('/databases/$id');
    state = state.copyWith(
      connections: List<DatabaseConnectionResponse>.unmodifiable(
        state.connections.where((c) => c.id != id),
      ),
      jobs: Map<String, DatabaseJobSnapshot>.unmodifiable(
        <String, DatabaseJobSnapshot>{
          for (final entry in state.jobs.entries)
            if (entry.value.connectionId != id) entry.key: entry.value,
        },
      ),
    );
  }

  Future<DatabaseProbeResponse> probe({
    int? id,
    required String engine,
    required String host,
    required int port,
    required String username,
    String? password,
    required String sslMode,
    int? viaProbeId,
  }) async {
    final raw = await _api.post<Map<String, dynamic>>(
      '/databases/probe',
      data: <String, dynamic>{
        'id': ?id,
        'engine': engine,
        'host': host,
        'port': port,
        'username': username,
        if (password != null && password.isNotEmpty) 'password': password,
        'sslMode': sslMode,
        'viaProbeId': viaProbeId,
      },
      timeout: _reachTimeout,
    );
    return DatabaseProbeResponse.fromJson(raw);
  }

  Future<DatabaseJobSnapshot?> runBackup(int id) async {
    final raw = await _api.post<Map<String, dynamic>>(
      '/databases/$id/backups',
      timeout: _reachTimeout,
    );
    final snap = DatabaseJobSnapshot.tryFromJson(raw);
    if (snap != null) _applyJobSnapshot(snap);
    return snap;
  }

  /// Pede o cancelamento de [job]. Vai junto o efeito que a tela mostrou: se
  /// ele mudou nesse meio-tempo, o servidor recusa e a pessoa lê o novo aviso.
  /// O "cancelando" e o fim chegam pelo SSE.
  Future<void> cancelJob(DatabaseJobSnapshot job) async {
    final raw = await _api.post<Map<String, dynamic>>(
      '/databases/jobs/${job.id}/cancel',
      data: <String, dynamic>{'window': job.cancel},
    );
    final snap = DatabaseJobSnapshot.tryFromJson(raw);
    // Só interessa o que já terminou: o "em andamento" da resposta é de antes
    // do pedido, e o SSE pode já ter trazido o "cancelando".
    if (snap != null && !snap.isRunning) _applyJobSnapshot(snap);
  }

  Future<List<DatabaseBackupResponse>> history(int id) async {
    final raw = await _api.get<List<dynamic>>('/databases/$id/backups');
    return List<DatabaseBackupResponse>.unmodifiable(
      asJsonList(raw, DatabaseBackupResponse.fromJson),
    );
  }

  /// "Importar cópia": envia o `.sql.gz` cru (NÃO multipart) para o histórico
  /// da conexão; dali ele se restaura como qualquer cópia.
  Future<DatabaseBackupImportResult> importBackup(
    int connectionId,
    Uint8List bytes, {
    void Function(int sent, int total)? onSendProgress,
  }) async {
    final raw = await _api.postRawBytes<Map<String, dynamic>>(
      '/databases/$connectionId/backups/import',
      bytes,
      contentType: 'application/gzip',
      onSendProgress: onSendProgress,
    );
    return DatabaseBackupImportResult.fromJson(raw);
  }

  Future<DatabaseJobSnapshot?> restore(
    int backupId,
    DatabaseRestoreInput input,
  ) async {
    final raw = await _api.post<Map<String, dynamic>>(
      '/databases/backups/$backupId/restore',
      data: input.toJson(),
      timeout: _reachTimeout,
    );
    final snap = DatabaseJobSnapshot.tryFromJson(raw);
    if (snap != null) _applyJobSnapshot(snap);
    return snap;
  }
}

final databasesProvider = NotifierProvider<DatabasesNotifier, DatabasesState>(
  DatabasesNotifier.new,
);
