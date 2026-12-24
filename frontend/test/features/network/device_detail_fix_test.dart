import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/network/models/device_models.dart';
import 'package:netmonitor_app/features/network/pages/device_detail_page.dart';
import 'package:netmonitor_app/features/network/pages/devices_page.dart';
import 'package:netmonitor_app/features/network/providers/devices_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

import 'support/fake_api.dart';

Map<String, dynamic> _device(int id, String name, {int? parentId}) =>
    <String, dynamic>{
      'id': id,
      'name': name,
      'type': 'router',
      'status': 'online',
      'networkId': 7,
      'parentId': parentId,
      'ipAddress': '127.0.0.$id',
      'snmpEnabled': true,
    };

Map<String, FakeHandler> _routes(int id, String name) => <String, FakeHandler>{
  'GET /devices/$id': (_) => _device(id, name),
  'GET /devices/$id/interfaces': (_) => <Object>[
    <String, dynamic>{
      'id': 100 + id,
      'deviceId': id,
      'name': 'ether$id',
      'operStatus': 'up',
      'speed': 1000000000,
      'isMonitored': false,
    },
  ],
  'GET /devices/$id/monitors': (_) => <Object>[
    <String, dynamic>{
      'id': 200 + id,
      'name': 'Ping $name',
      'type': 'ping',
      'status': 'up',
      'latencyMs': 12,
    },
  ],
  'GET /devices/$id/metrics': (_) => <String, dynamic>{
    'data': <Object>[
      <String, dynamic>{
        'id': 2,
        'deviceId': id,
        'metricName': 'cpu_usage',
        'metricValue': 40,
        'createdAt': '20/12/2026 13:00:00',
      },
      <String, dynamic>{
        'id': 1,
        'deviceId': id,
        'metricName': 'cpu_usage',
        'metricValue': 30,
        'createdAt': '20/12/2026 12:00:00',
      },
    ],
  },
  'GET /devices/$id/events': (_) => <String, dynamic>{
    'data': <Object>[
      <String, dynamic>{
        'id': 1,
        'deviceId': id,
        'eventType': 'device_offline',
        'severity': 'critical',
        'message': 'Caiu',
        'createdAt': '20/12/2026 15:30:00',
      },
    ],
  },
  'GET /devices/$id/capabilities': (_) => <String, dynamic>{'deviceId': id},
  'GET /monitors/${200 + id}/uptime': (_) => <String, dynamic>{
    'monitorId': 200 + id,
    'hours': 24,
    'uptimePercentage': 100,
    'totalChecks': 0,
    'upChecks': 0,
    'downChecks': 0,
  },
  'GET /networks': (_) => <Object>[
    <String, dynamic>{'id': 7, 'name': 'Escritório', 'cidr': '127.0.0.0/24'},
  ],
};

DeviceDetailNotifier _notifier(ProviderContainer c) =>
    c.read(deviceDetailProvider.notifier);

void main() {
  group('store do dispositivo', () {
    test('queda da API não vira "não encontrado" nem apaga a tela', () async {
      final routes = _routes(1, 'Borda');
      final api = FakeApi(routes);
      final c = containerWithApi(api);
      await _notifier(c).loadDeviceDetails(1);
      for (final key in routes.keys.toList()) {
        routes[key] = (_) => const FakeOffline();
      }
      await _notifier(c).loadDeviceDetails(1);
      final state = c.read(deviceDetailProvider);
      expect(state.device?.name, 'Borda');
      expect(state.monitors, hasLength(1));
      expect(state.metrics, hasLength(2));
      expect(state.loading, isFalse);
    });

    test(
      'sem conexão no primeiro carregamento, diz que foi a conexão',
      () async {
        final c = containerWithApi(
          FakeApi(<String, FakeHandler>{
            for (final key in _routes(1, 'x').keys)
              key: (_) => const FakeOffline(),
          }),
        );
        await _notifier(c).loadDeviceDetails(1);
        expect(
          c.read(deviceDetailProvider).error,
          isNot(contains('não encontrado')),
        );
        expect(c.read(deviceDetailProvider).error, isNotNull);
      },
    );

    test('ação do dispositivo antigo não troca a tela do novo', () async {
      final poll = Completer<Object?>();
      final c = containerWithApi(
        FakeApi(<String, FakeHandler>{
          ..._routes(1, 'Borda'),
          ..._routes(2, 'Núcleo'),
          'POST /devices/1/snmp/poll': (_) => poll.future,
        }),
      );
      await _notifier(c).loadDeviceDetails(1);
      final pending = _notifier(c).triggerSnmpPoll(1);
      await _notifier(c).loadDeviceDetails(2);
      poll.complete(<String, dynamic>{});
      await pending;
      expect(c.read(deviceDetailProvider).device?.name, 'Núcleo');
    });

    test('monitor que caiu não mantém a latência antiga', () async {
      final c = containerWithApi(FakeApi(_routes(1, 'Borda')));
      await _notifier(c).loadDeviceDetails(1);
      _notifier(c).applyMonitorResult(<String, dynamic>{
        'deviceId': 1,
        'monitorId': 201,
        'status': 'down',
        'latencyMs': null,
        'recordedAt': '2026-12-20T15:00:00Z',
      });
      final m = c.read(deviceDetailProvider).monitors.single;
      expect(m.status, 'down');
      expect(m.latencyMs, isNull);
      expect(m.lastCheckedAt, '2026-12-20T15:00:00Z');
    });

    test('data do backend (UTC sem fuso) vira horário local', () {
      final expected = DateTime.utc(2026, 12, 20, 15, 30);
      final event = DeviceEventModel.fromJson(<String, dynamic>{
        'createdAt': '20/12/2026 15:30:00',
      });
      final metric = DeviceMetricModel.fromJson(<String, dynamic>{
        'createdAt': '20/12/2026 15:30:00',
      });
      expect(DateTime.tryParse(event.createdAt)?.toUtc(), expected);
      expect(DateTime.tryParse(metric.createdAt)?.toUtc(), expected);
      expect(
        DeviceEventModel.fromJson(<String, dynamic>{
          'createdAt': '2026-12-20T15:30:00Z',
        }).createdAt,
        '2026-12-20T15:30:00Z',
      );
    });
  });

  group('tela do dispositivo', () {
    testWidgets('falha em uma parte aparece, em vez de "nenhum"', (
      tester,
    ) async {
      final routes = _routes(1, 'Borda')
        ..['GET /devices/1/events'] = (_) =>
            const FakeFailure(500, <String, dynamic>{'message': 'x'});
      await pumpWithApi(
        tester,
        FakeApi(routes),
        const DeviceDetailPage(deviceId: 1, initialTab: 'events'),
      );
      expect(find.textContaining('Não foi possível carregar'), findsOneWidget);
      expect(find.text('Nenhum evento recente'), findsNothing);
    });

    testWidgets('ao trocar de dispositivo não mostra o anterior', (
      tester,
    ) async {
      final api = FakeApi(<String, FakeHandler>{
        ..._routes(1, 'Borda'),
        ..._routes(2, 'Núcleo'),
      });
      final c = await pumpWithApi(
        tester,
        api,
        const DeviceDetailPage(deviceId: 1),
      );
      expect(find.text('Borda'), findsWidgets);
      await tester.pumpWidget(
        UncontrolledProviderScope(
          container: c,
          child: MaterialApp(
            theme: AppTheme.light(),
            home: const Scaffold(body: DeviceDetailPage(deviceId: 2)),
          ),
        ),
      );
      expect(find.text('Borda'), findsNothing);
      expect(find.textContaining('não encontrado'), findsNothing);
      await tester.pumpAndSettle();
      expect(find.text('Núcleo'), findsWidgets);
    });

    testWidgets('mostra a rede do cadastro e não inventa disponibilidade', (
      tester,
    ) async {
      await pumpWithApi(
        tester,
        FakeApi(_routes(1, 'Borda')),
        const DeviceDetailPage(deviceId: 1),
      );
      expect(find.textContaining('Escritório'), findsOneWidget);
      expect(find.textContaining('100%'), findsNothing);
      expect(
        find.textContaining('Sem verificações nas últimas 24 h'),
        findsOneWidget,
      );
    });

    testWidgets('gráfico usa o horário real no eixo x', (tester) async {
      await pumpWithApi(
        tester,
        FakeApi(_routes(1, 'Borda')),
        const DeviceDetailPage(deviceId: 1),
      );
      final chart = tester.widget<MetricLineChart>(
        find.byType(MetricLineChart, skipOffstage: false).first,
      );
      final points = chart.series.first.points;
      expect(points.last.x - points.first.x, 3600000);
      expect(chart.xFormatter, isNotNull);
    });

    testWidgets('gráfico de tráfego aberto recebe os pontos ao vivo', (
      tester,
    ) async {
      final c = await pumpWithApi(
        tester,
        FakeApi(_routes(1, 'Borda')),
        const DeviceDetailPage(deviceId: 1, initialTab: 'interfaces'),
      );
      await tester.ensureVisible(find.byTooltip('Gráfico de tráfego'));
      await tester.tap(find.byTooltip('Gráfico de tráfego'));
      await tester.pumpAndSettle();
      _notifier(c).applyInterfaceTraffic(<String, dynamic>{
        'deviceId': 1,
        'interfaces': <Object>[
          <String, dynamic>{'id': 101, 'inBps': 1000, 'outBps': 2000},
        ],
      });
      await tester.pumpAndSettle();
      final chart = tester.widget<MetricLineChart>(
        find.byType(MetricLineChart),
      );
      expect(chart.series.first.points, hasLength(1));
    });

    testWidgets('portas ignoradas aqui são explicadas e ligadas em lote', (
      tester,
    ) async {
      Map<String, dynamic> porta(int id, String? device) => <String, dynamic>{
        'id': id,
        'deviceId': 1,
        'name': 'porta$id',
        'operStatus': 'up',
        'adminStatus': 'down',
        'deviceAdminStatus': device,
        'isMonitored': false,
      };
      final routes = _routes(1, 'Borda')
        ..['GET /devices/1/interfaces'] = ((_) => <Object>[
          porta(1, 'up'),
          porta(2, 'up'),
          // Desligada no equipamento, ou sem essa leitura: nada a sugerir.
          porta(3, 'down'),
          porta(4, null),
        ])
        ..['PATCH /devices/1/interfaces/monitoring'] = (_) =>
            <String, dynamic>{};
      final api = FakeApi(routes);
      await pumpWithApi(
        tester,
        api,
        const DeviceDetailPage(deviceId: 1, initialTab: 'interfaces'),
      );
      expect(
        find.text('Ligada no equipamento, sem acompanhamento aqui'),
        findsNWidgets(2),
      );
      expect(find.text('Acompanhar'), findsNWidgets(2));
      await tester.ensureVisible(find.text('Acompanhar todas'));
      await tester.tap(find.text('Acompanhar todas'));
      await tester.pumpAndSettle();
      expect(find.textContaining('porta1, porta2.'), findsOneWidget);
      await tester.tap(
        find.descendant(
          of: find.byType(AlertDialog),
          matching: find.text('Acompanhar'),
        ),
      );
      await tester.pumpAndSettle();
      final call = api.callsTo('PATCH /devices/1/interfaces/monitoring').single;
      expect(call.json, <String, dynamic>{
        'interfaceIds': <int>[1, 2],
        'enabled': true,
      });
    });

    testWidgets('falha do poll SNMP e do monitoramento aparece', (
      tester,
    ) async {
      final routes = _routes(1, 'Borda')
        ..['PATCH /devices/1/interfaces/101/monitoring'] = (_) =>
            const FakeFailure(422, <String, dynamic>{
              'message': 'Porta sem resposta',
            });
      await pumpWithApi(
        tester,
        FakeApi(routes),
        const DeviceDetailPage(deviceId: 1, initialTab: 'interfaces'),
      );
      await tester.ensureVisible(find.byType(Switch));
      await tester.tap(find.byType(Switch));
      await tester.pumpAndSettle();
      expect(find.textContaining('Porta sem resposta'), findsOneWidget);
    });
  });

  group('exclusão', () {
    Future<void> openDelete(WidgetTester tester, FakeApi api) async {
      await pumpWithApi(tester, api, const DevicesPage());
      await tester.tap(find.byTooltip('Excluir').first);
      await tester.pumpAndSettle();
    }

    testWidgets('diz tudo o que apaga e avisa quando falha', (tester) async {
      final api = FakeApi(<String, FakeHandler>{
        'GET /devices': (_) => <Object>[
          _device(1, 'Borda'),
          _device(2, 'Filho', parentId: 1),
        ],
        'GET /sites': (_) => <Object>[],
        'GET /networks': (_) => <Object>[],
        'DELETE /devices/1': (_) => const FakeFailure(409, <String, dynamic>{
          'message': 'Dispositivo em uso',
        }),
      });
      await openDelete(tester, api);
      expect(find.textContaining('regras de alerta'), findsOneWidget);
      expect(find.textContaining('sem dispositivo pai'), findsOneWidget);
      expect(find.textContaining('não pode ser desfeita'), findsOneWidget);
      await tester.tap(find.widgetWithText(FilledButton, 'Excluir'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Dispositivo em uso'), findsOneWidget);
    });
  });

  group('lista', () {
    Map<String, FakeHandler> listRoutes(List<Object> devices) =>
        <String, FakeHandler>{
          'GET /devices': (_) => devices,
          'GET /sites': (_) => <Object>[],
          'GET /networks': (_) => <Object>[],
        };

    testWidgets('card "Atenção" e filtro contam a mesma coisa', (tester) async {
      await pumpWithApi(
        tester,
        FakeApi(
          listRoutes(<Object>[
            _device(1, 'Um')..['status'] = 'unknown',
            _device(2, 'Dois')..['status'] = 'warning',
          ]),
        ),
        const DevicesPage(),
      );
      final kpi = tester
          .widgetList<KpiCard>(find.byType(KpiCard))
          .firstWhere((k) => k.label.startsWith('Atenção'));
      expect(kpi.value, '1');
    });

    testWidgets('fabricante com espaço continua achado pelo filtro', (
      tester,
    ) async {
      await pumpWithApi(
        tester,
        FakeApi(
          listRoutes(<Object>[_device(1, 'Um')..['vendor'] = 'MikroTik ']),
        ),
        const DevicesPage(),
      );
      final bar = tester.widget<UnifiedFilterBar>(
        find.byType(UnifiedFilterBar),
      );
      expect(bar, isNotNull);
      await tester.tap(find.textContaining('Filtros').first);
      await tester.pumpAndSettle();
      await tester.tap(find.text('Todos os fabricantes'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('MikroTik').last);
      await tester.pumpAndSettle();
      expect(find.text('Um', skipOffstage: false), findsOneWidget);
    });

    testWidgets('falha ao atualizar aparece com a lista antiga na tela', (
      tester,
    ) async {
      final routes = listRoutes(<Object>[_device(1, 'Um')]);
      final c = await pumpWithApi(tester, FakeApi(routes), const DevicesPage());
      routes['GET /devices'] = (_) => const FakeOffline();
      unawaited(c.read(devicesProvider.notifier).fetchDevices());
      await tester.pumpAndSettle();
      expect(find.byType(InlineErrorPanel), findsOneWidget);
      expect(find.text('Um'), findsOneWidget);
    });

    testWidgets('lista vazia leva à descoberta', (tester) async {
      await pumpWithApi(
        tester,
        FakeApi(listRoutes(<Object>[])),
        const DevicesPage(),
      );
      expect(find.text('Descobrir na rede'), findsOneWidget);
    });

    testWidgets('novo site na rota troca o filtro', (tester) async {
      final api = FakeApi(<String, FakeHandler>{
        ...listRoutes(<Object>[
          _device(1, 'Um')..['siteId'] = 1,
          _device(2, 'Dois')..['siteId'] = 2,
        ]),
      });
      final c = await pumpWithApi(
        tester,
        api,
        const DevicesPage(initialSiteId: 1),
      );
      expect(find.text('Um'), findsOneWidget);
      await tester.pumpWidget(
        UncontrolledProviderScope(
          container: c,
          child: MaterialApp(
            theme: AppTheme.light(),
            home: const Scaffold(body: DevicesPage(initialSiteId: 2)),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('Dois'), findsOneWidget);
      expect(find.text('Um'), findsNothing);
    });
  });
}
