import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_add_target_sheet.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_target_card.dart';
import 'package:netmonitor_app/shared/device_access/device_access.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Visão geral multi-servidor do módulo Firewall (`/firewall`).
class FirewallOverviewPage extends ConsumerStatefulWidget {
  const FirewallOverviewPage({super.key});

  @override
  ConsumerState<FirewallOverviewPage> createState() =>
      _FirewallOverviewPageState();
}

class _FirewallOverviewPageState extends ConsumerState<FirewallOverviewPage> {
  final TextEditingController _searchCtrl = TextEditingController();
  String _quickFilter = 'all';
  String _sortBy = 'priority';

  @override
  void dispose() {
    _searchCtrl.dispose();
    super.dispose();
  }

  List<FirewallTargetSummary> _filteredTargets(
    List<FirewallTargetSummary> raw,
    int? selectedId,
  ) {
    final q = _searchCtrl.text.trim().toLowerCase();
    final list = raw.where((t) {
      if (selectedId != null && t.id != selectedId) return false;
      if (q.isNotEmpty) {
        final matchName = t.name.toLowerCase().contains(q);
        final matchSite = (t.siteName ?? '').toLowerCase().contains(q);
        final matchDriver = t.driverKind.label.toLowerCase().contains(q);
        if (!matchName && !matchSite && !matchDriver) return false;
      }
      return switch (_quickFilter) {
        'synced' => t.status == FirewallTargetStatus.synced,
        'drift' => t.status == FirewallTargetStatus.drift,
        'threats' => t.openThreatsCount > 0,
        'debian' => t.driverKind == FirewallDriverKind.debianNftables,
        'openwrt' => t.driverKind == FirewallDriverKind.openwrtFw4,
        'mikrotik' => t.driverKind == FirewallDriverKind.mikrotikRouterOs,
        _ => true,
      };
    }).toList();

    list.sort((a, b) {
      return switch (_sortBy) {
        'threats' => b.openThreatsCount.compareTo(a.openThreatsCount),
        'name' => a.name.toLowerCase().compareTo(b.name.toLowerCase()),
        _ => _priorityScore(b).compareTo(_priorityScore(a)),
      };
    });
    return list;
  }

  int _priorityScore(FirewallTargetSummary t) {
    var score = 0;
    if (t.pendingTx != null) score += 1000;
    if (!t.managementGuardEnabled) score += 500;
    if (t.status == FirewallTargetStatus.error ||
        t.status == FirewallTargetStatus.offline) {
      score += 300;
    }
    if (t.status == FirewallTargetStatus.drift) score += 200;
    if (t.status == FirewallTargetStatus.noPermission) score += 150;
    score += t.openThreatsCount * 20;
    return score;
  }

  Future<void> _openAddWithKind(FirewallTargetKind kind) async {
    final created = await showFirewallAddTargetSheet(
      context,
      initialKind: kind,
    );
    if (!mounted || created == null) return;
    context.go('/firewall/rules?target=${created.id}');
  }

  Future<void> _deleteTarget(FirewallTargetSummary target) async {
    final ok = await showConfirmActionDialog(
      context: context,
      title: 'Remover "${target.name}" do Firewall?',
      message:
          'O equipamento deixa de ser gerenciado pelo NetMonitor, mas suas '
          'regras atuais permanecem intactas no servidor/roteador.',
      confirmLabel: 'Remover',
      tone: SemanticTone.error,
    );
    if (!mounted || !ok) return;
    final deleted = await ref
        .read(firewallTargetsProvider.notifier)
        .deleteTarget(target.id);
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          deleted
              ? 'Alvo "${target.name}" removido.'
              : ref.read(firewallTargetsProvider).error ??
                    'Erro ao remover alvo.',
        ),
      ),
    );
  }

  Future<void> _inspectTarget(FirewallTargetSummary target) async {
    final ok = await withDeviceAccess<bool>(
      context: context,
      ref: ref,
      fallbackDeviceId: target.deviceId,
      deviceName: target.name,
      actionLabel: 'Inspecionar firewall',
      action: () => ref
          .read(firewallTargetsProvider.notifier)
          .inspectTarget(target.id, rethrowMissingCredential: true),
    );
    if (!mounted || ok == null) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          ok
              ? 'Inspeção concluída em ${target.name}.'
              : ref.read(firewallTargetsProvider).error ??
                    'Falha ao inspecionar alvo.',
        ),
      ),
    );
  }

  Future<void> _importTarget(FirewallTargetSummary target) async {
    final ok = await withDeviceAccess<bool>(
      context: context,
      ref: ref,
      fallbackDeviceId: target.deviceId,
      deviceName: target.name,
      actionLabel: 'Importar regras do equipamento',
      action: () => ref
          .read(firewallRulesetProvider.notifier)
          .importObserved(target.id, rethrowMissingCredential: true),
    );
    if (!mounted || ok == null) return;
    if (ok) {
      context.go('/firewall/rules?target=${target.id}');
    } else {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            ref.read(firewallRulesetProvider).forTarget(target.id).error ??
                'Falha ao importar regras.',
          ),
        ),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(firewallTargetsProvider);
    final isAdmin = ref.watch(authProvider).isAdmin;

    if (state.loading && !state.loaded) {
      return const LoadingStateView(
        message: 'Carregando servidores e roteadores do Firewall...',
      );
    }

    if (state.error != null && state.targets.isEmpty) {
      return ErrorStateView(
        message: state.error!,
        onRetry: () =>
            ref.read(firewallTargetsProvider.notifier).fetchTargets(),
      );
    }

    if (state.targets.isEmpty) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          const EmptyStateView(
            icon: Icons.shield_outlined,
            title: 'Nenhum servidor ou roteador configurado no Firewall',
            description:
                'Gerencie regras canônicas, tráfego animado e bloqueios 1-clique '
                'em Debian (nftables), OpenWrt (fw4) e MikroTik (RouterOS).',
          ),
          if (isAdmin) ...<Widget>[
            const SizedBox(height: 8),
            ResponsiveGrid(
              xs: 1,
              md: 3,
              lg: 3,
              children: <Widget>[
                ChoiceCard(
                  title: 'Servidor Linux (Debian)',
                  subtitle:
                      'Via agente NetMonitor com tabela nftables isolada.',
                  icon: Icons.dns_outlined,
                  onTap: () => _openAddWithKind(FirewallTargetKind.linuxAgent),
                ),
                ChoiceCard(
                  title: 'Roteador OpenWrt (fw4)',
                  subtitle: 'Via chave SSH dedicada Dropbear (ADR 016).',
                  icon: Icons.router_outlined,
                  onTap: () =>
                      _openAddWithKind(FirewallTargetKind.openwrtDevice),
                ),
                ChoiceCard(
                  title: 'Roteador MikroTik (RouterOS)',
                  subtitle: 'Via chave SSH ed25519 (preserva regras Winbox).',
                  icon: Icons.router_outlined,
                  onTap: () =>
                      _openAddWithKind(FirewallTargetKind.mikrotikDevice),
                ),
              ],
            ),
          ],
        ],
      );
    }

    final filtered = _filteredTargets(state.targets, state.selectedTargetId);
    final driftCount = state.targets
        .where((t) => t.status == FirewallTargetStatus.drift)
        .length;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (state.error != null) ...<Widget>[
          InlineErrorPanel(
            message: state.error!,
            onRetry: () =>
                ref.read(firewallTargetsProvider.notifier).fetchTargets(),
          ),
          const SizedBox(height: 12),
        ],
        ResponsiveGrid(
          xs: 2,
          sm: 2,
          md: 4,
          lg: 4,
          children: <Widget>[
            KpiCard(
              label: 'Alvos protegidos',
              value: '${state.onlineCount}/${state.targets.length}',
              subtitle: 'online',
              icon: Icons.verified_user_outlined,
              tone: state.onlineCount == state.targets.length
                  ? SemanticTone.success
                  : SemanticTone.warning,
            ),
            KpiCard(
              label: 'Atenção / Drift',
              value: formatCompactCount(state.attentionCount),
              subtitle: driftCount > 0 ? '$driftCount em drift' : 'tudo em dia',
              icon: Icons.difference_outlined,
              tone: state.attentionCount > 0
                  ? SemanticTone.warning
                  : SemanticTone.success,
              onTap: () => setState(
                () => _quickFilter = driftCount > 0 ? 'drift' : 'all',
              ),
            ),
            KpiCard(
              label: 'Ameaças abertas',
              value: formatCompactCount(state.openThreatsTotal),
              icon: Icons.gpp_maybe_outlined,
              tone: state.openThreatsTotal > 0
                  ? SemanticTone.error
                  : SemanticTone.success,
              onTap: () => context.go('/firewall/alerts'),
            ),
            KpiCard(
              label: 'Bloqueios ativos',
              value: formatCompactCount(state.activeBlocksTotal),
              icon: Icons.block,
              tone: SemanticTone.info,
              onTap: () => context.go('/firewall/objects'),
            ),
          ],
        ),
        const SizedBox(height: 14),
        UnifiedFilterBar(
          searchController: _searchCtrl,
          searchHint: 'Buscar servidor, roteador, driver ou site...',
          onSearchChanged: (_) => setState(() {}),
          activeSort: _sortBy,
          onSortChanged: (next) => setState(() => _sortBy = next),
          sortOptions: const <FilterSortOption>[
            FilterSortOption(
              value: 'priority',
              label: 'Prioridade (problemas primeiro)',
              icon: Icons.priority_high,
            ),
            FilterSortOption(
              value: 'threats',
              label: 'Mais ameaças',
              icon: Icons.gpp_maybe_outlined,
            ),
            FilterSortOption(
              value: 'name',
              label: 'Nome (A–Z)',
              icon: Icons.sort_by_alpha,
            ),
          ],
          quickChips: <Widget>[
            FilterChip(
              label: const Text('Todos'),
              selected: _quickFilter == 'all',
              onSelected: (_) => setState(() => _quickFilter = 'all'),
            ),
            FilterChip(
              label: const Text('Sincronizados'),
              selected: _quickFilter == 'synced',
              onSelected: (_) => setState(() => _quickFilter = 'synced'),
            ),
            FilterChip(
              label: Text('Em drift ($driftCount)'),
              selected: _quickFilter == 'drift',
              onSelected: (_) => setState(() => _quickFilter = 'drift'),
            ),
            FilterChip(
              label: const Text('Com ameaças'),
              selected: _quickFilter == 'threats',
              onSelected: (_) => setState(() => _quickFilter = 'threats'),
            ),
            FilterChip(
              label: const Text('Debian'),
              selected: _quickFilter == 'debian',
              onSelected: (_) => setState(() => _quickFilter = 'debian'),
            ),
            FilterChip(
              label: const Text('OpenWrt'),
              selected: _quickFilter == 'openwrt',
              onSelected: (_) => setState(() => _quickFilter = 'openwrt'),
            ),
            FilterChip(
              label: const Text('MikroTik'),
              selected: _quickFilter == 'mikrotik',
              onSelected: (_) => setState(() => _quickFilter = 'mikrotik'),
            ),
          ],
        ),
        const SizedBox(height: 14),
        if (filtered.isEmpty)
          EmptyStateView(
            icon: Icons.filter_alt_off_outlined,
            title: 'Nenhum alvo corresponde aos filtros',
            action: OutlinedButton(
              onPressed: () {
                _searchCtrl.clear();
                setState(() => _quickFilter = 'all');
              },
              child: const Text('Limpar filtros'),
            ),
          )
        else
          ResponsiveGrid(
            xs: 1,
            md: 2,
            xl: 3,
            children: filtered
                .map(
                  (t) => FirewallTargetCard(
                    target: t,
                    canAdmin: isAdmin,
                    busy: state.actionLoading,
                    onOpenTraffic: () {
                      ref
                          .read(firewallTargetsProvider.notifier)
                          .selectTarget(t.id);
                      context.go('/firewall/traffic?target=${t.id}');
                    },
                    onOpenRules: () {
                      ref
                          .read(firewallTargetsProvider.notifier)
                          .selectTarget(t.id);
                      context.go('/firewall/rules?target=${t.id}');
                    },
                    onOpenObjects: () {
                      ref
                          .read(firewallTargetsProvider.notifier)
                          .selectTarget(t.id);
                      context.go('/firewall/objects?target=${t.id}');
                    },
                    onOpenAlerts: () {
                      ref
                          .read(firewallTargetsProvider.notifier)
                          .selectTarget(t.id);
                      context.go('/firewall/alerts?target=${t.id}');
                    },
                    onInspect: () => _inspectTarget(t),
                    onImport: () => _importTarget(t),
                    onDelete: () => _deleteTarget(t),
                  ),
                )
                .toList(growable: false),
          ),
      ],
    );
  }
}
