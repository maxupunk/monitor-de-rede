import 'dart:math' as math;
import 'dart:ui';

import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';

/// Identificador sintético do nó de Barreira de Bloqueio na Coluna 2 (Borda).
const String kFirewallBarrierNodeId = '__barrier__';

/// Teto rígido de partículas por aresta para orçamento <= 240 primitivas/frame.
const int kMaxTrafficParticlesPerEdge = 6;

/// Espessura mínima e máxima das faixas Sankey.
const double kMinTrafficStrokeWidth = 2.5;
const double kMaxTrafficStrokeWidth = 18.0;

/// Colunas fixas da visualização de tráfego (esquerda → direita).
enum TrafficColumnKind {
  sources('Origens'),
  edge('Borda / Firewall'),
  zones('Zonas'),
  destinations('Destinos / Serviços');

  const TrafficColumnKind(this.title);

  final String title;
}

/// Nó posicionado no espaço de coordenadas do canvas.
@immutable
class TrafficPositionedNode {
  const TrafficPositionedNode({
    required this.id,
    required this.label,
    required this.kind,
    required this.column,
    required this.rect,
    this.subtitle,
    this.zoneRole,
    this.ip,
    this.deviceId,
    this.inBps = 0,
    this.outBps = 0,
    this.blockedPps = 0,
    this.threatCount = 0,
    this.isBarrier = false,
    this.sourceNode,
  });

  final String id;
  final String label;
  final String kind;
  final TrafficColumnKind column;
  final Rect rect;
  final String? subtitle;
  final String? zoneRole;
  final String? ip;
  final int? deviceId;
  final double inBps;
  final double outBps;
  final double blockedPps;
  final int threatCount;
  final bool isBarrier;
  final FirewallTrafficNode? sourceNode;

  Offset get leftAnchor => Offset(rect.left, rect.center.dy);
  Offset get rightAnchor => Offset(rect.right, rect.center.dy);
}

/// Segmento Bézier cúbico de um fluxo (um fluxo que cruza a borda gera até 3
/// segmentos conectados: Origem→Borda, Borda→Zona, Zona→Destino; um fluxo
/// bloqueado gera 1 segmento: Origem→Barreira da Borda).
@immutable
class TrafficBezierSegment {
  const TrafficBezierSegment({
    required this.p0,
    required this.p1,
    required this.p2,
    required this.p3,
  });

  final Offset p0;
  final Offset p1;
  final Offset p2;
  final Offset p3;

  Offset pointAt(double t) {
    final u = 1.0 - t;
    final uu = u * u;
    final tt = t * t;
    final uuu = uu * u;
    final ttt = tt * t;
    final x =
        uuu * p0.dx + 3.0 * uu * t * p1.dx + 3.0 * u * tt * p2.dx + ttt * p3.dx;
    final y =
        uuu * p0.dy + 3.0 * uu * t * p1.dy + 3.0 * u * tt * p2.dy + ttt * p3.dy;
    return Offset(x, y);
  }

  Offset tangentAt(double t) {
    final u = 1.0 - t;
    final dx =
        3.0 * u * u * (p1.dx - p0.dx) +
        6.0 * u * t * (p2.dx - p1.dx) +
        3.0 * t * t * (p3.dx - p2.dx);
    final dy =
        3.0 * u * u * (p1.dy - p0.dy) +
        6.0 * u * t * (p2.dy - p1.dy) +
        3.0 * t * t * (p3.dy - p2.dy);
    return Offset(dx, dy);
  }

  /// Estimativa rápida do comprimento da curva por 6 sub-segmentos.
  double approximateLength() {
    var total = 0.0;
    var prev = p0;
    for (var i = 1; i <= 6; i++) {
      final cur = pointAt(i / 6.0);
      total += (cur - prev).distance;
      prev = cur;
    }
    return total;
  }

  Path toPath() => Path()
    ..moveTo(p0.dx, p0.dy)
    ..cubicTo(p1.dx, p1.dy, p2.dx, p2.dy, p3.dx, p3.dy);
}

/// Aresta completa pronta para pintura e hit-testing.
@immutable
class TrafficEdgeGeometry {
  const TrafficEdgeGeometry({
    required this.flow,
    required this.segments,
    required this.strokeWidth,
    required this.particleCount,
    required this.speedFactor,
    required this.stopsAtBarrier,
  });

  final FirewallTrafficFlow flow;
  final List<TrafficBezierSegment> segments;
  final double strokeWidth;
  final int particleCount;
  final double speedFactor;
  final bool stopsAtBarrier;

  Path buildPath() {
    final path = Path();
    if (segments.isEmpty) return path;
    path.moveTo(segments.first.p0.dx, segments.first.p0.dy);
    for (final seg in segments) {
      path.cubicTo(
        seg.p1.dx,
        seg.p1.dy,
        seg.p2.dx,
        seg.p2.dy,
        seg.p3.dx,
        seg.p3.dy,
      );
    }
    return path;
  }

  /// Avalia posição e tangente normalizadas ao longo do caminho composto `[0, 1]`.
  (Offset position, Offset tangent) sampleAt(double t) {
    if (segments.isEmpty) return (Offset.zero, const Offset(1, 0));
    final clamped = t.clamp(0.0, 1.0);
    final scaled = clamped * segments.length;
    final idx = scaled.floor().clamp(0, segments.length - 1);
    final localT = (scaled - idx).clamp(0.0, 1.0);
    final seg = segments[idx];
    return (seg.pointAt(localT), seg.tangentAt(localT));
  }
}

/// Partícula animada pronta para pintura.
@immutable
class TrafficParticleSample {
  const TrafficParticleSample({
    required this.position,
    required this.angle,
    required this.impactProgress,
  });

  final Offset position;
  final double angle;

  /// `> 0` apenas quando uma partícula bloqueada encosta na barreira (`[0, 1]`).
  final double impactProgress;
}

/// Layout determinístico completo das 4 colunas (puro, sem Flutter widgets).
@immutable
class FirewallTrafficLayout {
  const FirewallTrafficLayout({
    required this.canvasSize,
    required this.columnHeaders,
    required this.nodes,
    required this.edges,
    required this.barrierNode,
  });

  final Size canvasSize;
  final Map<TrafficColumnKind, Rect> columnHeaders;
  final List<TrafficPositionedNode> nodes;
  final List<TrafficEdgeGeometry> edges;
  final TrafficPositionedNode? barrierNode;

  bool get isEmpty => nodes.isEmpty && edges.isEmpty;

  TrafficPositionedNode? nodeById(String id) {
    for (final n in nodes) {
      if (n.id == id) return n;
    }
    return null;
  }

  /// Hit-test de nó na coordenada do mundo.
  TrafficPositionedNode? hitTestNode(Offset point) {
    for (var i = nodes.length - 1; i >= 0; i--) {
      if (nodes[i].rect.inflate(4).contains(point)) {
        return nodes[i];
      }
    }
    return null;
  }

  /// Hit-test de fluxo pela distância mínima aos segmentos Bézier.
  TrafficEdgeGeometry? hitTestEdge(Offset point, {double tolerance = 12.0}) {
    TrafficEdgeGeometry? best;
    var bestDist = double.infinity;

    for (final edge in edges) {
      final threshold = math.max(tolerance, edge.strokeWidth * 0.6 + 6.0);
      for (final seg in edge.segments) {
        const samples = 14;
        for (var i = 0; i <= samples; i++) {
          final p = seg.pointAt(i / samples);
          final d = (p - point).distance;
          if (d <= threshold && d < bestDist) {
            bestDist = d;
            best = edge;
          }
        }
      }
    }
    return best;
  }
}

/// Calcula a espessura logarítmica da faixa (`bps`, ou `pps` quando `estimatedBytes`).
double computeTrafficStrokeWidth(
  FirewallTrafficFlow flow, {
  required bool estimatedBytes,
}) {
  final metric = (estimatedBytes || flow.isBlocked || flow.bps <= 0)
      ? math.max(flow.pps, flow.blockedHits.toDouble())
      : flow.bps;
  if (metric <= 0) return kMinTrafficStrokeWidth;
  final logVal = math.log(metric + 1.0) / math.ln10;
  // bps típicos vão de 10^2 a 10^9; pps de 10^0 a 10^5.
  final maxLog = (estimatedBytes || flow.isBlocked || flow.bps <= 0)
      ? 4.5
      : 9.0;
  final normalized = (logVal / maxLog).clamp(0.0, 1.0);
  return kMinTrafficStrokeWidth +
      normalized * (kMaxTrafficStrokeWidth - kMinTrafficStrokeWidth);
}

/// Calcula a contagem de partículas `[1..kMaxTrafficParticlesPerEdge]` por fluxo.
int computeTrafficParticleCount(
  FirewallTrafficFlow flow, {
  required bool estimatedBytes,
}) {
  final width = computeTrafficStrokeWidth(flow, estimatedBytes: estimatedBytes);
  final ratio =
      (width - kMinTrafficStrokeWidth) /
      (kMaxTrafficStrokeWidth - kMinTrafficStrokeWidth);
  return (1 + (ratio * (kMaxTrafficParticlesPerEdge - 1)).round()).clamp(
    1,
    kMaxTrafficParticlesPerEdge,
  );
}

/// Calcula o fator de velocidade `[0.45..1.8]` das partículas.
double computeTrafficSpeedFactor(
  FirewallTrafficFlow flow, {
  required bool estimatedBytes,
}) {
  final width = computeTrafficStrokeWidth(flow, estimatedBytes: estimatedBytes);
  final ratio =
      (width - kMinTrafficStrokeWidth) /
      (kMaxTrafficStrokeWidth - kMinTrafficStrokeWidth);
  return 0.45 + ratio * 1.35;
}

/// Gera as amostras de partículas de uma aresta para a fase `[0, 1)`.
List<TrafficParticleSample> computeTrafficParticles(
  TrafficEdgeGeometry edge,
  double phase,
) {
  if (edge.segments.isEmpty || edge.particleCount <= 0) {
    return const <TrafficParticleSample>[];
  }
  final out = <TrafficParticleSample>[];
  final count = edge.particleCount.clamp(1, kMaxTrafficParticlesPerEdge);
  final shifted = (phase * edge.speedFactor) % 1.0;

  for (var i = 0; i < count; i++) {
    final rawT = (shifted + i / count) % 1.0;
    if (edge.stopsAtBarrier) {
      // Nos últimos 18% do ciclo a partícula encosta na barreira e pulsa ali.
      const travelPortion = 0.82;
      final t = rawT < travelPortion ? (rawT / travelPortion) : 1.0;
      final impact = rawT < travelPortion
          ? 0.0
          : ((rawT - travelPortion) / (1.0 - travelPortion)).clamp(0.0, 1.0);
      final (pos, tan) = edge.sampleAt(t);
      out.add(
        TrafficParticleSample(
          position: pos,
          angle: math.atan2(tan.dy, tan.dx),
          impactProgress: impact,
        ),
      );
    } else {
      final (pos, tan) = edge.sampleAt(rawT);
      out.add(
        TrafficParticleSample(
          position: pos,
          angle: math.atan2(tan.dy, tan.dx),
          impactProgress: 0.0,
        ),
      );
    }
  }
  return out;
}

/// Constrói o layout determinístico das 4 colunas a partir do snapshot e fluxos filtrados.
FirewallTrafficLayout buildFirewallTrafficLayout({
  required FirewallTrafficSnapshot snapshot,
  required List<FirewallTrafficFlow> visibleFlows,
  required Size viewportSize,
  List<FirewallThreatNotice> recentThreats = const <FirewallThreatNotice>[],
  Map<String, double>? interpolatedRates,
}) {
  final width = math.max(820.0, viewportSize.width);
  const topHeaderHeight = 42.0;
  const paddingX = 24.0;
  const paddingBottom = 24.0;
  const nodeWidth = 176.0;
  const nodeHeight = 62.0;
  const nodeGapY = 14.0;

  final threatByIp = <String, int>{};
  for (final t in recentThreats) {
    final ip = t.sourceIp?.trim();
    if (ip != null && ip.isNotEmpty) {
      threatByIp[ip] = (threatByIp[ip] ?? 0) + 1;
    }
  }

  final nodeMap = <String, FirewallTrafficNode>{
    for (final n in snapshot.nodes) n.id: n,
  };

  // Classificação determinística nas 4 colunas.
  final col1Specs = <_NodeBucket>[];
  final col1Seen = <String>{};
  final col3Specs = <_NodeBucket>[];
  final col3Seen = <String>{};
  final col4Specs = <_NodeBucket>[];
  final col4Seen = <String>{};

  FirewallTrafficNode? edgeSourceNode;
  for (final n in snapshot.nodes) {
    if (n.kind == 'edge') {
      edgeSourceNode = n;
      break;
    }
  }

  void ensureCol1(String id, String label, String kind, {String? ip}) {
    if (col1Seen.add(id)) {
      final raw = nodeMap[id];
      final threats = ip != null
          ? (threatByIp[ip] ?? 0)
          : (kind == 'internet'
                ? threatByIp.values.fold<int>(0, (a, b) => a + b)
                : 0);
      col1Specs.add(
        _NodeBucket(
          id: id,
          label: raw?.label ?? label,
          kind: raw?.kind ?? kind,
          ip: raw?.ip ?? ip,
          zoneRole: raw?.zoneRole,
          deviceId: raw?.deviceId,
          inBps: raw?.inBps ?? 0,
          outBps: raw?.outBps ?? 0,
          blockedPps: raw?.blockedPps ?? 0,
          threatCount: threats,
          sourceNode: raw,
        ),
      );
    }
  }

  void ensureCol3(String zoneId) {
    final id = 'zone:$zoneId';
    if (col3Seen.add(id)) {
      final raw = nodeMap[id];
      col3Specs.add(
        _NodeBucket(
          id: id,
          label: raw?.label ?? zoneId.toUpperCase(),
          kind: 'zone',
          zoneRole: raw?.zoneRole ?? zoneId,
          inBps: raw?.inBps ?? 0,
          outBps: raw?.outBps ?? 0,
          blockedPps: raw?.blockedPps ?? 0,
          sourceNode: raw,
        ),
      );
    }
  }

  void ensureCol4(
    String id,
    String label,
    String kind, {
    String? ip,
    String? subtitle,
  }) {
    if (col4Seen.add(id)) {
      final raw = nodeMap[id];
      col4Specs.add(
        _NodeBucket(
          id: id,
          label: raw?.label ?? label,
          subtitle: subtitle,
          kind: raw?.kind ?? kind,
          ip: raw?.ip ?? ip,
          zoneRole: raw?.zoneRole,
          deviceId: raw?.deviceId,
          inBps: raw?.inBps ?? 0,
          outBps: raw?.outBps ?? 0,
          blockedPps: raw?.blockedPps ?? 0,
          sourceNode: raw,
        ),
      );
    }
  }

  // Semeia nós estruturais conhecidos do snapshot.
  for (final n in snapshot.nodes) {
    if (n.kind == 'internet') {
      ensureCol1(n.id, n.label, n.kind, ip: n.ip);
    } else if (n.kind == 'zone') {
      ensureCol3(n.zoneId ?? n.id.replaceFirst('zone:', ''));
    }
  }

  var hasBlockedFlow = snapshot.totals.blockedPps > 0;
  final flowRouteMap = <String, _FlowRouteIds>{};

  for (final flow in visibleFlows) {
    if (flow.isBlocked) hasBlockedFlow = true;

    // Coluna 1 (Origem)
    final srcId = _resolveSourceColumnId(flow, nodeMap);
    final srcLabel = _resolveSourceLabel(flow, nodeMap[srcId]);
    ensureCol1(
      srcId,
      srcLabel,
      srcId.startsWith('internet') ? 'internet' : 'host',
      ip: flow.srcIp,
    );

    if (flow.isBlocked) {
      flowRouteMap[flow.id] = _FlowRouteIds(
        srcId: srcId,
        zoneId: null,
        dstId: kFirewallBarrierNodeId,
        blocked: true,
      );
      continue;
    }

    // Coluna 3 (Zona)
    final zName = (flow.dstZone != null && flow.dstZone!.isNotEmpty)
        ? flow.dstZone!
        : ((flow.srcZone != null && flow.srcZone!.isNotEmpty)
              ? flow.srcZone!
              : 'wan');
    ensureCol3(zName);

    // Coluna 4 (Destino / Serviço)
    final dstId = _resolveDestColumnId(flow, nodeMap);
    final dstLabel = _resolveDestLabel(flow, nodeMap[dstId]);
    final portSub = flow.dstPort != null
        ? ':${flow.dstPort} ${flow.proto.toUpperCase()}'
        : flow.proto.toUpperCase();
    ensureCol4(
      dstId,
      dstLabel,
      flow.dstNodeId == 'internet' ? 'internet' : 'host',
      ip: flow.dstIp,
      subtitle: portSub,
    );

    flowRouteMap[flow.id] = _FlowRouteIds(
      srcId: srcId,
      zoneId: 'zone:$zName',
      dstId: dstId,
      blocked: false,
    );
  }

  // Ordena colunas por volume (e ameaças no topo da Coluna 1) para estabilidade visual.
  col1Specs.sort((a, b) {
    if (a.threatCount != b.threatCount) {
      return b.threatCount.compareTo(a.threatCount);
    }
    final volB = b.inBps + b.outBps + b.blockedPps * 1000;
    final volA = a.inBps + a.outBps + a.blockedPps * 1000;
    final cmp = volB.compareTo(volA);
    return cmp != 0 ? cmp : a.id.compareTo(b.id);
  });
  col3Specs.sort((a, b) {
    final volB = b.inBps + b.outBps;
    final volA = a.inBps + a.outBps;
    final cmp = volB.compareTo(volA);
    return cmp != 0 ? cmp : a.id.compareTo(b.id);
  });
  col4Specs.sort((a, b) {
    final volB = b.inBps + b.outBps;
    final volA = a.inBps + a.outBps;
    final cmp = volB.compareTo(volA);
    return cmp != 0 ? cmp : a.id.compareTo(b.id);
  });

  // Limita visualmente cada coluna a 10 cartões para manter o Sankey legível.
  final trimmedCol1 = col1Specs.take(10).toList(growable: false);
  final trimmedCol3 = col3Specs.take(10).toList(growable: false);
  final trimmedCol4 = col4Specs.take(10).toList(growable: false);

  final maxRows = math.max(
    math.max(trimmedCol1.length, trimmedCol3.length),
    math.max(trimmedCol4.length, hasBlockedFlow ? 2 : 1),
  );
  final contentHeight = math.max(
    360.0,
    topHeaderHeight + 20.0 + maxRows * (nodeHeight + nodeGapY) + paddingBottom,
  );
  final canvasHeight = math.max(viewportSize.height, contentHeight);
  final canvasSize = Size(width, canvasHeight);

  // Coordenadas X das 4 colunas igualmente distribuídas.
  final usableWidth = width - paddingX * 2 - nodeWidth;
  final colX = <TrafficColumnKind, double>{
    TrafficColumnKind.sources: paddingX,
    TrafficColumnKind.edge: paddingX + usableWidth * (1 / 3),
    TrafficColumnKind.zones: paddingX + usableWidth * (2 / 3),
    TrafficColumnKind.destinations: paddingX + usableWidth,
  };

  final columnHeaders = <TrafficColumnKind, Rect>{
    for (final col in TrafficColumnKind.values)
      col: Rect.fromLTWH(colX[col]!, 10.0, nodeWidth, 26.0),
  };

  final positioned = <TrafficPositionedNode>[];
  final sourceById = <String, TrafficPositionedNode>{};
  final zoneById = <String, TrafficPositionedNode>{};
  final destById = <String, TrafficPositionedNode>{};

  void layoutColumn(
    TrafficColumnKind col,
    List<_NodeBucket> items,
    Map<String, TrafficPositionedNode> targetIndex,
  ) {
    if (items.isEmpty) return;
    final totalH =
        items.length * nodeHeight + math.max(0, items.length - 1) * nodeGapY;
    final availH = canvasHeight - topHeaderHeight - paddingBottom;
    final startY = topHeaderHeight + math.max(12.0, (availH - totalH) / 2.0);
    final x = colX[col]!;

    for (var i = 0; i < items.length; i++) {
      final item = items[i];
      final rect = Rect.fromLTWH(
        x,
        startY + i * (nodeHeight + nodeGapY),
        nodeWidth,
        nodeHeight,
      );
      final node = TrafficPositionedNode(
        id: item.id,
        label: item.label,
        subtitle: item.subtitle,
        kind: item.kind,
        column: col,
        rect: rect,
        zoneRole: item.zoneRole,
        ip: item.ip,
        deviceId: item.deviceId,
        inBps: item.inBps,
        outBps: item.outBps,
        blockedPps: item.blockedPps,
        threatCount: item.threatCount,
        sourceNode: item.sourceNode,
      );
      positioned.add(node);
      targetIndex[node.id] = node;
    }
  }

  layoutColumn(TrafficColumnKind.sources, trimmedCol1, sourceById);
  layoutColumn(TrafficColumnKind.zones, trimmedCol3, zoneById);
  layoutColumn(TrafficColumnKind.destinations, trimmedCol4, destById);

  // Coluna 2: Borda / Firewall + Barreira de Bloqueio (sempre visível quando há bloqueios).
  final edgeId = edgeSourceNode?.id ?? 'edge:${snapshot.targetId}';
  final edgeLabel =
      edgeSourceNode?.label ??
      (snapshot.targetName.isNotEmpty
          ? snapshot.targetName
          : 'Alvo #${snapshot.targetId}');
  final edgeX = colX[TrafficColumnKind.edge]!;
  final availH = canvasHeight - topHeaderHeight - paddingBottom;
  const edgeHeight = 76.0;
  const barrierHeight = 62.0;
  const edgeBarrierGap = 28.0;
  final totalCol2H = hasBlockedFlow
      ? (edgeHeight + edgeBarrierGap + barrierHeight)
      : edgeHeight;
  final col2StartY =
      topHeaderHeight + math.max(18.0, (availH - totalCol2H) / 2.0);

  final edgeNode = TrafficPositionedNode(
    id: edgeId,
    label: edgeLabel,
    subtitle: snapshot.driverKind.shortLabel,
    kind: 'edge',
    column: TrafficColumnKind.edge,
    rect: Rect.fromLTWH(edgeX, col2StartY, nodeWidth, edgeHeight),
    inBps: snapshot.totals.allowedBps,
    outBps: snapshot.totals.allowedBps,
    blockedPps: snapshot.totals.blockedPps,
    sourceNode: edgeSourceNode,
  );
  positioned.add(edgeNode);

  TrafficPositionedNode? barrierNode;
  if (hasBlockedFlow) {
    barrierNode = TrafficPositionedNode(
      id: kFirewallBarrierNodeId,
      label: 'Barreira de bloqueio',
      subtitle: 'Bloqueados na borda',
      kind: 'barrier',
      column: TrafficColumnKind.edge,
      rect: Rect.fromLTWH(
        edgeX,
        col2StartY + edgeHeight + edgeBarrierGap,
        nodeWidth,
        barrierHeight,
      ),
      blockedPps: snapshot.totals.blockedPps,
      isBarrier: true,
    );
    positioned.add(barrierNode);
  }

  // Gera geometria Bézier para cada fluxo visível.
  final edges = <TrafficEdgeGeometry>[];
  final estimatedBytes = snapshot.totals.estimatedBytes;

  for (final flow in visibleFlows) {
    final route = flowRouteMap[flow.id];
    if (route == null) continue;
    final srcNode = sourceById[route.srcId];
    if (srcNode == null) continue;

    final effectiveFlow =
        (interpolatedRates != null && interpolatedRates.containsKey(flow.id))
        ? FirewallTrafficFlow(
            id: flow.id,
            srcNodeId: flow.srcNodeId,
            dstNodeId: flow.dstNodeId,
            srcZone: flow.srcZone,
            dstZone: flow.dstZone,
            srcIp: flow.srcIp,
            dstIp: flow.dstIp,
            dstPort: flow.dstPort,
            proto: flow.proto,
            verdict: flow.verdict,
            natTarget: flow.natTarget,
            ruleId: flow.ruleId,
            bps: estimatedBytes ? flow.bps : interpolatedRates[flow.id]!,
            pps: estimatedBytes ? interpolatedRates[flow.id]! : flow.pps,
            conns: flow.conns,
            blockedHits: flow.blockedHits,
            country: flow.country,
            asn: flow.asn,
            asnOrg: flow.asnOrg,
          )
        : flow;

    final strokeWidth = computeTrafficStrokeWidth(
      effectiveFlow,
      estimatedBytes: estimatedBytes,
    );
    final particleCount = computeTrafficParticleCount(
      effectiveFlow,
      estimatedBytes: estimatedBytes,
    );
    final speedFactor = computeTrafficSpeedFactor(
      effectiveFlow,
      estimatedBytes: estimatedBytes,
    );

    if (route.blocked && barrierNode != null) {
      edges.add(
        TrafficEdgeGeometry(
          flow: flow,
          segments: <TrafficBezierSegment>[
            _bezierBetween(srcNode.rightAnchor, barrierNode.leftAnchor),
          ],
          strokeWidth: strokeWidth,
          particleCount: particleCount,
          speedFactor: speedFactor,
          stopsAtBarrier: true,
        ),
      );
      continue;
    }

    final segments = <TrafficBezierSegment>[
      _bezierBetween(srcNode.rightAnchor, edgeNode.leftAnchor),
    ];
    final zoneNode = route.zoneId != null ? zoneById[route.zoneId!] : null;
    final dstNode = destById[route.dstId];

    if (zoneNode != null) {
      segments.add(_bezierBetween(edgeNode.rightAnchor, zoneNode.leftAnchor));
      if (dstNode != null) {
        segments.add(_bezierBetween(zoneNode.rightAnchor, dstNode.leftAnchor));
      }
    } else if (dstNode != null) {
      segments.add(_bezierBetween(edgeNode.rightAnchor, dstNode.leftAnchor));
    }

    edges.add(
      TrafficEdgeGeometry(
        flow: flow,
        segments: List<TrafficBezierSegment>.unmodifiable(segments),
        strokeWidth: strokeWidth,
        particleCount: particleCount,
        speedFactor: speedFactor,
        stopsAtBarrier: false,
      ),
    );
  }

  return FirewallTrafficLayout(
    canvasSize: canvasSize,
    columnHeaders: Map<TrafficColumnKind, Rect>.unmodifiable(columnHeaders),
    nodes: List<TrafficPositionedNode>.unmodifiable(positioned),
    edges: List<TrafficEdgeGeometry>.unmodifiable(edges),
    barrierNode: barrierNode,
  );
}

/// Verifica se um fluxo está associado a um nó posicionado no canvas,
/// cobrindo nós sintéticos `internet:<CC>`, zonas, borda (`edge`) e barreira.
bool doesFlowMatchTrafficNode(
  FirewallTrafficFlow flow,
  TrafficPositionedNode node,
) {
  if (node.isBarrier) return flow.isBlocked;
  if (node.kind == 'edge') return !flow.isBlocked;
  if (node.kind == 'zone') {
    final z = node.id.replaceFirst('zone:', '').toLowerCase();
    return flow.srcZone?.toLowerCase() == z || flow.dstZone?.toLowerCase() == z;
  }
  if (node.id.startsWith('internet:')) {
    final cc = node.id.substring('internet:'.length).toUpperCase();
    return (flow.srcNodeId == 'internet' || flow.dstNodeId == 'internet') &&
        flow.country?.toUpperCase() == cc;
  }
  if (node.column == TrafficColumnKind.sources) {
    return flow.srcNodeId == node.id ||
        (node.ip != null && node.ip!.isNotEmpty && flow.srcIp == node.ip);
  }
  if (node.column == TrafficColumnKind.destinations) {
    return flow.dstNodeId == node.id ||
        (node.ip != null && node.ip!.isNotEmpty && flow.dstIp == node.ip);
  }
  return flow.srcNodeId == node.id || flow.dstNodeId == node.id;
}

TrafficBezierSegment _bezierBetween(Offset start, Offset end) {
  final dx = (end.dx - start.dx) * 0.45;
  return TrafficBezierSegment(
    p0: start,
    p1: Offset(start.dx + dx, start.dy),
    p2: Offset(end.dx - dx, end.dy),
    p3: end,
  );
}

String _resolveSourceColumnId(
  FirewallTrafficFlow flow,
  Map<String, FirewallTrafficNode> nodeMap,
) {
  if (flow.srcNodeId == 'internet' && flow.country != null) {
    return 'internet:${flow.country}';
  }
  if (flow.srcNodeId.isNotEmpty && nodeMap.containsKey(flow.srcNodeId)) {
    return flow.srcNodeId;
  }
  if (flow.srcNodeId.isNotEmpty) return flow.srcNodeId;
  return 'host:${flow.srcIp}';
}

String _resolveSourceLabel(
  FirewallTrafficFlow flow,
  FirewallTrafficNode? known,
) {
  if (known != null) return known.label;
  if (flow.srcNodeId == 'internet') {
    if (flow.country != null && flow.country!.isNotEmpty) {
      return flow.asn != null
          ? 'Internet · ${flow.country} (AS${flow.asn})'
          : 'Internet · ${flow.country}';
    }
    return 'Internet';
  }
  return flow.srcIp;
}

String _resolveDestColumnId(
  FirewallTrafficFlow flow,
  Map<String, FirewallTrafficNode> nodeMap,
) {
  if (flow.dstNodeId.isNotEmpty &&
      flow.dstNodeId != 'edge' &&
      !flow.dstNodeId.startsWith('edge:')) {
    return flow.dstNodeId;
  }
  return 'host:${flow.dstIp}';
}

String _resolveDestLabel(FirewallTrafficFlow flow, FirewallTrafficNode? known) {
  if (known != null) return known.label;
  if (flow.dstNodeId == 'internet') return 'Internet (${flow.dstIp})';
  return flow.dstIp;
}

class _NodeBucket {
  const _NodeBucket({
    required this.id,
    required this.label,
    required this.kind,
    this.subtitle,
    this.zoneRole,
    this.ip,
    this.deviceId,
    this.inBps = 0,
    this.outBps = 0,
    this.blockedPps = 0,
    this.threatCount = 0,
    this.sourceNode,
  });

  final String id;
  final String label;
  final String kind;
  final String? subtitle;
  final String? zoneRole;
  final String? ip;
  final int? deviceId;
  final double inBps;
  final double outBps;
  final double blockedPps;
  final int threatCount;
  final FirewallTrafficNode? sourceNode;
}

class _FlowRouteIds {
  const _FlowRouteIds({
    required this.srcId,
    required this.zoneId,
    required this.dstId,
    required this.blocked,
  });

  final String srcId;
  final String? zoneId;
  final String dstId;
  final bool blocked;
}
