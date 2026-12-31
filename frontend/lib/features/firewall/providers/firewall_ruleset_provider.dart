import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_targets_provider.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';

const Duration _firewallMutationTimeout = Duration(seconds: 45);

@immutable
class FirewallTargetRulesetState {
  const FirewallTargetRulesetState({
    this.applied = const CanonicalRuleset(),
    this.draft,
    this.activeRevisionId,
    this.activeRevisionVersion,
    this.revisions = const <FirewallRevisionSummary>[],
    this.lastPlan,
    this.loading = false,
    this.planning = false,
    this.applying = false,
    this.simulationMode = false,
    this.error,
  });

  final CanonicalRuleset applied;
  final CanonicalRuleset? draft;
  final int? activeRevisionId;
  final int? activeRevisionVersion;
  final List<FirewallRevisionSummary> revisions;
  final FirewallApplyPlan? lastPlan;
  final bool loading;
  final bool planning;
  final bool applying;

  /// Verdadeiro quando um `operator` simula mudanças em memória sem salvar.
  final bool simulationMode;
  final String? error;

  CanonicalRuleset get effective => draft ?? applied;
  bool get hasDraftChanges => draft != null;

  FirewallTargetRulesetState copyWith({
    CanonicalRuleset? applied,
    CanonicalRuleset? draft,
    bool clearDraft = false,
    int? activeRevisionId,
    int? activeRevisionVersion,
    List<FirewallRevisionSummary>? revisions,
    FirewallApplyPlan? lastPlan,
    bool clearLastPlan = false,
    bool? loading,
    bool? planning,
    bool? applying,
    bool? simulationMode,
    String? error,
    bool clearError = false,
  }) {
    return FirewallTargetRulesetState(
      applied: applied ?? this.applied,
      draft: clearDraft ? null : (draft ?? this.draft),
      activeRevisionId: activeRevisionId ?? this.activeRevisionId,
      activeRevisionVersion:
          activeRevisionVersion ?? this.activeRevisionVersion,
      revisions: revisions ?? this.revisions,
      lastPlan: clearLastPlan ? null : (lastPlan ?? this.lastPlan),
      loading: loading ?? this.loading,
      planning: planning ?? this.planning,
      applying: applying ?? this.applying,
      simulationMode: simulationMode ?? this.simulationMode,
      error: clearError ? null : (error ?? this.error),
    );
  }
}

@immutable
class FirewallRulesetState {
  const FirewallRulesetState({
    this.byTarget = const <int, FirewallTargetRulesetState>{},
    this.presets = kFallbackFirewallPresets,
    this.presetsLoaded = false,
  });

  final Map<int, FirewallTargetRulesetState> byTarget;
  final List<FirewallPreset> presets;
  final bool presetsLoaded;

  FirewallTargetRulesetState forTarget(int targetId) =>
      byTarget[targetId] ?? const FirewallTargetRulesetState();

  FirewallRulesetState copyWith({
    Map<int, FirewallTargetRulesetState>? byTarget,
    List<FirewallPreset>? presets,
    bool? presetsLoaded,
  }) {
    return FirewallRulesetState(
      byTarget: byTarget ?? this.byTarget,
      presets: presets ?? this.presets,
      presetsLoaded: presetsLoaded ?? this.presetsLoaded,
    );
  }
}

class FirewallRulesetNotifier extends Notifier<FirewallRulesetState> {
  @override
  FirewallRulesetState build() => const FirewallRulesetState();

  ApiClient get _api => ref.read(apiClientProvider);

  void _updateTarget(
    int targetId,
    FirewallTargetRulesetState Function(FirewallTargetRulesetState cur) mutate,
  ) {
    final nextMap = Map<int, FirewallTargetRulesetState>.of(state.byTarget);
    nextMap[targetId] = mutate(state.forTarget(targetId));
    state = state.copyWith(
      byTarget: Map<int, FirewallTargetRulesetState>.unmodifiable(nextMap),
    );
  }

  Future<void> fetchRevisions(int targetId) async {
    _updateTarget(targetId, (s) => s.copyWith(loading: true, clearError: true));
    try {
      final raw = await _api.get<dynamic>(
        '/firewall/targets/$targetId/revisions',
        timeout: _firewallMutationTimeout,
      );
      final map = asJsonMap(raw);
      final revs = asJsonList(
        raw is List ? raw : (map['data'] ?? map['revisions'] ?? map['items']),
        FirewallRevisionSummary.fromJson,
      );
      FirewallRevisionSummary? active;
      for (final rev in revs) {
        if (rev.status == 'applied' || rev.status == 'pending_confirm') {
          active = rev;
          break;
        }
      }
      active ??= revs.isNotEmpty ? revs.first : null;

      CanonicalRuleset? loadedCanonical;
      if (active != null) {
        final detail = await fetchRevisionDetail(targetId, active.id);
        loadedCanonical = detail?.canonical;
      }

      _updateTarget(
        targetId,
        (s) => s.copyWith(
          revisions: revs,
          applied: loadedCanonical ?? s.applied,
          activeRevisionId: active?.id ?? s.activeRevisionId,
          activeRevisionVersion: active?.version ?? s.activeRevisionVersion,
          loading: false,
        ),
      );
    } catch (err) {
      _updateTarget(
        targetId,
        (s) => s.copyWith(loading: false, error: describeError(err)),
      );
    }
  }

  Future<FirewallRevisionDetail?> fetchRevisionDetail(
    int targetId,
    int revisionId,
  ) async {
    try {
      final raw = await _api.get<dynamic>(
        '/firewall/targets/$targetId/revisions/$revisionId',
        timeout: _firewallMutationTimeout,
      );
      final map = asJsonMap(raw);
      final obj = map['data'] is Map ? asJsonMap(map['data']) : map;
      return FirewallRevisionDetail.fromJson(obj);
    } catch (err) {
      _updateTarget(targetId, (s) => s.copyWith(error: describeError(err)));
      return null;
    }
  }

  Future<void> fetchPresets() async {
    if (state.presetsLoaded) return;
    try {
      final raw = await _api.get<dynamic>('/firewall/presets');
      final list = asJsonList(
        raw is List
            ? raw
            : (asJsonMap(raw)['presets'] ?? asJsonMap(raw)['data']),
        FirewallPreset.fromJson,
      );
      state = state.copyWith(
        presets: list.isNotEmpty ? list : kFallbackFirewallPresets,
        presetsLoaded: true,
      );
    } catch (_) {
      state = state.copyWith(presetsLoaded: true);
    }
  }

  /// Atualiza rascunho local (para `admin`) ou simulação em memória (para `operator`).
  void updateDraft(
    int targetId,
    CanonicalRuleset next, {
    bool simulationOnly = false,
  }) {
    _updateTarget(
      targetId,
      (s) => s.copyWith(
        draft: next,
        simulationMode: simulationOnly,
        clearLastPlan: true,
        clearError: true,
      ),
    );
  }

  void discardDraft(int targetId) {
    _updateTarget(
      targetId,
      (s) => s.copyWith(
        clearDraft: true,
        clearLastPlan: true,
        simulationMode: false,
        clearError: true,
      ),
    );
  }

  /// Restaura uma revisão anterior como rascunho para passar por Prévia + Commit-Confirm.
  Future<bool> loadRevisionAsDraft(int targetId, int revisionId) async {
    final detail = await fetchRevisionDetail(targetId, revisionId);
    if (detail == null) return false;
    updateDraft(targetId, detail.canonical);
    return true;
  }

  /// Importa o estado vivo do equipamento como rascunho canônico (`POST /import`).
  Future<bool> importObserved(
    int targetId, {
    bool rethrowMissingCredential = false,
  }) async {
    _updateTarget(targetId, (s) => s.copyWith(loading: true, clearError: true));
    try {
      final raw = await _api.post<dynamic>(
        '/firewall/targets/$targetId/import',
        timeout: _firewallMutationTimeout,
      );
      final map = asJsonMap(raw);
      final obj = map['data'] is Map ? asJsonMap(map['data']) : map;
      final rawCanonical = obj['canonical'] ?? obj['canonicalJson'];
      if (rawCanonical is Map) {
        final imported = CanonicalRuleset.fromJson(asJsonMap(rawCanonical));
        _updateTarget(
          targetId,
          (s) =>
              s.copyWith(draft: imported, loading: false, clearLastPlan: true),
        );
      } else {
        _updateTarget(targetId, (s) => s.copyWith(loading: false));
      }
      await ref.read(firewallTargetsProvider.notifier).refreshIfLoaded();
      return true;
    } catch (err) {
      _updateTarget(
        targetId,
        (s) => s.copyWith(loading: false, error: describeError(err)),
      );
      if (rethrowMissingCredential &&
          err is ApiException &&
          err.isMissingCredential) {
        rethrow;
      }
      return false;
    }
  }

  /// Persiste o rascunho na central (`POST /draft`, apenas `admin`).
  Future<int?> saveDraft(int targetId, {String? changeNote}) async {
    final cur = state.forTarget(targetId);
    _updateTarget(
      targetId,
      (s) => s.copyWith(planning: true, clearError: true),
    );
    try {
      final raw = await _api.post<dynamic>(
        '/firewall/targets/$targetId/draft',
        data: <String, dynamic>{
          'canonical': cur.effective.toJson(),
          if (changeNote != null && changeNote.trim().isNotEmpty)
            'changeNote': changeNote.trim(),
        },
        timeout: _firewallMutationTimeout,
      );
      final map = asJsonMap(raw);
      final obj = map['data'] is Map ? asJsonMap(map['data']) : map;
      _updateTarget(targetId, (s) => s.copyWith(planning: false));
      return parseIntOrNull(obj['revisionId'] ?? obj['id']);
    } catch (err) {
      _updateTarget(
        targetId,
        (s) => s.copyWith(planning: false, error: describeError(err)),
      );
      return null;
    }
  }

  /// Gera `ApplyPlan` (diff + dry-run remoto). Aceito para `admin` e `operator` (simulação).
  Future<FirewallApplyPlan?> planChanges(
    int targetId, {
    bool simulationOnly = false,
    bool rethrowMissingCredential = false,
  }) async {
    final cur = state.forTarget(targetId);
    _updateTarget(
      targetId,
      (s) => s.copyWith(planning: true, clearError: true),
    );
    try {
      final raw = await _api.post<dynamic>(
        '/firewall/targets/$targetId/plan',
        data: <String, dynamic>{
          'canonical': cur.effective.toJson(),
          'simulationOnly': simulationOnly,
        },
        timeout: _firewallMutationTimeout,
      );
      final map = asJsonMap(raw);
      final obj = map['data'] is Map ? asJsonMap(map['data']) : map;
      final plan = FirewallApplyPlan.fromJson(obj);
      _updateTarget(
        targetId,
        (s) => s.copyWith(
          lastPlan: plan,
          planning: false,
          simulationMode: simulationOnly || plan.simulationOnly,
        ),
      );
      return plan;
    } catch (err) {
      _updateTarget(
        targetId,
        (s) => s.copyWith(planning: false, error: describeError(err)),
      );
      if (rethrowMissingCredential &&
          err is ApiException &&
          err.isMissingCredential) {
        rethrow;
      }
      return null;
    }
  }

  /// Aplica alterações com `commit-confirm` (apenas `admin`).
  Future<FirewallApplyReceipt?> applyChanges(
    int targetId, {
    required FirewallApplyPlan plan,
    required bool useCommitConfirm,
    int confirmTimeoutSecs = 60,
    String? changeNote,
    String? confirmDisableGuardTargetName,
    bool rethrowMissingCredential = false,
  }) async {
    final cur = state.forTarget(targetId);
    _updateTarget(
      targetId,
      (s) => s.copyWith(applying: true, clearError: true),
    );
    try {
      final raw = await _api.post<dynamic>(
        '/firewall/targets/$targetId/apply',
        data: <String, dynamic>{
          'canonical': cur.effective.toJson(),
          if (plan.revisionId != null) 'revisionId': plan.revisionId,
          'baseStateHash': plan.baseStateHash,
          'mode': useCommitConfirm ? 'commit_confirm' : 'immediate',
          if (useCommitConfirm) 'confirmTimeoutSecs': confirmTimeoutSecs,
          if (changeNote != null && changeNote.trim().isNotEmpty)
            'changeNote': changeNote.trim(),
          if (confirmDisableGuardTargetName != null &&
              confirmDisableGuardTargetName.trim().isNotEmpty)
            'confirmDisableGuardTargetName': confirmDisableGuardTargetName
                .trim(),
        },
        timeout: _firewallMutationTimeout,
      );
      final map = asJsonMap(raw);
      final obj = map['data'] is Map ? asJsonMap(map['data']) : map;
      final receipt = FirewallApplyReceipt.fromJson(obj);
      _updateTarget(
        targetId,
        (s) => s.copyWith(
          applying: false,
          applied: useCommitConfirm ? s.applied : s.effective,
          clearDraft: !useCommitConfirm,
          clearLastPlan: !useCommitConfirm,
        ),
      );
      if (useCommitConfirm && receipt.autoRollbackArmed) {
        ref
            .read(firewallTargetsProvider.notifier)
            .markPendingConfirm(targetId, receipt);
      } else {
        await ref.read(firewallTargetsProvider.notifier).refreshIfLoaded();
      }
      return receipt;
    } catch (err) {
      _updateTarget(
        targetId,
        (s) => s.copyWith(applying: false, error: describeError(err)),
      );
      if (rethrowMissingCredential &&
          err is ApiException &&
          err.isMissingCredential) {
        rethrow;
      }
      return null;
    }
  }

  /// Confirma transação pendente (desarma watchdog local).
  Future<bool> confirmTransaction(
    int targetId,
    String transactionId, {
    bool rethrowMissingCredential = false,
  }) async {
    _updateTarget(
      targetId,
      (s) => s.copyWith(applying: true, clearError: true),
    );
    try {
      await _api.post<dynamic>(
        '/firewall/targets/$targetId/confirm',
        data: <String, dynamic>{'transactionId': transactionId},
        timeout: _firewallMutationTimeout,
      );
      _updateTarget(
        targetId,
        (s) => s.copyWith(
          applying: false,
          applied: s.effective,
          clearDraft: true,
          clearLastPlan: true,
        ),
      );
      await Future.wait<void>(<Future<void>>[
        ref.read(firewallTargetsProvider.notifier).refreshIfLoaded(),
        fetchRevisions(targetId),
      ]);
      return true;
    } catch (err) {
      _updateTarget(
        targetId,
        (s) => s.copyWith(applying: false, error: describeError(err)),
      );
      if (rethrowMissingCredential &&
          err is ApiException &&
          err.isMissingCredential) {
        rethrow;
      }
      return false;
    }
  }

  /// Reverte imediatamente transação pendente (preserva rascunho local para ajuste).
  Future<bool> rollbackTransaction(
    int targetId,
    String transactionId, {
    bool rethrowMissingCredential = false,
  }) async {
    _updateTarget(
      targetId,
      (s) => s.copyWith(applying: true, clearError: true),
    );
    try {
      await _api.post<dynamic>(
        '/firewall/targets/$targetId/rollback',
        data: <String, dynamic>{'transactionId': transactionId},
        timeout: _firewallMutationTimeout,
      );
      _updateTarget(targetId, (s) => s.copyWith(applying: false));
      await ref.read(firewallTargetsProvider.notifier).refreshIfLoaded();
      return true;
    } catch (err) {
      _updateTarget(
        targetId,
        (s) => s.copyWith(applying: false, error: describeError(err)),
      );
      if (rethrowMissingCredential &&
          err is ApiException &&
          err.isMissingCredential) {
        rethrow;
      }
      return false;
    }
  }

  /// Sincroniza rascunho/revisões quando SSE `firewall:apply_progress` anuncia
  /// confirmação concluída (inclusive disparada por outra aba/administrador).
  void onApplyProgressEvent(Map<String, dynamic> data) {
    final ev = FirewallApplyProgressEvent.fromJson(data);
    if (ev.targetId <= 0 || ev.stage != 'confirmed') return;
    if (!state.byTarget.containsKey(ev.targetId)) return;
    _updateTarget(
      ev.targetId,
      (s) => s.copyWith(
        applying: false,
        applied: s.effective,
        clearDraft: true,
        clearLastPlan: true,
      ),
    );
    fetchRevisions(ev.targetId);
  }
}

final firewallRulesetProvider =
    NotifierProvider<FirewallRulesetNotifier, FirewallRulesetState>(
      FirewallRulesetNotifier.new,
    );
