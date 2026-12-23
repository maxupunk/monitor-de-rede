import 'dart:async';
import 'dart:convert';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/core/models/alert_models.dart';
import 'package:netmonitor_app/features/core/models/dashboard_models.dart';
import 'package:netmonitor_app/features/core/presentation/dashboard/core_dashboard_widgets.dart';
import 'package:netmonitor_app/features/core/presentation/dashboard/dashboard_page.dart';
import 'package:netmonitor_app/features/core/providers/alerts_provider.dart';
import 'package:netmonitor_app/features/core/providers/dashboard_provider.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'support/fake_core_api.dart';

typedef _Routes = Map<String, Object? Function(FakeCall)>;

Map<String, dynamic> _widget(String type, String title, int order) =>
    <String, dynamic>{'id': type, 'type': type, 'title': title, 'order': order};

final Map<String, dynamic> _catalog = <String, dynamic>{
  'widgets': <Object>[
    for (final type in <String>['stat_cards', 'active_alerts'])
      <String, dynamic>{
        'type': type,
        'title': 'Padrão $type',
        'category': 'charts',
        'defaultSize': 'full',
        'area': 'core',
      },
  ],
  'defaultLayout': <Object>[
    <String, dynamic>{'type': 'stat_cards', 'size': 'full'},
    <String, dynamic>{'type': 'active_alerts', 'size': 'full'},
  ],
};

void _local({bool dismissed = false, String sync = 'server'}) {
  SharedPreferences.setMockInitialValues(<String, Object>{
    'netmonitor_dashboard_layout_v2': jsonEncode(<Object>[
      _widget('stat_cards', 'Meu local', 0),
    ]),
    'netmonitor_dashboard_sync_mode': sync,
    'netmonitor_dashboard_prompt_dismissed': dismissed,
  });
}

String _title(ProviderContainer c) =>
    c.read(dashboardProvider).sortedWidgets().first.title;

Map<String, dynamic> _monitor(int id, String status, {String type = 'ping'}) =>
    <String, dynamic>{
      'id': id,
      'name': 'Monitor $id',
      'type': type,
      'target': '127.0.0.1',
      'status': status,
      'enabled': true,
      'intervalSeconds': 60,
    };

Future<void> _pumpWidget(
  WidgetTester tester,
  ProviderContainer container,
  Widget child,
) => pumpCore(tester, container, SingleChildScrollView(child: child));

void main() {
  setUp(() => SharedPreferences.setMockInitialValues(<String, Object>{}));

  _Routes server({
    Object? Function(FakeCall)? post,
    Object? Function(FakeCall)? get,
  }) => <String, Object? Function(FakeCall)>{
    'GET /dashboard/catalog': (_) => _catalog,
    'GET /dashboard/layout':
        get ??
        (_) => <String, dynamic>{
          'layout': <Object>[_widget('stat_cards', 'Do servidor', 0)],
        },
    'POST /dashboard/layout': post ?? (_) => <String, dynamic>{},
  };

  test('o layout local não é trocado antes da escolha', () async {
    _local();
    final container = coreContainer(FakeCoreApi(server()));
    await container.read(dashboardProvider.notifier).initialize();
    expect(container.read(dashboardProvider).showServerPrompt, isTrue);
    expect(_title(container), 'Meu local');
  });

  test('aparelho sem layout próprio usa o do servidor sem perguntar', () async {
    final container = coreContainer(FakeCoreApi(server()));
    await container.read(dashboardProvider.notifier).initialize();
    expect(container.read(dashboardProvider).showServerPrompt, isFalse);
    expect(_title(container), 'Do servidor');
  });

  test('servidor que não respondeu não é sobrescrito por uma edição', () async {
    _local(dismissed: true);
    final api = FakeCoreApi(server(get: (_) => const FakeFailure('Caiu')));
    final container = coreContainer(api);
    final notifier = container.read(dashboardProvider.notifier);
    await notifier.initialize();
    await notifier.toggleWidgetVisibility('active_alerts', false);
    expect(api.to('POST /dashboard/layout'), isEmpty);
    expect(container.read(dashboardProvider).syncError, contains('Caiu'));
  });

  test('falha ao salvar o layout fica visível no estado', () async {
    _local(dismissed: true);
    final container = coreContainer(
      FakeCoreApi(server(post: (_) => const FakeFailure('Sem permissão'))),
    );
    final notifier = container.read(dashboardProvider.notifier);
    await notifier.initialize();
    await notifier.toggleWidgetVisibility('active_alerts', false);
    expect(
      container.read(dashboardProvider).syncError,
      contains('Sem permissão'),
    );
  });

  test('catálogo que falhou é buscado de novo ao voltar à tela', () async {
    var fail = true;
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        ...server(),
        'GET /dashboard/catalog': (_) =>
            fail ? const FakeFailure('Fora do ar') : _catalog,
      }),
    );
    await container.read(dashboardProvider.notifier).initialize();
    fail = false;
    await container.read(dashboardProvider.notifier).initialize();
    expect(container.read(dashboardProvider).catalog, isNotNull);
  });

  testWidgets('enviar o layout local com falha não o apaga', (tester) async {
    _local();
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        ...server(post: (_) => const FakeFailure('Disco cheio')),
        'GET /alerts': (_) => <Object>[],
        'GET /monitors': (_) => <Object>[],
      }),
    );
    await pumpCore(tester, container, const DashboardPage());
    await tester.tap(find.text('Enviar layout local para o servidor'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Disco cheio'), findsWidgets);
    expect(_title(container), 'Meu local');
    await tester.tap(find.text('Manter somente neste dispositivo'));
    await tester.pumpAndSettle();
    expect(_title(container), 'Meu local');
  });

  testWidgets('falha no catálogo mostra o erro, não "nenhum widget"', (
    tester,
  ) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /dashboard/catalog': (_) => const FakeFailure('Fora do ar'),
        'GET /dashboard/layout': (_) => const FakeFailure('Fora do ar'),
      }),
    );
    await pumpCore(tester, container, const DashboardPage());
    expect(find.text('Nenhum widget visível'), findsNothing);
    expect(find.textContaining('Fora do ar'), findsWidgets);
    expect(find.text('Tentar novamente'), findsWidgets);
  });

  testWidgets('alertas que falharam não viram "Tudo tranquilo"', (
    tester,
  ) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /alerts': (_) => const FakeFailure('Banco fora'),
      }),
    );
    unawaited(container.read(alertsProvider.notifier).fetchActiveAlerts());
    await _pumpWidget(
      tester,
      container,
      const Column(children: <Widget>[ActiveAlertsWidget(), StatCardsWidget()]),
    );
    expect(find.text('Tudo tranquilo'), findsNothing);
    expect(find.text('Operação estável'), findsNothing);
    expect(find.textContaining('Banco fora'), findsOneWidget);
  });

  test('o crítico pendente vem antes do que já foi assumido', () {
    AlertEvent alert(int id, String severity, String status) =>
        AlertEvent.fromJson(<String, dynamic>{
          'id': id,
          'severity': severity,
          'status': status,
        });
    final now = DateTime(2026, 12);
    final alerts = <AlertEvent>[
      alert(1, 'critical', 'acknowledged'),
      alert(2, 'info', 'active'),
      alert(3, 'critical', 'active'),
      alert(4, 'warning', 'recovering'),
    ]..sort((a, b) => a.attentionRank(now).compareTo(b.attentionRank(now)));
    expect(alerts.map((a) => a.id), <int>[3, 4, 2, 1]);
    expect(
      AlertsAttention.of(<AlertEvent>[alerts.first], now).headline,
      '1 crítico',
    );
  });

  testWidgets('saúde sem monitor ativo não é 100%', (tester) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors': (_) => <Object>[],
      }),
    );
    unawaited(container.read(monitorsProvider.notifier).fetchMonitors());
    await _pumpWidget(tester, container, const HealthGaugeWidget());
    expect(find.textContaining('100,0%'), findsNothing);
  });

  testWidgets('o que caiu aparece primeiro na lista de monitores', (
    tester,
  ) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors': (_) => <Object>[
          for (var i = 1; i <= 9; i++) _monitor(i, 'up'),
          _monitor(10, 'down'),
        ],
      }),
    );
    unawaited(container.read(monitorsProvider.notifier).fetchMonitors());
    await _pumpWidget(tester, container, const NetworkMonitorsWidget());
    expect(find.text('Monitor 10'), findsOneWidget);
  });

  testWidgets('latência: intervalo sem medida é lacuna e rajada não repete', (
    tester,
  ) async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /monitors/timeseries': (_) => <String, dynamic>{
        'timeframe': '1h',
        'avgLatency': 10,
        'packetLossPct': 0,
        'totalChecks': 2,
        'samples': <Object>[
          <String, dynamic>{
            'time': '10:00',
            'timestamp': 1764583200000,
            'latency': 10,
            'loss': 0,
            'monitorsDetail': <Object>[
              <String, dynamic>{'id': 1, 'latencyMs': 10},
            ],
          },
          <String, dynamic>{
            'time': '10:01',
            'timestamp': 1764583260000,
            'latency': 0,
            'loss': 0,
            'monitorsDetail': <Object>[],
          },
        ],
      },
    });
    final container = coreContainer(api);
    await _pumpWidget(
      tester,
      container,
      const LatencyTimeSeriesWidget(config: <String, dynamic>{}),
    );
    final points = tester
        .widget<MetricLineChart>(find.byType(MetricLineChart))
        .series
        .single
        .points;
    expect(points.last.y.isNaN, isTrue);
    expect(points.first.x, 1764583200000);

    api.calls.clear();
    for (var i = 0; i < 5; i++) {
      emitSse(container, 'monitor:result', <String, dynamic>{'monitorId': 1});
    }
    await tester.pump(const Duration(seconds: 1));
    await tester.pumpAndSettle();
    expect(api.to('GET /monitors/timeseries'), hasLength(1));
  });

  testWidgets('série de latência que falhou mostra o erro', (tester) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors/timeseries': (_) => const FakeFailure('Consulta falhou'),
      }),
    );
    await _pumpWidget(
      tester,
      container,
      const LatencyTimeSeriesWidget(config: <String, dynamic>{}),
    );
    expect(find.textContaining('Consulta falhou'), findsOneWidget);
  });

  test('a hora do histograma é a local, não a UTC do rótulo', () {
    final bucket = HourlyEventBucket.fromJson(<String, dynamic>{
      'label': '03:00',
      'timestamp': '2026-12-01T03:00:00Z',
      'total': 1,
    });
    final local = DateTime.parse('2026-12-01T03:00:00Z').toLocal();
    expect(bucket.localHour, '${local.hour.toString().padLeft(2, '0')}h');
  });

  testWidgets('histograma que falhou não diz "sem eventos"', (tester) async {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /events/hourly-distribution': (_) => const FakeFailure('Ops'),
      }),
    );
    await _pumpWidget(
      tester,
      container,
      const EventDistributionWidget(config: <String, dynamic>{}),
    );
    expect(find.text('Sem eventos no período'), findsNothing);
    expect(find.textContaining('Ops'), findsOneWidget);
  });

  testWidgets('alvo instável tem nome e a falha não vira "estável"', (
    tester,
  ) async {
    var fail = false;
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /monitors': (_) => <Object>[_monitor(12, 'up')],
        'GET /alerts/instability': (_) => fail
            ? const FakeFailure('Sem banco')
            : <Object>[
                <String, dynamic>{
                  'scopeKey': 'monitor:12',
                  'oscillations': 4,
                  'episodes': 2,
                  'flapping': true,
                },
              ],
      }),
    );
    unawaited(container.read(monitorsProvider.notifier).fetchMonitors());
    await _pumpWidget(tester, container, const UnstableTargetsWidget());
    expect(find.text('monitor:12'), findsNothing);
    expect(find.textContaining('Monitor 12'), findsOneWidget);
    fail = true;
    await tester.pumpWidget(const SizedBox());
    await _pumpWidget(tester, container, const UnstableTargetsWidget());
    expect(find.text('Nenhuma oscilação detectada'), findsNothing);
    expect(find.textContaining('Sem banco'), findsOneWidget);
  });

  testWidgets(
    'uso de CPU: leitura nova depois de cortar a série avança no eixo',
    (tester) async {
      final container = coreContainer(
        FakeCoreApi(<String, Object? Function(FakeCall)>{
          'GET /devices': (_) => <Object>[
            <String, dynamic>{'id': 2, 'name': 'Roteador'},
          ],
          'GET /devices/2/metrics': (_) => <Object>[
            // Como a central manda: mais nova primeiro, métricas misturadas.
            for (var i = 58; i >= 0; i--) ...<Object>[
              <String, dynamic>{
                'metricName': 'inBps',
                'metricValue': 9000000,
                'createdAt': '01/12/2026 09:${'$i'.padLeft(2, '0')}:01',
              },
              <String, dynamic>{
                'metricName': 'cpu_usage',
                'metricValue': i,
                'createdAt': '01/12/2026 09:${'$i'.padLeft(2, '0')}:00',
              },
            ],
          ],
        }),
      );
      unawaited(
        container.read(monitorsProvider.notifier).fetchReferenceCatalogs(),
      );
      await _pumpWidget(
        tester,
        container,
        const ResourceUsageWidget(
          metric: 'cpu',
          config: <String, dynamic>{'deviceId': 2},
        ),
      );
      expect(find.textContaining('Roteador'), findsOneWidget);
      expect(find.text('58,0%'), findsOneWidget);
      for (var i = 0; i < 3; i++) {
        emitSse(container, 'metric:recorded', const <String, dynamic>{
          'deviceId': 2,
          'metrics': <Object>[
            <String, dynamic>{'name': 'cpu_usage', 'value': 50},
          ],
        }, timestamp: DateTime.utc(2026, 12, 1, 10, i).toIso8601String());
      }
      await tester.pumpAndSettle();
      final xs = tester
          .widget<MetricLineChart>(find.byType(MetricLineChart))
          .series
          .single
          .points
          .map((p) => p.x)
          .toList();
      expect(xs.last, DateTime.utc(2026, 12, 1, 10, 2).millisecondsSinceEpoch);
      expect(xs.toSet(), hasLength(xs.length));
      expect(xs, List<double>.of(xs)..sort());
    },
  );

  testWidgets('limite com vírgula vale e aviso acima do crítico é barrado', (
    tester,
  ) async {
    SharedPreferences.setMockInitialValues(<String, Object>{
      'netmonitor_dashboard_layout_v2': jsonEncode(<Object>[
        <String, dynamic>{..._widget('cpu_usage', 'CPU do núcleo', 0)},
      ]),
      'netmonitor_dashboard_sync_mode': 'local',
      'netmonitor_dashboard_prompt_dismissed': true,
    });
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{
        ...server(),
        'GET /dashboard/catalog': (_) => <String, dynamic>{
          'widgets': <Object>[
            <String, dynamic>{
              'type': 'cpu_usage',
              'title': 'Uso de CPU',
              'category': 'charts',
              'defaultSize': 'half',
              'area': 'core',
              'configKeys': <String>['warningThreshold', 'criticalThreshold'],
            },
          ],
          'defaultLayout': <Object>[],
        },
        'GET /alerts': (_) => <Object>[],
        'GET /monitors': (_) => <Object>[],
      }),
    );
    await pumpCore(tester, container, const DashboardPage());
    expect(find.text('CPU do núcleo'), findsOneWidget);
    container.read(dashboardProvider.notifier).toggleEditMode(true);
    await tester.pumpAndSettle();
    await tester.tap(find.byTooltip('Configurar widget'));
    await tester.pumpAndSettle();
    await tester.enterText(find.widgetWithText(TextField, 'Aviso (%)'), '95');
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    expect(find.textContaining('menor que o crítico'), findsOneWidget);
    await tester.enterText(find.widgetWithText(TextField, 'Aviso (%)'), '72,5');
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    expect(
      container.read(dashboardProvider).widgets.single.config,
      containsPair('warningThreshold', 72.5),
    );
  });

  testWidgets('eventos sem pausa não adiam a atualização para sempre', (
    tester,
  ) async {
    final container = coreContainer(FakeCoreApi(server()));
    final bus = container.read(sseServiceProvider.notifier);
    var runs = 0;
    for (var i = 0; i < 10; i++) {
      bus.scheduleRefresh('x', () => runs++);
      await tester.pump(const Duration(milliseconds: 300));
    }
    expect(runs, greaterThanOrEqualTo(2));
    await tester.pump(const Duration(seconds: 1));
  });
}
