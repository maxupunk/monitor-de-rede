import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Card de alvo gerenciado na Visão Geral Multi-Servidor (`/firewall`).
class FirewallTargetCard extends StatelessWidget {
  const FirewallTargetCard({
    super.key,
    required this.target,
    required this.canAdmin,
    required this.busy,
    required this.onOpenTraffic,
    required this.onOpenRules,
    required this.onOpenObjects,
    required this.onOpenAlerts,
    required this.onInspect,
    required this.onImport,
    required this.onDelete,
  });

  final FirewallTargetSummary target;
  final bool canAdmin;
  final bool busy;
  final VoidCallback onOpenTraffic;
  final VoidCallback onOpenRules;
  final VoidCallback onOpenObjects;
  final VoidCallback onOpenAlerts;
  final VoidCallback onInspect;
  final VoidCallback onImport;
  final VoidCallback onDelete;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final statusTone = targetStatusTone(target.status);

    final secondaryActions = <ActionBarItem>[
      ActionBarItem(
        id: 'objects',
        label: 'Zonas e objetos',
        icon: Icons.category_outlined,
        onPressed: onOpenObjects,
      ),
      ActionBarItem(
        id: 'alerts',
        label: 'Ameaças (${target.openThreatsCount})',
        icon: Icons.gpp_maybe_outlined,
        tone: target.openThreatsCount > 0 ? SemanticTone.error : null,
        onPressed: onOpenAlerts,
      ),
      ActionBarItem(
        id: 'inspect',
        label: 'Inspecionar agora',
        icon: Icons.refresh,
        onPressed: (target.isOnline && !busy) ? onInspect : null,
      ),
      if (canAdmin &&
          (target.status == FirewallTargetStatus.unmanaged ||
              target.status == FirewallTargetStatus.drift))
        ActionBarItem(
          id: 'import',
          label: 'Importar estado atual',
          icon: Icons.download_outlined,
          onPressed: (target.isOnline && !busy) ? onImport : null,
        ),
      if (canAdmin)
        ActionBarItem(
          id: 'delete',
          label: 'Remover alvo',
          icon: Icons.delete_outline,
          destructive: true,
          onPressed: busy ? null : onDelete,
        ),
    ];

    return SectionCard(
      title: target.name,
      subtitle: target.siteName != null && target.siteName!.isNotEmpty
          ? '${target.targetKind.label} · ${target.siteName}'
          : target.targetKind.label,
      icon: targetKindIcon(target.targetKind),
      iconTone: statusTone,
      trailing: Wrap(
        spacing: 6,
        runSpacing: 4,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: <Widget>[
          SemanticChip(
            label: target.driverKind.shortLabel,
            tone: SemanticTone.secondary,
            compact: true,
          ),
          StatusIndicator(
            label: target.status.label,
            tone: statusTone,
            compact: true,
          ),
        ],
      ),
      footer: AdaptiveActionsBar.symmetrical(
        primaryActions: <ActionBarItem>[
          ActionBarItem(
            id: 'traffic',
            label: 'Tráfego',
            icon: Icons.hub_outlined,
            onPressed: onOpenTraffic,
          ),
          ActionBarItem(
            id: 'rules',
            label: target.status == FirewallTargetStatus.drift
                ? 'Revisar drift'
                : 'Regras',
            icon: Icons.rule_outlined,
            tone: target.status == FirewallTargetStatus.drift
                ? SemanticTone.warning
                : null,
            onPressed: onOpenRules,
          ),
        ],
        secondaryActions: secondaryActions,
        maxInlineSecondary: 0,
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            spacing: 6,
            runSpacing: 6,
            children: <Widget>[
              SemanticChip(
                label: 'Entrada: ${policyLabel(target.defaultInputPolicy)}',
                tone: policyTone(target.defaultInputPolicy, isOutput: false),
                compact: true,
              ),
              SemanticChip(
                label:
                    'Encaminhar: ${policyLabel(target.defaultForwardPolicy)}',
                tone: policyTone(target.defaultForwardPolicy, isOutput: false),
                compact: true,
              ),
              SemanticChip(
                label: 'Saída: ${policyLabel(target.defaultOutputPolicy)}',
                tone: policyTone(target.defaultOutputPolicy, isOutput: true),
                compact: true,
              ),
            ],
          ),
          const SizedBox(height: 10),
          Wrap(
            spacing: 12,
            runSpacing: 4,
            children: <Widget>[
              _MetricStat(
                label: 'Regras',
                value: formatCompactCount(target.rulesCount),
              ),
              _MetricStat(
                label: 'Bloqueios',
                value: formatCompactCount(target.activeBlocksCount),
              ),
              _MetricStat(
                label: 'Ameaças',
                value: formatCompactCount(target.openThreatsCount),
                tone: target.openThreatsCount > 0 ? SemanticTone.error : null,
              ),
              _MetricStat(
                label: 'Revisão',
                value: target.activeRevisionVersion != null
                    ? 'v${target.activeRevisionVersion}'
                    : '—',
              ),
            ],
          ),
          if (target.lastInspectedAt != null) ...<Widget>[
            const SizedBox(height: 6),
            Text(
              target.isOnline
                  ? 'Inspecionado ${formatRelativeTime(target.lastInspectedAt)}'
                  : 'Último dado · ${formatRelativeTime(target.lastInspectedAt)}',
              style: context.textTheme.bodySmall?.copyWith(
                color: scheme.onSurfaceVariant,
              ),
            ),
          ],
          if (!target.managementGuardEnabled) ...<Widget>[
            const SizedBox(height: 10),
            NestedPanel(
              tone: SemanticTone.error,
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              child: Text(
                'Proteção Anti-Lockout desativada neste alvo.',
                style: context.textTheme.bodySmall?.copyWith(
                  fontWeight: FontWeight.w700,
                  color: context.semanticColors.onErrorContainer,
                ),
              ),
            ),
          ],
          if (target.status == FirewallTargetStatus.drift) ...<Widget>[
            const SizedBox(height: 10),
            NestedPanel(
              tone: SemanticTone.warning,
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              child: Text(
                'Regras alteradas fora do NetMonitor — revise o drift.',
                style: context.textTheme.bodySmall?.copyWith(
                  fontWeight: FontWeight.w700,
                  color: context.semanticColors.onWarningContainer,
                ),
              ),
            ),
          ] else if (target.unmanagedWarning != null) ...<Widget>[
            const SizedBox(height: 10),
            NestedPanel(
              tone: target.unmanagedWarning!.severity == 'error'
                  ? SemanticTone.error
                  : target.unmanagedWarning!.severity == 'info'
                  ? SemanticTone.info
                  : SemanticTone.warning,
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              child: Text(
                target.unmanagedWarning!.message.isNotEmpty
                    ? target.unmanagedWarning!.message
                    : diagnosticTitle(target.unmanagedWarning!.code),
                style: context.textTheme.bodySmall,
              ),
            ),
          ] else if (target.isReadOnlyAgent) ...<Widget>[
            const SizedBox(height: 10),
            NestedPanel(
              tone: SemanticTone.info,
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              child: Text(
                'Agente somente leitura (firewall_read). Habilite firewall para editar.',
                style: context.textTheme.bodySmall?.copyWith(
                  color: context.semanticColors.onInfoContainer,
                ),
              ),
            ),
          ],
        ],
      ),
    );
  }
}

class _MetricStat extends StatelessWidget {
  const _MetricStat({required this.label, required this.value, this.tone});

  final String label;
  final String value;
  final SemanticTone? tone;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final fg = tone != null
        ? context.semanticColors.resolve(tone!, scheme).foreground
        : scheme.onSurface;
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        Text(
          '$label: ',
          style: context.textTheme.bodySmall?.copyWith(
            color: scheme.onSurfaceVariant,
          ),
        ),
        Text(
          value,
          style: context.textTheme.bodySmall?.copyWith(
            fontWeight: FontWeight.w800,
            color: fg,
            fontFeatures: const <FontFeature>[FontFeature.tabularFigures()],
          ),
        ),
      ],
    );
  }
}
