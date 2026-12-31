import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_filter.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_layout.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Painel de inspeção de um fluxo ou nó clicado no Mapa / Tabela.
///
/// No desktop (`>= 1100 px`) é renderizado embutido ao lado do canvas;
/// em telas menores é aberto dentro de `showAdaptiveFormSheet`.
class FirewallTrafficDetailPanel extends StatelessWidget {
  const FirewallTrafficDetailPanel({
    super.key,
    required this.target,
    required this.ruleset,
    required this.canManageFirewall,
    this.flow,
    this.node,
    this.nodeFlows = const <FirewallTrafficFlow>[],
    this.onClose,
    this.onFilterIp,
    this.onQuickBlock,
    this.onAllowPort,
    this.onSelectFlow,
  });

  final FirewallTargetSummary target;
  final CanonicalRuleset? ruleset;
  final bool canManageFirewall;
  final FirewallTrafficFlow? flow;
  final TrafficPositionedNode? node;
  final List<FirewallTrafficFlow> nodeFlows;
  final VoidCallback? onClose;
  final ValueChanged<String>? onFilterIp;
  final ValueChanged<FirewallTrafficFlow>? onQuickBlock;
  final ValueChanged<FirewallTrafficFlow>? onAllowPort;
  final ValueChanged<FirewallTrafficFlow>? onSelectFlow;

  @override
  Widget build(BuildContext context) {
    if (flow != null) {
      return _FlowDetailView(
        target: target,
        flow: flow!,
        ruleset: ruleset,
        canManageFirewall: canManageFirewall,
        onClose: onClose,
        onFilterIp: onFilterIp,
        onQuickBlock: onQuickBlock,
        onAllowPort: onAllowPort,
      );
    }
    if (node != null) {
      return _NodeDetailView(
        target: target,
        node: node!,
        nodeFlows: nodeFlows,
        onClose: onClose,
        onFilterIp: onFilterIp,
        onSelectFlow: onSelectFlow,
      );
    }
    return const SizedBox.shrink();
  }
}

class _FlowDetailView extends StatelessWidget {
  const _FlowDetailView({
    required this.target,
    required this.flow,
    required this.ruleset,
    required this.canManageFirewall,
    this.onClose,
    this.onFilterIp,
    this.onQuickBlock,
    this.onAllowPort,
  });

  final FirewallTargetSummary target;
  final FirewallTrafficFlow flow;
  final CanonicalRuleset? ruleset;
  final bool canManageFirewall;
  final VoidCallback? onClose;
  final ValueChanged<String>? onFilterIp;
  final ValueChanged<FirewallTrafficFlow>? onQuickBlock;
  final ValueChanged<FirewallTrafficFlow>? onAllowPort;

  @override
  Widget build(BuildContext context) {
    final ruleName = resolveFirewallRuleName(flow.ruleId, ruleset);
    final canApplyQuickBlock =
        canManageFirewall &&
        target.isOnline &&
        target.canApply &&
        target.capabilities.supportsDynamicQuickBlock;
    final blockTargetIp = quickBlockTargetIpForFlow(flow);
    final blockTooltip = !canManageFirewall
        ? 'Requer perfil Administrador'
        : !target.isOnline
        ? 'Alvo offline'
        : !target.canApply
        ? 'Agente sem permissão firewall (somente leitura)'
        : 'Bloquear $blockTargetIp em O(1)';

    return SectionCard(
      title: 'Detalhe do fluxo',
      subtitle: '${flow.srcIp} → ${flow.dstIp}',
      icon: flow.isBlocked
          ? Icons.block
          : (flow.isNat ? Icons.alt_route : Icons.swap_horiz),
      iconTone: verdictTone(flow.verdict),
      trailing: onClose != null
          ? IconButton(
              tooltip: 'Fechar detalhe',
              onPressed: onClose,
              icon: const Icon(Icons.close, size: 18),
            )
          : null,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: <Widget>[
          Wrap(
            spacing: 8,
            runSpacing: 6,
            children: <Widget>[
              SemanticChip(
                label: verdictLabel(flow.verdict),
                tone: verdictTone(flow.verdict),
                compact: true,
              ),
              SemanticChip(
                label: flow.proto.toUpperCase(),
                tone: SemanticTone.secondary,
                compact: true,
              ),
              if (flow.country != null && flow.country!.isNotEmpty)
                SemanticChip(
                  label: flow.country!,
                  tone: SemanticTone.info,
                  icon: Icons.public,
                  compact: true,
                ),
            ],
          ),
          if (flow.natTarget != null && flow.natTarget!.isNotEmpty) ...<Widget>[
            const SizedBox(height: 10),
            NestedPanel(
              tone: SemanticTone.info,
              padding: const EdgeInsets.all(10),
              child: Row(
                children: <Widget>[
                  Icon(
                    Icons.alt_route,
                    size: 18,
                    color: context.semanticColors.onInfoContainer,
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: <Widget>[
                        Text(
                          'Tradução NAT / Port Forward',
                          style: context.textTheme.labelSmall?.copyWith(
                            fontWeight: FontWeight.w800,
                            color: context.semanticColors.onInfoContainer,
                          ),
                        ),
                        Text(
                          '${flow.dstIp}:${flow.dstPort ?? 0} → ${flow.natTarget}',
                          style: context.textTheme.bodySmall?.copyWith(
                            fontFamily: 'monospace',
                            fontWeight: FontWeight.w700,
                            color: context.semanticColors.onInfoContainer,
                          ),
                        ),
                      ],
                    ),
                  ),
                ],
              ),
            ),
          ],
          const SizedBox(height: 10),
          KeyValueRow(
            label: 'Origem',
            value: flow.srcIp,
            monospace: true,
            copyable: true,
          ),
          KeyValueRow(
            label: 'Destino',
            value: flow.dstPort != null
                ? '${flow.dstIp}:${flow.dstPort}'
                : flow.dstIp,
            monospace: true,
            copyable: true,
          ),
          if (flow.asn != null ||
              (flow.asnOrg != null && flow.asnOrg!.isNotEmpty))
            KeyValueRow(
              label: 'ASN / Organização',
              value: <String>[
                if (flow.asn != null) 'AS${flow.asn}',
                if (flow.asnOrg != null && flow.asnOrg!.isNotEmpty)
                  flow.asnOrg!,
              ].join(' · '),
            ),
          KeyValueRow(
            label: 'Zonas',
            value:
                '${flow.srcZone?.toUpperCase() ?? '—'} → ${flow.dstZone?.toUpperCase() ?? '—'}',
          ),
          KeyValueRow(
            label: 'Regra responsável',
            value: ruleName ?? (flow.ruleId ?? 'Política padrão / externa'),
          ),
          const Divider(height: 16),
          KeyValueRow(
            label: 'Vazão',
            value: formatBps(flow.bps, fractionDigits: 1),
          ),
          KeyValueRow(
            label: 'Pacotes/s',
            value: formatPps(flow.pps, fractionDigits: 1),
          ),
          KeyValueRow(
            label: 'Conexões ativas',
            value: formatCompactCount(flow.conns),
          ),
          if (flow.blockedHits > 0)
            KeyValueRow(
              label: 'Acertos bloqueados',
              value: formatCompactCount(flow.blockedHits),
            ),
          const SizedBox(height: 14),
          AdaptiveActionsBar.symmetrical(
            primaryActions: <ActionBarItem>[
              ActionBarItem(
                id: 'quick-block',
                label: 'Bloquear IP',
                icon: Icons.block,
                tone: SemanticTone.error,
                destructive: true,
                tooltip: blockTooltip,
                onPressed: canApplyQuickBlock && onQuickBlock != null
                    ? () => onQuickBlock!(flow)
                    : null,
              ),
              ActionBarItem(
                id: 'filter-ip',
                label: 'Filtrar este IP',
                icon: Icons.filter_alt_outlined,
                onPressed: onFilterIp != null
                    ? () => onFilterIp!(flow.srcIp)
                    : null,
              ),
            ],
            secondaryActions: <ActionBarItem>[
              if (flow.dstPort != null &&
                  canManageFirewall &&
                  onAllowPort != null)
                ActionBarItem(
                  id: 'allow-port',
                  label: 'Liberar porta ${flow.dstPort}',
                  icon: Icons.lock_open_outlined,
                  onPressed: () => onAllowPort!(flow),
                ),
              if (flow.ruleId != null && flow.ruleId!.isNotEmpty)
                ActionBarItem(
                  id: 'open-rule',
                  label: 'Abrir regra',
                  icon: Icons.rule_outlined,
                  onPressed: () {
                    final router = GoRouter.maybeOf(context);
                    router?.go('/firewall/rules?target=${target.id}');
                  },
                ),
            ],
          ),
        ],
      ),
    );
  }
}

class _NodeDetailView extends StatelessWidget {
  const _NodeDetailView({
    required this.target,
    required this.node,
    required this.nodeFlows,
    this.onClose,
    this.onFilterIp,
    this.onSelectFlow,
  });

  final FirewallTargetSummary target;
  final TrafficPositionedNode node;
  final List<FirewallTrafficFlow> nodeFlows;
  final VoidCallback? onClose;
  final ValueChanged<String>? onFilterIp;
  final ValueChanged<FirewallTrafficFlow>? onSelectFlow;

  @override
  Widget build(BuildContext context) {
    return SectionCard(
      title: node.label,
      subtitle: node.column.title,
      icon: node.isBarrier
          ? Icons.shield_outlined
          : (node.kind == 'edge'
                ? Icons.security_outlined
                : (node.kind == 'zone' ? Icons.lan_outlined : Icons.devices)),
      iconTone: node.isBarrier
          ? SemanticTone.error
          : (node.threatCount > 0
                ? SemanticTone.caution
                : SemanticTone.primary),
      trailing: onClose != null
          ? IconButton(
              tooltip: 'Fechar detalhe',
              onPressed: onClose,
              icon: const Icon(Icons.close, size: 18),
            )
          : null,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: <Widget>[
          if (node.ip != null && node.ip!.isNotEmpty)
            KeyValueRow(
              label: 'Endereço IP',
              value: node.ip!,
              monospace: true,
              copyable: true,
            ),
          if (node.inBps > 0)
            KeyValueRow(
              label: 'Entrada',
              value: formatBps(node.inBps, fractionDigits: 1),
            ),
          if (node.outBps > 0)
            KeyValueRow(
              label: 'Saída',
              value: formatBps(node.outBps, fractionDigits: 1),
            ),
          if (node.blockedPps > 0)
            KeyValueRow(
              label: 'Bloqueios',
              value: formatPps(node.blockedPps, fractionDigits: 1),
            ),
          if (node.deviceId != null) ...<Widget>[
            const SizedBox(height: 8),
            OutlinedButton.icon(
              onPressed: () {
                final router = GoRouter.maybeOf(context);
                router?.go('/devices/${node.deviceId}');
              },
              icon: const Icon(Icons.open_in_new, size: 16),
              label: const Text('Abrir ficha do dispositivo'),
            ),
          ],
          if (node.ip != null &&
              node.ip!.isNotEmpty &&
              onFilterIp != null) ...<Widget>[
            const SizedBox(height: 8),
            FilledButton.tonalIcon(
              onPressed: () => onFilterIp!(node.ip!),
              icon: const Icon(Icons.filter_alt_outlined, size: 16),
              label: const Text('Filtrar fluxos deste IP'),
            ),
          ],
          if (nodeFlows.isNotEmpty) ...<Widget>[
            const Divider(height: 20),
            Text(
              'Fluxos relacionados (${nodeFlows.length})',
              style: context.textTheme.labelMedium?.copyWith(
                fontWeight: FontWeight.w800,
              ),
            ),
            const SizedBox(height: 8),
            for (final f in nodeFlows.take(6))
              ListTile(
                dense: true,
                contentPadding: EdgeInsets.zero,
                title: Text(
                  '${f.srcIp} → ${f.dstIp}${f.dstPort != null ? ':${f.dstPort}' : ''}',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: const TextStyle(
                    fontFamily: 'monospace',
                    fontSize: 12,
                    fontWeight: FontWeight.w700,
                  ),
                ),
                subtitle: Text(
                  '${verdictLabel(f.verdict)} · ${f.isBlocked ? formatPps(f.pps) : formatBps(f.bps, fractionDigits: 1)}',
                ),
                trailing: const Icon(Icons.chevron_right, size: 18),
                onTap: onSelectFlow != null ? () => onSelectFlow!(f) : null,
              ),
          ],
        ],
      ),
    );
  }
}
