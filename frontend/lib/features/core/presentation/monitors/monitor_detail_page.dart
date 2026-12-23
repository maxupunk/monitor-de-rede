import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/models/pagination.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/core/utils/latest_request.dart';
import 'package:netmonitor_app/features/core/models/alert_models.dart';
import 'package:netmonitor_app/features/core/models/monitor_models.dart';
import 'package:netmonitor_app/features/core/presentation/alerts/alert_dialogs.dart';
import 'package:netmonitor_app/features/core/presentation/alerts/alert_presentation.dart';
import 'package:netmonitor_app/features/core/presentation/monitors/monitor_actions.dart';
import 'package:netmonitor_app/features/core/presentation/monitors/monitor_form_sheet.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Página completa de detalhes do monitor (`/monitors/:id`).
class MonitorDetailPage extends StatelessWidget {
  const MonitorDetailPage({super.key, required this.monitorId});

  final int monitorId;

  @override
  Widget build(BuildContext context) {
    return MonitorDetailView(
      monitorId: monitorId,
      onClose: () {
        if (context.canPop()) {
          context.pop();
        } else {
          context.go('/monitors');
        }
      },
    );
  }
}

/// View reutilizável (página dedicada ou modal embutido — paridade com `MonitorDetailView.vue`).
class MonitorDetailView extends ConsumerStatefulWidget {
  const MonitorDetailView({
    super.key,
    required this.monitorId,
    this.onClose,
    this.embedded = false,
  });

  final int monitorId;
  final VoidCallback? onClose;
  final bool embedded;

  @override
  ConsumerState<MonitorDetailView> createState() => _MonitorDetailViewState();
}

class _MonitorDetailViewState extends ConsumerState<MonitorDetailView> {
  int _uptimeHours = 24;
  MonitorUptimeResponse? _uptime;
  String? _uptimeError;
  final LatestRequest _uptimeRequest = LatestRequest();
  Map<String, dynamic>? _baseline;

  /// A busca do monitor já terminou: antes disso, faltar não é "não existe".
  bool _fetched = false;

  bool _historyExpanded = false;
  bool _historyLoading = false;
  String? _historyError;
  final LatestRequest _historyRequest = LatestRequest();
  List<MonitorResult> _historyResults = const <MonitorResult>[];
  PaginationMeta? _historyMeta;

  bool _alertsExpanded = false;
  bool _alertsLoading = false;
  String? _alertsError;
  final LatestRequest _alertsRequest = LatestRequest();
  List<AlertEvent> _monitorAlerts = const <AlertEvent>[];
  PaginationMeta? _alertsMeta;

  VoidCallback? _unsubAlerts;
  VoidCallback? _unsubResults;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) => _loadAll());
    final bus = ref.read(sseServiceProvider.notifier);
    _unsubAlerts = bus.onEvent(
      <String>[
        'alert:triggered',
        'alert:updated',
        'alert:resolved',
        'alert:acknowledged',
        'alert:silenced',
        'stream:connected',
        'stream:resync',
      ],
      (data, event) {
        final monId = parseIntOrNull(data['monitorId']);
        final mine =
            monId == widget.monitorId || event.type.startsWith('stream:');
        if (mine && _alertsExpanded && mounted) {
          _loadAlerts(page: 1, append: false);
        }
      },
    );
    // O percentual do período é calculado na central: acompanha cada
    // verificação nova, com as rajadas agrupadas pelo barramento.
    _unsubResults = bus.onEvent(
      <String>['monitor:result', 'stream:connected', 'stream:resync'],
      (data, event) {
        final monId = parseIntOrNull(data['monitorId']);
        if (monId != widget.monitorId && !event.type.startsWith('stream:')) {
          return;
        }
        bus.scheduleRefresh('monitor-uptime:${widget.monitorId}', () async {
          if (mounted) await _loadUptime();
        });
      },
    );
  }

  @override
  void didUpdateWidget(covariant MonitorDetailView oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.monitorId != widget.monitorId) {
      setState(() {
        _fetched = false;
        _uptime = null;
        _uptimeError = null;
        _baseline = null;
        _historyExpanded = false;
        _alertsExpanded = false;
        _historyRequest.invalidate();
        _alertsRequest.invalidate();
        _historyLoading = false;
        _alertsLoading = false;
        _historyResults = const <MonitorResult>[];
        _historyMeta = null;
        _monitorAlerts = const <AlertEvent>[];
        _alertsMeta = null;
      });
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) _loadAll();
      });
    }
  }

  @override
  void dispose() {
    _unsubAlerts?.call();
    _unsubResults?.call();
    super.dispose();
  }

  Future<void> _loadAll() async {
    if (!mounted) return;
    final id = widget.monitorId;
    final notifier = ref.read(monitorsProvider.notifier);
    final mon = await notifier.fetchMonitorById(id);
    if (!mounted || id != widget.monitorId) return;
    setState(() => _fetched = true);
    if (mon == null) return;
    await _loadUptime();
    if (mon.isSnmpGauge) return;
    final base = await notifier.fetchBaseline(id);
    if (!mounted || id != widget.monitorId) return;
    setState(() => _baseline = base);
  }

  Future<void> _loadUptime() async {
    final ticket = _uptimeRequest.begin();
    MonitorUptimeResponse? uptime;
    String? error;
    try {
      uptime = await ref
          .read(monitorsProvider.notifier)
          .fetchUptime(widget.monitorId, hours: _uptimeHours);
    } catch (err) {
      error = describeError(err);
    }
    if (!mounted || !_uptimeRequest.isCurrent(ticket)) return;
    setState(() {
      _uptime = uptime;
      _uptimeError = error;
    });
  }

  Future<void> _changeUptimeRange(int hours) async {
    setState(() {
      _uptimeHours = hours;
      // O número do período anterior não vale sob o rótulo do novo.
      _uptime = null;
      _uptimeError = null;
    });
    await _loadUptime();
  }

  Future<void> _loadHistory({int page = 1, bool append = false}) async {
    final ticket = _historyRequest.begin();
    setState(() {
      _historyLoading = true;
      _historyError = null;
    });
    try {
      final res = await ref
          .read(monitorsProvider.notifier)
          .fetchMonitorResultsPage(widget.monitorId, page: page, limit: 30);
      if (!mounted || !_historyRequest.isCurrent(ticket)) return;
      setState(() {
        _historyResults = append
            ? appendPage(_historyResults, res.data, (r) => r.id)
            : res.data;
        _historyMeta = res.meta;
        _historyLoading = false;
      });
    } catch (err) {
      if (!mounted || !_historyRequest.isCurrent(ticket)) return;
      setState(() {
        _historyLoading = false;
        _historyError = describeError(err);
      });
    }
  }

  Future<void> _loadAlerts({int page = 1, bool append = false}) async {
    final ticket = _alertsRequest.begin();
    setState(() {
      _alertsLoading = true;
      _alertsError = null;
    });
    try {
      final res = await ref
          .read(monitorsProvider.notifier)
          .fetchMonitorAlertsPage(widget.monitorId, page: page, limit: 25);
      if (!mounted || !_alertsRequest.isCurrent(ticket)) return;
      setState(() {
        _monitorAlerts = append
            ? appendPage(_monitorAlerts, res.data, (a) => a.id)
            : res.data;
        _alertsMeta = res.meta;
        _alertsLoading = false;
      });
    } catch (err) {
      if (!mounted || !_alertsRequest.isCurrent(ticket)) return;
      setState(() {
        _alertsLoading = false;
        _alertsError = describeError(err);
      });
    }
  }

  static double? _instant(String raw) =>
      parseDateOrNull(raw)?.millisecondsSinceEpoch.toDouble();

  static List<MetricSeriesPoint> _samples(List<MonitorGaugeSample> history) =>
      <MetricSeriesPoint>[
        for (final sample in history)
          if (_instant(sample.recordedAt) case final x?)
            MetricSeriesPoint(x: x, y: sample.value),
      ]..sort((a, b) => a.x.compareTo(b.x));

  @override
  Widget build(BuildContext context) {
    final monitorsState = ref.watch(monitorsProvider);
    final auth = ref.watch(authProvider);
    final monitor = monitorsState.currentMonitor?.id == widget.monitorId
        ? monitorsState.currentMonitor
        : null;

    if (!_fetched && monitor == null) {
      return const LoadingStateView(
        message: 'Carregando detalhes do monitor...',
      );
    }
    if (monitor == null) {
      return ErrorStateView(
        message: monitorsState.error ?? 'Monitor não encontrado.',
        onRetry: _loadAll,
      );
    }

    // Uma verificação sem resposta fica como lacuna: ligar os vizinhos
    // esconderia a queda.
    final latencyPoints = <MetricSeriesPoint>[
      for (final result in monitor.recentResults)
        if (_instant(result.finishedAt) case final x?)
          if (result.latencyMs case final latency?)
            MetricSeriesPoint(x: x, y: latency)
          else
            MetricSeriesPoint.gap(x),
    ]..sort((a, b) => a.x.compareTo(b.x));

    final inPoints = _samples(monitor.inHistory);
    final outPoints = _samples(monitor.outHistory);
    final gaugePoints = _samples(monitor.gaugeHistory);
    final uptime = _uptime;
    final noData = uptime != null && !uptime.hasData;
    final period = switch (_uptimeHours) {
      24 => '24h',
      168 => '7d',
      _ => '30d',
    };

    return RefreshIndicator(
      onRefresh: _loadAll,
      child: ListView(
        children: <Widget>[
          Row(
            children: <Widget>[
              if (!widget.embedded && widget.onClose != null) ...<Widget>[
                IconButton(
                  tooltip: 'Voltar',
                  icon: const Icon(Icons.arrow_back),
                  onPressed: widget.onClose,
                ),
                const SizedBox(width: 4),
              ],
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Wrap(
                      spacing: 8,
                      runSpacing: 6,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      children: <Widget>[
                        Text(
                          monitor.name,
                          style: context.textTheme.headlineSmall?.copyWith(
                            fontWeight: FontWeight.w800,
                          ),
                        ),
                        MonitorStatusBadge(monitor: monitor),
                        SemanticChip(
                          label: monitor.type.toUpperCase(),
                          tone: SemanticTone.primary,
                          compact: true,
                        ),
                        if (monitor.inMaintenance)
                          const SemanticChip(
                            label: 'Em manutenção',
                            tone: SemanticTone.info,
                            icon: Icons.build_circle_outlined,
                            compact: true,
                          ),
                      ],
                    ),
                    const SizedBox(height: 4),
                    Text(
                      <String>[
                        if (monitor.target.isNotEmpty) monitor.target,
                        'Verifica a cada ${formatDurationSeconds(monitor.intervalSeconds)}',
                        monitor.lastCheckedAt == null
                            ? 'ainda não verificado'
                            : 'última ${formatRelativeTime(monitor.lastCheckedAt)}',
                      ].join(' · '),
                      style: context.textTheme.bodySmall?.copyWith(
                        color: context.colorScheme.onSurfaceVariant,
                      ),
                    ),
                  ],
                ),
              ),
            ],
          ),
          const SizedBox(height: 12),
          if (auth.canWrite)
            SymmetricalActionBar(
              spacing: 8,
              runSpacing: 8,
              children: <Widget>[
                FilledButton.icon(
                  onPressed: monitorsState.runningId == monitor.id
                      ? null
                      : () => runMonitorWithFeedback(context, ref, monitor),
                  icon: monitorsState.runningId == monitor.id
                      ? const SizedBox(
                          width: 16,
                          height: 16,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        )
                      : const Icon(Icons.play_arrow, size: 18),
                  label: Text(
                    monitorsState.runningId == monitor.id
                        ? 'Testando…'
                        : 'Testar agora',
                  ),
                ),
                OutlinedButton.icon(
                  onPressed: () =>
                      toggleMonitorWithFeedback(context, ref, monitor),
                  icon: Icon(
                    monitor.isEnabled ? Icons.pause : Icons.play_arrow_outlined,
                    size: 18,
                  ),
                  label: Text(monitor.isEnabled ? 'Pausar' : 'Ativar'),
                ),
                OutlinedButton.icon(
                  onPressed: () async {
                    final ok = await showMonitorFormSheet(
                      context: context,
                      ref: ref,
                      existing: monitor,
                    );
                    if (ok) await _loadAll();
                  },
                  icon: const Icon(Icons.edit_outlined, size: 18),
                  label: const Text('Editar'),
                ),
                OutlinedButton.icon(
                  onPressed: () async {
                    final deleted = await deleteMonitorWithFeedback(
                      context,
                      ref,
                      monitor,
                    );
                    if (deleted && mounted) widget.onClose?.call();
                  },
                  icon: Icon(
                    Icons.delete_outline,
                    size: 18,
                    color: context.colorScheme.error,
                  ),
                  label: Text(
                    'Excluir',
                    style: TextStyle(color: context.colorScheme.error),
                  ),
                ),
              ],
            ),
          const SizedBox(height: 14),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              Text(
                'Disponibilidade',
                style: context.textTheme.titleSmall?.copyWith(
                  fontWeight: FontWeight.w700,
                ),
              ),
              SegmentedButton<int>(
                showSelectedIcon: false,
                style: const ButtonStyle(visualDensity: VisualDensity.compact),
                segments: const <ButtonSegment<int>>[
                  ButtonSegment<int>(value: 24, label: Text('24h')),
                  ButtonSegment<int>(value: 168, label: Text('7d')),
                  ButtonSegment<int>(value: 720, label: Text('30d')),
                ],
                selected: <int>{_uptimeHours},
                onSelectionChanged: (s) => _changeUptimeRange(s.first),
              ),
            ],
          ),
          const SizedBox(height: 10),
          if (_uptimeError != null) ...<Widget>[
            InlineErrorPanel(
              message:
                  'Não foi possível calcular a disponibilidade: $_uptimeError',
              onRetry: _loadUptime,
            ),
            const SizedBox(height: 10),
          ],
          ResponsiveGrid(
            xs: 2,
            sm: 2,
            md: 4,
            lg: 4,
            xl: 4,
            children: <Widget>[
              KpiCard(
                label: 'Disponibilidade ($period)',
                value: noData ? '—' : formatPercent(uptime?.uptimePercentage),
                subtitle: noData ? 'Sem verificações no período' : null,
                icon: Icons.verified_outlined,
                tone: (uptime?.downChecks ?? 0) > 0
                    ? SemanticTone.warning
                    : uptime == null || noData
                    ? SemanticTone.info
                    : SemanticTone.success,
              ),
              KpiCard(
                label: 'Latência média',
                value: formatLatency(uptime?.avgLatencyMs, fallback: '—'),
                subtitle: 'Última: ${formatLatency(monitor.lastLatencyMs)}',
                icon: Icons.speed,
                tone: SemanticTone.primary,
              ),
              KpiCard(
                label: 'Verificações OK',
                value: formatInteger(uptime?.upChecks),
                subtitle: uptime == null
                    ? null
                    : 'de ${formatInteger(uptime.totalChecks)}',
                icon: Icons.check_circle_outline,
                tone: SemanticTone.info,
              ),
              KpiCard(
                label: 'Verificações com falha',
                value: formatInteger(uptime?.downChecks),
                subtitle: (uptime?.unknownChecks ?? 0) > 0
                    ? '${formatInteger(uptime!.unknownChecks)} sem resultado'
                    : null,
                icon: Icons.error_outline,
                tone: (uptime?.downChecks ?? 0) > 0
                    ? SemanticTone.error
                    : uptime == null || noData
                    ? SemanticTone.info
                    : SemanticTone.success,
              ),
            ],
          ),
          const SizedBox(height: 14),
          if (_baseline != null && _baseline!.isNotEmpty) ...<Widget>[
            Builder(
              builder: (_) {
                final inner = _baseline!['baseline'] is Map
                    ? asJsonMap(_baseline!['baseline'])
                    : _baseline!;
                final expectedMs =
                    inner['latencyBaselineMs'] ??
                    _baseline!['expectedLatencyMs'];
                final thresholdMs =
                    inner['latencyUpperBandMs'] ??
                    _baseline!['alertThresholdMs'];
                final sampleCount =
                    inner['sampleCount'] ?? _baseline!['sampleCount'];
                final hasData =
                    expectedMs is num ||
                    thresholdMs is num ||
                    sampleCount is num;
                if (!hasData) return const SizedBox.shrink();
                return Padding(
                  padding: const EdgeInsets.only(bottom: 14),
                  child: SectionCard(
                    title: 'Linha de base adaptativa',
                    subtitle:
                        'Comportamento esperado de latência para este alvo',
                    icon: Icons.insights,
                    iconTone: SemanticTone.info,
                    child: Wrap(
                      spacing: 16,
                      runSpacing: 8,
                      children: <Widget>[
                        if (expectedMs is num)
                          SemanticChip(
                            label: 'Esperado: ${formatLatency(expectedMs)}',
                            tone: SemanticTone.info,
                          ),
                        if (thresholdMs is num)
                          SemanticChip(
                            label:
                                'Limiar de alerta: ${formatLatency(thresholdMs)}',
                            tone: SemanticTone.warning,
                          ),
                        if (sampleCount is num)
                          SemanticChip(
                            label: '${formatInteger(sampleCount)} amostras',
                            tone: SemanticTone.secondary,
                          ),
                      ],
                    ),
                  ),
                );
              },
            ),
          ],
          SectionCard(
            title: monitor.isTrafficMonitor
                ? 'Tráfego de interface'
                : (monitor.isSnmpGauge
                      ? 'Histórico de métrica SNMP'
                      : 'Latência recente'),
            subtitle: 'Atualiza sozinho a cada verificação',
            icon: Icons.show_chart,
            child: monitor.isTrafficMonitor
                ? MetricLineChart(
                    height: 220,
                    timeAxis: true,
                    series: <MetricLineSeries>[
                      MetricLineSeries(
                        name: 'Entrada (RX)',
                        points: inPoints,
                        tone: SemanticTone.success,
                      ),
                      MetricLineSeries(
                        name: 'Saída (TX)',
                        points: outPoints,
                        tone: SemanticTone.primary,
                      ),
                    ],
                    yFormatter: (v) => formatBps(v),
                  )
                : monitor.isSnmpGauge
                ? MetricLineChart(
                    height: 220,
                    timeAxis: true,
                    series: <MetricLineSeries>[
                      MetricLineSeries(
                        name: snmpModeLabel(monitor.snmpMode),
                        points: gaugePoints,
                        tone: SemanticTone.primary,
                      ),
                    ],
                    yFormatter: (v) => formatMeasuredValue(
                      v,
                      unit: monitor.gaugeMetric?.unit ?? '%',
                    ),
                  )
                : MetricLineChart(
                    height: 220,
                    timeAxis: true,
                    emptyText: 'Nenhuma verificação recente com latência.',
                    series: <MetricLineSeries>[
                      MetricLineSeries(
                        name: 'Latência',
                        points: latencyPoints,
                        tone: SemanticTone.primary,
                      ),
                    ],
                    yFormatter: (v) => formatLatency(v),
                  ),
          ),
          const SizedBox(height: 14),
          SectionCard(
            title: 'Histórico de verificações',
            subtitle: 'Carregado sob demanda',
            icon: Icons.history,
            trailing: TextButton(
              onPressed: () {
                setState(() => _historyExpanded = !_historyExpanded);
                if (_historyExpanded) _loadHistory(page: 1);
              },
              child: Text(_historyExpanded ? 'Ocultar' : 'Carregar'),
            ),
            child: !_historyExpanded
                ? Text(
                    'Expanda para consultar as verificações gravadas deste monitor.',
                    style: context.textTheme.bodySmall?.copyWith(
                      color: context.colorScheme.onSurfaceVariant,
                    ),
                  )
                : _historyLoading && _historyResults.isEmpty
                ? const LoadingStateView(message: 'Carregando histórico...')
                : Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: <Widget>[
                      if (_historyError != null)
                        InlineErrorPanel(
                          message: _historyError!,
                          onRetry: () => _loadHistory(page: 1),
                        )
                      else if (_historyResults.isEmpty)
                        const EmptyStateView(
                          title: 'Nenhuma verificação gravada',
                          icon: Icons.history,
                        ),
                      for (final item in _historyResults) ...<Widget>[
                        ListTile(
                          dense: true,
                          contentPadding: EdgeInsets.zero,
                          leading: MonitorStatusBadge(
                            monitor: monitor.copyWith(
                              status: item.status,
                              isEnabled: true,
                            ),
                            compact: true,
                          ),
                          title: Text(
                            formatDateTime(item.finishedAt),
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                          ),
                          subtitle:
                              item.message != null && item.message!.isNotEmpty
                              ? Text(
                                  item.message!,
                                  maxLines: 2,
                                  overflow: TextOverflow.ellipsis,
                                )
                              : null,
                          trailing: Text(
                            formatLatency(item.latencyMs, fallback: '—'),
                            style: const TextStyle(fontWeight: FontWeight.w700),
                          ),
                        ),
                        const Divider(height: 1),
                      ],
                      if (_historyMeta?.hasNext == true) ...<Widget>[
                        const SizedBox(height: 8),
                        OutlinedButton(
                          onPressed: _historyLoading
                              ? null
                              : () => _loadHistory(
                                  page: _historyMeta!.currentPage + 1,
                                  append: true,
                                ),
                          child: const Text('Carregar mais'),
                        ),
                      ],
                    ],
                  ),
          ),
          const SizedBox(height: 14),
          SectionCard(
            title: 'Alertas associados',
            subtitle: 'Incidentes registrados para este monitor',
            icon: Icons.notifications_outlined,
            iconTone: SemanticTone.warning,
            trailing: TextButton(
              onPressed: () {
                setState(() => _alertsExpanded = !_alertsExpanded);
                if (_alertsExpanded) _loadAlerts(page: 1);
              },
              child: Text(_alertsExpanded ? 'Ocultar' : 'Carregar'),
            ),
            child: !_alertsExpanded
                ? Text(
                    'Expanda para ver o histórico de incidentes deste monitor.',
                    style: context.textTheme.bodySmall?.copyWith(
                      color: context.colorScheme.onSurfaceVariant,
                    ),
                  )
                : _alertsLoading && _monitorAlerts.isEmpty
                ? const LoadingStateView(message: 'Carregando alertas...')
                : _alertsError != null
                ? InlineErrorPanel(
                    message: _alertsError!,
                    onRetry: () => _loadAlerts(page: 1),
                  )
                : _monitorAlerts.isEmpty
                ? const EmptyStateView(
                    title: 'Nenhum alerta registrado',
                    icon: Icons.check_circle_outline,
                    tone: SemanticTone.success,
                  )
                : Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: <Widget>[
                      for (final alert in _monitorAlerts) ...<Widget>[
                        ListTile(
                          dense: true,
                          contentPadding: EdgeInsets.zero,
                          title: Text(
                            alert.title,
                            maxLines: 2,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(fontWeight: FontWeight.w700),
                          ),
                          subtitle: Text(
                            <String>[
                              alertStatusPresentation(
                                alert.effectiveStatus(DateTime.now()),
                              ).$1,
                              formatDateTime(
                                alert.startedAt ?? alert.createdAt,
                              ),
                              alert.message,
                            ].join(' · '),
                            maxLines: 2,
                            overflow: TextOverflow.ellipsis,
                          ),
                          trailing: auth.canWrite && !alert.isResolved
                              ? Row(
                                  mainAxisSize: MainAxisSize.min,
                                  children: <Widget>[
                                    if (alert.canAcknowledge)
                                      AcknowledgeAlertButton(
                                        alertId: alert.id,
                                        compact: true,
                                        onDone: () => _loadAlerts(page: 1),
                                      ),
                                    IconButton(
                                      tooltip: 'Silenciar',
                                      color: context.colorScheme.primary,
                                      icon: const Icon(
                                        Icons.notifications_off_outlined,
                                        size: 18,
                                      ),
                                      onPressed: () async {
                                        final ok = await showAlertSilenceSheet(
                                          context: context,
                                          ref: ref,
                                          alert: alert,
                                        );
                                        if (ok) await _loadAlerts(page: 1);
                                      },
                                    ),
                                  ],
                                )
                              : null,
                        ),
                        const Divider(height: 1),
                      ],
                      if (_alertsMeta?.hasNext == true) ...<Widget>[
                        const SizedBox(height: 8),
                        OutlinedButton(
                          onPressed: _alertsLoading
                              ? null
                              : () => _loadAlerts(
                                  page: _alertsMeta!.currentPage + 1,
                                  append: true,
                                ),
                          child: const Text('Carregar mais'),
                        ),
                      ],
                    ],
                  ),
          ),
          const SizedBox(height: 24),
        ],
      ),
    );
  }
}
