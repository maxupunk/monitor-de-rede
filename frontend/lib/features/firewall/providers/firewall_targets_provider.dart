import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/realtime/stream_resync.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';

const Duration _firewallQueryTimeout = Duration(seconds: 30);

@immutable
class FirewallTargetsState {
  const FirewallTargetsState({
    this.targets = const <FirewallTargetSummary>[],
    this.loaded = false,
    this.loading = false,
    this.actionLoading = false,
    this.selectedTargetId,
    this.lastSingleTargetId,
    this.lastProgressByTarget = const <int, FirewallApplyProgressEvent>{},
    this.error,
  });

  final List<FirewallTargetSummary> targets;
  final bool loaded;
  final bool loading;
  final bool actionLoading;

  /// `null` significa "Todos os alvos" (válido em Visão Geral e Ameaças).
  final int? selectedTargetId;

  /// Último alvo específico visitado (usado na transição "Todos os alvos" → aba por alvo).
  final int? lastSingleTargetId;
  final Map<int, FirewallApplyProgressEvent> lastProgressByTarget;
  final String? error;

  FirewallTargetSummary? targetById(int? id) {
    if (id == null) return null;
    for (final t in targets) {
      if (t.id == id) return t;
    }
    return null;
  }

  FirewallTargetSummary? get selectedTarget => targetById(selectedTargetId);

  FirewallTargetSummary? targetForDevice(int deviceId) {
    for (final t in targets) {
      if (t.deviceId == deviceId) return t;
    }
    return null;
  }

  /// Resolve um alvo concreto para abas que exigem alvo único (Tráfego, Regras, Objetos, Revisões).
  FirewallTargetSummary? resolveSingleTarget({int? preferredId}) {
    final explicit = targetById(preferredId ?? selectedTargetId);
    if (explicit != null) return explicit;
    final remembered = targetById(lastSingleTargetId);
    if (remembered != null) return remembered;
    if (targets.isEmpty) return null;
    // Prioriza alvo com pendingTx, depois drift, depois online.
    for (final t in targets) {
      if (t.pendingTx != null) return t;
    }
    for (final t in targets) {
      if (t.status == FirewallTargetStatus.drift) return t;
    }
    for (final t in targets) {
      if (t.isOnline) return t;
    }
    return targets.first;
  }

  List<FirewallTargetSummary> get pendingConfirmTargets =>
      targets.where((t) => t.pendingTx != null).toList(growable: false);

  int get onlineCount => targets.where((t) => t.isOnline).length;
  int get attentionCount => targets.where((t) => t.hasAttention).length;
  int get openThreatsTotal =>
      targets.fold<int>(0, (acc, t) => acc + t.openThreatsCount);
  int get activeBlocksTotal =>
      targets.fold<int>(0, (acc, t) => acc + t.activeBlocksCount);

  String get targetQuerySuffix =>
      selectedTargetId != null ? '?target=$selectedTargetId' : '';

  FirewallTargetsState copyWith({
    List<FirewallTargetSummary>? targets,
    bool? loaded,
    bool? loading,
    bool? actionLoading,
    int? selectedTargetId,
    bool clearSelectedTarget = false,
    int? lastSingleTargetId,
    Map<int, FirewallApplyProgressEvent>? lastProgressByTarget,
    String? error,
    bool clearError = false,
  }) {
    return FirewallTargetsState(
      targets: targets ?? this.targets,
      loaded: loaded ?? this.loaded,
      loading: loading ?? this.loading,
      actionLoading: actionLoading ?? this.actionLoading,
      selectedTargetId: clearSelectedTarget
          ? null
          : (selectedTargetId ?? this.selectedTargetId),
      lastSingleTargetId: lastSingleTargetId ?? this.lastSingleTargetId,
      lastProgressByTarget: lastProgressByTarget ?? this.lastProgressByTarget,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

class FirewallTargetsNotifier extends Notifier<FirewallTargetsState> {
  @override
  FirewallTargetsState build() {
    onSseReconnected(ref, refreshIfLoaded);
    return const FirewallTargetsState();
  }

  ApiClient get _api => ref.read(apiClientProvider);

  Future<void> fetchTargets({int? preferredTargetId}) async {
    state = state.copyWith(loading: true, clearError: true);
    try {
      final raw = await _api.get<dynamic>(
        '/firewall/targets',
        timeout: _firewallQueryTimeout,
      );
      final list = _extractTargetList(raw);
      final nextSelected = _resolvePreferredSelection(
        list,
        preferredTargetId ?? state.selectedTargetId,
      );
      state = state.copyWith(
        targets: list,
        loaded: true,
        loading: false,
        selectedTargetId: nextSelected,
        clearSelectedTarget: nextSelected == null,
        lastSingleTargetId: nextSelected ?? state.lastSingleTargetId,
      );
    } catch (err) {
      state = state.copyWith(loading: false, error: describeError(err));
    }
  }

  Future<void> refreshIfLoaded() async {
    if (!state.loaded) return;
    await fetchTargets(preferredTargetId: state.selectedTargetId);
  }

  void selectTarget(int? targetId) {
    if (targetId == null) {
      state = state.copyWith(clearSelectedTarget: true);
      return;
    }
    state = state.copyWith(
      selectedTargetId: targetId,
      lastSingleTargetId: targetId,
    );
  }

  Future<FirewallTargetSummary?> createTarget({
    required String name,
    required FirewallTargetKind targetKind,
    required FirewallDriverKind driverKind,
    int? probeId,
    int? deviceId,
    int? siteId,
    FirewallCoexistenceMode? coexistenceMode,
  }) async {
    state = state.copyWith(actionLoading: true, clearError: true);
    try {
      final raw = await _api.post<dynamic>(
        '/firewall/targets',
        data: <String, dynamic>{
          'name': name.trim(),
          'targetKind': targetKind.id,
          'driverKind': driverKind.id,
          'probeId': ?probeId,
          'deviceId': ?deviceId,
          'siteId': ?siteId,
          if (coexistenceMode != null) 'coexistenceMode': coexistenceMode.id,
        },
        timeout: _firewallQueryTimeout,
      );
      final map = _unwrapObject(raw);
      final created = FirewallTargetSummary.fromJson(map);
      final updated = <FirewallTargetSummary>[
        ...state.targets.where((t) => t.id != created.id),
        created,
      ]..sort((a, b) => a.name.compareTo(b.name));
      state = state.copyWith(
        targets: List<FirewallTargetSummary>.unmodifiable(updated),
        loaded: true,
        actionLoading: false,
        selectedTargetId: created.id,
        lastSingleTargetId: created.id,
      );
      return created;
    } catch (err) {
      state = state.copyWith(actionLoading: false, error: describeError(err));
      return null;
    }
  }

  Future<bool> deleteTarget(int targetId) async {
    state = state.copyWith(actionLoading: true, clearError: true);
    try {
      await _api.delete<dynamic>(
        '/firewall/targets/$targetId',
        timeout: _firewallQueryTimeout,
      );
      final remaining = state.targets
          .where((t) => t.id != targetId)
          .toList(growable: false);
      state = state.copyWith(
        targets: remaining,
        actionLoading: false,
        clearSelectedTarget: state.selectedTargetId == targetId,
      );
      return true;
    } catch (err) {
      state = state.copyWith(actionLoading: false, error: describeError(err));
      return false;
    }
  }

  Future<FirewallProbeReport?> probeTarget(
    int targetId, {
    bool rethrowMissingCredential = false,
  }) async {
    state = state.copyWith(actionLoading: true, clearError: true);
    try {
      final raw = await _api.post<dynamic>(
        '/firewall/targets/$targetId/probe',
        timeout: _firewallQueryTimeout,
      );
      final report = FirewallProbeReport.fromJson(_unwrapObject(raw));
      state = state.copyWith(actionLoading: false);
      await fetchTargets(preferredTargetId: state.selectedTargetId);
      return report;
    } catch (err) {
      state = state.copyWith(actionLoading: false, error: describeError(err));
      if (rethrowMissingCredential &&
          err is ApiException &&
          err.isMissingCredential) {
        rethrow;
      }
      return null;
    }
  }

  Future<bool> inspectTarget(
    int targetId, {
    bool rethrowMissingCredential = false,
  }) async {
    state = state.copyWith(actionLoading: true, clearError: true);
    try {
      final raw = await _api.post<dynamic>(
        '/firewall/targets/$targetId/inspect',
        timeout: _firewallQueryTimeout,
      );
      final map = _unwrapObject(raw);
      if (map['target'] is Map) {
        _upsertTarget(FirewallTargetSummary.fromJson(asJsonMap(map['target'])));
      }
      state = state.copyWith(actionLoading: false);
      if (map['target'] is! Map) {
        await fetchTargets(preferredTargetId: state.selectedTargetId);
      }
      return true;
    } catch (err) {
      state = state.copyWith(actionLoading: false, error: describeError(err));
      if (rethrowMissingCredential &&
          err is ApiException &&
          err.isMissingCredential) {
        rethrow;
      }
      return false;
    }
  }

  Future<bool> updateTargetConfig(
    int targetId, {
    String? name,
    FirewallCoexistenceMode? coexistenceMode,
    FirewallManagementGuard? managementGuard,
    String? confirmDisableGuardTargetName,
  }) async {
    state = state.copyWith(actionLoading: true, clearError: true);
    try {
      final raw = await _api.put<dynamic>(
        '/firewall/targets/$targetId',
        data: <String, dynamic>{
          'name': ?name,
          if (coexistenceMode != null) 'coexistenceMode': coexistenceMode.id,
          if (managementGuard != null)
            'managementGuard': managementGuard.toJson(),
          'confirmDisableGuardTargetName': ?confirmDisableGuardTargetName,
        },
        timeout: _firewallQueryTimeout,
      );
      final map = _unwrapObject(raw);
      if (map.containsKey('id')) {
        _upsertTarget(FirewallTargetSummary.fromJson(map));
      } else if (map['target'] is Map) {
        _upsertTarget(FirewallTargetSummary.fromJson(asJsonMap(map['target'])));
      }
      state = state.copyWith(actionLoading: false);
      return true;
    } catch (err) {
      state = state.copyWith(actionLoading: false, error: describeError(err));
      return false;
    }
  }

  /// Aplica snapshot SSE `firewall:snapshot`.
  void applySnapshot(Map<String, dynamic> data) {
    final list = _extractTargetList(
      data,
    ).map(_applyRoleToTarget).toList(growable: false);
    final nextSelected = _resolvePreferredSelection(
      list,
      state.selectedTargetId,
    );
    state = state.copyWith(
      targets: list,
      loaded: true,
      loading: false,
      selectedTargetId: nextSelected,
      clearSelectedTarget: nextSelected == null,
      clearError: true,
    );
  }

  /// Aplica evento SSE `firewall:target_updated`.
  void applyTargetUpdated(Map<String, dynamic> data) {
    final targetMap = data['target'] is Map ? asJsonMap(data['target']) : data;
    if (parseIntOrNull(targetMap['id']) == null) return;
    _upsertTarget(
      _applyRoleToTarget(FirewallTargetSummary.fromJson(targetMap)),
    );
  }

  FirewallTargetSummary _applyRoleToTarget(FirewallTargetSummary target) {
    if (!ref.read(authProvider).isAdmin && target.canApply) {
      return target.copyWith(canApply: false);
    }
    return target;
  }

  /// Aplica evento SSE `firewall:apply_progress` (inclui `remainingSecs` e `serverNow`).
  void applyProgress(Map<String, dynamic> data) {
    final ev = FirewallApplyProgressEvent.fromJson(data);
    if (ev.targetId <= 0) return;

    final nextProgress = Map<int, FirewallApplyProgressEvent>.of(
      state.lastProgressByTarget,
    )..[ev.targetId] = ev;

    final existing = state.targetById(ev.targetId);
    if (existing == null) {
      state = state.copyWith(lastProgressByTarget: nextProgress);
      return;
    }

    FirewallTargetSummary updated;
    switch (ev.stage) {
      case 'validating':
      case 'backing_up':
      case 'applying':
        updated = existing.copyWith(status: FirewallTargetStatus.applying);
      case 'pending_confirm':
        updated = existing.copyWith(
          status: FirewallTargetStatus.pendingConfirm,
          pendingTx: FirewallPendingTx(
            transactionId: ev.transactionId,
            revisionId: ev.revisionId ?? existing.pendingTx?.revisionId ?? 0,
            confirmDeadline:
                ev.confirmDeadline ?? existing.pendingTx?.confirmDeadline ?? '',
            remainingSecs:
                ev.remainingSecs ?? existing.pendingTx?.remainingSecs ?? 60,
            serverNow: ev.serverNow,
            previousRevisionVersion: existing.activeRevisionVersion,
          ),
        );
      case 'confirmed':
        updated = existing.copyWith(
          status: FirewallTargetStatus.synced,
          clearPendingTx: true,
          clearLastError: true,
        );
      case 'rolled_back':
        updated = existing.copyWith(
          status: FirewallTargetStatus.synced,
          clearPendingTx: true,
          lastError: ev.message,
        );
      case 'failed':
        updated = existing.copyWith(
          status: FirewallTargetStatus.error,
          clearPendingTx: true,
          lastError: ev.message,
        );
      default:
        updated = existing;
    }

    final nextTargets = state.targets
        .map((t) => t.id == updated.id ? updated : t)
        .toList(growable: false);
    state = state.copyWith(
      targets: nextTargets,
      lastProgressByTarget: Map<int, FirewallApplyProgressEvent>.unmodifiable(
        nextProgress,
      ),
    );
  }

  /// Atualiza o `pendingTx` localmente logo após `POST /apply`.
  void markPendingConfirm(int targetId, FirewallApplyReceipt receipt) {
    final existing = state.targetById(targetId);
    if (existing == null) return;
    _upsertTarget(
      existing.copyWith(
        status: FirewallTargetStatus.pendingConfirm,
        pendingTx: FirewallPendingTx(
          transactionId: receipt.transactionId,
          revisionId: receipt.revisionId,
          appliedAt: receipt.appliedAt,
          confirmDeadline: receipt.confirmDeadline,
          remainingSecs: receipt.remainingSecs,
          serverNow: receipt.serverNow,
          previousRevisionVersion: existing.activeRevisionVersion,
        ),
      ),
    );
  }

  void _upsertTarget(FirewallTargetSummary target) {
    final exists = state.targets.any((t) => t.id == target.id);
    final next = exists
        ? state.targets
              .map((t) => t.id == target.id ? target : t)
              .toList(growable: false)
        : <FirewallTargetSummary>[...state.targets, target];
    state = state.copyWith(targets: next, loaded: true);
  }

  int? _resolvePreferredSelection(
    List<FirewallTargetSummary> list,
    int? current,
  ) {
    if (current == null) return null;
    return list.any((t) => t.id == current) ? current : null;
  }

  List<FirewallTargetSummary> _extractTargetList(dynamic raw) {
    if (raw is List) {
      return asJsonList(raw, FirewallTargetSummary.fromJson);
    }
    final map = asJsonMap(raw);
    return asJsonList(
      map['targets'] ?? map['data'] ?? map['items'],
      FirewallTargetSummary.fromJson,
    );
  }

  Map<String, dynamic> _unwrapObject(dynamic raw) {
    final map = asJsonMap(raw);
    if (map['data'] is Map) return asJsonMap(map['data']);
    return map;
  }
}

final firewallTargetsProvider =
    NotifierProvider<FirewallTargetsNotifier, FirewallTargetsState>(
      FirewallTargetsNotifier.new,
    );
