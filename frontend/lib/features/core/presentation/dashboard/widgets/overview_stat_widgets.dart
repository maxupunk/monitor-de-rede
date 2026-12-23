import 'package:fl_chart/fl_chart.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/presentation/dashboard/widgets/dashboard_data_gate.dart';
import 'package:netmonitor_app/features/core/providers/alerts_provider.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// 1. Cartões KPI principais do Dashboard (`stat_cards`).
class StatCardsWidget extends ConsumerWidget {
  const StatCardsWidget({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final monitors = ref.watch(monitorsProvider);
    final alerts = ref.watch(alertsProvider);
    final attention = alerts.attention(DateTime.now());
    final totalDevices = monitors.devices.length;
    final onlineDevices = monitors.devices
        .where((d) => (d.status ?? '').toLowerCase() == 'online')
        .length;

    final watched = monitors.totalCount - monitors.disabledCount;
    // Zero e "estável" só depois de ler: antes seria palpite.
    String unread(String? error) =>
        error == null ? 'Ainda sem leitura' : 'Falha na leitura';

    return ResponsiveGrid(
      xs: 2,
      sm: 2,
      md: 4,
      lg: 4,
      xl: 4,
      children: <Widget>[
        KpiCard(
          label: 'Dispositivos',
          value: monitors.catalogsLoaded ? formatInteger(totalDevices) : '—',
          subtitle: monitors.catalogsLoaded
              ? '$onlineDevices online'
              : 'Ainda sem leitura',
          icon: Icons.devices_outlined,
          tone: SemanticTone.primary,
          onTap: () => context.go('/devices'),
        ),
        KpiCard(
          label: 'Monitores online',
          value: monitors.loaded ? formatInteger(monitors.upCount) : '—',
          subtitle: !monitors.loaded
              ? unread(monitors.listError)
              : monitors.disabledCount > 0
              ? 'de ${formatInteger(watched)} · '
                    '${countNoun(monitors.disabledCount, 'pausado')}'
              : 'de ${formatInteger(watched)} monitorados',
          icon: Icons.monitor_heart_outlined,
          tone: SemanticTone.success,
          onTap: () => context.go('/monitors?status=up'),
        ),
        KpiCard(
          label: 'Indisponíveis',
          value: monitors.loaded ? formatInteger(monitors.downCount) : '—',
          subtitle: !monitors.loaded
              ? unread(monitors.listError)
              : monitors.warningCount > 0
              ? '${monitors.warningCount} em atenção'
              : (monitors.downCount > 0
                    ? 'Exige verificação'
                    : monitors.unknownCount > 0
                    ? '${monitors.unknownCount} sem leitura'
                    : 'Sem degradação'),
          icon: Icons.error_outline,
          tone: monitors.downCount > 0 ? SemanticTone.error : SemanticTone.info,
          onTap: () => context.go('/monitors?status=down'),
        ),
        KpiCard(
          label: 'Alertas abertos',
          value: alerts.loaded
              ? formatInteger(alerts.activeAlerts.length)
              : '—',
          subtitle: alerts.loaded
              ? attention.headline
              : unread(alerts.listError),
          icon: Icons.notifications_active_outlined,
          tone: alerts.loaded ? attention.tone : SemanticTone.info,
          onTap: () => context.go('/alerts'),
        ),
      ],
    );
  }
}

/// 2. Medidor circular de saúde geral dos monitores (`health_gauge`).
class HealthGaugeWidget extends ConsumerWidget {
  const HealthGaugeWidget({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final monitors = ref.watch(monitorsProvider);
    final active = monitors.monitors
        .where((m) => m.isEnabled)
        .toList(growable: false);
    final total = active.length;
    final up = active.where((m) => m.normalizedStatus == 'up').length;
    final warning = active.where((m) => m.normalizedStatus == 'warning').length;
    final down = active.where((m) => m.normalizedStatus == 'down').length;
    final unknown = (total - up - warning - down).clamp(0, total);
    // Sem nenhuma medida não há saúde a mostrar, nem 100% nem 0%.
    final healthPct = total > unknown ? (up / total) * 100.0 : null;

    final scheme = context.colorScheme;
    final sem = context.semanticColors;
    final healthTone = healthPct == null
        ? SemanticTone.info
        : healthPct >= 95
        ? SemanticTone.success
        : (healthPct >= 80 ? SemanticTone.warning : SemanticTone.error);

    return SectionCard(
      title: 'Saúde geral',
      subtitle: !monitors.loaded
          ? 'Os monitores ainda não foram lidos'
          : total > 0
          ? '$up de $total monitores online'
          : 'Nenhum monitor ligado',
      icon: Icons.favorite_outline,
      iconTone: healthTone,
      trailing: SemanticChip(
        label: healthPct == null ? '—' : formatPercent(healthPct, digits: 1),
        tone: healthTone,
        filled: true,
        compact: true,
      ),
      child: DashboardDataGate(
        loaded: monitors.loaded,
        error: monitors.listError,
        onRetry: ref.read(monitorsProvider.notifier).fetchMonitors,
        builder: (context) => total == 0
            ? EmptyStateView(
                title: 'Sem monitores ligados',
                description: 'Crie monitores para acompanhar a saúde da rede.',
                icon: Icons.monitor_heart_outlined,
                action: OutlinedButton(
                  onPressed: () => context.go('/monitors'),
                  child: const Text('Abrir monitores'),
                ),
              )
            : LayoutBuilder(
                builder: (context, constraints) {
                  final narrow = constraints.maxWidth < 330;
                  final gaugeSize = narrow ? 124.0 : 140.0;
                  final gauge = SizedBox(
                    width: gaugeSize,
                    height: gaugeSize,
                    child: Stack(
                      alignment: Alignment.center,
                      children: <Widget>[
                        PieChart(
                          PieChartData(
                            sectionsSpace: 2,
                            centerSpaceRadius: narrow ? 36 : 42,
                            sections: <PieChartSectionData>[
                              if (up > 0)
                                PieChartSectionData(
                                  value: up.toDouble(),
                                  color: sem.success,
                                  radius: 18,
                                  showTitle: false,
                                ),
                              if (warning > 0)
                                PieChartSectionData(
                                  value: warning.toDouble(),
                                  color: sem.warning,
                                  radius: 18,
                                  showTitle: false,
                                ),
                              if (down > 0)
                                PieChartSectionData(
                                  value: down.toDouble(),
                                  color: sem.error,
                                  radius: 18,
                                  showTitle: false,
                                ),
                              if (unknown > 0)
                                PieChartSectionData(
                                  value: unknown.toDouble(),
                                  color: scheme.outline,
                                  radius: 18,
                                  showTitle: false,
                                ),
                            ],
                          ),
                        ),
                        Column(
                          mainAxisSize: MainAxisSize.min,
                          children: <Widget>[
                            Text(
                              healthPct == null
                                  ? '—'
                                  : formatPercent(healthPct, digits: 0),
                              style: context.textTheme.titleLarge?.copyWith(
                                fontWeight: FontWeight.w800,
                                color: scheme.onSurface,
                              ),
                            ),
                            Text(
                              'saúde',
                              style: context.textTheme.labelSmall?.copyWith(
                                color: scheme.onSurfaceVariant,
                              ),
                            ),
                          ],
                        ),
                      ],
                    ),
                  );
                  final legend = Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: <Widget>[
                      _LegendRow(
                        label: 'Online',
                        count: up,
                        tone: SemanticTone.success,
                      ),
                      const SizedBox(height: 8),
                      _LegendRow(
                        label: 'Atenção',
                        count: warning,
                        tone: SemanticTone.warning,
                      ),
                      const SizedBox(height: 8),
                      _LegendRow(
                        label: 'Indisponível',
                        count: down,
                        tone: SemanticTone.error,
                      ),
                      if (unknown > 0) ...<Widget>[
                        const SizedBox(height: 8),
                        _LegendRow(
                          label: 'Sem leitura',
                          count: unknown,
                          tone: SemanticTone.secondary,
                        ),
                      ],
                    ],
                  );
                  if (narrow) {
                    return Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: <Widget>[
                        Center(child: gauge),
                        const SizedBox(height: 12),
                        legend,
                      ],
                    );
                  }
                  return Row(
                    children: <Widget>[
                      gauge,
                      const SizedBox(width: 16),
                      Expanded(child: legend),
                    ],
                  );
                },
              ),
      ),
    );
  }
}

class _LegendRow extends StatelessWidget {
  const _LegendRow({
    required this.label,
    required this.count,
    required this.tone,
  });

  final String label;
  final int count;
  final SemanticTone tone;

  @override
  Widget build(BuildContext context) {
    return Row(
      children: <Widget>[
        Expanded(
          child: StatusIndicator(label: label, tone: tone, compact: true),
        ),
        Text(
          formatInteger(count),
          style: context.textTheme.titleSmall?.copyWith(
            fontWeight: FontWeight.w700,
          ),
        ),
      ],
    );
  }
}
