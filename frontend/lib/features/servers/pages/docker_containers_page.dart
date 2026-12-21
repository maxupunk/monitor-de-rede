import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/docker_models.dart';
import 'package:netmonitor_app/features/servers/models/image_update_models.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/features/servers/providers/image_updates_provider.dart';
import 'package:netmonitor_app/features/servers/utils/image_update_presentation.dart';
import 'package:netmonitor_app/features/servers/utils/server_utils.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_container_detail_sheet.dart';
import 'package:netmonitor_app/features/servers/widgets/project_usage_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/resource_usage_bar.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Aba "Containers" do Docker (`/docker/containers`).
class DockerContainersPage extends ConsumerStatefulWidget {
  const DockerContainersPage({super.key, this.initialStateFilter});

  final String? initialStateFilter;

  @override
  ConsumerState<DockerContainersPage> createState() =>
      _DockerContainersPageState();
}

class _DockerContainersPageState extends ConsumerState<DockerContainersPage> {
  final TextEditingController _searchController = TextEditingController();
  late ContainerStateFilter _filter;
  String _search = '';
  final Set<String> _collapsedGroups = <String>{};

  @override
  void initState() {
    super.initState();
    _filter = _parseFilter(widget.initialStateFilter);
  }

  @override
  void didUpdateWidget(covariant DockerContainersPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.initialStateFilter != widget.initialStateFilter &&
        widget.initialStateFilter != null) {
      setState(() => _filter = _parseFilter(widget.initialStateFilter));
    }
  }

  ContainerStateFilter _parseFilter(String? value) {
    return switch (value) {
      'running' => ContainerStateFilter.running,
      'stopped' => ContainerStateFilter.stopped,
      _ => ContainerStateFilter.all,
    };
  }

  @override
  void dispose() {
    _searchController.dispose();
    super.dispose();
  }

  Future<void> _executeAction(
    DockerContainerSummary container,
    DockerContainerActionMeta action,
  ) async {
    // Defesa em profundidade ADR 014: container protegido nunca para, reinicia, recria ou remove.
    if (container.isProtected && action.key != DockerContainerActionKey.start) {
      return;
    }

    if (action.requiresConfirm) {
      final confirmed = await showConfirmActionDialog(
        context: context,
        title: '${action.label} ${containerDisplayName(container)}?',
        message: action.hint,
        confirmLabel: action.label,
        tone: action.tone,
      );
      if (!confirmed || !mounted) return;
    }

    final ok = await ref
        .read(dockerProvider.notifier)
        .executeContainerAction(container.id, action.key);

    if (ok && mounted) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            action.key == DockerContainerActionKey.update
                ? 'Atualização de ${containerDisplayName(container)} iniciada (acompanhe no painel de operações).'
                : '${action.label} concluído para ${containerDisplayName(container)}.',
          ),
        ),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final docker = ref.watch(dockerProvider);
    final updatesHost = ref.watch(
      imageUpdatesProvider.select((s) => s.hostFor(docker.selectedHostKey)),
    );
    final isAdmin = ref.watch(authProvider).isAdmin;
    final canLifecycle = isAdmin && docker.can('lifecycle');
    final canUpdate = isAdmin && docker.can('update');
    final allContainers = docker.current.containers;
    final hostMemoryBytes = docker.current.status?.memoryTotalBytes ?? 0;
    final aggregateHistory = docker.current.aggregateHistory;
    final counts = containerFilterCounts(allContainers);
    final filtered = filterDockerContainers(allContainers, _search, _filter);
    final allGroups = groupDockerContainers(
      allContainers,
      docker.current.metricFor,
    );
    final fullGroupByKey = <String, ContainerGroup>{
      for (final g in allGroups) g.key: g,
    };
    final groups = groupDockerContainers(filtered, docker.current.metricFor);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        UnifiedFilterBar(
          searchController: _searchController,
          searchHint: 'Buscar container, imagem ou projeto compose...',
          onSearchChanged: (v) => setState(() => _search = v),
          quickChips: <Widget>[
            ChoiceChip(
              selected: _filter == ContainerStateFilter.all,
              visualDensity: VisualDensity.compact,
              label: Text('Todos (${counts[ContainerStateFilter.all]})'),
              onSelected: (_) =>
                  setState(() => _filter = ContainerStateFilter.all),
            ),
            ChoiceChip(
              selected: _filter == ContainerStateFilter.running,
              visualDensity: VisualDensity.compact,
              label: Text(
                'Em execução (${counts[ContainerStateFilter.running]})',
              ),
              onSelected: (_) =>
                  setState(() => _filter = ContainerStateFilter.running),
            ),
            ChoiceChip(
              selected: _filter == ContainerStateFilter.stopped,
              visualDensity: VisualDensity.compact,
              label: Text('Parados (${counts[ContainerStateFilter.stopped]})'),
              onSelected: (_) =>
                  setState(() => _filter = ContainerStateFilter.stopped),
            ),
          ],
        ),
        const SizedBox(height: 14),
        if (filtered.isEmpty)
          EmptyStateView(
            title: allContainers.isEmpty
                ? 'Nenhum container encontrado neste host'
                : 'Nenhum container corresponde ao filtro',
            icon: Icons.view_in_ar_outlined,
          )
        else
          ...groups.map((group) {
            final fullGroup = fullGroupByKey[group.key] ?? group;
            final expanded = !_collapsedGroups.contains(group.key);
            void openProjectUsage() {
              showProjectUsageDialog(
                context,
                groupKey: fullGroup.key,
                groupLabel: fullGroup.label,
                standalone: fullGroup.standalone,
                initialContainers: fullGroup.containers,
              );
            }

            return Padding(
              padding: const EdgeInsets.only(bottom: 12),
              child: Card(
                elevation: 2,
                shape: RoundedRectangleBorder(
                  borderRadius: AppTheme.borderRadius,
                ),
                clipBehavior: Clip.antiAlias,
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    InkWell(
                      onTap: () => setState(() {
                        if (expanded) {
                          _collapsedGroups.add(group.key);
                        } else {
                          _collapsedGroups.remove(group.key);
                        }
                      }),
                      child: Padding(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 14,
                          vertical: 12,
                        ),
                        child: LayoutBuilder(
                          builder: (context, constraints) {
                            final isCompactHeader = constraints.maxWidth < 540;
                            final chips = Wrap(
                              spacing: 6,
                              runSpacing: 4,
                              crossAxisAlignment: WrapCrossAlignment.center,
                              children: <Widget>[
                                SemanticChip(
                                  label:
                                      '${group.running}/${group.containers.length}',
                                  tone: group.running == group.containers.length
                                      ? SemanticTone.success
                                      : SemanticTone.warning,
                                  compact: true,
                                ),
                                SemanticChip(
                                  label:
                                      'CPU ${formatPercent(group.cpuPercent)}',
                                  tone: usageThresholdTone(group.cpuPercent),
                                  compact: true,
                                ),
                                SemanticChip(
                                  label: formatBinaryBytes(group.memoryBytes),
                                  tone: SemanticTone.info,
                                  compact: true,
                                ),
                              ],
                            );
                            final usageButton = Tooltip(
                              message: 'Uso do projeto',
                              child: FilledButton.tonalIcon(
                                onPressed: openProjectUsage,
                                style: FilledButton.styleFrom(
                                  visualDensity: VisualDensity.compact,
                                  padding: EdgeInsets.symmetric(
                                    horizontal: isCompactHeader ? 10 : 12,
                                    vertical: 6,
                                  ),
                                  tapTargetSize:
                                      MaterialTapTargetSize.shrinkWrap,
                                ),
                                icon: const Icon(Icons.insights, size: 16),
                                label: Text(
                                  isCompactHeader ? 'Uso' : 'Uso do projeto',
                                  maxLines: 1,
                                  softWrap: false,
                                ),
                              ),
                            );

                            if (isCompactHeader) {
                              return Column(
                                crossAxisAlignment: CrossAxisAlignment.stretch,
                                children: <Widget>[
                                  Row(
                                    children: <Widget>[
                                      Icon(
                                        expanded
                                            ? Icons.expand_less
                                            : Icons.expand_more,
                                        color: context
                                            .colorScheme
                                            .onSurfaceVariant,
                                      ),
                                      const SizedBox(width: 6),
                                      Expanded(
                                        child: Text(
                                          group.label,
                                          maxLines: 1,
                                          overflow: TextOverflow.ellipsis,
                                          style: context.textTheme.titleSmall
                                              ?.copyWith(
                                                fontWeight: FontWeight.w800,
                                              ),
                                        ),
                                      ),
                                      const SizedBox(width: 8),
                                      usageButton,
                                    ],
                                  ),
                                  const SizedBox(height: 8),
                                  chips,
                                ],
                              );
                            }
                            return Row(
                              children: <Widget>[
                                Icon(
                                  expanded
                                      ? Icons.expand_less
                                      : Icons.expand_more,
                                  color: context.colorScheme.onSurfaceVariant,
                                ),
                                const SizedBox(width: 8),
                                Expanded(
                                  child: Text(
                                    group.label,
                                    maxLines: 1,
                                    overflow: TextOverflow.ellipsis,
                                    style: context.textTheme.titleSmall
                                        ?.copyWith(fontWeight: FontWeight.w800),
                                  ),
                                ),
                                const SizedBox(width: 8),
                                chips,
                                const SizedBox(width: 8),
                                usageButton,
                              ],
                            );
                          },
                        ),
                      ),
                    ),
                    if (expanded) ...<Widget>[
                      const Divider(height: 1),
                      LayoutBuilder(
                        builder: (context, constraints) {
                          final isDesktop = constraints.maxWidth >= 820;
                          return Column(
                            crossAxisAlignment: CrossAxisAlignment.stretch,
                            children: <Widget>[
                              if (isDesktop)
                                const _DesktopContainerColumnsHeader(),
                              ...group.containers.map((container) {
                                final metric = docker.current.metricFor(
                                  container.id,
                                );
                                final updateCheck = updatesHost?.findContainer(
                                  containerId: container.id,
                                  name: containerDisplayName(container),
                                );
                                final actions = allowedContainerActions(
                                  container: container,
                                  canLifecycle: canLifecycle,
                                  canUpdate: canUpdate,
                                  updateCheck: updateCheck,
                                );
                                return _ContainerRowTile(
                                  container: container,
                                  metric: metric,
                                  updateCheck: updateCheck,
                                  actions: actions,
                                  busy: docker.actionLoading,
                                  isDesktop: isDesktop,
                                  showSparklines: constraints.maxWidth >= 380,
                                  projectCpuPercent: fullGroup.cpuPercent,
                                  projectMemoryBytes: fullGroup.memoryBytes,
                                  hostMemoryBytes: hostMemoryBytes,
                                  cpuSparkline: containerCpuSparkline(
                                    aggregateHistory,
                                    container.id,
                                  ),
                                  memorySparkline: containerMemorySparkline(
                                    aggregateHistory,
                                    container.id,
                                  ),
                                  onInspect: () =>
                                      showDockerContainerDetailSheet(
                                        context,
                                        container: container,
                                        onAction: (action) =>
                                            _executeAction(container, action),
                                      ),
                                  onAction: (action) =>
                                      _executeAction(container, action),
                                );
                              }),
                            ],
                          );
                        },
                      ),
                    ],
                  ],
                ),
              ),
            );
          }),
      ],
    );
  }
}

const double _kDesktopCpuColumnWidth = 172;
const double _kDesktopRamColumnWidth = 186;
const double _kDesktopNetColumnWidth = 124;
const double _kDesktopActionsColumnWidth = 96;

class _DesktopContainerColumnsHeader extends StatelessWidget {
  const _DesktopContainerColumnsHeader();

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final style = context.textTheme.labelSmall?.copyWith(
      color: scheme.onSurfaceVariant,
      fontWeight: FontWeight.w700,
    );

    return Container(
      color: scheme.surfaceContainerLow,
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 7),
      child: Row(
        children: <Widget>[
          Expanded(flex: 3, child: Text('Container', style: style)),
          const SizedBox(width: 12),
          SizedBox(
            width: _kDesktopCpuColumnWidth,
            child: Text('CPU', style: style),
          ),
          const SizedBox(width: 12),
          SizedBox(
            width: _kDesktopRamColumnWidth,
            child: Text('RAM', style: style),
          ),
          const SizedBox(width: 12),
          SizedBox(
            width: _kDesktopNetColumnWidth,
            child: Text('Rede', style: style),
          ),
          const SizedBox(width: 8),
          SizedBox(
            width: _kDesktopActionsColumnWidth,
            child: Text('Ações', textAlign: TextAlign.right, style: style),
          ),
        ],
      ),
    );
  }
}

class _ContainerRowTile extends StatelessWidget {
  const _ContainerRowTile({
    required this.container,
    required this.metric,
    this.updateCheck,
    required this.actions,
    required this.busy,
    required this.isDesktop,
    required this.showSparklines,
    required this.projectCpuPercent,
    required this.projectMemoryBytes,
    required this.hostMemoryBytes,
    required this.cpuSparkline,
    required this.memorySparkline,
    required this.onInspect,
    required this.onAction,
  });

  final DockerContainerSummary container;
  final DockerContainerMetrics? metric;
  final ImageUpdateContainerView? updateCheck;
  final List<DockerContainerActionMeta> actions;
  final bool busy;
  final bool isDesktop;
  final bool showSparklines;
  final double projectCpuPercent;
  final int projectMemoryBytes;
  final int hostMemoryBytes;
  final List<double> cpuSparkline;
  final List<double> memorySparkline;
  final VoidCallback onInspect;
  final ValueChanged<DockerContainerActionMeta> onAction;

  @override
  Widget build(BuildContext context) {
    final stateMeta = containerStateMeta(container.state);
    final hasUpdate = updateCheck?.hasUpdate == true;
    final orderedActions = hasUpdate
        ? <DockerContainerActionMeta>[
            ...actions.where((a) => a.key == DockerContainerActionKey.update),
            ...actions.where((a) => a.key != DockerContainerActionKey.update),
          ]
        : actions;
    final primaryAction = orderedActions.isNotEmpty
        ? orderedActions.first
        : null;
    final secondaryActions = orderedActions.length > 1
        ? orderedActions.sublist(1)
        : const <DockerContainerActionMeta>[];

    final identityBlock = Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: <Widget>[
        Wrap(
          spacing: 8,
          runSpacing: 4,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: <Widget>[
            Text(
              containerDisplayName(container),
              style: context.textTheme.titleSmall?.copyWith(
                fontWeight: FontWeight.w700,
              ),
            ),
            SemanticChip(
              label: stateMeta.label,
              tone: stateMeta.tone,
              icon: stateMeta.icon,
              compact: true,
            ),
            if (hasUpdate)
              Tooltip(
                message: imageUpdateStatusTooltip(updateCheck!),
                child: const SemanticChip(
                  label: 'Atualização',
                  tone: SemanticTone.warning,
                  icon: Icons.system_update_alt,
                  compact: true,
                ),
              ),
            if (container.isProtected)
              const Tooltip(
                message:
                    'Protegido (com.netmonitor.protected=true): parar, recriar e remover bloqueados.',
                child: SemanticChip(
                  label: 'Protegido',
                  tone: SemanticTone.info,
                  icon: Icons.shield,
                  compact: true,
                ),
              ),
          ],
        ),
        const SizedBox(height: 4),
        Text(
          '${container.image} · ${shortDockerId(container.id)}',
          style: context.textTheme.bodySmall?.copyWith(
            color: context.colorScheme.onSurfaceVariant,
            fontFamily: 'monospace',
          ),
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
        ),
        if (isDesktop && container.ports.isNotEmpty) ...<Widget>[
          const SizedBox(height: 3),
          Text(
            'Portas: ${container.ports.take(3).map((p) => p.formatted).join(', ')}',
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: context.textTheme.labelSmall?.copyWith(
              color: context.colorScheme.onSurfaceVariant,
            ),
          ),
        ],
      ],
    );

    final actionControls = Row(
      mainAxisSize: MainAxisSize.min,
      mainAxisAlignment: MainAxisAlignment.end,
      children: <Widget>[
        if (primaryAction != null)
          IconButton(
            tooltip: primaryAction.label,
            onPressed: busy ? null : () => onAction(primaryAction),
            icon: Icon(primaryAction.icon),
          ),
        if (secondaryActions.isNotEmpty)
          PopupMenuButton<DockerContainerActionMeta>(
            tooltip: 'Ações do container',
            enabled: !busy,
            onSelected: onAction,
            itemBuilder: (_) => secondaryActions
                .map(
                  (a) => PopupMenuItem<DockerContainerActionMeta>(
                    value: a,
                    child: ListTile(
                      dense: true,
                      leading: Icon(a.icon),
                      title: Text(a.label),
                      subtitle: Text(a.hint, maxLines: 2),
                    ),
                  ),
                )
                .toList(growable: false),
          ),
      ],
    );

    Widget? cpuBar;
    Widget? ramBar;
    if (metric != null) {
      final cpuPct = metric!.cpu.usagePercent;
      final cpuShare = containerProjectShare(cpuPct, projectCpuPercent);
      final cpuSubtitle = projectCpuPercent > 0
          ? '${formatPercent(cpuShare, digits: 0)} da CPU do projeto'
          : null;

      cpuBar = ResourceUsageBar(
        label: isDesktop ? null : 'CPU',
        valueText: formatPercent(cpuPct, digits: 1),
        progress: cpuBarProgress(cpuPct),
        tone: usageThresholdTone(cpuPct),
        subtitle: cpuSubtitle,
        sparklineValues: showSparklines ? cpuSparkline : null,
        tooltip: cpuSubtitle != null
            ? 'CPU: ${formatPercent(cpuPct, digits: 1)} ($cpuSubtitle)'
            : 'CPU: ${formatPercent(cpuPct, digits: 1)}',
      );

      final memRef = resolveMemoryBarMetrics(
        usageBytes: metric!.memory.usageBytes,
        limitBytes: metric!.memory.limitBytes,
        hostMemoryBytes: hostMemoryBytes,
        reportedPercent: metric!.memory.usagePercent,
      );
      final memShare = containerProjectShare(
        metric!.memory.usageBytes,
        projectMemoryBytes,
      );
      final memSubtitle = projectMemoryBytes > 0
          ? '${formatPercent(memShare, digits: 0)} da RAM do projeto'
          : (memRef.referenceBytes > 0
                ? 'de ${formatBinaryBytes(memRef.referenceBytes, fractionDigits: 0)}'
                : null);
      final memTooltip = memRef.referenceBytes > 0
          ? 'RAM: ${formatBinaryBytes(memRef.usageBytes)} / ${formatBinaryBytes(memRef.referenceBytes)}'
                '${memRef.hasDedicatedLimit ? ' (limite)' : ' (host)'}'
          : 'RAM: ${formatBinaryBytes(memRef.usageBytes)}';

      ramBar = ResourceUsageBar(
        label: isDesktop ? null : 'RAM',
        valueText: formatBinaryBytes(memRef.usageBytes),
        secondaryValueText: memRef.percentOfReference != null
            ? formatPercent(memRef.percentOfReference, digits: 0)
            : null,
        progress: memRef.progress,
        tone: usageThresholdTone(
          memRef.percentOfReference ?? 0,
          normal: SemanticTone.info,
          warningAt: 75,
          errorAt: 90,
        ),
        subtitle: memSubtitle,
        sparklineValues: showSparklines ? memorySparkline : null,
        tooltip: memTooltip,
      );
    }

    return InkWell(
      onTap: onInspect,
      child: Container(
        padding: EdgeInsets.symmetric(
          horizontal: isDesktop ? 16 : 12,
          vertical: 12,
        ),
        decoration: BoxDecoration(
          border: Border(
            top: BorderSide(color: context.colorScheme.outlineVariant),
          ),
        ),
        child: isDesktop
            ? Row(
                crossAxisAlignment: CrossAxisAlignment.center,
                children: <Widget>[
                  Expanded(flex: 3, child: identityBlock),
                  const SizedBox(width: 12),
                  if (metric != null) ...<Widget>[
                    SizedBox(width: _kDesktopCpuColumnWidth, child: cpuBar!),
                    const SizedBox(width: 12),
                    SizedBox(width: _kDesktopRamColumnWidth, child: ramBar!),
                    const SizedBox(width: 12),
                    SizedBox(
                      width: _kDesktopNetColumnWidth,
                      child: ContainerNetworkBadge(
                        receivedBytes: metric!.network.receivedBytes,
                        transmittedBytes: metric!.network.transmittedBytes,
                        vertical: true,
                      ),
                    ),
                  ] else
                    SizedBox(
                      width:
                          _kDesktopCpuColumnWidth +
                          _kDesktopRamColumnWidth +
                          _kDesktopNetColumnWidth +
                          24,
                      child: Text(
                        container.status,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: context.textTheme.bodySmall?.copyWith(
                          color: context.colorScheme.onSurfaceVariant,
                        ),
                      ),
                    ),
                  const SizedBox(width: 8),
                  SizedBox(
                    width: _kDesktopActionsColumnWidth,
                    child: actionControls,
                  ),
                ],
              )
            : Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  Row(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: <Widget>[
                      Expanded(child: identityBlock),
                      const SizedBox(width: 4),
                      actionControls,
                    ],
                  ),
                  const SizedBox(height: 8),
                  if (metric != null) ...<Widget>[
                    Row(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: <Widget>[
                        Expanded(child: cpuBar!),
                        const SizedBox(width: 10),
                        Expanded(child: ramBar!),
                      ],
                    ),
                    const SizedBox(height: 8),
                    Wrap(
                      spacing: 12,
                      runSpacing: 4,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      children: <Widget>[
                        ContainerNetworkBadge(
                          receivedBytes: metric!.network.receivedBytes,
                          transmittedBytes: metric!.network.transmittedBytes,
                        ),
                        if (container.ports.isNotEmpty)
                          Text(
                            'Portas: ${container.ports.take(3).map((p) => p.formatted).join(', ')}',
                            style: context.textTheme.bodySmall?.copyWith(
                              color: context.colorScheme.onSurfaceVariant,
                            ),
                          ),
                      ],
                    ),
                  ] else
                    Wrap(
                      spacing: 12,
                      runSpacing: 4,
                      children: <Widget>[
                        Text(
                          container.status,
                          style: context.textTheme.bodySmall?.copyWith(
                            color: context.colorScheme.onSurfaceVariant,
                          ),
                        ),
                        if (container.ports.isNotEmpty)
                          Text(
                            'Portas: ${container.ports.take(3).map((p) => p.formatted).join(', ')}',
                            style: context.textTheme.bodySmall?.copyWith(
                              color: context.colorScheme.onSurfaceVariant,
                            ),
                          ),
                      ],
                    ),
                ],
              ),
      ),
    );
  }
}
