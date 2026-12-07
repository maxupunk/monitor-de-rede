import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/plugin_presentation.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_kind_widgets.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Cartão de um plugin na Central de Plugins (`/plugins`).
///
/// Exibe de forma clara o tipo do plugin (Geral · Multi-dispositivo vs
/// Por dispositivo), quantos dispositivos o utilizam, o estado efetivo
/// (sem rótulo confuso "Reativar" em embutidos nunca ativados) e ações diretas
/// para instalar, gerenciar dispositivos ou abrir o aplicativo.
class PluginLibraryCard extends StatelessWidget {
  const PluginLibraryCard({
    super.key,
    required this.summary,
    required this.onManageDevices,
    required this.onOpenApp,
    required this.onOpenExclusiveDevice,
    required this.onReview,
    required this.onActivate,
    required this.onDisable,
    required this.onOpenCode,
    required this.onExport,
    required this.onDelete,
  });

  final PluginSummary summary;
  final VoidCallback onManageDevices;
  final VoidCallback onOpenApp;
  final VoidCallback onOpenExclusiveDevice;
  final VoidCallback onReview;
  final VoidCallback onActivate;
  final VoidCallback onDisable;
  final VoidCallback onOpenCode;
  final VoidCallback onExport;
  final VoidCallback onDelete;

  @override
  Widget build(BuildContext context) {
    final kind = pluginKindOf(isGeneral: summary.isGeneral);
    final kindPres = pluginKindPresentation(kind);
    final statusPres = pluginEffectiveStatusPresentation(
      summary.status,
      isNeverActivatedBuiltin: summary.isNeverActivatedBuiltin,
    );
    final sourcePres = pluginSourcePresentation(summary.source);
    final showRisk =
        summary.risk == 'medium' ||
        summary.risk == 'high' ||
        summary.risk == 'critical';

    return SectionCard(
      title: summary.name,
      subtitle: '${summary.slug} · v${summary.version}',
      icon: kindPres.icon,
      iconTone: kindPres.tone,
      trailing: SemanticChip(
        label: statusPres.label,
        tone: statusPres.tone,
        icon: statusPres.icon,
        compact: true,
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          if (summary.description != null &&
              summary.description!.isNotEmpty) ...<Widget>[
            Text(
              summary.description!,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: context.textTheme.bodySmall?.copyWith(
                color: context.colorScheme.onSurfaceVariant,
              ),
            ),
            const SizedBox(height: 10),
          ],
          Wrap(
            spacing: 6,
            runSpacing: 6,
            children: <Widget>[
              PluginKindChips(summary: summary),
              if (summary.installedCount > 0)
                SemanticChip(
                  label: countNoun(
                    summary.installedCount,
                    'dispositivo',
                    'dispositivos',
                  ),
                  tone: SemanticTone.success,
                  icon: Icons.devices_outlined,
                  compact: true,
                ),
              SemanticChip(
                label: sourcePres.label,
                tone: sourcePres.tone,
                compact: true,
              ),
              for (final t in summary.transports)
                SemanticChip(
                  label: t.toUpperCase(),
                  tone: SemanticTone.plugin,
                  compact: true,
                ),
              if (showRisk)
                SemanticChip(
                  label: 'Risco ${severityPresentation(summary.risk!).label}',
                  tone: severityPresentation(summary.risk!).tone,
                  compact: true,
                ),
              if (summary.validatedCount > 0)
                SemanticChip(
                  label: '${summary.validatedCount} validado(s)',
                  tone: SemanticTone.success,
                  compact: true,
                ),
            ],
          ),
          const SizedBox(height: 12),
          Row(
            crossAxisAlignment: CrossAxisAlignment.center,
            children: <Widget>[
              Expanded(
                child: SymmetricalActionBar(
                  children: _buildPrimaryActions(context),
                ),
              ),
              const SizedBox(width: 4),
              PopupMenuButton<String>(
                tooltip: 'Mais opções',
                iconSize: 18,
                padding: EdgeInsets.zero,
                constraints: const BoxConstraints(minWidth: 34, minHeight: 36),
                onSelected: (cmd) {
                  switch (cmd) {
                    case 'devices':
                      onManageDevices();
                    case 'activate':
                      onActivate();
                    case 'code':
                      onOpenCode();
                    case 'export':
                      onExport();
                    case 'disable':
                      onDisable();
                    case 'delete':
                      onDelete();
                  }
                },
                itemBuilder: (_) => <PopupMenuEntry<String>>[
                  if (summary.canInstallOnDevices &&
                      !summary.isExclusiveToDevice)
                    const PopupMenuItem<String>(
                      value: 'devices',
                      child: Text('Gerenciar dispositivos'),
                    ),
                  if (summary.isNeverActivatedBuiltin)
                    const PopupMenuItem<String>(
                      value: 'activate',
                      child: Text('Ativar na biblioteca'),
                    ),
                  PopupMenuItem<String>(
                    value: 'code',
                    child: Text(
                      summary.source == 'builtin'
                          ? 'Ver código'
                          : 'Editar código',
                    ),
                  ),
                  const PopupMenuItem<String>(
                    value: 'export',
                    child: Text('Exportar pacote'),
                  ),
                  if (summary.status == 'active')
                    const PopupMenuItem<String>(
                      value: 'disable',
                      child: Text('Desativar'),
                    ),
                  if (summary.source != 'builtin')
                    const PopupMenuItem<String>(
                      value: 'delete',
                      child: Text('Excluir'),
                    ),
                ],
              ),
            ],
          ),
        ],
      ),
    );
  }

  List<Widget> _buildPrimaryActions(BuildContext context) {
    const pad = EdgeInsets.symmetric(horizontal: 10, vertical: 10);
    final devicesLabel = summary.installedCount > 0
        ? 'Dispositivos (${summary.installedCount})'
        : 'Instalar';

    switch (summary.status) {
      case 'quarantine':
        return <Widget>[
          FilledButton.icon(
            style: FilledButton.styleFrom(padding: pad),
            onPressed: onReview,
            icon: const Icon(Icons.security_outlined, size: 16),
            label: const Text(
              'Revisar segurança',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            ),
          ),
        ];
      case 'draft':
        return <Widget>[
          FilledButton.tonalIcon(
            style: FilledButton.styleFrom(padding: pad),
            onPressed: onOpenCode,
            icon: const Icon(Icons.science_outlined, size: 16),
            label: const Text(
              'Editar e testar',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            ),
          ),
          if (!summary.isExclusiveToDevice)
            OutlinedButton.icon(
              style: OutlinedButton.styleFrom(padding: pad),
              onPressed: onManageDevices,
              icon: const Icon(Icons.devices_outlined, size: 16),
              label: Text(
                devicesLabel,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
        ];
      case 'tested':
        return <Widget>[
          FilledButton.icon(
            style: FilledButton.styleFrom(
              backgroundColor: context.semanticColors.plugin,
              foregroundColor: context.semanticColors.onPlugin,
              padding: pad,
            ),
            onPressed: onActivate,
            icon: const Icon(Icons.check_circle_outline, size: 16),
            label: const Text(
              'Ativar',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            ),
          ),
          if (!summary.isExclusiveToDevice)
            OutlinedButton.icon(
              style: OutlinedButton.styleFrom(padding: pad),
              onPressed: onManageDevices,
              icon: const Icon(Icons.devices_outlined, size: 16),
              label: Text(
                devicesLabel,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
        ];
      case 'disabled':
        if (summary.isNeverActivatedBuiltin) {
          return <Widget>[
            FilledButton.icon(
              style: FilledButton.styleFrom(
                backgroundColor: context.semanticColors.plugin,
                foregroundColor: context.semanticColors.onPlugin,
                padding: pad,
              ),
              onPressed: onManageDevices,
              icon: const Icon(Icons.download_outlined, size: 16),
              label: const Text(
                'Instalar',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
          ];
        }
        return <Widget>[
          FilledButton.tonalIcon(
            style: FilledButton.styleFrom(padding: pad),
            onPressed: onActivate,
            icon: const Icon(Icons.power_settings_new, size: 16),
            label: const Text(
              'Ativar',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            ),
          ),
          if (summary.installedCount > 0 && !summary.isExclusiveToDevice)
            OutlinedButton.icon(
              style: OutlinedButton.styleFrom(padding: pad),
              onPressed: onManageDevices,
              icon: const Icon(Icons.devices_outlined, size: 16),
              label: Text(
                devicesLabel,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
        ];
      default:
        // status == 'active'
        if (summary.opensApp) {
          return <Widget>[
            FilledButton.icon(
              style: FilledButton.styleFrom(
                backgroundColor: context.semanticColors.plugin,
                foregroundColor: context.semanticColors.onPlugin,
                padding: pad,
              ),
              onPressed: onOpenApp,
              icon: const Icon(Icons.apps, size: 16),
              label: const Text(
                'Abrir aplicativo',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
            OutlinedButton.icon(
              style: OutlinedButton.styleFrom(padding: pad),
              onPressed: onManageDevices,
              icon: const Icon(Icons.devices_outlined, size: 16),
              label: Text(
                devicesLabel,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
          ];
        }
        if (summary.isExclusiveToDevice) {
          return <Widget>[
            FilledButton.icon(
              style: FilledButton.styleFrom(
                backgroundColor: context.semanticColors.plugin,
                foregroundColor: context.semanticColors.onPlugin,
                padding: pad,
              ),
              onPressed: onOpenExclusiveDevice,
              icon: const Icon(Icons.open_in_new, size: 16),
              label: const Text(
                'Abrir no dispositivo',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
          ];
        }
        if (summary.installedCount == 0) {
          return <Widget>[
            FilledButton.icon(
              style: FilledButton.styleFrom(
                backgroundColor: context.semanticColors.plugin,
                foregroundColor: context.semanticColors.onPlugin,
                padding: pad,
              ),
              onPressed: onManageDevices,
              icon: const Icon(Icons.download_outlined, size: 16),
              label: const Text(
                'Instalar',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
          ];
        }
        return <Widget>[
          FilledButton.tonalIcon(
            style: FilledButton.styleFrom(padding: pad),
            onPressed: onManageDevices,
            icon: const Icon(Icons.devices_outlined, size: 16),
            label: Text(
              devicesLabel,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            ),
          ),
        ];
    }
  }
}
