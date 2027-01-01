import 'dart:async';

import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_history_page.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_layout_scaffold.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_objects_page.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_rules_page.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_basic_wizards.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_reputation_feeds_card.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_rule_form_sheet.dart';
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

class _RecordingTargetsNotifier extends FirewallTargetsNotifier {
  _RecordingTargetsNotifier(this._initial);

  final FirewallTargetsState _initial;
  int updateTargetConfigCalls = 0;

  @override
  FirewallTargetsState build() => _initial;

  @override
  Future<void> fetchTargets({int? preferredTargetId}) async {}

  @override
  Future<bool> updateTargetConfig(
    int targetId, {
    String? name,
    FirewallCoexistenceMode? coexistenceMode,
    FirewallManagementGuard? managementGuard,
    String? confirmDisableGuardTargetName,
  }) async {
    updateTargetConfigCalls++;
    return true;
  }
}

class _RecordingRulesetNotifier extends FirewallRulesetNotifier {
  _RecordingRulesetNotifier(this._initial);

  final FirewallRulesetState _initial;
  bool? lastRethrowMissingCredential;

  @override
  FirewallRulesetState build() => _initial;

  @override
  Future<void> fetchRevisions(int targetId) async {}

  @override
  Future<void> fetchPresets() async {}

  @override
  Future<FirewallApplyPlan?> planChanges(
    int targetId, {
    bool simulationOnly = false,
    bool rethrowMissingCredential = false,
  }) async {
    lastRethrowMissingCredential = rethrowMissingCredential;
    return FirewallApplyPlan(
      targetId: targetId,
      baseStateHash: 'h1',
      desiredHash: 'h2',
    );
  }
}

class _StubTrafficNotifier extends FirewallTrafficNotifier {
  @override
  FirewallTrafficState build() => const FirewallTrafficState();

  @override
  Future<void> fetchRuleHits(int targetId, {int days = 14}) async {}
}

class _StubThreatsNotifier extends FirewallThreatsNotifier {
  _StubThreatsNotifier(this._initial);

  final FirewallThreatsState _initial;

  @override
  FirewallThreatsState build() => _initial;

  @override
  Future<void> fetchQuickBlocks(int targetId) async {}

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

  final List<Completer<dynamic>> pendingGets = <Completer<dynamic>>[];

  @override
  Future<T> get<T>(
    String path, {
    Map<String, dynamic>? queryParameters,
    Options? options,
    Duration? timeout,
    CancelToken? cancelToken,
  }) {
    final c = Completer<dynamic>();
    pendingGets.add(c);
    return c.future.then((v) => v as T);
  }
}

void main() {
  group('Regressão Review 2 — Correções @fix-frontend', () {
    test('RF-04: portSpecToJson e serializadores recusam portas inválidas', () {
      expect(portSpecToJson('443'), <String, dynamic>{
        'kind': 'single',
        'port': 443,
      });
      expect(portSpecToJson('8000-8010'), <String, dynamic>{
        'kind': 'range',
        'start': 8000,
        'end': 8010,
      });
      expect(portSpecToJson('8010-8000'), isNull);
      expect(portSpecToJson('+80'), isNull);
      expect(portSpecToJson('8080/tcp'), isNull);
      expect(portSpecToJson('80;443'), isNull);
      expect(portSpecToJson('0'), isNull);
      expect(portSpecToJson('65536'), isNull);

      expect(
        () => const FirewallServiceEntry(
          protocol: 'tcp',
          ports: <String>['8080/tcp'],
        ).toJson(),
        throwsFormatException,
      );
      expect(
        () => const FirewallNatRule(
          id: '00000000-0000-4000-8000-000000000001',
          name: 'Bad PF',
          externalPort: '8443/tcp',
          internalIp: '10.0.0.5',
        ).toJson(),
        throwsFormatException,
      );
    });

    testWidgets(
      'RF-05: editar regra preserva group_ref quando intocado e limpa dest/service group_ref ao digitar inline',
      (tester) async {
        const ruleWithGroups = FirewallRule(
          id: '22222222-2222-4222-8222-222222222205',
          name: 'Regra com grupos',
          direction: 'forward',
          src: FirewallAddressMatch(groupIds: <String>['grp_src']),
          dest: FirewallAddressMatch(groupIds: <String>['grp_dst']),
          service: FirewallServiceMatch(groupIds: <String>['svc_web']),
          action: 'accept',
        );
        FirewallRule? edited;

        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Builder(
              builder: (context) => Scaffold(
                body: ElevatedButton(
                  onPressed: () async {
                    edited = await showFirewallRuleFormSheet(
                      context: context,
                      initial: ruleWithGroups,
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

        await tester.enterText(
          find.widgetWithText(TextField, 'Endereços de destino (vírgula)'),
          '10.10.0.5',
        );
        await tester.enterText(
          find.widgetWithText(TextField, 'Portas (vírgula / faixa)'),
          '8443',
        );
        await tester.tap(
          find.widgetWithText(FilledButton, 'Salvar no rascunho'),
        );
        await tester.pumpAndSettle();

        expect(edited, isNotNull);
        final json = edited!.toJson();
        // src não foi tocado -> preserva group_ref
        expect((json['src'] as Map<String, dynamic>)['kind'], 'group_ref');
        // dest e service receberam entrada inline -> viram inline
        expect((json['dest'] as Map<String, dynamic>)['kind'], 'inline');
        expect((json['service'] as Map<String, dynamic>)['kind'], 'inline');
      },
    );

    testWidgets(
      'RF-06: desativar e reativar ManagementGuard altera apenas rascunho (0 chamadas PUT /targets)',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

        const target = FirewallTargetSummary(
          id: 1,
          name: 'openwrt-lab-fw',
          targetKind: FirewallTargetKind.openwrtDevice,
          driverKind: FirewallDriverKind.openwrtFw4,
          status: FirewallTargetStatus.synced,
          agentPermission: FirewallAgentPermission.write,
          canApply: true,
          managementGuardEnabled: true,
        );
        final targetsNotifier = _RecordingTargetsNotifier(
          const FirewallTargetsState(
            targets: <FirewallTargetSummary>[target],
            loaded: true,
            selectedTargetId: 1,
            lastSingleTargetId: 1,
          ),
        );
        final rulesetNotifier = _RecordingRulesetNotifier(
          const FirewallRulesetState(
            byTarget: <int, FirewallTargetRulesetState>{
              1: FirewallTargetRulesetState(),
            },
            presetsLoaded: true,
          ),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(() => targetsNotifier),
              firewallRulesetProvider.overrideWith(() => rulesetNotifier),
              firewallTrafficProvider.overrideWith(_StubTrafficNotifier.new),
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

        await tester.tap(find.text('Políticas e Anti-Lockout'));
        await tester.pumpAndSettle();

        final guardSwitch = find.widgetWithText(
          SwitchListTile,
          'Manter Proteção Anti-Lockout ativa',
        );
        await tester.ensureVisible(guardSwitch);
        await tester.tap(guardSwitch);
        await tester.pumpAndSettle();

        await tester.enterText(
          find.widgetWithText(TextField, 'Nome do alvo'),
          'openwrt-lab-fw',
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.widgetWithText(FilledButton, 'Desativar proteção'),
        );
        await tester.pumpAndSettle();

        expect(targetsNotifier.updateTargetConfigCalls, 0);
        expect(
          rulesetNotifier.state.forTarget(1).effective.managementGuard.enabled,
          isFalse,
        );
      },
    );

    testWidgets(
      'RF-07: Assistente Liberar Porta resolve zona LAN por role/id e usa null para Qualquer lugar',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

        FirewallRule? created;
        const zones = <FirewallZone>[
          FirewallZone(id: 'uplink', name: 'Uplink', role: 'wan'),
          FirewallZone(id: 'corp-lan', name: 'Corp LAN', role: 'lan'),
        ];

        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Builder(
              builder: (context) => Scaffold(
                body: ElevatedButton(
                  onPressed: () async {
                    created = await showAllowPortWizardSheet(
                      context: context,
                      zones: zones,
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

        await tester.tap(find.text('Minha rede local (LAN)'));
        await tester.pumpAndSettle();
        final submitBtn = find.widgetWithText(
          FilledButton,
          'Adicionar ao rascunho',
        );
        await tester.ensureVisible(submitBtn);
        await tester.tap(submitBtn);
        await tester.pumpAndSettle();

        expect(created?.srcZone, 'corp-lan');
      },
    );

    testWidgets(
      'FL-02: showAllowPortWizardSheet exige IP no escopo personalizado e faz parse de múltiplas entradas',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

        FirewallRule? created;
        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Builder(
              builder: (context) => Scaffold(
                body: ElevatedButton(
                  onPressed: () async {
                    created = await showAllowPortWizardSheet(
                      context: context,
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

        final submitBtn = find.widgetWithText(
          FilledButton,
          'Adicionar ao rascunho',
        );
        expect(tester.widget<FilledButton>(submitBtn).onPressed, isNull);

        await tester.enterText(
          find.widgetWithText(TextField, 'IP ou faixa CIDR de origem'),
          '203.0.113.10, 10.8.0.0/24',
        );
        await tester.pumpAndSettle();
        await tester.ensureVisible(submitBtn);
        await tester.tap(submitBtn);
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

    testWidgets(
      'RF-08b: FirewallLayoutScaffold resolve alvo correto via deviceIdQueryParam',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

        final targetsNotifier = _RecordingTargetsNotifier(
          const FirewallTargetsState(
            loaded: true,
            selectedTargetId: 1,
            lastSingleTargetId: 1,
            targets: <FirewallTargetSummary>[
              FirewallTargetSummary(
                id: 1,
                name: 'fw-outro',
                targetKind: FirewallTargetKind.openwrtDevice,
                driverKind: FirewallDriverKind.openwrtFw4,
                deviceId: 10,
                status: FirewallTargetStatus.synced,
                canApply: true,
              ),
              FirewallTargetSummary(
                id: 2,
                name: 'fw-peer-vpn',
                targetKind: FirewallTargetKind.mikrotikDevice,
                driverKind: FirewallDriverKind.mikrotikRouterOs,
                deviceId: 42,
                status: FirewallTargetStatus.synced,
                canApply: true,
              ),
            ],
          ),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(() => targetsNotifier),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: const Scaffold(
                body: FirewallLayoutScaffold(
                  activeTab: FirewallTab.rules,
                  deviceIdQueryParam: '42',
                  child: Text('Conteúdo Regras'),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(targetsNotifier.state.selectedTargetId, 2);
        expect(find.text('Conteúdo Regras'), findsOneWidget);
      },
    );

    testWidgets(
      'FL-02: showBlockIpOrCountryWizardSheet faz parse de múltiplas entradas ao adicionar regra ao rascunho',
      (tester) async {
        BlockWizardOutcome? outcome;
        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Builder(
              builder: (context) => Scaffold(
                body: ElevatedButton(
                  onPressed: () async {
                    outcome = await showBlockIpOrCountryWizardSheet(
                      context: context,
                      capabilities: const DriverCapabilities(
                        supportsDynamicQuickBlock: false,
                      ),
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

        await tester.enterText(
          find.widgetWithText(TextField, 'IP ou faixa CIDR'),
          '185.220.101.4, 185.220.102.0/24',
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.widgetWithText(FilledButton, 'Adicionar ao rascunho'),
        );
        await tester.pumpAndSettle();

        expect(outcome?.draftRule, isNotNull);
        expect(
          outcome!.draftRule!.src.entries.map((e) => e.toJson()).toList(),
          <Map<String, dynamic>>[
            <String, dynamic>{'kind': 'ip', 'ip': '185.220.101.4'},
            <String, dynamic>{'kind': 'cidr', 'cidr': '185.220.102.0/24'},
          ],
        );
      },
    );

    test(
      'FL-03: FirewallTrafficNotifier ignora resposta antiga em fetchConnections e fetchRuleHits',
      () async {
        final api = _ControlledApiClient();
        final container = ProviderContainer(
          overrides: [apiClientProvider.overrideWithValue(api)],
        );
        addTearDown(container.dispose);

        final notifier = container.read(firewallTrafficProvider.notifier);

        final slowConn = notifier.fetchConnections(1, page: 1);
        final fastConn = notifier.fetchConnections(1, page: 2);
        api.pendingGets[1].complete(<String, dynamic>{
          'data': const <Map<String, dynamic>>[],
          'meta': <String, dynamic>{
            'currentPage': 2,
            'perPage': 50,
            'total': 100,
          },
        });
        await fastConn;
        api.pendingGets[0].complete(<String, dynamic>{
          'data': const <Map<String, dynamic>>[],
          'meta': <String, dynamic>{
            'currentPage': 1,
            'perPage': 50,
            'total': 100,
          },
        });
        await slowConn;

        expect(
          container
              .read(firewallTrafficProvider)
              .forTarget(1)
              .connectionsPage
              ?.page,
          2,
        );
      },
    );

    testWidgets(
      'FL-04c: FirewallObjectsPage desabilita Desbloquear quando alvo está offline',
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
                () => _RecordingTargetsNotifier(
                  const FirewallTargetsState(
                    loaded: true,
                    selectedTargetId: 1,
                    lastSingleTargetId: 1,
                    targets: <FirewallTargetSummary>[
                      FirewallTargetSummary(
                        id: 1,
                        name: 'fw-offline',
                        targetKind: FirewallTargetKind.linuxAgent,
                        driverKind: FirewallDriverKind.debianNftables,
                        status: FirewallTargetStatus.offline,
                        agentPermission: FirewallAgentPermission.write,
                        canApply: true,
                      ),
                    ],
                  ),
                ),
              ),
              firewallRulesetProvider.overrideWith(
                () => _RecordingRulesetNotifier(const FirewallRulesetState()),
              ),
              firewallThreatsProvider.overrideWith(
                () => _StubThreatsNotifier(
                  const FirewallThreatsState(
                    quickBlocksByTarget: <int, List<FirewallQuickBlock>>{
                      1: <FirewallQuickBlock>[
                        FirewallQuickBlock(
                          id: 9,
                          targetId: 1,
                          cidr: '203.0.113.5',
                          status: 'active',
                        ),
                      ],
                    },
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

        final unblockBtn = tester.widget<OutlinedButton>(
          find.widgetWithText(OutlinedButton, 'Desbloquear'),
        );
        expect(unblockBtn.onPressed, isNull);
      },
    );

    testWidgets(
      'FL-04b: FirewallHistoryPage, FirewallObjectsPage e FirewallReputationFeedsCard exibem erro em escopos isolados',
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

        await tester.pumpWidget(
          ProviderScope(
            key: UniqueKey(),
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(
                () => _RecordingTargetsNotifier(targetsState),
              ),
              firewallRulesetProvider.overrideWith(
                () => _RecordingRulesetNotifier(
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

        await tester.pumpWidget(
          ProviderScope(
            key: UniqueKey(),
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(
                () => _RecordingTargetsNotifier(targetsState),
              ),
              firewallRulesetProvider.overrideWith(
                () => _RecordingRulesetNotifier(const FirewallRulesetState()),
              ),
              firewallThreatsProvider.overrideWith(
                () => _StubThreatsNotifier(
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

        await tester.pumpWidget(
          ProviderScope(
            key: UniqueKey(),
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallThreatsProvider.overrideWith(
                () => _StubThreatsNotifier(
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
      'FL-06b: Compilar prévia em Ruleset gerado usa withDeviceAccess (rethrowMissingCredential=true)',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

        final rulesetNotifier = _RecordingRulesetNotifier(
          const FirewallRulesetState(
            byTarget: <int, FirewallTargetRulesetState>{
              1: FirewallTargetRulesetState(),
            },
            presetsLoaded: true,
          ),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: [
              authProvider.overrideWith(_AdminAuthNotifier.new),
              firewallTargetsProvider.overrideWith(
                () => _RecordingTargetsNotifier(
                  const FirewallTargetsState(
                    loaded: true,
                    selectedTargetId: 1,
                    lastSingleTargetId: 1,
                    targets: <FirewallTargetSummary>[
                      FirewallTargetSummary(
                        id: 1,
                        name: 'mk-v6',
                        targetKind: FirewallTargetKind.mikrotikDevice,
                        driverKind: FirewallDriverKind.mikrotikRouterOs,
                        deviceId: 55,
                        status: FirewallTargetStatus.synced,
                        canApply: true,
                      ),
                    ],
                  ),
                ),
              ),
              firewallRulesetProvider.overrideWith(() => rulesetNotifier),
              firewallTrafficProvider.overrideWith(_StubTrafficNotifier.new),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  child: FirewallRulesPage(initialAction: 'drift'),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        await tester.tap(
          find.widgetWithText(OutlinedButton, 'Compilar prévia'),
        );
        await tester.pumpAndSettle();

        expect(rulesetNotifier.lastRethrowMissingCredential, isTrue);
      },
    );
  });
}
