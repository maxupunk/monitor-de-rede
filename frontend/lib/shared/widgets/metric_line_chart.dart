import 'dart:math' as math;

import 'package:fl_chart/fl_chart.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

@immutable
class MetricSeriesPoint {
  const MetricSeriesPoint({required this.x, required this.y, this.label});

  /// Instante sem medida: a linha se interrompe em vez de ligar os vizinhos.
  const MetricSeriesPoint.gap(this.x) : y = double.nan, label = null;

  bool get isGap => y.isNaN;

  final double x;
  final double y;
  final String? label;
}

@immutable
class MetricLineSeries {
  const MetricLineSeries({
    required this.name,
    required this.points,
    this.tone = SemanticTone.primary,
    this.showArea = true,
  });

  final String name;
  final List<MetricSeriesPoint> points;
  final SemanticTone tone;
  final bool showArea;
}

/// Gráfico de linha reutilizável sobre `fl_chart` com cores semânticas e tooltip formatado.
class MetricLineChart extends StatelessWidget {
  const MetricLineChart({
    super.key,
    required this.series,
    this.height = 220,
    this.yFormatter,
    this.xFormatter,
    this.timeAxis = false,
    this.minY,
    this.maxY,
    this.emptyText = 'Sem dados no período selecionado.',
  });

  final List<MetricLineSeries> series;
  final double height;
  final String Function(double value)? yFormatter;
  final String Function(double value)? xFormatter;

  /// `x` é um instante (ms desde a época): o eixo e a dica mostram a hora local.
  final bool timeAxis;
  final double? minY;
  final double? maxY;
  final String emptyText;

  @override
  Widget build(BuildContext context) {
    final nonEmpty = series
        .where((s) => s.points.any((pt) => !pt.isGap))
        .toList();
    final scheme = context.colorScheme;
    final semantics = context.semanticColors;

    if (nonEmpty.isEmpty) {
      return SizedBox(
        height: height,
        child: Center(
          child: Text(
            emptyText,
            style: context.textTheme.bodyMedium?.copyWith(
              color: scheme.onSurfaceVariant,
            ),
          ),
        ),
      );
    }

    var computedMinY = double.infinity;
    var computedMaxY = double.negativeInfinity;
    var minX = double.infinity;
    var maxX = double.negativeInfinity;
    for (final s in nonEmpty) {
      for (final pt in s.points) {
        minX = math.min(minX, pt.x);
        maxX = math.max(maxX, pt.x);
        if (pt.isGap) continue;
        if (pt.y < computedMinY) computedMinY = pt.y;
        if (pt.y > computedMaxY) computedMaxY = pt.y;
      }
    }

    final effectiveMinY = minY ?? math.min(0.0, computedMinY);
    final rawMaxY =
        maxY ??
        (computedMaxY == effectiveMinY
            ? computedMaxY + 1
            // Folga sobre a faixa, e não sobre o valor: com tudo negativo
            // (sinal em dBm), `max * 1.12` ficava abaixo do próprio máximo.
            : computedMaxY + (computedMaxY - effectiveMinY) * 0.12);
    final effectiveMaxY = rawMaxY <= effectiveMinY
        ? effectiveMinY + 1
        : rawMaxY;

    DateTime at(double x) => DateTime.fromMillisecondsSinceEpoch(x.round());
    final formatX = timeAxis
        ? (double x) => formatAxisTime(at(x), (maxX - minX).round())
        : xFormatter;

    final bars = nonEmpty
        .map((s) {
          final colors = semantics.resolve(s.tone, scheme);
          final few = s.points.length <= 2;
          // Uma medida entre duas lacunas não forma linha: vira ponto.
          final lonely = <double>{
            for (final (i, pt) in s.points.indexed)
              if (!pt.isGap &&
                  (i == 0 || s.points[i - 1].isGap) &&
                  (i == s.points.length - 1 || s.points[i + 1].isGap))
                pt.x,
          };
          return LineChartBarData(
            spots: s.points
                .map((pt) => pt.isGap ? FlSpot.nullSpot : FlSpot(pt.x, pt.y))
                .toList(growable: false),
            isCurved: true,
            preventCurveOverShooting: true,
            barWidth: 2.5,
            color: colors.foreground,
            dotData: FlDotData(
              show: few || lonely.isNotEmpty,

              checkToShowDot: (spot, _) =>
                  spot != FlSpot.nullSpot && (few || lonely.contains(spot.x)),
            ),
            belowBarData: BarAreaData(
              show: s.showArea,
              gradient: LinearGradient(
                begin: Alignment.topCenter,
                end: Alignment.bottomCenter,
                colors: <Color>[
                  colors.foreground.withValues(alpha: 0.25),
                  colors.foreground.withValues(alpha: 0.02),
                ],
              ),
            ),
          );
        })
        .toList(growable: false);

    return SizedBox(
      height: height,
      child: LineChart(
        LineChartData(
          minY: effectiveMinY,
          maxY: effectiveMaxY,
          gridData: FlGridData(
            show: true,
            drawVerticalLine: false,
            getDrawingHorizontalLine: (_) => FlLine(
              color: scheme.outlineVariant.withValues(alpha: 0.6),
              strokeWidth: 1,
            ),
          ),
          borderData: FlBorderData(
            show: true,
            border: Border(
              bottom: BorderSide(color: scheme.outlineVariant),
              left: BorderSide(color: scheme.outlineVariant),
            ),
          ),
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
                reservedSize: 52,
                getTitlesWidget: (value, meta) {
                  if (value == meta.min || value == meta.max) {
                    return const SizedBox.shrink();
                  }
                  final text = yFormatter != null
                      ? yFormatter!(value)
                      : formatDecimal(
                          value,
                          maxDigits: value.abs() >= 100 ? 0 : 1,
                        );
                  return Padding(
                    padding: const EdgeInsets.only(right: 6),
                    child: Text(
                      text,
                      textAlign: TextAlign.right,
                      style: TextStyle(
                        fontSize: 11,
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                  );
                },
              ),
            ),
            bottomTitles: AxisTitles(
              sideTitles: SideTitles(
                showTitles: formatX != null,
                reservedSize: 26,
                minIncluded: !timeAxis,
                maxIncluded: !timeAxis,
                getTitlesWidget: (value, meta) {
                  if (formatX == null) return const SizedBox.shrink();
                  return Padding(
                    padding: const EdgeInsets.only(top: 6),
                    child: Text(
                      formatX(value),
                      style: TextStyle(
                        fontSize: 11,
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                  );
                },
              ),
            ),
          ),
          lineTouchData: LineTouchData(
            touchTooltipData: LineTouchTooltipData(
              getTooltipColor: (_) => scheme.inverseSurface,
              getTooltipItems: (spots) {
                return spots
                    .map((spot) {
                      final seriesItem = nonEmpty[spot.barIndex];
                      final formattedY = yFormatter != null
                          ? yFormatter!(spot.y)
                          : formatDecimal(spot.y, maxDigits: 1, minDigits: 1);
                      final when = timeAxis
                          ? '${formatShortDateTime(at(spot.x))} · '
                          : '';
                      return LineTooltipItem(
                        '$when${seriesItem.name}: $formattedY',
                        TextStyle(
                          color: scheme.onInverseSurface,
                          fontWeight: FontWeight.w700,
                          fontSize: 12,
                        ),
                      );
                    })
                    .toList(growable: false);
              },
            ),
          ),
          lineBarsData: bars,
        ),
      ),
    );
  }
}
