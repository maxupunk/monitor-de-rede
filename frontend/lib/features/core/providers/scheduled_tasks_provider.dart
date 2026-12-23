import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/models/pagination.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/core/models/operations_models.dart';

@immutable
class ScheduledTasksState {
  const ScheduledTasksState({
    this.tasks = const <ScheduledTask>[],
    this.catalog = const <SchedulableTool>[],
    this.loaded = false,
    this.loading = false,
    this.catalogLoading = false,
    this.catalogError,
    this.lastEventTaskId,
    this.lastEventStatus,
    this.lastEventSeq = 0,
    this.error,
  });

  final List<ScheduledTask> tasks;
  final List<SchedulableTool> catalog;
  final bool loaded;
  final bool loading;
  final bool catalogLoading;
  final String? catalogError;
  final int? lastEventTaskId;
  final String? lastEventStatus;
  final int lastEventSeq;
  final String? error;

  SchedulableTool? toolOf(String name) {
    for (final t in catalog) {
      if (t.name == name) return t;
    }
    return null;
  }

  ScheduledTasksState copyWith({
    List<ScheduledTask>? tasks,
    List<SchedulableTool>? catalog,
    bool? loaded,
    bool? loading,
    bool? catalogLoading,
    String? catalogError,
    bool clearCatalogError = false,
    int? lastEventTaskId,
    String? lastEventStatus,
    int? lastEventSeq,
    String? error,
    bool clearError = false,
  }) {
    return ScheduledTasksState(
      tasks: tasks ?? this.tasks,
      catalog: catalog ?? this.catalog,
      loaded: loaded ?? this.loaded,
      loading: loading ?? this.loading,
      catalogLoading: catalogLoading ?? this.catalogLoading,
      catalogError: clearCatalogError
          ? null
          : (catalogError ?? this.catalogError),
      lastEventTaskId: lastEventTaskId ?? this.lastEventTaskId,
      lastEventStatus: lastEventStatus ?? this.lastEventStatus,
      lastEventSeq: lastEventSeq ?? this.lastEventSeq,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

class ScheduledTasksNotifier extends Notifier<ScheduledTasksState> {
  @override
  ScheduledTasksState build() {
    _catalogInFlight = null;
    return const ScheduledTasksState();
  }

  // sessão: só cresce.
  int _tasksRequest = 0;

  /// "Começou" e "terminou" chegam pelo SSE quase juntos, e cada um pede a
  /// lista: só vale a resposta do pedido mais novo, senão a de antes chega
  /// depois e a tarefa fica "Executando..." para sempre.
  Future<void> fetchTasks({bool quiet = false}) async {
    final request = ++_tasksRequest;
    if (!quiet) {
      state = state.copyWith(loading: true, clearError: true);
    }
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<dynamic>('/scheduled-tasks');
      if (request != _tasksRequest) return;
      state = state.copyWith(
        tasks: asJsonList<ScheduledTask>(raw, ScheduledTask.fromJson),
        loaded: true,
        loading: false,
        clearError: true,
      );
    } catch (err) {
      if (request != _tasksRequest) return;
      state = state.copyWith(loading: false, error: describeError(err));
    }
  }

  Future<void>? _catalogInFlight;

  /// O catálogo muda quando uma área é ligada ou desligada: quem abre o
  /// formulário pede com `force`. Uma leitura em curso é compartilhada.
  Future<void> fetchCatalog({bool force = false}) {
    final inFlight = _catalogInFlight;
    if (inFlight != null) return inFlight;
    if (state.catalog.isNotEmpty && !force) return Future<void>.value();
    return _catalogInFlight = _loadCatalog().whenComplete(
      () => _catalogInFlight = null,
    );
  }

  Future<void> _loadCatalog() async {
    state = state.copyWith(catalogLoading: true, clearCatalogError: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<dynamic>('/scheduled-tasks/catalog');
      state = state.copyWith(
        catalog: asJsonList<SchedulableTool>(raw, SchedulableTool.fromJson),
        catalogLoading: false,
      );
    } catch (err) {
      state = state.copyWith(
        catalogLoading: false,
        catalogError: describeError(err),
      );
    }
  }

  Future<ScheduledTaskPreview> preview({
    required String tool,
    required Map<String, dynamic> arguments,
    required String cron,
  }) async {
    final raw = await ref
        .read(apiClientProvider)
        .post<Map<String, dynamic>>(
          '/scheduled-tasks/preview',
          data: <String, dynamic>{
            'tool': tool,
            'arguments': arguments,
            'cron': cron,
          },
        );
    return ScheduledTaskPreview.fromJson(raw);
  }

  void _replace(ScheduledTask saved) {
    final idx = state.tasks.indexWhere((t) => t.id == saved.id);
    if (idx >= 0) {
      final copy = List<ScheduledTask>.from(state.tasks);
      copy[idx] = saved;
      state = state.copyWith(tasks: copy);
    } else {
      final copy = <ScheduledTask>[...state.tasks, saved]
        ..sort((a, b) => a.name.toLowerCase().compareTo(b.name.toLowerCase()));
      state = state.copyWith(tasks: copy);
    }
  }

  Future<ScheduledTask> create(Map<String, dynamic> input) async {
    final raw = await ref
        .read(apiClientProvider)
        .post<Map<String, dynamic>>('/scheduled-tasks', data: input);
    final saved = ScheduledTask.fromJson(raw);
    _replace(saved);
    return saved;
  }

  Future<ScheduledTask> update(int id, Map<String, dynamic> input) async {
    final raw = await ref
        .read(apiClientProvider)
        .put<Map<String, dynamic>>('/scheduled-tasks/$id', data: input);
    final saved = ScheduledTask.fromJson(raw);
    _replace(saved);
    return saved;
  }

  Future<ScheduledTask> setEnabled(int id, bool enabled) async {
    final raw = await ref
        .read(apiClientProvider)
        .put<Map<String, dynamic>>(
          '/scheduled-tasks/$id/enabled',
          data: <String, dynamic>{'enabled': enabled},
        );
    final saved = ScheduledTask.fromJson(raw);
    _replace(saved);
    return saved;
  }

  Future<void> remove(int id) async {
    await ref.read(apiClientProvider).delete<dynamic>('/scheduled-tasks/$id');
    state = state.copyWith(
      tasks: state.tasks.where((t) => t.id != id).toList(growable: false),
    );
  }

  Future<int?> runNow(int id) async {
    final raw = await ref
        .read(apiClientProvider)
        .post<Map<String, dynamic>>(
          '/scheduled-tasks/$id/run',
          data: const <String, dynamic>{},
        );
    return parseIntOrNull(raw['runId']);
  }

  Future<({List<ScheduledTaskRun> runs, PaginationMeta? meta})> fetchRuns(
    int taskId, {
    int page = 1,
    int limit = 25,
  }) async {
    final raw = await ref
        .read(apiClientProvider)
        .get<dynamic>(
          '/scheduled-tasks/$taskId/runs',
          queryParameters: <String, dynamic>{'page': page, 'limit': limit},
        );
    final paginated = PaginatedResult<ScheduledTaskRun>.fromDynamic(
      raw,
      ScheduledTaskRun.fromJson,
      fallbackPerPage: limit,
    );
    return (
      runs: paginated.data,
      meta: raw is Map && raw['meta'] is Map ? paginated.meta : null,
    );
  }

  void applyUpdated(Map<String, dynamic> data) {
    final id = parseIntOrNull(data['id']);
    if (id == null) return;
    state = state.copyWith(
      lastEventTaskId: id,
      lastEventStatus: data['status']?.toString(),
      lastEventSeq: state.lastEventSeq + 1,
    );
    if (state.loaded) {
      fetchTasks(quiet: true);
    }
  }
}

final scheduledTasksProvider =
    NotifierProvider<ScheduledTasksNotifier, ScheduledTasksState>(
      ScheduledTasksNotifier.new,
    );
