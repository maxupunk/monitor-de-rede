import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Cartão de Dashboard (`DashboardWidgetContribution`: `'firewall_summary'`).
class FirewallSummaryCard extends ConsumerStatefulWidget {
  const FirewallSummaryCard({
    super.key,
    this.config = const <String, dynamic>{},
  });

  final Map<String, dynamic> config;

  @override
  ConsumerState<FirewallSummaryCard> createState() =>
      _FirewallSummaryCardState();
}

class _FirewallSummaryCardState extends ConsumerState<FirewallSummaryCard> {
  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() {
      if (!mounted) return;
      final st = ref.read(firewallTargetsProvider);
      if (!st.loaded && !st.loading) {
        ref.read(firewallTargetsProvider.notifier).fetchTargets();
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final st = ref.watch(firewallTargetsProvider);
    return SectionCard(
      title: 'Firewall multi-servidor',
      subtitle: 'Debian nftables · OpenWrt fw4 · MikroTik RouterOS',
      icon: Icons.shield_outlined,
      iconTone: st.openThreatsTotal > 0
          ? SemanticTone.error
          : st.attentionCount > 0
          ? SemanticTone.warning
          : SemanticTone.success,
      trailing: TextButton(
        onPressed: () => context.go('/firewall'),
        child: const Text('Abrir'),
      ),
      child: st.loading && !st.loaded
          ? const LoadingStateView(message: 'Carregando alvos...')
          : st.targets.isEmpty
          ? EmptyStateView(
              icon: Icons.shield_outlined,
              title: 'Nenhum alvo configurado',
              description:
                  'Adicione servidores Linux, roteadores OpenWrt ou MikroTik.',
              action: FilledButton.tonalIcon(
                onPressed: () => context.go('/firewall'),
                icon: const Icon(Icons.add, size: 18),
                label: const Text('Configurar Firewall'),
              ),
            )
          : ResponsiveGrid(
              xs: 2,
              sm: 2,
              md: 4,
              lg: 4,
              children: <Widget>[
                KpiCard(
                  label: 'Alvos online',
                  value: '${st.onlineCount}/${st.targets.length}',
                  icon: Icons.dns_outlined,
                  tone: st.onlineCount == st.targets.length
                      ? SemanticTone.success
                      : SemanticTone.warning,
                  onTap: () => context.go('/firewall'),
                ),
                KpiCard(
                  label: 'Atenção / Drift',
                  value: formatCompactCount(st.attentionCount),
                  icon: Icons.difference_outlined,
                  tone: st.attentionCount > 0
                      ? SemanticTone.warning
                      : SemanticTone.success,
                  onTap: () => context.go('/firewall'),
                ),
                KpiCard(
                  label: 'Ameaças abertas',
                  value: formatCompactCount(st.openThreatsTotal),
                  icon: Icons.gpp_maybe_outlined,
                  tone: st.openThreatsTotal > 0
                      ? SemanticTone.error
                      : SemanticTone.success,
                  onTap: () => context.go('/firewall/alerts'),
                ),
                KpiCard(
                  label: 'Bloqueios ativos',
                  value: formatCompactCount(st.activeBlocksTotal),
                  icon: Icons.block,
                  tone: SemanticTone.info,
                  onTap: () => context.go('/firewall/objects'),
                ),
              ],
            ),
    );
  }
}

/// Aba plugável na ficha do equipamento (`/devices/:id?tab=firewall`).
class DeviceFirewallTab extends ConsumerStatefulWidget {
  const DeviceFirewallTab({super.key, required this.deviceId});

  final int deviceId;

  @override
  ConsumerState<DeviceFirewallTab> createState() => _DeviceFirewallTabState();
}

class _DeviceFirewallTabState extends ConsumerState<DeviceFirewallTab> {
  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() {
      if (!mounted) return;
      final st = ref.read(firewallTargetsProvider);
      if (!st.loaded && !st.loading) {
        ref.read(firewallTargetsProvider.notifier).fetchTargets();
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final st = ref.watch(firewallTargetsProvider);
    final FirewallTargetSummary? target = st.targetForDevice(widget.deviceId);
    if (st.loading && !st.loaded) {
      return const LoadingStateView(message: 'Verificando alvo de firewall...');
    }
    if (target == null) {
      return EmptyStateView(
        icon: Icons.shield_outlined,
        title: 'Firewall não vinculado a este dispositivo',
        description:
            'Vincule este equipamento na tela de Firewall para gerenciar regras, tráfego animado e bloqueios.',
        action: FilledButton.icon(
          onPressed: () => context.go('/firewall'),
          icon: const Icon(Icons.shield_outlined, size: 18),
          label: const Text('Abrir módulo Firewall'),
        ),
      );
    }

    return SectionCard(
      title: target.name,
      subtitle: target.driverKind.label,
      icon: Icons.shield_outlined,
      iconTone: targetStatusTone(target.status),
      trailing: StatusIndicator(
        label: target.status.label,
        tone: targetStatusTone(target.status),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          KeyValueRow(
            label: 'Políticas padrão',
            value:
                'Entrada: ${policyLabel(target.defaultInputPolicy)} · '
                'Encaminhar: ${policyLabel(target.defaultForwardPolicy)} · '
                'Saída: ${policyLabel(target.defaultOutputPolicy)}',
          ),
          KeyValueRow(label: 'Regras ativas', value: '${target.rulesCount}'),
          KeyValueRow(
            label: 'Bloqueios rápidos ativos',
            value: '${target.activeBlocksCount}',
          ),
          KeyValueRow(
            label: 'Ameaças abertas',
            value: '${target.openThreatsCount}',
          ),
          const SizedBox(height: 12),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: <Widget>[
              FilledButton.icon(
                onPressed: () =>
                    context.go('/firewall/traffic?target=${target.id}'),
                icon: const Icon(Icons.hub_outlined, size: 18),
                label: const Text('Ver tráfego ao vivo'),
              ),
              FilledButton.tonalIcon(
                onPressed: () =>
                    context.go('/firewall/rules?target=${target.id}'),
                icon: const Icon(Icons.rule_outlined, size: 18),
                label: const Text('Gerenciar regras'),
              ),
              OutlinedButton.icon(
                onPressed: () =>
                    context.go('/firewall/alerts?target=${target.id}'),
                icon: const Icon(Icons.gpp_maybe_outlined, size: 18),
                label: const Text('Ameaças'),
              ),
            ],
          ),
        ],
      ),
    );
  }
}
