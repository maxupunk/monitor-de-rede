import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_rules_page.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_basic_wizards.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_rule_form_sheet.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _AdminAuthNotifier extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 'tok',
    user: AuthUser(
      id: 1,
      fullName: 'Admin Lab',
      email: 'admin@lab.local',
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
  int planCalls = 0;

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
    planCalls++;
    return FirewallApplyPlan(
      targetId: targetId,
      baseStateHash: 'hash-a',
      desiredHash: 'hash-b',
      renderedArtifacts: const <RenderedFirewallArtifact>[
        RenderedFirewallArtifact(
          format: FirewallArtifactFormat.uciBatch,
          filename: 'openwrt-firewall.uci',
          content: 'set firewall.nm_r_11111111=rule',
          unifiedDiff: '--- a\n+++ b\n+set firewall.nm_r_11111111=rule',
        ),
      ],
    );
  }
}

class _StubTrafficNotifier extends FirewallTrafficNotifier {
  @override
  FirewallTrafficState build() => const FirewallTrafficState();

  @override
  Future<void> fetchRuleHits(int targetId, {int days = 14}) async {}
}

void main() {
  group('Review 2 — Fluxos ponta a ponta Firewall (@rev-fluxo)', () {
    testWidgets(
      'RF-04a: Assistente Liberar Porta recusa porta malformada em vez de abrir TODAS as portas TCP',
      (tester) async {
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
                      presetService: 'allow-port',
                      initialPort: '8080/tcp',
                      initialProto: 'tcp',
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

        final submitFinder = find.widgetWithText(
          FilledButton,
          'Adicionar ao rascunho',
        );
        final submitBtn = tester.widget<FilledButton>(submitFinder);
        if (submitBtn.onPressed != null) {
          await tester.ensureVisible(submitFinder);
          await tester.tap(submitFinder);
          await tester.pumpAndSettle();
        }

        // Nunca deve criar uma regra ACCEPT TCP com `ports: []` (que libera TODAS as portas TCP).
        expect(
          created,
          isNull,
          reason:
              'Porta inválida "8080/tcp" deve ser recusada no assistente, não serializada como ports: [] (todas as portas TCP)',
        );
      },
    );

    testWidgets(
      'RF-04b: Formulário avançado recusa porta inválida em vez de serializar ports: []',
      (tester) async {
        FirewallRule? saved;
        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Builder(
              builder: (context) => Scaffold(
                body: ElevatedButton(
                  onPressed: () async {
                    saved = await showFirewallRuleFormSheet(
                      context: context,
                      zones: const <FirewallZone>[],
                      capabilities: const DriverCapabilities(),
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
          find.widgetWithText(TextField, 'Nome da regra'),
          'Liberar API',
        );
        await tester.enterText(
          find.widgetWithText(TextField, 'Portas (vírgula / faixa)'),
          '8080/tcp',
        );
        await tester.tap(
          find.widgetWithText(FilledButton, 'Salvar no rascunho'),
        );
        await tester.pumpAndSettle();

        expect(
          saved,
          isNull,
          reason:
              'Formulário avançado não pode aceitar porta malformada e silenciar para ports: []',
        );
      },
    );

    testWidgets(
      'RF-04c: Assistente Port Forward recusa porta externa inválida em vez de cair no fallback 443',
      (tester) async {
        FirewallNatRule? created;
        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Builder(
              builder: (context) => Scaffold(
                body: ElevatedButton(
                  onPressed: () async {
                    created = await showPortForwardWizardSheet(
                      context: context,
                      capabilities: const DriverCapabilities(),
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

        await tester.enterText(
          find.widgetWithText(TextField, 'Porta externa (WAN)'),
          '8443/tcp',
        );
        await tester.enterText(
          find.widgetWithText(TextField, 'IP interno de destino'),
          '10.220.10.10',
        );
        await tester.pumpAndSettle();

        final submitFinder = find.widgetWithText(
          FilledButton,
          'Adicionar Port Forward',
        );
        final submitBtn = tester.widget<FilledButton>(submitFinder);
        if (submitBtn.onPressed != null) {
          await tester.ensureVisible(submitFinder);
          await tester.tap(submitFinder);
          await tester.pumpAndSettle();
        }

        expect(
          created,
          isNull,
          reason:
              'Porta externa inválida não pode ser aceita nem cair silenciosamente em port 443',
        );
      },
    );

    testWidgets(
      'RF-05: Editar regra com src group_ref no formulário avançado não descarta novo IP digitado',
      (tester) async {
        FirewallRule? edited;
        const ruleWithGroupRef = FirewallRule(
          id: '22222222-2222-4222-8222-222222222202',
          name: 'Permitir API 8080 Operacao',
          direction: 'input',
          srcZone: 'wan',
          src: FirewallAddressMatch(groupIds: <String>['grp_lab_ops']),
          service: FirewallServiceMatch(proto: 'tcp', ports: <String>['8080']),
          action: 'accept',
        );

        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Builder(
              builder: (context) => Scaffold(
                body: ElevatedButton(
                  onPressed: () async {
                    edited = await showFirewallRuleFormSheet(
                      context: context,
                      initial: ruleWithGroupRef,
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
          find.widgetWithText(TextField, 'Endereços de origem (vírgula)'),
          '10.220.20.99',
        );
        await tester.tap(
          find.widgetWithText(FilledButton, 'Salvar no rascunho'),
        );
        await tester.pumpAndSettle();

        expect(edited, isNotNull);
        final srcJson = edited!.toJson()['src'] as Map<String, dynamic>;
        expect(
          srcJson['kind'],
          'inline',
          reason:
              'Ao digitar IP explícito na origem, toJson() não pode manter group_ref antigo descartando a edição',
        );
        final entries = srcJson['entries'] as List<dynamic>;
        expect(entries, hasLength(1));
        expect((entries.first as Map<String, dynamic>)['ip'], '10.220.20.99');
      },
    );

    testWidgets(
      'RF-06: Desativar ManagementGuard em Regras só altera rascunho (não muta PUT /targets antes do apply)',
      (tester) async {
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
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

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

        expect(
          targetsNotifier.updateTargetConfigCalls,
          0,
          reason:
              'Desativar o ManagementGuard no rascunho não deve enviar PUT /targets antes do apply/confirm, evitando estado inconsistente ao descartar rascunho ou reverter',
        );
        expect(
          rulesetNotifier.state.forTarget(1).effective.managementGuard.enabled,
          isFalse,
        );
      },
    );

    testWidgets(
      'RF-07: Assistente Liberar Porta com "Qualquer lugar" não fixa srcZone="wan" quando não há zona wan',
      (tester) async {
        FirewallRule? created;
        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Builder(
              builder: (context) => Scaffold(
                body: ElevatedButton(
                  onPressed: () async {
                    // Alvo Debian/MikroTik sem zonas cadastradas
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

        final submitBtn = find.widgetWithText(
          FilledButton,
          'Adicionar ao rascunho',
        );
        await tester.ensureVisible(submitBtn);
        await tester.tap(submitBtn);
        await tester.pumpAndSettle();

        expect(created, isNotNull);
        expect(
          created!.srcZone,
          isNull,
          reason:
              'Escopo "Qualquer lugar (Internet)" sem zona wan declarada não pode emitir srcZone="wan" inexistente',
        );
      },
    );

    testWidgets(
      'RF-08: FirewallRulesPage com initialAction="drift" abre a seção de revisão/diff (não ignora o query param)',
      (tester) async {
        const target = FirewallTargetSummary(
          id: 1,
          name: 'openwrt-lab-fw',
          targetKind: FirewallTargetKind.openwrtDevice,
          driverKind: FirewallDriverKind.openwrtFw4,
          status: FirewallTargetStatus.drift,
          agentPermission: FirewallAgentPermission.write,
          canApply: true,
        );
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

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
                  child: FirewallRulesPage(initialAction: 'drift'),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(
          find.text('Ruleset nativo gerado'),
          findsOneWidget,
          reason:
              'Deep-link /firewall/rules?target=1&action=drift (usado por alertas config_drift) deve abrir o Modo Avançado na aba Ruleset gerado/diff',
        );
      },
    );
  });
}
