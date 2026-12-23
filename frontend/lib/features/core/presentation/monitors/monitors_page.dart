import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/monitor_models.dart';
import 'package:netmonitor_app/features/core/presentation/monitors/monitor_actions.dart';
import 'package:netmonitor_app/features/core/presentation/monitors/monitor_form_sheet.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Tela de gestão de Monitores (paridade com `MonitorsPage.vue`).
class MonitorsPage extends ConsumerStatefulWidget {
  const MonitorsPage({super.key, this.initialStatus});

  final String? initialStatus;

  @override
  ConsumerState<MonitorsPage> createState() => _MonitorsPageState();
}

class _MonitorsPageState extends ConsumerState<MonitorsPage> {
  final TextEditingController _searchCtrl = TextEditingController();
  String _statusFilter = 'all';
  String? _typeFilter;
  int? _deviceFilter;

  @override
  void initState() {
    super.initState();
    if (widget.initialStatus != null && widget.initialStatus!.isNotEmpty) {
      _statusFilter = widget.initialStatus!;
    }
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      ref.read(monitorsProvider.notifier).fetchMonitors();
      ref.read(monitorsProvider.notifier).fetchReferenceCatalogs();
    });
  }

  @override
  void didUpdateWidget(covariant MonitorsPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.initialStatus != widget.initialStatus) {
      final next = widget.initialStatus;
      _statusFilter = (next != null && next.isNotEmpty) ? next : 'all';
    }
  }

  @override
  void dispose() {
    _searchCtrl.dispose();
    super.dispose();
  }

  void _clearFilters() {
    _searchCtrl.clear();
    setState(() {
      _statusFilter = 'all';
      _typeFilter = null;
      _deviceFilter = null;
    });
  }

  int get _secondaryFilterCount =>
      (_typeFilter != null ? 1 : 0) + (_deviceFilter != null ? 1 : 0);

  List<MonitorModel> _filtered(List<MonitorModel> all) {
    final q = _searchCtrl.text.trim().toLowerCase();
    return all
        .where((m) {
          if (_statusFilter != 'all' && m.normalizedStatus != _statusFilter) {
            return false;
          }
          if (_typeFilter != null && m.type != _typeFilter) return false;
          if (_deviceFilter != null && m.deviceId != _deviceFilter) {
            return false;
          }
          if (q.isNotEmpty) {
            final match =
                m.name.toLowerCase().contains(q) ||
                m.target.toLowerCase().contains(q) ||
                (m.deviceName?.toLowerCase().contains(q) ?? false);
            if (!match) return false;
          }
          return true;
        })
        .toList(growable: false);
  }

  List<ActiveFilterChipData> _buildActiveChips(MonitorsState state) {
    final chips = <ActiveFilterChipData>[];
    if (_typeFilter != null) {
      chips.add(
        ActiveFilterChipData(
          icon: Icons.category_outlined,
          label: monitorKindLabel(_typeFilter!),
          onDeleted: () => setState(() => _typeFilter = null),
        ),
      );
    }
    if (_deviceFilter != null) {
      final devName = state.devices
          .where((d) => d.id == _deviceFilter)
          .map((d) => d.name)
          .firstOrNull;
      chips.add(
        ActiveFilterChipData(
          icon: Icons.devices_outlined,
          label: devName ?? 'Dispositivo #$_deviceFilter',
          onDeleted: () => setState(() => _deviceFilter = null),
        ),
      );
    }
    return chips;
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(monitorsProvider);
    final auth = ref.watch(authProvider);
    final filtered = _filtered(state.monitors);
    final scheme = context.colorScheme;

    return LayoutBuilder(
      builder: (context, constraints) {
        final width = constraints.maxWidth;
        final isCompact = width < 720;
        final showDesktopKpis = width >= 820;

        final statusItems = <(String, String, int)>[
          ('all', 'Todos', state.totalCount),
          ('up', 'Online', state.upCount),
          ('warning', 'Atenção', state.warningCount),
          ('down', 'Fora do ar', state.downCount),
          if (state.unknownCount > 0 || _statusFilter == 'unknown')
            ('unknown', 'Sem leitura', state.unknownCount),
          ('disabled', 'Desativados', state.disabledCount),
        ];
        final typeOptions = <String>{
          ...kMonitorKinds.map((k) => k.$1),
          ...state.monitors.map((m) => m.type),
          ?_typeFilter,
        };
        final kpis = <Widget>[
          for (final (value, label, count) in statusItems)
            KpiCard(
              label: label,
              value: state.loaded ? formatInteger(count) : '—',
              icon: switch (value) {
                'up' => Icons.check_circle_outline,
                'warning' => Icons.warning_amber_rounded,
                'down' => Icons.error_outline,
                'unknown' => Icons.help_outline,
                'disabled' => Icons.pause_circle_outline,
                _ => Icons.monitor_heart_outlined,
              },
              tone: switch (value) {
                'up' => SemanticTone.success,
                'warning' => SemanticTone.warning,
                'down' => SemanticTone.error,
                'unknown' => SemanticTone.info,
                'disabled' => SemanticTone.secondary,
                _ => SemanticTone.primary,
              },
              onTap: () => setState(() => _statusFilter = value),
            ),
        ];

        return RefreshIndicator(
          onRefresh: () => ref.read(monitorsProvider.notifier).fetchMonitors(),
          child: CustomScrollView(
            physics: const AlwaysScrollableScrollPhysics(),
            slivers: <Widget>[
              SliverToBoxAdapter(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    if (isCompact)
                      Row(
                        children: <Widget>[
                          Expanded(
                            child: Text(
                              'Monitores',
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: context.textTheme.headlineSmall?.copyWith(
                                fontWeight: FontWeight.w800,
                                color: scheme.onSurface,
                              ),
                            ),
                          ),
                          if (auth.canWrite) ...<Widget>[
                            FilledButton.icon(
                              style: FilledButton.styleFrom(
                                visualDensity: VisualDensity.compact,
                                padding: const EdgeInsets.symmetric(
                                  horizontal: 12,
                                  vertical: 8,
                                ),
                              ),
                              onPressed: () => showMonitorFormSheet(
                                context: context,
                                ref: ref,
                              ),
                              icon: const Icon(Icons.add, size: 18),
                              label: const Text('Novo'),
                            ),
                            PopupMenuButton<String>(
                              tooltip: 'Mais ações',
                              icon: const Icon(Icons.more_vert),
                              onSelected: (action) {
                                if (action == 'saas') {
                                  showSaasPresetsSheet(context, ref);
                                }
                              },
                              itemBuilder: (_) =>
                                  const <PopupMenuEntry<String>>[
                                    PopupMenuItem<String>(
                                      value: 'saas',
                                      child: ListTile(
                                        dense: true,
                                        contentPadding: EdgeInsets.zero,
                                        leading: Icon(
                                          Icons.cloud_outlined,
                                          size: 18,
                                        ),
                                        title: Text('Serviços SaaS'),
                                      ),
                                    ),
                                  ],
                            ),
                          ],
                        ],
                      )
                    else
                      Wrap(
                        spacing: 12,
                        runSpacing: 10,
                        alignment: WrapAlignment.spaceBetween,
                        crossAxisAlignment: WrapCrossAlignment.center,
                        children: <Widget>[
                          Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: <Widget>[
                              Text(
                                'Monitores',
                                style: context.textTheme.headlineSmall
                                    ?.copyWith(
                                      fontWeight: FontWeight.w800,
                                      color: scheme.onSurface,
                                    ),
                              ),
                              const SizedBox(height: 2),
                              Text(
                                'Acompanhamento em tempo real de disponibilidade, latência e SNMP',
                                style: context.textTheme.bodyMedium?.copyWith(
                                  color: scheme.onSurfaceVariant,
                                ),
                              ),
                            ],
                          ),
                          if (auth.canWrite)
                            Wrap(
                              spacing: 8,
                              runSpacing: 8,
                              children: <Widget>[
                                OutlinedButton.icon(
                                  onPressed: () =>
                                      showSaasPresetsSheet(context, ref),
                                  icon: const Icon(
                                    Icons.cloud_outlined,
                                    size: 18,
                                  ),
                                  label: const Text('Serviços SaaS'),
                                ),
                                FilledButton.icon(
                                  onPressed: () => showMonitorFormSheet(
                                    context: context,
                                    ref: ref,
                                  ),
                                  icon: const Icon(Icons.add, size: 18),
                                  label: const Text('Novo monitor'),
                                ),
                              ],
                            ),
                        ],
                      ),
                    const SizedBox(height: 10),
                    UnifiedFilterBar(
                      searchController: _searchCtrl,
                      searchHint: 'Buscar por nome, alvo ou dispositivo...',
                      onSearchChanged: (_) => setState(() {}),
                      activeFilterCount: _secondaryFilterCount,
                      filterSheetTitle: 'Filtrar monitores',
                      filterSheetSubtitle:
                          'Refine a lista por tipo de verificação ou dispositivo.',
                      filterSheetBuilder: (sheetCtx, setSheetState) {
                        return ResponsiveFieldRow(
                          breakpoint: 480,
                          children: <Widget>[
                            AppDropdownFormField<String?>(
                              initialValue: _typeFilter,
                              decoration: const InputDecoration(
                                labelText: 'Tipo',
                              ),
                              items: <DropdownMenuItem<String?>>[
                                const DropdownMenuItem<String?>(
                                  value: null,
                                  child: Text(
                                    'Todos os tipos',
                                    overflow: TextOverflow.ellipsis,
                                  ),
                                ),
                                for (final v in typeOptions)
                                  DropdownMenuItem<String?>(
                                    value: v,
                                    child: Text(
                                      monitorKindLabel(v),
                                      overflow: TextOverflow.ellipsis,
                                    ),
                                  ),
                              ],
                              onChanged: (v) {
                                setState(() => _typeFilter = v);
                                setSheetState(() {});
                              },
                            ),
                            if (state.devices.isNotEmpty)
                              AppDropdownFormField<int?>(
                                initialValue:
                                    state.devices.any(
                                      (d) => d.id == _deviceFilter,
                                    )
                                    ? _deviceFilter
                                    : null,
                                decoration: const InputDecoration(
                                  labelText: 'Dispositivo',
                                ),
                                items: <DropdownMenuItem<int?>>[
                                  const DropdownMenuItem<int?>(
                                    value: null,
                                    child: Text(
                                      'Todos os dispositivos',
                                      overflow: TextOverflow.ellipsis,
                                    ),
                                  ),
                                  for (final d in state.devices)
                                    DropdownMenuItem<int?>(
                                      value: d.id,
                                      child: Text(
                                        d.name,
                                        overflow: TextOverflow.ellipsis,
                                      ),
                                    ),
                                ],
                                onChanged: (v) {
                                  setState(() => _deviceFilter = v);
                                  setSheetState(() {});
                                },
                              ),
                          ],
                        );
                      },
                      onClearFilters: () => setState(() {
                        _typeFilter = null;
                        _deviceFilter = null;
                      }),
                      quickChips: showDesktopKpis
                          ? const <Widget>[]
                          : <Widget>[
                              for (final (value, label, count) in statusItems)
                                FilterChip(
                                  visualDensity: VisualDensity.compact,
                                  materialTapTargetSize:
                                      MaterialTapTargetSize.shrinkWrap,
                                  selected: _statusFilter == value,
                                  label: Text(
                                    '$label (${formatInteger(count)})',
                                  ),
                                  onSelected: (_) =>
                                      setState(() => _statusFilter = value),
                                ),
                            ],
                      activeChips: _buildActiveChips(state),
                    ),
                    if (showDesktopKpis) ...<Widget>[
                      const SizedBox(height: 12),
                      ResponsiveGrid(
                        xs: kpis.length,
                        sm: kpis.length,
                        md: kpis.length,
                        lg: kpis.length,
                        xl: kpis.length,
                        children: kpis,
                      ),
                    ],
                    if (state.listError != null && state.monitors.isNotEmpty)
                      Padding(
                        padding: const EdgeInsets.only(top: 12),
                        child: InlineErrorPanel(
                          message:
                              'A lista pode estar desatualizada: ${state.listError}',
                          onRetry: ref
                              .read(monitorsProvider.notifier)
                              .fetchMonitors,
                        ),
                      ),
                    if (showDesktopKpis && _statusFilter != 'all')
                      Padding(
                        padding: const EdgeInsets.only(top: 10),
                        child: Align(
                          alignment: Alignment.centerLeft,
                          child: InputChip(
                            label: Text(
                              'Status: ${statusItems.where((s) => s.$1 == _statusFilter).firstOrNull?.$2 ?? _statusFilter}',
                            ),
                            onDeleted: () =>
                                setState(() => _statusFilter = 'all'),
                          ),
                        ),
                      ),
                    const SizedBox(height: 12),
                  ],
                ),
              ),
              if (state.monitors.isEmpty &&
                  !state.loaded &&
                  state.listError == null)
                const SliverFillRemaining(
                  hasScrollBody: false,
                  child: LoadingStateView(message: 'Carregando monitores...'),
                )
              else if (state.listError != null && state.monitors.isEmpty)
                SliverFillRemaining(
                  hasScrollBody: false,
                  child: ErrorStateView(
                    message: state.listError!,
                    onRetry: () =>
                        ref.read(monitorsProvider.notifier).fetchMonitors(),
                  ),
                )
              else if (filtered.isEmpty)
                SliverFillRemaining(
                  hasScrollBody: false,
                  child: EmptyStateView(
                    title: 'Nenhum monitor encontrado',
                    description: state.monitors.isEmpty
                        ? 'Cadastre seu primeiro monitor para iniciar o acompanhamento.'
                        : 'Ajuste os filtros ou a busca para visualizar outros monitores.',
                    icon: Icons.monitor_heart_outlined,
                    action: auth.canWrite && state.monitors.isEmpty
                        ? FilledButton.icon(
                            onPressed: () => showMonitorFormSheet(
                              context: context,
                              ref: ref,
                            ),
                            icon: const Icon(Icons.add),
                            label: const Text('Novo monitor'),
                          )
                        : state.monitors.isNotEmpty
                        ? OutlinedButton(
                            onPressed: _clearFilters,
                            child: const Text('Limpar filtros'),
                          )
                        : null,
                  ),
                )
              else ...<Widget>[
                SliverList.separated(
                  itemCount: filtered.length,
                  separatorBuilder: (_, _) => const SizedBox(height: 10),
                  itemBuilder: (context, index) {
                    final monitor = filtered[index];
                    return _MonitorListCard(
                      monitor: monitor,
                      canWrite: auth.canWrite,
                      running: state.runningId == monitor.id,
                      onOpenDetail: () => context.go('/monitors/${monitor.id}'),
                      onRunNow: () =>
                          runMonitorWithFeedback(context, ref, monitor),
                      onToggleEnabled: () =>
                          toggleMonitorWithFeedback(context, ref, monitor),
                      onEdit: () => showMonitorFormSheet(
                        context: context,
                        ref: ref,
                        existing: monitor,
                      ),
                      onDelete: () =>
                          deleteMonitorWithFeedback(context, ref, monitor),
                    );
                  },
                ),
                const SliverToBoxAdapter(child: SizedBox(height: 24)),
              ],
            ],
          ),
        );
      },
    );
  }
}

class _MonitorListCard extends StatelessWidget {
  const _MonitorListCard({
    required this.monitor,
    required this.canWrite,
    required this.running,
    required this.onOpenDetail,
    required this.onRunNow,
    required this.onToggleEnabled,
    required this.onEdit,
    required this.onDelete,
  });

  final MonitorModel monitor;
  final bool canWrite;
  final bool running;
  final VoidCallback onOpenDetail;
  final VoidCallback onRunNow;
  final VoidCallback onToggleEnabled;
  final VoidCallback onEdit;
  final VoidCallback onDelete;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final metricText = monitor.isTrafficMonitor
        ? '↓ ${formatBps(monitor.inBps)} · ↑ ${formatBps(monitor.outBps)}'
        : (monitor.gaugeMetric != null
              ? formatMeasuredValue(
                  monitor.gaugeMetric!.value,
                  unit: monitor.gaugeMetric!.unit,
                )
              : formatLatency(monitor.lastLatencyMs));

    return Card(
      elevation: 2,
      shape: RoundedRectangleBorder(borderRadius: AppTheme.borderRadius),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: onOpenDetail,
        child: Padding(
          padding: const EdgeInsets.all(14),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: <Widget>[
                        Wrap(
                          spacing: 8,
                          runSpacing: 4,
                          crossAxisAlignment: WrapCrossAlignment.center,
                          children: <Widget>[
                            MonitorStatusBadge(monitor: monitor, compact: true),
                            Text(
                              monitor.name,
                              style: context.textTheme.titleSmall?.copyWith(
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                            SemanticChip(
                              label: monitor.type.toUpperCase(),
                              tone: SemanticTone.primary,
                              compact: true,
                            ),
                            if (monitor.inMaintenance)
                              const SemanticChip(
                                label: 'Manutenção',
                                tone: SemanticTone.info,
                                icon: Icons.build_circle_outlined,
                                compact: true,
                              ),
                          ],
                        ),
                        const SizedBox(height: 6),
                        Text(
                          monitor.target,
                          maxLines: 2,
                          overflow: TextOverflow.ellipsis,
                          style: context.textTheme.bodySmall?.copyWith(
                            fontFamily: 'monospace',
                            color: scheme.onSurfaceVariant,
                          ),
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(width: 8),
                  ConstrainedBox(
                    constraints: const BoxConstraints(maxWidth: 165),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.end,
                      children: <Widget>[
                        Text(
                          metricText,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: context.textTheme.titleSmall?.copyWith(
                            fontWeight: FontWeight.w800,
                          ),
                        ),
                        const SizedBox(height: 2),
                        Text(
                          monitor.lastCheckedAt == null
                              ? 'Ainda não verificado'
                              : 'Verificado ${formatRelativeTime(monitor.lastCheckedAt)}',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: context.textTheme.labelSmall?.copyWith(
                            color: scheme.onSurfaceVariant,
                          ),
                        ),
                      ],
                    ),
                  ),
                ],
              ),
              const SizedBox(height: 10),
              Wrap(
                spacing: 8,
                runSpacing: 6,
                alignment: WrapAlignment.spaceBetween,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  Wrap(
                    spacing: 8,
                    runSpacing: 4,
                    children: <Widget>[
                      if (monitor.deviceName != null)
                        SemanticChip(
                          label: monitor.deviceName!,
                          tone: SemanticTone.secondary,
                          icon: Icons.devices_outlined,
                          compact: true,
                        ),
                      if (monitor.probeName != null)
                        SemanticChip(
                          label: monitor.probeName!,
                          tone: SemanticTone.info,
                          icon: Icons.sensors,
                          compact: true,
                        ),
                    ],
                  ),
                  Wrap(
                    spacing: 0,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: <Widget>[
                      if (canWrite) ...<Widget>[
                        IconButton(
                          visualDensity: VisualDensity.compact,
                          tooltip: 'Testar agora',
                          icon: running
                              ? const SizedBox(
                                  width: 18,
                                  height: 18,
                                  child: CircularProgressIndicator(
                                    strokeWidth: 2,
                                  ),
                                )
                              : const Icon(Icons.play_arrow_outlined, size: 20),
                          onPressed: running ? null : onRunNow,
                        ),
                        IconButton(
                          visualDensity: VisualDensity.compact,
                          tooltip: monitor.isEnabled
                              ? 'Pausar monitor'
                              : 'Reativar monitor',
                          icon: Icon(
                            monitor.isEnabled
                                ? Icons.pause_circle_outline
                                : Icons.play_circle_outline,
                            size: 20,
                          ),
                          onPressed: onToggleEnabled,
                        ),
                        IconButton(
                          visualDensity: VisualDensity.compact,
                          tooltip: 'Editar monitor',
                          icon: const Icon(Icons.edit_outlined, size: 19),
                          onPressed: onEdit,
                        ),
                        IconButton(
                          visualDensity: VisualDensity.compact,
                          tooltip: 'Excluir monitor',
                          icon: Icon(
                            Icons.delete_outline,
                            size: 19,
                            color: scheme.error,
                          ),
                          onPressed: onDelete,
                        ),
                      ],
                      TextButton(
                        style: TextButton.styleFrom(
                          visualDensity: VisualDensity.compact,
                          padding: const EdgeInsets.symmetric(horizontal: 8),
                        ),
                        onPressed: onOpenDetail,
                        child: const Text('Detalhes'),
                      ),
                    ],
                  ),
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }
}
