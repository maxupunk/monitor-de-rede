import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/areas/areas_provider.dart';
import 'package:netmonitor_app/features/core/presentation/onboarding/initial_setup_dialog.dart';
import 'package:netmonitor_app/features/core/providers/onboarding_provider.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'support/fake_core_api.dart';

Map<String, dynamic> _areas({required bool vpn}) => <String, dynamic>{
  'areas': <Object>[
    for (final (id, enabled) in <(String, bool)>[
      ('core', true),
      ('network', true),
      ('servers', false),
      ('vpn', vpn),
    ])
      <String, dynamic>{
        'area': id,
        'title': id,
        'summary': '',
        'icon': '',
        'enabled': enabled,
        'optional': id != 'core',
      },
  ],
};

Map<String, dynamic> _status({required bool completed}) => <String, dynamic>{
  'completed': completed,
  'needsOnboarding': !completed,
  'intentChosen': completed,
  'sitesCount': completed ? 2 : 0,
  'networksCount': completed ? 3 : 0,
  'dnsServersCount': completed ? 4 : 0,
  'vpnConfigured': completed,
  'detectedLanIp': '192.168.0.5',
};

/// As rotas do assistente; [extra] sobrepõe.
FakeCoreApi _api({
  required bool completed,
  Map<String, Object? Function(FakeCall)> extra =
      const <String, Object? Function(FakeCall)>{},
}) => FakeCoreApi(<String, Object? Function(FakeCall)>{
  'GET /settings/onboarding': (_) => _status(completed: completed),
  'POST /settings/onboarding/intent': (_) => _areas(vpn: completed),
  'POST /settings/onboarding/complete': (_) => <String, dynamic>{
    'completed': true,
    'completedAt': '2026-12-23T10:00:00Z',
  },
  'GET /settings': (_) => <String, dynamic>{
    'defaultPingIntervalSeconds': 300,
    'autoDiscoveryEnabled': false,
  },
  'PUT /settings': (call) => call.body,
  'GET /server-addresses': (_) => <String, dynamic>{
    'data': <Object>[
      <String, dynamic>{
        'id': 'lan',
        'kind': 'lan',
        'label': 'Rede local',
        'value': '192.168.0.5',
        'detected': '192.168.0.5',
        'overridden': false,
      },
    ],
    'preferredId': null,
    'domainHttps': false,
  },
  'GET /vpn/preflight': (_) => <String, dynamic>{},
  'POST /sites': (_) => <String, dynamic>{'id': 7},
  'POST /snmp/credentials': (_) => <String, dynamic>{
    'id': 1,
    'name': 'Padrão (v2c)',
    'version': 'v2c',
    'isDefault': true,
  },
  ...extra,
});

Future<ProviderContainer> _open(WidgetTester tester, FakeCoreApi api) async {
  SharedPreferences.setMockInitialValues(<String, Object>{});
  final container = coreContainer(api);
  container.read(areasProvider.notifier).apply(_areas(vpn: true));
  await pumpCore(
    tester,
    container,
    Consumer(
      builder: (context, ref, _) => TextButton(
        onPressed: () => showInitialSetupWizard(context, ref),
        child: const Text('abrir'),
      ),
    ),
  );
  // Sem `await`: aqui o relógio só anda com `pump`, e a resposta nunca viria.
  unawaited(container.read(onboardingProvider.notifier).fetchStatus());
  await tester.pumpAndSettle();
  await tester.tap(find.text('abrir'));
  await tester.pumpAndSettle();
  return container;
}

/// Avança até [text] aparecer. Etapa que não anda falha, em vez de girar.
Future<void> _advanceTo(WidgetTester tester, String text) async {
  for (var i = 0; i < 15 && find.text(text).evaluate().isEmpty; i++) {
    await tester.tap(find.text('Avançar'));
    await tester.pumpAndSettle();
  }
  expect(find.text(text), findsOneWidget);
}

/// Avança até a revisão e conclui. A tela final tem animação contínua.
Future<void> _finish(WidgetTester tester) async {
  await _advanceTo(tester, 'Concluir configuração');
  await tester.tap(find.text('Concluir configuração'));
  for (var i = 0; i < 10; i++) {
    await tester.pump(const Duration(milliseconds: 100));
  }
}

void main() {
  testWidgets('reabrir e avançar não desfaz nada do que já existe', (
    tester,
  ) async {
    final api = _api(completed: true);
    await _open(tester, api);
    await tester.tap(find.text('Revisar a configuração'));
    await tester.pumpAndSettle();
    await _finish(tester);

    expect(
      api.to('POST /settings/onboarding/intent').single.body,
      <String, dynamic>{'network': true, 'servers': false, 'vpn': true},
      reason: 'as áreas ficam como estavam',
    );
    expect(api.to('PUT /settings').single.body, <String, dynamic>{
      'defaultPingIntervalSeconds': 300,
      'autoDiscoveryEnabled': false,
    });
    for (final key in <String>[
      'POST /snmp/credentials',
      'POST /sites',
      'POST /networks',
      'POST /dns/servers',
      'PUT /vpn/server',
      'PUT /server-addresses',
    ]) {
      expect(api.to(key), isEmpty, reason: key);
    }
    expect(find.text('Configuração concluída!'), findsOneWidget);
  });

  testWidgets('cadastro que falhou aparece na última etapa', (tester) async {
    final api = _api(
      completed: false,
      extra: <String, Object? Function(FakeCall)>{
        'GET /sites': (_) => <Object>[
          <String, dynamic>{'id': 9, 'name': 'matriz'},
        ],
        'POST /networks': (_) => const FakeFailure('CIDR inválido'),
      },
    );
    await _open(tester, api);
    await tester.tap(find.text('Começar do zero'));
    await tester.pumpAndSettle();
    await _finish(tester);

    expect(api.to('POST /sites'), isEmpty, reason: 'outra aba já criou');
    expect(
      (api.to('POST /networks').single.body! as Map<String, dynamic>)['siteId'],
      9,
    );
    expect(find.text('Configuração concluída com pendências'), findsOneWidget);
    expect(find.text('• Rede 192.168.1.0/24: CIDR inválido'), findsOneWidget);
  });

  testWidgets('sub-rede inválida não passa da etapa', (tester) async {
    await _open(tester, _api(completed: false));
    await tester.tap(find.text('Começar do zero'));
    await tester.pumpAndSettle();
    await _advanceTo(tester, 'Sub-rede CIDR');
    await tester.enterText(
      find.widgetWithText(TextField, 'Sub-rede CIDR'),
      '192.168.1',
    );
    await tester.tap(find.text('Avançar'));
    await tester.pumpAndSettle();
    expect(find.text('Etapa: Rede IP'), findsOneWidget);
    expect(
      find.text('Informe um bloco CIDR válido (ex.: 192.168.1.0/24).'),
      findsOneWidget,
    );
  });

  testWidgets('continuar depois fecha sem marcar como concluído', (
    tester,
  ) async {
    final api = _api(completed: false);
    await _open(tester, api);
    await tester.tap(find.text('Começar do zero'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Continuar depois'));
    await tester.pumpAndSettle();
    expect(find.text('Etapa: Áreas do sistema'), findsNothing);
    expect(api.to('POST /settings/onboarding/complete'), isEmpty);
  });
}
