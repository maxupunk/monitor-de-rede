import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/pages/firewall_overview_page.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_apply_preview_sheet.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_basic_wizards.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_commit_confirm_banner.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_drift_banner.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_reputation_feeds_card.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

Widget _wrapApp(Widget child, {List<dynamic> overrides = const <dynamic>[]}) {
  return ProviderScope(
    overrides: overrides.cast(),
    child: MaterialApp(
      theme: AppTheme.light(),
      home: Scaffold(body: SingleChildScrollView(child: child)),
    ),
  );
}

class _FakeAuthNotifier extends AuthNotifier {
  _FakeAuthNotifier(this._initial);
  final AuthState _initial;

  @override
  AuthState build() => _initial;
}

class _FakeThreatsNotifier extends FirewallThreatsNotifier {
  _FakeThreatsNotifier(this._initial);
  final FirewallThreatsState _initial;

  @override
  FirewallThreatsState build() => _initial;

  @override
  Future<void> fetchReputationFeeds() async {}

  @override
  Future<void> fetchGeoIpStatus() async {}
}

class _FakeTargetsNotifier extends FirewallTargetsNotifier {
  _FakeTargetsNotifier(this._initial);
  final FirewallTargetsState _initial;

  @override
  FirewallTargetsState build() => _initial;

  @override
  Future<void> fetchTargets({int? preferredTargetId}) async {}
}

void main() {
  testWidgets(
    'FirewallCommitConfirmBanner ancora contagem em remainingSecs sem Timer.periodic',
    (tester) async {
      var confirmed = false;
      var rolledBack = false;

      await tester.pumpWidget(
        _wrapApp(
          FirewallCommitConfirmBanner(
            targetName: 'gw-matriz',
            pendingTx: const FirewallPendingTx(
              transactionId: 'tx-1',
              revisionId: 4,
              confirmDeadline:
                  '2020-01-01T00:00:00Z', // Data no passado prova imunidade a clock skew!
              remainingSecs: 45,
              serverNow: '2026-12-30T22:00:00Z',
              previousRevisionVersion: 3,
            ),
            canManage: true,
            busy: false,
            onConfirm: () => confirmed = true,
            onRollback: () => rolledBack = true,
          ),
        ),
      );

      expect(find.textContaining('45 s'), findsOneWidget);
      await tester.pump(const Duration(seconds: 2));
      expect(find.textContaining('43 s'), findsOneWidget);

      await tester.tap(find.text('Confirmar alterações'));
      expect(confirmed, isTrue);
      await tester.tap(find.text('Reverter agora'));
      expect(rolledBack, isTrue);
    },
  );

  testWidgets(
    'FirewallApplyPreviewSheet bloqueia aplicar quando há blockers ou simulação de operator',
    (tester) async {
      const target = FirewallTargetSummary(
        id: 1,
        name: 'app-prod-01',
        targetKind: FirewallTargetKind.linuxAgent,
        driverKind: FirewallDriverKind.debianNftables,
        status: FirewallTargetStatus.synced,
        agentPermission: FirewallAgentPermission.write,
        canApply: true,
      );
      const blockedPlan = FirewallApplyPlan(
        targetId: 1,
        baseStateHash: 'abc',
        desiredHash: 'def',
        blockers: <DriverDiagnostic>[
          DriverDiagnostic(
            code: 'management_guard_violation',
            severity: 'error',
            message: 'Regra bloqueia a porta SSH 22.',
          ),
        ],
        dryRun: FirewallDryRunResult(ok: true, nativeValidated: true),
      );

      await tester.pumpWidget(
        _wrapApp(
          Builder(
            builder: (ctx) => ElevatedButton(
              onPressed: () => showFirewallApplyPreviewSheet(
                context: ctx,
                target: target,
                plan: blockedPlan,
                canAdminApply: true,
              ),
              child: const Text('Abrir'),
            ),
          ),
        ),
      );

      await tester.tap(find.text('Abrir'));
      await tester.pumpAndSettle();

      expect(
        find.textContaining('Proteção Anti-Lockout ativa'),
        findsOneWidget,
      );
      final applyBtn = tester.widget<FilledButton>(
        find.widgetWithText(FilledButton, 'Aplicar com segurança (60s)'),
      );
      expect(applyBtn.onPressed, isNull);
    },
  );

  testWidgets(
    'FirewallTargetAlertsBanner exibe orientação para agent_isolated_netns e no_permission',
    (tester) async {
      const isolated = FirewallTargetSummary(
        id: 1,
        name: 'srv-bridge',
        targetKind: FirewallTargetKind.linuxAgent,
        driverKind: FirewallDriverKind.debianNftables,
        status: FirewallTargetStatus.error,
        agentPermission: FirewallAgentPermission.write,
        unmanagedWarning: FirewallUnmanagedWarning(
          code: 'agent_isolated_netns',
          severity: 'error',
          message: 'Container bridge isolado.',
        ),
      );

      await tester.pumpWidget(
        _wrapApp(
          const FirewallTargetAlertsBanner(
            target: isolated,
            canAdmin: true,
            busy: false,
          ),
        ),
      );
      expect(find.textContaining('agent_isolated_netns'), findsOneWidget);
      expect(find.textContaining('CAP_NET_ADMIN'), findsWidgets);

      const noPerm = FirewallTargetSummary(
        id: 2,
        name: 'srv-noperm',
        targetKind: FirewallTargetKind.linuxAgent,
        driverKind: FirewallDriverKind.debianNftables,
        status: FirewallTargetStatus.noPermission,
        agentPermission: FirewallAgentPermission.none,
      );
      await tester.pumpWidget(
        _wrapApp(
          const FirewallTargetAlertsBanner(
            target: noPerm,
            canAdmin: true,
            busy: false,
          ),
        ),
      );
      expect(find.textContaining('firewall_read'), findsWidgets);
      expect(find.textContaining('AGENT_ALLOW='), findsOneWidget);
    },
  );

  testWidgets(
    'FirewallReputationFeedsCard exibe atribuição DB-IP CC BY 4.0 e feeds',
    (tester) async {
      await tester.pumpWidget(
        _wrapApp(
          const FirewallReputationFeedsCard(),
          overrides: [
            authProvider.overrideWith(
              () => _FakeAuthNotifier(
                const AuthState(
                  token: 'tok',
                  user: AuthUser(
                    id: 1,
                    fullName: 'Admin',
                    email: 'admin@local',
                    role: UserRole.admin,
                  ),
                ),
              ),
            ),
            firewallThreatsProvider.overrideWith(
              () => _FakeThreatsNotifier(
                const FirewallThreatsState(
                  geoipStatus: FirewallGeoIpStatus(
                    enabled: true,
                    available: true,
                  ),
                  reputationFeeds: <FirewallReputationFeed>[
                    FirewallReputationFeed(
                      id: 1,
                      slug: 'spamhaus_drop',
                      name: 'Spamhaus DROP',
                      url: 'https://www.spamhaus.org/drop/drop.txt',
                      enabled: true,
                      entriesCount: 1420,
                    ),
                  ],
                ),
              ),
            ),
          ],
        ),
      );
      await tester.pumpAndSettle();

      expect(find.textContaining('DB-IP (CC BY 4.0)'), findsOneWidget);
      expect(find.text('Spamhaus DROP'), findsOneWidget);
      expect(find.text('1,4 mil entradas'), findsOneWidget);
    },
  );

  testWidgets(
    'FirewallOverviewPage mostra 3 ChoiceCards no estado vazio para admin',
    (tester) async {
      await tester.pumpWidget(
        _wrapApp(
          const FirewallOverviewPage(),
          overrides: [
            authProvider.overrideWith(
              () => _FakeAuthNotifier(
                const AuthState(
                  token: 'tok',
                  user: AuthUser(
                    id: 1,
                    fullName: 'Admin',
                    email: 'admin@local',
                    role: UserRole.admin,
                  ),
                ),
              ),
            ),
            firewallTargetsProvider.overrideWith(
              () => _FakeTargetsNotifier(
                const FirewallTargetsState(loaded: true),
              ),
            ),
          ],
        ),
      );
      await tester.pumpAndSettle();

      expect(find.text('Servidor Linux (Debian)'), findsOneWidget);
      expect(find.text('Roteador OpenWrt (fw4)'), findsOneWidget);
      expect(find.text('Roteador MikroTik (RouterOS)'), findsOneWidget);
    },
  );

  testWidgets(
    'F-07: FirewallApplyPreviewSheet exige digitar nome do alvo quando ManagementGuard está desativado',
    (tester) async {
      const target = FirewallTargetSummary(
        id: 1,
        name: 'srv-prod',
        targetKind: FirewallTargetKind.linuxAgent,
        driverKind: FirewallDriverKind.debianNftables,
        status: FirewallTargetStatus.synced,
        agentPermission: FirewallAgentPermission.write,
        canApply: true,
        managementGuardEnabled: false,
      );
      const plan = FirewallApplyPlan(
        targetId: 1,
        baseStateHash: 'abc',
        desiredHash: 'def',
        managementGuardSummary: ManagementGuardSummary(enabled: false),
        dryRun: FirewallDryRunResult(ok: true, nativeValidated: true),
      );

      FirewallApplyConfirmation? result;
      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.light(),
          home: Scaffold(
            body: Builder(
              builder: (context) => ElevatedButton(
                onPressed: () async {
                  result = await showFirewallApplyPreviewSheet(
                    context: context,
                    target: target,
                    plan: plan,
                    canAdminApply: true,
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

      // Sem marcar checkbox e digitar o nome do alvo, o botão fica desabilitado.
      final applyBtnFinder = find.widgetWithText(
        FilledButton,
        'Aplicar com segurança (60s)',
      );
      expect(tester.widget<FilledButton>(applyBtnFinder).onPressed, isNull);

      await tester.tap(find.byType(CheckboxListTile));
      await tester.pump();
      expect(tester.widget<FilledButton>(applyBtnFinder).onPressed, isNull);

      await tester.enterText(find.byType(TextField).first, 'srv-prod');
      await tester.pump();
      expect(tester.widget<FilledButton>(applyBtnFinder).onPressed, isNotNull);

      await tester.ensureVisible(applyBtnFinder);
      await tester.tap(applyBtnFinder);
      await tester.pumpAndSettle();

      expect(result?.confirmDisableGuardTargetName, 'srv-prod');
    },
  );

  testWidgets(
    'F-12: showAllowPortWizardSheet preenche porta e protocolo recebidos da URL',
    (tester) async {
      FirewallRule? created;
      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.light(),
          home: Scaffold(
            body: Builder(
              builder: (context) => ElevatedButton(
                onPressed: () async {
                  created = await showAllowPortWizardSheet(
                    context: context,
                    zones: const <FirewallZone>[],
                    presetService: 'allow-port',
                    initialPort: '8080',
                    initialProto: 'udp',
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

      expect(find.text('8080'), findsWidgets);
      final addBtn = find.widgetWithText(FilledButton, 'Adicionar ao rascunho');
      await tester.ensureVisible(addBtn);
      await tester.tap(addBtn);
      await tester.pumpAndSettle();

      expect(created?.service.proto, 'udp');
      expect(created?.service.ports, <String>['8080']);
    },
  );

  testWidgets(
    'F-13: FirewallTargetAlertsBanner oculta probe/inspect para não-admin',
    (tester) async {
      const driftTarget = FirewallTargetSummary(
        id: 5,
        name: 'gw-openwrt',
        targetKind: FirewallTargetKind.openwrtDevice,
        driverKind: FirewallDriverKind.openwrtFw4,
        status: FirewallTargetStatus.drift,
      );

      await tester.pumpWidget(
        _wrapApp(
          FirewallTargetAlertsBanner(
            target: driftTarget,
            canAdmin: false,
            busy: false,
            onInspect: () {},
            onProbe: () {},
          ),
        ),
      );
      expect(find.text('Inspecionar agora'), findsNothing);
      expect(find.text('Verificar novamente'), findsNothing);
    },
  );
}
