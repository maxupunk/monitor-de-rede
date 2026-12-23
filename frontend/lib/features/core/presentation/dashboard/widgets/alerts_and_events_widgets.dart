import 'package:fl_chart/fl_chart.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/latest_request.dart';
import 'package:netmonitor_app/features/core/models/alert_models.dart';
import 'package:netmonitor_app/features/core/models/dashboard_models.dart';
import 'package:netmonitor_app/features/core/models/event_models.dart';
import 'package:netmonitor_app/features/core/presentation/alerts/alert_dialogs.dart';
import 'package:netmonitor_app/features/core/presentation/alerts/alert_presentation.dart';
import 'package:netmonitor_app/features/core/presentation/dashboard/widgets/dashboard_data_gate.dart';
import 'package:netmonitor_app/features/core/providers/alerts_provider.dart';
import 'package:netmonitor_app/features/core/providers/events_provider.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// 3. Lista compacta de incidentes ativos (`active_alerts`).
class ActiveAlertsWidget extends ConsumerWidget {
  const ActiveAlertsWidget({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final alerts = ref.watch(alertsProvider);
    final auth = ref.watch(authProvider);
    final now = DateTime.now();
    // O que exige atenção vem primeiro: a lista só mostra seis.
    final sorted = <AlertEvent>[...alerts.activeAlerts]
      ..sort((a, b) {
        final byRank = a.attentionRank(now).compareTo(b.attentionRank(now));
        return byRank != 0 ? byRank : b.id.compareTo(a.id);
      });
    final active = sorted.take(6).toList(growable: false);
    final attention = alerts.attention(now);

    return SectionCard(
      title: 'Alertas ativos',
      subtitle: !alerts.loaded
          ? 'O estado dos alertas ainda não foi lido'
          : active.isEmpty
          ? 'Nenhum incidente aberto no momento'
          : '${countNoun(attention.open, 'aberto')} · ${attention.headline}',
      icon: Icons.notifications_active_outlined,
      iconTone: alerts.loaded ? attention.tone : SemanticTone.info,
      trailing: TextButton(
        onPressed: () => context.go('/alerts'),
        child: const Text('Ver todos'),
      ),
      child: DashboardDataGate(
        loaded: alerts.loaded,
        error: alerts.listError,
        onRetry: ref.read(alertsProvider.notifier).fetchActiveAlerts,
        builder: (context) => active.isEmpty
            ? const EmptyStateView(
                title: 'Tudo tranquilo',
                description: 'Sem alertas ativos agora.',
                icon: Icons.check_circle_outline,
                tone: SemanticTone.success,
              )
            : Column(
                children: <Widget>[
                  for (final alert in active) ...<Widget>[
                    NestedPanel(
                      padding: const EdgeInsets.all(10),
                      child: Row(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: <Widget>[
                          Expanded(
                            child: Column(
                              crossAxisAlignment: CrossAxisAlignment.start,
                              children: <Widget>[
                                Wrap(
                                  spacing: 6,
                                  runSpacing: 4,
                                  crossAxisAlignment: WrapCrossAlignment.center,
                                  children: <Widget>[
                                    SemanticChip(
                                      label: alertSeverityLabel(alert.severity),
                                      tone: alertSeverityTone(alert.severity),
                                      compact: true,
                                    ),
                                    Text(
                                      alert.title,
                                      style: context.textTheme.titleSmall
                                          ?.copyWith(
                                            fontWeight: FontWeight.w700,
                                          ),
                                    ),
                                  ],
                                ),
                                if (alert.message.isNotEmpty) ...<Widget>[
                                  const SizedBox(height: 4),
                                  Text(
                                    alert.message,
                                    maxLines: 2,
                                    overflow: TextOverflow.ellipsis,
                                    style: context.textTheme.bodySmall
                                        ?.copyWith(
                                          color: context
                                              .colorScheme
                                              .onSurfaceVariant,
                                        ),
                                  ),
                                ],
                                const SizedBox(height: 4),
                                Text(
                                  formatRelativeTime(
                                    alert.startedAt ?? alert.createdAt,
                                  ),
                                  style: context.textTheme.labelSmall?.copyWith(
                                    color: context.colorScheme.onSurfaceVariant,
                                  ),
                                ),
                              ],
                            ),
                          ),
                          if (auth.canWrite && alert.canAcknowledge)
                            AcknowledgeAlertButton(
                              alertId: alert.id,
                              compact: true,
                            ),
                        ],
                      ),
                    ),
                    const SizedBox(height: 8),
                  ],
                ],
              ),
      ),
    );
  }
}

/// 5. Histograma horário de eventos nas últimas 24h (`event_distribution`).
class EventDistributionWidget extends ConsumerStatefulWidget {
  const EventDistributionWidget({super.key, required this.config});

  final Map<String, dynamic> config;

  @override
  ConsumerState<EventDistributionWidget> createState() =>
      _EventDistributionWidgetState();
}

class _EventDistributionWidgetState
    extends ConsumerState<EventDistributionWidget> {
  final LatestRequest _request = LatestRequest();
  List<HourlyEventBucket> _buckets = const <HourlyEventBucket>[];
  bool _loaded = false;
  String? _error;
  VoidCallback? _unsub;

  @override
  void initState() {
    super.initState();
    _load();
    final sse = ref.read(sseServiceProvider.notifier);
    _unsub = sse.onEvent(
      <String>[
        'alert:triggered',
        'alert:updated',
        'alert:resolved',
        'stream:connected',
      ],
      (_, _) =>
          sse.scheduleRefresh('event-chart:${identityHashCode(this)}', () {
            if (mounted) _load();
          }),
    );
  }

  @override
  void dispose() {
    _unsub?.call();
    super.dispose();
  }

  int get _hours {
    return switch ((widget.config['timeframe'] ?? '24h').toString()) {
      '5m' || '15m' || '1h' => 1,
      '6h' => 6,
      '12h' => 12,
      // O máximo que a central entrega.
      '7d' => 48,
      _ => 24,
    };
  }

  @override
  void didUpdateWidget(covariant EventDistributionWidget oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.config['timeframe'] != widget.config['timeframe']) {
      _load();
    }
  }

  Future<void> _load() async {
    final ticket = _request.begin();
    try {
      final buckets = await ref
          .read(eventsHistoryProvider.notifier)
          .fetchHourlyDistribution(hours: _hours);
      if (!mounted || !_request.isCurrent(ticket)) return;
      setState(() {
        _buckets = buckets;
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
    final scheme = context.colorScheme;
    final sem = context.semanticColors;

    return SectionCard(
      title: 'Distribuição de eventos',
      subtitle: _hours == 1
          ? 'Alertas na última hora'
          : 'Alertas por hora nas últimas $_hours horas',
      icon: Icons.bar_chart,
      iconTone: SemanticTone.info,
      child: DashboardDataGate(
        loaded: _loaded,
        error: _error,
        onRetry: _load,
        builder: (context) => _buckets.every((b) => b.total == 0)
            ? const EmptyStateView(
                title: 'Sem eventos no período',
                description: 'Nenhum alerta foi aberto nesse intervalo.',
                icon: Icons.bar_chart,
              )
            : SizedBox(
                height: 190,
                child: BarChart(
                  BarChartData(
                    barTouchData: BarTouchData(
                      touchTooltipData: BarTouchTooltipData(
                        getTooltipItem: (group, _, _, _) {
                          final b = _buckets[group.x];
                          return BarTooltipItem(
                            '${b.localHour}: ${countNoun(b.total, 'alerta')}\n'
                            '${countNoun(b.critical, 'crítico')} · '
                            '${countNoun(b.warning, 'aviso')}',
                            TextStyle(color: scheme.onInverseSurface),
                          );
                        },
                        getTooltipColor: (_) => scheme.inverseSurface,
                      ),
                    ),
                    gridData: FlGridData(
                      show: true,
                      drawVerticalLine: false,
                      getDrawingHorizontalLine: (_) => FlLine(
                        color: scheme.outlineVariant.withValues(alpha: 0.6),
                        strokeWidth: 1,
                      ),
                    ),
                    borderData: FlBorderData(show: false),
                    titlesData: FlTitlesData(
                      topTitles: const AxisTitles(
                        sideTitles: SideTitles(showTitles: false),
                      ),
                      rightTitles: const AxisTitles(
                        sideTitles: SideTitles(showTitles: false),
                      ),
                      leftTitles: AxisTitles(
                        sideTitles: SideTitles(
                          showTitles: true,
                          reservedSize: 32,
                          getTitlesWidget: (v, _) => Text(
                            formatInteger(v),
                            style: TextStyle(
                              fontSize: 10,
                              color: scheme.onSurfaceVariant,
                            ),
                          ),
                        ),
                      ),
                      bottomTitles: AxisTitles(
                        sideTitles: SideTitles(
                          showTitles: true,
                          getTitlesWidget: (v, _) {
                            final idx = v.toInt();
                            if (idx < 0 || idx >= _buckets.length) {
                              return const SizedBox.shrink();
                            }
                            if (_buckets.length > 8 && idx % 4 != 0) {
                              return const SizedBox.shrink();
                            }
                            return Padding(
                              padding: const EdgeInsets.only(top: 4),
                              child: Text(
                                _buckets[idx].localHour,
                                style: TextStyle(
                                  fontSize: 10,
                                  color: scheme.onSurfaceVariant,
                                ),
                              ),
                            );
                          },
                        ),
                      ),
                    ),
                    barGroups: <BarChartGroupData>[
                      for (var i = 0; i < _buckets.length; i++)
                        BarChartGroupData(
                          x: i,
                          barRods: <BarChartRodData>[
                            BarChartRodData(
                              toY: _buckets[i].total.toDouble(),
                              color: _buckets[i].critical > 0
                                  ? sem.error
                                  : (_buckets[i].warning > 0
                                        ? sem.warning
                                        : sem.info),
                              width: 8,
                              borderRadius: const BorderRadius.vertical(
                                top: Radius.circular(4),
                              ),
                            ),
                          ],
                        ),
                    ],
                  ),
                ),
              ),
      ),
    );
  }
}

/// 6. Alvos com maior oscilação / flapping (`unstable_targets`).
class UnstableTargetsWidget extends ConsumerStatefulWidget {
  const UnstableTargetsWidget({super.key});

  @override
  ConsumerState<UnstableTargetsWidget> createState() =>
      _UnstableTargetsWidgetState();
}

class _UnstableTargetsWidgetState extends ConsumerState<UnstableTargetsWidget> {
  List<ScopeInstability> _items = const <ScopeInstability>[];
  final LatestRequest _request = LatestRequest();
  bool _loaded = false;
  String? _error;
  VoidCallback? _unsub;

  @override
  void initState() {
    super.initState();
    _load();
    final sse = ref.read(sseServiceProvider.notifier);
    _unsub = sse.onEvent(
      <String>['alert:triggered', 'alert:resolved', 'stream:connected'],
      (_, _) => sse.scheduleRefresh('unstable:${identityHashCode(this)}', () {
        if (mounted) _load();
      }),
    );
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
          .read(alertsProvider.notifier)
          .fetchInstability(hours: 24);
      if (!mounted || !_request.isCurrent(ticket)) return;
      setState(() {
        _items = res;
        _loaded = true;
        _error = null;
      });
    } catch (err) {
      if (!mounted || !_request.isCurrent(ticket)) return;
      setState(() => _error = describeError(err));
    }
  }

  /// `monitor:12` / `device:3` da central viram o nome cadastrado.
  String _targetName(MonitorsState refs, String scopeKey) {
    final parts = scopeKey.split(':');
    final id = parts.length == 2 ? int.tryParse(parts[1]) : null;
    return switch (parts.first) {
      'monitor' when id != null => describeScope(refs, monitorId: id),
      'device' when id != null => describeScope(refs, deviceId: id),
      'site' when id != null => describeScope(refs, siteId: id),
      _ => scopeKey,
    };
  }

  @override
  Widget build(BuildContext context) {
    final refs = ref.watch(monitorsProvider);
    return SectionCard(
      title: 'Alvos instáveis (24h)',
      subtitle: 'Equipamentos ou monitores com maior oscilação',
      icon: Icons.waves,
      iconTone: _items.any((i) => i.flapping)
          ? SemanticTone.warning
          : SemanticTone.info,
      child: DashboardDataGate(
        loaded: _loaded,
        error: _error,
        onRetry: _load,
        builder: (context) => _items.isEmpty
            ? const EmptyStateView(
                title: 'Nenhuma oscilação detectada',
                description:
                    'Nenhum alvo caiu e voltou repetidas vezes nas últimas 24h.',
                icon: Icons.verified_outlined,
                tone: SemanticTone.success,
              )
            : Column(
                children: withDividers(<Widget>[
                  for (final item in _items.take(6))
                    ListTile(
                      dense: true,
                      contentPadding: EdgeInsets.zero,
                      title: Text(
                        _targetName(refs, item.scopeKey),
                        style: const TextStyle(fontWeight: FontWeight.w700),
                      ),
                      subtitle: Text(
                        '${countNoun(item.episodes, 'episódio')} · última: ${formatRelativeTime(item.lastProblemAt)}',
                      ),
                      trailing: SemanticChip(
                        label: countNoun(
                          item.oscillations,
                          'oscilação',
                          'oscilações',
                        ),
                        tone: item.flapping
                            ? SemanticTone.error
                            : SemanticTone.warning,
                        compact: true,
                      ),
                    ),
                ]),
              ),
      ),
    );
  }
}

/// 7. Feed em tempo real de eventos SSE (`events_feed`).
class EventsFeedWidget extends ConsumerWidget {
  const EventsFeedWidget({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final realtime = ref.watch(sseServiceProvider);
    final recent = realtime.recentEvents.take(8).toList(growable: false);

    return SectionCard(
      title: 'Feed de eventos ao vivo',
      subtitle: realtime.isConnected
          ? 'Atualizando em tempo real'
          : 'Sem conexão em tempo real: tentando de novo...',
      icon: Icons.bolt_outlined,
      iconTone: realtime.isConnected
          ? SemanticTone.success
          : SemanticTone.warning,
      trailing: TextButton(
        onPressed: () => context.go('/events'),
        child: const Text('Abrir feed'),
      ),
      child: recent.isEmpty
          ? const EmptyStateView(
              title: 'Aguardando eventos',
              description:
                  'Novos eventos em tempo real aparecerão aqui automaticamente.',
              icon: Icons.history,
            )
          : Column(
              children: withDividers(<Widget>[
                for (final ev in recent)
                  Builder(
                    builder: (context) {
                      final p = EventPresentation.describe(ev.type, ev.data);
                      return ListTile(
                        dense: true,
                        contentPadding: EdgeInsets.zero,
                        leading: Icon(
                          p.icon,
                          size: 20,
                          color: context.semanticColors
                              .resolve(p.tone, context.colorScheme)
                              .foreground,
                        ),
                        title: Text(
                          p.label,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: const TextStyle(fontWeight: FontWeight.w600),
                        ),
                        subtitle: Text(
                          p.summary,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                        trailing: Text(
                          formatClockTime(ev.timestamp),
                          style: context.textTheme.labelSmall?.copyWith(
                            color: context.colorScheme.onSurfaceVariant,
                          ),
                        ),
                      );
                    },
                  ),
              ]),
            ),
    );
  }
}
