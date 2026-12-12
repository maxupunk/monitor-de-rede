import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/docker_models.dart';
import 'package:netmonitor_app/features/servers/models/image_update_models.dart';
import 'package:netmonitor_app/features/servers/utils/image_update_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Linha de um container na página de Atualizações de Imagens (`/docker/updates`).
class ImageUpdateRow extends StatelessWidget {
  const ImageUpdateRow({
    super.key,
    required this.container,
    required this.canAdmin,
    required this.hostCanUpdate,
    required this.selected,
    this.activeRun,
    this.liveOperation,
    this.busy = false,
    this.onToggleSelected,
    this.onUpdate,
    this.onOpenPolicy,
    this.onOpenHistory,
    this.onRevert,
    this.onOpenCredentials,
    this.onOpenDeploys,
    this.onApproveRun,
    this.onRejectRun,
    this.onCancelRun,
  });

  final ImageUpdateContainerView container;
  final bool canAdmin;
  final bool hostCanUpdate;
  final bool selected;
  final ImageUpdateRunView? activeRun;
  final DockerOperationState? liveOperation;
  final bool busy;
  final ValueChanged<bool>? onToggleSelected;
  final VoidCallback? onUpdate;
  final VoidCallback? onOpenPolicy;
  final VoidCallback? onOpenHistory;
  final VoidCallback? onRevert;
  final VoidCallback? onOpenCredentials;
  final VoidCallback? onOpenDeploys;
  final VoidCallback? onApproveRun;
  final VoidCallback? onRejectRun;
  final VoidCallback? onCancelRun;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final statusMeta = imageUpdateStatusMeta(container.status);
    final tooltip = imageUpdateStatusTooltip(container);
    final plan = planImageUpdateRow(
      container,
      canAdmin: canAdmin,
      runActive: activeRun != null,
    );
    final canSelect = plan.selectable && onToggleSelected != null;
    final showUpdate =
        plan.offers(ImageUpdateRowAction.update) && onUpdate != null;
    final showCredentials =
        plan.offers(ImageUpdateRowAction.addCredential) &&
        onOpenCredentials != null;
    final showDeploys =
        plan.offers(ImageUpdateRowAction.openDeploys) && onOpenDeploys != null;
    final showDigestPair =
        (container.localDigest != null && container.localDigest!.isNotEmpty) ||
        (container.remoteDigest != null && container.remoteDigest!.isNotEmpty);

    final actions = <Widget>[
      if (showDeploys)
        OutlinedButton.icon(
          onPressed: onOpenDeploys,
          icon: const Icon(Icons.rocket_launch_outlined, size: 16),
          label: const Text('Abrir em Deploys'),
        ),
      if (showCredentials)
        OutlinedButton.icon(
          onPressed: onOpenCredentials,
          icon: const Icon(Icons.vpn_key_outlined, size: 16),
          label: const Text('Adicionar credencial'),
        ),
      if (showUpdate)
        FilledButton.tonalIcon(
          onPressed: busy ? null : onUpdate,
          icon: const Icon(Icons.system_update_alt, size: 16),
          label: const Text('Atualizar'),
        ),
    ];

    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
      decoration: BoxDecoration(
        border: Border(top: BorderSide(color: scheme.outlineVariant)),
      ),
      child: LayoutBuilder(
        builder: (context, constraints) {
          // Em tela larga as ações ficam na linha do nome, ao lado do menu;
          // no celular descem para baixo, sem espremer o nome.
          final inline = constraints.maxWidth >= _inlineActionsMinWidth;
          return Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  if (canAdmin && hostCanUpdate)
                    Padding(
                      padding: const EdgeInsets.only(right: 6),
                      child: SizedBox(
                        width: 24,
                        height: 24,
                        child: Checkbox(
                          value: selected,
                          onChanged: canSelect && !busy
                              ? (v) => onToggleSelected!(v ?? false)
                              : null,
                        ),
                      ),
                    ),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: <Widget>[
                        Wrap(
                          spacing: 6,
                          runSpacing: 6,
                          crossAxisAlignment: WrapCrossAlignment.center,
                          children: <Widget>[
                            Text(
                              container.name,
                              style: context.textTheme.titleSmall?.copyWith(
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                            Tooltip(
                              message: tooltip,
                              child: SemanticChip(
                                label: statusMeta.label,
                                tone: statusMeta.tone,
                                icon: statusMeta.icon,
                                compact: true,
                              ),
                            ),
                            SemanticChip(
                              label: formatImageUpdateModeBadge(
                                container.mode,
                                container.modeSource,
                              ),
                              tone: SemanticTone.secondary,
                              compact: true,
                            ),
                          ],
                        ),
                        const SizedBox(height: 4),
                        Text(
                          container.image,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: context.textTheme.bodySmall?.copyWith(
                            fontFamily: 'monospace',
                            color: scheme.onSurfaceVariant,
                          ),
                        ),
                        if (showDigestPair ||
                            (container.remoteChangedAt != null &&
                                container
                                    .remoteChangedAt!
                                    .isNotEmpty)) ...<Widget>[
                          const SizedBox(height: 4),
                          Wrap(
                            spacing: 10,
                            runSpacing: 4,
                            children: <Widget>[
                              if (showDigestPair)
                                Text(
                                  '${shortImageDigest(container.localDigest)} → ${shortImageDigest(container.remoteDigest)}',
                                  style: context.textTheme.bodySmall?.copyWith(
                                    fontFamily: 'monospace',
                                    color: scheme.onSurfaceVariant,
                                  ),
                                ),
                              if (container.remoteChangedAt != null &&
                                  container.remoteChangedAt!.isNotEmpty)
                                Text(
                                  'Publicada ${formatRelativeTime(container.remoteChangedAt)}',
                                  style: context.textTheme.bodySmall?.copyWith(
                                    color: scheme.onSurfaceVariant,
                                  ),
                                ),
                            ],
                          ),
                        ],
                      ],
                    ),
                  ),
                  if (inline && actions.isNotEmpty) ...<Widget>[
                    const SizedBox(width: 12),
                    Wrap(
                      spacing: 8,
                      runSpacing: 6,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      children: actions,
                    ),
                  ],
                  const SizedBox(width: 6),
                  PopupMenuButton<String>(
                    tooltip: 'Mais ações',
                    enabled: !busy,
                    onSelected: (value) {
                      switch (value) {
                        case 'policy':
                          onOpenPolicy?.call();
                        case 'history':
                          onOpenHistory?.call();
                        case 'revert':
                          onRevert?.call();
                      }
                    },
                    itemBuilder: (_) => <PopupMenuEntry<String>>[
                      if (canAdmin && onOpenPolicy != null)
                        const PopupMenuItem<String>(
                          value: 'policy',
                          child: ListTile(
                            contentPadding: EdgeInsets.zero,
                            dense: true,
                            leading: Icon(Icons.tune),
                            title: Text('Política…'),
                          ),
                        ),
                      if (onOpenHistory != null)
                        const PopupMenuItem<String>(
                          value: 'history',
                          child: ListTile(
                            contentPadding: EdgeInsets.zero,
                            dense: true,
                            leading: Icon(Icons.history),
                            title: Text('Histórico'),
                          ),
                        ),
                      if (canAdmin &&
                          hostCanUpdate &&
                          container.hasPreviousImage &&
                          onRevert != null)
                        const PopupMenuItem<String>(
                          value: 'revert',
                          child: ListTile(
                            contentPadding: EdgeInsets.zero,
                            dense: true,
                            leading: Icon(Icons.settings_backup_restore),
                            title: Text('Voltar à versão anterior'),
                          ),
                        ),
                    ],
                  ),
                ],
              ),
              if (container.error != null &&
                  container.error!.trim().isNotEmpty) ...<Widget>[
                const SizedBox(height: 6),
                Text(
                  container.error!,
                  style: context.textTheme.bodySmall?.copyWith(
                    color: scheme.error,
                  ),
                ),
              ],
              if (plan.blockedNote != null) ...<Widget>[
                const SizedBox(height: 6),
                Row(
                  children: <Widget>[
                    Icon(
                      Icons.block,
                      size: 16,
                      color: context.semanticColors.warning,
                    ),
                    const SizedBox(width: 6),
                    Expanded(
                      child: Text(
                        'Não dá para atualizar agora: ${plan.blockedNote}',
                        style: context.textTheme.bodySmall?.copyWith(
                          color: context.semanticColors.warning,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ),
                  ],
                ),
              ],
              if (activeRun != null) ...<Widget>[
                const SizedBox(height: 8),
                _ActiveRunStrip(
                  run: activeRun!,
                  liveOperation: liveOperation,
                  canAdmin: canAdmin,
                  busy: busy,
                  onApprove: onApproveRun,
                  onReject: onRejectRun,
                  onCancel: onCancelRun,
                ),
              ],
              if (!inline && actions.isNotEmpty) ...<Widget>[
                const SizedBox(height: 8),
                Wrap(
                  spacing: 8,
                  runSpacing: 6,
                  alignment: WrapAlignment.end,
                  children: actions,
                ),
              ],
            ],
          );
        },
      ),
    );
  }
}

/// Largura a partir da qual as ações cabem na linha do nome.
const double _inlineActionsMinWidth = 600;

class _ActiveRunStrip extends StatelessWidget {
  const _ActiveRunStrip({
    required this.run,
    required this.canAdmin,
    required this.busy,
    this.liveOperation,
    this.onApprove,
    this.onReject,
    this.onCancel,
  });

  final ImageUpdateRunView run;
  final DockerOperationState? liveOperation;
  final bool canAdmin;
  final bool busy;
  final VoidCallback? onApprove;
  final VoidCallback? onReject;
  final VoidCallback? onCancel;

  @override
  Widget build(BuildContext context) {
    final meta = imageUpdateRunStatusMeta(run.status);
    final stepLine =
        liveOperation?.message ??
        (liveOperation != null && liveOperation!.lines.isNotEmpty
            ? liveOperation!.lines.last
            : run.error);

    return NestedPanel(
      tone: meta.tone,
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            spacing: 8,
            runSpacing: 6,
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              Wrap(
                spacing: 6,
                runSpacing: 4,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  if (run.status == 'running')
                    const SizedBox(
                      width: 14,
                      height: 14,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  else
                    Icon(meta.icon, size: 16),
                  Text(
                    '${meta.label} · ${imageUpdateTriggerLabel(run)}',
                    style: context.textTheme.labelMedium?.copyWith(
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ],
              ),
              if (canAdmin)
                Wrap(
                  spacing: 6,
                  runSpacing: 4,
                  children: <Widget>[
                    if (run.status == 'awaiting_approval' &&
                        onApprove != null) ...<Widget>[
                      FilledButton(
                        onPressed: busy ? null : onApprove,
                        style: FilledButton.styleFrom(
                          visualDensity: VisualDensity.compact,
                          padding: const EdgeInsets.symmetric(horizontal: 10),
                        ),
                        child: const Text('Aprovar'),
                      ),
                      if (onReject != null)
                        OutlinedButton(
                          onPressed: busy ? null : onReject,
                          style: OutlinedButton.styleFrom(
                            visualDensity: VisualDensity.compact,
                            padding: const EdgeInsets.symmetric(horizontal: 10),
                          ),
                          child: const Text('Recusar'),
                        ),
                    ] else if ((run.status == 'queued' ||
                            run.status == 'scheduled') &&
                        onCancel != null)
                      TextButton(
                        onPressed: busy ? null : onCancel,
                        style: TextButton.styleFrom(
                          visualDensity: VisualDensity.compact,
                          padding: const EdgeInsets.symmetric(horizontal: 8),
                        ),
                        child: const Text('Cancelar'),
                      ),
                  ],
                ),
            ],
          ),
          if (stepLine != null && stepLine.trim().isNotEmpty) ...<Widget>[
            const SizedBox(height: 4),
            Text(
              stepLine,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: context.textTheme.bodySmall,
            ),
          ],
        ],
      ),
    );
  }
}
