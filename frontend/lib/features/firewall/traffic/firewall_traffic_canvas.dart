import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_layout.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_painter.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Canvas interativo de fluxo animado em 4 colunas (`RepaintBoundary` + `CustomPainter`).
///
/// - Desacoplado do SSE: renderiza partículas via `AnimationController` (vsync)
///   sem `setState` por frame e interpola taxas suavemente conforme `sampleIntervalMs`.
/// - Respeita automaticamente `MediaQuery.disableAnimationsOf(context)` e pausa
///   quando o app vai para segundo plano (`WidgetsBindingObserver`).
class FirewallTrafficCanvas extends StatefulWidget {
  const FirewallTrafficCanvas({
    super.key,
    required this.snapshot,
    required this.visibleFlows,
    this.recentThreats = const <FirewallThreatNotice>[],
    this.selectedFlowId,
    this.selectedNodeId,
    this.paused = false,
    this.manualReduceMotion = false,
    this.onSelectFlow,
    this.onSelectNode,
    this.onClearSelection,
    this.onTogglePause,
  });

  final FirewallTrafficSnapshot snapshot;
  final List<FirewallTrafficFlow> visibleFlows;
  final List<FirewallThreatNotice> recentThreats;
  final String? selectedFlowId;
  final String? selectedNodeId;
  final bool paused;
  final bool manualReduceMotion;
  final ValueChanged<FirewallTrafficFlow>? onSelectFlow;
  final ValueChanged<TrafficPositionedNode>? onSelectNode;
  final VoidCallback? onClearSelection;
  final VoidCallback? onTogglePause;

  @override
  State<FirewallTrafficCanvas> createState() => FirewallTrafficCanvasState();
}

@visibleForTesting
class FirewallTrafficCanvasState extends State<FirewallTrafficCanvas>
    with TickerProviderStateMixin, WidgetsBindingObserver {
  final TransformationController _transformCtrl = TransformationController();
  final FocusNode _focusNode = FocusNode(debugLabel: 'firewall-traffic-canvas');

  late final AnimationController _flowController;
  late final AnimationController _lerpController;

  Map<String, double> _prevRates = const <String, double>{};
  Map<String, double> _targetRates = const <String, double>{};
  bool _inBackground = false;
  bool _disableAnimations = false;
  Size _lastViewport = const Size(960, 460);
  FirewallTrafficLayout? _cachedLayout;

  /// Exposto para testes de acessibilidade (`MediaQuery.disableAnimationsOf`).
  @visibleForTesting
  bool get isParticleAnimationRunning => _flowController.isAnimating;

  bool get _effectiveReduceMotion =>
      _disableAnimations || widget.manualReduceMotion;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _flowController = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 2400),
    );
    _lerpController = AnimationController(
      vsync: this,
      duration: _interpolationDurationFor(widget.snapshot.sampleIntervalMs),
    )..addListener(_onLerpTick);
    _captureRates(animate: false);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final nextDisable = MediaQuery.disableAnimationsOf(context);
    if (nextDisable != _disableAnimations) {
      _disableAnimations = nextDisable;
    }
    _syncAnimations();
  }

  @override
  void didUpdateWidget(covariant FirewallTrafficCanvas oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.snapshot.sampleIntervalMs !=
        widget.snapshot.sampleIntervalMs) {
      _lerpController.duration = _interpolationDurationFor(
        widget.snapshot.sampleIntervalMs,
      );
    }
    final dataChanged =
        oldWidget.snapshot != widget.snapshot ||
        oldWidget.visibleFlows != widget.visibleFlows ||
        oldWidget.recentThreats != widget.recentThreats;
    if (dataChanged) {
      _captureRates(animate: !_effectiveReduceMotion && !widget.paused);
      _cachedLayout = null;
    }
    if (oldWidget.paused != widget.paused ||
        oldWidget.manualReduceMotion != widget.manualReduceMotion ||
        dataChanged) {
      _syncAnimations();
    }
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    final bg =
        state == AppLifecycleState.paused ||
        state == AppLifecycleState.inactive ||
        state == AppLifecycleState.hidden;
    if (bg != _inBackground) {
      _inBackground = bg;
      _syncAnimations();
    }
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _lerpController.removeListener(_onLerpTick);
    _flowController.dispose();
    _lerpController.dispose();
    _transformCtrl.dispose();
    _focusNode.dispose();
    super.dispose();
  }

  Duration _interpolationDurationFor(int sampleIntervalMs) {
    // Suaviza mudanças entre ticks (2 s Debian -> ~420 ms, 5 s OpenWrt/MikroTik -> ~650 ms).
    final ms = (sampleIntervalMs * 0.2).round().clamp(350, 650);
    return Duration(milliseconds: ms);
  }

  double _rateMetricFor(FirewallTrafficFlow flow) {
    final usePps =
        widget.snapshot.totals.estimatedBytes ||
        flow.isBlocked ||
        flow.bps <= 0;
    return usePps ? math.max(flow.pps, flow.blockedHits.toDouble()) : flow.bps;
  }

  void _captureRates({required bool animate}) {
    final nextTargets = <String, double>{
      for (final f in widget.visibleFlows) f.id: _rateMetricFor(f),
    };
    _prevRates = _currentInterpolatedRates();
    _targetRates = nextTargets;
    if (animate && _prevRates.isNotEmpty) {
      _lerpController.forward(from: 0);
    } else {
      _lerpController.value = 1.0;
    }
  }

  Map<String, double> _currentInterpolatedRates() {
    if (_targetRates.isEmpty) return const <String, double>{};
    final t = Curves.easeOutCubic.transform(_lerpController.value);
    if (t >= 1.0) return _targetRates;
    final out = <String, double>{};
    for (final entry in _targetRates.entries) {
      final from = _prevRates[entry.key] ?? entry.value;
      out[entry.key] = from + (entry.value - from) * t;
    }
    return out;
  }

  void _onLerpTick() {
    _cachedLayout = null;
  }

  void _syncAnimations() {
    final shouldRun =
        !_inBackground &&
        !_effectiveReduceMotion &&
        !widget.paused &&
        widget.visibleFlows.isNotEmpty;
    if (shouldRun) {
      if (!_flowController.isAnimating) {
        _flowController.repeat();
      }
    } else if (_flowController.isAnimating) {
      _flowController.stop();
    }
  }

  FirewallTrafficLayout _resolveLayout(Size viewport) {
    if (_cachedLayout != null && _lastViewport == viewport) {
      return _cachedLayout!;
    }
    _lastViewport = viewport;
    final built = buildFirewallTrafficLayout(
      snapshot: widget.snapshot,
      visibleFlows: widget.visibleFlows,
      viewportSize: viewport,
      recentThreats: widget.recentThreats,
      interpolatedRates: _currentInterpolatedRates(),
    );
    _cachedLayout = built;
    return built;
  }

  void _zoomBy(double factor) {
    final current = _transformCtrl.value.clone();
    final scale = current.getMaxScaleOnAxis();
    final nextScale = (scale * factor).clamp(0.55, 2.2);
    final ratio = nextScale / scale;
    final center = Offset(_lastViewport.width / 2, _lastViewport.height / 2);
    final next = Matrix4.identity()
      ..translateByDouble(center.dx, center.dy, 0, 1)
      ..scaleByDouble(ratio, ratio, 1, 1)
      ..translateByDouble(-center.dx, -center.dy, 0, 1)
      ..multiply(current);
    _transformCtrl.value = next;
  }

  void _resetZoom() {
    _transformCtrl.value = Matrix4.identity();
  }

  void _handleTapUp(TapUpDetails details, FirewallTrafficLayout layout) {
    _focusNode.requestFocus();
    // GestureDetector já é descendente de InteractiveViewer: localPosition está
    // em coordenadas da cena/mundo (chamar toScene aplicaria a inversa 2x).
    final worldPoint = details.localPosition;
    final node = layout.hitTestNode(worldPoint);
    if (node != null) {
      widget.onSelectNode?.call(node);
      return;
    }
    final edge = layout.hitTestEdge(worldPoint);
    if (edge != null) {
      widget.onSelectFlow?.call(edge.flow);
      return;
    }
    widget.onClearSelection?.call();
  }

  KeyEventResult _handleKeyEvent(FocusNode _, KeyEvent event) {
    if (event is! KeyDownEvent) return KeyEventResult.ignored;
    final key = event.logicalKey;
    if (key == LogicalKeyboardKey.space) {
      widget.onTogglePause?.call();
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.escape) {
      widget.onClearSelection?.call();
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.equal ||
        key == LogicalKeyboardKey.add ||
        key == LogicalKeyboardKey.numpadAdd) {
      _zoomBy(1.2);
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.minus ||
        key == LogicalKeyboardKey.numpadSubtract) {
      _zoomBy(1 / 1.2);
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.digit0 || key == LogicalKeyboardKey.numpad0) {
      _resetZoom();
      return KeyEventResult.handled;
    }
    return KeyEventResult.ignored;
  }

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final semantics = context.semanticColors;

    return Focus(
      focusNode: _focusNode,
      onKeyEvent: _handleKeyEvent,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: <Widget>[
          // Legenda multimodal + controles de zoom + selo de movimento reduzido.
          Wrap(
            spacing: 8,
            runSpacing: 6,
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              Wrap(
                spacing: 8,
                runSpacing: 6,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  const SemanticChip(
                    label: 'Aceito (sólido)',
                    tone: SemanticTone.success,
                    icon: Icons.arrow_forward,
                    compact: true,
                  ),
                  const SemanticChip(
                    label: 'NAT (redirecionado)',
                    tone: SemanticTone.info,
                    icon: Icons.alt_route,
                    compact: true,
                  ),
                  const SemanticChip(
                    label: 'Bloqueado (tracejado · para na borda)',
                    tone: SemanticTone.error,
                    icon: Icons.block,
                    compact: true,
                  ),
                  if (_effectiveReduceMotion)
                    const SemanticChip(
                      label: 'Movimento reduzido ativo',
                      tone: SemanticTone.warning,
                      icon: Icons.motion_photos_off_outlined,
                      compact: true,
                    ),
                ],
              ),
              Row(
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  IconButton.outlined(
                    tooltip: 'Afastar zoom (-)',
                    visualDensity: VisualDensity.compact,
                    onPressed: () => _zoomBy(1 / 1.2),
                    icon: const Icon(Icons.zoom_out, size: 18),
                  ),
                  const SizedBox(width: 4),
                  IconButton.outlined(
                    tooltip: 'Enquadrar (0)',
                    visualDensity: VisualDensity.compact,
                    onPressed: _resetZoom,
                    icon: const Icon(Icons.fit_screen_outlined, size: 18),
                  ),
                  const SizedBox(width: 4),
                  IconButton.outlined(
                    tooltip: 'Aproximar zoom (+)',
                    visualDensity: VisualDensity.compact,
                    onPressed: () => _zoomBy(1.2),
                    icon: const Icon(Icons.zoom_in, size: 18),
                  ),
                ],
              ),
            ],
          ),
          const SizedBox(height: 10),
          Container(
            height: 460,
            decoration: BoxDecoration(
              color: scheme.surfaceContainerLowest,
              borderRadius: AppTheme.borderRadius,
              border: Border.all(color: scheme.outlineVariant),
            ),
            clipBehavior: Clip.antiAlias,
            child: LayoutBuilder(
              builder: (context, constraints) {
                final viewport = Size(
                  constraints.maxWidth,
                  constraints.maxHeight,
                );
                final layout = _resolveLayout(viewport);

                return Stack(
                  children: <Widget>[
                    InteractiveViewer(
                      transformationController: _transformCtrl,
                      minScale: 0.55,
                      maxScale: 2.2,
                      constrained: false,
                      boundaryMargin: const EdgeInsets.all(48),
                      child: GestureDetector(
                        behavior: HitTestBehavior.opaque,
                        onTapUp: (d) => _handleTapUp(d, layout),
                        child: RepaintBoundary(
                          child: AnimatedBuilder(
                            animation: _lerpController,
                            builder: (context, _) {
                              final currentLayout = _lerpController.isAnimating
                                  ? buildFirewallTrafficLayout(
                                      snapshot: widget.snapshot,
                                      visibleFlows: widget.visibleFlows,
                                      viewportSize: viewport,
                                      recentThreats: widget.recentThreats,
                                      interpolatedRates:
                                          _currentInterpolatedRates(),
                                    )
                                  : layout;
                              return CustomPaint(
                                size: currentLayout.canvasSize,
                                painter: FirewallTrafficPainter(
                                  layout: currentLayout,
                                  colorScheme: scheme,
                                  semanticColors: semantics,
                                  textTheme: context.textTheme,
                                  flowAnimation: _effectiveReduceMotion
                                      ? null
                                      : _flowController,
                                  selectedFlowId: widget.selectedFlowId,
                                  selectedNodeId: widget.selectedNodeId,
                                  reduceMotion: _effectiveReduceMotion,
                                  paused: widget.paused,
                                  estimatedBytes:
                                      widget.snapshot.totals.estimatedBytes,
                                  conntrackUsagePct:
                                      widget.snapshot.totals.conntrackUsagePct,
                                ),
                                child: SizedBox(
                                  width: currentLayout.canvasSize.width,
                                  height: currentLayout.canvasSize.height,
                                  child: _TrafficAccessibilityLayer(
                                    layout: currentLayout,
                                    onSelectNode: widget.onSelectNode,
                                    onSelectFlow: widget.onSelectFlow,
                                  ),
                                ),
                              );
                            },
                          ),
                        ),
                      ),
                    ),
                    // Indicador discreto de atalho de teclado no canto inferior.
                    Positioned(
                      right: 10,
                      bottom: 8,
                      child: IgnorePointer(
                        child: Container(
                          padding: const EdgeInsets.symmetric(
                            horizontal: 8,
                            vertical: 4,
                          ),
                          decoration: BoxDecoration(
                            color: scheme.surface.withValues(alpha: 0.9),
                            borderRadius: BorderRadius.circular(8),
                            border: Border.all(color: scheme.outlineVariant),
                          ),
                          child: Text(
                            'Clique num fluxo ou nó para inspecionar · Espaço pausa',
                            style: context.textTheme.labelSmall?.copyWith(
                              color: scheme.onSurfaceVariant,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                        ),
                      ),
                    ),
                  ],
                );
              },
            ),
          ),
        ],
      ),
    );
  }
}

/// Camada transparente de `Semantics` ancorada sobre os nós do canvas para
/// leitores de tela e navegação acessível por teclado (`AGENTS.md §12`).
class _TrafficAccessibilityLayer extends StatelessWidget {
  const _TrafficAccessibilityLayer({
    required this.layout,
    this.onSelectNode,
    this.onSelectFlow,
  });

  final FirewallTrafficLayout layout;
  final ValueChanged<TrafficPositionedNode>? onSelectNode;
  final ValueChanged<FirewallTrafficFlow>? onSelectFlow;

  @override
  Widget build(BuildContext context) {
    return Stack(
      children: <Widget>[
        for (final node in layout.nodes)
          Positioned.fromRect(
            rect: node.rect,
            child: Semantics(
              button: true,
              label:
                  '${node.column.title}: ${node.label}'
                  '${node.isBarrier ? ', barreira de bloqueio' : ''}'
                  '${node.threatCount > 0 ? ', ${node.threatCount} ameaças ativas' : ''}',
              onTap: onSelectNode != null ? () => onSelectNode!(node) : null,
              child: const SizedBox.expand(),
            ),
          ),
        if (layout.edges.isNotEmpty)
          Semantics(
            label:
                'Mapa de tráfego com ${layout.edges.length} fluxos visíveis. '
                '${layout.edges.where((e) => e.stopsAtBarrier).length} bloqueados na borda.',
            child: const SizedBox.shrink(),
          ),
      ],
    );
  }
}

/// Helper legível de veredito para leitores de tela.
String describeFlowSemantics(FirewallTrafficFlow flow) {
  final portPart = flow.dstPort != null
      ? ' porta ${flow.dstPort} ${flow.proto.toUpperCase()}'
      : ' ${flow.proto.toUpperCase()}';
  return 'Fluxo ${verdictLabel(flow.verdict).toLowerCase()} '
      'de ${flow.srcIp} para ${flow.dstIp}$portPart';
}
