import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_add_target_sheet.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_commit_confirm_banner.dart';
import 'package:netmonitor_app/shared/device_access/device_access.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Abas do módulo Firewall (`/firewall/*`).
enum FirewallTab {
  overview('/firewall', 'Visão geral', Icons.dashboard_outlined, false),
  traffic('/firewall/traffic', 'Tráfego ao vivo', Icons.hub_outlined, true),
  rules('/firewall/rules', 'Regras', Icons.rule_outlined, true),
  objects(
    '/firewall/objects',
    'Zonas e objetos',
    Icons.category_outlined,
    true,
  ),
  alerts('/firewall/alerts', 'Ameaças', Icons.gpp_maybe_outlined, false),
  history('/firewall/history', 'Revisões', Icons.history, true);

  const FirewallTab(
    this.path,
    this.label,
    this.icon,
    this.requiresSingleTarget,
  );

  final String path;
  final String label;
  final IconData icon;
  final bool requiresSingleTarget;
}

/// Layout compartilhado de todas as sub-páginas `/firewall/*` (espelha `DockerLayoutScaffold`).
class FirewallLayoutScaffold extends ConsumerStatefulWidget {
  const FirewallLayoutScaffold({
    super.key,
    required this.activeTab,
    required this.child,
    this.targetQueryParam,
    this.deviceIdQueryParam,
  });

  final FirewallTab activeTab;
  final Widget child;
  final String? targetQueryParam;
  final String? deviceIdQueryParam;

  @override
  ConsumerState<FirewallLayoutScaffold> createState() =>
      _FirewallLayoutScaffoldState();
}

class _FirewallLayoutScaffoldState
    extends ConsumerState<FirewallLayoutScaffold> {
  @override
  void initState() {
    super.initState();
    Future<void>.microtask(_bootstrap);
  }

  @override
  void didUpdateWidget(covariant FirewallLayoutScaffold oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.targetQueryParam != widget.targetQueryParam ||
        oldWidget.deviceIdQueryParam != widget.deviceIdQueryParam ||
        oldWidget.activeTab != widget.activeTab) {
      Future<void>.microtask(_syncSelection);
    }
  }

  Future<void> _bootstrap() async {
    if (!mounted) return;
    final parsedId = parseIntOrNull(widget.targetQueryParam);
    final notifier = ref.read(firewallTargetsProvider.notifier);
    final current = ref.read(firewallTargetsProvider);
    if (!current.loaded && !current.loading) {
      await notifier.fetchTargets(preferredTargetId: parsedId);
    }
    if (!mounted) return;
    _syncSelection();
  }

  void _replaceTargetQueryParam(int targetId, {bool removeDeviceId = false}) {
    final router = GoRouter.maybeOf(context);
    if (router == null) return;
    final currentUri = router.routeInformationProvider.value.uri;
    final mergedParams = Map<String, String>.of(currentUri.queryParameters)
      ..['target'] = '$targetId';
    if (removeDeviceId) {
      mergedParams.remove('deviceId');
    }
    context.go(
      Uri(
        path: widget.activeTab.path,
        queryParameters: mergedParams,
      ).toString(),
    );
  }

  FirewallTargetSummary? _resolveExplicitTarget(FirewallTargetsState state) {
    final requested = parseIntOrNull(widget.targetQueryParam);
    if (requested != null) {
      final byId = state.targetById(requested);
      if (byId != null) return byId;
    }
    final requestedDeviceId = parseIntOrNull(widget.deviceIdQueryParam);
    if (requestedDeviceId != null) {
      return state.targetForDevice(requestedDeviceId);
    }
    return null;
  }

  void _syncSelection() {
    if (!mounted) return;
    final state = ref.read(firewallTargetsProvider);
    final notifier = ref.read(firewallTargetsProvider.notifier);
    final requested = parseIntOrNull(widget.targetQueryParam);
    final requestedDeviceId = parseIntOrNull(widget.deviceIdQueryParam);

    if (requested != null && state.targetById(requested) != null) {
      if (state.selectedTargetId != requested) {
        notifier.selectTarget(requested);
      }
      return;
    }

    if (requestedDeviceId != null) {
      final byDevice = state.targetForDevice(requestedDeviceId);
      if (byDevice != null) {
        if (state.selectedTargetId != byDevice.id) {
          notifier.selectTarget(byDevice.id);
        }
        _replaceTargetQueryParam(byDevice.id, removeDeviceId: true);
        return;
      }
    }

    if (widget.activeTab.requiresSingleTarget) {
      final resolved = state.resolveSingleTarget(preferredId: requested);
      if (resolved != null) {
        if (state.selectedTargetId != resolved.id) {
          notifier.selectTarget(resolved.id);
        }
        final currentQuery = widget.targetQueryParam;
        if (currentQuery != '${resolved.id}') {
          _replaceTargetQueryParam(resolved.id);
        }
      }
    } else if (requested == null && widget.targetQueryParam == null) {
      // Mantém seleção atual ou "Todos os alvos" em Visão geral / Ameaças.
    }
  }

  void _navigateTab(FirewallTab tab) {
    final st = ref.read(firewallTargetsProvider);
    if (tab.requiresSingleTarget) {
      final resolved = st.resolveSingleTarget();
      if (resolved != null) {
        ref.read(firewallTargetsProvider.notifier).selectTarget(resolved.id);
        context.go('${tab.path}?target=${resolved.id}');
        return;
      }
    }
    final suffix = st.targetQuerySuffix;
    context.go('${tab.path}$suffix');
  }

  void _onTargetChanged(int? nextId) {
    ref.read(firewallTargetsProvider.notifier).selectTarget(nextId);
    if (nextId == null) {
      context.go(widget.activeTab.path);
    } else {
      context.go('${widget.activeTab.path}?target=$nextId');
    }
  }

  Future<void> _openAddTarget() async {
    final created = await showFirewallAddTargetSheet(context);
    if (!mounted || created == null) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(content: Text('Alvo "${created.name}" adicionado ao Firewall.')),
    );
    context.go('/firewall/rules?target=${created.id}');
  }

  Future<void> _confirmTx(FirewallTargetSummary target) async {
    final tx = target.pendingTx;
    if (tx == null) return;
    final ok = await withDeviceAccess<bool>(
      context: context,
      ref: ref,
      fallbackDeviceId: target.deviceId,
      deviceName: target.name,
      actionLabel: 'Confirmar alterações de firewall',
      action: () => ref
          .read(firewallRulesetProvider.notifier)
          .confirmTransaction(
            target.id,
            tx.transactionId,
            rethrowMissingCredential: true,
          ),
    );
    if (!mounted || ok == null) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          ok
              ? 'Alterações confirmadas em ${target.name}.'
              : ref.read(firewallRulesetProvider).forTarget(target.id).error ??
                    'Erro ao confirmar alterações.',
        ),
      ),
    );
  }

  Future<void> _rollbackTx(FirewallTargetSummary target) async {
    final tx = target.pendingTx;
    if (tx == null) return;
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Reverter alterações agora?',
      message:
          'O equipamento ${target.name} restaurará imediatamente a revisão anterior '
          'e seu rascunho local ficará preservado para ajustes.',
      confirmLabel: 'Reverter agora',
      tone: SemanticTone.error,
    );
    if (!mounted || !confirmed) return;
    final ok = await withDeviceAccess<bool>(
      context: context,
      ref: ref,
      fallbackDeviceId: target.deviceId,
      deviceName: target.name,
      actionLabel: 'Reverter alterações de firewall',
      action: () => ref
          .read(firewallRulesetProvider.notifier)
          .rollbackTransaction(
            target.id,
            tx.transactionId,
            rethrowMissingCredential: true,
          ),
    );
    if (!mounted || ok == null) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          ok
              ? 'Firewall revertido com segurança em ${target.name}.'
              : ref.read(firewallRulesetProvider).forTarget(target.id).error ??
                    'Erro ao reverter alterações.',
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final targetsState = ref.watch(firewallTargetsProvider);
    final auth = ref.watch(authProvider);
    final isAdmin = auth.isAdmin;
    final role = auth.user?.role;
    final isCompact = MediaQuery.sizeOf(context).width < 600;
    final allowAllOption = !widget.activeTab.requiresSingleTarget;

    final int? dropdownValue;
    if (allowAllOption) {
      dropdownValue =
          targetsState.selectedTargetId != null &&
              targetsState.targets.any(
                (t) => t.id == targetsState.selectedTargetId,
              )
          ? targetsState.selectedTargetId
          : null;
    } else {
      dropdownValue = targetsState.resolveSingleTarget()?.id;
    }

    final dropdownItems = <DropdownMenuItem<int?>>[
      if (allowAllOption)
        DropdownMenuItem<int?>(
          value: null,
          child: Text('Todos os alvos (${targetsState.targets.length})'),
        ),
      for (final t in targetsState.targets)
        DropdownMenuItem<int?>(
          value: t.id,
          child: Row(
            children: <Widget>[
              Icon(
                Icons.circle,
                size: 9,
                color: t.isOnline
                    ? context.semanticColors.success
                    : context.semanticColors.error,
              ),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  '${t.name} (${t.driverKind.shortLabel})',
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            ],
          ),
        ),
    ];

    final targetDropdown = dropdownItems.isNotEmpty
        ? AppDropdownFormField<int?>(
            key: ValueKey<String>(
              'fw-target-${widget.activeTab.name}-$dropdownValue-${targetsState.targets.length}',
            ),
            initialValue: dropdownValue,
            decoration: const InputDecoration(
              labelText: 'Alvo',
              contentPadding: EdgeInsets.symmetric(
                horizontal: 12,
                vertical: 10,
              ),
            ),
            items: dropdownItems,
            onChanged: _onTargetChanged,
          )
        : null;

    final roleBadge = isAdmin
        ? null
        : SemanticChip(
            label: role == UserRole.operator
                ? 'Operador · Simulação e alertas'
                : 'Somente leitura',
            tone: SemanticTone.info,
            icon: role == UserRole.operator
                ? Icons.manage_accounts_outlined
                : Icons.visibility_outlined,
            compact: true,
          );

    final pendingTargets = targetsState.pendingConfirmTargets;

    final tabs = FirewallTab.values
        .map(
          (t) => AppTabItem(
            label: t.label,
            icon: t.icon,
            count: t == FirewallTab.alerts && targetsState.openThreatsTotal > 0
                ? targetsState.openThreatsTotal
                : null,
            countTone: SemanticTone.error,
          ),
        )
        .toList(growable: false);

    return Material(
      type: MaterialType.transparency,
      child: CustomScrollView(
        slivers: <Widget>[
          SliverToBoxAdapter(
            child: Padding(
              padding: EdgeInsets.fromLTRB(
                0,
                isCompact ? 2 : 4,
                0,
                isCompact ? 6 : 8,
              ),
              child: isCompact
                  ? Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: <Widget>[
                        Row(
                          children: <Widget>[
                            Text(
                              'Firewall',
                              style: context.textTheme.titleLarge?.copyWith(
                                fontWeight: FontWeight.w800,
                              ),
                            ),
                            const Spacer(),
                            if (isAdmin)
                              FilledButton.icon(
                                onPressed: _openAddTarget,
                                icon: const Icon(Icons.add, size: 18),
                                label: const Text('Adicionar'),
                              ),
                          ],
                        ),
                        if (roleBadge != null) ...<Widget>[
                          const SizedBox(height: 6),
                          Align(
                            alignment: Alignment.centerLeft,
                            child: roleBadge,
                          ),
                        ],
                        if (targetDropdown != null) ...<Widget>[
                          const SizedBox(height: 8),
                          Row(
                            children: <Widget>[
                              Expanded(child: targetDropdown),
                              const SizedBox(width: 8),
                              IconButton.filledTonal(
                                tooltip: 'Atualizar',
                                onPressed: targetsState.loading
                                    ? null
                                    : () => ref
                                          .read(
                                            firewallTargetsProvider.notifier,
                                          )
                                          .fetchTargets(
                                            preferredTargetId:
                                                targetsState.selectedTargetId,
                                          ),
                                icon: const Icon(Icons.refresh, size: 20),
                              ),
                            ],
                          ),
                        ],
                      ],
                    )
                  : Row(
                      crossAxisAlignment: CrossAxisAlignment.center,
                      children: <Widget>[
                        Expanded(
                          child: Wrap(
                            spacing: 10,
                            runSpacing: 6,
                            crossAxisAlignment: WrapCrossAlignment.center,
                            children: <Widget>[
                              Text(
                                'Firewall',
                                style: context.textTheme.headlineSmall
                                    ?.copyWith(fontWeight: FontWeight.w800),
                              ),
                              ?roleBadge,
                            ],
                          ),
                        ),
                        if (targetDropdown != null) ...<Widget>[
                          SizedBox(width: 280, child: targetDropdown),
                          const SizedBox(width: 8),
                        ],
                        IconButton.filledTonal(
                          tooltip: 'Atualizar alvos',
                          onPressed: targetsState.loading
                              ? null
                              : () => ref
                                    .read(firewallTargetsProvider.notifier)
                                    .fetchTargets(
                                      preferredTargetId:
                                          targetsState.selectedTargetId,
                                    ),
                          icon: const Icon(Icons.refresh, size: 20),
                        ),
                        if (isAdmin) ...<Widget>[
                          const SizedBox(width: 8),
                          FilledButton.icon(
                            onPressed: _openAddTarget,
                            icon: const Icon(Icons.add, size: 18),
                            label: const Text('Adicionar alvo'),
                          ),
                        ],
                      ],
                    ),
            ),
          ),
          AppTabBar.pinned(
            tabs: tabs,
            selectedIndex: FirewallTab.values.indexOf(widget.activeTab),
            onSelected: (index) => _navigateTab(FirewallTab.values[index]),
          ),
          if (pendingTargets.isNotEmpty)
            SliverToBoxAdapter(
              child: Padding(
                padding: const EdgeInsets.only(top: 12),
                child: Column(
                  children: <Widget>[
                    for (final pt in pendingTargets) ...<Widget>[
                      FirewallCommitConfirmBanner(
                        key: ValueKey<String>(pt.pendingTx!.transactionId),
                        targetName: pt.name,
                        pendingTx: pt.pendingTx!,
                        canManage: isAdmin && pt.canApply,
                        busy: ref
                            .watch(firewallRulesetProvider)
                            .forTarget(pt.id)
                            .applying,
                        onConfirm: () => _confirmTx(pt),
                        onRollback: () => _rollbackTx(pt),
                      ),
                      const SizedBox(height: 8),
                    ],
                  ],
                ),
              ),
            ),
          SliverPadding(
            padding: const EdgeInsets.only(top: 14, bottom: 28),
            sliver: SliverToBoxAdapter(
              child: Builder(
                builder: (_) {
                  final explicitTarget = _resolveExplicitTarget(targetsState);
                  if (targetsState.loaded &&
                      explicitTarget != null &&
                      targetsState.selectedTargetId != explicitTarget.id) {
                    return const LoadingStateView(
                      message: 'Selecionando alvo do Firewall...',
                    );
                  }
                  return widget.child;
                },
              ),
            ),
          ),
        ],
      ),
    );
  }
}
