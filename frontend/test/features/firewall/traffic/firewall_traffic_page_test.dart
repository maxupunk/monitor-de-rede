import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_canvas.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_layout.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_page.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_table.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _StubSseService extends SseService {
  _StubSseService() : super(usesTicket: false);

  @override
  RealtimeState build() =>
      const RealtimeState(connectionState: SseConnectionState.connected);

  @override
  VoidCallback acquireInterest(String interest) => () {};
}

class _RoleAuthNotifier extends AuthNotifier {
  _RoleAuthNotifier(this._role);

  final UserRole _role;

  @override
  AuthState build() => AuthState(
    token: 'test-token',
    user: AuthUser(
      id: 1,
      fullName: 'Tester',
      email: 'tester@local',
      role: _role,
    ),
  );
}

class _StubTargetsNotifier extends FirewallTargetsNotifier {
  @override
  FirewallTargetsState build() => const FirewallTargetsState(
    loaded: true,
    selectedTargetId: 7,
    lastSingleTargetId: 7,
    targets: <FirewallTargetSummary>[
      FirewallTargetSummary(
        id: 7,
        name: 'app-prod-01',
        targetKind: FirewallTargetKind.linuxAgent,
        driverKind: FirewallDriverKind.debianNftables,
        status: FirewallTargetStatus.synced,
        agentPermission: FirewallAgentPermission.write,
        canApply: true,
      ),
    ],
  );
}

class _StubTrafficNotifier extends FirewallTrafficNotifier {
  _StubTrafficNotifier(this._initial);

  final FirewallTrafficSnapshot _initial;
  final List<String> fetchedEndpoints = <String>[];

  @override
  FirewallTrafficState build() => FirewallTrafficState(
    byTarget: <int, FirewallTrafficTargetState>{
      _initial.targetId: FirewallTrafficTargetState(snapshot: _initial),
    },
  );

  @override
  Future<void> fetchConnections(
    int targetId, {
    int page = 1,
    int limit = 50,
    String? zone,
    String? verdict,
    String? ip,
    int? port,
  }) async {
    fetchedEndpoints.add('connections');
    final next = Map<int, FirewallTrafficTargetState>.of(state.byTarget);
    next[targetId] = state
        .forTarget(targetId)
        .copyWith(
          loadingConnections: false,
          connectionsPage: FirewallConnectionsPage(
            items: _initial.flows,
            page: page,
            limit: limit,
            total: _initial.flows.length,
          ),
        );
    state = state.copyWith(byTarget: next);
  }

  @override
  Future<void> fetchTop(int targetId, {String by = 'talkers'}) async {
    fetchedEndpoints.add('top:$by');
    final next = Map<int, FirewallTrafficTargetState>.of(state.byTarget);
    next[targetId] = state
        .forTarget(targetId)
        .copyWith(
          loadingTop: false,
          topBy: by,
          topEntries: const <FirewallTrafficTopEntry>[
            FirewallTrafficTopEntry(
              key: '203.0.113.50',
              label: '203.0.113.50',
              bps: 1850000,
              conns: 14,
              country: 'BR',
              asn: 13335,
              asnOrg: 'Cloudflare, Inc.',
            ),
          ],
        );
    state = state.copyWith(byTarget: next);
  }
}

FirewallTrafficSnapshot _buildSnapshot({bool geoip = true}) {
  return FirewallTrafficSnapshot(
    targetId: 7,
    targetName: 'app-prod-01',
    driverKind: FirewallDriverKind.debianNftables,
    collectedAt: '2026-12-30T21:00:00Z',
    sampleIntervalMs: 2000,
    windowMs: 10000,
    capabilities: FirewallTrafficCapabilities(
      conntrackAccounting: true,
      ruleCounters: true,
      syslogDrops: true,
      geoip: geoip,
    ),
    totals: const FirewallTrafficTotals(
      allowedBps: 18450200,
      allowedPps: 1920,
      blockedPps: 42,
      activeConns: 318,
      conntrackUsagePct: 12.4,
    ),
    nodes: const <FirewallTrafficNode>[
      FirewallTrafficNode(
        id: 'internet',
        label: 'Internet',
        kind: 'internet',
        inBps: 15000000,
        blockedPps: 42,
      ),
      FirewallTrafficNode(
        id: 'edge:7',
        label: 'app-prod-01',
        kind: 'edge',
        inBps: 18450200,
        blockedPps: 42,
      ),
      FirewallTrafficNode(
        id: 'zone:dmz',
        label: 'DMZ',
        kind: 'zone',
        zoneId: 'dmz',
        zoneRole: 'dmz',
        inBps: 15000000,
      ),
    ],
    flows: const <FirewallTrafficFlow>[
      FirewallTrafficFlow(
        id: 'flow-nat',
        srcNodeId: 'internet',
        dstNodeId: 'host:10.0.2.10',
        srcZone: 'wan',
        dstZone: 'dmz',
        srcIp: '203.0.113.50',
        dstIp: '198.51.100.10',
        dstPort: 443,
        proto: 'tcp',
        verdict: 'nat',
        natTarget: '10.0.2.10:8443',
        ruleId: 'r-https',
        bps: 14200000,
        pps: 1200,
        conns: 18,
        country: 'US',
        asn: 13335,
        asnOrg: 'Cloudflare, Inc.',
      ),
      FirewallTrafficFlow(
        id: 'flow-drop',
        srcNodeId: 'internet',
        dstNodeId: 'edge:7',
        srcZone: 'wan',
        dstZone: 'wan',
        srcIp: '185.220.101.4',
        dstIp: '198.51.100.10',
        dstPort: 22,
        proto: 'tcp',
        verdict: 'drop',
        ruleId: 'r-ssh-drop',
        bps: 0,
        pps: 42,
        blockedHits: 95,
        country: 'DE',
        asn: 205100,
        asnOrg: 'Example Exit Org',
      ),
    ],
    overflow: const FirewallTrafficOverflow(
      otherFlowsCount: 142,
      otherAllowedBps: 610200,
      otherBlockedPps: 4,
    ),
    series: const <FirewallTrafficPoint>[
      FirewallTrafficPoint(
        ts: '2026-12-30T20:59:58Z',
        allowedBps: 17000000,
        blockedPps: 38,
        activeConns: 300,
      ),
      FirewallTrafficPoint(
        ts: '2026-12-30T21:00:00Z',
        allowedBps: 18450200,
        blockedPps: 42,
        activeConns: 318,
      ),
    ],
  );
}

Widget _wrapPage({
  required _StubTrafficNotifier trafficNotifier,
  UserRole role = UserRole.admin,
  bool disableAnimations = false,
}) {
  return ProviderScope(
    overrides: [
      sseServiceProvider.overrideWith(_StubSseService.new),
      authProvider.overrideWith(() => _RoleAuthNotifier(role)),
      firewallTargetsProvider.overrideWith(_StubTargetsNotifier.new),
      firewallTrafficProvider.overrideWith(() => trafficNotifier),
    ],
    child: MaterialApp(
      theme: AppTheme.dark(),
      builder: (context, child) => MediaQuery(
        data: MediaQuery.of(
          context,
        ).copyWith(disableAnimations: disableAnimations),
        child: child!,
      ),
      home: const Scaffold(
        body: SingleChildScrollView(child: FirewallTrafficPage()),
      ),
    ),
  );
}

void main() {
  testWidgets(
    'Mobile (<600 px) abre em Tabela por padrão e alterna para Mapa ao tocar no botão',
    (tester) async {
      tester.view.physicalSize = const Size(390, 844);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final traffic = _StubTrafficNotifier(_buildSnapshot(geoip: true));
      await tester.pumpWidget(_wrapPage(trafficNotifier: traffic));
      await tester.pump();

      expect(find.byType(FirewallTrafficTable), findsOneWidget);
      expect(find.byType(FirewallTrafficCanvas), findsNothing);
      expect(find.text('IP Geolocation by DB-IP (CC BY 4.0)'), findsOneWidget);

      // Alterna para Mapa.
      await tester.tap(find.text('Mapa'));
      await tester.pump();
      expect(find.byType(FirewallTrafficCanvas), findsOneWidget);
      expect(find.byType(FirewallTrafficTable), findsNothing);
    },
  );

  testWidgets(
    'Desktop respeita MediaQuery.disableAnimationsOf, renderiza 2 MetricLineChart separados e omite atribuição DB-IP quando geoip=false',
    (tester) async {
      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final traffic = _StubTrafficNotifier(_buildSnapshot(geoip: false));
      await tester.pumpWidget(
        _wrapPage(trafficNotifier: traffic, disableAnimations: true),
      );
      await tester.pump();

      // Desktop abre em Mapa por padrão.
      final canvasFinder = find.byType(FirewallTrafficCanvas);
      expect(canvasFinder, findsOneWidget);
      final canvasState = tester.state<FirewallTrafficCanvasState>(
        canvasFinder,
      );
      expect(canvasState.isParticleAnimationRunning, isFalse);
      expect(find.text('Movimento reduzido ativo'), findsOneWidget);

      // Dois MetricLineChart separados (bps e pps).
      expect(find.byType(MetricLineChart), findsNWidgets(2));
      expect(
        find.byKey(const ValueKey<String>('firewall-chart-allowed-bps')),
        findsOneWidget,
      );
      expect(
        find.byKey(const ValueKey<String>('firewall-chart-blocked-pps')),
        findsOneWidget,
      );

      // GeoIP desligado => sem atribuição DB-IP.
      expect(find.text('IP Geolocation by DB-IP (CC BY 4.0)'), findsNothing);
    },
  );

  testWidgets(
    'Pausa retém frames SSE, detalhe exibe natTarget/asnOrg, overflow dispara consulta sob demanda',
    (tester) async {
      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final traffic = _StubTrafficNotifier(_buildSnapshot(geoip: true));
      await tester.pumpWidget(_wrapPage(trafficNotifier: traffic));
      await tester.pump();

      // Pausa e recebe frame SSE retido.
      await tester.tap(
        find.byKey(const ValueKey<String>('firewall-traffic-pause-btn')),
      );
      await tester.pump();
      traffic.applyTrafficFrame(<String, dynamic>{
        'targetId': 7,
        'seq': 9,
        'sampleIntervalMs': 2000,
        'windowMs': 10000,
        'totals': <String, dynamic>{
          'allowedBps': 20000000,
          'allowedPps': 2000,
          'blockedPps': 50,
          'activeConns': 330,
        },
        'flows': const <Map<String, dynamic>>[],
      });
      await tester.pump();
      expect(find.textContaining('Retomar (1 retidas)'), findsOneWidget);

      // Retoma.
      await tester.tap(
        find.byKey(const ValueKey<String>('firewall-traffic-pause-btn')),
      );
      await tester.pump();
      expect(find.text('Pausar'), findsOneWidget);

      // Restaura snapshot completo para testar tabela + painel lateral de detalhe.
      traffic.applyTrafficSnapshot(<String, dynamic>{
        'targetId': 7,
        'targetName': 'app-prod-01',
        'driverKind': 'debian_nftables',
        'capabilities': <String, dynamic>{'geoip': true, 'syslogDrops': true},
        'totals': <String, dynamic>{
          'allowedBps': 18450200,
          'allowedPps': 1920,
          'blockedPps': 42,
          'activeConns': 318,
        },
        'flows': <Map<String, dynamic>>[
          <String, dynamic>{
            'id': 'flow-nat',
            'srcNodeId': 'internet',
            'dstNodeId': 'host:10.0.2.10',
            'srcZone': 'wan',
            'dstZone': 'dmz',
            'srcIp': '203.0.113.50',
            'dstIp': '198.51.100.10',
            'dstPort': 443,
            'proto': 'tcp',
            'verdict': 'nat',
            'natTarget': '10.0.2.10:8443',
            'bps': 14200000,
            'pps': 1200,
            'conns': 18,
            'country': 'US',
            'asn': 13335,
            'asnOrg': 'Cloudflare, Inc.',
          },
        ],
        'overflow': <String, dynamic>{
          'otherFlowsCount': 142,
          'otherAllowedBps': 610200,
          'otherBlockedPps': 4,
        },
      });
      await tester.pump();

      // Troca para Tabela e clica no fluxo NAT para abrir detalhe com natTarget e asnOrg.
      await tester.tap(find.text('Tabela'));
      await tester.pump();
      await tester.tap(find.text('203.0.113.50'));
      await tester.pump();

      expect(find.text('Detalhe do fluxo'), findsOneWidget);
      expect(find.textContaining('10.0.2.10:8443'), findsWidgets);
      expect(find.textContaining('Cloudflare, Inc.'), findsWidgets);

      // Botão de overflow dispara consulta sob demanda.
      await tester.ensureVisible(find.text('Ver conexões completas'));
      await tester.tap(find.text('Ver conexões completas'));
      await tester.pumpAndSettle();
      expect(traffic.fetchedEndpoints, contains('connections'));
    },
  );

  testWidgets(
    'FT-01: hit-test no FirewallTrafficCanvas funciona após 2x zoom (+) sem dupla transformação',
    (tester) async {
      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final snap = _buildSnapshot(geoip: true);
      TrafficPositionedNode? tappedNode;

      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.light(),
          home: Scaffold(
            body: Padding(
              padding: const EdgeInsets.all(16),
              child: FirewallTrafficCanvas(
                snapshot: snap,
                visibleFlows: snap.flows,
                manualReduceMotion: true,
                onSelectNode: (n) => tappedNode = n,
              ),
            ),
          ),
        ),
      );
      await tester.pump();

      // 2x zoom (+) (scale = 1.44): DMZ fica longe do pivô (x=826 -> ~915), dentro da viewport.
      final zoomInBtn = find.byTooltip('Aproximar zoom (+)');
      await tester.tap(zoomInBtn);
      await tester.pump();
      await tester.tap(zoomInBtn);
      await tester.pump();

      final dmzSemantics = find.byWidgetPredicate(
        (w) => w is Semantics && (w.properties.label?.contains('DMZ') ?? false),
      );
      expect(dmzSemantics, findsOneWidget);
      await tester.tap(dmzSemantics, warnIfMissed: false);
      await tester.pump();

      expect(tappedNode?.id, 'zone:dmz');
    },
  );
}
