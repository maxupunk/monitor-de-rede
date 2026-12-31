import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/core/models/alert_models.dart';
import 'package:netmonitor_app/features/core/providers/alerts_provider.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_alerts_page.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_layout_scaffold.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_rules_page.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_canvas.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_layout.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_page.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_table.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_basic_wizards.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_commit_confirm_banner.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_rule_form_sheet.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _StubSseService extends SseService {
  _StubSseService() : super(usesTicket: false);

  @override
  RealtimeState build() =>
      const RealtimeState(connectionState: SseConnectionState.connected);

  @override
  VoidCallback acquireInterest(String interest) => () {};
}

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

class _MutableTargetsNotifier extends FirewallTargetsNotifier {
  _MutableTargetsNotifier(this._initial);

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

class _RecordingTrafficNotifier extends FirewallTrafficNotifier {
  _RecordingTrafficNotifier(this._initial);

  final FirewallTrafficState _initial;
  final List<Map<String, Object?>> connectionQueries = <Map<String, Object?>>[];

  @override
  FirewallTrafficState build() => _initial;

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
    connectionQueries.add(<String, Object?>{
      'targetId': targetId,
      'page': page,
      'limit': limit,
      'zone': zone,
      'verdict': verdict,
      'ip': ip,
      'port': port,
    });
  }

  @override
  Future<void> fetchRuleHits(int targetId, {int days = 14}) async {}
}

class _StubAlertsNotifier extends AlertsNotifier {
  _StubAlertsNotifier(this._alerts);

  final List<AlertEvent> _alerts;

  @override
  AlertsState build() => AlertsState(alertEvents: _alerts);

  @override
  Future<void> fetchActiveAlerts() async {}
}

class _StubThreatsNotifier extends FirewallThreatsNotifier {
  @override
  FirewallThreatsState build() => const FirewallThreatsState();

  @override
  Future<void> fetchSuppressions({int? targetId}) async {}

  @override
  Future<void> fetchReputationFeeds() async {}

  @override
  Future<void> fetchGeoIpStatus() async {}

  @override
  Future<void> fetchKnownServices(int targetId) async {}
}

const FirewallTargetSummary _target1 = FirewallTargetSummary(
  id: 1,
  name: 'gw-matriz',
  targetKind: FirewallTargetKind.linuxAgent,
  driverKind: FirewallDriverKind.debianNftables,
  status: FirewallTargetStatus.synced,
  agentPermission: FirewallAgentPermission.write,
  canApply: true,
);

const FirewallTargetSummary _target2 = FirewallTargetSummary(
  id: 2,
  name: 'app-filial',
  targetKind: FirewallTargetKind.linuxAgent,
  driverKind: FirewallDriverKind.debianNftables,
  status: FirewallTargetStatus.synced,
  agentPermission: FirewallAgentPermission.write,
  canApply: true,
);

FirewallTrafficSnapshot _sampleSnapshot({
  int targetId = 1,
  String targetName = 'gw-matriz',
}) {
  return FirewallTrafficSnapshot(
    targetId: targetId,
    targetName: targetName,
    driverKind: FirewallDriverKind.debianNftables,
    sampleIntervalMs: 2000,
    windowMs: 10000,
    totals: const FirewallTrafficTotals(
      allowedBps: 1000000,
      allowedPps: 200,
      blockedPps: 50,
      activeConns: 10,
    ),
    nodes: const <FirewallTrafficNode>[
      FirewallTrafficNode(id: 'internet', label: 'Internet', kind: 'internet'),
      FirewallTrafficNode(id: 'edge:1', label: 'gw-matriz', kind: 'edge'),
      FirewallTrafficNode(
        id: 'zone:dmz',
        label: 'DMZ',
        kind: 'zone',
        zoneId: 'dmz',
      ),
      FirewallTrafficNode(
        id: 'host:10.0.2.10',
        label: 'nginx-dmz',
        kind: 'host',
        ip: '10.0.2.10',
      ),
    ],
    flows: const <FirewallTrafficFlow>[
      FirewallTrafficFlow(
        id: 'f-allow',
        srcNodeId: 'internet',
        dstNodeId: 'host:10.0.2.10',
        srcZone: 'wan',
        dstZone: 'dmz',
        srcIp: '198.51.100.10',
        dstIp: '10.0.2.10',
        dstPort: 443,
        proto: 'tcp',
        verdict: 'allow',
        bps: 1000000,
        pps: 200,
        conns: 10,
        country: 'RU',
        asn: 64512,
      ),
    ],
  );
}

void main() {
  group('@flutter-trafego — Bug Hunt Reproductions', () {
    testWidgets(
      'BUG-T1: FirewallTrafficCanvas hit-test funciona apos zoom (+) sem dupla transformacao',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final snap = _sampleSnapshot();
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
        await tester.pumpAndSettle();

        // Aplica 1 nível de zoom (+) (scale = 1.2) mantendo "Internet · RU"
        // visível dentro do viewport (x ≈ +25.6) mas fora da matriz identidade.
        final zoomInBtn = find.byTooltip('Aproximar zoom (+)');
        await tester.tap(zoomInBtn);
        await tester.pump();

        // Toca diretamente sobre o nó de Coluna 1 ("Internet · RU"), longe do pivô de zoom.
        final srcSemantics = find.byWidgetPredicate(
          (w) =>
              w is Semantics &&
              (w.properties.label?.contains('Internet · RU') ?? false),
        );
        expect(srcSemantics, findsOneWidget);
        await tester.tap(srcSemantics, warnIfMissed: false);
        await tester.pump();

        expect(
          tappedNode?.id,
          'internet:RU',
          reason:
              'details.localPosition dentro do InteractiveViewer já está em coordenadas do mundo; '
              'chamar _transformCtrl.toScene() aplica a inversa duas vezes e quebra o hit-test.',
        );

        // Aplica um segundo zoom (+) (scale = 1.44) e testa "Zonas: DMZ" (visível em x ≈ 915).
        await tester.tap(zoomInBtn);
        await tester.pump();
        final dmzSemantics = find.byWidgetPredicate(
          (w) =>
              w is Semantics &&
              (w.properties.label?.contains('Zonas: DMZ') ?? false),
        );
        expect(dmzSemantics, findsOneWidget);
        await tester.tap(dmzSemantics, warnIfMissed: false);
        await tester.pump();
        expect(tappedNode?.id, 'zone:dmz');
      },
    );

    test(
      'BUG-T2: buildFirewallTrafficLayout nao inverte aresta quando mesmo host/internet esta em Origens e Destinos',
      () {
        const snap = FirewallTrafficSnapshot(
          targetId: 1,
          targetName: 'gw-matriz',
          nodes: <FirewallTrafficNode>[
            FirewallTrafficNode(
              id: 'host:192.168.1.10',
              label: 'srv-01',
              kind: 'host',
              ip: '192.168.1.10',
            ),
            FirewallTrafficNode(
              id: 'internet',
              label: 'Internet',
              kind: 'internet',
            ),
          ],
          flows: <FirewallTrafficFlow>[
            FirewallTrafficFlow(
              id: 'f-ingress',
              srcNodeId: 'internet',
              dstNodeId: 'host:192.168.1.10',
              srcZone: 'wan',
              dstZone: 'lan',
              srcIp: '203.0.113.5',
              dstIp: '192.168.1.10',
              dstPort: 443,
              verdict: 'allow',
              bps: 500000,
              pps: 50,
            ),
            FirewallTrafficFlow(
              id: 'f-egress',
              srcNodeId: 'host:192.168.1.10',
              dstNodeId: 'internet',
              srcZone: 'lan',
              dstZone: 'wan',
              srcIp: '192.168.1.10',
              dstIp: '1.1.1.1',
              dstPort: 53,
              proto: 'udp',
              verdict: 'allow',
              bps: 200000,
              pps: 20,
            ),
          ],
        );

        final layout = buildFirewallTrafficLayout(
          snapshot: snap,
          visibleFlows: snap.flows,
          viewportSize: const Size(1100, 460),
        );

        expect(layout.edges, hasLength(2));
        for (final edge in layout.edges) {
          final firstSeg = edge.segments.first;
          expect(
            firstSeg.p0.dx,
            lessThan(firstSeg.p3.dx),
            reason:
                'Fluxo ${edge.flow.id} deve sair da Coluna 1 (esquerda) para Coluna 2 (borda), '
                'nunca voltar da Coluna 4 (${firstSeg.p0.dx} >= ${firstSeg.p3.dx}).',
          );
        }
      },
    );

    testWidgets(
      'BUG-T3: clicar em no Internet:RU ou Zona no desktop mostra fluxos relacionados no painel lateral',
      (tester) async {
        tester.view.physicalSize = const Size(1360, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final snap = _sampleSnapshot();
        await tester.pumpWidget(
          ProviderScope(
            overrides: [
              sseServiceProvider.overrideWith(_StubSseService.new),
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(
                () => _MutableTargetsNotifier(
                  const FirewallTargetsState(
                    loaded: true,
                    selectedTargetId: 1,
                    targets: <FirewallTargetSummary>[_target1],
                  ),
                ),
              ),
              firewallTrafficProvider.overrideWith(
                () => _RecordingTrafficNotifier(
                  FirewallTrafficState(
                    byTarget: <int, FirewallTrafficTargetState>{
                      1: FirewallTrafficTargetState(snapshot: snap),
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

        // Clica no nó de Zona DMZ (Coluna 3).
        final dmzSemantics = find.byWidgetPredicate(
          (w) =>
              w is Semantics && (w.properties.label?.contains('DMZ') ?? false),
        );
        expect(dmzSemantics, findsOneWidget);
        await tester.tap(dmzSemantics, warnIfMissed: false);
        await tester.pump();

        expect(
          find.textContaining('Fluxos relacionados (1)'),
          findsOneWidget,
          reason:
              'Painel lateral desktop deve listar fluxos da zona clicada (zone:dmz).',
        );

        // Clica no nó Internet · RU (Coluna 1, id sintetizado internet:RU).
        final ruSemantics = find.byWidgetPredicate(
          (w) =>
              w is Semantics &&
              (w.properties.label?.contains('Internet · RU') ?? false),
        );
        expect(ruSemantics, findsOneWidget);
        await tester.tap(ruSemantics, warnIfMissed: false);
        await tester.pump();

        expect(
          find.textContaining('Fluxos relacionados (1)'),
          findsOneWidget,
          reason:
              'Painel lateral deve associar fluxos com country=RU ao nó sintético internet:RU.',
        );
      },
    );

    testWidgets(
      'BUG-T5: FirewallTrafficPage limpa selecao de no ao trocar de alvo',
      (tester) async {
        tester.view.physicalSize = const Size(1360, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final targetsNotifier = _MutableTargetsNotifier(
          const FirewallTargetsState(
            loaded: true,
            selectedTargetId: 1,
            targets: <FirewallTargetSummary>[_target1, _target2],
          ),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: [
              sseServiceProvider.overrideWith(_StubSseService.new),
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(() => targetsNotifier),
              firewallTrafficProvider.overrideWith(
                () => _RecordingTrafficNotifier(
                  FirewallTrafficState(
                    byTarget: <int, FirewallTrafficTargetState>{
                      1: FirewallTrafficTargetState(
                        snapshot: _sampleSnapshot(
                          targetId: 1,
                          targetName: 'gw-matriz',
                        ),
                      ),
                      2: FirewallTrafficTargetState(
                        snapshot: _sampleSnapshot(
                          targetId: 2,
                          targetName: 'app-filial',
                        ),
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

        // Seleciona o nó do alvo 1.
        final edge1 = find.byWidgetPredicate(
          (w) =>
              w is Semantics &&
              (w.properties.label?.contains('gw-matriz') ?? false),
        );
        await tester.tap(edge1, warnIfMissed: false);
        await tester.pump();
        expect(find.byTooltip('Fechar detalhe'), findsOneWidget);

        // Troca para o alvo 2.
        targetsNotifier.selectTarget(2);
        await tester.pump();

        expect(
          find.byTooltip('Fechar detalhe'),
          findsNothing,
          reason:
              'Ao trocar do alvo 1 para o alvo 2, _selectedNode do alvo 1 não pode continuar aberto.',
        );
      },
    );

    testWidgets(
      'BUG-T7: FirewallTrafficTable mobile nao mostra "bloqueios" em fluxo aceito com estimatedBytes=true',
      (tester) async {
        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Scaffold(
              body: SizedBox(
                width: 360,
                child: FirewallTrafficTable(
                  flows: const <FirewallTrafficFlow>[
                    FirewallTrafficFlow(
                      id: 'f-allow-est',
                      srcNodeId: 'internet',
                      dstNodeId: 'host:10.0.0.5',
                      srcIp: '203.0.113.9',
                      dstIp: '10.0.0.5',
                      dstPort: 443,
                      verdict: 'allow',
                      bps: 0,
                      pps: 42,
                      conns: 5,
                    ),
                  ],
                  ruleset: const CanonicalRuleset(),
                  estimatedBytes: true,
                  canBlock: true,
                ),
              ),
            ),
          ),
        );

        expect(
          find.textContaining('bloqueios'),
          findsNothing,
          reason:
              'Fluxo com verdict="allow" e estimatedBytes=true não deve exibir "0 bloqueios" no card mobile.',
        );
      },
    );
  });

  group('@ux — Bug Hunt Reproductions', () {
    testWidgets(
      'BUG-U1: reordenar regra no Modo Avancado com busca ativa nao apaga regras ocultas',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final initialRules = const <FirewallRule>[
          FirewallRule(id: 'r-ssh', name: 'SSH Admin', priority: 10),
          FirewallRule(id: 'r-http', name: 'HTTP Web', priority: 20),
          FirewallRule(id: 'r-https', name: 'HTTPS Web', priority: 30),
        ];
        final rulesetNotifier = _StaticRulesetNotifier(
          FirewallRulesetState(
            presetsLoaded: true,
            byTarget: <int, FirewallTargetRulesetState>{
              1: FirewallTargetRulesetState(
                applied: CanonicalRuleset(rules: initialRules),
              ),
            },
          ),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(
                () => _MutableTargetsNotifier(
                  const FirewallTargetsState(
                    loaded: true,
                    selectedTargetId: 1,
                    targets: <FirewallTargetSummary>[_target1],
                  ),
                ),
              ),
              firewallRulesetProvider.overrideWith(() => rulesetNotifier),
              firewallTrafficProvider.overrideWith(
                () => _RecordingTrafficNotifier(const FirewallTrafficState()),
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

        // Filtra apenas por "Web" (oculta "SSH Admin").
        await tester.enterText(find.byType(TextField).first, 'Web');
        await tester.pump();

        expect(find.text('SSH Admin'), findsNothing);
        expect(find.text('HTTP Web'), findsOneWidget);
        expect(find.text('HTTPS Web'), findsOneWidget);

        // Sobe prioridade de "HTTPS Web" enquanto a busca está ativa.
        final moveUpButtons = find.byTooltip('Subir prioridade');
        await tester.tap(moveUpButtons.last);
        await tester.pump();

        final afterRules = rulesetNotifier.state.forTarget(1).effective.rules;
        expect(
          afterRules.map((r) => r.id),
          contains('r-ssh'),
          reason:
              'Reordenar regras com busca ativa não pode descartar as regras ocultas pelo filtro.',
        );
        expect(afterRules, hasLength(3));
      },
    );

    testWidgets(
      'BUG-U2: FirewallRuleFormSheet preserva src.groupIds, expiresAt, schedule e comment ao salvar',
      (tester) async {
        const existing = FirewallRule(
          id: '11111111-1111-4111-8111-111111111111',
          name: 'SSH Escritorio',
          priority: 50,
          direction: 'input',
          src: FirewallAddressMatch(groupIds: <String>['grp-office']),
          dest: FirewallAddressMatch(groupIds: <String>['grp-dmz']),
          service: FirewallServiceMatch(groupIds: <String>['svc-ssh']),
          action: 'reject',
          rejectWith: 'tcp_reset',
          rateLimit: FirewallRateLimit(rate: 15, unit: 'second', burst: 5),
          log: FirewallRuleLogConfig(
            enabled: true,
            prefix: 'CUSTOM_SSH',
            rateLimitPerMin: 12,
          ),
          schedule: FirewallRuleSchedule(
            days: <String>['mon', 'tue'],
            startTime: '08:00',
            endTime: '18:00',
          ),
          expiresAt: '2027-01-01T00:00:00Z',
          origin: 'wizard',
          wizardTemplate: 'allow-port',
          comment: 'Acesso restrito ao escritorio',
        );

        FirewallRule? saved;
        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Scaffold(
              body: Builder(
                builder: (ctx) => FilledButton(
                  onPressed: () async {
                    saved = await showFirewallRuleFormSheet(
                      context: ctx,
                      initial: existing,
                      zones: const <FirewallZone>[],
                      capabilities: const DriverCapabilities(),
                    );
                  },
                  child: const Text('Editar'),
                ),
              ),
            ),
          ),
        );

        await tester.tap(find.text('Editar'));
        await tester.pumpAndSettle();

        await tester.tap(find.text('Salvar no rascunho'));
        await tester.pumpAndSettle();

        expect(saved, isNotNull);
        expect(
          saved!.src.groupIds,
          const <String>['grp-office'],
          reason:
              'Apagar src.groupIds transforma regra restrita a um grupo em regra aberta para qualquer origem!',
        );
        expect(saved!.dest.groupIds, const <String>['grp-dmz']);
        expect(saved!.service.groupIds, const <String>['svc-ssh']);
        expect(saved!.expiresAt, '2027-01-01T00:00:00Z');
        expect(saved!.schedule, isNotNull);
        expect(saved!.comment, 'Acesso restrito ao escritorio');
        expect(saved!.rejectWith, 'tcp_reset');
        expect(saved!.rateLimit?.unit, 'second');
        expect(saved!.rateLimit?.burst, 5);
        expect(saved!.log.prefix, 'CUSTOM_SSH');
      },
    );

    testWidgets(
      'BUG-U4: FirewallRuleFormSheet nao lanca AssertionError com proto/action/direction fora da lista fixa',
      (tester) async {
        const importedRule = FirewallRule(
          id: '22222222-2222-4222-8222-222222222222',
          name: 'GRE Tunnel',
          direction: 'FORWARD',
          service: FirewallServiceMatch(proto: 'gre'),
          action: 'allow',
        );

        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Scaffold(
              body: Builder(
                builder: (ctx) => FilledButton(
                  onPressed: () => showFirewallRuleFormSheet(
                    context: ctx,
                    initial: importedRule,
                    zones: const <FirewallZone>[],
                    capabilities: const DriverCapabilities(),
                  ),
                  child: const Text('Abrir'),
                ),
              ),
            ),
          ),
        );

        await tester.tap(find.text('Abrir'));
        await tester.pumpAndSettle();

        expect(
          tester.takeException(),
          isNull,
          reason:
              'AGENTS.md §2 exige validar initialValue de todo AppDropdownFormField contra items.',
        );
      },
    );

    testWidgets(
      'BUG-U5: FirewallLayoutScaffold._syncSelection preserva query params (filterIp) ao resolver target',
      (tester) async {
        String? capturedFilterIp;
        final router = GoRouter(
          initialLocation: '/firewall/traffic?filterIp=185.220.101.4',
          routes: <RouteBase>[
            GoRoute(
              path: '/firewall/traffic',
              builder: (context, state) {
                capturedFilterIp = state.uri.queryParameters['filterIp'];
                return FirewallLayoutScaffold(
                  activeTab: FirewallTab.traffic,
                  targetQueryParam: state.uri.queryParameters['target'],
                  child: Text('filter=$capturedFilterIp'),
                );
              },
            ),
          ],
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(
                () => _MutableTargetsNotifier(
                  const FirewallTargetsState(
                    loaded: true,
                    targets: <FirewallTargetSummary>[_target1],
                  ),
                ),
              ),
              firewallRulesetProvider.overrideWith(
                () => _StaticRulesetNotifier(const FirewallRulesetState()),
              ),
            ],
            child: MaterialApp.router(
              theme: AppTheme.light(),
              routerConfig: router,
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(
          capturedFilterIp,
          '185.220.101.4',
          reason:
              'Ao injetar ?target=1, FirewallLayoutScaffold não pode apagar query parameters existentes como filterIp/wizard/action.',
        );
      },
    );

    testWidgets(
      'BUG-U6: showPortForwardWizardSheet copia porta externa completa (443, nao "4") para porta interna',
      (tester) async {
        FirewallNatRule? created;
        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Scaffold(
              body: Builder(
                builder: (ctx) => FilledButton(
                  onPressed: () async {
                    created = await showPortForwardWizardSheet(
                      context: ctx,
                      capabilities: const DriverCapabilities(),
                      zones: const <FirewallZone>[],
                    );
                  },
                  child: const Text('Abrir PF'),
                ),
              ),
            ),
          ),
        );

        await tester.tap(find.text('Abrir PF'));
        await tester.pumpAndSettle();

        final extField = find.widgetWithText(TextField, 'Porta externa (WAN)');
        // Simula digitação tecla-a-tecla ("4" -> "44" -> "443").
        await tester.enterText(extField, '4');
        await tester.pump();
        await tester.enterText(extField, '44');
        await tester.pump();
        await tester.enterText(extField, '443');
        await tester.pump();

        final ipField = find.widgetWithText(TextField, 'IP interno de destino');
        await tester.enterText(ipField, '192.168.1.20');
        await tester.pump();

        await tester.tap(find.text('Adicionar Port Forward'));
        await tester.pumpAndSettle();

        expect(created, isNotNull);
        expect(
          created!.internalPort,
          '443',
          reason:
              'Digitar "443" tecla a tecla não pode deixar internalPort preso em "4".',
        );
      },
    );

    testWidgets(
      'BUG-U7: FirewallLayoutScaffold exibe CommitConfirmBanner de outro alvo pendente mesmo em aba de alvo unico',
      (tester) async {
        const pendingTarget = FirewallTargetSummary(
          id: 2,
          name: 'app-filial',
          targetKind: FirewallTargetKind.linuxAgent,
          driverKind: FirewallDriverKind.debianNftables,
          status: FirewallTargetStatus.pendingConfirm,
          agentPermission: FirewallAgentPermission.write,
          canApply: true,
          pendingTx: FirewallPendingTx(
            transactionId: 'tx-pending-2',
            revisionId: 9,
            confirmDeadline: '2027-01-01T00:01:00Z',
            remainingSecs: 55,
          ),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(
                () => _MutableTargetsNotifier(
                  const FirewallTargetsState(
                    loaded: true,
                    selectedTargetId: 1,
                    targets: <FirewallTargetSummary>[_target1, pendingTarget],
                  ),
                ),
              ),
              firewallRulesetProvider.overrideWith(
                () => _StaticRulesetNotifier(const FirewallRulesetState()),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: const Scaffold(
                body: FirewallLayoutScaffold(
                  activeTab: FirewallTab.rules,
                  targetQueryParam: '1',
                  child: Text('regras alvo 1'),
                ),
              ),
            ),
          ),
        );
        await tester.pump();

        expect(
          find.byType(FirewallCommitConfirmBanner),
          findsOneWidget,
          reason:
              'docs/firewall/ux.md §6.2 exige manter o CommitConfirmBanner visível '
              'em qualquer aba do Firewall enquanto houver confirmação pendente.',
        );
      },
    );

    testWidgets(
      'BUG-U8: FirewallAlertsPage exibe destIp (nao sourceIp LAN) no botao Bloquear para ameaca de saida',
      (tester) async {
        final egressAlert = AlertEvent(
          id: 99,
          alertRuleId: 1,
          severity: 'warning',
          status: 'open',
          title: 'Destino incomum detectado',
          message: 'Host interno conectou a IP malicioso.',
          createdAt: '2026-12-31T05:00:00Z',
          data: const <String, dynamic>{
            'eventType': 'firewall_threat',
            'threatKind': 'unusual_destination',
            'targetId': 1,
            'targetName': 'gw-matriz',
            'sourceIp': '192.168.1.50',
            'destIp': '185.220.101.4',
          },
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              alertsProvider.overrideWith(
                () => _StubAlertsNotifier(<AlertEvent>[egressAlert]),
              ),
              firewallTargetsProvider.overrideWith(
                () => _MutableTargetsNotifier(
                  const FirewallTargetsState(
                    loaded: true,
                    targets: <FirewallTargetSummary>[_target1],
                  ),
                ),
              ),
              firewallThreatsProvider.overrideWith(_StubThreatsNotifier.new),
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
          find.text('Bloquear 185.220.101.4'),
          findsOneWidget,
          reason:
              'Para unusual_destination / suspicious_egress_beacon, o botão deve exibir destIp '
              '(alvo externo do bloqueio), não o sourceIp interno da LAN.',
        );
        expect(find.text('Bloquear 192.168.1.50'), findsNothing);
      },
    );
  });
}
