import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Mini sparkline vetorial leve para séries curtas de CPU/RAM vindas do SSE.
/// Renderiza somente quando há pelo menos 2 amostras.
class MiniSparkline extends StatelessWidget {
  const MiniSparkline({
    super.key,
    required this.values,
    required this.color,
    this.width = 44,
    this.height = 16,
  });

  final List<double> values;
  final Color color;
  final double width;
  final double height;

  @override
  Widget build(BuildContext context) {
    if (values.length < 2) return const SizedBox.shrink();
    return SizedBox(
      width: width,
      height: height,
      child: CustomPaint(
        painter: _MiniSparklinePainter(values: values, color: color),
      ),
    );
  }
}

class _MiniSparklinePainter extends CustomPainter {
  const _MiniSparklinePainter({required this.values, required this.color});

  final List<double> values;
  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    if (values.length < 2 || size.width <= 0 || size.height <= 0) return;

    var minVal = values.first;
    var maxVal = values.first;
    for (final v in values) {
      if (v < minVal) minVal = v;
      if (v > maxVal) maxVal = v;
    }

    final span = maxVal - minVal;
    final topPad = 1.5;
    final bottomPad = 1.5;
    final usableHeight = math.max(1.0, size.height - topPad - bottomPad);
    final stepX = size.width / (values.length - 1);

    final linePath = Path();
    final areaPath = Path();

    for (var i = 0; i < values.length; i++) {
      final x = i * stepX;
      final normalized = span > 1e-9
          ? (values[i] - minVal) / span
          : (maxVal > 0 ? 0.5 : 0.0);
      final y = size.height - bottomPad - (normalized * usableHeight);

      if (i == 0) {
        linePath.moveTo(x, y);
        areaPath.moveTo(x, size.height);
        areaPath.lineTo(x, y);
      } else {
        linePath.lineTo(x, y);
        areaPath.lineTo(x, y);
      }
    }

    areaPath.lineTo(size.width, size.height);
    areaPath.close();

    final fillPaint = Paint()
      ..style = PaintingStyle.fill
      ..shader = LinearGradient(
        begin: Alignment.topCenter,
        end: Alignment.bottomCenter,
        colors: <Color>[
          color.withValues(alpha: 0.24),
          color.withValues(alpha: 0.02),
        ],
      ).createShader(Offset.zero & size);

    final strokePaint = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.5
      ..strokeCap = StrokeCap.round
      ..strokeJoin = StrokeJoin.round
      ..color = color;

    canvas.drawPath(areaPath, fillPaint);
    canvas.drawPath(linePath, strokePaint);
  }

  @override
  bool shouldRepaint(covariant _MiniSparklinePainter oldDelegate) {
    if (oldDelegate.color != color ||
        oldDelegate.values.length != values.length) {
      return true;
    }
    for (var i = 0; i < values.length; i++) {
      if (oldDelegate.values[i] != values[i]) return true;
    }
    return false;
  }
}

/// Barra visual compacta de recurso (CPU / RAM) com cor semântica por limiar,
/// sparkline opcional e subtexto de participação no projeto.
class ResourceUsageBar extends StatelessWidget {
  const ResourceUsageBar({
    super.key,
    this.label,
    required this.valueText,
    this.secondaryValueText,
    required this.progress,
    required this.tone,
    this.subtitle,
    this.sparklineValues,
    this.tooltip,
  });

  final String? label;
  final String valueText;
  final String? secondaryValueText;
  final double progress;
  final SemanticTone tone;
  final String? subtitle;
  final List<double>? sparklineValues;
  final String? tooltip;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final colors = context.semanticColors.resolve(tone, scheme);
    final clamped = progress.isFinite ? progress.clamp(0.0, 1.0) : 0.0;
    // Mostra um filete mínimo quando o container está ativo (> 0) para
    // diferenciar carga baixa de inatividade total (0).
    final visualProgress = clamped > 0 ? math.max(clamped, 0.025) : 0.0;
    final hasSparkline =
        sparklineValues != null && sparklineValues!.length >= 2;

    final content = Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        Row(
          children: <Widget>[
            Expanded(
              child: Row(
                children: <Widget>[
                  if (label != null && label!.isNotEmpty) ...<Widget>[
                    Text(
                      label!,
                      style: context.textTheme.labelSmall?.copyWith(
                        color: scheme.onSurfaceVariant,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    const SizedBox(width: 4),
                  ],
                  Flexible(
                    child: Text(
                      valueText,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.textTheme.bodySmall?.copyWith(
                        fontWeight: FontWeight.w800,
                        color: scheme.onSurface,
                        fontFeatures: const <FontFeature>[
                          FontFeature.tabularFigures(),
                        ],
                      ),
                    ),
                  ),
                  if (secondaryValueText != null &&
                      secondaryValueText!.isNotEmpty) ...<Widget>[
                    const SizedBox(width: 4),
                    Text(
                      secondaryValueText!,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.textTheme.labelSmall?.copyWith(
                        color: colors.foreground,
                        fontWeight: FontWeight.w700,
                        fontFeatures: const <FontFeature>[
                          FontFeature.tabularFigures(),
                        ],
                      ),
                    ),
                  ],
                ],
              ),
            ),
            if (hasSparkline) ...<Widget>[
              const SizedBox(width: 6),
              MiniSparkline(
                values: sparklineValues!,
                color: colors.foreground,
                width: 38,
                height: 14,
              ),
            ],
          ],
        ),
        const SizedBox(height: 4),
        ClipRRect(
          borderRadius: BorderRadius.circular(4),
          child: LinearProgressIndicator(
            value: visualProgress,
            minHeight: 6,
            color: colors.foreground,
            backgroundColor: colors.foreground.withValues(alpha: 0.14),
          ),
        ),
        if (subtitle != null && subtitle!.isNotEmpty) ...<Widget>[
          const SizedBox(height: 3),
          Text(
            subtitle!,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: context.textTheme.labelSmall?.copyWith(
              color: scheme.onSurfaceVariant,
              fontSize: 11,
            ),
          ),
        ],
      ],
    );

    if (tooltip != null && tooltip!.isNotEmpty) {
      return Tooltip(message: tooltip!, child: content);
    }
    return content;
  }
}

/// Indicador visual de rede por container (`↓ RX` / `↑ TX`) com ícones semânticos.
class ContainerNetworkBadge extends StatelessWidget {
  const ContainerNetworkBadge({
    super.key,
    required this.receivedBytes,
    required this.transmittedBytes,
    this.vertical = false,
  });

  final int receivedBytes;
  final int transmittedBytes;
  final bool vertical;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final semantics = context.semanticColors;
    final textStyle = context.textTheme.bodySmall?.copyWith(
      fontWeight: FontWeight.w600,
      color: scheme.onSurface,
      fontFeatures: const <FontFeature>[FontFeature.tabularFigures()],
    );

    final rx = Row(
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        Icon(Icons.arrow_downward, size: 13, color: semantics.success),
        const SizedBox(width: 2),
        Flexible(
          child: Text(
            formatDecimalBytes(receivedBytes),
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: textStyle,
          ),
        ),
      ],
    );

    final tx = Row(
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        Icon(Icons.arrow_upward, size: 13, color: semantics.info),
        const SizedBox(width: 2),
        Flexible(
          child: Text(
            formatDecimalBytes(transmittedBytes),
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: textStyle,
          ),
        ),
      ],
    );

    if (vertical) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisSize: MainAxisSize.min,
        children: <Widget>[rx, const SizedBox(height: 2), tx],
      );
    }

    return Wrap(
      spacing: 10,
      runSpacing: 2,
      crossAxisAlignment: WrapCrossAlignment.center,
      children: <Widget>[rx, tx],
    );
  }
}
