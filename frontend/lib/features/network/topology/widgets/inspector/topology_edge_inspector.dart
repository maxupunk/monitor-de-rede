import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/network/models/topology_models.dart';
import 'package:netmonitor_app/features/network/providers/topology_provider.dart';
import 'package:netmonitor_app/features/network/topology/engine/topology_engine.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Painel lateral fixo (desktop >= 900px) para o Inspetor de Enlace.
class TopologyEdgeInspectorCard extends StatelessWidget {
  const TopologyEdgeInspectorCard({
    super.key,
    required this.edge,
    required this.allNodes,
    required this.canWrite,
    required this.onClose,
    required this.onFocusNode,
    required this.onStartLinkTest,
    required this.onConfirmLink,
    required this.onEditLink,
    required this.onDeleteLink,
  });

  final TopologyEdgeModel edge;
  final List<TopologyNodeModel> allNodes;
  final bool canWrite;
  final VoidCallback onClose;
  final ValueChanged<TopologyNodeModel> onFocusNode;
  final VoidCallback onStartLinkTest;
  final VoidCallback onConfirmLink;
  final VoidCallback onEditLink;
  final VoidCallback onDeleteLink;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final edgeStatus = classifyEdgeStatus(edge);
    final linkKind = classifyLinkKind(edge.linkType);
    final linkKindColors = context.semanticColors.resolve(
      linkKind.tone,
      scheme,
    );
    return Card(
      elevation: 4,
      clipBehavior: Clip.antiAlias,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Padding(
            padding: const EdgeInsets.fromLTRB(14, 12, 8, 12),
            child: Row(
              children: <Widget>[
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: <Widget>[
                      Row(
                        children: <Widget>[
                          Flexible(
                            child: Text(
                              isVirtualTopologyEdge(edge)
                                  ? 'Enlace de Hierarquia'
                                  : 'Enlace #${edge.id}',
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: context.textTheme.titleMedium?.copyWith(
                                fontWeight: FontWeight.w800,
                              ),
                            ),
                          ),
                          const SizedBox(width: 8),
                          SemanticChip(
                            label: edgeStatus.label,
                            tone: edgeStatus.tone,
                            compact: true,
                          ),
                        ],
                      ),
                      const SizedBox(height: 3),
                      Row(
                        mainAxisSize: MainAxisSize.min,
                        children: <Widget>[
                          Icon(
                            linkKind.icon,
                            size: 14,
                            color: linkKindColors.foreground,
                          ),
                          const SizedBox(width: 5),
                          Flexible(
                            child: Text(
                              linkKind.label,
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: context.textTheme.bodySmall?.copyWith(
                                color: scheme.onSurfaceVariant,
                                fontWeight: FontWeight.w600,
                              ),
                            ),
                          ),
                        ],
                      ),
                    ],
                  ),
                ),
                IconButton(
                  tooltip: 'Fechar inspetor',
                  visualDensity: VisualDensity.compact,
                  icon: const Icon(Icons.close),
                  onPressed: onClose,
                ),
              ],
            ),
          ),
          const Divider(height: 1),
          Expanded(
            child: SingleChildScrollView(
              padding: const EdgeInsets.all(14),
              child: TopologyEdgeInspectorBody(
                edge: edge,
                allNodes: allNodes,
                canWrite: canWrite,
                onFocusNode: onFocusNode,
                onStartLinkTest: onStartLinkTest,
                onConfirmLink: onConfirmLink,
                onEditLink: onEditLink,
                onDeleteLink: onDeleteLink,
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// Abre o Inspetor de Enlace em bottom sheet adaptativo no mobile (< 900px).
Future<void> showTopologyEdgeInspectorSheet({
  required BuildContext context,
  required TopologyEdgeModel edge,
  required List<TopologyNodeModel> allNodes,
  required bool canWrite,
  required ValueChanged<TopologyNodeModel> onFocusNode,
  required VoidCallback onStartLinkTest,
  required VoidCallback onConfirmLink,
  required VoidCallback onEditLink,
  required VoidCallback onDeleteLink,
}) {
  final linkKind = classifyLinkKind(edge.linkType);
  return showAdaptiveFormSheet<void>(
    context: context,
    title: isVirtualTopologyEdge(edge)
        ? 'Enlace de Hierarquia'
        : 'Enlace #${edge.id}',
    subtitle: linkKind.label,
    builder: (ctx) => TopologyEdgeInspectorBody(
      edge: edge,
      allNodes: allNodes,
      canWrite: canWrite,
      showStatus: true,
      onFocusNode: (node) {
        Navigator.of(ctx).pop();
        onFocusNode(node);
      },
      onStartLinkTest: () {
        Navigator.of(ctx).pop();
        onStartLinkTest();
      },
      onConfirmLink: () {
        Navigator.of(ctx).pop();
        onConfirmLink();
      },
      onEditLink: () {
        Navigator.of(ctx).pop();
        onEditLink();
      },
      onDeleteLink: () {
        Navigator.of(ctx).pop();
        onDeleteLink();
      },
    ),
  );
}

/// Corpo compartilhado do Inspetor de Enlace.
class TopologyEdgeInspectorBody extends ConsumerWidget {
  const TopologyEdgeInspectorBody({
    super.key,
    required this.edge,
    required this.allNodes,
    required this.canWrite,
    required this.onFocusNode,
    required this.onStartLinkTest,
    required this.onConfirmLink,
    required this.onEditLink,
    required this.onDeleteLink,
    this.showStatus = false,
  });

  final TopologyEdgeModel edge;
  final List<TopologyNodeModel> allNodes;
  final bool canWrite;

  /// Mostra a situação ao vivo — o painel do celular não a tem no cabeçalho.
  final bool showStatus;
  final ValueChanged<TopologyNodeModel> onFocusNode;
  final VoidCallback onStartLinkTest;
  final VoidCallback onConfirmLink;
  final VoidCallback onEditLink;
  final VoidCallback onDeleteLink;

  static String _rateLabel(double? bps) =>
      bps == null ? 'Sem leitura' : formatBps(bps);

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final scheme = context.colorScheme;
    final topoState = ref.watch(topologyProvider);
    final liveNodes = topoState.loaded && topoState.nodes.isNotEmpty
        ? topoState.nodes
        : allNodes;
    final liveEdge = topoState.loaded
        ? (topoState.edges.where((e) => e.id == edge.id).firstOrNull ?? edge)
        : edge;
    final byId = <int, TopologyNodeModel>{for (final n in liveNodes) n.id: n};
    final sourceNode = byId[liveEdge.sourceDeviceId];
    final targetNode = byId[liveEdge.targetDeviceId];
    final util = resolveEdgeUtilization(liveEdge);
    final utilTone = utilizationTone(util);
    final utilColors = context.semanticColors.resolve(utilTone, scheme);
    final speedLabel = formatEdgeSpeedLabel(liveEdge);
    final trafficLabel = formatEdgeTrafficLabel(liveEdge);
    final confidencePct = edgeConfidencePercent(liveEdge.confidence);
    final isVirtual = isVirtualTopologyEdge(liveEdge);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (showStatus) ...<Widget>[
          Align(
            alignment: Alignment.centerLeft,
            child: SemanticChip(
              label: classifyEdgeStatus(liveEdge).label,
              tone: classifyEdgeStatus(liveEdge).tone,
            ),
          ),
          const SizedBox(height: 10),
        ],
        NestedPanel(
          padding: const EdgeInsets.all(10),
          child: Row(
            children: <Widget>[
              Expanded(
                child: _EndpointChipButton(
                  label:
                      sourceNode?.name ??
                      liveEdge.sourceDeviceName ??
                      '#${liveEdge.sourceDeviceId}',
                  subtitle: liveEdge.sourceInterfaceName,
                  icon: sourceNode != null
                      ? topologyNodeIcon(sourceNode)
                      : Icons.devices_other_outlined,
                  onTap: sourceNode != null
                      ? () => onFocusNode(sourceNode)
                      : null,
                ),
              ),
              Padding(
                padding: const EdgeInsets.symmetric(horizontal: 6),
                child: Icon(
                  Icons.swap_horiz,
                  size: 20,
                  color: scheme.onSurfaceVariant,
                ),
              ),
              Expanded(
                child: _EndpointChipButton(
                  label:
                      targetNode?.name ??
                      liveEdge.targetDeviceName ??
                      '#${liveEdge.targetDeviceId}',
                  subtitle: liveEdge.targetInterfaceName,
                  icon: targetNode != null
                      ? topologyNodeIcon(targetNode)
                      : Icons.devices_other_outlined,
                  onTap: targetNode != null
                      ? () => onFocusNode(targetNode)
                      : null,
                ),
              ),
            ],
          ),
        ),
        const SizedBox(height: 12),
        if (util != null) ...<Widget>[
          NestedPanel(
            padding: const EdgeInsets.all(12),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Row(
                  children: <Widget>[
                    Text(
                      'Utilização do Enlace',
                      style: context.textTheme.labelMedium?.copyWith(
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    const Spacer(),
                    SemanticChip(
                      label: formatPercent(util * 100),
                      tone: utilTone,
                      compact: true,
                    ),
                  ],
                ),
                const SizedBox(height: 8),
                ClipRRect(
                  borderRadius: BorderRadius.circular(6),
                  child: LinearProgressIndicator(
                    value: util.clamp(0.0, 1.0),
                    minHeight: 8,
                    backgroundColor: scheme.surfaceContainerHighest,
                    color: utilColors.foreground,
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 12),
        ],
        NestedPanel(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 4),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: withDividers(<Widget>[
              if (!isVirtual)
                KeyValueRow(
                  label: 'Descoberta',
                  value: formatDiscoveryMethodLabel(liveEdge.discoveryMethod),
                  trailing: Wrap(
                    spacing: 6,
                    runSpacing: 4,
                    children: <Widget>[
                      SemanticChip(
                        label: liveEdge.confirmed ? 'Confirmado' : 'Automático',
                        tone: liveEdge.confirmed
                            ? SemanticTone.success
                            : SemanticTone.info,
                        compact: true,
                      ),
                      if (liveEdge.stale)
                        const SemanticChip(
                          label: 'Obsoleto',
                          tone: SemanticTone.warning,
                          compact: true,
                        ),
                    ],
                  ),
                )
              else
                KeyValueRow(
                  label: 'Origem',
                  value: formatDiscoveryMethodLabel(liveEdge.discoveryMethod),
                ),
              KeyValueRow(label: 'Velocidade', value: speedLabel),
              if (liveEdge.inBps != null ||
                  liveEdge.outBps != null) ...<Widget>[
                KeyValueRow(
                  label: 'Download (RX)',
                  value: _rateLabel(liveEdge.inBps),
                ),
                KeyValueRow(
                  label: 'Upload (TX)',
                  value: _rateLabel(liveEdge.outBps),
                ),
              ] else if (trafficLabel != null)
                KeyValueRow(label: 'Tráfego ao vivo', value: trafficLabel),
              if (liveEdge.sourceInterfaceName != null)
                KeyValueRow(
                  label: 'Porta origem',
                  value: liveEdge.sourceInterfaceName!,
                  monospace: true,
                ),
              if (liveEdge.targetInterfaceName != null)
                KeyValueRow(
                  label: 'Porta destino',
                  value: liveEdge.targetInterfaceName!,
                  monospace: true,
                ),
              if (confidencePct != null && !isVirtual)
                KeyValueRow(
                  label: 'Confiança',
                  value: formatPercent(confidencePct, digits: 0),
                ),
              if (liveEdge.lastSeenAt != null &&
                  liveEdge.lastSeenAt!.isNotEmpty)
                KeyValueRow(
                  label: 'Última leitura',
                  value: formatRelativeTime(liveEdge.lastSeenAt),
                ),
            ]),
          ),
        ),
        const SizedBox(height: 14),
        SymmetricalActionBar(
          children: <Widget>[
            if (!isVirtual)
              AdaptiveActionButton(
                emphasis: ActionButtonEmphasis.tonal,
                item: ActionBarItem(
                  id: 'link_test',
                  label: 'Testar enlace',
                  icon: Icons.speed,
                  onPressed: onStartLinkTest,
                ),
              ),
            if (canWrite && canConfirmTopologyEdge(liveEdge))
              AdaptiveActionButton(
                item: ActionBarItem(
                  id: 'confirm_link',
                  label: 'Confirmar enlace',
                  icon: Icons.verified_outlined,
                  onPressed: onConfirmLink,
                ),
              ),
            if (canWrite && !isVirtual)
              AdaptiveActionButton(
                item: ActionBarItem(
                  id: 'edit_link',
                  label: 'Editar',
                  icon: Icons.edit_outlined,
                  onPressed: onEditLink,
                ),
              ),
            if (canWrite && !isVirtual)
              AdaptiveActionButton(
                item: ActionBarItem(
                  id: 'delete_link',
                  label: 'Remover link',
                  icon: Icons.delete_outline,
                  destructive: true,
                  onPressed: onDeleteLink,
                ),
              ),
          ],
        ),
      ],
    );
  }
}

class _EndpointChipButton extends StatelessWidget {
  const _EndpointChipButton({
    required this.label,
    required this.icon,
    this.subtitle,
    this.onTap,
  });

  final String label;
  final String? subtitle;
  final IconData icon;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    return Material(
      color: scheme.surface,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(10),
        side: BorderSide(color: scheme.outlineVariant),
      ),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 8),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Row(
                children: <Widget>[
                  Icon(icon, size: 16, color: scheme.primary),
                  const SizedBox(width: 5),
                  Expanded(
                    child: Text(
                      label,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.textTheme.labelMedium?.copyWith(
                        fontWeight: FontWeight.w800,
                      ),
                    ),
                  ),
                ],
              ),
              if (subtitle != null && subtitle!.isNotEmpty) ...<Widget>[
                const SizedBox(height: 2),
                Text(
                  subtitle!,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: context.textTheme.labelSmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                    fontFamily: 'monospace',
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
