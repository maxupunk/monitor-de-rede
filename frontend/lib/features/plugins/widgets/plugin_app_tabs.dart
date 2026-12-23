import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/plugin_presentation.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/providers/plugin_apps_provider.dart';
import 'package:netmonitor_app/features/plugins/utils/plugin_settings_logic.dart';
import 'package:netmonitor_app/features/plugins/utils/fleet_items_logic.dart';
import 'package:netmonitor_app/features/plugins/widgets/fleet_actions.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_fleet_add_sheet.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_output_view.dart';
import 'package:netmonitor_app/shared/device_access/device_access.dart'
    hide CredentialView;
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

typedef FleetOpRunner =
    Future<void> Function(Future<void> Function() op, {String? successMessage});

/// Aba de membros e verificação da frota.
class PluginAppMembersTab extends ConsumerWidget {
  const PluginAppMembersTab({
    super.key,
    required this.pluginId,
    required this.fleet,
    required this.appsState,
    required this.isAdmin,
    required this.runFleetOp,
    this.embedded = false,
    this.showAddButton,
    this.onFleetChanged,
  });

  final int pluginId;
  final FleetView fleet;
  final PluginAppsState appsState;
  final bool isAdmin;
  final FleetOpRunner runFleetOp;
  final bool embedded;
  final bool? showAddButton;
  final VoidCallback? onFleetChanged;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final effectiveShowAdd = showAddButton ?? !embedded;
    final canAddFromToolbar = effectiveShowAdd && fleet.candidates.isNotEmpty;
    final doubtfulCount =
        fleet.members.where((m) => m.compatibility == 'possible').length +
        fleet.candidates.where((c) => c.compatibility == 'possible').length;
    final hasToolbar = isAdmin && (canAddFromToolbar || doubtfulCount > 0);
    final router = GoRouter.maybeOf(context);

    final content = Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (hasToolbar) ...<Widget>[
          LayoutBuilder(
            builder: (context, constraints) {
              final hasBoth = canAddFromToolbar && doubtfulCount > 0;
              final compactLabels = hasBoth && constraints.maxWidth < 440;
              final addLabel = compactLabels
                  ? 'Adicionar (${fleet.candidates.length})'
                  : 'Adicionar equipamento (${fleet.candidates.length})';
              final verifyLabel = compactLabels
                  ? 'Verificar ($doubtfulCount)'
                  : 'Verificar sistema ($doubtfulCount)';

              return SymmetricalActionBar(
                children: <Widget>[
                  if (canAddFromToolbar)
                    FilledButton.icon(
                      style: FilledButton.styleFrom(
                        backgroundColor: context.semanticColors.plugin,
                        foregroundColor: context.semanticColors.onPlugin,
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 10,
                        ),
                      ),
                      onPressed: () async {
                        final added = await showPluginFleetAddSheet(
                          context: context,
                          pluginId: pluginId,
                        );
                        if (added) onFleetChanged?.call();
                      },
                      icon: const Icon(Icons.add, size: 18),
                      label: Text(
                        addLabel,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                  if (doubtfulCount > 0)
                    OutlinedButton.icon(
                      style: OutlinedButton.styleFrom(
                        foregroundColor: context.semanticColors.plugin,
                        side: BorderSide(color: context.semanticColors.plugin),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 10,
                        ),
                      ),
                      onPressed: appsState.identifying
                          ? null
                          : () => runFleetOp(
                              () => ref
                                  .read(pluginAppsProvider.notifier)
                                  .identify(pluginId),
                            ),
                      icon: appsState.identifying
                          ? const SizedBox(
                              width: 14,
                              height: 14,
                              child: CircularProgressIndicator(strokeWidth: 2),
                            )
                          : const Icon(Icons.radar, size: 18),
                      label: Text(
                        verifyLabel,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                ],
              );
            },
          ),
          const SizedBox(height: 12),
        ],
        if (fleet.members.isEmpty)
          EmptyStateView(
            title: 'Nenhum equipamento neste aplicativo',
            description: !isAdmin
                ? 'Peça a um administrador para vincular equipamentos a este aplicativo.'
                : fleet.candidates.isNotEmpty
                ? 'Adicione equipamentos compatíveis para gerenciar em frota.'
                : 'Cadastre um equipamento com IP em Dispositivos para adicioná-lo a esta frota.',
            icon: Icons.devices_outlined,
            tone: SemanticTone.plugin,
            action: isAdmin && fleet.candidates.isEmpty && router != null
                ? FilledButton.tonalIcon(
                    style: FilledButton.styleFrom(
                      backgroundColor: context.semanticColors.pluginContainer,
                      foregroundColor: context.semanticColors.onPluginContainer,
                    ),
                    onPressed: () => router.go('/devices'),
                    icon: const Icon(Icons.add_circle_outline, size: 18),
                    label: const Text('Cadastrar dispositivo'),
                  )
                : null,
          )
        else
          ResponsiveGrid(
            xs: 1,
            sm: 2,
            md: 2,
            lg: 3,
            xl: 3,
            children: fleet.members
                .map((member) {
                  final compat = compatPresentation(member.compatibility);
                  final subtitleParts = <String>[
                    if (member.ipAddress.trim().isNotEmpty)
                      member.ipAddress.trim(),
                    if (member.firmware != null &&
                        member.firmware!.trim().isNotEmpty)
                      member.firmware!.trim(),
                  ];
                  final cleanedReasons = cleanPluginReasonMessages(
                    member.reasons,
                  );
                  final memberActions = <Widget>[
                    if (!member.credentialsReady && isAdmin)
                      FilledButton.icon(
                        style: FilledButton.styleFrom(
                          backgroundColor: context.semanticColors.plugin,
                          foregroundColor: context.semanticColors.onPlugin,
                          padding: const EdgeInsets.symmetric(
                            horizontal: 10,
                            vertical: 10,
                          ),
                        ),
                        onPressed: () async {
                          final ok = await showDeviceAccessDialog(
                            context: context,
                            ref: ref,
                            deviceId: member.deviceId,
                            deviceName: member.deviceName,
                            platformHint: member.platform,
                            lockedTransport: member.missingTransport,
                          );
                          if (ok) {
                            await ref
                                .read(pluginAppsProvider.notifier)
                                .loadFleet(pluginId);
                            onFleetChanged?.call();
                          }
                        },
                        icon: const Icon(Icons.vpn_key_outlined, size: 17),
                        label: const Text(
                          'Configurar acesso',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                    FilledButton.tonalIcon(
                      style: FilledButton.styleFrom(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 10,
                          vertical: 10,
                        ),
                      ),
                      onPressed: () =>
                          context.go('/devices/${member.deviceId}?tab=plugins'),
                      icon: const Icon(Icons.open_in_new, size: 16),
                      label: const Text(
                        'Abrir dispositivo',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                    if (isAdmin)
                      OutlinedButton.icon(
                        style: OutlinedButton.styleFrom(
                          foregroundColor: context.colorScheme.error,
                          side: BorderSide(color: context.colorScheme.error),
                          padding: const EdgeInsets.symmetric(
                            horizontal: 10,
                            vertical: 10,
                          ),
                        ),
                        onPressed: () => runFleetOp(
                          () async {
                            await ref
                                .read(pluginAppsProvider.notifier)
                                .removeMember(pluginId, member.deviceId);
                            onFleetChanged?.call();
                          },
                          successMessage:
                              '"${member.deviceName}" removido da frota.',
                        ),
                        icon: const Icon(Icons.link_off, size: 16),
                        label: const Text(
                          'Tirar da frota',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                  ];

                  return SectionCard(
                    title: member.deviceName,
                    subtitle: subtitleParts.isEmpty
                        ? null
                        : subtitleParts.join(' · '),
                    icon: Icons.router_outlined,
                    iconTone: SemanticTone.plugin,
                    trailing: SemanticChip(
                      label: compat.label,
                      tone: compat.tone,
                      compact: true,
                    ),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: <Widget>[
                        for (final e in member.card.entries)
                          KeyValueRow(
                            label: humanizePluginFieldKey(e.key),
                            value: '${e.value}',
                          ),
                        if (member.compatibility != 'likely' &&
                            member.compatibility != 'validated' &&
                            cleanedReasons.isNotEmpty) ...<Widget>[
                          const SizedBox(height: 6),
                          NestedPanel(
                            tone: SemanticTone.warning,
                            padding: const EdgeInsets.all(10),
                            child: Text(
                              cleanedReasons.join(' · '),
                              style: context.textTheme.bodySmall,
                            ),
                          ),
                        ],
                        if (member.error != null) ...<Widget>[
                          const SizedBox(height: 6),
                          NestedPanel(
                            tone: SemanticTone.error,
                            child: Text(member.error!),
                          ),
                        ],
                        const SizedBox(height: 10),
                        SymmetricalActionBar(
                          primaryFullWidthWhenOdd: true,
                          children: memberActions,
                        ),
                      ],
                    ),
                  );
                })
                .toList(growable: false),
          ),
      ],
    );
    return embedded ? content : SingleChildScrollView(child: content);
  }
}

/// Aba de ações avançadas da frota (`fleetSpec.actions`).
class PluginAppToolsTab extends StatelessWidget {
  const PluginAppToolsTab({
    super.key,
    required this.fleet,
    required this.isAdmin,
    this.embedded = false,
  });

  final FleetView fleet;
  final bool isAdmin;
  final bool embedded;

  @override
  Widget build(BuildContext context) {
    final tools = toolsOf(fleet.plugin.fleet);
    final Widget body = tools.isEmpty
        ? const EmptyStateView(
            title: 'Sem ferramentas avançadas',
            description: 'O que este aplicativo faz está nas outras abas.',
            icon: Icons.build_outlined,
            tone: SemanticTone.plugin,
          )
        : ResponsiveGrid(
            xs: 1,
            sm: 1,
            md: 2,
            lg: 2,
            xl: 3,
            children: <Widget>[
              for (final tool in tools)
                _ToolCard(tool: tool, fleet: fleet, isAdmin: isAdmin),
            ],
          );
    return embedded ? body : SingleChildScrollView(child: body);
  }
}

/// Uma ferramenta, explicada, com o botão que a abre.
class _ToolCard extends StatelessWidget {
  const _ToolCard({
    required this.tool,
    required this.fleet,
    required this.isAdmin,
  });

  final PluginFleetAction tool;
  final FleetView fleet;
  final bool isAdmin;

  @override
  Widget build(BuildContext context) {
    final write = deviceActionOf(fleet.plugin, tool)?.isWrite ?? false;
    return SectionCard(
      title: tool.title,
      subtitle: tool.description,
      icon: write ? Icons.tune : Icons.insights_outlined,
      iconTone: SemanticTone.plugin,
      child: !isAdmin
          ? Text(
              'Só administradores executam esta ferramenta.',
              style: context.textTheme.bodyMedium?.copyWith(
                color: context.colorScheme.onSurface,
              ),
            )
          : SymmetricalActionBar(
              children: <Widget>[
                FilledButton.icon(
                  style: FilledButton.styleFrom(
                    backgroundColor: context.semanticColors.plugin,
                    foregroundColor: context.semanticColors.onPlugin,
                  ),
                  onPressed: fleet.members.isNotEmpty
                      ? () => openFleetAction(
                          context: context,
                          fleet: fleet,
                          actionId: tool.id,
                        )
                      : null,
                  icon: Icon(write ? Icons.tune : Icons.play_arrow, size: 18),
                  label: const Text(
                    'Abrir',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              ],
            ),
    );
  }
}

/// Aba de histórico de lotes da frota (`fleet.batches`).
class PluginAppHistoryTab extends ConsumerWidget {
  const PluginAppHistoryTab({
    super.key,
    required this.fleet,
    required this.appsState,
    required this.isAdmin,
    required this.runFleetOp,
  });

  final FleetView fleet;
  final PluginAppsState appsState;
  final bool isAdmin;
  final FleetOpRunner runFleetOp;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    if (fleet.batches.isEmpty) {
      return const EmptyStateView(
        title: 'Nenhum lote executado ainda',
        icon: Icons.history,
        tone: SemanticTone.plugin,
      );
    }
    return ListView.separated(
      itemCount: fleet.batches.length,
      separatorBuilder: (_, _) => const SizedBox(height: 10),
      itemBuilder: (context, index) {
        final batch = fleet.batches[index];
        final pres = batchStatusPresentation(batch.status);
        return SectionCard(
          padding: EdgeInsets.zero,
          child: ExpansionTile(
            title: Row(
              children: <Widget>[
                Expanded(
                  child: Text(
                    batch.title,
                    style: const TextStyle(fontWeight: FontWeight.w700),
                  ),
                ),
                SemanticChip(label: pres.label, tone: pres.tone, compact: true),
              ],
            ),
            subtitle: Text(
              '${countNoun(batch.devices.length, 'equipamento', 'equipamentos')} · ${formatRelativeTime(batch.createdAt)}',
            ),
            childrenPadding: const EdgeInsets.all(14),
            children: <Widget>[
              if (batch.isRunning && isAdmin)
                Align(
                  alignment: Alignment.centerRight,
                  child: OutlinedButton(
                    onPressed: () => runFleetOp(
                      () => ref
                          .read(pluginAppsProvider.notifier)
                          .cancelBatch(batch.id),
                      successMessage: 'Cancelamento solicitado.',
                    ),
                    child: const Text('Cancelar lote'),
                  ),
                ),
              if (batch.hasPatch && isAdmin) ...<Widget>[
                NestedPanel(
                  tone: SemanticTone.plugin,
                  child: Wrap(
                    spacing: 8,
                    runSpacing: 6,
                    alignment: WrapAlignment.spaceBetween,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: <Widget>[
                      const Text(
                        'Este lote propõe ajustes para os equipamentos.',
                      ),
                      FilledButton.tonal(
                        onPressed: () => runFleetOp(
                          () => ref
                              .read(pluginAppsProvider.notifier)
                              .applyPatch(batch),
                          successMessage: 'Sugestão aplicada com sucesso.',
                        ),
                        child: const Text('Aceitar sugestão'),
                      ),
                    ],
                  ),
                ),
                const SizedBox(height: 8),
              ],
              if (batch.error != null) ...<Widget>[
                NestedPanel(
                  tone: SemanticTone.error,
                  child: Text(batch.error!),
                ),
                const SizedBox(height: 8),
              ],
              if (batch.result != null) ...<Widget>[
                Builder(
                  builder: (context) {
                    final action = fleetActionOf(fleet.plugin, batch.action);
                    return PluginOutputView(
                      output: batch.result,
                      labels: action?.labels ?? const <String, String>{},
                      formats: action?.formats ?? const <String, String>{},
                      order: action?.order ?? const <String>[],
                    );
                  },
                ),
                const SizedBox(height: 8),
              ],
              if (!batch.isRunning && isAdmin)
                if (followUpOf(batch.result) case final followUp?) ...<Widget>[
                  NestedPanel(
                    tone: SemanticTone.plugin,
                    child: Wrap(
                      spacing: 8,
                      runSpacing: 6,
                      alignment: WrapAlignment.spaceBetween,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      children: <Widget>[
                        const Text('Este resultado traz uma sugestão.'),
                        FilledButton.icon(
                          style: FilledButton.styleFrom(
                            backgroundColor: context.semanticColors.plugin,
                            foregroundColor: context.semanticColors.onPlugin,
                          ),
                          onPressed: () => runFleetOp(() async {
                            await applyFleetFollowUp(
                              context: context,
                              ref: ref,
                              fleet: fleet,
                              followUp: followUp,
                            );
                          }),
                          icon: const Icon(Icons.done_all, size: 18),
                          label: Text(followUp.title),
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(height: 8),
                ],
              for (final d in batch.devices)
                ListTile(
                  dense: true,
                  contentPadding: EdgeInsets.zero,
                  title: Text(
                    d.deviceName,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                  subtitle: Text(
                    d.error ??
                        (d.runId != null &&
                                appsState.lastSteps[d.runId!] != null
                            ? appsState.lastSteps[d.runId!]!.request
                            : batchStatusPresentation(d.status).label),
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                  ),
                  trailing: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: <Widget>[
                      if (d.missingTransport != null && isAdmin)
                        TextButton(
                          style: TextButton.styleFrom(
                            visualDensity: VisualDensity.compact,
                            padding: const EdgeInsets.symmetric(horizontal: 8),
                          ),
                          onPressed: () async {
                            final ok = await showDeviceAccessDialog(
                              context: context,
                              ref: ref,
                              deviceId: d.deviceId,
                              deviceName: d.deviceName,
                              lockedTransport: d.missingTransport,
                            );
                            if (ok &&
                                ref
                                    .read(pluginAppsProvider.notifier)
                                    .canRerun(batch.id, d.deviceId)) {
                              await runFleetOp(
                                () => ref
                                    .read(pluginAppsProvider.notifier)
                                    .rerunDevice(
                                      batch.id,
                                      d.deviceId,
                                      confirmWrite: true,
                                    ),
                              );
                            }
                          },
                          child: const Text('Acesso'),
                        ),
                      SemanticChip(
                        label: batchStatusPresentation(d.status).label,
                        tone: batchStatusPresentation(d.status).tone,
                        compact: true,
                      ),
                    ],
                  ),
                ),
            ],
          ),
        );
      },
    );
  }
}

/// Aba de documentação Markdown (`Como usar`).
class PluginAppAboutTab extends StatelessWidget {
  const PluginAppAboutTab({super.key, required this.fleet, this.detail});

  final FleetView fleet;
  final PluginDetail? detail;

  @override
  Widget build(BuildContext context) {
    final usage = detail?.package.usage ?? '';
    return SingleChildScrollView(
      child: SectionCard(
        title: 'Sobre ${fleet.plugin.name}',
        subtitle: '${fleet.plugin.slug} · v${fleet.plugin.version}',
        icon: Icons.help_outline,
        iconTone: SemanticTone.plugin,
        child: usage.trim().isEmpty
            ? Text(
                fleet.plugin.description ??
                    'Sem documentação de uso cadastrada para este plugin.',
              )
            : AppMarkdown(data: usage),
      ),
    );
  }
}
