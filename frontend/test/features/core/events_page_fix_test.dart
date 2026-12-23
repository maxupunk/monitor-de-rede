import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/core/models/event_models.dart';
import 'package:netmonitor_app/features/core/presentation/events/events_page.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

import 'support/fake_core_api.dart';

Map<String, dynamic> _alert(int id, String status, String title) =>
    <String, dynamic>{
      'id': id,
      'deviceId': 3,
      'monitorId': 9,
      'status': status,
      'severity': 'critical',
      'title': title,
      'message': 'Sem resposta',
      'data': <String, dynamic>{'observed': 1},
      'createdAt': '2026-12-01T10:00:00Z',
    };

Map<String, dynamic> _page(List<Object> data, {int page = 1, int last = 1}) =>
    <String, dynamic>{
      'data': data,
      'meta': <String, dynamic>{
        'total': data.length * last,
        'perPage': 50,
        'currentPage': page,
        'lastPage': last,
      },
    };

void main() {
  test('estado desconhecido não aparece como saudável', () {
    for (final type in <String>['monitor:result', 'device:status']) {
      final p = EventPresentation.describe(type, <String, dynamic>{
        'name': 'Roteador',
        'status': 'unknown',
      });
      expect(p.tone, isNot(SemanticTone.success), reason: type);
    }
  });

  test('o resumo do dispositivo diz o estado', () {
    final p = EventPresentation.describe('device:status', <String, dynamic>{
      'name': 'Roteador',
      'status': 'offline',
    });
    expect(p.summary, 'Roteador: Offline');
    expect(p.tone, SemanticTone.error);
  });

  test('o resultado de um monitor fala do monitor, não do equipamento', () {
    final p = EventPresentation.describe('monitor:result', <String, dynamic>{
      'name': 'Ping do link',
      'deviceName': 'Roteador',
      'status': 'down',
    });
    expect(p.summary, 'Ping do link: Fora do ar');
  });

  test('os tipos que a central publica têm nome legível', () {
    for (final type in <String>[
      'alert:updated',
      'alert_rule:created',
      'interface:status_change',
      'interface:speed_downgrade',
      'vpn:peer_status_change',
      'discovery:completed',
      'discovery:failed',
      'probe:status',
      'deploys:run',
      'storages:updated',
      'user:access_updated',
      'plugin:apps_changed',
      'link_test:updated',
      'tipo:novo',
    ]) {
      final p = EventPresentation.describe(type, const <String, dynamic>{});
      expect(p.label, isNot(contains(':')), reason: type);
      expect(p.summary, isNot(contains(':')), reason: type);
    }
  });

  testWidgets('histórico mostra a situação do alerta e leva ao monitor', (
    tester,
  ) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /events': (_) => _page(<Object>[
          _alert(1, 'resolved', 'Link principal'),
          _alert(2, 'active', 'Servidor'),
        ]),
      }),
    );
    await pumpCore(tester, container, const EventsPage());
    await tester.tap(find.textContaining('Histórico').first);
    await tester.pumpAndSettle();
    expect(find.textContaining('Alerta resolvido'), findsOneWidget);
    expect(find.textContaining('Alerta disparado'), findsOneWidget);
    await tester.tap(find.text('Link principal'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Abrir monitor'));
    await tester.pumpAndSettle();
    expect(find.text('rota /monitors/9'), findsOneWidget);
  });

  testWidgets('a busca vale também para o histórico', (tester) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /events': (_) => _page(<Object>[
          _alert(1, 'resolved', 'Link principal'),
          _alert(2, 'active', 'Servidor'),
        ]),
      }),
    );
    await pumpCore(tester, container, const EventsPage());
    await tester.tap(find.textContaining('Histórico').first);
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextField).first, 'servidor');
    await tester.pumpAndSettle();
    expect(find.text('Link principal'), findsNothing);
    expect(find.text('Servidor'), findsOneWidget);
    await tester.enterText(find.byType(TextField).first, 'nada disso');
    await tester.pumpAndSettle();
    await tester.tap(find.text('Limpar filtros'));
    await tester.pumpAndSettle();
    expect(find.text('Link principal'), findsOneWidget);
  });

  testWidgets('falha ao carregar mais aparece e pode ser repetida', (
    tester,
  ) async {
    var fail = true;
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /events': (call) {
          if ('${call.query['page']}' == '1') {
            return _page(<Object>[_alert(1, 'active', 'Primeiro')], last: 2);
          }
          return fail
              ? const FakeFailure('Banco ocupado')
              : _page(
                  <Object>[_alert(2, 'active', 'Segundo')],
                  page: 2,
                  last: 2,
                );
        },
      }),
    );
    await pumpCore(tester, container, const EventsPage());
    await tester.tap(find.textContaining('Histórico').first);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Carregar mais eventos'));
    await tester.pumpAndSettle(const Duration(seconds: 2));
    expect(find.textContaining('Banco ocupado'), findsOneWidget);
    fail = false;
    await tester.tap(find.text('Tentar novamente'));
    await tester.pumpAndSettle();
    expect(find.text('Segundo'), findsOneWidget);
    expect(find.text('Primeiro'), findsOneWidget);
  });

  testWidgets('limpar a tela não esconde evento novo com relógio adiantado', (
    tester,
  ) async {
    final container = coreContainer(FakeCoreApi(const {}));
    await pumpCore(tester, container, const EventsPage());
    emitSse(container, 'device:updated', const <String, dynamic>{
      'name': 'Antigo',
    });
    await tester.pumpAndSettle();
    await tester.tap(find.text('Limpar tela'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Antigo'), findsNothing);
    // Os dois com a hora do servidor, atrás da deste aparelho.
    emitSse(container, 'device:updated', const <String, dynamic>{
      'name': 'Novo',
    });
    await tester.pumpAndSettle();
    expect(find.textContaining('Novo'), findsOneWidget);
    expect(find.textContaining('Antigo'), findsNothing);
  });

  testWidgets('pausado, a tela diz quantos eventos chegaram', (tester) async {
    final container = coreContainer(FakeCoreApi(const {}));
    await pumpCore(tester, container, const EventsPage());
    await tester.tap(find.text('Pausar'));
    await tester.pumpAndSettle();
    emitSse(container, 'device:updated', const <String, dynamic>{'name': 'A'});
    emitSse(container, 'device:updated', const <String, dynamic>{'name': 'B'});
    await tester.pumpAndSettle();
    expect(find.text('Retomar (2 novos)'), findsOneWidget);
  });
}
