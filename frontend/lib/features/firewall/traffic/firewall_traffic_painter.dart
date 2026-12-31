import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_layout.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Opacidade aplicada a fluxos não selecionados quando há um fluxo/nó em foco.
const double kTrafficDimmedOpacity = 0.22;

/// Painter vetorial de alta performance para o fluxo Sankey em 4 colunas.
///
/// Usa `super(repaint: flowAnimation)` dentro de `RepaintBoundary`, garantindo
/// 60 fps estáveis no Flutter Web e Android sem `setState` por frame.
class FirewallTrafficPainter extends CustomPainter {
  FirewallTrafficPainter({
    required this.layout,
    required this.colorScheme,
    required this.semanticColors,
    required this.textTheme,
    this.flowAnimation,
    this.selectedFlowId,
    this.selectedNodeId,
    this.reduceMotion = false,
    this.paused = false,
    this.estimatedBytes = false,
    this.conntrackUsagePct,
  }) : super(repaint: flowAnimation);

  final FirewallTrafficLayout layout;
  final ColorScheme colorScheme;
  final AppSemanticColors semanticColors;
  final TextTheme textTheme;
  final Animation<double>? flowAnimation;
  final String? selectedFlowId;
  final String? selectedNodeId;
  final bool reduceMotion;
  final bool paused;
  final bool estimatedBytes;
  final double? conntrackUsagePct;

  bool get _hasSelection => selectedFlowId != null || selectedNodeId != null;

  bool _isEdgeEmphasized(TrafficEdgeGeometry edge) {
    if (selectedFlowId != null) return edge.flow.id == selectedFlowId;
    if (selectedNodeId != null) {
      return edge.flow.srcNodeId == selectedNodeId ||
          edge.flow.dstNodeId == selectedNodeId ||
          (edge.stopsAtBarrier && selectedNodeId == kFirewallBarrierNodeId) ||
          (edge.flow.srcZone != null &&
              'zone:${edge.flow.srcZone}' == selectedNodeId) ||
          (edge.flow.dstZone != null &&
              'zone:${edge.flow.dstZone}' == selectedNodeId);
    }
    return false;
  }

  @override
  void paint(Canvas canvas, Size size) {
    _paintColumnHeaders(canvas);

    final dimmedEdges = <TrafficEdgeGeometry>[];
    final regularEdges = <TrafficEdgeGeometry>[];
    final emphasisEdges = <TrafficEdgeGeometry>[];

    for (final edge in layout.edges) {
      if (!_hasSelection) {
        regularEdges.add(edge);
      } else if (_isEdgeEmphasized(edge)) {
        emphasisEdges.add(edge);
      } else {
        dimmedEdges.add(edge);
      }
    }

    for (final edge in dimmedEdges) {
      _paintEdge(canvas, edge, dimmed: true, emphasis: false);
    }
    for (final edge in regularEdges) {
      _paintEdge(canvas, edge, dimmed: false, emphasis: false);
    }
    for (final edge in emphasisEdges) {
      _paintEdge(canvas, edge, dimmed: false, emphasis: true);
    }

    for (final node in layout.nodes) {
      _paintNode(canvas, node);
    }
  }

  void _paintColumnHeaders(Canvas canvas) {
    final bgPaint = Paint()
      ..color = colorScheme.surfaceContainerHigh.withValues(alpha: 0.9);
    final borderPaint = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.0
      ..color = colorScheme.outlineVariant;

    for (final entry in layout.columnHeaders.entries) {
      final rect = entry.value;
      final rrect = RRect.fromRectAndRadius(rect, const Radius.circular(8));
      canvas.drawRRect(rrect, bgPaint);
      canvas.drawRRect(rrect, borderPaint);

      final tp = TextPainter(
        text: TextSpan(
          text: '${entry.key.index + 1}. ${entry.key.title}',
          style: (textTheme.labelMedium ?? const TextStyle(fontSize: 12))
              .copyWith(
                fontWeight: FontWeight.w800,
                color: colorScheme.onSurface,
              ),
        ),
        maxLines: 1,
        ellipsis: '…',
        textDirection: TextDirection.ltr,
      )..layout(maxWidth: rect.width - 16);
      tp.paint(
        canvas,
        Offset(
          rect.left + (rect.width - tp.width) / 2,
          rect.top + (rect.height - tp.height) / 2,
        ),
      );
      tp.dispose();
    }
  }

  void _paintEdge(
    Canvas canvas,
    TrafficEdgeGeometry edge, {
    required bool dimmed,
    required bool emphasis,
  }) {
    final tone = verdictTone(edge.flow.verdict);
    final pair = semanticColors.resolve(tone, colorScheme);
    final baseColor = emphasis ? colorScheme.primary : pair.foreground;
    final alpha = dimmed ? kTrafficDimmedOpacity : 0.72;

    final path = edge.buildPath();

    if (emphasis) {
      canvas.drawPath(
        path,
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeCap = StrokeCap.round
          ..strokeWidth = edge.strokeWidth + 6.0
          ..color = colorScheme.primary.withValues(alpha: 0.24),
      );
    }

    final strokePaint = Paint()
      ..style = PaintingStyle.stroke
      ..strokeCap = StrokeCap.round
      ..strokeWidth = edge.strokeWidth
      ..color = baseColor.withValues(alpha: alpha);

    if (edge.stopsAtBarrier) {
      // Fluxo bloqueado: tracejado vermelho (multimodal para daltonismo).
      canvas.drawPath(_buildDashedPath(path, dash: 9.0, gap: 6.5), strokePaint);
    } else {
      canvas.drawPath(path, strokePaint);
      // Fluxo NAT: linha interna destacada para diferenciar de allow puro.
      if (edge.flow.isNat && !dimmed) {
        canvas.drawPath(
          path,
          Paint()
            ..style = PaintingStyle.stroke
            ..strokeCap = StrokeCap.round
            ..strokeWidth = math.max(1.4, edge.strokeWidth * 0.28)
            ..color = pair.onForeground.withValues(alpha: 0.55),
        );
      }
    }

    if (dimmed) return;

    final shouldAnimate = !reduceMotion && !paused && flowAnimation != null;
    if (shouldAnimate) {
      _paintParticles(canvas, edge, pair, emphasis: emphasis);
    } else {
      _paintStaticMarkers(canvas, edge, pair);
    }
  }

  void _paintParticles(
    Canvas canvas,
    TrafficEdgeGeometry edge,
    SemanticColorPair pair, {
    required bool emphasis,
  }) {
    final samples = computeTrafficParticles(edge, flowAnimation!.value);
    if (samples.isEmpty) return;

    final isDark = colorScheme.brightness == Brightness.dark;
    final coreColor = isDark
        ? Color.lerp(pair.foreground, Colors.white, 0.52)!
        : Color.lerp(pair.foreground, Colors.white, 0.22)!;
    final auraPaint = Paint()
      ..style = PaintingStyle.fill
      ..color = pair.foreground.withValues(alpha: 0.34);
    final corePaint = Paint()
      ..style = PaintingStyle.fill
      ..color = coreColor;

    final halfLen = emphasis ? 5.5 : 4.2;
    final radius = emphasis ? 3.2 : 2.5;

    for (final sample in samples) {
      if (sample.impactProgress > 0) {
        // Pulso contido na barreira de bloqueio (sem atravessar).
        final pulseRadius = 4.0 + sample.impactProgress * 9.0;
        final pulseAlpha = (1.0 - sample.impactProgress) * 0.72;
        canvas.drawCircle(
          sample.position,
          pulseRadius,
          Paint()
            ..style = PaintingStyle.stroke
            ..strokeWidth = 2.0
            ..color = pair.foreground.withValues(alpha: pulseAlpha),
        );
        canvas.drawCircle(sample.position, 3.2, corePaint);
        continue;
      }

      canvas.save();
      canvas.translate(sample.position.dx, sample.position.dy);
      canvas.rotate(sample.angle);
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          Rect.fromCenter(
            center: Offset.zero,
            width: halfLen * 2.4,
            height: radius * 3.0,
          ),
          Radius.circular(radius * 1.5),
        ),
        auraPaint,
      );
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          Rect.fromCenter(
            center: Offset.zero,
            width: halfLen * 2.0,
            height: radius * 2.0,
          ),
          Radius.circular(radius),
        ),
        corePaint,
      );
      canvas.restore();
    }
  }

  /// Marcadores estáticos usados em "Reduzir movimento" ou modo Pausado.
  void _paintStaticMarkers(
    Canvas canvas,
    TrafficEdgeGeometry edge,
    SemanticColorPair pair,
  ) {
    final paint = Paint()
      ..style = PaintingStyle.fill
      ..color = pair.foreground;

    if (edge.stopsAtBarrier) {
      final (endPos, _) = edge.sampleAt(0.92);
      final crossPaint = Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 2.2
        ..strokeCap = StrokeCap.round
        ..color = pair.foreground;
      canvas.drawLine(
        endPos + const Offset(-4.5, -4.5),
        endPos + const Offset(4.5, 4.5),
        crossPaint,
      );
      canvas.drawLine(
        endPos + const Offset(4.5, -4.5),
        endPos + const Offset(-4.5, 4.5),
        crossPaint,
      );
      return;
    }

    for (final t in const <double>[0.35, 0.72]) {
      final (pos, tan) = edge.sampleAt(t);
      final angle = math.atan2(tan.dy, tan.dx);
      canvas.save();
      canvas.translate(pos.dx, pos.dy);
      canvas.rotate(angle);
      final arrow = Path()
        ..moveTo(5.5, 0)
        ..lineTo(-4.0, -4.2)
        ..lineTo(-2.0, 0)
        ..lineTo(-4.0, 4.2)
        ..close();
      canvas.drawPath(arrow, paint);
      canvas.restore();
    }
  }

  void _paintNode(Canvas canvas, TrafficPositionedNode node) {
    final isSelected = node.id == selectedNodeId;
    final hasThreat = node.threatCount > 0;
    final rrect = RRect.fromRectAndRadius(
      node.rect,
      const Radius.circular(AppTheme.cardRadius),
    );

    final SemanticTone tone;
    if (node.isBarrier) {
      tone = SemanticTone.error;
    } else if (hasThreat) {
      tone = SemanticTone.caution;
    } else if (node.kind == 'edge') {
      tone = SemanticTone.primary;
    } else if (node.kind == 'zone') {
      tone = SemanticTone.info;
    } else {
      tone = SemanticTone.secondary;
    }
    final pair = semanticColors.resolve(tone, colorScheme);

    // Halo de ameaça ou seleção.
    if (hasThreat || isSelected) {
      final pulse = (!reduceMotion && !paused && flowAnimation != null)
          ? (0.5 + 0.5 * math.sin(flowAnimation!.value * math.pi * 2))
          : 0.75;
      final haloColor = isSelected ? colorScheme.primary : pair.foreground;
      canvas.drawRRect(
        rrect.inflate(4.0 + pulse * 2.5),
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 2.5
          ..color = haloColor.withValues(alpha: 0.35 + pulse * 0.3),
      );
    }

    // Superfície limpa com alto contraste (AGENTS.md §12).
    final fill = node.isBarrier
        ? pair.container
        : (isSelected ? colorScheme.primaryContainer : colorScheme.surface);
    canvas.drawRRect(rrect, Paint()..color = fill);
    canvas.drawRRect(
      rrect,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = (isSelected || node.isBarrier || hasThreat) ? 2.0 : 1.2
        ..color = isSelected
            ? colorScheme.primary
            : (node.isBarrier || hasThreat
                  ? pair.foreground
                  : colorScheme.outlineVariant),
    );

    // Barra lateral de cor semântica (identificação rápida sem depender só de texto).
    canvas.drawRRect(
      RRect.fromRectAndCorners(
        Rect.fromLTWH(
          node.rect.left + 1,
          node.rect.top + 8,
          4,
          node.rect.height - 16,
        ),
        topRight: const Radius.circular(4),
        bottomRight: const Radius.circular(4),
      ),
      Paint()..color = pair.foreground,
    );

    final fg = node.isBarrier
        ? pair.onContainer
        : (isSelected ? colorScheme.onPrimaryContainer : colorScheme.onSurface);
    final subFg = node.isBarrier
        ? pair.onContainer
        : (isSelected
              ? colorScheme.onPrimaryContainer
              : colorScheme.onSurfaceVariant);

    final titlePrefix = node.isBarrier ? '✕ ' : (hasThreat ? '⚠ ' : '');
    final titleTp = TextPainter(
      text: TextSpan(
        text: '$titlePrefix${node.label}',
        style: (textTheme.labelLarge ?? const TextStyle(fontSize: 13)).copyWith(
          fontWeight: FontWeight.w800,
          color: fg,
        ),
      ),
      maxLines: 1,
      ellipsis: '…',
      textDirection: TextDirection.ltr,
    )..layout(maxWidth: node.rect.width - 24);
    titleTp.paint(canvas, Offset(node.rect.left + 13, node.rect.top + 9));

    final metricLine = _formatNodeMetricLine(node);
    final subTp = TextPainter(
      text: TextSpan(
        text: metricLine,
        style: (textTheme.labelSmall ?? const TextStyle(fontSize: 11)).copyWith(
          fontWeight: FontWeight.w600,
          color: subFg,
        ),
      ),
      maxLines: 1,
      ellipsis: '…',
      textDirection: TextDirection.ltr,
    )..layout(maxWidth: node.rect.width - 24);
    subTp.paint(canvas, Offset(node.rect.left + 13, node.rect.top + 29));

    if (node.kind == 'edge' && conntrackUsagePct != null) {
      final ctTp = TextPainter(
        text: TextSpan(
          text: 'Conntrack ${formatPercent(conntrackUsagePct)}',
          style: (textTheme.labelSmall ?? const TextStyle(fontSize: 10.5))
              .copyWith(fontWeight: FontWeight.w700, color: pair.foreground),
        ),
        maxLines: 1,
        ellipsis: '…',
        textDirection: TextDirection.ltr,
      )..layout(maxWidth: node.rect.width - 24);
      ctTp.paint(canvas, Offset(node.rect.left + 13, node.rect.top + 48));
      ctTp.dispose();
    } else if (hasThreat) {
      final badgeTp = TextPainter(
        text: TextSpan(
          text: '${node.threatCount} ameaça(s)',
          style: (textTheme.labelSmall ?? const TextStyle(fontSize: 10.5))
              .copyWith(fontWeight: FontWeight.w800, color: pair.foreground),
        ),
        maxLines: 1,
        ellipsis: '…',
        textDirection: TextDirection.ltr,
      )..layout(maxWidth: node.rect.width - 24);
      badgeTp.paint(canvas, Offset(node.rect.left + 13, node.rect.top + 45));
      badgeTp.dispose();
    }

    titleTp.dispose();
    subTp.dispose();
  }

  String _formatNodeMetricLine(TrafficPositionedNode node) {
    if (node.isBarrier) {
      return '${formatPps(node.blockedPps)} barrados';
    }
    final totalBps = node.inBps + node.outBps;
    if (node.subtitle != null && node.subtitle!.isNotEmpty) {
      if (totalBps > 0 && !estimatedBytes) {
        return '${node.subtitle} · ${formatBps(totalBps, fractionDigits: 1)}';
      }
      return node.subtitle!;
    }
    if (totalBps > 0 && !estimatedBytes) {
      return formatBps(totalBps, fractionDigits: 1);
    }
    if (node.blockedPps > 0) {
      return '${formatPps(node.blockedPps)} bloqueados';
    }
    return node.ip ?? 'Ativo';
  }

  Path _buildDashedPath(
    Path source, {
    required double dash,
    required double gap,
  }) {
    final dashed = Path();
    for (final metric in source.computeMetrics()) {
      var dist = 0.0;
      while (dist < metric.length) {
        final next = math.min(dist + dash, metric.length);
        dashed.addPath(metric.extractPath(dist, next), Offset.zero);
        dist += dash + gap;
      }
    }
    return dashed;
  }

  @override
  bool shouldRepaint(covariant FirewallTrafficPainter oldDelegate) {
    return oldDelegate.layout != layout ||
        oldDelegate.selectedFlowId != selectedFlowId ||
        oldDelegate.selectedNodeId != selectedNodeId ||
        oldDelegate.reduceMotion != reduceMotion ||
        oldDelegate.paused != paused ||
        oldDelegate.estimatedBytes != estimatedBytes ||
        oldDelegate.conntrackUsagePct != conntrackUsagePct ||
        oldDelegate.colorScheme != colorScheme ||
        oldDelegate.semanticColors != semanticColors;
  }
}
