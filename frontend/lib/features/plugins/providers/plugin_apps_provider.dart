import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/areas/area_contribution.dart';
import 'package:netmonitor_app/core/navigation/nav_models.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/core/utils/mdi_icons.dart';
import 'package:netmonitor_app/features/plugins/data/plugins_repository.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/providers/plugins_provider.dart';
import 'package:netmonitor_app/features/plugins/utils/fleet_items_logic.dart';

const int _batchesLimit = 15;
const Duration pluginFleetStaleThreshold = Duration(minutes: 10);

/// Relógio injetável para testes determinísticos da janela de leitura
/// automática e da coalescência de mutações locais com SSE.
final pluginAppsClockProvider = Provider<DateTime Function()>(
  (_) => DateTime.now,
);

class _LaunchedBatch {
  _LaunchedBatch({
    required this.pluginId,
    required this.action,
    required this.params,
    this.deviceParams,
    required this.devices,
  });

  final int pluginId;
  final String action;
  final Map<String, dynamic> params;
  final Map<int, Map<String, dynamic>>? deviceParams;
  final Set<int> devices;
}

@immutable
class PluginAppsState {
  const PluginAppsState({
    this.apps = const <PluginApp>[],
    this.fleets = const <int, FleetView>{},
    this.fleetErrors = const <int, String>{},
    this.loadingFleets = const <int>{},
    this.lastSteps = const <int, TranscriptEntry>{},
    this.loading = false,
    this.identifying = false,
    this.error,
  });

  final List<PluginApp> apps;
  final Map<int, FleetView> fleets;
  final Map<int, String> fleetErrors;
  final Set<int> loadingFleets;
  final Map<int, TranscriptEntry> lastSteps;
  final bool loading;
  final bool identifying;
  final String? error;

  String? fleetError(int pluginId) => fleetErrors[pluginId];

  bool isFleetLoading(int pluginId) => loadingFleets.contains(pluginId);

  bool hasRunningBatch(int pluginId, String action) {
    final fleet = fleets[pluginId];
    if (fleet == null) return false;
    return fleet.batches.any(
      (batch) =>
          batch.action == action &&
          (batch.finishedAt == null || batch.isRunning),
    );
  }

  PluginBatchView? latestBatch(int pluginId, String action) {
    final fleet = fleets[pluginId];
    if (fleet == null) return null;
    for (final batch in fleet.batches) {
      if (batch.action == action && batch.finishedAt != null) return batch;
    }
    return null;
  }

  PluginBatchView? batchById(int pluginId, int? batchId) {
    if (batchId == null) return null;
    final fleet = fleets[pluginId];
    if (fleet == null) return null;
    for (final batch in fleet.batches) {
      if (batch.id == batchId) return batch;
    }
    return null;
  }

  PluginAppsState copyWith({
    List<PluginApp>? apps,
    Map<int, FleetView>? fleets,
    Map<int, String>? fleetErrors,
    Set<int>? loadingFleets,
    Map<int, TranscriptEntry>? lastSteps,
    bool? loading,
    bool? identifying,
    String? error,
    bool clearError = false,
  }) {
    return PluginAppsState(
      apps: apps ?? this.apps,
      fleets: fleets ?? this.fleets,
      fleetErrors: fleetErrors ?? this.fleetErrors,
      loadingFleets: loadingFleets ?? this.loadingFleets,
      lastSteps: lastSteps ?? this.lastSteps,
      loading: loading ?? this.loading,
      identifying: identifying ?? this.identifying,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

/// Store de Aplicativos de Frota (`stores/pluginApps.ts`) — sincroniza automaticamente
/// `pluginAppsNavProvider` para que o grupo "Aplicativos" apareça no menu lateral.
class PluginAppsNotifier extends Notifier<PluginAppsState> {
  /// Cache estritamente efêmero em memória dos parâmetros lançados nesta aba.
  final Map<int, _LaunchedBatch> _launched = <int, _LaunchedBatch>{};

  /// Último disparo de leitura automática por plugin nesta sessão
  /// (mantido no notifier para sobreviver a trocas de aba do `TabBarView`
  /// e expirar após `pluginFleetStaleThreshold`).
  final Map<int, DateTime> _autoReadTriggeredAt = <int, DateTime>{};

  /// Lotes de escrita cujo fim já pediu a releitura do estado (um lote
  /// reenviado pelo SSE não relê de novo).
  final Set<int> _rereadAfter = <int>{};

  /// A recarga mais recente de cada frota: uma resposta de recarga mais antiga
  /// que chegue depois não sobrescreve a mais nova.
  // sessão: só cresce.
  final Map<int, int> _fleetGeneration = <int, int>{};

  /// Últimos lotes terminados que o SSE entregou, mesmo com a frota ainda
  /// carregando: a resposta pedida antes do fim não os devolve a "rodando".
  final Map<int, PluginBatchView> _finishedBatches = <int, PluginBatchView>{};

  @override
  PluginAppsState build() {
    _launched.clear();
    _autoReadTriggeredAt.clear();
    _rereadAfter.clear();
    _finishedBatches.clear();
    return const PluginAppsState();
  }

  PluginsRepository get _repo => ref.read(pluginsRepositoryProvider);

  DateTime _now() => ref.read(pluginAppsClockProvider)();

  bool hasAutoReadTriggered(int pluginId, {DateTime? now}) {
    final triggeredAt = _autoReadTriggeredAt[pluginId];
    if (triggeredAt == null) return false;
    final elapsed = (now ?? _now()).difference(triggeredAt);
    if (!elapsed.isNegative && elapsed < pluginFleetStaleThreshold) {
      return true;
    }
    _autoReadTriggeredAt.remove(pluginId);
    return false;
  }

  void markAutoReadTriggered(int pluginId, {DateTime? now}) {
    _autoReadTriggeredAt[pluginId] = now ?? _now();
  }

  void clearAutoReadTriggered(int pluginId) =>
      _autoReadTriggeredAt.remove(pluginId);

  Future<void> fetchApps() async {
    try {
      final list = await _repo.fetchApps();
      state = state.copyWith(apps: list);
      ref.read(pluginAppsNavProvider.notifier).state = list
          .map(
            (app) => NavApp(
              id: app.id,
              title: app.title,
              icon: iconFromMdiName(app.icon, fallback: Icons.apps),
            ),
          )
          .toList(growable: false);
    } on ApiException catch (err) {
      // Uma falha passageira não tira os aplicativos do menu; perder o acesso,
      // sim.
      if (!err.isForbidden && !err.isUnauthorized) return;
      state = state.copyWith(apps: const <PluginApp>[]);
      ref.read(pluginAppsNavProvider.notifier).state = const <NavApp>[];
    } catch (_) {
      // Resposta ilegível: fica o que já se sabia.
    }
  }

  /// O mais novo de um lote: terminado não volta a rodar, e o andamento não
  /// anda para trás.
  PluginBatchView _newestBatch(PluginBatchView incoming) {
    if (!incoming.isRunning) return incoming;
    final known =
        _finishedBatches[incoming.id] ??
        state.batchById(incoming.pluginId, incoming.id);
    if (known == null) return incoming;
    int settled(PluginBatchView batch) => batch.devices
        .where((d) => d.status != 'pending' && d.status != 'running')
        .length;
    return !known.isRunning || settled(known) > settled(incoming)
        ? known
        : incoming;
  }

  FleetView _withNewestBatches(int pluginId, FleetView fleet) {
    final listed = fleet.batches.map((batch) => batch.id).toSet();
    final newest = fleet.batches.fold<int>(
      0,
      (max, batch) => batch.id > max ? batch.id : max,
    );
    return fleet.copyWith(
      batches: List<PluginBatchView>.unmodifiable(
        <PluginBatchView>[
          // Começou depois de a resposta ser montada.
          for (final batch
              in state.fleets[pluginId]?.batches ?? const <PluginBatchView>[])
            if (batch.id > newest && !listed.contains(batch.id)) batch,
          for (final batch in fleet.batches) _newestBatch(batch),
        ].take(_batchesLimit),
      ),
    );
  }

  /// O SSE (re)conectou: relê, uma vez, só as frotas com lote em andamento ou
  /// recém-lançado de que ainda não se ouviu nada.
  Future<void> resyncRunning() async {
    final pending = <int>{
      for (final entry in state.fleets.entries)
        if (entry.value.batches.any((batch) => batch.isRunning)) entry.key,
      for (final entry in _launched.entries)
        if (state.fleets.containsKey(entry.value.pluginId) &&
            state.batchById(entry.value.pluginId, entry.key) == null)
          entry.value.pluginId,
    };
    await Future.wait<void>(pending.map(loadFleet));
  }

  Future<void> loadFleet(int pluginId) async {
    final generation = (_fleetGeneration[pluginId] ?? 0) + 1;
    _fleetGeneration[pluginId] = generation;
    final nextLoading = Set<int>.from(state.loadingFleets)..add(pluginId);
    final nextErrors = Map<int, String>.from(state.fleetErrors)
      ..remove(pluginId);
    state = state.copyWith(
      loading: true,
      loadingFleets: Set<int>.unmodifiable(nextLoading),
      fleetErrors: Map<int, String>.unmodifiable(nextErrors),
    );
    try {
      final fleet = await _repo.fetchFleet(pluginId);
      // Uma recarga mais nova já está a caminho: ela é que vale.
      if (!ref.mounted || _fleetGeneration[pluginId] != generation) return;
      final remainingLoading = Set<int>.from(state.loadingFleets)
        ..remove(pluginId);
      final clearedErrors = Map<int, String>.from(state.fleetErrors)
        ..remove(pluginId);
      state = state.copyWith(
        fleets: <int, FleetView>{
          ...state.fleets,
          pluginId: _withNewestBatches(pluginId, fleet),
        },
        loadingFleets: Set<int>.unmodifiable(remainingLoading),
        fleetErrors: Map<int, String>.unmodifiable(clearedErrors),
        loading: remainingLoading.isNotEmpty,
      );
    } catch (err) {
      if (!ref.mounted || _fleetGeneration[pluginId] != generation) return;
      final remainingLoading = Set<int>.from(state.loadingFleets)
        ..remove(pluginId);
      state = state.copyWith(
        loadingFleets: Set<int>.unmodifiable(remainingLoading),
        loading: remainingLoading.isNotEmpty,
        fleetErrors: Map<int, String>.unmodifiable(<int, String>{
          ...state.fleetErrors,
          pluginId: describeError(
            err,
            fallback: 'Falha ao carregar o aplicativo.',
          ),
        }),
      );
    }
  }

  /// Recarrega em paralelo todas as frotas já presentes em memória.
  Future<void> reloadLoadedFleets() async {
    final ids = state.fleets.keys.toList(growable: false);
    if (ids.isEmpty) return;
    await Future.wait<void>(ids.map(loadFleet));
  }

  /// Trata o evento SSE `plugin:apps_changed`: relê os aplicativos, a
  /// biblioteca (se aberta) e todas as frotas abertas — inclusive a que já
  /// estava carregando, cuja resposta pode ser de antes da mudança. A aba que
  /// fez a mudança relê de novo o que acabou de ler: algumas leituras a mais
  /// em troca de nunca perder a mudança de outro administrador.
  Future<void> handleAppsChangedEvent() async {
    await Future.wait<void>(<Future<void>>[
      fetchApps(),
      ref.read(pluginsProvider.notifier).refreshLibraryIfLoaded(),
      for (final pluginId in state.fleets.keys.toList(growable: false))
        loadFleet(pluginId),
    ]);
  }

  Future<Map<String, dynamic>> saveFleetSettings(
    int pluginId,
    Map<String, dynamic> value,
  ) async {
    final saved = await _repo.saveFleetSettings(pluginId, value);
    final fleet = state.fleets[pluginId];
    if (fleet != null) {
      state = state.copyWith(
        fleets: <int, FleetView>{
          ...state.fleets,
          pluginId: fleet.copyWith(settings: saved),
        },
      );
    }
    return saved;
  }

  Future<Map<String, dynamic>> saveMemberSettings(
    int pluginId,
    int deviceId,
    Map<String, dynamic> value,
  ) async {
    final saved = await _repo.saveDeviceSettings(deviceId, pluginId, value);
    final fleet = state.fleets[pluginId];
    if (fleet != null) {
      final updated = fleet.members
          .map((m) => m.deviceId == deviceId ? m.copyWith(settings: saved) : m)
          .toList(growable: false);
      state = state.copyWith(
        fleets: <int, FleetView>{
          ...state.fleets,
          pluginId: fleet.copyWith(members: updated),
        },
      );
    }
    return saved;
  }

  Future<void> addMember(int pluginId, int deviceId) async {
    await ref.read(pluginsProvider.notifier).installPlugin(deviceId, pluginId);
    await loadFleet(pluginId);
  }

  Future<void> removeMember(int pluginId, int deviceId) async {
    await ref
        .read(pluginsProvider.notifier)
        .uninstallPlugin(deviceId, pluginId);
    await loadFleet(pluginId);
  }

  Future<int> runAction({
    required int pluginId,
    required String action,
    required List<int> deviceIds,
    required bool confirmWrite,
    Map<String, dynamic> params = const <String, dynamic>{},
    Map<int, Map<String, dynamic>>? deviceParams,
  }) async {
    final batchId = await _repo.runFleetAction(
      pluginId: pluginId,
      action: action,
      deviceIds: deviceIds,
      confirmWrite: confirmWrite,
      params: params,
      deviceParams: deviceParams,
    );
    _launched[batchId] = _LaunchedBatch(
      pluginId: pluginId,
      action: action,
      params: params,
      deviceParams: deviceParams,
      devices: deviceIds.toSet(),
    );
    return batchId;
  }

  bool canRerun(int batchId, int deviceId) =>
      _launched[batchId]?.devices.contains(deviceId) ?? false;

  Future<int?> rerunDevice(
    int batchId,
    int deviceId, {
    required bool confirmWrite,
  }) async {
    final kept = _launched[batchId];
    if (kept == null || !kept.devices.contains(deviceId)) return null;
    final own = kept.deviceParams?[deviceId];
    final nextId = await runAction(
      pluginId: kept.pluginId,
      action: kept.action,
      deviceIds: <int>[deviceId],
      confirmWrite: confirmWrite,
      params: kept.params,
      deviceParams: own != null
          ? <int, Map<String, dynamic>>{deviceId: own}
          : null,
    );
    kept.devices.remove(deviceId);
    if (kept.devices.isEmpty) _launched.remove(batchId);
    return nextId;
  }

  int? _oldestBatchId(List<PluginBatchView> batches) {
    if (batches.isEmpty) return null;
    var oldest = batches.first.id;
    for (var i = 1; i < batches.length; i++) {
      if (batches[i].id < oldest) oldest = batches[i].id;
    }
    return oldest;
  }

  void forgetLaunched(int pluginId) {
    final fleet = state.fleets[pluginId];
    if (fleet == null) return;
    final oldestBatchId = _oldestBatchId(fleet.batches);
    _launched.removeWhere((batchId, value) {
      if (value.pluginId != pluginId) return false;
      final batch = state.batchById(pluginId, batchId);
      if (batch != null) {
        return !batch.isRunning && batch.finishedAt != null;
      }
      return oldestBatchId != null && batchId < oldestBatchId;
    });
  }

  Future<FleetView> identify(
    int pluginId, {
    List<int> deviceIds = const <int>[],
  }) async {
    state = state.copyWith(identifying: true, clearError: true);
    try {
      final view = await _repo.identifyFleet(pluginId, deviceIds);
      state = state.copyWith(
        fleets: <int, FleetView>{
          ...state.fleets,
          pluginId: _withNewestBatches(pluginId, view),
        },
        identifying: false,
      );
      return view;
    } catch (err) {
      state = state.copyWith(
        identifying: false,
        error: describeError(
          err,
          fallback: 'Falha ao identificar equipamentos.',
        ),
      );
      rethrow;
    }
  }

  Future<void> cancelBatch(int batchId) => _repo.cancelBatch(batchId);

  Future<void> applyPatch(PluginBatchView batch) async {
    final updated = await _repo.applyBatchPatch(batch.id);
    _upsertBatch(updated);
    await loadFleet(batch.pluginId);
  }

  // --- Handlers SSE (`plugin:batch_updated`, `plugin:run_output`, `plugin:run_step`, `plugin:apps_changed`) ---

  void _upsertBatch(PluginBatchView incoming) {
    final batch = _newestBatch(incoming);
    if (!batch.isRunning) {
      _finishedBatches[batch.id] = batch;
      while (_finishedBatches.length > _batchesLimit) {
        _finishedBatches.remove(_finishedBatches.keys.first);
      }
    }
    final fleet = state.fleets[batch.pluginId];
    if (fleet == null) return;
    final statusAction = fleet.plugin.fleet?.statusAction;
    if (statusAction != null &&
        statusAction.isNotEmpty &&
        batch.action == statusAction &&
        batch.finishedAt != null) {
      _autoReadTriggeredAt.remove(batch.pluginId);
    }
    final batches = List<PluginBatchView>.from(fleet.batches);
    final idx = batches.indexWhere((b) => b.id == batch.id);
    // Só a aba que lançou a escrita relê: o fim do lote chega a todas as
    // abas, e cada uma releria os equipamentos.
    final justFinished =
        batch.finishedAt != null && _launched.containsKey(batch.id);
    if (idx >= 0) {
      batches[idx] = batch;
    } else {
      batches.insert(0, batch);
    }
    final capped = batches.length > _batchesLimit
        ? batches.sublist(0, _batchesLimit)
        : batches;
    if (batches.length > _batchesLimit) {
      for (final dropped in batches.sublist(_batchesLimit)) {
        _launched.remove(dropped.id);
      }
    }
    if (capped.length >= _batchesLimit) {
      final oldestKeptId = _oldestBatchId(capped);
      if (oldestKeptId != null) {
        _launched.removeWhere(
          (batchId, value) =>
              value.pluginId == batch.pluginId && batchId < oldestKeptId,
        );
      }
    }
    if (justFinished &&
        _changesDevices(fleet, batch) &&
        _rereadAfter.add(batch.id)) {
      _rereadStatus(fleet);
    }
    state = state.copyWith(
      fleets: <int, FleetView>{
        ...state.fleets,
        batch.pluginId: fleet.copyWith(
          batches: List<PluginBatchView>.unmodifiable(capped),
        ),
      },
    );
  }

  /// Um lote que escreve nos equipamentos (editar, desativar, aplicar o plano
  /// de canais) terminou: o que a tela mostra vem da leitura de estado, então
  /// ela é refeita — senão a rede renomeada continuaria com o nome antigo.
  bool _changesDevices(FleetView fleet, PluginBatchView batch) {
    if (batch.action == fleet.plugin.fleet?.statusAction) return false;
    final action = fleetActionOf(fleet.plugin, batch.action);
    return deviceActionOf(fleet.plugin, action)?.isWrite ?? false;
  }

  /// Nos testes, o lançamento de um lote sem passar pelo repositório.
  @visibleForTesting
  void debugMarkLaunched(int batchId, int pluginId, String action) {
    _launched[batchId] = _LaunchedBatch(
      pluginId: pluginId,
      action: action,
      params: const <String, dynamic>{},
      devices: <int>{},
    );
  }

  void _rereadStatus(FleetView fleet) {
    final statusAction = fleet.plugin.fleet?.statusAction;
    final ready = fleet.members
        .where((member) => member.credentialsReady)
        .map((member) => member.deviceId)
        .toList(growable: false);
    if (statusAction == null || statusAction.isEmpty || ready.isEmpty) return;
    runAction(
      pluginId: fleet.plugin.id,
      action: statusAction,
      deviceIds: ready,
      confirmWrite: false,
    ).catchError((Object _) => 0);
  }

  void applyBatchUpdated(Map<String, dynamic> data) {
    final raw = data['batch'];
    if (raw is! Map) return;
    _upsertBatch(PluginBatchView.fromJson(asJsonMap(raw)));
  }

  void applyRunStep(Map<String, dynamic> data) {
    final runId = parseIntOrNull(data['runId']);
    final rawEntry = data['entry'];
    if (runId == null || rawEntry is! Map) return;
    final entry = TranscriptEntry.fromJson(asJsonMap(rawEntry));
    state = state.copyWith(
      lastSteps: <int, TranscriptEntry>{...state.lastSteps, runId: entry},
    );
  }
}

final pluginAppsProvider =
    NotifierProvider<PluginAppsNotifier, PluginAppsState>(
      PluginAppsNotifier.new,
    );
