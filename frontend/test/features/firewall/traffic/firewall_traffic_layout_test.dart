import 'dart:ui';

import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_filter.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_layout.dart';

FirewallTrafficSnapshot _sampleSnapshot({bool estimatedBytes = false}) {
  return FirewallTrafficSnapshot(
    targetId: 12,
    targetName: 'gw-matriz-mikrotik',
    driverKind: FirewallDriverKind.mikrotikRouterOs,
    sampleIntervalMs: 5000,
    windowMs: 10000,
    capabilities: const FirewallTrafficCapabilities(
      conntrackAccounting: true,
      ruleCounters: true,
      syslogDrops: true,
      geoip: true,
    ),
    totals: FirewallTrafficTotals(
      allowedBps: 18450200,
      allowedPps: 1920,
      blockedPps: 42,
      activeConns: 318,
      conntrackUsagePct: 1.94,
      estimatedBytes: estimatedBytes,
    ),
    nodes: const <FirewallTrafficNode>[
      FirewallTrafficNode(
        id: 'internet',
        label: 'Internet',
        kind: 'internet',
        inBps: 15200000,
        outBps: 3250200,
        blockedPps: 42,
      ),
      FirewallTrafficNode(
        id: 'edge:12',
        label: 'gw-matriz-mikrotik',
        kind: 'edge',
        inBps: 18450200,
        outBps: 18450200,
        blockedPps: 42,
      ),
      FirewallTrafficNode(
        id: 'zone:lan',
        label: 'LAN',
        kind: 'zone',
        zoneId: 'lan',
        zoneRole: 'lan',
        inBps: 14800000,
        outBps: 3100000,
      ),
      FirewallTrafficNode(
        id: 'host:192.168.10.20',
        label: 'NAS-Synology',
        kind: 'host',
        zoneId: 'lan',
        ip: '192.168.10.20',
        deviceId: 47,
        inBps: 9200000,
      ),
    ],
    flows: const <FirewallTrafficFlow>[
      FirewallTrafficFlow(
        id: 'f:nat',
        srcNodeId: 'internet',
        dstNodeId: 'host:192.168.10.20',
        srcZone: 'wan',
        dstZone: 'lan',
        srcIp: '203.0.113.50',
        dstIp: '198.51.100.10',
        dstPort: 8443,
        proto: 'tcp',
        verdict: 'nat',
        natTarget: '192.168.10.20:443',
        ruleId: 'r-nat-1',
        bps: 1850000,
        pps: 210,
        conns: 3,
        country: 'BR',
        asn: 26599,
        asnOrg: 'Vivo S.A.',
      ),
      FirewallTrafficFlow(
        id: 'f:drop',
        srcNodeId: 'internet',
        dstNodeId: 'edge:12',
        srcZone: 'wan',
        dstZone: 'wan',
        srcIp: '185.220.101.4',
        dstIp: '198.51.100.10',
        dstPort: 8291,
        proto: 'tcp',
        verdict: 'drop',
        ruleId: 'r-drop-winbox',
        bps: 0,
        pps: 18,
        blockedHits: 36,
        country: 'DE',
        asn: 205100,
        asnOrg: 'Tor Exit Node',
      ),
    ],
  );
}

void main() {
  group('FirewallTrafficLayout (4 colunas e barreira de bloqueio)', () {
    test(
      'posiciona 4 colunas da esquerda para a direita e barreira na borda',
      () {
        final snap = _sampleSnapshot();
        final layout = buildFirewallTrafficLayout(
          snapshot: snap,
          visibleFlows: snap.flows,
          viewportSize: const Size(1000, 480),
          recentThreats: const <FirewallThreatNotice>[
            FirewallThreatNotice(
              targetId: 12,
              threatKind: 'brute_force',
              severity: 'critical',
              sourceIp: '185.220.101.4',
            ),
          ],
        );

        expect(layout.columnHeaders.length, 4);
        final srcX = layout.columnHeaders[TrafficColumnKind.sources]!.left;
        final edgeX = layout.columnHeaders[TrafficColumnKind.edge]!.left;
        final zoneX = layout.columnHeaders[TrafficColumnKind.zones]!.left;
        final dstX = layout.columnHeaders[TrafficColumnKind.destinations]!.left;
        expect(srcX, lessThan(edgeX));
        expect(edgeX, lessThan(zoneX));
        expect(zoneX, lessThan(dstX));

        // Barreira de bloqueio presente na Coluna 2.
        expect(layout.barrierNode, isNotNull);
        expect(layout.barrierNode!.column, TrafficColumnKind.edge);
        expect(layout.barrierNode!.isBarrier, isTrue);

        final natEdge = layout.edges.firstWhere((e) => e.flow.id == 'f:nat');
        final dropEdge = layout.edges.firstWhere((e) => e.flow.id == 'f:drop');

        // Fluxo NAT cruza Origem -> Borda -> Zona -> Destino (3 segmentos).
        expect(natEdge.stopsAtBarrier, isFalse);
        expect(natEdge.segments.length, 3);

        // Fluxo bloqueado para na Barreira da Borda (1 segmento, não cruza).
        expect(dropEdge.stopsAtBarrier, isTrue);
        expect(dropEdge.segments.length, 1);
        expect(dropEdge.segments.first.p3, layout.barrierNode!.leftAnchor);

        // Hit-test encontra a barreira e a aresta bloqueada.
        final hitNode = layout.hitTestNode(layout.barrierNode!.rect.center);
        expect(hitNode?.id, kFirewallBarrierNodeId);
        final midDrop = dropEdge.sampleAt(0.5).$1;
        expect(layout.hitTestEdge(midDrop)?.flow.id, 'f:drop');
      },
    );

    test(
      'espessura usa pps quando estimatedBytes == true e limita partículas <= 6',
      () {
        const highBpsLowPps = FirewallTrafficFlow(
          id: 'a',
          srcNodeId: 'internet',
          dstNodeId: 'host:1',
          srcIp: '1.1.1.1',
          dstIp: '10.0.0.1',
          bps: 500000000,
          pps: 5,
        );
        final wBps = computeTrafficStrokeWidth(
          highBpsLowPps,
          estimatedBytes: false,
        );
        final wEst = computeTrafficStrokeWidth(
          highBpsLowPps,
          estimatedBytes: true,
        );
        expect(wBps, greaterThan(wEst));

        final count = computeTrafficParticleCount(
          highBpsLowPps,
          estimatedBytes: false,
        );
        expect(count, inInclusiveRange(1, kMaxTrafficParticlesPerEdge));

        final snap = _sampleSnapshot();
        final layout = buildFirewallTrafficLayout(
          snapshot: snap,
          visibleFlows: snap.flows,
          viewportSize: const Size(1000, 480),
        );
        final dropEdge = layout.edges.firstWhere((e) => e.flow.id == 'f:drop');
        final particles = computeTrafficParticles(dropEdge, 0.9);
        expect(
          particles.length,
          lessThanOrEqualTo(kMaxTrafficParticlesPerEdge),
        );
        expect(particles.any((p) => p.impactProgress > 0), isTrue);
      },
    );
  });

  group('FirewallTrafficFilter & Sort', () {
    test(
      'filtra por veredito, zona, protocolo, natTarget, asnOrg e nome da regra',
      () {
        final snap = _sampleSnapshot();
        const ruleset = CanonicalRuleset(
          rules: <FirewallRule>[
            FirewallRule(
              id: 'r-drop-winbox',
              name: 'Bloquear Winbox externo',
              action: 'drop',
            ),
          ],
        );

        expect(
          filterTrafficFlows(
            snap.flows,
            const FirewallTrafficFilter(verdict: 'blocked'),
          ).map((f) => f.id),
          <String>['f:drop'],
        );
        expect(
          filterTrafficFlows(
            snap.flows,
            const FirewallTrafficFilter(query: '192.168.10.20:443'),
          ).map((f) => f.id),
          <String>['f:nat'],
        );
        expect(
          filterTrafficFlows(
            snap.flows,
            const FirewallTrafficFilter(query: 'Tor Exit'),
          ).map((f) => f.id),
          <String>['f:drop'],
        );
        expect(
          filterTrafficFlows(
            snap.flows,
            const FirewallTrafficFilter(query: 'Winbox externo'),
            ruleset: ruleset,
          ).map((f) => f.id),
          <String>['f:drop'],
        );

        final blockedFirst = sortTrafficFlows(
          snap.flows,
          FirewallTrafficSort.blockedFirst,
        );
        expect(blockedFirst.first.id, 'f:drop');
      },
    );

    test(
      'resolve IP alvo de bloqueio rápido corretamente para ingress, wan->wan drop e egress',
      () {
        const ingressFlow = FirewallTrafficFlow(
          id: 'in-1',
          srcNodeId: 'internet',
          dstNodeId: 'host:192.168.10.20',
          srcZone: 'wan',
          dstZone: 'lan',
          srcIp: '185.220.101.4',
          dstIp: '192.168.10.20',
        );
        const wanEdgeDrop = FirewallTrafficFlow(
          id: 'in-drop-wan',
          srcNodeId: 'internet',
          dstNodeId: 'edge:12',
          srcZone: 'wan',
          dstZone: 'wan',
          srcIp: '185.220.101.4',
          dstIp: '198.51.100.10',
          verdict: 'drop',
        );
        const egressByZone = FirewallTrafficFlow(
          id: 'out-1',
          srcNodeId: 'host:192.168.10.20',
          dstNodeId: 'host:1.1.1.1',
          srcZone: 'lan',
          dstZone: 'wan',
          srcIp: '192.168.10.20',
          dstIp: '1.1.1.1',
        );
        const egressByNode = FirewallTrafficFlow(
          id: 'out-2',
          srcNodeId: 'host:192.168.10.20',
          dstNodeId: 'internet',
          srcIp: '192.168.10.20',
          dstIp: '198.51.100.77',
        );

        expect(isTrafficFlowEgress(ingressFlow), isFalse);
        expect(quickBlockTargetIpForFlow(ingressFlow), '185.220.101.4');

        expect(isTrafficFlowEgress(wanEdgeDrop), isFalse);
        expect(quickBlockTargetIpForFlow(wanEdgeDrop), '185.220.101.4');

        expect(isTrafficFlowEgress(egressByZone), isTrue);
        expect(quickBlockTargetIpForFlow(egressByZone), '1.1.1.1');

        expect(isTrafficFlowEgress(egressByNode), isTrue);
        expect(quickBlockTargetIpForFlow(egressByNode), '198.51.100.77');
      },
    );
  });
}
