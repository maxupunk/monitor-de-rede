import 'dart:async';

import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/core/providers/alerts_provider.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_alerts_page.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_history_page.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_objects_page.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_rules_page.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_canvas.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_page.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_painter.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_basic_wizards.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_reputation_feeds_card.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _AdminAuthNotifier extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 'tok',
    user: AuthUser(
      id: 1,
      fullName: 'Admin',
      email: 'admin@local',
      role: UserRole.admin,
    ),
  );
}

class _StubSseService extends SseService {
  _StubSseService() : super(usesTicket: false);

  @override
  RealtimeState build() =>
      const RealtimeState(connectionState: SseConnectionState.connected);

  @override
  VoidCallback acquireInterest(String interest) => () {};
}

class _StaticTargetsNotifier extends FirewallTargetsNotifier {
  _StaticTargetsNotifier(this._initial);

  final FirewallTargetsState _initial;

  @override
  FirewallTargetsState build() => _initial;

  @override
  Future<void> fetchTargets({int? preferredTargetId}) async {}
}

class _StaticRulesetNotifier extends FirewallRulesetNotifier {
  _StaticRulesetNotifier(this._initial);

  final FirewallRulesetState _initial;

  @override
  FirewallRulesetState build() => _initial;

  @override
  Future<void> fetchRevisions(int targetId) async {}

  @override
  Future<void> fetchPresets() async {}
}

class _StaticTrafficNotifier extends FirewallTrafficNotifier {
  _StaticTrafficNotifier(this._initial);

  final FirewallTrafficState _initial;

  @override
  FirewallTrafficState build() => _initial;

  @override
  Future<void> fetchRuleHits(int targetId, {int days = 14}) async {}

  @override
  Future<void> fetchHistory(
    int targetId, {
    required String from,
    required String to,
    required String granularity,
  }) async {}

  @override
  Future<void> fetchTop(int targetId, {String by = 'talkers'}) async {}
}

class _StaticAlertsNotifier extends AlertsNotifier {
  _StaticAlertsNotifier(this._initial);

  final AlertsState _initial;

  @override
  AlertsState build() => _initial;

  @override
  Future<void> fetchActiveAlerts() async {}
}

class _StaticThreatsNotifier extends FirewallThreatsNotifier {
  _StaticThreatsNotifier(this._initial);

  final FirewallThreatsState _initial;

  @override
  FirewallThreatsState build() => _initial;

  @override
  Future<void> fetchQuickBlocks(int targetId) async {}

  @override
  Future<void> fetchKnownServices(int targetId) async {}

  @override
  Future<void> fetchSuppressions({int? targetId}) async {}

  @override
  Future<void> fetchReputationFeeds() async {}

  @override
  Future<void> fetchGeoIpStatus() async {}
}

class _ControlledApiClient extends ApiClient {
  _ControlledApiClient()
    : super(
        baseUrlProvider: () => 'http://127.0.0.1',
        tokenProvider: () => 'tok',
        onUnauthorized: () {},
      );

  final List<(String, Map<String, dynamic>?, Completer<dynamic>)> pendingGets =
      <(String, Map<String, dynamic>?, Completer<dynamic>)>[];

  @override
  Future<T> get<T>(
    String path, {
    Map<String, dynamic>? queryParameters,
    Options? options,
    Duration? timeout,
    CancelToken? cancelToken,
  }) {
    final completer = Completer<dynamic>();
    pendingGets.add((path, queryParameters, completer));
    return completer.future.then((v) => v as T);
  }
}

FirewallTrafficSnapshot _buildCanvasSnapshot({required double bps}) {
  return FirewallTrafficSnapshot(
    targetId: 1,
    targetName: 'gw-matriz',
    driverKind: FirewallDriverKind.debianNftables,
    sampleIntervalMs: 2000,
    totals: FirewallTrafficTotals(allowedBps: bps, allowedPps: 50),
    nodes: const <FirewallTrafficNode>[
      FirewallTrafficNode(id: 'internet', label: 'Internet', kind: 'internet'),
      FirewallTrafficNode(id: 'edge:1', label: 'gw-matriz', kind: 'edge'),
      FirewallTrafficNode(
        id: 'zone:lan',
        label: 'LAN',
        kind: 'zone',
        zoneId: 'lan',
        zoneRole: 'lan',
      ),
      FirewallTrafficNode(
        id: 'host:10.0.0.20',
        label: 'srv-01',
        kind: 'host',
        zoneId: 'lan',
        ip: '10.0.0.20',
      ),
    ],
    flows: <FirewallTrafficFlow>[
      FirewallTrafficFlow(
        id: 'f1',
        srcNodeId: 'internet',
        dstNodeId: 'host:10.0.0.20',
        srcZone: 'wan',
        dstZone: 'lan',
        srcIp: '203.0.113.10',
        dstIp: '10.0.0.20',
        dstPort: 443,
        proto: 'tcp',
        verdict: 'allow',
        bps: bps,
        pps: 50,
        conns: 4,
        country: 'BR',
      ),
    ],
  );
}

void main() {
  group('Revisão 2 Frontend Firewall (@rev-flutter)', () {
    testWidgets(
      'FL-01: FirewallTrafficCanvas mantém espessura da taxa nova após concluir interpolação (não volta para t=0)',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 800);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

        final theme = AppTheme.light();
        final lowSnap = _buildCanvasSnapshot(bps: 100);
        final highSnap = _buildCanvasSnapshot(bps: 100000000);

        FirewallTrafficPainter currentPainter() {
          final paintWidgets = tester
              .widgetList<CustomPaint>(find.byType(CustomPaint))
              .where((w) => w.painter is FirewallTrafficPainter)
              .toList();
          expect(paintWidgets, hasLength(1));
          return paintWidgets.single.painter! as FirewallTrafficPainter;
        }

        await tester.pumpWidget(
          MaterialApp(
            theme: theme,
            home: Scaffold(
              body: SingleChildScrollView(
                child: FirewallTrafficCanvas(
                  snapshot: lowSnap,
                  visibleFlows: lowSnap.flows,
                ),
              ),
            ),
          ),
        );
        await tester.pump();
        final initialWidth = currentPainter().layout.edges.first.strokeWidth;
        expect(initialWidth, lessThan(7.0));

        // Novo frame SSE eleva a taxa para 100 Mbps e dispara _lerpController.
        await tester.pumpWidget(
          MaterialApp(
            theme: theme,
            home: Scaffold(
              body: SingleChildScrollView(
                child: FirewallTrafficCanvas(
                  snapshot: highSnap,
                  visibleFlows: highSnap.flows,
                ),
              ),
            ),
          ),
        );
        await tester.pump(const Duration(milliseconds: 200));
        final midWidth = currentPainter().layout.edges.first.strokeWidth;
        expect(midWidth, greaterThan(initialWidth));

        // Após terminar a interpolação (400 ms), o painter precisa manter a taxa nova (100 Mbps),
        // nunca voltar para o layout obsoleto capturado em t=0.
        await tester.pump(const Duration(milliseconds: 500));
        final finalWidth = currentPainter().layout.edges.first.strokeWidth;
        expect(
          finalWidth,
          greaterThan(16.2),
          reason:
              'Após o fim de _lerpController, a largura da aresta ($finalWidth) voltou para a taxa antiga (initial=$initialWidth, mid=$midWidth) em vez de fixar 100 Mbps!',
        );
      },
    );

    testWidgets(
      'FL-02: showAllowPortWizardSheet exige IP preenchido quando escopo é personalizado e faz parse de múltiplas entradas',
      (tester) async {
        FirewallRule? created;
        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Scaffold(
              body: Builder(
                builder: (ctx) => FilledButton(
                  onPressed: () async {
                    created = await showAllowPortWizardSheet(
                      context: ctx,
                      zones: const <FirewallZone>[],
                    );
                  },
                  child: const Text('Abrir'),
                ),
              ),
            ),
          ),
        );

        await tester.tap(find.text('Abrir'));
        await tester.pumpAndSettle();

        await tester.tap(find.text('IP / faixa específica'));
        await tester.pumpAndSettle();

        // Com escopo personalizado e campo vazio, o botão de adicionar não pode
        // estar habilitado (senão cria regra aberta para qualquer origem/zona).
        final submitFinder = find.widgetWithText(
          FilledButton,
          'Adicionar ao rascunho',
        );
        final disabledBtn = tester.widget<FilledButton>(submitFinder);
        expect(
          disabledBtn.onPressed,
          isNull,
          reason:
              'Escopo "IP / faixa específica" vazio não pode permitir criar regra aberta para qualquer origem!',
        );

        await tester.enterText(
          find.widgetWithText(TextField, 'IP ou faixa CIDR de origem'),
          '203.0.113.10, 10.8.0.0/24',
        );
        await tester.pumpAndSettle();

        await tester.ensureVisible(submitFinder);
        await tester.pumpAndSettle();
        await tester.tap(submitFinder);
        await tester.pumpAndSettle();

        expect(created, isNotNull);
        expect(
          created!.src.entries.map((e) => e.toJson()).toList(),
          <Map<String, dynamic>>[
            <String, dynamic>{'kind': 'ip', 'ip': '203.0.113.10'},
            <String, dynamic>{'kind': 'cidr', 'cidr': '10.8.0.0/24'},
          ],
        );
      },
    );

    test(
      'FL-03: FirewallTrafficNotifier ignora resposta antiga fora de ordem em fetchHistory e fetchTop',
      () async {
        final api = _ControlledApiClient();
        final container = ProviderContainer(
          overrides: [apiClientProvider.overrideWithValue(api)],
        );
        addTearDown(container.dispose);

        final notifier = container.read(firewallTrafficProvider.notifier);

        // 1) Corrida em fetchHistory: 6h (1m, lento) seguido de 7d (1h, rápido).
        final slowHistory = notifier.fetchHistory(
          1,
          from: '2026-12-30T12:00:00Z',
          to: '2026-12-30T18:00:00Z',
          granularity: '1m',
        );
        final fastHistory = notifier.fetchHistory(
          1,
          from: '2026-12-23T18:00:00Z',
          to: '2026-12-30T18:00:00Z',
          granularity: '1h',
        );

        expect(api.pendingGets, hasLength(2));
        // Completa o mais novo primeiro (1h).
        api.pendingGets[1].$3.complete(<String, dynamic>{
          'targetId': 1,
          'granularity': '1h',
          'points': <Map<String, dynamic>>[
            <String, dynamic>{
              'ts': '2026-12-30T17:00:00Z',
              'allowedBps': 9000,
              'blockedPps': 1,
            },
          ],
        });
        await fastHistory;

        // Depois chega o mais antigo (1m): NÃO pode sobrescrever o 1h!
        api.pendingGets[0].$3.complete(<String, dynamic>{
          'targetId': 1,
          'granularity': '1m',
          'points': <Map<String, dynamic>>[
            <String, dynamic>{
              'ts': '2026-12-30T17:59:00Z',
              'allowedBps': 100,
              'blockedPps': 0,
            },
          ],
        });
        await slowHistory;

        final hist = container
            .read(firewallTrafficProvider)
            .forTarget(1)
            .history;
        expect(
          hist?.granularity,
          '1h',
          reason:
              'Resposta atrasada de 6h (1m) sobrescreveu o histórico de 7d (1h)!',
        );

        // 2) Corrida em fetchTop: talkers (lento) seguido de blocked (rápido).
        final slowTop = notifier.fetchTop(1, by: 'talkers');
        final fastTop = notifier.fetchTop(1, by: 'blocked');

        expect(api.pendingGets, hasLength(4));
        api.pendingGets[3].$3.complete(<String, dynamic>{
          'items': <Map<String, dynamic>>[
            <String, dynamic>{
              'key': '185.220.101.4',
              'label': '185.220.101.4',
              'blockedHits': 99,
            },
          ],
        });
        await fastTop;

        api.pendingGets[2].$3.complete(<String, dynamic>{
          'items': <Map<String, dynamic>>[
            <String, dynamic>{
              'key': '10.0.0.5',
              'label': '10.0.0.5',
              'bps': 5000,
            },
          ],
        });
        await slowTop;

        final tState = container.read(firewallTrafficProvider).forTarget(1);
        expect(
          tState.topBy,
          'blocked',
          reason: 'Resposta atrasada de talkers sobrescreveu topBy=blocked!',
        );
        expect(tState.topEntries.single.key, '185.220.101.4');
      },
    );

    testWidgets(
      'FL-04a: FirewallAlertsPage exibe erro de API (não verde vazio) e filtra supressões pelo alvo selecionado',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

        await tester.pumpWidget(
          ProviderScope(
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(
                () => _StaticTargetsNotifier(
                  const FirewallTargetsState(
                    loaded: true,
                    selectedTargetId: 1,
                    targets: <FirewallTargetSummary>[
                      FirewallTargetSummary(
                        id: 1,
                        name: 'fw-1',
                        targetKind: FirewallTargetKind.openwrtDevice,
                        driverKind: FirewallDriverKind.openwrtFw4,
                        status: FirewallTargetStatus.synced,
                        canApply: true,
                      ),
                    ],
                  ),
                ),
              ),
              alertsProvider.overrideWith(
                () => _StaticAlertsNotifier(
                  const AlertsState(
                    error: 'Falha HTTP 500 ao carregar alertas',
                  ),
                ),
              ),
              firewallThreatsProvider.overrideWith(
                () => _StaticThreatsNotifier(
                  const FirewallThreatsState(
                    suppressions: <FirewallThreatSuppression>[
                      FirewallThreatSuppression(
                        id: 10,
                        targetId: 1,
                        threatKind: 'port_scan',
                        matchValue: '198.51.100.1',
                      ),
                      FirewallThreatSuppression(
                        id: 11,
                        targetId: 2,
                        threatKind: 'brute_force',
                        matchValue: '203.0.113.99',
                      ),
                      FirewallThreatSuppression(
                        id: 12,
                        targetId: null,
                        threatKind: 'flood_ddos',
                        matchValue: '192.0.2.50',
                      ),
                    ],
                  ),
                ),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: const Scaffold(
                body: SingleChildScrollView(child: FirewallAlertsPage()),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(
          find.textContaining('Falha HTTP 500'),
          findsOneWidget,
          reason:
              'Quando GET /api/alerts falha, FirewallAlertsPage não pode esconder o erro mostrando estado vazio verde!',
        );
        expect(find.text('Nenhuma ameaça ativa no Firewall'), findsNothing);

        // Na aba "Serviços conhecidos e exceções", supressão do alvo #2 não pode aparecer com alvo #1 selecionado.
        await tester.tap(find.text('Serviços conhecidos e exceções'));
        await tester.pumpAndSettle();

        expect(find.textContaining('198.51.100.1'), findsOneWidget);
        expect(find.textContaining('192.0.2.50'), findsOneWidget);
        expect(
          find.textContaining('203.0.113.99'),
          findsNothing,
          reason:
              'Supressão vinculada ao alvo #2 não pode vazar quando o alvo #1 está selecionado!',
        );
      },
    );

    testWidgets(
      'FL-04b: FirewallHistoryPage, FirewallObjectsPage e FirewallReputationFeedsCard exibem estado de erro em vez de falso vazio',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

        const targetsState = FirewallTargetsState(
          loaded: true,
          selectedTargetId: 1,
          lastSingleTargetId: 1,
          targets: <FirewallTargetSummary>[
            FirewallTargetSummary(
              id: 1,
              name: 'fw-1',
              targetKind: FirewallTargetKind.openwrtDevice,
              driverKind: FirewallDriverKind.openwrtFw4,
              status: FirewallTargetStatus.synced,
              canApply: true,
            ),
          ],
        );

        // 1) FirewallHistoryPage com erro ao listar revisões.
        await tester.pumpWidget(
          ProviderScope(
            key: UniqueKey(),
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(
                () => _StaticTargetsNotifier(targetsState),
              ),
              firewallRulesetProvider.overrideWith(
                () => _StaticRulesetNotifier(
                  const FirewallRulesetState(
                    byTarget: <int, FirewallTargetRulesetState>{
                      1: FirewallTargetRulesetState(
                        error: 'Erro 500 ao consultar revisões',
                      ),
                    },
                  ),
                ),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: const Scaffold(
                body: SingleChildScrollView(child: FirewallHistoryPage()),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(
          find.textContaining('Erro 500 ao consultar revisões'),
          findsOneWidget,
        );
        expect(
          find.text('Nenhuma revisão registrada neste alvo'),
          findsNothing,
        );

        // 2) FirewallObjectsPage (aba Bloqueios Rápidos) com erro em threatsState.
        await tester.pumpWidget(
          ProviderScope(
            key: UniqueKey(),
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(
                () => _StaticTargetsNotifier(targetsState),
              ),
              firewallRulesetProvider.overrideWith(
                () => _StaticRulesetNotifier(const FirewallRulesetState()),
              ),
              firewallThreatsProvider.overrideWith(
                () => _StaticThreatsNotifier(
                  const FirewallThreatsState(
                    error: 'Erro 500 ao carregar bloqueios rápidos',
                  ),
                ),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: const Scaffold(
                body: SingleChildScrollView(child: FirewallObjectsPage()),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();
        await tester.tap(find.text('Bloqueios Rápidos'));
        await tester.pumpAndSettle();

        expect(
          find.textContaining('Erro 500 ao carregar bloqueios rápidos'),
          findsOneWidget,
        );
        expect(
          find.text('Nenhum bloqueio rápido ativo neste alvo'),
          findsNothing,
        );

        // 3) FirewallReputationFeedsCard com erro ao sincronizar feed.
        await tester.pumpWidget(
          ProviderScope(
            key: UniqueKey(),
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallThreatsProvider.overrideWith(
                () => _StaticThreatsNotifier(
                  const FirewallThreatsState(
                    error: 'Falha ao sincronizar feed Spamhaus',
                  ),
                ),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  child: FirewallReputationFeedsCard(),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(
          find.textContaining('Falha ao sincronizar feed Spamhaus'),
          findsOneWidget,
        );
      },
    );

    testWidgets(
      'FL-05: FirewallTrafficPage exibe atribuição DB-IP CC BY 4.0 no modo Histórico quando dados GeoIP são exibidos sem snapshot live',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

        await tester.pumpWidget(
          ProviderScope(
            overrides: [
              sseServiceProvider.overrideWith(_StubSseService.new),
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(
                () => _StaticTargetsNotifier(
                  const FirewallTargetsState(
                    loaded: true,
                    selectedTargetId: 1,
                    lastSingleTargetId: 1,
                    targets: <FirewallTargetSummary>[
                      FirewallTargetSummary(
                        id: 1,
                        name: 'fw-1',
                        targetKind: FirewallTargetKind.openwrtDevice,
                        driverKind: FirewallDriverKind.openwrtFw4,
                        status: FirewallTargetStatus.synced,
                        canApply: true,
                      ),
                    ],
                  ),
                ),
              ),
              firewallRulesetProvider.overrideWith(
                () => _StaticRulesetNotifier(const FirewallRulesetState()),
              ),
              firewallTrafficProvider.overrideWith(
                () => _StaticTrafficNotifier(
                  const FirewallTrafficState(
                    byTarget: <int, FirewallTrafficTargetState>{
                      1: FirewallTrafficTargetState(
                        topEntries: <FirewallTrafficTopEntry>[
                          FirewallTrafficTopEntry(
                            key: '200.160.2.3',
                            label: '200.160.2.3',
                            bps: 150000,
                            conns: 12,
                            country: 'BR',
                            asn: 22548,
                            asnOrg: 'NIC.BR',
                          ),
                        ],
                      ),
                    },
                  ),
                ),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: const Scaffold(
                body: SingleChildScrollView(child: FirewallTrafficPage()),
              ),
            ),
          ),
        );
        await tester.pump();
        await tester.pump();

        // Alterna para janela histórica 6h sem snapshot live recebido.
        await tester.tap(find.text('6h'));
        await tester.pump();
        await tester.pump();

        expect(find.textContaining('NIC.BR'), findsOneWidget);
        expect(
          find.textContaining('IP Geolocation by DB-IP (CC BY 4.0)'),
          findsOneWidget,
          reason:
              'Dados GeoIP (país/ASN) exibidos no histórico exigem a atribuição DB-IP CC BY 4.0 mesmo sem snapshot live.',
        );
      },
    );

    testWidgets(
      'FL-06: FirewallRulesPage não habilita "Subir prioridade" para mover regra de usuário acima de system_guard',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

        const guardRule = FirewallRule(
          id: '00000000-0000-4000-8000-000000000001',
          name: 'Anti-Lockout SSH',
          priority: -1000,
          direction: 'input',
          action: 'accept',
          origin: 'system_guard',
        );
        const firstUserRule = FirewallRule(
          id: '00000000-0000-4000-8000-000000000002',
          name: 'Permitir HTTPS',
          priority: 10,
          direction: 'input',
          action: 'accept',
          origin: 'manual',
        );
        const secondUserRule = FirewallRule(
          id: '00000000-0000-4000-8000-000000000003',
          name: 'Permitir HTTP',
          priority: 20,
          direction: 'input',
          action: 'accept',
          origin: 'manual',
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(
                () => _StaticTargetsNotifier(
                  const FirewallTargetsState(
                    loaded: true,
                    selectedTargetId: 1,
                    lastSingleTargetId: 1,
                    targets: <FirewallTargetSummary>[
                      FirewallTargetSummary(
                        id: 1,
                        name: 'fw-1',
                        targetKind: FirewallTargetKind.linuxAgent,
                        driverKind: FirewallDriverKind.debianNftables,
                        status: FirewallTargetStatus.synced,
                        agentPermission: FirewallAgentPermission.write,
                        canApply: true,
                      ),
                    ],
                  ),
                ),
              ),
              firewallRulesetProvider.overrideWith(
                () => _StaticRulesetNotifier(
                  const FirewallRulesetState(
                    byTarget: <int, FirewallTargetRulesetState>{
                      1: FirewallTargetRulesetState(
                        applied: CanonicalRuleset(
                          rules: <FirewallRule>[
                            guardRule,
                            firstUserRule,
                            secondUserRule,
                          ],
                        ),
                      ),
                    },
                  ),
                ),
              ),
              firewallTrafficProvider.overrideWith(
                () => _StaticTrafficNotifier(const FirewallTrafficState()),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  child: FirewallRulesPage(initialMode: 'advanced'),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        final upButtons = tester
            .widgetList<IconButton>(
              find.ancestor(
                of: find.byIcon(Icons.arrow_upward),
                matching: find.byType(IconButton),
              ),
            )
            .toList();
        expect(upButtons, hasLength(2));
        expect(
          upButtons.first.onPressed,
          isNull,
          reason:
              'A primeira regra de usuário logo abaixo de system_guard não pode ter "Subir prioridade" habilitado!',
        );
        expect(upButtons[1].onPressed, isNotNull);
      },
    );
  });
}
