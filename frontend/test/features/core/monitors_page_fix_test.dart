import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/core/presentation/monitors/monitor_detail_page.dart';
import 'package:netmonitor_app/features/core/presentation/monitors/monitors_page.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';

import 'support/fake_core_api.dart';

Map<String, dynamic> _monitor(
  int id, {
  String status = 'up',
  bool enabled = true,
  String type = 'ping',
  List<Object> results = const <Object>[],
}) => <String, dynamic>{
  'id': id,
  'name': 'Monitor $id',
  'type': type,
  'target': '127.0.0.1',
  'configuration': <String, dynamic>{'host': '127.0.0.1'},
  'intervalSeconds': 60,
  'status': status,
  'enabled': enabled,
  'latencyMs': 12.0,
  'lastRunAt': '2026-12-01T10:00:00Z',
  'recentResults': results,
};

Map<String, dynamic> _result(int id, String status, double? latency) =>
    <String, dynamic>{
      'id': id,
      'monitorId': 5,
      'status': status,
      'startedAt': '2026-12-01T10:0$id:00Z',
      'finishedAt': '2026-12-01T10:0$id:01Z',
      'latencyMs': latency,
      'message': 'resultado $id',
    };

Map<String, dynamic> _uptime(
  int hours, {
  double percent = 99,
  int total = 10,
  int unknown = 0,
}) => <String, dynamic>{
  'monitorId': 5,
  'hours': hours,
  'uptimePercentage': percent,
  'totalChecks': total,
  'upChecks': total - unknown,
  'downChecks': 0,
  'unknownChecks': unknown,
};

FakeCoreApi _detail(Map<String, Object? Function(FakeCall)> routes) =>
    FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /monitors/5': (_) => _monitor(5),
      'GET /monitors/5/uptime': (_) => _uptime(24),
      'GET /monitors/5/baseline': (_) => <String, dynamic>{},
      ...routes,
    });

void main() {
  group('lista', () {
    testWidgets('falha ao carregar aparece, em vez de "cadastre o primeiro"', (
      tester,
    ) async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors': (_) => const FakeFailure('Banco fora do ar'),
      });
      await pumpCore(tester, coreContainer(api), const MonitorsPage());
      expect(find.textContaining('Cadastre seu primeiro'), findsNothing);
      expect(find.textContaining('Banco fora do ar'), findsOneWidget);
    });

    testWidgets('monitor sem leitura é contado e filtrável', (tester) async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors': (_) => <Object>[
          _monitor(1),
          _monitor(2, status: 'unknown'),
          _monitor(3, enabled: false),
        ],
      });
      await pumpCore(tester, coreContainer(api), const MonitorsPage());
      expect(find.text('unknown'), findsNothing);
      expect(find.text('disabled'), findsNothing);
      await tester.tap(find.widgetWithText(KpiCard, 'Sem leitura'));
      await tester.pumpAndSettle();
      expect(find.text('Monitor 2'), findsOneWidget);
      expect(find.text('Monitor 1'), findsNothing);
    });

    testWidgets('pausar com falha avisa', (tester) async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors': (_) => <Object>[_monitor(1)],
        'POST /monitors/1/disable': (_) => const FakeFailure('Não deu'),
      });
      await pumpCore(tester, coreContainer(api), const MonitorsPage());
      await tester.tap(find.byTooltip('Pausar monitor'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Não deu'), findsOneWidget);
    });

    testWidgets('testar agora diz o resultado', (tester) async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors': (_) => <Object>[_monitor(1, status: 'down')],
        'POST /monitors/1/run': (_) => <String, dynamic>{},
      });
      await pumpCore(tester, coreContainer(api), const MonitorsPage());
      await tester.tap(find.byTooltip('Testar agora'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Verificação concluída'), findsOneWidget);
    });

    testWidgets('testar num agente não anuncia o resultado antigo', (
      tester,
    ) async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors': (_) => <Object>[_monitor(5)],
        'POST /monitors/5/run': (_) => <String, dynamic>{
          'message': 'enviada',
          'result': <String, dynamic>{
            'status': 'unknown',
            'data': <String, dynamic>{'reason': 'dispatched_to_probe'},
          },
        },
      });
      await pumpCore(tester, coreContainer(api), const MonitorsPage());
      await tester.tap(find.byTooltip('Testar agora'));
      await tester.pumpAndSettle();
      expect(find.textContaining('enviada ao agente'), findsOneWidget);
      expect(find.textContaining('Verificação concluída'), findsNothing);
    });

    testWidgets('excluir com falha avisa e mantém o monitor', (tester) async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors': (_) => <Object>[_monitor(1)],
        'DELETE /monitors/1': (_) => const FakeFailure('Em uso', status: 409),
      });
      await pumpCore(tester, coreContainer(api), const MonitorsPage());
      await tester.tap(find.byTooltip('Excluir monitor'));
      await tester.pumpAndSettle();
      await tester.tap(find.widgetWithText(FilledButton, 'Excluir'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Em uso'), findsOneWidget);
      expect(find.text('Monitor 1'), findsOneWidget);
    });
  });

  group('detalhe', () {
    testWidgets('sem verificações no período não mostra 100%', (tester) async {
      final api = _detail(<String, Object? Function(FakeCall)>{
        'GET /monitors/5/uptime': (_) =>
            _uptime(24, percent: 100, total: 4, unknown: 4),
      });
      await pumpCore(
        tester,
        coreContainer(api),
        const MonitorDetailPage(monitorId: 5),
      );
      expect(find.textContaining('100,0%'), findsNothing);
      expect(find.text('Sem verificações no período'), findsOneWidget);
    });

    testWidgets('falha no uptime não é coberta pelos últimos resultados', (
      tester,
    ) async {
      final api = _detail(<String, Object? Function(FakeCall)>{
        'GET /monitors/5': (_) => <String, dynamic>{
          ..._monitor(5),
          'stats': <String, dynamic>{
            'uptimePercentage': 97,
            'totalChecks': 30,
            'upChecks': 29,
          },
        },
        'GET /monitors/5/uptime': (_) => const FakeFailure('Sem histórico'),
      });
      await pumpCore(
        tester,
        coreContainer(api),
        const MonitorDetailPage(monitorId: 5),
      );
      expect(find.text('97,0%'), findsNothing);
      expect(find.textContaining('Sem histórico'), findsOneWidget);
    });

    testWidgets('trocar o período rápido fica com o último escolhido', (
      tester,
    ) async {
      final slow = Completer<Object?>();
      final api = _detail(<String, Object? Function(FakeCall)>{
        'GET /monitors/5/uptime': (call) => switch (call.query['hours']) {
          168 => slow.future,
          720 => _uptime(720, percent: 77),
          _ => _uptime(24),
        },
      });
      await pumpCore(
        tester,
        coreContainer(api),
        const MonitorDetailPage(monitorId: 5),
      );
      await tester.tap(find.text('7d'));
      await tester.pump(const Duration(milliseconds: 50));
      await tester.tap(find.text('30d'));
      await tester.pumpAndSettle();
      slow.complete(_uptime(168, percent: 55));
      await tester.pumpAndSettle();
      expect(find.text('77,0%'), findsOneWidget);
      expect(find.text('55,0%'), findsNothing);
    });

    testWidgets('verificação sem resposta vira lacuna no gráfico', (
      tester,
    ) async {
      final api = _detail(<String, Object? Function(FakeCall)>{
        'GET /monitors/5': (_) => _monitor(
          5,
          results: <Object>[
            _result(1, 'up', 10),
            _result(2, 'down', null),
            _result(3, 'up', 12),
          ],
        ),
      });
      await pumpCore(
        tester,
        coreContainer(api),
        const MonitorDetailPage(monitorId: 5),
      );
      final chart = tester.widget<MetricLineChart>(
        find.byType(MetricLineChart),
      );
      expect(chart.series.single.points, hasLength(3));
      expect(chart.series.single.points[1].y.isNaN, isTrue);
      expect(tester.takeException(), isNull);
    });

    testWidgets('falha no histórico aparece com nova tentativa', (
      tester,
    ) async {
      var fail = true;
      final api = _detail(<String, Object? Function(FakeCall)>{
        'GET /monitors/5/results': (_) => fail
            ? const FakeFailure('Consulta lenta')
            : <String, dynamic>{
                'data': <Object>[_result(1, 'up', 10)],
                'meta': <String, dynamic>{
                  'total': 1,
                  'perPage': 30,
                  'currentPage': 1,
                  'lastPage': 1,
                },
              },
      });
      await pumpCore(
        tester,
        coreContainer(api),
        const MonitorDetailPage(monitorId: 5),
      );
      await tester.tap(find.text('Carregar').first);
      await tester.pumpAndSettle();
      expect(find.textContaining('Consulta lenta'), findsOneWidget);
      fail = false;
      await tester.tap(find.text('Tentar novamente'));
      await tester.pumpAndSettle();
      expect(find.text('resultado 1'), findsOneWidget);
    });

    testWidgets('falha nos alertas não vira "nenhum alerta registrado"', (
      tester,
    ) async {
      final api = _detail(<String, Object? Function(FakeCall)>{
        'GET /monitors/5/alerts': (_) => const FakeFailure('Banco ocupado'),
      });
      await pumpCore(
        tester,
        coreContainer(api),
        const MonitorDetailPage(monitorId: 5),
      );
      await tester.tap(find.text('Carregar').last);
      await tester.pumpAndSettle();
      expect(find.text('Nenhum alerta registrado'), findsNothing);
      expect(find.textContaining('Banco ocupado'), findsOneWidget);
    });

    testWidgets('cabe em 360 px no tema escuro', (tester) async {
      await pumpCore(
        tester,
        coreContainer(_detail(const <String, Object? Function(FakeCall)>{})),
        const MonitorDetailPage(monitorId: 5),
        size: const Size(360, 800),
        dark: true,
      );
      expect(tester.takeException(), isNull);
      expect(find.textContaining('SSE'), findsNothing);
    });
  });
}
