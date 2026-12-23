import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/servers/models/docker_models.dart';
import 'package:netmonitor_app/features/servers/models/project_prune_models.dart';
import 'package:netmonitor_app/features/servers/utils/collection_helpers.dart';
import 'package:netmonitor_app/features/servers/utils/docker_presentation.dart';
import 'package:netmonitor_app/core/realtime/stream_resync.dart';

const int _historyLimit = 60;
const int _operationLinesLimit = 50;
const int _operationsKept = 20;
const int _logLinesKept = 2000;

/// Iniciar, parar, reiniciar, remover e limpar: o `stop` espera o tempo de parada do
/// container (10 s por padrão, mais se o compose pedir) e a volta pelo
/// agente. Com os 15 s padrão, a ação acontecia e a tela dizia "falha".
const Duration dockerLifecycleTimeout = Duration(minutes: 4);

/// Consultas e ações curtas: a central espera o agente por até 25 s. Com os
/// 15 s padrão, a tela desistia antes da resposta (ou do motivo da falha).
const Duration dockerQueryTimeout = Duration(seconds: 30);

/// Limpeza do resíduo (ADR 032): a prévia mede a pasta inteira no servidor
/// (a central espera 12 min) e a remoção pode apagar milhares de arquivos (35
/// min). A primeira ainda entrega a imagem auxiliar ao host.
const Duration dockerPrunePlanTimeout = Duration(minutes: 15);
const Duration dockerPruneTimeout = Duration(minutes: 40);

/// O que a operação diz depois de uma queda do SSE: o fim dela pode ter
/// passado nesse meio, e não é reenviado.
const String dockerOperationLostMessage =
    'A conexão com a central caiu no meio desta operação. Se ela ainda estiver '
    'rodando, o andamento volta aqui; se não, confira o estado na tela.';

/// O que o acompanhamento de log diz depois de uma queda do SSE.
const String dockerLogStreamLostMessage =
    'a conexão com a central caiu. Toque em "Ao vivo" para retomar';

@immutable
class DockerHostState {
  const DockerHostState({
    this.status,
    this.containers = const <DockerContainerSummary>[],
    this.volumes = const <DockerVolumeSummary>[],
    this.networks = const <DockerNetworkSummary>[],
    this.images = const <DockerImageSummary>[],
    this.inventoryLoaded = false,
    this.metrics,
    this.aggregateHistory = const <DockerAggregateSample>[],
    this.lastUpdatedAt,
  });

  final DockerStatusResponse? status;
  final List<DockerContainerSummary> containers;
  final List<DockerVolumeSummary> volumes;
  final List<DockerNetworkSummary> networks;
  final List<DockerImageSummary> images;

  /// Volumes, redes e imagens já chegaram uma vez: vazio é vazio mesmo, e não
  /// "ainda não veio".
  final bool inventoryLoaded;
  final DockerMetricsResponse? metrics;
  final List<DockerAggregateSample> aggregateHistory;
  final String? lastUpdatedAt;

  bool get available => status?.available == true;
  int get runningContainers =>
      containers.where((c) => c.state == 'running').length;
  int get stoppedContainers => containers.length - runningContainers;

  DockerContainerMetrics? metricFor(String containerId) {
    final list = metrics?.containers;
    if (list == null) return null;
    for (final m in list) {
      if (m.containerId == containerId) return m;
    }
    return null;
  }

  DockerHostState copyWith({
    DockerStatusResponse? status,
    List<DockerContainerSummary>? containers,
    List<DockerVolumeSummary>? volumes,
    List<DockerNetworkSummary>? networks,
    List<DockerImageSummary>? images,
    bool? inventoryLoaded,
    DockerMetricsResponse? metrics,
    bool clearMetrics = false,
    List<DockerAggregateSample>? aggregateHistory,
    String? lastUpdatedAt,
  }) {
    return DockerHostState(
      status: status ?? this.status,
      containers: containers ?? this.containers,
      volumes: volumes ?? this.volumes,
      networks: networks ?? this.networks,
      images: images ?? this.images,
      inventoryLoaded: inventoryLoaded ?? this.inventoryLoaded,
      metrics: clearMetrics ? null : (metrics ?? this.metrics),
      aggregateHistory: aggregateHistory ?? this.aggregateHistory,
      lastUpdatedAt: lastUpdatedAt ?? this.lastUpdatedAt,
    );
  }
}

@immutable
class DockerState {
  const DockerState({
    this.hosts = const <DockerHostView>[],
    this.hostsLoaded = false,
    this.hostStates = const <String, DockerHostState>{},
    this.selectedHostKey = '',
    this.operations = const <DockerOperationState>[],
    this.logStreams = const <String, DockerLogStreamState>{},
    this.loading = false,
    this.actionLoading = false,
    this.error,
    this.actionError,
  });

  final List<DockerHostView> hosts;
  final bool hostsLoaded;
  final Map<String, DockerHostState> hostStates;
  final String selectedHostKey;
  final List<DockerOperationState> operations;
  final Map<String, DockerLogStreamState> logStreams;
  final bool loading;
  final bool actionLoading;

  /// Falha ao carregar os dados: o próximo snapshot do SSE a resolve.
  final String? error;

  /// Falha da última ação pedida: só outra ação (ou a troca de host) a limpa.
  final String? actionError;

  DockerHostView? get localHost {
    for (final host in hosts) {
      if (host.kind == 'local') return host;
    }
    return null;
  }

  String get defaultHostKey =>
      localHost?.key ?? (hosts.isNotEmpty ? hosts.first.key : '');

  DockerHostView? get selectedHost {
    for (final host in hosts) {
      if (host.key == selectedHostKey) return host;
    }
    return null;
  }

  DockerHostState get current =>
      hostStates[selectedHostKey] ?? const DockerHostState();

  DockerHostState get localView {
    final local = localHost;
    return local != null
        ? (hostStates[local.key] ?? const DockerHostState())
        : const DockerHostState();
  }

  bool get available => current.available;
  int get runningContainers => current.runningContainers;
  int get stoppedContainers => current.stoppedContainers;

  /// A política (`AGENT_ALLOW`) do servidor selecionado permite a operação.
  /// Só descreve o que o agente aceita; para mostrar uma ação use [can].
  bool allows(String permission) =>
      selectedHost?.policy.contains(permission) ?? false;

  /// Fonte única de "posso fazer isto agora": servidor conectado **e**
  /// permissão na política. Desconectado, a tela continua mostrando o último
  /// estado, mas nenhuma ação que dependa do agente.
  bool can(String permission) =>
      (selectedHost?.online ?? false) && allows(permission);

  /// Query `?host=agent-<id>` omitindo o host padrão (o desta central).
  String get hostQuerySuffix {
    if (selectedHostKey.isEmpty || selectedHostKey == defaultHostKey) return '';
    return '?host=${Uri.encodeQueryComponent(selectedHostKey)}';
  }

  List<DockerOperationState> get selectedHostOperations => operations
      .where((op) => op.hostKey == selectedHostKey)
      .toList(growable: false);

  DockerState copyWith({
    List<DockerHostView>? hosts,
    bool? hostsLoaded,
    Map<String, DockerHostState>? hostStates,
    String? selectedHostKey,
    List<DockerOperationState>? operations,
    Map<String, DockerLogStreamState>? logStreams,
    bool? loading,
    bool? actionLoading,
    String? error,
    bool clearError = false,
    String? actionError,
    bool clearActionError = false,
  }) {
    return DockerState(
      hosts: hosts ?? this.hosts,
      hostsLoaded: hostsLoaded ?? this.hostsLoaded,
      hostStates: hostStates ?? this.hostStates,
      selectedHostKey: selectedHostKey ?? this.selectedHostKey,
      operations: operations ?? this.operations,
      logStreams: logStreams ?? this.logStreams,
      loading: loading ?? this.loading,
      actionLoading: actionLoading ?? this.actionLoading,
      error: clearError ? null : (error ?? this.error),
      actionError: clearActionError ? null : (actionError ?? this.actionError),
    );
  }
}

/// Serviço REST dos 33 endpoints Docker por `HostKey = agent-<id>` (ADR 014).
/// Encapsulado por `DockerNotifier` (nunca chamado diretamente pelas páginas/sheets).
class DockerHostApi {
  const DockerHostApi(this._api, this.hostKey);

  final ApiClient _api;
  final String hostKey;

  String get _base => '/docker/hosts/${Uri.encodeComponent(hostKey)}';

  /// Consulta ao agente, com o prazo que a central dá a ele.
  Future<Map<String, dynamic>> _get(String path) =>
      _api.get<Map<String, dynamic>>(path, timeout: dockerQueryTimeout);

  Future<DockerStatusResponse> status() async {
    final raw = await _get('$_base/status');
    return DockerStatusResponse.fromJson(raw);
  }

  Future<DockerMetricsResponse> metrics() async {
    final raw = await _get('$_base/metrics');
    return DockerMetricsResponse.fromJson(raw);
  }

  Future<List<DockerContainerSummary>> containers() async {
    final raw = await _get('$_base/containers');
    return List<DockerContainerSummary>.unmodifiable(
      asJsonList(raw['data'], DockerContainerSummary.fromJson),
    );
  }

  Future<DockerContainerDetail> containerDetail(String id) async {
    final raw = await _get('$_base/containers/${Uri.encodeComponent(id)}');
    return DockerContainerDetail.fromJson(raw);
  }

  Future<List<DockerLogEntry>> containerLogs(
    String id, {
    String tail = '100',
    bool timestamps = true,
  }) async {
    final raw = await _api.get<List<dynamic>>(
      '$_base/containers/${Uri.encodeComponent(id)}/logs',
      queryParameters: <String, dynamic>{
        'tail': tail,
        'timestamps': timestamps,
      },
      timeout: dockerQueryTimeout,
    );
    return List<DockerLogEntry>.unmodifiable(
      asJsonList(raw, DockerLogEntry.fromJson),
    );
  }

  Future<String> followLogs(String id, {String tail = '100'}) async {
    final raw = await _api.post<Map<String, dynamic>>(
      '$_base/containers/${Uri.encodeComponent(id)}/logs/follow',
      data: <String, dynamic>{'tail': tail},
    );
    return (raw['streamId'] as String?) ?? '';
  }

  Future<void> clearLogs(String id) async {
    await _api.delete<dynamic>(
      '$_base/containers/${Uri.encodeComponent(id)}/logs',
      timeout: dockerLifecycleTimeout,
    );
  }

  Future<void> startContainer(String id) async {
    await _api.post<dynamic>(
      '$_base/containers/${Uri.encodeComponent(id)}/start',
      timeout: dockerLifecycleTimeout,
    );
  }

  Future<void> stopContainer(String id) async {
    await _api.post<dynamic>(
      '$_base/containers/${Uri.encodeComponent(id)}/stop',
      timeout: dockerLifecycleTimeout,
    );
  }

  Future<void> restartContainer(String id) async {
    await _api.post<dynamic>(
      '$_base/containers/${Uri.encodeComponent(id)}/restart',
      timeout: dockerLifecycleTimeout,
    );
  }

  Future<void> updateContainer(String id) async {
    await _api.post<dynamic>(
      '$_base/containers/${Uri.encodeComponent(id)}/update',
    );
  }

  Future<void> removeContainer(String id, {bool force = false}) async {
    await _api.delete<dynamic>(
      '$_base/containers/${Uri.encodeComponent(id)}',
      queryParameters: <String, dynamic>{'force': force},
      timeout: dockerLifecycleTimeout,
    );
  }

  Future<List<DockerVolumeSummary>> volumes() async {
    final raw = await _get('$_base/volumes');
    return List<DockerVolumeSummary>.unmodifiable(
      asJsonList(raw['data'], DockerVolumeSummary.fromJson),
    );
  }

  Future<DockerVolumeDetail> volumeDetail(String name) async {
    final raw = await _get('$_base/volumes/${Uri.encodeComponent(name)}');
    return DockerVolumeDetail.fromJson(raw);
  }

  Future<void> removeVolume(String name, {bool force = false}) async {
    await _api.delete<dynamic>(
      '$_base/volumes/${Uri.encodeComponent(name)}',
      queryParameters: <String, dynamic>{'force': force},
      timeout: dockerLifecycleTimeout,
    );
  }

  Future<DownloadResult> exportVolume(String name) {
    return _api.downloadBytes(
      '$_base/volumes/${Uri.encodeComponent(name)}/export',
    );
  }

  Future<List<DockerNetworkSummary>> networks() async {
    final raw = await _get('$_base/networks');
    return List<DockerNetworkSummary>.unmodifiable(
      asJsonList(raw['data'], DockerNetworkSummary.fromJson),
    );
  }

  Future<DockerNetworkDetail> networkDetail(String id) async {
    final raw = await _get('$_base/networks/${Uri.encodeComponent(id)}');
    return DockerNetworkDetail.fromJson(raw);
  }

  Future<void> createNetwork(String name, {String driver = 'bridge'}) async {
    await _api.post<dynamic>(
      '$_base/networks',
      data: <String, dynamic>{'name': name, 'driver': driver},
      timeout: dockerQueryTimeout,
    );
  }

  Future<void> connectNetwork(String networkId, String containerId) async {
    await _api.post<dynamic>(
      '$_base/networks/${Uri.encodeComponent(networkId)}/connect',
      data: <String, dynamic>{'containerId': containerId},
      timeout: dockerQueryTimeout,
    );
  }

  Future<void> disconnectNetwork(
    String networkId,
    String containerId, {
    bool force = false,
  }) async {
    await _api.post<dynamic>(
      '$_base/networks/${Uri.encodeComponent(networkId)}/disconnect',
      data: <String, dynamic>{'containerId': containerId, 'force': force},
      timeout: dockerQueryTimeout,
    );
  }

  Future<void> removeNetwork(String id) async {
    await _api.delete<dynamic>(
      '$_base/networks/${Uri.encodeComponent(id)}',
      timeout: dockerQueryTimeout,
    );
  }

  Future<List<DockerImageSummary>> images() async {
    final raw = await _get('$_base/images');
    return List<DockerImageSummary>.unmodifiable(
      asJsonList(raw['data'], DockerImageSummary.fromJson),
    );
  }

  Future<DockerImageDetail> imageDetail(String id) async {
    final raw = await _get('$_base/images/${Uri.encodeComponent(id)}');
    return DockerImageDetail.fromJson(raw);
  }

  Future<void> removeImage(String id, {bool force = false}) async {
    await _api.delete<dynamic>(
      '$_base/images/${Uri.encodeComponent(id)}',
      queryParameters: <String, dynamic>{'force': force},
      timeout: dockerLifecycleTimeout,
    );
  }

  Future<DockerPruneResponse> pruneImages() async {
    final raw = await _api.post<Map<String, dynamic>>(
      '$_base/images/prune',
      timeout: dockerLifecycleTimeout,
    );
    return DockerPruneResponse.fromJson(raw);
  }

  Future<void> pullImage(String image) async {
    await _api.post<dynamic>(
      '$_base/images/pull',
      data: <String, dynamic>{'image': image},
    );
  }

  Future<void> composeAction(
    String project,
    String action, {
    String? service,
  }) async {
    await _api.post<dynamic>(
      '$_base/compose/${Uri.encodeComponent(project)}',
      data: <String, dynamic>{'action': action, 'service': service},
    );
  }

  /// A prévia da limpeza do resíduo de [project] (ADR 032).
  Future<ProjectPrunePlan> projectPrunePlan(String project) async {
    final raw = await _api.post<Map<String, dynamic>>(
      '$_base/compose/${Uri.encodeComponent(project)}/prune/plan',
      timeout: dockerPrunePlanTimeout,
    );
    return ProjectPrunePlan.fromJson(asJsonMap(raw));
  }

  /// Remove o resíduo da prévia aprovada ([token]), com o nome digitado.
  Future<ProjectPruneOutcome> projectPrune(
    String project, {
    required String token,
    required String confirm,
  }) async {
    final raw = await _api.post<Map<String, dynamic>>(
      '$_base/compose/${Uri.encodeComponent(project)}/prune',
      data: <String, dynamic>{'token': token, 'confirm': confirm},
      timeout: dockerPruneTimeout,
    );
    return ProjectPruneOutcome.fromJson(asJsonMap(raw));
  }

  Future<HostHistoryResponse> hostHistory(String range) async {
    final raw = await _api.get<Map<String, dynamic>>(
      '$_base/history',
      queryParameters: <String, dynamic>{'range': range},
    );
    return HostHistoryResponse.fromJson(raw);
  }

  Future<ContainerHistoryResponse> containerHistory(
    String containerName,
    String range,
  ) async {
    final raw = await _api.get<Map<String, dynamic>>(
      '$_base/history/containers/${Uri.encodeComponent(containerName)}',
      queryParameters: <String, dynamic>{'range': range},
    );
    return ContainerHistoryResponse.fromJson(raw);
  }
}

/// Estado global da área Docker — 100% dirigido por SSE (`docker:*` + `probe:status`), ZERO polling!
class DockerNotifier extends Notifier<DockerState> {
  @override
  DockerState build() {
    _startingLogStreams = 0;
    _earlyLogEvents.clear();
    onSseReconnected(ref, _onSseReconnected);
    return const DockerState();
  }

  /// O fim de uma operação ou de um acompanhamento de log e a troca de estado
  /// de um agente não são reenviados: sem isto, ficariam "em andamento" para
  /// sempre.
  void _onSseReconnected() {
    final following = state.logStreams.values
        .where((stream) => stream.ended == null)
        .toList(growable: false);
    state = state.copyWith(
      operations: List<DockerOperationState>.unmodifiable(
        state.operations.map(
          (op) => op.isRunning
              ? op.copyWith(
                  state: dockerOperationUnknown,
                  message: dockerOperationLostMessage,
                )
              : op,
        ),
      ),
      logStreams: Map<String, DockerLogStreamState>.unmodifiable(
        <String, DockerLogStreamState>{
          ...state.logStreams,
          for (final stream in following)
            stream.streamId: stream.copyWith(ended: dockerLogStreamLostMessage),
        },
      ),
    );
    for (final stream in following) {
      unawaited(_releaseLogStream(stream.streamId));
    }
    if (state.hostsLoaded) unawaited(fetchHosts());
  }

  ApiClient get _apiClient => ref.read(apiClientProvider);

  /// Ponto de extensão protegido para testes (ex.: `_FakeVisualDockerHostApi`).
  /// As telas e modais invocam exclusivamente os métodos de domínio deste Notifier.
  @protected
  @visibleForTesting
  DockerHostApi apiFor([String? hostKey]) =>
      DockerHostApi(_apiClient, hostKey ?? state.selectedHostKey);

  DockerHostState _appendAggregate(
    DockerHostState hostState,
    DockerMetricsResponse metrics,
  ) {
    if (!metrics.dockerAvailable) return hostState;
    if (hostState.aggregateHistory.isNotEmpty &&
        hostState.aggregateHistory.last.recordedAt == metrics.collectedAt) {
      return hostState.copyWith(metrics: metrics);
    }

    var cpuTotal = 0.0;
    var memTotalUsage = 0;
    var rxTotal = 0;
    var txTotal = 0;
    final cpuByContainer = <String, double>{};
    final memByContainer = <String, int>{};
    final rxByContainer = <String, int>{};
    final txByContainer = <String, int>{};
    final names = <String, String>{};

    for (final c in metrics.containers) {
      cpuTotal += c.cpu.usagePercent;
      memTotalUsage += c.memory.usageBytes;
      rxTotal += c.network.receivedBytes;
      txTotal += c.network.transmittedBytes;
      cpuByContainer[c.containerId] = c.cpu.usagePercent;
      memByContainer[c.containerId] = c.memory.usageBytes;
      rxByContainer[c.containerId] = c.network.receivedBytes;
      txByContainer[c.containerId] = c.network.transmittedBytes;
      names[c.containerId] = c.containerName;
    }

    final engineMem = math.max(hostState.status?.memoryTotalBytes ?? 0, 0);
    final memPct = engineMem > 0
        ? math.min(100.0, (memTotalUsage / engineMem) * 100.0)
        : 0.0;

    final sample = DockerAggregateSample(
      recordedAt: metrics.collectedAt,
      cpuPercent: cpuTotal,
      memoryPercent: memPct,
      memoryUsageBytes: memTotalUsage,
      networkReceivedBytes: rxTotal,
      networkTransmittedBytes: txTotal,
      cpuByContainer: Map<String, double>.unmodifiable(cpuByContainer),
      memoryByContainer: Map<String, int>.unmodifiable(memByContainer),
      containerNames: Map<String, String>.unmodifiable(names),
      networkRxByContainer: Map<String, int>.unmodifiable(rxByContainer),
      networkTxByContainer: Map<String, int>.unmodifiable(txByContainer),
    );

    return hostState.copyWith(
      metrics: metrics,
      aggregateHistory: appendBounded<DockerAggregateSample>(
        hostState.aggregateHistory,
        <DockerAggregateSample>[sample],
        _historyLimit,
      ),
      lastUpdatedAt: metrics.collectedAt,
    );
  }

  void _updateHostState(
    String hostKey,
    DockerHostState Function(DockerHostState) updater,
  ) {
    final current = state.hostStates[hostKey] ?? const DockerHostState();
    final updated = updater(current);
    state = state.copyWith(
      hostStates: Map<String, DockerHostState>.unmodifiable(
        <String, DockerHostState>{...state.hostStates, hostKey: updated},
      ),
    );
  }

  Future<void> fetchHosts({String? preferredHostKey}) async {
    try {
      final raw = await _apiClient.get<List<dynamic>>('/docker/hosts');
      final list = asJsonList(raw, DockerHostView.fromJson);

      var nextSelected = preferredHostKey ?? state.selectedHostKey;
      if (nextSelected.isEmpty || !list.any((h) => h.key == nextSelected)) {
        DockerHostView? local;
        for (final h in list) {
          if (h.kind == 'local') {
            local = h;
            break;
          }
        }
        nextSelected = local?.key ?? (list.isNotEmpty ? list.first.key : '');
      }

      state = state.copyWith(
        hosts: List<DockerHostView>.unmodifiable(list),
        hostsLoaded: true,
        selectedHostKey: nextSelected,
        clearError: true,
      );
    } catch (err) {
      state = state.copyWith(
        hostsLoaded: true,
        error: describeError(err, fallback: 'Erro ao listar os hosts Docker'),
      );
    }
  }

  void selectHost(String hostKey) {
    final resolved = hostKey.isNotEmpty ? hostKey : state.defaultHostKey;
    if (resolved == state.selectedHostKey) return;
    state = state.copyWith(
      selectedHostKey: resolved,
      clearError: true,
      clearActionError: true,
    );
  }

  /// Atualização manual explícita (botão "Atualizar" na barra).
  Future<void> refreshAll() async {
    final hostKey = state.selectedHostKey;
    if (hostKey.isEmpty) return;
    state = state.copyWith(loading: true, clearError: true);
    final api = apiFor(hostKey);
    try {
      final status = await api.status();
      if (!status.available) {
        _updateHostState(hostKey, (_) => DockerHostState(status: status));
        state = state.copyWith(loading: false);
        return;
      }
      final results = await Future.wait<dynamic>(<Future<dynamic>>[
        api.containers(),
        api.volumes(),
        api.networks(),
        api.images(),
        api.metrics(),
      ]);
      _updateHostState(hostKey, (prev) {
        final withLists = prev.copyWith(
          status: status,
          containers: results[0] as List<DockerContainerSummary>,
          volumes: results[1] as List<DockerVolumeSummary>,
          networks: results[2] as List<DockerNetworkSummary>,
          images: results[3] as List<DockerImageSummary>,
          inventoryLoaded: true,
        );
        return _appendAggregate(withLists, results[4] as DockerMetricsResponse);
      });
      state = state.copyWith(loading: false);
    } catch (err) {
      state = state.copyWith(
        loading: false,
        error: describeError(
          err,
          fallback: 'Erro ao consultar a Docker Engine',
        ),
      );
    }
  }

  /// Executa uma ação. O estado novo **não** é relido por HTTP: o agente
  /// publica um snapshot pelo SSE logo depois de toda mudança. Reler aqui
  /// fazia uma ação concluída virar "falha" quando a releitura demorava.
  Future<bool> runAction(Future<void> Function() action) async {
    state = state.copyWith(actionLoading: true, clearActionError: true);
    try {
      await action();
      state = state.copyWith(actionLoading: false);
      return true;
    } catch (err) {
      state = state.copyWith(
        actionLoading: false,
        actionError: describeActionError(
          err,
          fallback: 'Operação Docker não concluída',
        ),
      );
      return false;
    }
  }

  // ── Métodos de Domínio Docker (DIP / SRP — consumidos pelas telas) ──────

  Future<bool> executeContainerAction(
    String containerId,
    DockerContainerActionKey actionKey,
  ) {
    return runAction(() async {
      final api = apiFor();
      switch (actionKey) {
        case DockerContainerActionKey.start:
          await api.startContainer(containerId);
        case DockerContainerActionKey.stop:
          await api.stopContainer(containerId);
        case DockerContainerActionKey.restart:
          await api.restartContainer(containerId);
        case DockerContainerActionKey.update:
          await api.updateContainer(containerId);
        case DockerContainerActionKey.remove:
          await api.removeContainer(containerId);
      }
    });
  }

  Future<DockerContainerDetail> fetchContainerDetail(String containerId) =>
      apiFor().containerDetail(containerId);

  Future<List<DockerLogEntry>> fetchContainerLogs(
    String containerId, {
    String tail = '100',
    bool timestamps = true,
  }) => apiFor().containerLogs(containerId, tail: tail, timestamps: timestamps);

  Future<bool> clearContainerLogs(String containerId) =>
      runAction(() => apiFor().clearLogs(containerId));

  Future<DockerVolumeDetail> fetchVolumeDetail(String volumeName) =>
      apiFor().volumeDetail(volumeName);

  Future<DownloadResult> exportVolume(String volumeName) =>
      apiFor().exportVolume(volumeName);

  Future<bool> removeVolume(String volumeName, {bool force = false}) =>
      runAction(() => apiFor().removeVolume(volumeName, force: force));

  Future<DockerNetworkDetail> fetchNetworkDetail(String networkId) =>
      apiFor().networkDetail(networkId);

  Future<bool> createNetwork(String name, {String driver = 'bridge'}) =>
      runAction(() => apiFor().createNetwork(name, driver: driver));

  Future<bool> connectNetwork(String networkId, String containerId) =>
      runAction(() => apiFor().connectNetwork(networkId, containerId));

  Future<bool> disconnectNetwork(
    String networkId,
    String containerId, {
    bool force = false,
  }) => runAction(
    () => apiFor().disconnectNetwork(networkId, containerId, force: force),
  );

  Future<bool> removeNetwork(String networkId) =>
      runAction(() => apiFor().removeNetwork(networkId));

  Future<DockerImageDetail> fetchImageDetail(String imageId) =>
      apiFor().imageDetail(imageId);

  Future<bool> pullImage(String image) =>
      runAction(() => apiFor().pullImage(image));

  Future<DockerPruneResponse> pruneImages() => apiFor().pruneImages();

  Future<bool> removeImage(String imageId, {bool force = false}) =>
      runAction(() => apiFor().removeImage(imageId, force: force));

  Future<bool> runComposeAction(
    String project,
    String action, {
    String? service,
  }) => runAction(
    () => apiFor().composeAction(project, action, service: service),
  );

  /// A prévia da limpeza do resíduo de um projeto no host selecionado.
  /// Lança o erro da API: o diálogo o mostra no lugar da prévia.
  Future<ProjectPrunePlan> fetchProjectPrunePlan(String project) =>
      apiFor().projectPrunePlan(project);

  /// Remove o resíduo da prévia aprovada. Lança o erro da API.
  Future<ProjectPruneOutcome> pruneProject(
    String project, {
    required String token,
    required String confirm,
  }) => apiFor().projectPrune(project, token: token, confirm: confirm);

  Future<HostHistoryResponse> fetchHostHistory(
    String range, {
    String? hostKey,
  }) => apiFor(hostKey).hostHistory(range);

  Future<ContainerHistoryResponse> fetchContainerHistory(
    String containerName,
    String range, {
    String? hostKey,
  }) => apiFor(hostKey).containerHistory(containerName, range);

  // ── Handlers SSE (`docker:*` e `probe:status`) ──────────────────────────

  void applyLiveSnapshot(Map<String, dynamic> data) {
    final hostKey = data['hostKey'] as String?;
    if (hostKey == null || hostKey.isEmpty) return;
    if (data['status'] is! Map) return;
    final status = DockerStatusResponse.fromJson(asJsonMap(data['status']));

    _updateHostState(hostKey, (prev) {
      if (!status.available) {
        return DockerHostState(status: status);
      }
      final containers = data['containers'] is List
          ? List<DockerContainerSummary>.unmodifiable(
              asJsonList(data['containers'], DockerContainerSummary.fromJson),
            )
          : prev.containers;
      final nextState = prev.copyWith(status: status, containers: containers);
      if (data['metrics'] is Map) {
        return _appendAggregate(
          nextState,
          DockerMetricsResponse.fromJson(asJsonMap(data['metrics'])),
        );
      }
      return nextState;
    });

    if (hostKey == state.selectedHostKey) {
      state = state.copyWith(loading: false, clearError: true);
    }
  }

  void applyInventorySnapshot(Map<String, dynamic> data) {
    final hostKey = data['hostKey'] as String?;
    if (hostKey == null || hostKey.isEmpty) return;

    _updateHostState(hostKey, (prev) {
      return prev.copyWith(
        volumes: List<DockerVolumeSummary>.unmodifiable(
          asJsonList(data['volumes'], DockerVolumeSummary.fromJson),
        ),
        networks: List<DockerNetworkSummary>.unmodifiable(
          asJsonList(data['networks'], DockerNetworkSummary.fromJson),
        ),
        images: List<DockerImageSummary>.unmodifiable(
          asJsonList(data['images'], DockerImageSummary.fromJson),
        ),
        inventoryLoaded: true,
      );
    });
    if (hostKey == state.selectedHostKey) {
      state = state.copyWith(clearError: true);
    }
  }

  void applyOperationEvent(Map<String, dynamic> data) {
    final opId = data['operationId'] as String?;
    final hostKey = data['hostKey'] as String?;
    if (opId == null || hostKey == null) return;

    final now = DateTime.now().toIso8601String();
    final line = data['line'] as String?;
    final msg = data['message'] as String?;
    final nextList = List<DockerOperationState>.from(state.operations);
    final idx = nextList.indexWhere((o) => o.operationId == opId);

    if (idx != -1) {
      final prev = nextList[idx];
      final lines = (line != null && line.isNotEmpty)
          ? appendBounded<String>(prev.lines, <String>[
              line,
            ], _operationLinesLimit)
          : prev.lines;
      nextList[idx] = DockerOperationState(
        operationId: opId,
        hostKey: hostKey,
        kind: prev.kind,
        target: prev.target,
        state: (data['state'] as String?) ?? prev.state,
        lines: lines,
        // O aviso da queda sai assim que ela dá notícia.
        message:
            msg ?? (prev.state == dockerOperationUnknown ? null : prev.message),
        updatedAt: now,
      );
    } else {
      nextList.insert(
        0,
        DockerOperationState(
          operationId: opId,
          hostKey: hostKey,
          kind: (data['kind'] as String?) ?? 'operation',
          target: (data['target'] as String?) ?? '',
          state: (data['state'] as String?) ?? 'running',
          lines: (line != null && line.isNotEmpty)
              ? <String>[line]
              : const <String>[],
          message: msg,
          updatedAt: now,
        ),
      );
      if (nextList.length > _operationsKept) {
        nextList.removeRange(_operationsKept, nextList.length);
      }
    }
    state = state.copyWith(
      operations: List<DockerOperationState>.unmodifiable(nextList),
    );
  }

  void dismissOperation(String operationId) {
    state = state.copyWith(
      operations: List<DockerOperationState>.unmodifiable(
        state.operations.where((o) => o.operationId != operationId),
      ),
    );
  }

  void applyLogStreamEvent(Map<String, dynamic> data) {
    final streamId = data['streamId'] as String?;
    if (streamId == null) return;
    final current = state.logStreams[streamId];
    if (current == null) {
      if (_startingLogStreams > 0) {
        (_earlyLogEvents[streamId] ??= <Map<String, dynamic>>[]).add(data);
      }
      return;
    }
    if (current.ended != null) return;

    final rawEntries = data['entries'];
    final entries = (rawEntries is List && rawEntries.isNotEmpty)
        ? appendBounded<DockerLogEntry>(
            current.entries,
            asJsonList(rawEntries, DockerLogEntry.fromJson),
            _logLinesKept,
          )
        : current.entries;

    final ended = data['ended'] as String? ?? current.ended;
    state = state.copyWith(
      logStreams: Map<String, DockerLogStreamState>.unmodifiable(
        <String, DockerLogStreamState>{
          ...state.logStreams,
          streamId: current.copyWith(entries: entries, ended: ended),
        },
      ),
    );
  }

  /// Acompanhamentos pedidos e ainda sem o id, e as linhas que o SSE entregou
  /// antes da resposta: são as primeiras do log.
  int _startingLogStreams = 0;
  final Map<String, List<Map<String, dynamic>>> _earlyLogEvents =
      <String, List<Map<String, dynamic>>>{};

  Future<String> startLogStream(
    String containerId, {
    String tail = '100',
  }) async {
    final hostKey = state.selectedHostKey;
    _startingLogStreams++;
    try {
      final streamId = await apiFor().followLogs(containerId, tail: tail);
      _registerLogStream(streamId, hostKey, containerId);
      _earlyLogEvents.remove(streamId)?.forEach(applyLogStreamEvent);
      return streamId;
    } finally {
      _startingLogStreams--;
      if (_startingLogStreams == 0) _earlyLogEvents.clear();
    }
  }

  void _registerLogStream(String streamId, String hostKey, String containerId) {
    state = state.copyWith(
      logStreams: Map<String, DockerLogStreamState>.unmodifiable(
        <String, DockerLogStreamState>{
          ...state.logStreams,
          streamId: DockerLogStreamState(
            streamId: streamId,
            hostKey: hostKey,
            containerId: containerId,
            entries: const <DockerLogEntry>[],
          ),
        },
      ),
    );
  }

  Future<void> stopLogStream(String streamId) async {
    // A folha de logs pode fechar junto com a sessão.
    if (!ref.mounted) return;
    final next = Map<String, DockerLogStreamState>.from(state.logStreams)
      ..remove(streamId);
    state = state.copyWith(
      logStreams: Map<String, DockerLogStreamState>.unmodifiable(next),
    );
    await _releaseLogStream(streamId);
  }

  /// Diz à central que ninguém mais acompanha este log.
  Future<void> _releaseLogStream(String streamId) async {
    try {
      await _apiClient.delete<dynamic>(
        '/docker/log-streams/${Uri.encodeComponent(streamId)}',
      );
    } catch (_) {
      // Stream pode já ter encerrado do lado do servidor.
    }
  }

  void applyAgentStatus(Map<String, dynamic> data) {
    final id = parseIntOrNull(data['id'] ?? data['probeId']);
    if (id == null) return;
    final idx = state.hosts.indexWhere((h) => h.agentId == id);
    if (idx == -1) return;
    final online = data['status'] == 'online';
    final next = List<DockerHostView>.from(state.hosts);
    next[idx] = next[idx].copyWith(online: online);
    state = state.copyWith(hosts: List<DockerHostView>.unmodifiable(next));
  }
}

final dockerProvider = NotifierProvider<DockerNotifier, DockerState>(
  DockerNotifier.new,
);
