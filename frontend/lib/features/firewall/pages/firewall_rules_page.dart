import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_apply_preview_sheet.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_basic_wizards.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_drift_banner.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_quick_block_popover.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_rule_form_sheet.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_ruleset_diff_viewer.dart';
import 'package:netmonitor_app/shared/device_access/device_access.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Editor de Regras do Firewall (`/firewall/rules`) com Modo Básico e Modo Avançado.
class FirewallRulesPage extends ConsumerStatefulWidget {
  const FirewallRulesPage({
    super.key,
    this.initialMode,
    this.initialWizard,
    this.initialPort,
    this.initialProto,
    this.initialAction,
  });

  final String? initialMode;
  final String? initialWizard;
  final String? initialPort;
  final String? initialProto;
  final String? initialAction;

  @override
  ConsumerState<FirewallRulesPage> createState() => _FirewallRulesPageState();
}

class _FirewallRulesPageState extends ConsumerState<FirewallRulesPage> {
  String _mode = 'basic';
  int _advancedSection = 0; // 0=regras, 1=nat, 2=politicas/guard, 3=ruleset
  int? _loadedTargetId;
  bool _wizardHandled = false;
  bool _actionHandled = false;
  final TextEditingController _searchCtrl = TextEditingController();

  @override
  void initState() {
    super.initState();
    if (widget.initialMode == 'advanced') _mode = 'advanced';
    if (widget.initialAction == 'drift') {
      _mode = 'advanced';
      _advancedSection = 3;
    }
    Future<void>.microtask(() {
      if (!mounted) return;
      ref.read(firewallRulesetProvider.notifier).fetchPresets();
    });
  }

  @override
  void didUpdateWidget(covariant FirewallRulesPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.initialMode != widget.initialMode &&
        widget.initialMode == 'advanced') {
      _mode = 'advanced';
    }
    if (oldWidget.initialAction != widget.initialAction &&
        widget.initialAction == 'drift') {
      _mode = 'advanced';
      _advancedSection = 3;
      _actionHandled = false;
      final current = ref.read(firewallTargetsProvider).resolveSingleTarget();
      if (current != null) {
        Future<void>.microtask(() => _triggerDriftPlan(current));
      }
    }
  }

  Future<void> _triggerDriftPlan(FirewallTargetSummary target) async {
    if (!mounted || _actionHandled) return;
    _actionHandled = true;
    final auth = ref.read(authProvider);
    if (!_canEditOrSimulate(auth)) return;
    await ref
        .read(firewallRulesetProvider.notifier)
        .planChanges(target.id, simulationOnly: !auth.isAdmin);
  }

  @override
  void dispose() {
    _searchCtrl.dispose();
    super.dispose();
  }

  void _ensureTargetLoaded(FirewallTargetSummary target) {
    if (_loadedTargetId == target.id) return;
    _loadedTargetId = target.id;
    Future<void>.microtask(() async {
      if (!mounted) return;
      await Future.wait<void>(<Future<void>>[
        ref.read(firewallRulesetProvider.notifier).fetchRevisions(target.id),
        ref.read(firewallTrafficProvider.notifier).fetchRuleHits(target.id),
      ]);
      if (!mounted) return;
      if (!_actionHandled && widget.initialAction == 'drift') {
        await _triggerDriftPlan(target);
      }
      if (!mounted) return;
      if (!_wizardHandled &&
          widget.initialWizard != null &&
          widget.initialWizard!.isNotEmpty) {
        _wizardHandled = true;
        final isAdmin = ref.read(authProvider).isAdmin;
        if (isAdmin) {
          await _runAllowPortWizard(
            target,
            presetService: widget.initialWizard,
            initialPort: widget.initialPort,
            initialProto: widget.initialProto,
          );
        }
      }
    });
  }

  bool _canEditOrSimulate(AuthState auth) {
    if (auth.isAdmin) return true;
    return auth.user?.role == UserRole.operator;
  }

  void _commitDraft(
    FirewallTargetSummary target,
    CanonicalRuleset next, {
    required bool isAdmin,
  }) {
    ref
        .read(firewallRulesetProvider.notifier)
        .updateDraft(target.id, next, simulationOnly: !isAdmin);
  }

  Future<void> _runAllowPortWizard(
    FirewallTargetSummary target, {
    String? presetService,
    String? initialPort,
    String? initialProto,
  }) async {
    final isAdmin = ref.read(authProvider).isAdmin;
    final zones = ref
        .read(firewallRulesetProvider)
        .forTarget(target.id)
        .effective
        .zones;
    final rule = await showAllowPortWizardSheet(
      context: context,
      zones: zones,
      presetService: presetService,
      initialPort: initialPort,
      initialProto: initialProto,
    );
    if (!mounted || rule == null) return;
    final latest = ref
        .read(firewallRulesetProvider)
        .forTarget(target.id)
        .effective;
    _commitDraft(
      target,
      latest.copyWith(rules: <FirewallRule>[...latest.rules, rule]),
      isAdmin: isAdmin,
    );
  }

  Future<void> _runBlockWizard(FirewallTargetSummary target) async {
    final isAdmin = ref.read(authProvider).isAdmin;
    final outcome = await showBlockIpOrCountryWizardSheet(
      context: context,
      capabilities: target.capabilities,
    );
    if (!mounted || outcome == null) return;
    if (outcome.quickBlockCidr != null) {
      if (!isAdmin) {
        ScaffoldMessenger.of(context).showSnackBar(
          const SnackBar(
            content: Text(
              'Apenas administradores podem aplicar bloqueios imediatos.',
            ),
          ),
        );
        return;
      }
      final res = await showFirewallQuickBlockSheet(
        context: context,
        targetId: target.id,
        targetName: target.name,
        initialCidr: outcome.quickBlockCidr!,
        initialDirection: outcome.quickBlockDirection,
        defaultTtlSecs: outcome.quickBlockTtlSecs,
      );
      if (!mounted || res == null || !res.ok) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            '${outcome.quickBlockCidr} bloqueado imediatamente em ${target.name}.',
          ),
        ),
      );
      return;
    }
    if (outcome.draftRule != null) {
      final latest = ref
          .read(firewallRulesetProvider)
          .forTarget(target.id)
          .effective;
      _commitDraft(
        target,
        latest.copyWith(
          rules: <FirewallRule>[outcome.draftRule!, ...latest.rules],
        ),
        isAdmin: isAdmin,
      );
    }
  }

  Future<void> _runPortForwardWizard(FirewallTargetSummary target) async {
    final isAdmin = ref.read(authProvider).isAdmin;
    final zones = ref
        .read(firewallRulesetProvider)
        .forTarget(target.id)
        .effective
        .zones;
    final nat = await showPortForwardWizardSheet(
      context: context,
      capabilities: target.capabilities,
      zones: zones,
    );
    if (!mounted || nat == null) return;
    final latest = ref
        .read(firewallRulesetProvider)
        .forTarget(target.id)
        .effective;
    _commitDraft(
      target,
      latest.copyWith(natRules: <FirewallNatRule>[...latest.natRules, nat]),
      isAdmin: isAdmin,
    );
  }

  Future<void> _runPresets(FirewallTargetSummary target) async {
    final isAdmin = ref.read(authProvider).isAdmin;
    final preset = await showFirewallPresetsSheet(
      context: context,
      presets: ref.read(firewallRulesetProvider).presets,
      driverKind: target.driverKind,
    );
    if (!mounted || preset == null) return;
    final latest = ref
        .read(firewallRulesetProvider)
        .forTarget(target.id)
        .effective;
    final existingIds = latest.rules.map((r) => r.id).toSet();
    final newRules = preset.rules
        .where((r) => !existingIds.contains(r.id))
        .toList(growable: false);
    _commitDraft(
      target,
      latest.copyWith(
        defaults: preset.defaultsOverride ?? latest.defaults,
        rules: <FirewallRule>[...latest.rules, ...newRules],
      ),
      isAdmin: isAdmin,
    );
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          'Modelo "${preset.title}" adicionado ao rascunho. Clique em "Revisar e aplicar" para validar.',
        ),
      ),
    );
  }

  Future<void> _openRuleForm(
    FirewallTargetSummary target, {
    FirewallRule? existing,
  }) async {
    final isAdmin = ref.read(authProvider).isAdmin;
    final zones = ref
        .read(firewallRulesetProvider)
        .forTarget(target.id)
        .effective
        .zones;
    final edited = await showFirewallRuleFormSheet(
      context: context,
      initial: existing,
      zones: zones,
      capabilities: target.capabilities,
    );
    if (!mounted || edited == null) return;
    final latest = ref
        .read(firewallRulesetProvider)
        .forTarget(target.id)
        .effective;
    final nextRules = existing == null
        ? <FirewallRule>[...latest.rules, edited]
        : latest.rules
              .map((r) => r.id == existing.id ? edited : r)
              .toList(growable: false);
    _commitDraft(target, latest.copyWith(rules: nextRules), isAdmin: isAdmin);
  }

  Future<void> _deleteRule(
    FirewallTargetSummary target,
    FirewallRule rule,
  ) async {
    final isAdmin = ref.read(authProvider).isAdmin;
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Remover regra "${rule.name}"?',
      message: 'A remoção entra no rascunho e só vale após aplicar.',
      confirmLabel: 'Remover',
      tone: SemanticTone.error,
    );
    if (!mounted || !confirmed) return;
    final cur = ref
        .read(firewallRulesetProvider)
        .forTarget(target.id)
        .effective;
    _commitDraft(
      target,
      cur.copyWith(
        rules: cur.rules.where((r) => r.id != rule.id).toList(growable: false),
      ),
      isAdmin: isAdmin,
    );
  }

  void _moveRulePriority(
    FirewallTargetSummary target,
    List<FirewallRule> allSortedRules,
    List<FirewallRule> visibleRules,
    int visibleIndex,
    int delta,
  ) {
    final nextVisibleIndex = visibleIndex + delta;
    if (nextVisibleIndex < 0 || nextVisibleIndex >= visibleRules.length) return;
    if (visibleRules[visibleIndex].isSystemGuard ||
        visibleRules[nextVisibleIndex].isSystemGuard) {
      return;
    }
    final movingId = visibleRules[visibleIndex].id;
    final neighborId = visibleRules[nextVisibleIndex].id;
    final fromIdx = allSortedRules.indexWhere((r) => r.id == movingId);
    final toIdx = allSortedRules.indexWhere((r) => r.id == neighborId);
    if (fromIdx < 0 || toIdx < 0) return;

    final isAdmin = ref.read(authProvider).isAdmin;
    final reordered = List<FirewallRule>.of(allSortedRules);
    final moved = reordered.removeAt(fromIdx);
    reordered.insert(toIdx, moved);
    final normalized = <FirewallRule>[
      for (var i = 0; i < reordered.length; i++)
        reordered[i].isSystemGuard
            ? reordered[i]
            : reordered[i].copyWith(priority: (i + 1) * 10),
    ];
    final cur = ref
        .read(firewallRulesetProvider)
        .forTarget(target.id)
        .effective;
    _commitDraft(target, cur.copyWith(rules: normalized), isAdmin: isAdmin);
  }

  Future<void> _toggleManagementGuard(
    FirewallTargetSummary target,
    bool enable,
  ) async {
    if (!enable) {
      final typedName = await _confirmDisableGuardByName(target.name);
      if (!mounted || typedName == null) return;
      final latest = ref
          .read(firewallRulesetProvider)
          .forTarget(target.id)
          .effective;
      _commitDraft(
        target,
        latest.copyWith(
          managementGuard: latest.managementGuard.copyWith(enabled: false),
        ),
        isAdmin: true,
      );
      return;
    }
    final latest = ref
        .read(firewallRulesetProvider)
        .forTarget(target.id)
        .effective;
    _commitDraft(
      target,
      latest.copyWith(
        managementGuard: latest.managementGuard.copyWith(enabled: true),
      ),
      isAdmin: true,
    );
  }

  Future<String?> _confirmDisableGuardByName(String targetName) {
    return showAdaptiveFormSheet<String>(
      context: context,
      title: 'Desativar Proteção Anti-Lockout?',
      subtitle:
          'Ação crítica: você pode perder acesso permanente a este equipamento.',
      maxWidth: 480,
      builder: (_) => _ConfirmDisableGuardBody(targetName: targetName),
    );
  }

  Future<void> _discardDraft(FirewallTargetSummary target) async {
    final ok = await showConfirmActionDialog(
      context: context,
      title: 'Descartar alterações não aplicadas?',
      message: 'Todas as edições no rascunho de ${target.name} serão perdidas.',
      confirmLabel: 'Descartar',
      tone: SemanticTone.warning,
    );
    if (!mounted || !ok) return;
    ref.read(firewallRulesetProvider.notifier).discardDraft(target.id);
  }

  Future<void> _reviewAndApply(FirewallTargetSummary target) async {
    final isAdmin = ref.read(authProvider).isAdmin;
    final notifier = ref.read(firewallRulesetProvider.notifier);
    final plan = await withDeviceAccess<FirewallApplyPlan?>(
      context: context,
      ref: ref,
      fallbackDeviceId: target.deviceId,
      deviceName: target.name,
      actionLabel: 'Gerar prévia e dry-run',
      action: () => notifier.planChanges(
        target.id,
        simulationOnly: !isAdmin,
        rethrowMissingCredential: true,
      ),
    );
    if (!mounted) return;
    if (plan == null) {
      final err = ref.read(firewallRulesetProvider).forTarget(target.id).error;
      if (err != null && err.isNotEmpty) {
        ScaffoldMessenger.of(
          context,
        ).showSnackBar(SnackBar(content: Text(err)));
      }
      return;
    }

    final confirm = await showFirewallApplyPreviewSheet(
      context: context,
      target: target,
      plan: plan,
      canAdminApply: isAdmin,
    );
    if (!mounted || confirm == null) return;

    final receipt = await withDeviceAccess<FirewallApplyReceipt?>(
      context: context,
      ref: ref,
      fallbackDeviceId: target.deviceId,
      deviceName: target.name,
      actionLabel: 'Aplicar alterações de firewall',
      action: () => notifier.applyChanges(
        target.id,
        plan: plan,
        useCommitConfirm: confirm.useCommitConfirm,
        confirmTimeoutSecs: confirm.confirmTimeoutSecs,
        changeNote: confirm.changeNote,
        confirmDisableGuardTargetName: confirm.confirmDisableGuardTargetName,
        rethrowMissingCredential: true,
      ),
    );
    if (!mounted) return;
    if (receipt == null) {
      final err = ref.read(firewallRulesetProvider).forTarget(target.id).error;
      if (err != null && err.isNotEmpty) {
        ScaffoldMessenger.of(
          context,
        ).showSnackBar(SnackBar(content: Text(err)));
      }
    } else {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            receipt.autoRollbackArmed
                ? 'Alterações aplicadas com proteção anti-lockout (${receipt.remainingSecs}s). Confirme no banner do topo!'
                : 'Alterações aplicadas com sucesso em ${target.name}.',
          ),
        ),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final targetsState = ref.watch(firewallTargetsProvider);
    final target = targetsState.resolveSingleTarget();
    if (target == null) {
      return EmptyStateView(
        icon: Icons.rule_outlined,
        title: 'Nenhum alvo disponível',
        description:
            'Cadastre um servidor Debian, roteador OpenWrt ou MikroTik na Visão geral.',
        action: FilledButton(
          onPressed: () => context.go('/firewall'),
          child: const Text('Ir para Visão geral'),
        ),
      );
    }
    _ensureTargetLoaded(target);

    final auth = ref.watch(authProvider);
    final isAdmin = auth.isAdmin;
    final canEditOrSim = _canEditOrSimulate(auth);
    final rulesetState = ref
        .watch(firewallRulesetProvider)
        .forTarget(target.id);
    final trafficState = ref
        .watch(firewallTrafficProvider)
        .forTarget(target.id);
    final canonical = rulesetState.effective;

    final sortedRules = List<FirewallRule>.of(canonical.rules)
      ..sort((a, b) {
        if (a.isSystemGuard && !b.isSystemGuard) return -1;
        if (!a.isSystemGuard && b.isSystemGuard) return 1;
        return a.priority.compareTo(b.priority);
      });

    final q = _searchCtrl.text.trim().toLowerCase();
    final visibleRules = q.isEmpty
        ? sortedRules
        : sortedRules
              .where(
                (r) =>
                    r.name.toLowerCase().contains(q) ||
                    describeFirewallRule(r).toLowerCase().contains(q),
              )
              .toList(growable: false);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        FirewallTargetAlertsBanner(
          target: target,
          canAdmin: isAdmin,
          busy: targetsState.actionLoading || rulesetState.planning,
          onInspect: () => withDeviceAccess<bool>(
            context: context,
            ref: ref,
            fallbackDeviceId: target.deviceId,
            deviceName: target.name,
            actionLabel: 'Inspecionar firewall',
            action: () => ref
                .read(firewallTargetsProvider.notifier)
                .inspectTarget(target.id, rethrowMissingCredential: true),
          ),
          onImport: () => withDeviceAccess<bool>(
            context: context,
            ref: ref,
            fallbackDeviceId: target.deviceId,
            deviceName: target.name,
            actionLabel: 'Importar regras do equipamento',
            action: () => ref
                .read(firewallRulesetProvider.notifier)
                .importObserved(target.id, rethrowMissingCredential: true),
          ),
          onReapply: () => _reviewAndApply(target),
          onProbe: () => withDeviceAccess<FirewallProbeReport?>(
            context: context,
            ref: ref,
            fallbackDeviceId: target.deviceId,
            deviceName: target.name,
            actionLabel: 'Verificar ambiente do alvo',
            action: () => ref
                .read(firewallTargetsProvider.notifier)
                .probeTarget(target.id, rethrowMissingCredential: true),
          ),
          onOpenDeviceAccess: target.deviceId != null
              ? () => context.go('/devices/${target.deviceId}?tab=overview')
              : null,
        ),
        if (rulesetState.hasDraftChanges) ...<Widget>[
          const SizedBox(height: 10),
          NestedPanel(
            tone: rulesetState.simulationMode
                ? SemanticTone.secondary
                : SemanticTone.info,
            child: Wrap(
              spacing: 12,
              runSpacing: 8,
              crossAxisAlignment: WrapCrossAlignment.center,
              alignment: WrapAlignment.spaceBetween,
              children: <Widget>[
                Text(
                  rulesetState.simulationMode
                      ? 'Modo simulação (Operador): gere prévia e dry-run sem alterar o alvo.'
                      : 'Alterações pendentes no rascunho de ${target.name}.',
                  style: context.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w800,
                  ),
                ),
                Wrap(
                  spacing: 8,
                  runSpacing: 8,
                  children: <Widget>[
                    OutlinedButton(
                      onPressed: rulesetState.planning
                          ? null
                          : () => _discardDraft(target),
                      child: const Text('Descartar'),
                    ),
                    FilledButton.icon(
                      onPressed: rulesetState.planning
                          ? null
                          : () => _reviewAndApply(target),
                      icon: rulesetState.planning
                          ? const SizedBox(
                              width: 16,
                              height: 16,
                              child: CircularProgressIndicator(strokeWidth: 2),
                            )
                          : const Icon(Icons.difference_outlined, size: 18),
                      label: Text(
                        isAdmin
                            ? 'Revisar e aplicar'
                            : 'Simular prévia e dry-run',
                      ),
                    ),
                  ],
                ),
              ],
            ),
          ),
        ],
        const SizedBox(height: 12),
        if (rulesetState.error != null) ...<Widget>[
          InlineErrorPanel(
            message: rulesetState.error!,
            onRetry: () => ref
                .read(firewallRulesetProvider.notifier)
                .fetchRevisions(target.id),
          ),
          const SizedBox(height: 12),
        ],
        // Seletor Modo Básico | Avançado + ação de prévia direta
        Wrap(
          spacing: 10,
          runSpacing: 8,
          crossAxisAlignment: WrapCrossAlignment.center,
          alignment: WrapAlignment.spaceBetween,
          children: <Widget>[
            SegmentedButton<String>(
              showSelectedIcon: false,
              selected: <String>{_mode},
              onSelectionChanged: (sel) => setState(() => _mode = sel.first),
              segments: const <ButtonSegment<String>>[
                ButtonSegment<String>(
                  value: 'basic',
                  icon: Icon(Icons.auto_fix_high_outlined, size: 16),
                  label: Text('Modo Básico'),
                ),
                ButtonSegment<String>(
                  value: 'advanced',
                  icon: Icon(Icons.tune, size: 16),
                  label: Text('Modo Avançado'),
                ),
              ],
            ),
            Wrap(
              spacing: 8,
              runSpacing: 8,
              children: <Widget>[
                if (canEditOrSim)
                  OutlinedButton.icon(
                    onPressed: rulesetState.planning
                        ? null
                        : () => _reviewAndApply(target),
                    icon: const Icon(Icons.fact_check_outlined, size: 18),
                    label: Text(
                      isAdmin ? 'Prévia e Dry-Run' : 'Simular Dry-Run',
                    ),
                  ),
                if (canEditOrSim && _mode == 'advanced')
                  FilledButton.icon(
                    onPressed: () => _openRuleForm(target),
                    icon: const Icon(Icons.add, size: 18),
                    label: const Text('Nova regra'),
                  ),
              ],
            ),
          ],
        ),
        const SizedBox(height: 14),
        if (_mode == 'basic')
          _buildBasicMode(
            context,
            target: target,
            rules: visibleRules,
            trafficState: trafficState,
            canEditOrSim: canEditOrSim,
            isAdmin: isAdmin,
          )
        else
          _buildAdvancedMode(
            context,
            target: target,
            canonical: canonical,
            allSortedRules: sortedRules,
            rules: visibleRules,
            rulesetState: rulesetState,
            trafficState: trafficState,
            canEditOrSim: canEditOrSim,
            isAdmin: isAdmin,
          ),
      ],
    );
  }

  Widget _buildBasicMode(
    BuildContext context, {
    required FirewallTargetSummary target,
    required List<FirewallRule> rules,
    required FirewallTrafficTargetState trafficState,
    required bool canEditOrSim,
    required bool isAdmin,
  }) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (canEditOrSim) ...<Widget>[
          ResponsiveGrid(
            xs: 1,
            sm: 2,
            lg: 4,
            children: <Widget>[
              ChoiceCard(
                title: 'Liberar porta',
                subtitle: 'HTTPS, SSH, VPN ou serviço personalizado.',
                icon: Icons.lock_open_outlined,
                tone: SemanticTone.success,
                onTap: () => _runAllowPortWizard(target),
              ),
              ChoiceCard(
                title: 'Bloquear IP / país',
                subtitle: 'Bloqueio rápido O(1) ou regra persistente.',
                icon: Icons.block,
                tone: SemanticTone.error,
                onTap: () => _runBlockWizard(target),
              ),
              ChoiceCard(
                title: 'Redirecionar porta',
                subtitle: 'Port Forward (NAT) + Hairpin NAT.',
                icon: Icons.alt_route,
                tone: SemanticTone.info,
                enabled: target.capabilities.supportsNatPortForward,
                onTap: () => _runPortForwardWizard(target),
              ),
              ChoiceCard(
                title: 'Modelos prontos',
                subtitle: '6 presets seguros revisáveis em rascunho.',
                icon: Icons.auto_fix_high_outlined,
                tone: SemanticTone.primary,
                onTap: () => _runPresets(target),
              ),
            ],
          ),
          const SizedBox(height: 16),
        ],
        UnifiedFilterBar(
          searchController: _searchCtrl,
          searchHint: 'Buscar regra por nome, porta, IP ou zona...',
          onSearchChanged: (_) => setState(() {}),
        ),
        const SizedBox(height: 12),
        if (rules.isEmpty)
          const EmptyStateView(
            icon: Icons.rule_outlined,
            title: 'Nenhuma regra cadastrada neste alvo',
            description:
                'Use um dos assistentes acima ou importe as regras atuais do equipamento.',
          )
        else
          Column(
            children: <Widget>[
              for (final rule in rules) ...<Widget>[
                _BasicRuleCard(
                  rule: rule,
                  hitSummary: target.capabilities.supportsRuleCounters
                      ? trafficState.hitForRule(rule.id)
                      : null,
                  canEdit: canEditOrSim && !rule.isSystemGuard,
                  onToggle: (nextEnabled) {
                    final cur = ref
                        .read(firewallRulesetProvider)
                        .forTarget(target.id)
                        .effective;
                    _commitDraft(
                      target,
                      cur.copyWith(
                        rules: cur.rules
                            .map(
                              (r) => r.id == rule.id
                                  ? r.copyWith(enabled: nextEnabled)
                                  : r,
                            )
                            .toList(growable: false),
                      ),
                      isAdmin: isAdmin,
                    );
                  },
                  onEdit: () => _openRuleForm(target, existing: rule),
                  onDelete: () => _deleteRule(target, rule),
                ),
                const SizedBox(height: 8),
              ],
            ],
          ),
      ],
    );
  }

  Widget _buildAdvancedMode(
    BuildContext context, {
    required FirewallTargetSummary target,
    required CanonicalRuleset canonical,
    required List<FirewallRule> allSortedRules,
    required List<FirewallRule> rules,
    required FirewallTargetRulesetState rulesetState,
    required FirewallTrafficTargetState trafficState,
    required bool canEditOrSim,
    required bool isAdmin,
  }) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        AppTabBar(
          selectedIndex: _advancedSection,
          onSelected: (i) => setState(() => _advancedSection = i),
          tabs: <AppTabItem>[
            AppTabItem(
              label: 'Regras de filtro',
              icon: Icons.table_rows_outlined,
              count: canonical.rules.length,
            ),
            AppTabItem(
              label: 'NAT / Port Forward',
              icon: Icons.alt_route,
              count: canonical.natRules.length,
            ),
            const AppTabItem(
              label: 'Políticas e Anti-Lockout',
              icon: Icons.security_outlined,
            ),
            const AppTabItem(label: 'Ruleset gerado', icon: Icons.code),
          ],
        ),
        const SizedBox(height: 12),
        if (_advancedSection == 0)
          _buildAdvancedRulesList(
            context,
            target: target,
            allSortedRules: allSortedRules,
            rules: rules,
            trafficState: trafficState,
            canEditOrSim: canEditOrSim,
            isAdmin: isAdmin,
          )
        else if (_advancedSection == 1)
          _buildNatSection(
            context,
            target: target,
            canonical: canonical,
            canEditOrSim: canEditOrSim,
            isAdmin: isAdmin,
          )
        else if (_advancedSection == 2)
          _buildPoliciesAndGuardSection(
            context,
            target: target,
            canonical: canonical,
            canEditOrSim: canEditOrSim,
            isAdmin: isAdmin,
          )
        else
          SectionCard(
            title: 'Ruleset nativo gerado',
            subtitle:
                '${target.driverKind.label} · ${target.capabilities.artifactFormat.label}',
            icon: Icons.code,
            trailing: canEditOrSim
                ? OutlinedButton.icon(
                    onPressed: rulesetState.planning
                        ? null
                        : () => withDeviceAccess<FirewallApplyPlan?>(
                            context: context,
                            ref: ref,
                            fallbackDeviceId: target.deviceId,
                            deviceName: target.name,
                            actionLabel: 'Compilar prévia do ruleset',
                            action: () => ref
                                .read(firewallRulesetProvider.notifier)
                                .planChanges(
                                  target.id,
                                  simulationOnly: !isAdmin,
                                  rethrowMissingCredential: true,
                                ),
                          ),
                    icon: const Icon(Icons.refresh, size: 16),
                    label: const Text('Compilar prévia'),
                  )
                : null,
            child: FirewallRulesetDiffViewer(
              artifacts:
                  rulesetState.lastPlan?.renderedArtifacts ??
                  const <RenderedFirewallArtifact>[],
              warnings:
                  rulesetState.lastPlan?.warnings ?? const <DriverDiagnostic>[],
              blockers:
                  rulesetState.lastPlan?.blockers ?? const <DriverDiagnostic>[],
            ),
          ),
      ],
    );
  }

  Widget _buildAdvancedRulesList(
    BuildContext context, {
    required FirewallTargetSummary target,
    required List<FirewallRule> allSortedRules,
    required List<FirewallRule> rules,
    required FirewallTrafficTargetState trafficState,
    required bool canEditOrSim,
    required bool isAdmin,
  }) {
    return SectionCard(
      title: 'Tabela de regras (ordem de prioridade)',
      subtitle:
          'Prioridade menor é avaliada primeiro; use ↑ / ↓ para reordenar com teclado.',
      icon: Icons.table_rows_outlined,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          UnifiedFilterBar(
            searchController: _searchCtrl,
            searchHint: 'Filtrar regras...',
            onSearchChanged: (_) => setState(() {}),
          ),
          const SizedBox(height: 10),
          if (rules.isEmpty)
            const EmptyStateView(
              icon: Icons.rule_outlined,
              title: 'Nenhuma regra encontrada',
            )
          else
            Column(
              children: <Widget>[
                for (var i = 0; i < rules.length; i++) ...<Widget>[
                  _AdvancedRuleRow(
                    rule: rules[i],
                    hitSummary: target.capabilities.supportsRuleCounters
                        ? trafficState.hitForRule(rules[i].id)
                        : null,
                    canEdit: canEditOrSim && !rules[i].isSystemGuard,
                    canMoveUp:
                        i > 0 &&
                        !rules[i].isSystemGuard &&
                        !rules[i - 1].isSystemGuard,
                    canMoveDown:
                        i < rules.length - 1 &&
                        !rules[i].isSystemGuard &&
                        !rules[i + 1].isSystemGuard,
                    onMoveUp: () =>
                        _moveRulePriority(target, allSortedRules, rules, i, -1),
                    onMoveDown: () =>
                        _moveRulePriority(target, allSortedRules, rules, i, 1),
                    onEdit: () => _openRuleForm(target, existing: rules[i]),
                    onDelete: () => _deleteRule(target, rules[i]),
                  ),
                  const SizedBox(height: 6),
                ],
              ],
            ),
        ],
      ),
    );
  }

  Widget _buildNatSection(
    BuildContext context, {
    required FirewallTargetSummary target,
    required CanonicalRuleset canonical,
    required bool canEditOrSim,
    required bool isAdmin,
  }) {
    return SectionCard(
      title: 'NAT e Redirecionamentos',
      subtitle: 'Port Forward (DNAT), Masquerade e SNAT.',
      icon: Icons.alt_route,
      trailing: canEditOrSim && target.capabilities.supportsNatPortForward
          ? FilledButton.tonalIcon(
              onPressed: () => _runPortForwardWizard(target),
              icon: const Icon(Icons.add, size: 18),
              label: const Text('Novo Port Forward'),
            )
          : null,
      child: canonical.natRules.isEmpty
          ? const EmptyStateView(
              icon: Icons.alt_route,
              title: 'Nenhuma regra NAT cadastrada',
            )
          : Column(
              children: <Widget>[
                for (final nat in canonical.natRules) ...<Widget>[
                  NestedPanel(
                    child: Row(
                      children: <Widget>[
                        Expanded(
                          child: Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: <Widget>[
                              Wrap(
                                spacing: 8,
                                runSpacing: 4,
                                crossAxisAlignment: WrapCrossAlignment.center,
                                children: <Widget>[
                                  Text(
                                    nat.name,
                                    style: context.textTheme.titleSmall
                                        ?.copyWith(fontWeight: FontWeight.w700),
                                  ),
                                  SemanticChip(
                                    label: nat.kind.toUpperCase(),
                                    tone: SemanticTone.info,
                                    compact: true,
                                  ),
                                  if (nat.reflection)
                                    const SemanticChip(
                                      label: 'Hairpin NAT',
                                      tone: SemanticTone.secondary,
                                      compact: true,
                                    ),
                                ],
                              ),
                              const SizedBox(height: 4),
                              Text(
                                '${(nat.srcZone ?? 'wan').toUpperCase()} :${nat.externalPort ?? '*'} (${nat.proto.toUpperCase()})'
                                ' → ${(nat.destZone ?? 'lan').toUpperCase()} ${nat.internalIp ?? ''}:${nat.internalPort ?? ''}',
                                style: context.textTheme.bodySmall?.copyWith(
                                  fontFamily: 'monospace',
                                ),
                              ),
                            ],
                          ),
                        ),
                        if (canEditOrSim)
                          IconButton(
                            tooltip: 'Remover regra NAT',
                            onPressed: () => _commitDraft(
                              target,
                              canonical.copyWith(
                                natRules: canonical.natRules
                                    .where((n) => n.id != nat.id)
                                    .toList(growable: false),
                              ),
                              isAdmin: isAdmin,
                            ),
                            icon: Icon(
                              Icons.delete_outline,
                              color: context.semanticColors.error,
                            ),
                          ),
                      ],
                    ),
                  ),
                  const SizedBox(height: 8),
                ],
              ],
            ),
    );
  }

  Widget _buildPoliciesAndGuardSection(
    BuildContext context, {
    required FirewallTargetSummary target,
    required CanonicalRuleset canonical,
    required bool canEditOrSim,
    required bool isAdmin,
  }) {
    final defaults = canonical.defaults;
    final guard = canonical.managementGuard;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        SectionCard(
          title: 'Políticas padrão',
          subtitle: 'Ação aplicada quando nenhuma regra específica casa.',
          icon: Icons.policy_outlined,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              ResponsiveFieldRow(
                children: <Widget>[
                  _PolicyDropdown(
                    label: 'Entrada (INPUT)',
                    value: defaults.input,
                    enabled: canEditOrSim,
                    onChanged: (v) => _commitDraft(
                      target,
                      canonical.copyWith(defaults: defaults.copyWith(input: v)),
                      isAdmin: isAdmin,
                    ),
                  ),
                  _PolicyDropdown(
                    label: 'Encaminhamento (FORWARD)',
                    value: defaults.forward,
                    enabled: canEditOrSim,
                    onChanged: (v) => _commitDraft(
                      target,
                      canonical.copyWith(
                        defaults: defaults.copyWith(forward: v),
                      ),
                      isAdmin: isAdmin,
                    ),
                  ),
                  _PolicyDropdown(
                    label: 'Saída (OUTPUT)',
                    value: defaults.output,
                    enabled: canEditOrSim,
                    onChanged: (v) => _commitDraft(
                      target,
                      canonical.copyWith(
                        defaults: defaults.copyWith(output: v),
                      ),
                      isAdmin: isAdmin,
                    ),
                  ),
                ],
              ),
              const SizedBox(height: 10),
              SwitchListTile(
                value: defaults.synFlood,
                onChanged: canEditOrSim
                    ? (v) => _commitDraft(
                        target,
                        canonical.copyWith(
                          defaults: defaults.copyWith(synFlood: v),
                        ),
                        isAdmin: isAdmin,
                      )
                    : null,
                contentPadding: EdgeInsets.zero,
                title: const Text('Proteção contra SYN Flood'),
              ),
              SwitchListTile(
                value: defaults.dropInvalid,
                onChanged: canEditOrSim
                    ? (v) => _commitDraft(
                        target,
                        canonical.copyWith(
                          defaults: defaults.copyWith(dropInvalid: v),
                        ),
                        isAdmin: isAdmin,
                      )
                    : null,
                contentPadding: EdgeInsets.zero,
                title: const Text('Descartar pacotes inválidos (INVALID)'),
              ),
              SwitchListTile(
                value: defaults.ipv6,
                onChanged: (canEditOrSim && target.capabilities.supportsIpv6)
                    ? (v) => _commitDraft(
                        target,
                        canonical.copyWith(
                          defaults: defaults.copyWith(ipv6: v),
                        ),
                        isAdmin: isAdmin,
                      )
                    : null,
                contentPadding: EdgeInsets.zero,
                title: const Text('Gerenciar IPv6'),
              ),
            ],
          ),
        ),
        const SizedBox(height: 12),
        SectionCard(
          title: 'Proteção Anti-Lockout (ManagementGuard · prioridade -1000)',
          subtitle:
              'Preserva SSH, gerência, VPN e egresso do agente antes de qualquer regra.',
          icon: Icons.verified_user_outlined,
          iconTone: guard.enabled ? SemanticTone.success : SemanticTone.error,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              SwitchListTile(
                value: guard.enabled,
                onChanged: isAdmin
                    ? (v) => _toggleManagementGuard(target, v)
                    : null,
                contentPadding: EdgeInsets.zero,
                title: const Text('Manter Proteção Anti-Lockout ativa'),
                subtitle: Text(
                  isAdmin
                      ? 'Desativar exige digitar o nome exato do alvo.'
                      : 'Apenas administradores podem alterar o Anti-Lockout.',
                ),
              ),
              KeyValueRow(
                label: 'Portas SSH protegidas',
                value: guard.sshPorts.map((p) => ':$p').join(', '),
                monospace: true,
              ),
              KeyValueRow(
                label: 'CIDRs de gerência',
                value: guard.managementCidrs.isEmpty
                    ? 'Automático (origem SSH/VPN/central)'
                    : guard.managementCidrs.join(', '),
                monospace: guard.managementCidrs.isNotEmpty,
              ),
              KeyValueRow(
                label: 'Egresso do agente e conexões estabelecidas',
                value:
                    '${guard.preserveAgentEgress ? 'Agente preservado' : 'Não preservado'} · '
                    '${guard.preserveEstablished ? 'ESTABLISHED preservado' : 'ESTABLISHED não preservado'}',
              ),
            ],
          ),
        ),
      ],
    );
  }
}

class _ConfirmDisableGuardBody extends StatefulWidget {
  const _ConfirmDisableGuardBody({required this.targetName});

  final String targetName;

  @override
  State<_ConfirmDisableGuardBody> createState() =>
      _ConfirmDisableGuardBodyState();
}

class _ConfirmDisableGuardBodyState extends State<_ConfirmDisableGuardBody> {
  final TextEditingController _ctrl = TextEditingController();

  @override
  void dispose() {
    _ctrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final matches = _ctrl.text.trim() == widget.targetName;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        NestedPanel(
          tone: SemanticTone.error,
          child: Text(
            'Digite o nome exato "${widget.targetName}" para confirmar que deseja '
            'desativar a proteção automática de SSH, conexões estabelecidas e agente.',
            style: context.textTheme.bodySmall?.copyWith(
              color: context.semanticColors.onErrorContainer,
              fontWeight: FontWeight.w700,
            ),
          ),
        ),
        const SizedBox(height: 12),
        TextField(
          controller: _ctrl,
          onChanged: (_) => setState(() {}),
          decoration: InputDecoration(
            labelText: 'Nome do alvo',
            hintText: widget.targetName,
          ),
        ),
        const SizedBox(height: 16),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 8,
          children: <Widget>[
            TextButton(
              onPressed: () => Navigator.of(context).pop(),
              child: const Text('Cancelar'),
            ),
            FilledButton(
              style: FilledButton.styleFrom(
                backgroundColor: context.semanticColors.error,
                foregroundColor: context.semanticColors.onError,
              ),
              onPressed: matches
                  ? () => Navigator.of(context).pop(_ctrl.text.trim())
                  : null,
              child: const Text('Desativar proteção'),
            ),
          ],
        ),
      ],
    );
  }
}

class _PolicyDropdown extends StatelessWidget {
  const _PolicyDropdown({
    required this.label,
    required this.value,
    required this.enabled,
    required this.onChanged,
  });

  final String label;
  final String value;
  final bool enabled;
  final ValueChanged<String> onChanged;

  @override
  Widget build(BuildContext context) {
    final safeValue = const <String>['accept', 'drop', 'reject'].contains(value)
        ? value
        : 'drop';
    return AppDropdownFormField<String>(
      key: ValueKey<String>('$label-$safeValue'),
      initialValue: safeValue,
      decoration: InputDecoration(labelText: label),
      items: const <DropdownMenuItem<String>>[
        DropdownMenuItem(value: 'drop', child: Text('Bloquear (drop)')),
        DropdownMenuItem(value: 'reject', child: Text('Rejeitar (reject)')),
        DropdownMenuItem(value: 'accept', child: Text('Permitir (accept)')),
      ],
      onChanged: enabled
          ? (v) {
              if (v != null) onChanged(v);
            }
          : null,
    );
  }
}

class _BasicRuleCard extends StatelessWidget {
  const _BasicRuleCard({
    required this.rule,
    required this.hitSummary,
    required this.canEdit,
    required this.onToggle,
    required this.onEdit,
    required this.onDelete,
  });

  final FirewallRule rule;
  final FirewallRuleHitSummary? hitSummary;
  final bool canEdit;
  final ValueChanged<bool> onToggle;
  final VoidCallback onEdit;
  final VoidCallback onDelete;

  @override
  Widget build(BuildContext context) {
    final hits = hitSummary?.packets ?? rule.hits;
    final bytes = hitSummary?.bytes ?? rule.bytes;
    final isUnused = hitSummary != null && hitSummary!.isUnused;

    return SectionCard(
      padding: const EdgeInsets.all(14),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Row(
            children: <Widget>[
              if (rule.isSystemGuard) ...<Widget>[
                Tooltip(
                  message:
                      'Proteção Anti-Lockout do sistema — editável apenas em Políticas e Proteção.',
                  child: Icon(
                    Icons.lock_outline,
                    size: 18,
                    color: context.semanticColors.info,
                  ),
                ),
                const SizedBox(width: 8),
              ],
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Wrap(
                      spacing: 6,
                      runSpacing: 4,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      children: <Widget>[
                        Text(
                          rule.name,
                          style: context.textTheme.titleSmall?.copyWith(
                            fontWeight: FontWeight.w800,
                          ),
                        ),
                        SemanticChip(
                          label: ruleActionLabel(rule.action),
                          tone: verdictTone(rule.action),
                          compact: true,
                        ),
                        SemanticChip(
                          label: ruleOriginLabel(rule.origin),
                          tone: ruleOriginTone(rule.origin),
                          compact: true,
                        ),
                      ],
                    ),
                    const SizedBox(height: 4),
                    Text(
                      describeFirewallRule(rule),
                      style: context.textTheme.bodySmall?.copyWith(
                        color: context.colorScheme.onSurfaceVariant,
                      ),
                    ),
                  ],
                ),
              ),
              Switch(value: rule.enabled, onChanged: canEdit ? onToggle : null),
            ],
          ),
          const SizedBox(height: 8),
          Wrap(
            spacing: 12,
            runSpacing: 6,
            crossAxisAlignment: WrapCrossAlignment.center,
            alignment: WrapAlignment.spaceBetween,
            children: <Widget>[
              Wrap(
                spacing: 8,
                runSpacing: 4,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  Text(
                    '${formatCompactCount(hits)} acertos · ${formatBytes(bytes)}',
                    style: context.textTheme.bodySmall?.copyWith(
                      fontWeight: FontWeight.w600,
                      color: context.colorScheme.onSurfaceVariant,
                    ),
                  ),
                  if (isUnused)
                    const SemanticChip(
                      label: 'Sem acertos (14 d)',
                      tone: SemanticTone.secondary,
                      compact: true,
                    ),
                ],
              ),
              if (canEdit)
                Wrap(
                  spacing: 4,
                  children: <Widget>[
                    TextButton.icon(
                      onPressed: onEdit,
                      icon: const Icon(Icons.edit_outlined, size: 16),
                      label: const Text('Editar'),
                    ),
                    TextButton.icon(
                      onPressed: onDelete,
                      style: TextButton.styleFrom(
                        foregroundColor: context.semanticColors.error,
                      ),
                      icon: const Icon(Icons.delete_outline, size: 16),
                      label: const Text('Remover'),
                    ),
                  ],
                ),
            ],
          ),
        ],
      ),
    );
  }
}

class _AdvancedRuleRow extends StatelessWidget {
  const _AdvancedRuleRow({
    required this.rule,
    required this.hitSummary,
    required this.canEdit,
    required this.canMoveUp,
    required this.canMoveDown,
    required this.onMoveUp,
    required this.onMoveDown,
    required this.onEdit,
    required this.onDelete,
  });

  final FirewallRule rule;
  final FirewallRuleHitSummary? hitSummary;
  final bool canEdit;
  final bool canMoveUp;
  final bool canMoveDown;
  final VoidCallback onMoveUp;
  final VoidCallback onMoveDown;
  final VoidCallback onEdit;
  final VoidCallback onDelete;

  @override
  Widget build(BuildContext context) {
    final hits = hitSummary?.packets ?? rule.hits;
    return NestedPanel(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
      child: Wrap(
        spacing: 10,
        runSpacing: 6,
        crossAxisAlignment: WrapCrossAlignment.center,
        alignment: WrapAlignment.spaceBetween,
        children: <Widget>[
          Row(
            mainAxisSize: MainAxisSize.min,
            children: <Widget>[
              SemanticChip(
                label: '#${rule.priority}',
                tone: rule.isSystemGuard
                    ? SemanticTone.info
                    : SemanticTone.secondary,
                compact: true,
              ),
              const SizedBox(width: 8),
              SemanticChip(
                label: rule.direction.toUpperCase(),
                tone: SemanticTone.primary,
                compact: true,
              ),
              const SizedBox(width: 6),
              SemanticChip(
                label: ruleActionLabel(rule.action),
                tone: verdictTone(rule.action),
                compact: true,
              ),
              const SizedBox(width: 8),
              ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 420),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      rule.name,
                      overflow: TextOverflow.ellipsis,
                      style: context.textTheme.titleSmall?.copyWith(
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    Text(
                      '${describeServiceMatch(rule.service)} · ${formatCompactCount(hits)} hits',
                      overflow: TextOverflow.ellipsis,
                      style: context.textTheme.bodySmall?.copyWith(
                        color: context.colorScheme.onSurfaceVariant,
                      ),
                    ),
                  ],
                ),
              ),
            ],
          ),
          if (canEdit)
            Row(
              mainAxisSize: MainAxisSize.min,
              children: <Widget>[
                IconButton(
                  tooltip: 'Subir prioridade',
                  onPressed: canMoveUp ? onMoveUp : null,
                  icon: const Icon(Icons.arrow_upward, size: 17),
                ),
                IconButton(
                  tooltip: 'Descer prioridade',
                  onPressed: canMoveDown ? onMoveDown : null,
                  icon: const Icon(Icons.arrow_downward, size: 17),
                ),
                IconButton(
                  tooltip: 'Editar regra',
                  onPressed: onEdit,
                  icon: const Icon(Icons.edit_outlined, size: 17),
                ),
                IconButton(
                  tooltip: 'Remover regra',
                  onPressed: onDelete,
                  icon: Icon(
                    Icons.delete_outline,
                    size: 17,
                    color: context.semanticColors.error,
                  ),
                ),
              ],
            ),
        ],
      ),
    );
  }
}
