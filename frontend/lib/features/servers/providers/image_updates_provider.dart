import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/servers/models/image_update_models.dart';
import 'package:netmonitor_app/core/realtime/stream_resync.dart';

/// Estado em memória das atualizações de imagens Docker por host (ADR 030).
///
/// Estado inicial vem uma única vez de `GET /api/docker/updates`; a partir daí
/// tudo chega por SSE (`docker:updates`). Zero polling.
@immutable
class ImageUpdatesState {
  const ImageUpdatesState({
    this.hosts = const <String, ImageUpdatesHostView>{},
    this.settings = const ImageUpdateSettings(),
    this.policies = const <ImageUpdatePolicyView>[],
    this.loading = false,
    this.loaded = false,
    this.policiesLoaded = false,
    this.error,
  });

  final Map<String, ImageUpdatesHostView> hosts;
  final ImageUpdateSettings settings;
  final List<ImageUpdatePolicyView> policies;
  final bool loading;
  final bool loaded;
  final bool policiesLoaded;
  final String? error;

  ImageUpdatesHostView? hostFor(String hostKey) => hosts[hostKey];

  int pendingCountFor(String hostKey) =>
      hosts[hostKey]?.counts.updateAvailable ?? 0;

  ImageUpdateContainerView? containerFor(
    String hostKey, {
    String? containerId,
    String? name,
  }) {
    return hosts[hostKey]?.findContainer(containerId: containerId, name: name);
  }

  ImageUpdatesState copyWith({
    Map<String, ImageUpdatesHostView>? hosts,
    ImageUpdateSettings? settings,
    List<ImageUpdatePolicyView>? policies,
    bool? loading,
    bool? loaded,
    bool? policiesLoaded,
    String? error,
    bool clearError = false,
  }) {
    return ImageUpdatesState(
      hosts: hosts ?? this.hosts,
      settings: settings ?? this.settings,
      policies: policies ?? this.policies,
      loading: loading ?? this.loading,
      loaded: loaded ?? this.loaded,
      policiesLoaded: policiesLoaded ?? this.policiesLoaded,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

/// Gerencia estado e ações de atualização de imagens Docker (ADR 030).
///
/// Sem polling: atualizações em tempo real entram exclusivamente via
/// [applyHostPayload] (evento SSE `docker:updates`).
class ImageUpdatesNotifier extends Notifier<ImageUpdatesState> {
  @override
  ImageUpdatesState build() {
    // O servidor removido com o SSE caído não é avisado de novo.
    onSseReconnected(ref, () {
      if (state.loaded) fetchInitial();
    });
    return const ImageUpdatesState();
  }

  ApiClient get _api => ref.read(apiClientProvider);

  /// Carga única do estado inicial (`GET /api/docker/updates`).
  Future<void> fetchInitial() async {
    state = state.copyWith(loading: true, clearError: true);
    try {
      final raw = await _api.get<Map<String, dynamic>>('/docker/updates');
      final list = asJsonList(raw['hosts'], ImageUpdatesHostView.fromJson);
      final map = <String, ImageUpdatesHostView>{
        for (final host in list) host.hostKey: host,
      };
      final settings = raw['settings'] is Map
          ? ImageUpdateSettings.fromJson(asJsonMap(raw['settings']))
          : state.settings;
      state = state.copyWith(
        hosts: Map<String, ImageUpdatesHostView>.unmodifiable(map),
        settings: settings,
        loading: false,
        loaded: true,
      );
    } catch (err) {
      state = state.copyWith(
        loading: false,
        error: describeError(
          err,
          fallback: 'Não foi possível carregar o estado das atualizações.',
        ),
      );
    }
  }

  /// Hidrata uma única vez caso ainda não tenha sido carregado nem recebido SSE.
  Future<void> fetchInitialIfNeeded() async {
    if (state.loaded || state.loading) return;
    await fetchInitial();
  }

  /// Aplica diretamente o payload SSE de `docker:updates` sem chamar a API (§9).
  ///
  /// Aceita tanto um snapshot completo (`ImageUpdatesHostView`) quanto o
  /// marcador de remoção (`{hostKey, deleted: true}`).
  void applyHostPayload(Map<String, dynamic> data) {
    final hostKey = (data['hostKey'] as String?)?.trim() ?? '';
    if (hostKey.isEmpty) return;

    if (parseBool(data['deleted'])) {
      final next = Map<String, ImageUpdatesHostView>.from(state.hosts)
        ..remove(hostKey);
      state = state.copyWith(
        hosts: Map<String, ImageUpdatesHostView>.unmodifiable(next),
        loaded: true,
      );
      return;
    }

    final parsed = ImageUpdatesHostView.tryFromJson(data);
    if (parsed == null) return;
    final next = Map<String, ImageUpdatesHostView>.from(state.hosts)
      ..[parsed.hostKey] = parsed;
    state = state.copyWith(
      hosts: Map<String, ImageUpdatesHostView>.unmodifiable(next),
      loaded: true,
    );
  }

  /// Dispara verificação imediata em um host (resultado chega por SSE).
  Future<void> checkHost(String hostKey) async {
    final encoded = Uri.encodeComponent(hostKey);
    final existing = state.hosts[hostKey];
    if (existing != null) {
      final next = Map<String, ImageUpdatesHostView>.from(state.hosts)
        ..[hostKey] = existing.copyWith(checking: true);
      state = state.copyWith(
        hosts: Map<String, ImageUpdatesHostView>.unmodifiable(next),
        clearError: true,
      );
    }
    try {
      await _api.post<dynamic>(
        '/docker/$encoded/updates/check',
        data: const <String, dynamic>{},
      );
    } catch (err) {
      if (existing != null) {
        final next = Map<String, ImageUpdatesHostView>.from(state.hosts)
          ..[hostKey] = existing.copyWith(checking: false);
        state = state.copyWith(
          hosts: Map<String, ImageUpdatesHostView>.unmodifiable(next),
        );
      }
      rethrow;
    }
  }

  /// Aplica atualização para containers específicos, um projeto ou todos do host.
  Future<ApplyImageUpdatesResult> applyUpdates(
    String hostKey,
    ApplyImageUpdatesInput input,
  ) async {
    final encoded = Uri.encodeComponent(hostKey);
    final raw = await _api.post<Map<String, dynamic>>(
      '/docker/$encoded/updates/apply',
      data: input.toJson(),
    );
    return ApplyImageUpdatesResult.fromJson(raw);
  }

  Future<ImageUpdateRunView> approveRun(String hostKey, int runId) async {
    final encoded = Uri.encodeComponent(hostKey);
    final raw = await _api.post<Map<String, dynamic>>(
      '/docker/$encoded/updates/runs/$runId/approve',
      data: const <String, dynamic>{},
    );
    return ImageUpdateRunView.fromJson(raw);
  }

  Future<ImageUpdateRunView> rejectRun(String hostKey, int runId) async {
    final encoded = Uri.encodeComponent(hostKey);
    final raw = await _api.post<Map<String, dynamic>>(
      '/docker/$encoded/updates/runs/$runId/reject',
      data: const <String, dynamic>{},
    );
    return ImageUpdateRunView.fromJson(raw);
  }

  Future<ImageUpdateRunView> cancelRun(String hostKey, int runId) async {
    final encoded = Uri.encodeComponent(hostKey);
    final raw = await _api.post<Map<String, dynamic>>(
      '/docker/$encoded/updates/runs/$runId/cancel',
      data: const <String, dynamic>{},
    );
    return ImageUpdateRunView.fromJson(raw);
  }

  Future<ImageUpdateRunView> revertRun(String hostKey, int runId) async {
    final encoded = Uri.encodeComponent(hostKey);
    final raw = await _api.post<Map<String, dynamic>>(
      '/docker/$encoded/updates/runs/$runId/revert',
      data: const <String, dynamic>{},
    );
    return ImageUpdateRunView.fromJson(raw);
  }

  /// Consulta paginada do histórico de atualizações (sob demanda).
  Future<ImageUpdateHistoryPage> fetchHistory({
    String? hostKey,
    String? container,
    int page = 1,
    int perPage = 20,
  }) async {
    final raw = await _api.get<Map<String, dynamic>>(
      '/docker/updates/runs',
      queryParameters: <String, dynamic>{
        if (hostKey != null && hostKey.isNotEmpty) 'host': hostKey,
        if (container != null && container.isNotEmpty) 'container': container,
        'page': page,
        'perPage': perPage,
      },
    );
    return ImageUpdateHistoryPage.fromJson(raw);
  }

  Future<List<ImageUpdatePolicyView>> fetchPolicies() async {
    final raw = await _api.get<List<dynamic>>('/docker/updates/policies');
    final parsed = List<ImageUpdatePolicyView>.unmodifiable(
      asJsonList(raw, ImageUpdatePolicyView.fromJson),
    );
    state = state.copyWith(policies: parsed, policiesLoaded: true);
    return parsed;
  }

  Future<ImageUpdatePolicyView> savePolicy(
    int? id,
    ImageUpdatePolicyInput input,
  ) async {
    final raw = id == null
        ? await _api.post<Map<String, dynamic>>(
            '/docker/updates/policies',
            data: input.toJson(),
          )
        : await _api.put<Map<String, dynamic>>(
            '/docker/updates/policies/$id',
            data: input.toJson(),
          );
    final saved = ImageUpdatePolicyView.fromJson(raw);
    final next = <ImageUpdatePolicyView>[
      for (final item in state.policies)
        if (item.id != saved.id) item,
      saved,
    ];
    state = state.copyWith(
      policies: List<ImageUpdatePolicyView>.unmodifiable(next),
      policiesLoaded: true,
    );
    return saved;
  }

  Future<void> deletePolicy(int id) async {
    await _api.delete<dynamic>('/docker/updates/policies/$id');
    final next = state.policies
        .where((p) => p.id != id)
        .toList(growable: false);
    state = state.copyWith(
      policies: List<ImageUpdatePolicyView>.unmodifiable(next),
    );
  }

  Future<ImageUpdateSettings> fetchSettings() async {
    final raw = await _api.get<Map<String, dynamic>>(
      '/docker/updates/settings',
    );
    final parsed = ImageUpdateSettings.fromJson(raw);
    state = state.copyWith(settings: parsed);
    return parsed;
  }

  Future<ImageUpdateSettings> saveSettings(ImageUpdateSettings settings) async {
    final raw = await _api.put<Map<String, dynamic>>(
      '/docker/updates/settings',
      data: settings.toJson(),
    );
    final saved = ImageUpdateSettings.fromJson(raw);
    state = state.copyWith(settings: saved);
    return saved;
  }

  Future<String> fetchWorkflowSnippet(String image) async {
    final raw = await _api.get<Map<String, dynamic>>(
      '/docker/updates/workflow',
      queryParameters: <String, dynamic>{'image': image},
    );
    return (raw['snippet'] as String?) ?? '';
  }
}

final imageUpdatesProvider =
    NotifierProvider<ImageUpdatesNotifier, ImageUpdatesState>(
      ImageUpdatesNotifier.new,
    );
