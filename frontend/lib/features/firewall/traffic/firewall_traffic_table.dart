import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_filter.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Visão tabular acessível e mobile-first dos fluxos de tráfego.
///
/// É o modo padrão em telas compactas (`< 600 px`) e oferece paridade funcional
/// completa com o Mapa animado para leitores de tela e auditoria minuciosa.
class FirewallTrafficTable extends StatelessWidget {
  const FirewallTrafficTable({
    super.key,
    required this.flows,
    required this.ruleset,
    required this.estimatedBytes,
    required this.canBlock,
    this.selectedFlowId,
    this.onSelectFlow,
    this.onQuickBlock,
  });

  final List<FirewallTrafficFlow> flows;
  final CanonicalRuleset? ruleset;
  final bool estimatedBytes;
  final bool canBlock;
  final String? selectedFlowId;
  final ValueChanged<FirewallTrafficFlow>? onSelectFlow;
  final ValueChanged<FirewallTrafficFlow>? onQuickBlock;

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) {
        final isCompact = constraints.maxWidth < 760;
        if (isCompact) {
          return Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            mainAxisSize: MainAxisSize.min,
            children: <Widget>[
              for (var i = 0; i < flows.length; i++) ...<Widget>[
                if (i > 0) const SizedBox(height: 8),
                _CompactFlowCard(
                  flow: flows[i],
                  ruleName: resolveFirewallRuleName(flows[i].ruleId, ruleset),
                  estimatedBytes: estimatedBytes,
                  selected: flows[i].id == selectedFlowId,
                  canBlock: canBlock,
                  onTap: () => onSelectFlow?.call(flows[i]),
                  onQuickBlock: onQuickBlock != null
                      ? () => onQuickBlock!(flows[i])
                      : null,
                ),
              ],
            ],
          );
        }

        return _DesktopFlowsTable(
          flows: flows,
          ruleset: ruleset,
          estimatedBytes: estimatedBytes,
          selectedFlowId: selectedFlowId,
          canBlock: canBlock,
          onSelectFlow: onSelectFlow,
          onQuickBlock: onQuickBlock,
        );
      },
    );
  }
}

class _DesktopFlowsTable extends StatelessWidget {
  const _DesktopFlowsTable({
    required this.flows,
    required this.ruleset,
    required this.estimatedBytes,
    required this.selectedFlowId,
    required this.canBlock,
    this.onSelectFlow,
    this.onQuickBlock,
  });

  final List<FirewallTrafficFlow> flows;
  final CanonicalRuleset? ruleset;
  final bool estimatedBytes;
  final String? selectedFlowId;
  final bool canBlock;
  final ValueChanged<FirewallTrafficFlow>? onSelectFlow;
  final ValueChanged<FirewallTrafficFlow>? onQuickBlock;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final headerStyle = context.textTheme.labelSmall?.copyWith(
      fontWeight: FontWeight.w800,
      color: scheme.onSurfaceVariant,
    );

    return Container(
      decoration: BoxDecoration(
        color: scheme.surface,
        borderRadius: AppTheme.borderRadius,
        border: Border.all(color: scheme.outlineVariant),
      ),
      clipBehavior: Clip.antiAlias,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: <Widget>[
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
            color: scheme.surfaceContainer,
            child: Row(
              children: <Widget>[
                Expanded(
                  flex: 3,
                  child: Text('Origem · País/ASN', style: headerStyle),
                ),
                Expanded(
                  flex: 3,
                  child: Text('Destino · Porta / NAT', style: headerStyle),
                ),
                Expanded(flex: 2, child: Text('Zonas', style: headerStyle)),
                Expanded(flex: 2, child: Text('Veredito', style: headerStyle)),
                Expanded(flex: 2, child: Text('Regra', style: headerStyle)),
                Expanded(
                  flex: 2,
                  child: Text(
                    'Taxa',
                    textAlign: TextAlign.right,
                    style: headerStyle,
                  ),
                ),
                const SizedBox(width: 44),
              ],
            ),
          ),
          const Divider(height: 1),
          for (var i = 0; i < flows.length; i++) ...<Widget>[
            if (i > 0) const Divider(height: 1),
            _DesktopFlowRow(
              flow: flows[i],
              ruleName: resolveFirewallRuleName(flows[i].ruleId, ruleset),
              estimatedBytes: estimatedBytes,
              selected: flows[i].id == selectedFlowId,
              canBlock: canBlock,
              onTap: () => onSelectFlow?.call(flows[i]),
              onQuickBlock: onQuickBlock != null
                  ? () => onQuickBlock!(flows[i])
                  : null,
            ),
          ],
        ],
      ),
    );
  }
}

class _DesktopFlowRow extends StatelessWidget {
  const _DesktopFlowRow({
    required this.flow,
    required this.ruleName,
    required this.estimatedBytes,
    required this.selected,
    required this.canBlock,
    required this.onTap,
    this.onQuickBlock,
  });

  final FirewallTrafficFlow flow;
  final String? ruleName;
  final bool estimatedBytes;
  final bool selected;
  final bool canBlock;
  final VoidCallback onTap;
  final VoidCallback? onQuickBlock;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final geoParts = <String>[
      if (flow.country != null && flow.country!.isNotEmpty) flow.country!,
      if (flow.asn != null) 'AS${flow.asn}',
      if (flow.asnOrg != null && flow.asnOrg!.isNotEmpty) flow.asnOrg!,
    ];
    final dstLabel = flow.dstPort != null
        ? '${flow.dstIp}:${flow.dstPort}/${flow.proto.toUpperCase()}'
        : '${flow.dstIp} (${flow.proto.toUpperCase()})';
    final zoneLabel =
        '${flow.srcZone?.toUpperCase() ?? '—'} → ${flow.dstZone?.toUpperCase() ?? '—'}';
    final ruleLabel = ruleName ?? _shortRuleId(flow.ruleId);

    return Material(
      color: selected
          ? scheme.primaryContainer.withValues(alpha: 0.35)
          : Colors.transparent,
      child: InkWell(
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
          child: Row(
            children: <Widget>[
              Expanded(
                flex: 3,
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      flow.srcIp,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.textTheme.bodyMedium?.copyWith(
                        fontFamily: 'monospace',
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    if (geoParts.isNotEmpty)
                      Text(
                        geoParts.join(' · '),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: context.textTheme.bodySmall?.copyWith(
                          color: scheme.onSurfaceVariant,
                        ),
                      ),
                  ],
                ),
              ),
              Expanded(
                flex: 3,
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      dstLabel,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.textTheme.bodyMedium?.copyWith(
                        fontFamily: 'monospace',
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    if (flow.natTarget != null && flow.natTarget!.isNotEmpty)
                      Text(
                        'NAT → ${flow.natTarget}',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: context.textTheme.bodySmall?.copyWith(
                          color: context.semanticColors.info,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                  ],
                ),
              ),
              Expanded(
                flex: 2,
                child: Text(
                  zoneLabel,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: context.textTheme.bodySmall?.copyWith(
                    fontWeight: FontWeight.w700,
                    color: scheme.onSurface,
                  ),
                ),
              ),
              Expanded(
                flex: 2,
                child: Align(
                  alignment: Alignment.centerLeft,
                  child: SemanticChip(
                    label: verdictLabel(flow.verdict),
                    tone: verdictTone(flow.verdict),
                    icon: _verdictIcon(flow.verdict),
                    compact: true,
                  ),
                ),
              ),
              Expanded(
                flex: 2,
                child: Text(
                  ruleLabel,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: context.textTheme.bodySmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
              Expanded(
                flex: 2,
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.end,
                  children: <Widget>[
                    Text(
                      (!estimatedBytes && !flow.isBlocked && flow.bps > 0)
                          ? formatBps(flow.bps, fractionDigits: 1)
                          : formatPps(flow.pps, fractionDigits: 1),
                      style: context.textTheme.bodyMedium?.copyWith(
                        fontWeight: FontWeight.w800,
                        fontFeatures: const <FontFeature>[
                          FontFeature.tabularFigures(),
                        ],
                      ),
                    ),
                    Text(
                      flow.isBlocked
                          ? '${formatCompactCount(flow.blockedHits)} bloqueios'
                          : '${formatPps(flow.pps, fractionDigits: 0)} · ${formatCompactCount(flow.conns)} con.',
                      style: context.textTheme.bodySmall?.copyWith(
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                  ],
                ),
              ),
              SizedBox(
                width: 44,
                child: IconButton(
                  tooltip: canBlock
                      ? 'Bloquear ${quickBlockTargetIpForFlow(flow)}'
                      : 'Requer perfil Administrador',
                  onPressed: canBlock ? onQuickBlock : null,
                  icon: Icon(
                    Icons.block,
                    size: 18,
                    color: canBlock
                        ? context.semanticColors.error
                        : scheme.onSurfaceVariant,
                  ),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _CompactFlowCard extends StatelessWidget {
  const _CompactFlowCard({
    required this.flow,
    required this.ruleName,
    required this.estimatedBytes,
    required this.selected,
    required this.canBlock,
    required this.onTap,
    this.onQuickBlock,
  });

  final FirewallTrafficFlow flow;
  final String? ruleName;
  final bool estimatedBytes;
  final bool selected;
  final bool canBlock;
  final VoidCallback onTap;
  final VoidCallback? onQuickBlock;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final geoParts = <String>[
      if (flow.country != null && flow.country!.isNotEmpty) flow.country!,
      if (flow.asn != null) 'AS${flow.asn}',
      if (flow.asnOrg != null && flow.asnOrg!.isNotEmpty) flow.asnOrg!,
    ];
    final dstLabel = flow.dstPort != null
        ? '${flow.dstIp}:${flow.dstPort}/${flow.proto.toUpperCase()}'
        : '${flow.dstIp} (${flow.proto.toUpperCase()})';
    final rateLabel = flow.isBlocked
        ? '${formatPps(flow.pps, fractionDigits: 1)} · ${formatCompactCount(flow.blockedHits)} bloqueios'
        : (!estimatedBytes && flow.bps > 0)
        ? '${formatBps(flow.bps, fractionDigits: 1)} · ${formatPps(flow.pps, fractionDigits: 0)}'
        : '${formatPps(flow.pps, fractionDigits: 1)} · ${formatCompactCount(flow.conns)} con.';

    return Material(
      color: selected
          ? scheme.primaryContainer.withValues(alpha: 0.35)
          : scheme.surface,
      shape: RoundedRectangleBorder(
        borderRadius: AppTheme.borderRadius,
        side: BorderSide(
          color: selected ? scheme.primary : scheme.outlineVariant,
          width: selected ? 2 : 1,
        ),
      ),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.all(12),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Row(
                children: <Widget>[
                  SemanticChip(
                    label: verdictLabel(flow.verdict),
                    tone: verdictTone(flow.verdict),
                    icon: _verdictIcon(flow.verdict),
                    compact: true,
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      rateLabel,
                      textAlign: TextAlign.right,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.textTheme.labelMedium?.copyWith(
                        fontWeight: FontWeight.w800,
                        fontFeatures: const <FontFeature>[
                          FontFeature.tabularFigures(),
                        ],
                      ),
                    ),
                  ),
                ],
              ),
              const SizedBox(height: 8),
              Text(
                '${flow.srcIp} → $dstLabel',
                maxLines: 2,
                overflow: TextOverflow.ellipsis,
                style: context.textTheme.bodyMedium?.copyWith(
                  fontFamily: 'monospace',
                  fontWeight: FontWeight.w700,
                ),
              ),
              if (flow.natTarget != null &&
                  flow.natTarget!.isNotEmpty) ...<Widget>[
                const SizedBox(height: 4),
                Text(
                  'NAT → ${flow.natTarget}',
                  style: context.textTheme.bodySmall?.copyWith(
                    color: context.semanticColors.info,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ],
              const SizedBox(height: 4),
              Wrap(
                spacing: 8,
                runSpacing: 4,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  if (geoParts.isNotEmpty)
                    Text(
                      geoParts.join(' · '),
                      style: context.textTheme.bodySmall?.copyWith(
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                  Text(
                    'Regra: ${ruleName ?? _shortRuleId(flow.ruleId)}',
                    style: context.textTheme.bodySmall?.copyWith(
                      color: scheme.onSurfaceVariant,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ],
              ),
              if (canBlock && onQuickBlock != null) ...<Widget>[
                const SizedBox(height: 8),
                Align(
                  alignment: Alignment.centerRight,
                  child: OutlinedButton.icon(
                    onPressed: onQuickBlock,
                    style: OutlinedButton.styleFrom(
                      visualDensity: VisualDensity.compact,
                      foregroundColor: context.semanticColors.error,
                      side: BorderSide(color: context.semanticColors.error),
                    ),
                    icon: const Icon(Icons.block, size: 16),
                    label: Text('Bloquear ${quickBlockTargetIpForFlow(flow)}'),
                  ),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

IconData _verdictIcon(String verdict) {
  return switch (verdict.toLowerCase()) {
    'allow' || 'accept' => Icons.check_circle_outline,
    'nat' => Icons.alt_route,
    'reject' => Icons.do_not_disturb_on_outlined,
    'drop' || 'deny' || 'block' => Icons.block,
    _ => Icons.circle_outlined,
  };
}

String _shortRuleId(String? ruleId) {
  if (ruleId == null || ruleId.isEmpty) return 'Padrão / externa';
  return ruleId.length > 10 ? '${ruleId.substring(0, 8)}…' : ruleId;
}
