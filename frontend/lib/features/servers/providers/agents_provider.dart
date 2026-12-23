import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/servers/models/agent_models.dart';
import 'package:netmonitor_app/features/servers/utils/collection_helpers.dart';

@immutable
class AgentsState {
  const AgentsState({
    this.agents = const <AgentView>[],
    this.addresses = const <ServerAddressOption>[],
    this.updateBatch,
    this.loading = false,
    this.saving = false,
    this.loaded = false,
    this.error,
  });

  final List<AgentView> agents;
  final List<ServerAddressOption> addresses;
  final AgentUpdateBatchView? updateBatch;
  final bool loading;
  final bool saving;
  final bool loaded;
  final String? error;

  AgentView? byId(int id) {
    for (final agent in agents) {
      if (agent.id == id) return agent;
    }
    return null;
  }

  AgentsState copyWith({
    List<AgentView>? agents,
    List<ServerAddressOption>? addresses,
    AgentUpdateBatchView? updateBatch,
    bool clearUpdateBatch = false,
    bool? loading,
    bool? saving,
    bool? loaded,
    String? error,
    bool clearError = false,
  }) {
    return AgentsState(
      agents: agents ?? this.agents,
      addresses: addresses ?? this.addresses,
      updateBatch: clearUpdateBatch ? null : (updateBatch ?? this.updateBatch),
      loading: loading ?? this.loading,
      saving: saving ?? this.saving,
      loaded: loaded ?? this.loaded,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

/// Estado dos servidores remotos/agentes (ADR 011).
/// Carrega sob demanda; atualizações de conexão/host chegam por SSE (`probe:status`).
class AgentsNotifier extends Notifier<AgentsState> {
  @override
  AgentsState build() => const AgentsState();

  ApiClient get _api => ref.read(apiClientProvider);

  List<AgentView> _upsertSorted(List<AgentView> list, AgentView agent) {
    return upsertSortedByName<AgentView>(
      list,
      agent,
      idOf: (a) => a.id,
      nameOf: (a) => a.name,
    );
  }

  Future<void> fetchAgents() async {
    state = state.copyWith(loading: true, clearError: true);
    try {
      final raw = await _api.get<List<dynamic>>('/agents');
      final parsed = asJsonList(raw, AgentView.fromJson);
      state = state.copyWith(
        agents: List<AgentView>.unmodifiable(parsed),
        loading: false,
        loaded: true,
      );
    } catch (err) {
      state = state.copyWith(
        loading: false,
        error: describeError(
          err,
          fallback: 'Erro ao carregar os servidores remotos',
        ),
      );
    }
  }

  Future<void> fetchServerAddresses() async {
    try {
      final raw = await _api.get<dynamic>('/server-addresses');
      final preferredId = raw is Map ? raw['preferredId'] as String? : null;
      final list = raw is List
          ? raw
          : (raw is Map && raw['data'] is List
                ? raw['data']
                : (raw is Map && raw['addresses'] is List
                      ? raw['addresses']
                      : const <dynamic>[]));
      final parsed = asJsonList(list, ServerAddressOption.fromJson)
          .where((a) => a.host.trim().isNotEmpty)
          .map(
            (a) => preferredId != null && a.id == preferredId
                ? ServerAddressOption(
                    id: a.id,
                    label: a.label,
                    kind: a.kind,
                    host: a.host,
                    url: a.url,
                    isDefault: true,
                  )
                : a,
          )
          .toList(growable: false);
      state = state.copyWith(
        addresses: List<ServerAddressOption>.unmodifiable(parsed),
      );
    } catch (_) {
      // Opcional para o seletor de endereço no diálogo de instalação.
    }
  }

  Future<AgentWithEnrollment?> createAgent(AgentCreateInput input) async {
    state = state.copyWith(saving: true, clearError: true);
    try {
      final raw = await _api.post<Map<String, dynamic>>(
        '/agents',
        data: input.toJson(),
      );
      final created = AgentWithEnrollment.fromJson(raw);
      state = state.copyWith(
        agents: _upsertSorted(state.agents, created.agent),
        saving: false,
      );
      return created;
    } catch (err) {
      state = state.copyWith(
        saving: false,
        error: describeError(err, fallback: 'Erro ao conectar o servidor'),
      );
      return null;
    }
  }

  Future<bool> updateAgent(int id, AgentUpdateInput input) async {
    state = state.copyWith(saving: true, clearError: true);
    try {
      final raw = await _api.put<Map<String, dynamic>>(
        '/agents/$id',
        data: input.toJson(),
      );
      final updated = AgentView.fromJson(raw);
      state = state.copyWith(
        agents: _upsertSorted(state.agents, updated),
        saving: false,
      );
      return true;
    } catch (err) {
      state = state.copyWith(
        saving: false,
        error: describeError(err, fallback: 'Erro ao alterar o servidor'),
      );
      return false;
    }
  }

  Future<AgentEnrollmentView?> reissueEnrollment(int id) async {
    state = state.copyWith(saving: true, clearError: true);
    try {
      final raw = await _api.post<Map<String, dynamic>>(
        '/agents/$id/enrollment',
      );
      state = state.copyWith(saving: false);
      return AgentEnrollmentView.fromJson(raw);
    } catch (err) {
      state = state.copyWith(
        saving: false,
        error: describeError(
          err,
          fallback: 'Erro ao gerar o código de instalação',
        ),
      );
      return null;
    }
  }

  Future<AgentInstallCommands?> installCommands({
    required String code,
    String? addressId,
    InstallPolicyView? policy,
  }) async {
    state = state.copyWith(clearError: true);
    try {
      final payload = <String, dynamic>{
        'code': code,
        'addressId': addressId,
        if (policy != null) 'policy': policy.toJson(),
      };
      final raw = await _api.post<Map<String, dynamic>>(
        '/agents/install-commands',
        data: payload,
      );
      return AgentInstallCommands.fromJson(raw);
    } catch (err) {
      state = state.copyWith(
        error: describeError(
          err,
          fallback: 'Erro ao gerar os comandos para este endereço',
        ),
      );
      return null;
    }
  }

  Future<InstallPolicyView?> suggestedPolicy() async {
    try {
      final raw = await _api.get<Map<String, dynamic>>(
        '/agents/install-policy',
      );
      return InstallPolicyView.fromJson(raw);
    } catch (err) {
      state = state.copyWith(
        error: describeError(
          err,
          fallback: 'Erro ao carregar as permissões sugeridas',
        ),
      );
      return null;
    }
  }

  Future<bool> revokeAgent(int id) async {
    state = state.copyWith(saving: true, clearError: true);
    try {
      final raw = await _api.post<Map<String, dynamic>>('/agents/$id/revoke');
      final updated = AgentView.fromJson(raw);
      state = state.copyWith(
        agents: _upsertSorted(state.agents, updated),
        saving: false,
      );
      return true;
    } catch (err) {
      state = state.copyWith(
        saving: false,
        error: describeError(
          err,
          fallback: 'Erro ao revogar o acesso do servidor',
        ),
      );
      return false;
    }
  }

  Future<bool> removeAgent(int id) async {
    state = state.copyWith(saving: true, clearError: true);
    try {
      await _api.delete<dynamic>('/agents/$id');
      state = state.copyWith(
        agents: List<AgentView>.unmodifiable(
          state.agents.where((a) => a.id != id),
        ),
        saving: false,
      );
      return true;
    } catch (err) {
      state = state.copyWith(
        saving: false,
        error: describeError(err, fallback: 'Erro ao remover o servidor'),
      );
      return false;
    }
  }

  Future<AgentUpdateBatchView> updateAgentBinary(int agentId) async {
    state = state.copyWith(saving: true, clearError: true);
    try {
      final raw = await _api.post<Map<String, dynamic>>(
        '/agents/$agentId/update',
      );
      return _adoptBatchResponse(AgentUpdateBatchView.fromJson(raw));
    } catch (err) {
      state = state.copyWith(
        saving: false,
        error: describeError(
          err,
          fallback: 'Erro ao iniciar a atualização do agente',
        ),
      );
      rethrow;
    }
  }

  Future<AgentUpdateBatchView> updateAllAgents() async {
    state = state.copyWith(saving: true, clearError: true);
    try {
      final raw = await _api.post<Map<String, dynamic>>('/agents/update-all');
      return _adoptBatchResponse(AgentUpdateBatchView.fromJson(raw));
    } catch (err) {
      state = state.copyWith(
        saving: false,
        error: describeError(
          err,
          fallback: 'Erro ao iniciar a atualização dos agentes',
        ),
      );
      rethrow;
    }
  }

  Future<void> cancelAgentUpdates() async {
    state = state.copyWith(saving: true, clearError: true);
    try {
      final raw = await _api.post<dynamic>('/agents/update/cancel');
      if (raw is Map && raw.isNotEmpty) {
        final batch = AgentUpdateBatchView.fromJson(asJsonMap(raw));
        // O lote pode ter terminado pelo SSE antes desta resposta.
        final current = state.updateBatch;
        final finished =
            current != null && current.id == batch.id && !current.running;
        state = state.copyWith(
          updateBatch: finished ? current : batch,
          saving: false,
        );
      } else {
        state = state.copyWith(saving: false);
      }
    } catch (err) {
      state = state.copyWith(
        saving: false,
        error: describeError(
          err,
          fallback: 'Erro ao cancelar a atualização dos agentes',
        ),
      );
      rethrow;
    }
  }

  /// A resposta do `POST` é o lote no instante em que nasceu. Se o SSE já
  /// trouxe esse lote, o que está na tela é mais novo — uma falha imediata
  /// voltaria a parecer "em andamento" para sempre.
  AgentUpdateBatchView _adoptBatchResponse(AgentUpdateBatchView batch) {
    final current = state.updateBatch;
    final latest = current != null && current.id == batch.id ? current : batch;
    state = state.copyWith(updateBatch: latest, saving: false);
    return latest;
  }

  /// O stream voltou (ou perdeu eventos). O que mudou no meio não é reenviado:
  /// relê a lista. O lote em andamento some da tela e volta logo em seguida
  /// pelo snapshot — se não voltar, é porque acabou ou a central reiniciou.
  Future<void> resyncAfterReconnect() {
    if (state.updateBatch?.running ?? false) clearUpdateBatch();
    return fetchAgents();
  }

  /// Aplica `agents:update` via SSE em memória sem chamar HTTP.
  void applyUpdateBatchPayload(Map<String, dynamic> payload) {
    if (payload.isEmpty) return;
    final batch = AgentUpdateBatchView.fromJson(payload);
    if (batch.id.isEmpty && batch.items.isEmpty) return;
    state = state.copyWith(updateBatch: batch);
  }

  void clearUpdateBatch() {
    state = state.copyWith(clearUpdateBatch: true);
  }

  /// Aplica `probe:status` via SSE sem polling.
  void applyRealtimeStatus(Map<String, dynamic> data) {
    final id = parseIntOrNull(data['id'] ?? data['probeId']);
    if (id == null) return;
    final idx = state.agents.indexWhere((a) => a.id == id);
    if (idx == -1) {
      // Cadastrado em outra aba ou pela VPN. Só o evento de um agente traz
      // `centralVersion`; o das sondas não interessa a esta lista.
      if (state.loaded && data.containsKey('centralVersion')) {
        unawaited(fetchAgents());
      }
      return;
    }

    final current = state.agents[idx];
    final nextStatus = data['status'] is String
        ? data['status'] as String
        : current.status;
    final nextConnected = data['status'] is String
        ? nextStatus == 'online'
        : current.connected;
    final nextHost = AgentHostInfo.tryFromDynamic(data['host']) ?? current.host;

    final updated = current.copyWith(
      status: nextStatus,
      connected: nextConnected,
      version: data['version'] is String
          ? data['version'] as String
          : current.version,
      centralVersion: data['centralVersion'] is String
          ? data['centralVersion'] as String
          : current.centralVersion,
      updateAvailable: data.containsKey('updateAvailable')
          ? parseBool(
              data['updateAvailable'],
              fallback: current.updateAvailable,
            )
          : current.updateAvailable,
      lastSeenAt: data['lastSeenAt'] is String
          ? data['lastSeenAt'] as String
          : current.lastSeenAt,
      host: nextHost,
      refusal: AgentRefusalView.tryFromDynamic(data['refusal']),
      clearRefusal: data.containsKey('refusal') && data['refusal'] == null,
    );
    final nextList = List<AgentView>.from(state.agents);
    nextList[idx] = updated;
    state = state.copyWith(agents: List<AgentView>.unmodifiable(nextList));
  }
}

final agentsProvider = NotifierProvider<AgentsNotifier, AgentsState>(
  AgentsNotifier.new,
);
