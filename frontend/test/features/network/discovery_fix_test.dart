import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/features/network/pages/discovery_page.dart';
import 'package:netmonitor_app/features/network/providers/devices_provider.dart';
import 'package:netmonitor_app/features/network/providers/sites_networks_provider.dart';

import 'support/fake_api.dart';

const Map<String, dynamic> _network = <String, dynamic>{
  'id': 7,
  'name': 'LAN',
  'cidr': '192.0.2.0/24',
};

FakeApi _api([Map<String, FakeHandler> extra = const <String, FakeHandler>{}]) {
  return FakeApi(<String, FakeHandler>{
    'GET /networks': (_) => <Object>[_network],
    'GET /devices': (_) => <Object>[],
    'GET /discovery/runs': (_) => <Object>[],
    'GET /discovery/environment': (_) => <String, dynamic>{},
    'GET /discovery/conflicts': (_) => <Object>[],
    ...extra,
  });
}

Map<String, dynamic> _scan({
  String status = 'completed',
  String phase = 'identify',
  List<String> ips = const <String>['192.0.2.10', '192.0.2.11'],
}) => <String, dynamic>{
  'runId': 1,
  'networkId': 7,
  'status': status,
  'phase': phase,
  'progressCurrent': 3,
  'progressTotal': 9,
  'hosts': <Object>[
    for (final ip in ips) <String, dynamic>{'ipAddress': ip},
  ],
  'logs': <Object>[],
};

void _emit(ProviderContainer c, Map<String, dynamic> data) =>
    c.read(discoveryProvider.notifier).applyScanSnapshot(data);

void main() {
  testWidgets('a fase da varredura aparece em português', (tester) async {
    final c = await pumpWithApi(tester, _api(), const DiscoveryPage());
    for (final phase in <String>['sweep', 'identify', 'probe', 'nova_fase']) {
      _emit(c, _scan(status: 'running', phase: phase));
      await tester.pump();
      expect(find.textContaining(phase), findsNothing, reason: phase);
    }
  });

  testWidgets('ao iniciar não mostra "idle"', (tester) async {
    final gate = Completer<Object?>();
    await pumpWithApi(
      tester,
      _api(<String, FakeHandler>{'POST /discovery/scan': (_) => gate.future}),
      const DiscoveryPage(),
    );
    await tester.tap(find.text('Iniciar varredura'));
    await tester.pump();
    expect(find.textContaining('idle'), findsNothing);
    expect(find.textContaining('Iniciando'), findsOneWidget);
    gate.complete(<String, dynamic>{'runId': 1});
    await tester.pump(const Duration(milliseconds: 50));
  });

  testWidgets('adoção em lote conta as falhas e diz o motivo', (tester) async {
    final c = await pumpWithApi(
      tester,
      _api(<String, FakeHandler>{
        'POST /devices': (call) => call.json['ipAddress'] == '192.0.2.10'
            ? <String, dynamic>{
                'id': 1,
                'name': '192.0.2.10',
                'ipAddress': '192.0.2.10',
                'networkId': 7,
              }
            : const FakeFailure(409, <String, dynamic>{
                'message': 'Este IP já está em uso nesta rede.',
              }),
      }),
      const DiscoveryPage(),
    );
    _emit(c, _scan());
    await tester.pumpAndSettle();
    await tester.tap(find.text('Adotar em lote (2)'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Selecionar todos'));
    await tester.pump();
    await tester.tap(find.text('Adotar selecionados'));
    await tester.pumpAndSettle();
    expect(find.textContaining('1 de 2'), findsOneWidget);
    expect(
      find.textContaining('Este IP já está em uso nesta rede.'),
      findsWidgets,
    );
  });

  testWidgets('durante a adoção em lote o botão não aceita outro toque', (
    tester,
  ) async {
    final gate = Completer<Object?>();
    final c = await pumpWithApi(
      tester,
      _api(<String, FakeHandler>{'POST /devices': (_) => gate.future}),
      const DiscoveryPage(),
    );
    _emit(c, _scan());
    await tester.pumpAndSettle();
    await tester.tap(find.text('Adotar em lote (2)'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Selecionar todos'));
    await tester.pump();
    await tester.tap(find.text('Adotar selecionados'));
    await tester.pump(const Duration(milliseconds: 600));
    expect(find.textContaining('Adotando'), findsOneWidget);
    expect(find.text('Adotar em lote (2)'), findsNothing);
    gate.complete(<String, dynamic>{'id': 1, 'name': 'x'});
    await tester.pumpAndSettle();
  });

  testWidgets('sem rede cadastrada, leva a cadastrar uma', (tester) async {
    await pumpWithApi(
      tester,
      _api(<String, FakeHandler>{'GET /networks': (_) => <Object>[]}),
      const DiscoveryPage(),
    );
    expect(find.text('Cadastrar rede IP'), findsOneWidget);
  });

  testWidgets('falha ao buscar conflitos não vira "nenhum conflito"', (
    tester,
  ) async {
    await pumpWithApi(
      tester,
      _api(<String, FakeHandler>{
        'GET /discovery/conflicts': (_) =>
            const FakeFailure(500, <String, dynamic>{'message': 'quebrou'}),
      }),
      const DiscoveryPage(),
    );
    await tester.tap(find.text('Conflitos').last);
    await tester.pumpAndSettle();
    expect(find.textContaining('Nenhum conflito'), findsNothing);
    expect(find.text('Tentar novamente'), findsOneWidget);
  });

  testWidgets('tipo de conflito e status do histórico em português', (
    tester,
  ) async {
    await pumpWithApi(
      tester,
      _api(<String, FakeHandler>{
        'GET /discovery/runs': (_) => <Object>[
          <String, dynamic>{'id': 1, 'networkId': 7, 'status': 'completed'},
          <String, dynamic>{'id': 2, 'networkId': 7, 'status': 'cancelled'},
        ],
        'GET /discovery/conflicts': (_) => <Object>[
          for (final type in <String>[
            'ipCollision',
            'macDuplicated',
            'deviceMacMismatch',
          ])
            <String, dynamic>{
              'id': type,
              'conflictType': type,
              'ipAddress': '192.0.2.1',
              'macAddresses': <String>['02:00:00:00:00:01'],
            },
        ],
      }),
      const DiscoveryPage(),
    );
    await tester.tap(find.text('Histórico'));
    await tester.pumpAndSettle();
    expect(find.text('Concluída'), findsOneWidget);
    expect(find.text('Cancelada'), findsOneWidget);
    await tester.tap(find.text('Conflitos').last);
    await tester.pumpAndSettle();
    expect(find.text('IP repetido'), findsOneWidget);
    expect(find.text('MAC repetido'), findsOneWidget);
    expect(find.text('MAC trocado'), findsOneWidget);
  });

  testWidgets('sem a lista de dispositivos, avisa que "novos" pode errar', (
    tester,
  ) async {
    final c = await pumpWithApi(
      tester,
      _api(<String, FakeHandler>{
        'GET /devices': (_) =>
            const FakeFailure(500, <String, dynamic>{'message': 'quebrou'}),
      }),
      const DiscoveryPage(),
    );
    _emit(c, _scan());
    await tester.pumpAndSettle();
    expect(find.textContaining('já estão cadastrados'), findsOneWidget);
  });

  testWidgets('mesmo IP em outra rede não conta como gerenciado', (
    tester,
  ) async {
    final c = await pumpWithApi(
      tester,
      _api(<String, FakeHandler>{
        'GET /devices': (_) => <Object>[
          <String, dynamic>{
            'id': 9,
            'name': 'De outra rede',
            'ipAddress': '192.0.2.10',
            'networkId': 99,
          },
          <String, dynamic>{
            'id': 10,
            'name': 'Desta rede',
            'ipAddress': '192.0.2.11',
            'networkId': 7,
          },
        ],
      }),
      const DiscoveryPage(),
    );
    expect(c.read(devicesProvider).items, hasLength(2));
    _emit(c, _scan());
    await tester.pumpAndSettle();
    expect(find.text('Novos (1)'), findsOneWidget);
    expect(find.text('Gerenciados (1)'), findsOneWidget);
  });
}
