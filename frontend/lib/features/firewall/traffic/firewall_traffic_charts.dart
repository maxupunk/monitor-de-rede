import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Dois `MetricLineChart` separados por unidade (`bps` e `pps`), evitando
/// misturar escalas num eixo Y único (`docs/firewall/ux.md §4.3`).
class FirewallTrafficChartsRow extends StatelessWidget {
  const FirewallTrafficChartsRow({
    super.key,
    required this.points,
    required this.windowLabel,
    this.loading = false,
  });

  final List<FirewallTrafficPoint> points;
  final String windowLabel;
  final bool loading;

  @override
  Widget build(BuildContext context) {
    final allowedPoints = <MetricSeriesPoint>[];
    final blockedPoints = <MetricSeriesPoint>[];

    for (var i = 0; i < points.length; i++) {
      final pt = points[i];
      final x = pt.timestampMs ?? i.toDouble();
      allowedPoints.add(MetricSeriesPoint(x: x, y: pt.allowedBps));
      blockedPoints.add(MetricSeriesPoint(x: x, y: pt.blockedPps));
    }

    final hasTimestamps =
        points.isNotEmpty && points.every((p) => p.timestampMs != null);

    return ResponsiveGrid(
      xs: 1,
      sm: 1,
      md: 2,
      lg: 2,
      xl: 2,
      children: <Widget>[
        SectionCard(
          title: 'Vazão aceita',
          subtitle: '$windowLabel · bits por segundo (bps)',
          icon: Icons.trending_up,
          iconTone: SemanticTone.success,
          child: loading
              ? const LoadingStateView(message: 'Carregando vazão...')
              : MetricLineChart(
                  key: const ValueKey<String>('firewall-chart-allowed-bps'),
                  height: 190,
                  timeAxis: hasTimestamps,
                  minY: 0,
                  yFormatter: (v) => formatBps(v, fractionDigits: 1),
                  emptyText: 'Aguardando amostras de vazão aceita.',
                  series: <MetricLineSeries>[
                    MetricLineSeries(
                      name: 'Aceito (bps)',
                      tone: SemanticTone.success,
                      points: allowedPoints,
                    ),
                  ],
                ),
        ),
        SectionCard(
          title: 'Tráfego bloqueado',
          subtitle: '$windowLabel · pacotes por segundo (pps)',
          icon: Icons.block,
          iconTone: SemanticTone.error,
          child: loading
              ? const LoadingStateView(message: 'Carregando bloqueios...')
              : MetricLineChart(
                  key: const ValueKey<String>('firewall-chart-blocked-pps'),
                  height: 190,
                  timeAxis: hasTimestamps,
                  minY: 0,
                  yFormatter: (v) => formatPps(v, fractionDigits: 1),
                  emptyText: 'Nenhum pacote bloqueado na janela.',
                  series: <MetricLineSeries>[
                    MetricLineSeries(
                      name: 'Bloqueado (pps)',
                      tone: SemanticTone.error,
                      points: blockedPoints,
                    ),
                  ],
                ),
        ),
      ],
    );
  }
}
