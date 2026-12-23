import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/network/pages/link_tests_page.dart';
import 'package:netmonitor_app/features/network/providers/link_tests_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';

import 'support/fake_api.dart';

Map<String, dynamic> _leg(
  int seq,
  String a,
  String b, {
  String status = 'succeeded',
  double? forward,
  double? reverse,
  String? error,
  List<Map<String, dynamic>> stages = const <Map<String, dynamic>>[],
  List<Map<String, dynamic>> samples = const <Map<String, dynamic>>[],
  List<Map<String, dynamic>> health = const <Map<String, dynamic>>[],
}) => <String, dynamic>{
  'seq': seq,
  'kind': 'link',
  'status': status,
  'durationS': 5,
  'a': <String, dynamic>{'kind': 'device', 'deviceId': seq, 'name': a},
  'b': <String, dynamic>{'kind': 'device', 'deviceId': seq + 1, 'name': b},
  'forwardBps': forward,
  'reverseBps': reverse,
  'error': error,
  'stages': stages,
  'samples': samples,
  'health': health,
};

Map<String, dynamic> _test(
  int id, {
  String status = 'succeeded',
  String kind = 'link',
  List<Map<String, dynamic>>? legs,
  String? error,
}) => <String, dynamic>{
  'id': id,
  'kind': kind,
  'status': status,
  'origin': 'user',
  'spec': <String, dynamic>{'durationS': 5, 'direction': 'both', 'streams': 1},
  'legs':
      legs ??
      <Object?>[
        _leg(1, 'Roteador$id', 'Switch$id', forward: 1e8, reverse: 2e8),
      ],
  'summary': <String, dynamic>{'minForwardBps': 1e8, 'minReverseBps': 2e8},
  'error': error,
  'createdAt': '2026-12-20T10:00:0${id % 10}Z',
};

Map<String, dynamic> _page(List<Map<String, dynamic>> items, {int? total}) =>
    <String, dynamic>{
      'items': items,
      'page': 1,
      'perPage': 20,
      'total': total ?? items.length,
    };

Map<String, dynamic> _sample(int tMs, double bps, [String flow = 'forward']) =>
    <String, dynamic>{'flow': flow, 'bps': bps, 'tMs': tMs, 'atMs': tMs};

const Map<String, dynamic> _schedule = <String, dynamic>{
  'id': 5,
  'name': 'Noturno',
  'kind': 'server',
  'targetDeviceId': 1,
  'spec': <String, dynamic>{'durationS': 5, 'direction': 'both', 'streams': 1},
  'intervalMinutes': 60,
  'enabled': true,
};

FakeApi _api([
  Map<String, FakeHandler> extra = const <String, FakeHandler>{},
]) => FakeApi(<String, FakeHandler>{
  'GET /devices': (_) => <Object?>[
    <String, dynamic>{'id': 1, 'name': 'Borda', 'ipAddress': '192.0.2.1'},
    <String, dynamic>{'id': 2, 'name': 'Núcleo', 'ipAddress': '192.0.2.2'},
  ],
  'GET /topology': (_) => <String, dynamic>{
    'nodes': <Object?>[],
    'edges': <Object?>[],
  },
  'GET /link-tests': (_) => _page(<Map<String, dynamic>>[_test(1)]),
  'GET /link-test-schedules': (_) => <Object?>[],
  ...extra,
});

class _ManualSse extends SseService {
  @override
  RealtimeState build() =>
      const RealtimeState(connectionState: SseConnectionState.connected);

  void to(SseConnectionState next) =>
      state = state.copyWith(connectionState: next);
}

void main() {
  group('estado', () {
    test('resposta atrasada de um filtro antigo não vence o novo', () async {
      final slow = Completer<Object?>();
      final container = containerWithApi(
        _api(<String, FakeHandler>{
          'GET /link-tests': (call) => call.query['status'] == 'failed'
              ? _page(<Map<String, dynamic>>[_test(2, status: 'failed')])
              : slow.future,
        }),
      );
      final notifier = container.read(linkTestsProvider.notifier);
      final old = notifier.fetchPage();
      await notifier.fetchPage(status: 'failed');
      slow.complete(_page(<Map<String, dynamic>>[_test(1)]));
      await old;
      expect(
        container.read(linkTestsProvider).pageItems.map((t) => t.id),
        <int>[2],
      );
    });

    test('lista atrasada não devolve à fila um teste já terminado', () async {
      final gate = Completer<Object?>();
      final container = containerWithApi(
        _api(<String, FakeHandler>{'GET /link-tests': (_) => gate.future}),
      );
      final notifier = container.read(linkTestsProvider.notifier);
      final loading = notifier.fetchPage();
      await Future<void>.delayed(Duration.zero);
      notifier.applyUpdated(_test(1));
      gate.complete(_page(<Map<String, dynamic>>[_test(1, status: 'running')]));
      await loading;
      final state = container.read(linkTestsProvider);
      expect(state.pageItems.single.status, 'succeeded');
      expect(state.tests[1]!.status, 'succeeded');
    });

    test('teste ao vivo fora do filtro não entra na página', () async {
      final container = containerWithApi(
        _api(<String, FakeHandler>{
          'GET /link-tests': (_) =>
              _page(<Map<String, dynamic>>[_test(1, status: 'failed')]),
        }),
      );
      final notifier = container.read(linkTestsProvider.notifier);
      await notifier.fetchPage(status: 'failed');
      notifier.applyUpdated(_test(9, status: 'running'));
      var state = container.read(linkTestsProvider);
      expect(state.pageItems.map((t) => t.id), <int>[1]);
      expect(state.total, 1);
      notifier.applyUpdated(_test(9, status: 'failed'));
      state = container.read(linkTestsProvider);
      expect(state.pageItems.map((t) => t.id), <int>[9, 1]);
      expect(state.total, 2);
    });

    test(
      'abrir um teste antigo pelo link não muda a lista nem o total',
      () async {
        final container = containerWithApi(
          _api(<String, FakeHandler>{
            'GET /link-tests': (_) =>
                _page(<Map<String, dynamic>>[_test(9)], total: 40),
            'GET /link-tests/3': (_) => _test(3),
          }),
        );
        final notifier = container.read(linkTestsProvider.notifier);
        await notifier.fetchPage();
        await notifier.fetchDetail(3);
        final state = container.read(linkTestsProvider);
        expect(state.tests[3], isNotNull);
        expect(state.pageItems.map((t) => t.id), <int>[9]);
        expect(state.total, 40);
      },
    );

    test(
      'detalhe carregado não apaga as amostras que chegaram depois',
      () async {
        final gate = Completer<Object?>();
        final container = containerWithApi(
          _api(<String, FakeHandler>{'GET /link-tests/1': (_) => gate.future}),
        );
        final notifier = container.read(linkTestsProvider.notifier);
        final loading = notifier.fetchDetail(1);
        await Future<void>.delayed(Duration.zero);
        notifier.applySample(<String, dynamic>{
          'testId': 1,
          'legSeq': 1,
          ..._sample(3000, 30),
        });
        gate.complete(
          _test(
            1,
            status: 'running',
            legs: <Map<String, dynamic>>[
              _leg(
                1,
                'A',
                'B',
                status: 'running',
                samples: <Map<String, dynamic>>[
                  _sample(1000, 10),
                  _sample(2000, 20),
                ],
              ),
            ],
          ),
        );
        await loading;
        expect(
          container
              .read(linkTestsProvider)
              .samplesFor(1, 1, 'forward')
              .map((s) => s.tMs),
          <int>[1000, 2000, 3000],
        );
      },
    );

    test('agendamento apagado por outra pessoa não dispara o teste', () async {
      final api = _api(<String, FakeHandler>{
        'POST /link-test-schedules/5/run': (_) => const FakeFailure(
          404,
          <String, dynamic>{'message': 'Agendamento não encontrado'},
        ),
        'POST /link-tests': (_) => _test(8, status: 'running'),
        'GET /link-test-schedules': (_) => <Object?>[_schedule],
      });
      final container = containerWithApi(api);
      final notifier = container.read(linkTestsProvider.notifier);
      await notifier.fetchSchedules();
      final sched = container.read(linkTestsProvider).schedules.single;
      await expectLater(notifier.runScheduleNow(sched), throwsA(anything));
      expect(api.callsTo('POST /link-tests'), isEmpty);
    });
  });

  group('histórico', () {
    testWidgets('falha ao carregar aparece e dá para repetir', (tester) async {
      var ok = false;
      await pumpWithApi(
        tester,
        _api(<String, FakeHandler>{
          'GET /link-tests': (_) => ok
              ? _page(<Map<String, dynamic>>[_test(1)])
              : const FakeFailure(500, <String, dynamic>{
                  'message': 'Banco fora.',
                }),
        }),
        const LinkTestsPage(),
      );
      expect(find.textContaining('Banco fora.'), findsOneWidget);
      expect(find.text('Nenhum teste de velocidade registrado'), findsNothing);
      ok = true;
      await tester.tap(find.text('Tentar novamente'));
      await tester.pumpAndSettle();
      expect(find.text('Roteador1 -> Switch1'), findsOneWidget);
    });

    testWidgets('vazio por causa do filtro oferece limpar', (tester) async {
      await pumpWithApi(
        tester,
        _api(<String, FakeHandler>{
          'GET /link-tests': (call) => _page(
            call.query.containsKey('deviceId')
                ? <Map<String, dynamic>>[]
                : <Map<String, dynamic>>[_test(1)],
          ),
        }),
        const LinkTestsPage(initialDeviceId: 2),
      );
      expect(find.text('Nenhum teste com estes filtros'), findsOneWidget);
      await tester.tap(find.text('Limpar filtros'));
      await tester.pumpAndSettle();
      expect(find.text('Roteador1 -> Switch1'), findsOneWidget);
    });

    testWidgets('resultado parcial é traduzido e diz o que falhou', (
      tester,
    ) async {
      final partial = _test(
        4,
        status: 'partial',
        legs: <Map<String, dynamic>>[
          _leg(1, 'Borda', 'Núcleo', forward: 1e8, reverse: 2e8),
          _leg(
            2,
            'Núcleo',
            'AP',
            status: 'failed',
            error: 'A perna B não respondeu.',
          ),
        ],
      );
      await pumpWithApi(
        tester,
        _api(<String, FakeHandler>{
          'GET /link-tests': (_) => _page(<Map<String, dynamic>>[partial]),
          'GET /link-tests/4': (_) => partial,
        }),
        const LinkTestsPage(),
      );
      expect(find.text('Parcial'), findsOneWidget);
      await tester.tap(find.text('Borda -> AP'));
      await tester.pumpAndSettle();
      expect(find.text('O trecho B não respondeu.'), findsNothing);
      expect(find.textContaining('trecho B não respondeu.'), findsOneWidget);
      final card = tester.widget<SectionCard>(
        find.descendant(
          of: find.byType(FocusedLinkTestCard),
          matching: find.byType(SectionCard),
        ),
      );
      expect(card.iconTone.name, 'warning');
    });

    testWidgets('teste que não abre avisa em vez de não fazer nada', (
      tester,
    ) async {
      await pumpWithApi(
        tester,
        _api(<String, FakeHandler>{
          'GET /link-tests/77': (_) => const FakeFailure(404, <String, dynamic>{
            'message': 'Teste não encontrado',
          }),
        }),
        const LinkTestsPage(initialTestId: 77),
      );
      expect(find.textContaining('Teste não encontrado'), findsOneWidget);
    });

    testWidgets('comparar marca o escolhido, desmarca e exige outro teste', (
      tester,
    ) async {
      await pumpWithApi(
        tester,
        _api(<String, FakeHandler>{
          'GET /link-tests': (_) =>
              _page(<Map<String, dynamic>>[_test(2), _test(1)]),
        }),
        const LinkTestsPage(),
      );
      final buttons = find.byTooltip('Comparar resultado');
      expect(buttons, findsNWidgets(2));
      await tester.tap(buttons.first);
      await tester.pumpAndSettle();
      expect(
        find.text('Escolha outro teste para comparar com #2'),
        findsOneWidget,
      );
      await tester.tap(find.byTooltip('Tirar da comparação'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Escolha outro teste'), findsNothing);

      await tester.tap(find.byTooltip('Comparar resultado').first);
      await tester.pumpAndSettle();
      await tester.tap(find.byTooltip('Comparar resultado').first);
      await tester.pumpAndSettle();
      expect(find.byType(LinkTestComparisonCard), findsOneWidget);
      await tester.tap(find.byTooltip('Tirar da comparação').first);
      await tester.pumpAndSettle();
      expect(find.byType(LinkTestComparisonCard), findsNothing);
      expect(
        find.text('Escolha outro teste para comparar com #1'),
        findsOneWidget,
      );
    });
  });

  group('teste em andamento', () {
    testWidgets('fechar o painel fecha mesmo com o teste rodando', (
      tester,
    ) async {
      await pumpWithApi(
        tester,
        _api(<String, FakeHandler>{
          'GET /link-tests': (_) =>
              _page(<Map<String, dynamic>>[_test(1, status: 'running')]),
        }),
        const LinkTestsPage(),
      );
      expect(find.byType(FocusedLinkTestCard), findsOneWidget);
      await tester.tap(find.byTooltip('Fechar painel'));
      await tester.pumpAndSettle();
      expect(find.byType(FocusedLinkTestCard), findsNothing);
    });

    testWidgets('cancelar não aceita clique duplo', (tester) async {
      final gate = Completer<Object?>();
      final api = _api(<String, FakeHandler>{
        'GET /link-tests': (_) =>
            _page(<Map<String, dynamic>>[_test(1, status: 'running')]),
        'POST /link-tests/1/cancel': (_) => gate.future,
      });
      await pumpWithApi(tester, api, const LinkTestsPage());
      await tester.tap(find.text('Cancelar'));
      await tester.pump();
      expect(find.text('Cancelando...'), findsOneWidget);
      await tester.tap(find.text('Cancelando...'), warnIfMissed: false);
      await tester.pump();
      gate.complete(<String, dynamic>{});
      await tester.pumpAndSettle();
      expect(api.callsTo('POST /link-tests/1/cancel').length, 1);
    });

    testWidgets('gráfico acompanha o trecho que está medindo, com legenda', (
      tester,
    ) async {
      final running = _test(
        1,
        status: 'running',
        legs: <Map<String, dynamic>>[
          _leg(1, 'Borda', 'Núcleo', forward: 1e8, reverse: 2e8),
          _leg(2, 'Núcleo', 'AP', status: 'running'),
        ],
      );
      final container = await pumpWithApi(
        tester,
        _api(<String, FakeHandler>{
          'GET /link-tests': (_) => _page(<Map<String, dynamic>>[running]),
        }),
        const LinkTestsPage(),
      );
      container.read(linkTestsProvider.notifier)
        ..applySample(<String, dynamic>{
          'testId': 1,
          'legSeq': 2,
          ..._sample(1000, 5e7),
        })
        ..applyHealth(<String, dynamic>{
          'testId': 1,
          'legSeq': 2,
          'deviceId': 2,
          'atMs': 1000,
          'cpu': 40,
        })
        ..applyHealth(<String, dynamic>{
          'testId': 1,
          'legSeq': 2,
          'deviceId': 3,
          'atMs': 1000,
          'cpu': 90,
        });
      await tester.pumpAndSettle();
      final charts = tester
          .widgetList<MetricLineChart>(find.byType(MetricLineChart))
          .toList();
      expect(charts.length, 2);
      expect(charts.first.series.first.points.single.y, 5e7);
      expect(find.text('Medindo Núcleo -> AP'), findsOneWidget);
      expect(find.text('Ida'), findsOneWidget);
      expect(find.text('Volta'), findsOneWidget);
      // CPU: uma linha por equipamento, não as duas numa só.
      expect(charts.last.series.map((s) => s.name), <String>['Núcleo', 'AP']);
    });

    testWidgets('fim perdido numa queda do tempo real é recuperado', (
      tester,
    ) async {
      late _ManualSse sse;
      final container = await pumpWithApi(
        tester,
        _api(<String, FakeHandler>{
          'GET /link-tests': (_) =>
              _page(<Map<String, dynamic>>[_test(1, status: 'running')]),
          'GET /link-tests/1': (_) => _test(1),
        }),
        const LinkTestsPage(),
        overrides: [sseServiceProvider.overrideWith(() => sse = _ManualSse())],
      );
      container.read(sseServiceProvider);
      sse.to(SseConnectionState.reconnecting);
      await tester.pumpAndSettle();
      expect(find.text('Em execução'), findsWidgets);
      sse.to(SseConnectionState.connected);
      await tester.pumpAndSettle();
      expect(find.text('Em execução'), findsNothing);
    });
  });

  group('assistente', () {
    Future<ProviderContainer> open(WidgetTester tester, FakeApi api) async {
      final container = await pumpWithApi(tester, api, const LinkTestsPage());
      await tester.tap(find.text('Novo Teste'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Equipamento destino'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Borda').last);
      await tester.pumpAndSettle();
      return container;
    }

    Map<String, dynamic> plan() => <String, dynamic>{
      'kind': 'server',
      'legs': <Object?>[_leg(1, 'Central', 'Borda', status: 'pending')],
      'estimatedSeconds': 12,
      'warnings': <Object?>[],
      'blocking': <Object?>[],
      'fixes': <Object?>[],
    };

    testWidgets('avisa que o teste ocupa o enlace', (tester) async {
      await open(
        tester,
        _api(<String, FakeHandler>{'POST /link-tests/plan': (_) => plan()}),
      );
      expect(find.textContaining('ocupa toda a banda'), findsOneWidget);
    });

    testWidgets('troca de destino que falha não deixa o plano antigo valer', (
      tester,
    ) async {
      await open(
        tester,
        _api(<String, FakeHandler>{
          'POST /link-tests/plan': (call) => call.json['targetDeviceId'] == 1
              ? plan()
              : const FakeFailure(422, <String, dynamic>{
                  'message': 'Destino sem rota.',
                }),
        }),
      );
      expect(find.text('Iniciar Teste'), findsOneWidget);
      await tester.tap(find.text('Borda').last);
      await tester.pumpAndSettle();
      await tester.tap(find.text('Núcleo').last);
      await tester.pumpAndSettle();
      expect(find.textContaining('Destino sem rota.'), findsOneWidget);
      expect(find.text('Iniciar Teste'), findsNothing);
    });

    testWidgets('origem igual ao destino esvazia o campo do destino', (
      tester,
    ) async {
      await open(
        tester,
        _api(<String, FakeHandler>{'POST /link-tests/plan': (_) => plan()}),
      );
      await tester.tap(find.text('A -> B'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Equipamento origem'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Borda').last);
      await tester.pumpAndSettle();
      // Só sobra o Núcleo como destino: é ele que a tela mostra.
      final target = find.ancestor(
        of: find.text('Equipamento destino'),
        matching: find.byType(InputDecorator),
      );
      expect(
        find.descendant(of: target, matching: find.text('Núcleo')),
        findsOneWidget,
      );
    });

    testWidgets('limite inválido é apontado, não ignorado', (tester) async {
      final api = _api(<String, FakeHandler>{
        'POST /link-tests/plan': (_) => plan(),
      });
      await open(tester, api);
      final field = find.widgetWithText(
        TextField,
        'Limite de banda opcional (Mbps)',
      );
      await tester.enterText(field, '10,5');
      await tester.pump(const Duration(seconds: 1));
      await tester.pumpAndSettle();
      expect(
        find.text('Use um número inteiro maior que zero.'),
        findsOneWidget,
      );
      final start = tester.widget<FilledButton>(
        find.byKey(const Key('link-test-start-btn')),
      );
      expect(start.onPressed, isNull);
    });
  });

  group('agendamentos', () {
    FakeApi api(
      Map<String, dynamic> schedule, [
      Map<String, FakeHandler> extra = const <String, FakeHandler>{},
    ]) => _api(<String, FakeHandler>{
      'GET /link-test-schedules': (_) => <Object?>[schedule],
      ...extra,
    });

    testWidgets('pausado não promete próxima; mostra a última', (tester) async {
      await pumpWithApi(
        tester,
        api(<String, dynamic>{
          ..._schedule,
          'enabled': false,
          'nextRunAt': '2099-01-01T00:00:00Z',
          'lastRunAt': DateTime.now()
              .toUtc()
              .subtract(const Duration(hours: 2))
              .toIso8601String(),
          'lastStatus': 'partial',
        }),
        const LinkTestsPage(initialTab: 'schedules'),
      );
      expect(find.text('Pausado'), findsOneWidget);
      expect(find.textContaining('Próxima'), findsNothing);
      expect(find.textContaining('Última: Parcial'), findsOneWidget);
    });

    testWidgets('falha ao carregar não vira "nenhum agendamento"', (
      tester,
    ) async {
      await pumpWithApi(
        tester,
        _api(<String, FakeHandler>{
          'GET /link-test-schedules': (_) => const FakeFailure(
            500,
            <String, dynamic>{'message': 'Agenda fora.'},
          ),
        }),
        const LinkTestsPage(initialTab: 'schedules'),
      );
      expect(find.textContaining('Agenda fora.'), findsOneWidget);
      expect(find.text('Nenhum agendamento configurado'), findsNothing);
    });

    testWidgets('"Executar agora" avisa do enlace e não repete o pedido', (
      tester,
    ) async {
      final gate = Completer<Object?>();
      final fake = api(_schedule, <String, FakeHandler>{
        'POST /link-test-schedules/5/run': (_) => gate.future,
      });
      await pumpWithApi(
        tester,
        fake,
        const LinkTestsPage(initialTab: 'schedules'),
      );
      await tester.tap(find.byTooltip('Executar agora'));
      await tester.pumpAndSettle();
      expect(find.textContaining('ocupa toda a banda'), findsOneWidget);
      await tester.tap(find.text('Executar'));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
      await tester.tap(find.byTooltip('Executar agora'), warnIfMissed: false);
      await tester.pump();
      gate.complete(<String, dynamic>{'id': 9});
      await tester.pumpAndSettle();
      expect(fake.callsTo('POST /link-test-schedules/5/run').length, 1);
    });

    Future<void> openEdit(WidgetTester tester, FakeApi fake) async {
      await pumpWithApi(
        tester,
        fake,
        const LinkTestsPage(initialTab: 'schedules'),
      );
      await tester.tap(find.byTooltip('Editar'));
      await tester.pumpAndSettle();
    }

    Finder field(String label) => find.widgetWithText(TextField, label);

    testWidgets('intervalo, duração e janela inválidos são apontados', (
      tester,
    ) async {
      final fake = api(_schedule, <String, FakeHandler>{
        'PUT /link-test-schedules/5': (_) => _schedule,
      });
      await openEdit(tester, fake);
      expect(find.textContaining('hora do servidor'), findsOneWidget);
      expect(find.textContaining('ocupa toda a banda'), findsOneWidget);

      Future<void> attempt(String label, String value, String message) async {
        final before = tester.widget<TextField>(field(label)).controller!.text;
        await tester.enterText(field(label), value);
        await tester.ensureVisible(find.text('Salvar'));
        await tester.tap(find.text('Salvar'));
        await tester.pumpAndSettle();
        expect(find.textContaining(message), findsOneWidget, reason: value);
        await tester.enterText(field(label), before);
      }

      await attempt('Intervalo (min)', '5', 'entre 15 e 10080 minutos');
      await attempt('Intervalo (min)', '20000', 'entre 15 e 10080 minutos');
      await attempt('Duração (s)', '90', 'entre 1 e 60 segundos');
      await attempt('Janela início (HH:MM)', '22:00', 'início e o fim');
      await tester.enterText(field('Janela fim (HH:MM)'), '06:00');
      await attempt('Janela início (HH:MM)', '25:00', 'Use HH:MM');
      expect(fake.callsTo('PUT /link-test-schedules/5'), isEmpty);
    });

    testWidgets('janela que cruza a meia-noite é aceita', (tester) async {
      final fake = api(_schedule, <String, FakeHandler>{
        'PUT /link-test-schedules/5': (_) => _schedule,
      });
      await openEdit(tester, fake);
      await tester.enterText(field('Janela início (HH:MM)'), '22:00');
      await tester.enterText(field('Janela fim (HH:MM)'), '6:00');
      await tester.ensureVisible(find.text('Salvar'));
      await tester.tap(find.text('Salvar'));
      await tester.pumpAndSettle();
      final body = fake.callsTo('PUT /link-test-schedules/5').single.json;
      expect(body['windowStart'], '22:00');
      expect(body['windowEnd'], '06:00');
      expect(body['intervalMinutes'], 60);
    });
  });

  testWidgets('360 px: parcial com painel aberto não estoura', (tester) async {
    await pumpWithApi(
      tester,
      _api(<String, FakeHandler>{
        'GET /link-tests': (_) => _page(<Map<String, dynamic>>[
          _test(
            1,
            status: 'running',
            legs: <Map<String, dynamic>>[
              _leg(1, 'Borda da matriz com nome longo', 'Núcleo'),
              _leg(
                2,
                'Núcleo',
                'AP',
                status: 'failed',
                error: 'O equipamento recusou a conexão na porta de teste.',
              ),
            ],
          ),
        ]),
      }),
      const LinkTestsPage(),
      size: const Size(360, 740),
    );
    expect(tester.takeException(), isNull);
  });
}
