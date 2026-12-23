import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/features/core/presentation/device_tabs/device_core_tabs.dart';
import 'package:netmonitor_app/features/network/pages/probes_page.dart';

import 'support/fake_core_api.dart';

Map<String, dynamic> _monitor(int id, int deviceId, String status) =>
    <String, dynamic>{
      'id': id,
      'deviceId': deviceId,
      'name': 'Monitor $id',
      'type': 'ping',
      'target': '127.0.0.1',
      'status': status,
      'enabled': true,
      'intervalSeconds': 60,
    };

Widget _tab(String id, {int deviceId = 2}) => Builder(
  builder: (context) => buildCoreDeviceDetailTabs()
      .firstWhere((t) => t.id == id)
      .builder(context, deviceId),
);

Map<String, dynamic> _probe(int id, String name, String status) =>
    <String, dynamic>{'id': id, 'name': name, 'status': status};

void main() {
  testWidgets('aba de monitores acompanha o resultado que chega', (
    tester,
  ) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors': (_) => <Object>[
          _monitor(1, 2, 'up'),
          _monitor(5, 9, 'up'),
        ],
      }),
    );
    await pumpCore(tester, container, _tab('monitors'));
    expect(find.text('Monitor 1'), findsOneWidget);
    expect(find.text('Monitor 5'), findsNothing);
    expect(find.text('Online'), findsOneWidget);
    emitSse(container, 'monitor:result', const <String, dynamic>{
      'monitorId': 1,
      'resultId': 77,
      'status': 'down',
    });
    await tester.pumpAndSettle();
    expect(find.text('Fora do ar'), findsOneWidget);
  });

  testWidgets('falha ao ler os monitores não vira "nenhum vinculado"', (
    tester,
  ) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors': (_) => const FakeFailure('Banco fora'),
      }),
    );
    await pumpCore(tester, container, _tab('monitors'));
    expect(find.text('Nenhum monitor vinculado'), findsNothing);
    expect(find.textContaining('Banco fora'), findsOneWidget);
  });

  testWidgets('regra de um monitor não aparece como global nem em código', (
    tester,
  ) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors': (_) => <Object>[_monitor(1, 2, 'up')],
        'GET /alert-rules': (_) => <Object>[
          <String, dynamic>{
            'id': 3,
            'name': 'Queda',
            'type': 'monitor_status',
            'monitorId': 1,
            'severity': 'critical',
            'durationSeconds': 0,
            'isEnabled': true,
            'condition': <String, dynamic>{
              'field': 'status',
              'operator': 'eq',
              'value': 'down',
            },
          },
        ],
      }),
    );
    await pumpCore(tester, container, _tab('rules'));
    expect(find.textContaining('Global'), findsNothing);
    expect(find.textContaining('Monitor 1'), findsOneWidget);
    expect(find.textContaining('status eq down'), findsNothing);
  });

  testWidgets('falha ao ler as regras aparece', (tester) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors': (_) => <Object>[],
        'GET /alert-rules': (_) => const FakeFailure('Sem banco'),
      }),
    );
    await pumpCore(tester, container, _tab('rules'));
    expect(find.text('Nenhuma regra de alerta'), findsNothing);
    expect(find.textContaining('Sem banco'), findsOneWidget);
  });

  testWidgets('sonda parada não "respondeu com sucesso"', (tester) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /probes': (_) => <Object>[_probe(1, 'Filial', 'offline')],
        'POST /probes/1/test': (_) => <String, dynamic>{
          'message': "O probe 'Filial' parou de responder",
          'alive': false,
        },
      }),
    );
    await pumpCore(tester, container, const ProbesPage());
    await tester.tap(find.text('Testar'));
    await tester.pumpAndSettle();
    expect(find.textContaining('sucesso'), findsNothing);
    expect(find.textContaining('parou de responder'), findsOneWidget);
  });

  testWidgets('revogar que falhou diz o motivo', (tester) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /probes': (_) => <Object>[_probe(1, 'Filial', 'online')],
        'POST /probes/1/revoke': (_) => const FakeFailure('Sem permissão'),
      }),
    );
    await pumpCore(tester, container, const ProbesPage());
    await tester.tap(find.text('Revogar'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Revogar').last);
    await tester.pumpAndSettle();
    expect(find.textContaining('Sem permissão'), findsOneWidget);
  });

  testWidgets('filtro sem resultado não diz que não há sonda', (tester) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /probes': (_) => <Object>[_probe(1, 'Filial', 'busy')],
      }),
    );
    await pumpCore(tester, container, const ProbesPage());
    // Ocupada está de pé: conta como online.
    expect(find.text('Online (1)'), findsOneWidget);
    expect(find.text('Ocupada'), findsOneWidget);
    await tester.tap(find.text('Offline (0)'));
    await tester.pumpAndSettle();
    expect(find.text('Nenhuma sonda registrada'), findsNothing);
    await tester.tap(find.text('Limpar filtros'));
    await tester.pumpAndSettle();
    expect(find.text('Filial'), findsOneWidget);
  });
}
