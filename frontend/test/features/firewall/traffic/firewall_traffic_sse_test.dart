import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_page.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _SpyApiClient extends ApiClient {
  _SpyApiClient()
    : super(
        baseUrlProvider: () => 'http://127.0.0.1',
        tokenProvider: () => 'test-token',
        onUnauthorized: () {},
      );

  final List<String> getPaths = <String>[];

  @override
  Future<T> get<T>(
    String path, {
    Map<String, dynamic>? queryParameters,
    Options? options,
    Duration? timeout,
    CancelToken? cancelToken,
  }) async {
    getPaths.add(path);
    throw StateError(
      'Nenhuma requisição HTTP deveria ocorrer no modo Ao vivo (chamado: $path)',
    );
  }
}

class _SpySseService extends SseService {
  _SpySseService() : super(usesTicket: false);

  final List<String> acquiredInterests = <String>[];
  final List<String> releasedInterests = <String>[];

  @override
  RealtimeState build() =>
      const RealtimeState(connectionState: SseConnectionState.connected);

  @override
  VoidCallback acquireInterest(String interest) {
    acquiredInterests.add(interest);
    return () => releasedInterests.add(interest);
  }
}

class _AdminAuthNotifier extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 'test-token',
    user: AuthUser(
      id: 1,
      fullName: 'Admin',
      email: 'admin@local',
      role: UserRole.admin,
    ),
  );
}

class _FixedTargetsNotifier extends FirewallTargetsNotifier {
  @override
  FirewallTargetsState build() => const FirewallTargetsState(
    loaded: true,
    selectedTargetId: 12,
    lastSingleTargetId: 12,
    targets: <FirewallTargetSummary>[
      FirewallTargetSummary(
        id: 12,
        name: 'gw-matriz',
        targetKind: FirewallTargetKind.mikrotikDevice,
        driverKind: FirewallDriverKind.mikrotikRouterOs,
        status: FirewallTargetStatus.synced,
        agentPermission: FirewallAgentPermission.write,
        canApply: true,
      ),
    ],
  );
}

void main() {
  testWidgets(
    'AGENTS.md §9: FirewallTrafficPage adquire firewall_traffic, atualiza via snapshot/frame SSE sem chamadas HTTP e libera no dispose',
    (tester) async {
      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final spyApi = _SpyApiClient();
      final spySse = _SpySseService();
      late WidgetRef capturedRef;

      await tester.pumpWidget(
        ProviderScope(
          overrides: [
            apiClientProvider.overrideWithValue(spyApi),
            sseServiceProvider.overrideWith(() => spySse),
            authProvider.overrideWith(_AdminAuthNotifier.new),
            firewallTargetsProvider.overrideWith(_FixedTargetsNotifier.new),
          ],
          child: MaterialApp(
            theme: AppTheme.dark(),
            home: Scaffold(
              body: SingleChildScrollView(
                child: Consumer(
                  builder: (context, ref, _) {
                    capturedRef = ref;
                    return const FirewallTrafficPage();
                  },
                ),
              ),
            ),
          ),
        ),
      );

      await tester.pump();

      // 1. Interesse SSE adquirido no initState e zero chamadas HTTP.
      expect(spySse.acquiredInterests, <String>['firewall_traffic']);
      expect(spySse.releasedInterests, isEmpty);
      expect(spyApi.getPaths, isEmpty);
      expect(
        find.textContaining('Aguardando primeiro snapshot SSE'),
        findsOneWidget,
      );

      // 2. Chegada de firewall:traffic_snapshot atualiza UI sem HTTP.
      capturedRef.read(firewallTrafficProvider.notifier).applyTrafficSnapshot(
        <String, dynamic>{
          'targetId': 12,
          'targetName': 'gw-matriz',
          'driverKind': 'mikrotik_routeros',
          'collectedAt': '2026-12-30T21:00:00Z',
          'sampleIntervalMs': 5000,
          'windowMs': 10000,
          'capabilities': <String, dynamic>{
            'conntrackAccounting': true,
            'ruleCounters': true,
            'syslogDrops': true,
            'trafficFlow': true,
            'geoip': true,
          },
          'totals': <String, dynamic>{
            'allowedBps': 18450200,
            'allowedPps': 1920,
            'blockedPps': 42,
            'activeConns': 318,
            'conntrackUsagePct': 1.94,
            'estimatedBytes': false,
          },
          'nodes': <Map<String, dynamic>>[
            <String, dynamic>{
              'id': 'internet',
              'label': 'Internet',
              'kind': 'internet',
              'inBps': 15200000,
              'blockedPps': 42,
            },
            <String, dynamic>{
              'id': 'edge:12',
              'label': 'gw-matriz',
              'kind': 'edge',
              'inBps': 18450200,
              'blockedPps': 42,
            },
            <String, dynamic>{
              'id': 'zone:lan',
              'label': 'LAN',
              'kind': 'zone',
              'zoneId': 'lan',
              'zoneRole': 'lan',
              'inBps': 14800000,
            },
          ],
          'flows': <Map<String, dynamic>>[
            <String, dynamic>{
              'id': 'f:nat1',
              'srcNodeId': 'internet',
              'dstNodeId': 'host:192.168.10.20',
              'srcZone': 'wan',
              'dstZone': 'lan',
              'srcIp': '203.0.113.50',
              'dstIp': '198.51.100.10',
              'dstPort': 8443,
              'proto': 'tcp',
              'verdict': 'nat',
              'natTarget': '192.168.10.20:443',
              'bps': 1850000,
              'pps': 210,
              'conns': 3,
              'country': 'BR',
              'asn': 26599,
              'asnOrg': 'Vivo S.A.',
            },
          ],
          'overflow': <String, dynamic>{
            'otherFlowsCount': 142,
            'otherAllowedBps': 610200,
            'otherBlockedPps': 4,
          },
          'series': <Map<String, dynamic>>[
            <String, dynamic>{
              'ts': '2026-12-30T21:00:00Z',
              'allowedBps': 18450200,
              'blockedPps': 42,
              'activeConns': 318,
            },
          ],
        },
      );
      await tester.pump();

      expect(find.textContaining('MikroTik Traffic Flow · 5s'), findsOneWidget);
      expect(find.textContaining('+142 outros fluxos'), findsOneWidget);
      expect(spyApi.getPaths, isEmpty);

      // 3. Chegada de firewall:traffic_frame efêmero atualiza sem chamar HTTP.
      capturedRef.read(firewallTrafficProvider.notifier).applyTrafficFrame(
        <String, dynamic>{
          'targetId': 12,
          'seq': 2,
          'sampleIntervalMs': 5000,
          'windowMs': 10000,
          'totals': <String, dynamic>{
            'allowedBps': 24000000,
            'allowedPps': 2400,
            'blockedPps': 55,
            'activeConns': 340,
            'conntrackUsagePct': 2.1,
            'estimatedBytes': false,
          },
          'flows': <Map<String, dynamic>>[
            <String, dynamic>{
              'id': 'f:nat1',
              'srcNodeId': 'internet',
              'dstNodeId': 'host:192.168.10.20',
              'srcZone': 'wan',
              'dstZone': 'lan',
              'srcIp': '203.0.113.50',
              'dstIp': '198.51.100.10',
              'dstPort': 8443,
              'proto': 'tcp',
              'verdict': 'nat',
              'natTarget': '192.168.10.20:443',
              'bps': 2400000,
              'pps': 260,
              'conns': 5,
              'country': 'BR',
              'asn': 26599,
              'asnOrg': 'Vivo S.A.',
            },
          ],
          'overflow': <String, dynamic>{
            'otherFlowsCount': 150,
            'otherAllowedBps': 700000,
            'otherBlockedPps': 5,
          },
          'point': <String, dynamic>{
            'ts': '2026-12-30T21:00:05Z',
            'allowedBps': 24000000,
            'blockedPps': 55,
            'activeConns': 340,
          },
        },
      );
      await tester.pump();

      expect(find.textContaining('+150 outros fluxos'), findsOneWidget);
      expect(spyApi.getPaths, isEmpty);

      // 4. Ao desmontar a página, libera interesse sem chamar ref.read em dispose.
      await tester.pumpWidget(const SizedBox.shrink());
      await tester.pump();
      expect(spySse.releasedInterests, <String>['firewall_traffic']);
      expect(spyApi.getPaths, isEmpty);
    },
  );
}
