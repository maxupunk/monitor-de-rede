import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/core/utils/latest_request.dart';
import 'package:netmonitor_app/features/core/models/dashboard_models.dart';
import 'package:netmonitor_app/features/core/models/monitor_models.dart';
import 'package:netmonitor_app/features/core/presentation/dashboard/widgets/dashboard_data_gate.dart';
import 'package:netmonitor_app/features/core/presentation/monitors/monitor_actions.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// 4. Série temporal de latência dos monitores (`latency_time_series`).
class LatencyTimeSeriesWidget extends ConsumerStatefulWidget {
  const LatencyTimeSeriesWidget({super.key, required this.config});

  final Map<String, dynamic> config;

  @override
  ConsumerState<LatencyTimeSeriesWidget> createState() =>
      _LatencyTimeSeriesWidgetState();
}

class _LatencyTimeSeriesWidgetState
    extends ConsumerState<LatencyTimeSeriesWidget> {
  String _timeframe = '1h';
  final LatestRequest _request = LatestRequest();
  MonitorTimeSeriesResponse? _data;
  String? _error;
  VoidCallback? _unsub;

  static const Set<String> _validTimeframes = <String>{
    '5m',
    '15m',
    '1h',
    '24h',
  };

  String _normalizeTimeframe(Object? raw) {
    final tf = (raw ?? '1h').toString();
    return _validTimeframes.contains(tf) ? tf : '1h';
  }

  @override
  void initState() {
    super.initState();
    _timeframe = _normalizeTimeframe(widget.config['timeframe']);
    _load();
    final sse = ref.read(sseServiceProvider.notifier);
    _unsub = sse.onEvent(<String>['monitor:result', 'stream:connected'], (
      data,
      event,
    ) {
      final only = parseIntOrNull(widget.config['monitorId']);
      if (event.type == 'monitor:result' &&
          only != null &&
          parseIntOrNull(data['monitorId']) != only) {
        return;
      }
      sse.scheduleRefresh('latency:${identityHashCode(this)}', () {
        if (mounted) _load();
      });
    });
  }

  @override
  void didUpdateWidget(covariant LatencyTimeSeriesWidget oldWidget) {
    super.didUpdateWidget(oldWidget);
    final oldMonitorId = parseIntOrNull(oldWidget.config['monitorId']);
    final nextMonitorId = parseIntOrNull(widget.config['monitorId']);
    final oldTf = _normalizeTimeframe(oldWidget.config['timeframe']);
    final nextTf = _normalizeTimeframe(widget.config['timeframe']);
    if (oldMonitorId != nextMonitorId || oldTf != nextTf) {
      _timeframe = nextTf;
      _data = null;
      _load();
    }
  }

  @override
  void dispose() {
    _unsub?.call();
    super.dispose();
  }

  Future<void> _load() async {
    final ticket = _request.begin();
    try {
      final res = await ref
          .read(monitorsProvider.notifier)
          .fetchTimeSeries(
            monitorId: parseIntOrNull(widget.config['monitorId']),
            timeframe: _timeframe,
          );
      if (!mounted || !_request.isCurrent(ticket)) return;
      setState(() {
        _data = res;
        _error = null;
      });
    } catch (err) {
      if (!mounted || !_request.isCurrent(ticket)) return;
      setState(() => _error = describeError(err));
    }
  }

  @override
  Widget build(BuildContext context) {
    final data = _data;
    final monitorId = parseIntOrNull(widget.config['monitorId']);
    final monitorName = monitorId == null
        ? null
        : ref.watch(
            monitorsProvider.select(
              (s) =>
                  s.monitors.where((m) => m.id == monitorId).firstOrNull?.name,
            ),
          );
    final points = <MetricSeriesPoint>[
      for (final sample in data?.samples ?? const <MonitorTimeSeriesPoint>[])
        sample.hasLatency
            ? MetricSeriesPoint(
                x: sample.timestamp.toDouble(),
                y: sample.latency,
              )
            : MetricSeriesPoint.gap(sample.timestamp.toDouble()),
    ];
    final measured = points.any((point) => !point.isGap);
    final target = monitorId == null
        ? 'Todos os monitores'
        : (monitorName ?? 'Monitor #$monitorId');

    return SectionCard(
      title: 'Latência média',
      subtitle: data == null || data.totalChecks == 0
          ? target
          : '$target · média ${measured ? formatLatency(data.avgLatency) : '—'}'
                ' · perda ${formatPercent(data.packetLossPct)}',
      icon: Icons.show_chart,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Align(
            alignment: Alignment.centerRight,
            child: SegmentedButton<String>(
              showSelectedIcon: false,
              style: const ButtonStyle(visualDensity: VisualDensity.compact),
              segments: const <ButtonSegment<String>>[
                ButtonSegment<String>(value: '5m', label: Text('5m')),
                ButtonSegment<String>(value: '15m', label: Text('15m')),
                ButtonSegment<String>(value: '1h', label: Text('1h')),
                ButtonSegment<String>(value: '24h', label: Text('24h')),
              ],
              selected: <String>{_normalizeTimeframe(_timeframe)},
              onSelectionChanged: (next) {
                setState(() {
                  _timeframe = next.first;
                  _data = null;
                  _error = null;
                });
                _load();
              },
            ),
          ),
          const SizedBox(height: 10),
          DashboardDataGate(
            loaded: data != null,
            error: _error,
            onRetry: _load,
            builder: (_) => MetricLineChart(
              height: 190,
              timeAxis: true,
              minY: 0,
              series: <MetricLineSeries>[
                MetricLineSeries(name: 'Latência', points: points),
              ],
              yFormatter: (v) => formatLatency(v),
            ),
          ),
        ],
      ),
    );
  }
}

/// 8. Lista de monitores da rede com ação rápida (`network_monitors`).
class NetworkMonitorsWidget extends ConsumerWidget {
  const NetworkMonitorsWidget({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final monitors = ref.watch(monitorsProvider);
    final auth = ref.watch(authProvider);
    // O que exige atenção vem primeiro: a lista só mostra oito.
    int rank(MonitorModel m) => switch (m.normalizedStatus) {
      'down' => 0,
      'warning' => 1,
      'unknown' => 2,
      'up' => 3,
      _ => 4,
    };
    final sorted = <MonitorModel>[...monitors.monitors]
      ..sort((a, b) {
        final byStatus = rank(a).compareTo(rank(b));
        return byStatus != 0 ? byStatus : a.name.compareTo(b.name);
      });
    final preview = sorted.take(8).toList(growable: false);

    return SectionCard(
      title: 'Monitores da rede',
      subtitle: monitors.loaded
          ? '${monitors.upCount} online · ${monitors.downCount} fora do ar'
          : 'Os monitores ainda não foram lidos',
      icon: Icons.monitor_heart_outlined,
      trailing: TextButton(
        onPressed: () => context.go('/monitors'),
        child: const Text('Gerenciar'),
      ),
      child: DashboardDataGate(
        loaded: monitors.loaded,
        error: monitors.listError,
        onRetry: ref.read(monitorsProvider.notifier).fetchMonitors,
        builder: (context) => preview.isEmpty
            ? EmptyStateView(
                title: 'Nenhum monitor configurado',
                description: 'Adicione monitores Ping, HTTP, TCP, DNS ou SNMP.',
                icon: Icons.monitor_heart_outlined,
                action: OutlinedButton(
                  onPressed: () => context.go('/monitors'),
                  child: const Text('Abrir monitores'),
                ),
              )
            : Column(
                children: withDividers(<Widget>[
                  for (final m in preview)
                    ListTile(
                      dense: true,
                      contentPadding: EdgeInsets.zero,
                      onTap: () => context.go('/monitors/${m.id}'),
                      title: Text(
                        m.name,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(fontWeight: FontWeight.w700),
                      ),
                      subtitle: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: <Widget>[
                          Text(
                            '${m.type.toUpperCase()} · ${m.target}',
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                          ),
                          MonitorStatusBadge(monitor: m, compact: true),
                        ],
                      ),
                      trailing: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: <Widget>[
                          Text(
                            formatLatency(m.lastLatencyMs),
                            style: context.textTheme.labelMedium?.copyWith(
                              fontWeight: FontWeight.w700,
                            ),
                          ),
                          if (auth.canWrite)
                            IconButton(
                              tooltip: 'Testar agora',
                              icon: monitors.runningId == m.id
                                  ? const SizedBox(
                                      width: 16,
                                      height: 16,
                                      child: CircularProgressIndicator(
                                        strokeWidth: 2,
                                      ),
                                    )
                                  : const Icon(
                                      Icons.play_arrow_outlined,
                                      size: 20,
                                    ),
                              onPressed: monitors.runningId == m.id
                                  ? null
                                  : () =>
                                        runMonitorWithFeedback(context, ref, m),
                            ),
                        ],
                      ),
                    ),
                ]),
              ),
      ),
    );
  }
}

/// 9 & 10. Uso de CPU ou RAM de dispositivo em tempo real (`cpu_usage` / `ram_usage`).
class ResourceUsageWidget extends ConsumerStatefulWidget {
  const ResourceUsageWidget({
    super.key,
    required this.metric,
    required this.config,
  });

  final String metric; // 'cpu' | 'ram'
  final Map<String, dynamic> config;

  @override
  ConsumerState<ResourceUsageWidget> createState() =>
      _ResourceUsageWidgetState();
}

class _ResourceUsageWidgetState extends ConsumerState<ResourceUsageWidget> {
  List<MetricSeriesPoint> _points = const <MetricSeriesPoint>[];
  final LatestRequest _request = LatestRequest();
  double? _latestValue;
  bool _loaded = false;
  String? _error;
  VoidCallback? _unsub;

  int? get _deviceId => parseIntOrNull(widget.config['deviceId']);

  String get _metricName =>
      widget.metric == 'cpu' ? 'cpu_usage' : 'memory_usage';

  @override
  void initState() {
    super.initState();
    _load();
    _unsub = ref.read(sseServiceProvider.notifier).onEvent(
      <String>['metric:recorded', 'stream:connected'],
      (data, event) {
        if (!mounted || _deviceId == null) return;
        if (event.type == 'stream:connected') {
          _load();
          return;
        }
        if (parseIntOrNull(data['deviceId']) != _deviceId) return;
        for (final item in asJsonMapList(data['metrics'])) {
          if (item['name'] != _metricName) continue;
          final value = parseDoubleOrNull(item['value']);
          final at = parseDateOrNull(item['recordedAt'] ?? event.timestamp);
          if (value != null && at != null) _append(at, value);
        }
      },
    );
  }

  static const int _maxPoints = 60;

  void _append(DateTime at, double value) {
    final x = at.millisecondsSinceEpoch.toDouble();
    // Leitura repetida ou anterior à última faria a linha voltar no tempo.
    if (_points.isNotEmpty && x <= _points.last.x) return;
    final next = <MetricSeriesPoint>[
      ..._points,
      MetricSeriesPoint(x: x, y: value),
    ];
    setState(() {
      _latestValue = value;
      _points = next.length > _maxPoints
          ? next.sublist(next.length - _maxPoints)
          : next;
    });
  }

  @override
  void didUpdateWidget(covariant ResourceUsageWidget oldWidget) {
    super.didUpdateWidget(oldWidget);
    final oldDeviceId = parseIntOrNull(oldWidget.config['deviceId']);
    if (oldDeviceId != _deviceId || oldWidget.metric != widget.metric) {
      // O valor do equipamento anterior não pode passar pelo do novo.
      _request.invalidate();
      _points = const <MetricSeriesPoint>[];
      _latestValue = null;
      _loaded = false;
      _error = null;
      if (_deviceId != null) _load();
    }
  }

  @override
  void dispose() {
    _unsub?.call();
    super.dispose();
  }

  Future<void> _load() async {
    final devId = _deviceId;
    if (devId == null) return;
    final ticket = _request.begin();
    try {
      final values = await ref
          .read(monitorsProvider.notifier)
          .fetchDeviceMetricSeries(devId, _metricName);
      if (!mounted || !_request.isCurrent(ticket)) return;
      final recent = values.length > _maxPoints
          ? values.sublist(values.length - _maxPoints)
          : values;
      setState(() {
        _points = <MetricSeriesPoint>[
          for (final v in recent)
            MetricSeriesPoint(
              x: v.at.millisecondsSinceEpoch.toDouble(),
              y: v.value,
            ),
        ];
        _latestValue = _points.lastOrNull?.y;
        _loaded = true;
        _error = null;
      });
    } catch (err) {
      if (!mounted || !_request.isCurrent(ticket)) return;
      setState(() => _error = describeError(err));
    }
  }

  @override
  Widget build(BuildContext context) {
    final warn = parseDoubleOrNull(widget.config['warningThreshold']) ?? 75.0;
    final crit = parseDoubleOrNull(widget.config['criticalThreshold']) ?? 90.0;
    final tone = _latestValue == null
        ? SemanticTone.primary
        : (_latestValue! >= crit
              ? SemanticTone.error
              : (_latestValue! >= warn
                    ? SemanticTone.warning
                    : SemanticTone.success));

    final deviceName = ref.watch(
      monitorsProvider.select(
        (s) => s.devices.where((d) => d.id == _deviceId).firstOrNull?.name,
      ),
    );

    return SectionCard(
      title: widget.metric == 'cpu' ? 'Uso de CPU' : 'Uso de memória RAM',
      subtitle: _deviceId == null
          ? 'Selecione um dispositivo na configuração do card'
          : '${deviceName ?? 'Dispositivo #$_deviceId'}'
                '${_points.isEmpty ? '' : ' · ${formatRelativeTime(DateTime.fromMillisecondsSinceEpoch(_points.last.x.round()))}'}',
      icon: widget.metric == 'cpu' ? Icons.memory : Icons.storage_outlined,
      iconTone: tone,
      trailing: _latestValue != null
          ? SemanticChip(
              label: formatPercent(_latestValue),
              tone: tone,
              filled: true,
              compact: true,
            )
          : null,
      child: _deviceId == null
          ? const EmptyStateView(
              title: 'Dispositivo não configurado',
              description:
                  'Use o modo Personalizar para escolher o dispositivo monitorado.',
              icon: Icons.tune,
            )
          : DashboardDataGate(
              loaded: _loaded,
              error: _error,
              onRetry: _load,
              builder: (_) => MetricLineChart(
                height: 170,
                timeAxis: true,
                emptyText:
                    'Nenhuma leitura recente. Crie um monitor SNMP de '
                    '${widget.metric == 'cpu' ? 'CPU' : 'memória'} para este '
                    'dispositivo.',
                minY: 0,
                maxY: 100,
                series: <MetricLineSeries>[
                  MetricLineSeries(
                    name: widget.metric == 'cpu' ? 'CPU' : 'RAM',
                    points: _points,
                    tone: tone,
                  ),
                ],
                yFormatter: (v) => formatPercent(v, digits: 0),
              ),
            ),
    );
  }
}

/// 11. Indicador binário dedicado para um monitor específico (`binary_status`).
class BinaryStatusWidget extends ConsumerWidget {
  const BinaryStatusWidget({super.key, required this.config});

  final Map<String, dynamic> config;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final monitors = ref.watch(monitorsProvider);
    final auth = ref.watch(authProvider);
    final monitorId = parseIntOrNull(config['monitorId']);
    MonitorModel? monitor;
    if (monitorId != null) {
      for (final m in monitors.monitors) {
        if (m.id == monitorId) {
          monitor = m;
          break;
        }
      }
    }

    return SectionCard(
      title: monitor?.name ?? 'Status de monitor',
      subtitle: monitor != null
          ? '${monitor.type.toUpperCase()} · ${monitor.target}'
          : monitorId == null
          ? 'Selecione um monitor'
          : 'Monitor #$monitorId',
      icon: Icons.power_settings_new,
      iconTone: monitor == null
          ? SemanticTone.secondary
          : (monitor.normalizedStatus == 'up'
                ? SemanticTone.success
                : (monitor.normalizedStatus == 'down'
                      ? SemanticTone.error
                      : SemanticTone.warning)),
      child: monitorId != null && !monitors.loaded
          ? DashboardDataGate(
              loaded: false,
              error: monitors.listError,
              onRetry: ref.read(monitorsProvider.notifier).fetchMonitors,
              builder: (_) => const SizedBox.shrink(),
            )
          : monitor == null
          ? EmptyStateView(
              title: monitorId == null
                  ? 'Monitor não selecionado'
                  : 'Monitor não existe mais',
              description:
                  'Use Personalizar para escolher o monitor deste card.',
              icon: Icons.monitor_heart_outlined,
            )
          : Row(
              children: <Widget>[
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: <Widget>[
                      MonitorStatusBadge(monitor: monitor),
                      const SizedBox(height: 6),
                      Text(
                        'Latência: ${formatLatency(monitor.lastLatencyMs)} · '
                        'Última: ${formatRelativeTime(monitor.lastCheckedAt)}',
                        style: context.textTheme.bodySmall?.copyWith(
                          color: context.colorScheme.onSurfaceVariant,
                        ),
                      ),
                    ],
                  ),
                ),
                if (auth.canWrite) ...<Widget>[
                  const SizedBox(width: 8),
                  FilledButton.tonalIcon(
                    onPressed: monitors.runningId == monitor.id
                        ? null
                        : () => runMonitorWithFeedback(context, ref, monitor!),
                    icon: const Icon(Icons.play_arrow, size: 18),
                    label: const Text('Testar'),
                  ),
                ],
              ],
            ),
    );
  }
}
