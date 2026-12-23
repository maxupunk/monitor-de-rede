import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/features/core/models/alert_models.dart';
import 'package:netmonitor_app/features/core/models/monitor_models.dart';
import 'package:netmonitor_app/features/core/providers/alerts_provider.dart';
import 'package:netmonitor_app/features/core/providers/events_provider.dart';
import 'package:netmonitor_app/features/core/providers/maintenance_windows_provider.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';

import 'support/fake_core_api.dart';

Map<String, dynamic> _alert(int id, {String status = 'active'}) =>
    <String, dynamic>{
      'id': id,
      'title': 'Alerta $id',
      'message': 'm$id',
      'status': status,
      'severity': 'critical',
      'monitorId': 5,
      'device': <String, dynamic>{'id': 2, 'name': 'Roteador'},
      'monitor': <String, dynamic>{'id': 5, 'name': 'Ping do roteador'},
      'startedAt': '2026-12-01T09:00:00Z',
      'createdAt': '2026-12-01T09:00:00Z',
    };

Map<String, dynamic> _rule({bool withScope = true}) => <String, dynamic>{
  'id': 3,
  if (withScope) 'deviceId': 2,
  if (withScope) 'siteId': null,
  if (withScope) 'monitorId': null,
  'name': 'CPU alta',
  'type': 'threshold',
  'condition': <String, dynamic>{
    'field': 'cpuUsagePercent',
    'operator': 'gt',
    'value': 80,
  },
  'severity': 'warning',
  'durationSeconds': 60,
  'enabled': true,
};

Map<String, dynamic> _monitor({
  int id = 5,
  String type = 'ping',
  Map<String, dynamic> configuration = const <String, dynamic>{},
}) => <String, dynamic>{
  'id': id,
  'name': 'Monitor $id',
  'type': type,
  'target': '127.0.0.1',
  'deviceId': 2,
  'configuration': configuration,
  'intervalSeconds': 60,
  'status': 'up',
  'enabled': true,
  'latencyMs': 12.0,
  'lastRunAt': '2026-12-01T10:00:00Z',
  'recentResults': <Object>[],
};

Map<String, dynamic> _page(List<Map<String, dynamic>> data, int page) =>
    <String, dynamic>{
      'data': data,
      'meta': <String, dynamic>{
        'total': 3,
        'perPage': 2,
        'currentPage': page,
        'lastPage': 2,
      },
    };

void main() {
  test('reconectar o SSE recarrega o que já estava na tela', () async {
    var status = 'active';
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[_alert(1, status: status)],
      'GET /monitors': (_) => <Object>[_monitor()],
      'GET /maintenance-windows': (_) => <Object>[],
    });
    final container = coreContainer(api);
    await container.read(alertsProvider.notifier).fetchActiveAlerts();
    await container.read(monitorsProvider.notifier).fetchMonitors();
    await container.read(maintenanceWindowsProvider.notifier).fetchWindows();

    // A resolução aconteceu com o stream caído: nenhum evento chegou.
    status = 'resolved';
    for (final type in <String>['stream:connected', 'stream:resync']) {
      api.calls.clear();
      emitSse(container, type, <String, dynamic>{});
      await Future<void>.delayed(const Duration(milliseconds: 1000));
      expect(api.to('GET /alerts'), hasLength(1), reason: type);
      expect(api.to('GET /monitors'), hasLength(1), reason: type);
      expect(api.to('GET /maintenance-windows'), hasLength(1), reason: type);
    }
    expect(container.read(alertsProvider).activeAlerts, isEmpty);
    expect(container.read(sseServiceProvider).recentEvents, isEmpty);
  });

  test('reconectar não busca o que nenhuma tela abriu', () async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{});
    final container = coreContainer(api);
    emitSse(container, 'stream:connected', <String, dynamic>{});
    await Future<void>.delayed(const Duration(milliseconds: 1000));
    expect(api.calls, isEmpty);
  });

  test('evento da regra sem escopo não a transforma em global', () async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /alert-rules': (_) => <Object>[_rule()],
    });
    final container = coreContainer(api);
    await container.read(alertsProvider.notifier).fetchAlertRules();
    emitSse(container, 'alert_rule:updated', <String, dynamic>{
      ..._rule(withScope: false),
      'name': 'CPU muito alta',
    });
    final rule = container.read(alertsProvider).alertRules.single;
    expect(rule.name, 'CPU muito alta');
    expect(rule.deviceId, 2);
  });

  test('silenciar guarda até quando', () async {
    final until = DateTime.now().toUtc().add(const Duration(hours: 1));
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[_alert(1)],
      'POST /alerts/1/silence': (_) => <String, dynamic>{
        'message': 'ok',
        'event': <String, dynamic>{
          ..._alert(1, status: 'silenced'),
          'silencedUntil': until.toIso8601String(),
        },
      },
    });
    final container = coreContainer(api);
    final notifier = container.read(alertsProvider.notifier);
    await notifier.fetchActiveAlerts();
    expect(await notifier.silenceAlert(1, 60), isTrue);
    final alert = container.read(alertsProvider).alertEvents.single;
    expect(alert.effectiveStatus(DateTime.now()), 'silenced');
  });

  test('alert:updated não apaga nomes nem o prazo do silêncio', () async {
    final until = DateTime.now().toUtc().add(const Duration(hours: 1));
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[_alert(1)],
    });
    final container = coreContainer(api);
    await container.read(alertsProvider.notifier).fetchActiveAlerts();
    emitSse(container, 'alert:updated', <String, dynamic>{
      'id': 1,
      'monitorId': 5,
      'deviceId': 2,
      'title': null,
      'status': 'silenced',
      'severity': 'critical',
      'message': 'm1',
      'data': <String, dynamic>{'silencedUntil': until.toIso8601String()},
      'createdAt': '2026-12-01T09:00:00Z',
    });
    final alert = container.read(alertsProvider).alertEvents.single;
    expect(alert.deviceName, 'Roteador');
    expect(alert.monitorName, 'Ping do roteador');
    expect(alert.title, 'Alerta 1');
    expect(alert.effectiveStatus(DateTime.now()), 'silenced');
  });

  test('evento que chega durante a busca vence a resposta atrasada', () async {
    final gate = Completer<Object>();
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => gate.future,
    });
    final container = coreContainer(api);
    final notifier = container.read(alertsProvider.notifier);
    notifier.upsertAlertEvent(AlertEvent.fromJson(_alert(1)));
    final fetch = notifier.fetchActiveAlerts();
    await Future<void>.delayed(Duration.zero);
    emitSse(container, 'alert:resolved', <String, dynamic>{
      'id': 1,
      'resolvedAt': '2026-12-01T10:00:00Z',
    });
    gate.complete(<Object>[_alert(1)]);
    await fetch;
    expect(container.read(alertsProvider).activeAlerts, isEmpty);
  });

  test(
    'alerta desconhecido que fecha durante a busca não fica aberto',
    () async {
      final gate = Completer<Object>();
      var calls = 0;
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /alerts': (_) => calls++ == 0
            ? gate.future
            : <Object>[_alert(1, status: 'resolved')],
      });
      final container = coreContainer(api);
      final fetch = container.read(alertsProvider.notifier).fetchActiveAlerts();
      await Future<void>.delayed(Duration.zero);
      emitSse(container, 'alert:resolved', <String, dynamic>{
        'id': 1,
        'resolvedAt': '2026-12-01T10:00:00Z',
      });
      gate.complete(<Object>[_alert(1)]);
      await fetch;
      expect(container.read(alertsProvider).activeAlerts, isEmpty);
      expect(calls, 2, reason: 'relê uma vez, e não em laço');
    },
  );

  test('regra excluída em outra aba leva os alertas dela', () async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[
        <String, dynamic>{..._alert(1), 'alertRuleId': 3},
        <String, dynamic>{..._alert(2), 'alertRuleId': 4},
      ],
    });
    final container = coreContainer(api);
    await container.read(alertsProvider.notifier).fetchActiveAlerts();
    emitSse(container, 'alert_rule:deleted', _rule());
    expect(container.read(alertsProvider).activeAlerts.map((a) => a.id), <int>[
      2,
    ]);
  });

  test('falha ao reler os dispositivos não esvazia a lista', () async {
    var fail = false;
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /devices': (_) => fail
          ? const FakeFailure('fora')
          : <Object>[
              <String, dynamic>{'id': 2, 'name': 'Roteador'},
            ],
    });
    final container = coreContainer(api);
    final notifier = container.read(monitorsProvider.notifier);
    await notifier.fetchReferenceCatalogs();
    fail = true;
    await notifier.fetchReferenceCatalogs();
    expect(container.read(monitorsProvider).devices.single.name, 'Roteador');
  });

  test('dispositivos que nunca foram lidos não contam como zero', () async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /devices': (_) => const FakeFailure('fora'),
    });
    final container = coreContainer(api);
    await container.read(monitorsProvider.notifier).fetchReferenceCatalogs();
    expect(container.read(monitorsProvider).catalogsLoaded, isFalse);
  });

  test('falha ao listar alertas não é apagada por outra busca', () async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => const FakeFailure('central indisponível'),
      'GET /alert-rules': (_) => <Object>[],
    });
    final container = coreContainer(api);
    final notifier = container.read(alertsProvider.notifier);
    await notifier.fetchActiveAlerts();
    await notifier.fetchAlertRules();
    expect(container.read(alertsProvider).listError, isNotNull);
  });

  test('carregar mais não repete itens que mudaram de página', () async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /alerts': (c) => c.query['page'] == 1
          ? _page(<Map<String, dynamic>>[_alert(3), _alert(2)], 1)
          : _page(<Map<String, dynamic>>[_alert(2), _alert(1)], 2),
      'GET /events': (c) => c.query['page'] == 1
          ? _page(<Map<String, dynamic>>[_alert(3), _alert(2)], 1)
          : _page(<Map<String, dynamic>>[_alert(2), _alert(1)], 2),
    });
    final container = coreContainer(api);
    final alerts = container.read(alertsProvider.notifier);
    await alerts.fetchHistory();
    await alerts.fetchHistory(page: 2, append: true);
    expect(container.read(alertsProvider).historyItems.map((a) => a.id), <int>[
      3,
      2,
      1,
    ]);
    final events = container.read(eventsHistoryProvider.notifier);
    await events.fetchPage();
    await events.fetchPage(page: 2, append: true);
    expect(container.read(eventsHistoryProvider).items.map((a) => a.id), <int>[
      3,
      2,
      1,
    ]);
  });

  group('monitor em tempo real', () {
    Map<String, dynamic> result(
      int id,
      String status,
      String at, {
      double? latency,
      List<Map<String, dynamic>> metrics = const <Map<String, dynamic>>[],
      int monitorId = 5,
    }) => <String, dynamic>{
      'monitorId': monitorId,
      'deviceId': 2,
      'resultId': id,
      'status': status,
      'latencyMs': latency,
      'finishedAt': at,
      'metrics': metrics,
    };

    Future<(FakeCoreApi, MonitorModel Function(int id), dynamic)> open(
      List<Map<String, dynamic>> monitors,
    ) async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors': (_) => monitors,
        'GET /monitors/5': (_) => monitors.first,
      });
      final container = coreContainer(api);
      await container.read(monitorsProvider.notifier).fetchMonitors();
      await container.read(monitorsProvider.notifier).fetchMonitorById(5);
      return (
        api,
        (int id) => container
            .read(monitorsProvider)
            .monitors
            .firstWhere((m) => m.id == id),
        container,
      );
    }

    test('queda não mostra a latência da última resposta', () async {
      final (_, monitor, container) = await open(<Map<String, dynamic>>[
        _monitor(),
      ]);
      emitSse(
        container,
        'monitor:result',
        result(10, 'down', '2026-12-01T10:01:00Z'),
      );
      expect(monitor(5).normalizedStatus, 'down');
      expect(monitor(5).lastLatencyMs, isNull);
    });

    test('resultado repetido ou atrasado não muda o estado', () async {
      final (_, monitor, container) = await open(<Map<String, dynamic>>[
        _monitor(),
      ]);
      final down = result(11, 'down', '2026-12-01T10:02:00Z');
      emitSse(container, 'monitor:result', down);
      emitSse(container, 'monitor:result', down);
      emitSse(
        container,
        'monitor:result',
        result(10, 'up', '2026-12-01T10:01:00Z', latency: 3),
      );
      expect(monitor(5).normalizedStatus, 'down');
      expect(monitor(5).recentResults, hasLength(1));
    });

    test('memória continua em bytes', () async {
      final (_, monitor, container) = await open(<Map<String, dynamic>>[
        <String, dynamic>{
          ..._monitor(
            type: 'snmp',
            configuration: <String, dynamic>{'metric': 'memory_usage'},
          ),
          'gaugeMetric': <String, dynamic>{
            'name': 'memory_usage',
            'value': 1000.0,
            'unit': 'bytes',
            'usagePercent': 50.0,
            'totalBytes': 2000.0,
            'recordedAt': '2026-12-01T10:00:00Z',
          },
          'gaugeHistory': <Object>[
            <String, dynamic>{
              'value': 1000.0,
              'recordedAt': '2026-12-01T10:00:00Z',
            },
          ],
        },
      ]);
      emitSse(
        container,
        'monitor:result',
        result(
          12,
          'up',
          '2026-12-01T10:01:00Z',
          metrics: <Map<String, dynamic>>[
            <String, dynamic>{
              'name': 'memory_usage',
              'value': 60.0,
              'unit': 'percent',
            },
            <String, dynamic>{
              'name': 'memory_used_bytes',
              'value': 1200.0,
              'unit': 'bytes',
            },
          ],
        ),
      );
      final gauge = monitor(5).gaugeMetric!;
      expect(gauge.unit, 'bytes');
      expect(gauge.value, 1200);
      expect(gauge.usagePercent, 60);
      expect(monitor(5).gaugeHistory.last.value, 1200);
    });

    test('tráfego de um monitor não contamina o da outra interface', () async {
      Map<String, dynamic> traffic(int id, String name) => _monitor(
        id: id,
        type: 'snmp',
        configuration: <String, dynamic>{
          'metric': 'interface_traffic',
          'ifName': name,
        },
      );
      final (_, monitor, container) = await open(<Map<String, dynamic>>[
        traffic(5, 'ether1'),
        traffic(6, 'ether2'),
      ]);
      emitSse(
        container,
        'monitor:result',
        result(
          13,
          'up',
          '2026-12-01T10:01:00Z',
          metrics: <Map<String, dynamic>>[
            <String, dynamic>{'name': 'inBps', 'value': 900.0, 'unit': 'bps'},
          ],
        ),
      );
      expect(monitor(5).inBps, 900);
      expect(monitor(6).inBps, isNull);
    });

    test('sem checagem não há 100% de disponibilidade', () {
      expect(MonitorStats.compute(const <MonitorResult>[]).hasData, isFalse);
      expect(
        MonitorUptimeResponse.fromJson(<String, dynamic>{
          'monitorId': 5,
          'hours': 24,
          'uptimePercentage': 100.0,
          'totalChecks': 3,
          'upChecks': 0,
          'downChecks': 0,
          'unknownChecks': 3,
        }).hasData,
        isFalse,
      );
    });
  });

  test('situação do dispositivo acompanha device:status', () async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /devices': (_) => <Object>[
        <String, dynamic>{'id': 2, 'name': 'Roteador', 'status': 'online'},
      ],
    });
    final container = coreContainer(api);
    await container.read(monitorsProvider.notifier).fetchReferenceCatalogs();
    emitSse(container, 'device:status', <String, dynamic>{
      'id': 2,
      'deviceId': 2,
      'status': 'offline',
    });
    expect(container.read(monitorsProvider).devices.single.status, 'offline');
  });

  test('janela criada não aparece duas vezes', () async {
    final window = <String, dynamic>{
      'id': 1,
      'name': 'Troca',
      'startsAt': '2026-12-01T10:00:00Z',
      'endsAt': '2026-12-01T12:00:00Z',
    };
    final gate = Completer<Object>();
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /maintenance-windows': (_) => <Object>[window],
      'POST /maintenance-windows': (_) => gate.future,
    });
    final container = coreContainer(api);
    final notifier = container.read(maintenanceWindowsProvider.notifier);
    final create = notifier.createWindow(<String, dynamic>{});
    await notifier.fetchWindows();
    gate.complete(window);
    await create;
    expect(container.read(maintenanceWindowsProvider).windows, hasLength(1));
  });
}
