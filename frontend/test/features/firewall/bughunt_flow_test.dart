import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_apply_preview_sheet.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_basic_wizards.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_drift_banner.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_target_card.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _FixedAuthNotifier extends AuthNotifier {
  _FixedAuthNotifier(this._initial);
  final AuthState _initial;

  @override
  AuthState build() => _initial;
}

AuthState _authWithRole(UserRole role) => AuthState(
  user: AuthUser(
    id: 1,
    email: '${role.id}@local',
    fullName: role.id,
    role: role,
  ),
);

void main() {
  group('Contratos ponta a ponta Firewall (F-07..F-14)', () {
    test(
      'F-08: FirewallConnectionsPage lê PaginationMeta (currentPage/perPage)',
      () {
        // Envelope exato de backend/crates/core/src/shared/pagination.rs
        final page2 = FirewallConnectionsPage.fromJson(<String, dynamic>{
          'data': const <Map<String, dynamic>>[],
          'meta': <String, dynamic>{
            'total': 75,
            'perPage': 50,
            'currentPage': 2,
            'lastPage': 2,
            'firstPage': 1,
          },
        });
        expect(page2.page, 2);
        expect(page2.limit, 50);
        expect(page2.total, 75);
        expect(page2.hasMore, isFalse);

        final page1 = FirewallConnectionsPage.fromJson(<String, dynamic>{
          'data': const <Map<String, dynamic>>[],
          'meta': <String, dynamic>{
            'total': 75,
            'perPage': 25,
            'currentPage': 1,
            'lastPage': 3,
          },
        });
        expect(page1.page, 1);
        expect(page1.limit, 25);
        expect(page1.hasMore, isTrue);
      },
    );

    test(
      'F-09: FirewallThreatNotice lê detectedAt e alertEventId do SSE Rust',
      () {
        // Payload exato de ThreatDetectedEventDto (detection/types.rs)
        final notice = FirewallThreatNotice.fromJson(<String, dynamic>{
          'targetId': 9,
          'threatKind': 'port_scan',
          'severity': 'warning',
          'sourceIp': '185.220.101.4',
          'destIp': '198.51.100.1',
          'destPort': 22,
          'alertEventId': 442,
          'detectedAt': '2026-12-31T02:00:00Z',
        });
        expect(notice.targetId, 9);
        expect(notice.occurredAt, '2026-12-31T02:00:00Z');
        expect(notice.alertEventId, 442);
      },
    );

    test(
      'F-10: parseFirewallAddressEntries gera JSON compatível com AddressEntry Rust',
      () {
        final parsed = parseFirewallAddressEntries(
          '203.0.113.10, 10.8.0.0/24, AA:BB:CC:DD:EE:FF, br, 10.0.0.1-10.0.0.9, api.example.com',
        );
        expect(parsed.map((e) => e.toJson()).toList(), <Map<String, dynamic>>[
          <String, dynamic>{'kind': 'ip', 'ip': '203.0.113.10'},
          <String, dynamic>{'kind': 'cidr', 'cidr': '10.8.0.0/24'},
          <String, dynamic>{'kind': 'mac', 'mac': 'AA:BB:CC:DD:EE:FF'},
          <String, dynamic>{'kind': 'country', 'code': 'BR'},
          <String, dynamic>{
            'kind': 'range',
            'start': '10.0.0.1',
            'end': '10.0.0.9',
          },
          <String, dynamic>{'kind': 'fqdn', 'hostname': 'api.example.com'},
        ]);
      },
    );

    test(
      'F-13: SSE firewall:snapshot/target_updated respeita papel não-admin em canApply',
      () {
        final opContainer = ProviderContainer(
          overrides: [
            authProvider.overrideWith(
              () => _FixedAuthNotifier(_authWithRole(UserRole.operator)),
            ),
          ],
        );
        addTearDown(opContainer.dispose);

        opContainer.read(firewallTargetsProvider.notifier).applySnapshot(
          <String, dynamic>{
            'targets': <Map<String, dynamic>>[
              <String, dynamic>{
                'id': 1,
                'name': 'edge-01',
                'targetKind': 'linux_agent',
                'driverKind': 'debian_nftables',
                'status': 'synced',
                'agentPermission': 'write',
                'canApply': true,
              },
            ],
          },
        );
        expect(
          opContainer.read(firewallTargetsProvider).targets.single.canApply,
          isFalse,
        );

        opContainer.read(firewallTargetsProvider.notifier).applyTargetUpdated(
          <String, dynamic>{
            'target': <String, dynamic>{
              'id': 1,
              'name': 'edge-01',
              'targetKind': 'linux_agent',
              'driverKind': 'debian_nftables',
              'status': 'synced',
              'agentPermission': 'write',
              'canApply': true,
            },
          },
        );
        expect(
          opContainer.read(firewallTargetsProvider).targets.single.canApply,
          isFalse,
        );

        expect(diagnosticTone('blocker'), SemanticTone.error);
      },
    );

    testWidgets(
      'F-07: Prévia exige nome do alvo ao aplicar sem ManagementGuard',
      (tester) async {
        FirewallApplyConfirmation? result;
        const target = FirewallTargetSummary(
          id: 1,
          name: 'edge-matriz',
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
        );

        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Builder(
              builder: (context) => Scaffold(
                body: ElevatedButton(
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

        // Apenas marcar checkbox não libera o botão sem digitar o nome do alvo.
        await tester.tap(find.byType(CheckboxListTile));
        await tester.pumpAndSettle();
        final applyBtnFinder = find.widgetWithText(
          FilledButton,
          'Aplicar com segurança (60s)',
        );
        expect(tester.widget<FilledButton>(applyBtnFinder).onPressed, isNull);

        // Digitar o nome exato libera e devolve confirmDisableGuardTargetName.
        await tester.enterText(
          find.widgetWithText(
            TextField,
            'Digite "edge-matriz" para confirmar aplicação sem Anti-Lockout',
          ),
          'edge-matriz',
        );
        await tester.pumpAndSettle();
        expect(
          tester.widget<FilledButton>(applyBtnFinder).onPressed,
          isNotNull,
        );

        await tester.ensureVisible(applyBtnFinder);
        await tester.tap(applyBtnFinder);
        await tester.pumpAndSettle();

        expect(result, isNotNull);
        expect(result!.confirmDisableGuardTargetName, 'edge-matriz');
      },
    );

    testWidgets(
      'F-12: Assistente Liberar Porta respeita initialPort e initialProto',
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

        final submitBtn = find.widgetWithText(
          FilledButton,
          'Adicionar ao rascunho',
        );
        await tester.ensureVisible(submitBtn);
        await tester.tap(submitBtn);
        await tester.pumpAndSettle();

        expect(created, isNotNull);
        expect(created!.service.proto, 'udp');
        expect(created!.service.ports, <String>['8080']);
      },
    );

    testWidgets('F-13: Banner e Card ocultam probe/inspect para não-admin', (
      tester,
    ) async {
      const driftTarget = FirewallTargetSummary(
        id: 1,
        name: 'gw-01',
        targetKind: FirewallTargetKind.openwrtDevice,
        driverKind: FirewallDriverKind.openwrtFw4,
        status: FirewallTargetStatus.drift,
        agentPermission: FirewallAgentPermission.write,
        canApply: false,
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.light(),
          home: Scaffold(
            body: SingleChildScrollView(
              child: Column(
                children: <Widget>[
                  FirewallTargetAlertsBanner(
                    target: driftTarget,
                    canAdmin: false,
                    busy: false,
                    onInspect: () {},
                    onProbe: () {},
                  ),
                  FirewallTargetCard(
                    target: driftTarget,
                    canAdmin: false,
                    busy: false,
                    onOpenTraffic: () {},
                    onOpenRules: () {},
                    onOpenObjects: () {},
                    onOpenAlerts: () {},
                    onInspect: () {},
                    onImport: () {},
                    onDelete: () {},
                  ),
                ],
              ),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.text('Inspecionar agora'), findsNothing);
      expect(find.text('Verificar novamente'), findsNothing);
    });
  });
}
