import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/docker_models.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/features/servers/utils/docker_presentation.dart';
import 'package:netmonitor_app/features/servers/utils/docker_project_usage.dart';
import 'package:netmonitor_app/features/servers/utils/latest_request.dart';
import 'package:netmonitor_app/features/servers/utils/stacked_usage.dart';
import 'package:netmonitor_app/features/servers/widgets/resource_usage_bar.dart';
import 'package:netmonitor_app/features/servers/widgets/stacked_container_usage_chart.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

const List<({String value, String label})> _kUsageWindows =
    <({String value, String label})>[
      (value: 'live', label: 'Ao vivo'),
      (value: '1h', label: '1h'),
      (value: '6h', label: '6h'),
      (value: '24h', label: '24h'),
      (value: '7d', label: '7d'),
      (value: '30d', label: '30d'),
    ];

/// Abre o diálogo "Uso do projeto" (tela cheia no mobile `< 600px`,
/// diálogo amplo centralizado no desktop `>= 600px`).
Future<void> showProjectUsageDialog(
  BuildContext context, {
  required String groupKey,
  required String groupLabel,
  required bool standalone,
  required List<DockerContainerSummary> initialContainers,
}) {
  return showDialog<void>(
    context: context,
    builder: (_) => ProjectUsageDialog(
      groupKey: groupKey,
      groupLabel: groupLabel,
      standalone: standalone,
      initialContainers: initialContainers,
    ),
  );
}

/// Diálogo de análise de uso de um projeto Docker:
/// - Modo **Ao vivo**: 100% dirigido pelo SSE existente (`dockerProvider`), zero HTTP.
/// - Janelas históricas (`1h`, `6h`, `24h`, `7d`, `30d`): consulta HTTP pontual
///   ao abrir/trocar a janela, compondo o agregado do projeto no frontend a partir
///   do histórico por container já existente (AGENTS.md §9: zero polling).
class ProjectUsageDialog extends ConsumerStatefulWidget {
  const ProjectUsageDialog({
    super.key,
    required this.groupKey,
    required this.groupLabel,
    required this.standalone,
    required this.initialContainers,
  });

  final String groupKey;
  final String groupLabel;
  final bool standalone;
  final List<DockerContainerSummary> initialContainers;

  @override
  ConsumerState<ProjectUsageDialog> createState() => _ProjectUsageDialogState();
}

class _ProjectUsageDialogState extends ConsumerState<ProjectUsageDialog> {
  String _window = 'live';
  ProjectUsageSortKey _sortBy = ProjectUsageSortKey.cpu;
  Map<String, List<ContainerHistoryPoint>>? _historyByName;
  bool _loadingHistory = false;
  String? _historyError;
  int _failedContainers = 0;
  final LatestRequest _historyRequest = LatestRequest();

  List<DockerContainerSummary> _resolveContainers(DockerState docker) {
    final matched = docker.current.containers
        .where((c) {
          final project = c.projectName?.trim() ?? '';
          final key = project.isEmpty
              ? '__standalone__'
              : project.toLowerCase();
          return key == widget.groupKey;
        })
        .toList(growable: false);
    return matched.isNotEmpty ? matched : widget.initialContainers;
  }

  Future<void> _selectWindow(
    String nextWindow,
    List<DockerContainerSummary> containers,
  ) async {
    if (nextWindow == _window) return;
    if (nextWindow == 'live') {
      _historyRequest.invalidate();
      setState(() {
        _window = 'live';
        _loadingHistory = false;
        _historyError = null;
        _failedContainers = 0;
      });
      return;
    }
    setState(() {
      _window = nextWindow;
      _historyByName = null;
      _historyError = null;
      _failedContainers = 0;
    });
    await _loadHistory(nextWindow, containers);
  }

  Future<void> _loadHistory(
    String range,
    List<DockerContainerSummary> containers,
  ) async {
    final ticket = _historyRequest.begin();
    final hostKey = ref.read(dockerProvider).selectedHostKey;
    if (hostKey.isEmpty) {
      setState(() => _loadingHistory = false);
      return;
    }

    final names = containers
        .map(containerDisplayName)
        .where((n) => n.isNotEmpty)
        .toSet()
        .toList(growable: false);
    if (names.isEmpty) {
      setState(() {
        _historyByName = const <String, List<ContainerHistoryPoint>>{};
        _loadingHistory = false;
      });
      return;
    }

    setState(() {
      _loadingHistory = true;
      _historyError = null;
      _failedContainers = 0;
    });

    final notifier = ref.read(dockerProvider.notifier);
    final results = <String, List<ContainerHistoryPoint>>{};
    var failures = 0;
    Object? firstError;

    await Future.wait<void>(
      names.map((name) async {
        try {
          final resp = await notifier.fetchContainerHistory(
            name,
            range,
            hostKey: hostKey,
          );
          results[name] = resp.points;
        } catch (err) {
          failures++;
          firstError ??= err;
          results[name] = const <ContainerHistoryPoint>[];
        }
      }),
    );

    if (!mounted || !_historyRequest.isCurrent(ticket)) return;

    if (failures == names.length && firstError != null) {
      setState(() {
        _loadingHistory = false;
        _historyError = describeError(
          firstError,
          fallback: 'Erro ao carregar histórico do projeto.',
        );
      });
      return;
    }

    setState(() {
      _historyByName = Map<String, List<ContainerHistoryPoint>>.unmodifiable(
        results,
      );
      _failedContainers = failures;
      _loadingHistory = false;
    });
  }

  @override
  Widget build(BuildContext context) {
    final docker = ref.watch(dockerProvider);
    final containers = _resolveContainers(docker);
    final isCompact = MediaQuery.sizeOf(context).width < 600;
    final isLive = _window == 'live';

    final series = isLive
        ? buildLiveProjectUsage(
            containers: containers,
            history: docker.current.aggregateHistory,
            metricFor: docker.current.metricFor,
          )
        : buildHistoricalProjectUsage(
            containers: containers,
            historyByName:
                _historyByName ?? const <String, List<ContainerHistoryPoint>>{},
          );

    final runningCount = containers.where((c) => c.state == 'running').length;
    final title = widget.standalone
        ? 'Uso · ${widget.groupLabel}'
        : 'Uso do projeto · ${widget.groupLabel}';
    final subtitle = isLive
        ? '$runningCount/${containers.length} em execução · Tempo real (SSE)'
        : '$runningCount/${containers.length} em execução · Histórico $_window';

    final body = _ProjectUsageDialogContent(
      title: title,
      subtitle: subtitle,
      selectedWindow: _window,
      sortBy: _sortBy,
      series: series,
      loadingHistory: _loadingHistory,
      historyError: _historyError,
      failedContainers: _failedContainers,
      onClose: () => Navigator.of(context).pop(),
      onWindowChanged: (w) => _selectWindow(w, containers),
      onReloadHistory: () => _loadHistory(_window, containers),
      onSortChanged: (next) => setState(() => _sortBy = next),
    );

    if (isCompact) {
      return Dialog.fullscreen(child: SafeArea(child: body));
    }

    return Dialog(
      insetPadding: const EdgeInsets.all(24),
      shape: RoundedRectangleBorder(borderRadius: AppTheme.borderRadius),
      clipBehavior: Clip.antiAlias,
      child: ConstrainedBox(
        constraints: BoxConstraints(
          maxWidth: 980,
          maxHeight: MediaQuery.sizeOf(context).height * 0.9,
        ),
        child: body,
      ),
    );
  }
}

class _ProjectUsageDialogContent extends StatelessWidget {
  const _ProjectUsageDialogContent({
    required this.title,
    required this.subtitle,
    required this.selectedWindow,
    required this.sortBy,
    required this.series,
    required this.loadingHistory,
    required this.historyError,
    required this.failedContainers,
    required this.onClose,
    required this.onWindowChanged,
    required this.onReloadHistory,
    required this.onSortChanged,
  });

  final String title;
  final String subtitle;
  final String selectedWindow;
  final ProjectUsageSortKey sortBy;
  final ProjectUsageSeries series;
  final bool loadingHistory;
  final String? historyError;
  final int failedContainers;
  final VoidCallback onClose;
  final ValueChanged<String> onWindowChanged;
  final VoidCallback onReloadHistory;
  final ValueChanged<ProjectUsageSortKey> onSortChanged;

  bool get _isLive => selectedWindow == 'live';

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final sortedStats = sortProjectContainerStats(series.stats, sortBy);

    // Mapeia as cores estáveis das séries do gráfico de CPU/RAM para a legenda ranqueada.
    final colorStack = buildStackedUsage(
      series.cpuSamples.isNotEmpty ? series.cpuSamples : series.memorySamples,
      series.labels,
    );
    final seriesColors = <String, Color>{
      for (final layer in colorStack.layers)
        if (layer.id != kOthersLayerId) layer.id: layer.color,
    };

    String Function(String)? timeFormatter;
    String Function(String)? tooltipTimeFormatter;
    if (!_isLive) {
      timeFormatter = (t) => formatAxisTime(t, series.spanMs);
      tooltipTimeFormatter = formatShortDateTime;
    }

    return Material(
      color: scheme.surface,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Padding(
            padding: const EdgeInsets.fromLTRB(16, 12, 8, 12),
            child: Row(
              children: <Widget>[
                Icon(Icons.insights, color: scheme.primary, size: 22),
                const SizedBox(width: 10),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: <Widget>[
                      Text(
                        title,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: context.textTheme.titleMedium?.copyWith(
                          fontWeight: FontWeight.w800,
                        ),
                      ),
                      const SizedBox(height: 2),
                      Text(
                        subtitle,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: context.textTheme.bodySmall?.copyWith(
                          color: scheme.onSurfaceVariant,
                        ),
                      ),
                    ],
                  ),
                ),
                IconButton(
                  tooltip: 'Fechar',
                  onPressed: onClose,
                  icon: const Icon(Icons.close),
                ),
              ],
            ),
          ),
          const Divider(height: 1),
          Expanded(
            child: SingleChildScrollView(
              padding: const EdgeInsets.all(16),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  _ProjectUsageWindowBar(
                    selectedWindow: selectedWindow,
                    loadingHistory: loadingHistory,
                    onChanged: onWindowChanged,
                    onReload: onReloadHistory,
                  ),
                  const SizedBox(height: 12),
                  if (historyError != null)
                    ErrorStateView(
                      message: historyError!,
                      onRetry: onReloadHistory,
                    )
                  else if (loadingHistory)
                    LoadingStateView(
                      message:
                          'Carregando histórico do projeto ($selectedWindow)...',
                    )
                  else ...<Widget>[
                    if (failedContainers > 0) ...<Widget>[
                      NestedPanel(
                        tone: SemanticTone.warning,
                        child: Text(
                          'Histórico parcial: ${countNoun(failedContainers, 'container', 'containers')} sem resposta no período.',
                        ),
                      ),
                      const SizedBox(height: 12),
                    ],
                    _buildKpiStrip(context),
                    const SizedBox(height: 12),
                    _buildChartsGrid(
                      context,
                      timeFormatter,
                      tooltipTimeFormatter,
                    ),
                    const SizedBox(height: 12),
                    _ProjectRankedTableCard(
                      stats: sortedStats,
                      seriesColors: seriesColors,
                      sortBy: sortBy,
                      isLive: _isLive,
                      windowLabel: selectedWindow,
                      onSortChanged: onSortChanged,
                    ),
                  ],
                ],
              ),
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildKpiStrip(BuildContext context) {
    final cpuValue = _isLive ? series.totalCpuCurrent : series.totalCpuAvg;
    final memValue = _isLive
        ? series.totalMemoryCurrentBytes
        : series.totalMemoryAvgBytes;
    final netSubtitle = _isLive ? 'Acumulado' : 'No período $selectedWindow';

    return ResponsiveGrid(
      xs: 2,
      sm: 2,
      md: 4,
      lg: 4,
      xl: 4,
      spacing: 8,
      runSpacing: 8,
      children: <Widget>[
        KpiCard(
          label: _isLive ? 'CPU atual' : 'CPU média',
          value: formatPercent(cpuValue, digits: 1),
          subtitle: _isLive
              ? 'Méd ${formatPercent(series.totalCpuAvg, digits: 1)} · Pico ${formatPercent(series.totalCpuPeak, digits: 1)}'
              : 'Pico ${formatPercent(series.totalCpuPeak, digits: 1)}',
          icon: Icons.memory,
          tone: usageThresholdTone(cpuValue),
        ),
        KpiCard(
          label: _isLive ? 'RAM atual' : 'RAM média',
          value: formatBinaryBytes(memValue, fractionDigits: 1),
          subtitle:
              'Pico ${formatBinaryBytes(series.totalMemoryPeakBytes, fractionDigits: 1)}',
          icon: Icons.sd_storage_outlined,
          tone: SemanticTone.info,
        ),
        KpiCard(
          label: 'Rede ↓ RX',
          value: formatDecimalBytes(series.totalNetRxBytes, fractionDigits: 1),
          subtitle: netSubtitle,
          icon: Icons.arrow_downward,
          tone: SemanticTone.success,
        ),
        KpiCard(
          label: 'Rede ↑ TX',
          value: formatDecimalBytes(series.totalNetTxBytes, fractionDigits: 1),
          subtitle: netSubtitle,
          icon: Icons.arrow_upward,
          tone: SemanticTone.secondary,
        ),
      ],
    );
  }

  Widget _buildChartsGrid(
    BuildContext context,
    String Function(String)? timeFormatter,
    String Function(String)? tooltipTimeFormatter,
  ) {
    final emptyMsg = _isLive
        ? 'Aguardando métricas ao vivo do projeto...'
        : 'Sem dados históricos do projeto no período $selectedWindow.';

    return ResponsiveGrid(
      xs: 1,
      sm: 1,
      md: 2,
      lg: 2,
      xl: 2,
      spacing: 12,
      runSpacing: 12,
      children: <Widget>[
        SectionCard(
          title: 'CPU do projeto por container',
          subtitle: series.cpuSamples.isNotEmpty
              ? (_isLive
                    ? 'Total: ${formatPercent(series.totalCpuCurrent, digits: 1)} · Pico ${formatPercent(series.totalCpuPeak, digits: 1)}'
                    : 'Média: ${formatPercent(series.totalCpuAvg, digits: 1)} · Pico ${formatPercent(series.totalCpuPeak, digits: 1)}')
              : 'Séries empilhadas por container',
          icon: Icons.memory,
          iconTone: SemanticTone.primary,
          child: StackedContainerUsageChart(
            height: 190,
            samples: series.cpuSamples,
            labels: series.labels,
            totalLabel: 'CPU do projeto',
            timeFormatter: timeFormatter,
            tooltipTimeFormatter: tooltipTimeFormatter,
            scaleBase: 10,
            minCeiling: 1,
            valueFormatter: (v) => formatPercent(v, digits: v < 10 ? 1 : 0),
            axisFormatter: (v, interval) =>
                formatPercent(v, digits: interval < 1 ? 1 : 0),
            emptyText: emptyMsg,
          ),
        ),
        SectionCard(
          title: 'RAM do projeto por container',
          subtitle: series.memorySamples.isNotEmpty
              ? (_isLive
                    ? 'Total: ${formatBinaryBytes(series.totalMemoryCurrentBytes)} · Pico ${formatBinaryBytes(series.totalMemoryPeakBytes)}'
                    : 'Média: ${formatBinaryBytes(series.totalMemoryAvgBytes)} · Pico ${formatBinaryBytes(series.totalMemoryPeakBytes)}')
              : 'Séries empilhadas por container',
          icon: Icons.sd_storage_outlined,
          iconTone: SemanticTone.info,
          child: StackedContainerUsageChart(
            height: 190,
            samples: series.memorySamples,
            labels: series.labels,
            totalLabel: 'RAM do projeto',
            timeFormatter: timeFormatter,
            tooltipTimeFormatter: tooltipTimeFormatter,
            scaleBase: 1024,
            minCeiling: 32 * 1024 * 1024,
            valueFormatter: (v) => formatBinaryBytes(
              v,
              fractionDigits: v >= 1024 * 1024 * 1024 ? 1 : 0,
            ),
            axisFormatter: (v, interval) => formatBinaryBytes(
              v,
              fractionDigits:
                  v >= 1024 * 1024 * 1024 && interval < 1024 * 1024 * 1024
                  ? 1
                  : 0,
            ),
            emptyText: emptyMsg,
          ),
        ),
        SectionCard(
          title: 'Rede ↓ Recebido por container',
          subtitle: _isLive
              ? 'Delta por amostra SSE · Acumulado ${formatDecimalBytes(series.totalNetRxBytes)}'
              : 'Total no período: ${formatDecimalBytes(series.totalNetRxBytes)}',
          icon: Icons.arrow_downward,
          iconTone: SemanticTone.success,
          child: StackedContainerUsageChart(
            height: 180,
            samples: series.networkRxSamples,
            labels: series.labels,
            totalLabel: 'RX do projeto',
            timeFormatter: timeFormatter,
            tooltipTimeFormatter: tooltipTimeFormatter,
            scaleBase: 1000,
            minCeiling: 1000,
            valueFormatter: (v) => formatDecimalBytes(v, fractionDigits: 1),
            emptyText: emptyMsg,
          ),
        ),
        SectionCard(
          title: 'Rede ↑ Enviado por container',
          subtitle: _isLive
              ? 'Delta por amostra SSE · Acumulado ${formatDecimalBytes(series.totalNetTxBytes)}'
              : 'Total no período: ${formatDecimalBytes(series.totalNetTxBytes)}',
          icon: Icons.arrow_upward,
          iconTone: SemanticTone.secondary,
          child: StackedContainerUsageChart(
            height: 180,
            samples: series.networkTxSamples,
            labels: series.labels,
            totalLabel: 'TX do projeto',
            timeFormatter: timeFormatter,
            tooltipTimeFormatter: tooltipTimeFormatter,
            scaleBase: 1000,
            minCeiling: 1000,
            valueFormatter: (v) => formatDecimalBytes(v, fractionDigits: 1),
            emptyText: emptyMsg,
          ),
        ),
      ],
    );
  }
}

class _ProjectUsageWindowBar extends StatelessWidget {
  const _ProjectUsageWindowBar({
    required this.selectedWindow,
    required this.loadingHistory,
    required this.onChanged,
    required this.onReload,
  });

  final String selectedWindow;
  final bool loadingHistory;
  final ValueChanged<String> onChanged;
  final VoidCallback onReload;

  @override
  Widget build(BuildContext context) {
    final isLive = selectedWindow == 'live';
    final refreshBtn = isLive
        ? null
        : IconButton.filledTonal(
            tooltip: 'Recarregar histórico do projeto',
            onPressed: loadingHistory ? null : onReload,
            icon: const Icon(Icons.refresh, size: 19),
          );

    return LayoutBuilder(
      builder: (context, constraints) {
        if (constraints.maxWidth < 520) {
          return Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Expanded(
                child: Wrap(
                  spacing: 6,
                  runSpacing: 6,
                  children: _kUsageWindows
                      .map(
                        (opt) => ChoiceChip(
                          selected: selectedWindow == opt.value,
                          visualDensity: VisualDensity.compact,
                          label: Text(opt.label, maxLines: 1, softWrap: false),
                          onSelected: (_) => onChanged(opt.value),
                        ),
                      )
                      .toList(growable: false),
                ),
              ),
              if (refreshBtn != null) ...<Widget>[
                const SizedBox(width: 8),
                refreshBtn,
              ],
            ],
          );
        }

        final segmented = SegmentedButton<String>(
          showSelectedIcon: false,
          style: SegmentedButton.styleFrom(
            visualDensity: VisualDensity.compact,
            padding: const EdgeInsets.symmetric(horizontal: 8),
          ),
          segments: _kUsageWindows
              .map(
                (opt) => ButtonSegment<String>(
                  value: opt.value,
                  label: Text(opt.label, maxLines: 1, softWrap: false),
                ),
              )
              .toList(growable: false),
          selected: <String>{selectedWindow},
          onSelectionChanged: (set) => onChanged(set.first),
        );

        return Row(
          children: <Widget>[
            Expanded(child: segmented),
            if (refreshBtn != null) ...<Widget>[
              const SizedBox(width: 8),
              refreshBtn,
            ],
          ],
        );
      },
    );
  }
}

class _ProjectRankedTableCard extends StatelessWidget {
  const _ProjectRankedTableCard({
    required this.stats,
    required this.seriesColors,
    required this.sortBy,
    required this.isLive,
    required this.windowLabel,
    required this.onSortChanged,
  });

  final List<ProjectContainerUsageStats> stats;
  final Map<String, Color> seriesColors;
  final ProjectUsageSortKey sortBy;
  final bool isLive;
  final String windowLabel;
  final ValueChanged<ProjectUsageSortKey> onSortChanged;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final sortChips = Wrap(
      spacing: 6,
      runSpacing: 4,
      children: <Widget>[
        ChoiceChip(
          selected: sortBy == ProjectUsageSortKey.cpu,
          visualDensity: VisualDensity.compact,
          label: const Text('CPU'),
          onSelected: (_) => onSortChanged(ProjectUsageSortKey.cpu),
        ),
        ChoiceChip(
          selected: sortBy == ProjectUsageSortKey.memory,
          visualDensity: VisualDensity.compact,
          label: const Text('RAM'),
          onSelected: (_) => onSortChanged(ProjectUsageSortKey.memory),
        ),
        ChoiceChip(
          selected: sortBy == ProjectUsageSortKey.network,
          visualDensity: VisualDensity.compact,
          label: const Text('Rede'),
          onSelected: (_) => onSortChanged(ProjectUsageSortKey.network),
        ),
      ],
    );

    return SectionCard(
      title: 'Ranking por container',
      subtitle: isLive
          ? 'Atual, média e pico na janela SSE ao vivo'
          : 'Último ponto, média e pico no período $windowLabel',
      icon: Icons.leaderboard_outlined,
      iconTone: SemanticTone.primary,
      child: stats.isEmpty
          ? const EmptyStateView(
              title: 'Nenhum container encontrado neste projeto',
              icon: Icons.view_in_ar_outlined,
            )
          : Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Row(
                  children: <Widget>[
                    Text(
                      'Ordenar por:',
                      style: context.textTheme.labelMedium?.copyWith(
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                    const SizedBox(width: 8),
                    Expanded(child: sortChips),
                  ],
                ),
                const SizedBox(height: 12),
                LayoutBuilder(
                  builder: (context, constraints) {
                    if (constraints.maxWidth >= 680) {
                      return _buildDesktopTable(context);
                    }
                    return _buildMobileCards(context);
                  },
                ),
              ],
            ),
    );
  }

  Widget _buildDesktopTable(BuildContext context) {
    final scheme = context.colorScheme;
    final headerStyle = context.textTheme.labelSmall?.copyWith(
      color: scheme.onSurfaceVariant,
      fontWeight: FontWeight.w700,
    );

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
          decoration: BoxDecoration(
            color: scheme.surfaceContainerLow,
            borderRadius: BorderRadius.circular(8),
          ),
          child: Row(
            children: <Widget>[
              Expanded(flex: 3, child: Text('Container', style: headerStyle)),
              const SizedBox(width: 8),
              SizedBox(
                width: 170,
                child: Text('CPU (atual / méd / pico)', style: headerStyle),
              ),
              const SizedBox(width: 8),
              SizedBox(
                width: 195,
                child: Text('RAM (atual / méd / pico)', style: headerStyle),
              ),
              const SizedBox(width: 8),
              SizedBox(
                width: 120,
                child: Text('Rede (↓ / ↑)', style: headerStyle),
              ),
            ],
          ),
        ),
        for (var i = 0; i < stats.length; i++)
          _buildDesktopRow(context, stats[i], i),
      ],
    );
  }

  Color _resolveDotColor(String id, int index) {
    if (seriesColors.isNotEmpty) {
      return seriesColors[id] ?? kOthersLayerColor;
    }
    return kStackedChartPalette[index % kStackedChartPalette.length];
  }

  Widget _buildDesktopRow(
    BuildContext context,
    ProjectContainerUsageStats item,
    int index,
  ) {
    final scheme = context.colorScheme;
    final dotColor = _resolveDotColor(item.id, index);
    final stateMeta = containerStateMeta(item.state);

    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 10),
      decoration: BoxDecoration(
        border: Border(
          bottom: BorderSide(
            color: scheme.outlineVariant.withValues(alpha: 0.6),
          ),
        ),
      ),
      child: Row(
        children: <Widget>[
          Expanded(
            flex: 3,
            child: Row(
              children: <Widget>[
                Container(
                  key: ValueKey<String>('project-usage-dot-${item.id}'),
                  width: 10,
                  height: 10,
                  decoration: BoxDecoration(
                    color: dotColor,
                    shape: BoxShape.circle,
                  ),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: <Widget>[
                      Text(
                        item.name,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: context.textTheme.bodyMedium?.copyWith(
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                      Text(
                        '${stateMeta.label} · ${formatPercent(item.cpuSharePercent, digits: 0)} CPU · ${formatPercent(item.memorySharePercent, digits: 0)} RAM',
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
          ),
          const SizedBox(width: 8),
          SizedBox(
            width: 170,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(
                  formatPercent(item.cpuCurrent, digits: 1),
                  style: context.textTheme.bodySmall?.copyWith(
                    fontWeight: FontWeight.w800,
                  ),
                ),
                Text(
                  'Méd ${formatPercent(item.cpuAvg, digits: 1)} · Pico ${formatPercent(item.cpuPeak, digits: 1)}',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: context.textTheme.labelSmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(width: 8),
          SizedBox(
            width: 195,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(
                  formatBinaryBytes(item.memoryCurrentBytes, fractionDigits: 1),
                  style: context.textTheme.bodySmall?.copyWith(
                    fontWeight: FontWeight.w800,
                  ),
                ),
                Text(
                  'Méd ${formatBinaryBytes(item.memoryAvgBytes, fractionDigits: 0)} · Pico ${formatBinaryBytes(item.memoryPeakBytes, fractionDigits: 0)}',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: context.textTheme.labelSmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(width: 8),
          SizedBox(
            width: 120,
            child: ContainerNetworkBadge(
              receivedBytes: item.netRxBytes,
              transmittedBytes: item.netTxBytes,
              vertical: true,
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildMobileCards(BuildContext context) {
    final scheme = context.colorScheme;
    return Column(
      children: <Widget>[
        for (var i = 0; i < stats.length; i++) ...<Widget>[
          if (i > 0) const SizedBox(height: 8),
          Builder(
            builder: (context) {
              final item = stats[i];
              final dotColor = _resolveDotColor(item.id, i);
              return NestedPanel(
                padding: const EdgeInsets.all(10),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Row(
                      children: <Widget>[
                        Container(
                          key: ValueKey<String>('project-usage-dot-${item.id}'),
                          width: 9,
                          height: 9,
                          decoration: BoxDecoration(
                            color: dotColor,
                            shape: BoxShape.circle,
                          ),
                        ),
                        const SizedBox(width: 8),
                        Expanded(
                          child: Text(
                            item.name,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: context.textTheme.titleSmall?.copyWith(
                              fontWeight: FontWeight.w700,
                            ),
                          ),
                        ),
                        const SizedBox(width: 6),
                        Text(
                          '${formatPercent(item.cpuSharePercent, digits: 0)} CPU',
                          style: context.textTheme.labelSmall?.copyWith(
                            color: scheme.primary,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                      ],
                    ),
                    const SizedBox(height: 6),
                    Text(
                      'CPU: ${formatPercent(item.cpuCurrent, digits: 1)} '
                      '(méd ${formatPercent(item.cpuAvg, digits: 1)} · pico ${formatPercent(item.cpuPeak, digits: 1)})',
                      style: context.textTheme.bodySmall,
                    ),
                    const SizedBox(height: 2),
                    Text(
                      'RAM: ${formatBinaryBytes(item.memoryCurrentBytes, fractionDigits: 1)} '
                      '(méd ${formatBinaryBytes(item.memoryAvgBytes, fractionDigits: 0)} · pico ${formatBinaryBytes(item.memoryPeakBytes, fractionDigits: 0)})',
                      style: context.textTheme.bodySmall,
                    ),
                    const SizedBox(height: 4),
                    ContainerNetworkBadge(
                      receivedBytes: item.netRxBytes,
                      transmittedBytes: item.netTxBytes,
                    ),
                  ],
                ),
              );
            },
          ),
        ],
      ],
    );
  }
}
