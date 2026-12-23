import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/core/presentation/alerts/alerts_page.dart';
import 'package:netmonitor_app/features/core/providers/alerts_provider.dart';

import 'support/fake_core_api.dart';

Map<String, dynamic> _alert(
  int id, {
  String status = 'active',
  String severity = 'warning',
  Map<String, dynamic>? data,
}) => <String, dynamic>{
  'id': id,
  'title': 'Alerta $id',
  'message': 'mensagem $id',
  'status': status,
  'severity': severity,
  'monitorId': 5,
  'deviceId': 2,
  'device': <String, dynamic>{'id': 2, 'name': 'Roteador'},
  'monitor': <String, dynamic>{'id': 5, 'name': 'Ping da portaria'},
  'startedAt': '2026-12-01T09:00:00Z',
  'createdAt': '2026-12-01T09:00:00Z',
  'data': data,
};

Map<String, dynamic> _rule(
  int id, {
  String name = 'CPU alta',
  String type = 'threshold',
  Map<String, dynamic>? condition,
  int? deviceId,
  int? monitorId,
  int? siteId,
}) => <String, dynamic>{
  'id': id,
  'name': name,
  'type': type,
  'deviceId': deviceId,
  'monitorId': monitorId,
  'siteId': siteId,
  'condition':
      condition ??
      <String, dynamic>{
        'field': 'cpuUsagePercent',
        'operator': 'gt',
        'value': 80,
      },
  'severity': 'warning',
  'durationSeconds': 60,
  'recoveryWindowSeconds': 0,
  'flapThreshold': 0,
  'notificationCooldownSeconds': 0,
  'inhibitWhenParentDown': false,
  'enabled': true,
};

Map<String, dynamic> _logRule() => _rule(
  9,
  name: 'Falha de login',
  type: 'log_pattern',
  condition: <String, dynamic>{
    'field': 'logMatchCount',
    'operator': 'gte',
    'value': 5,
    'pattern': 'failed password',
    'windowSeconds': 300,
  },
);

FakeCoreApi _api(Map<String, Object? Function(FakeCall)> routes) =>
    FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /alerts/root-cause-analysis': (_) => <String, dynamic>{
        'activeClusters': <Object>[],
      },
      ...routes,
    });

void main() {
  testWidgets('falha ao carregar não é mostrada como "sem alertas"', (
    tester,
  ) async {
    var fail = true;
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) =>
          fail ? const FakeFailure('Banco fora do ar') : <Object>[_alert(1)],
    });
    await pumpCore(tester, coreContainer(api), const AlertsPage());

    expect(find.text('Nenhum alerta ativo'), findsNothing);
    expect(find.textContaining('Banco fora do ar'), findsOneWidget);

    fail = false;
    await tester.tap(find.text('Tentar novamente'));
    await tester.pumpAndSettle();
    expect(find.text('Alerta 1'), findsOneWidget);
  });

  testWidgets('filtro sem nenhum alerta ativo não diz que há alertas ocultos', (
    tester,
  ) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[_alert(1, status: 'resolved')],
    });
    await pumpCore(tester, coreContainer(api), const AlertsPage());
    await tester.tap(find.text('Reconhecidos'));
    await tester.pumpAndSettle();
    expect(find.textContaining('fora do filtro'), findsNothing);
    expect(find.text('Nenhum alerta ativo'), findsOneWidget);
  });

  testWidgets('alerta escondido pelo filtro é contado e pode ser revelado', (
    tester,
  ) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[
        _alert(1, status: 'acknowledged'),
        _alert(2, severity: 'critical'),
      ],
    });
    await pumpCore(tester, coreContainer(api), const AlertsPage());
    await tester.tap(find.text('Reconhecidos'));
    await tester.pumpAndSettle();
    expect(find.text('Alerta 2'), findsNothing);
    expect(find.textContaining('1 alerta fora do filtro'), findsOneWidget);
    await tester.tap(find.text('Limpar filtros'));
    await tester.pumpAndSettle();
    expect(find.text('Alerta 2'), findsOneWidget);
  });

  testWidgets('a busca acha pelo nome do monitor', (tester) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[_alert(1)],
    });
    await pumpCore(tester, coreContainer(api), const AlertsPage());
    await tester.enterText(find.byType(TextField).first, 'portaria');
    await tester.pumpAndSettle();
    expect(find.text('Alerta 1'), findsOneWidget);
  });

  testWidgets('reconhecer mostra o andamento, não repete e avisa a falha', (
    tester,
  ) async {
    final answer = Completer<Object?>();
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[_alert(1)],
      'POST /alerts/1/acknowledge': (_) => answer.future,
    });
    await pumpCore(tester, coreContainer(api), const AlertsPage());
    await tester.tap(find.text('Reconhecer'));
    await tester.pump();
    expect(find.text('Reconhecer'), findsNothing);
    await tester.tap(find.text('Reconhecendo…'));
    await tester.pump(const Duration(milliseconds: 100));
    expect(api.to('POST /alerts/1/acknowledge'), hasLength(1));

    answer.complete(const FakeFailure('Sem permissão', status: 403));
    await tester.pumpAndSettle();
    expect(find.textContaining('Sem permissão'), findsOneWidget);
    expect(find.text('Reconhecer'), findsOneWidget);
  });

  testWidgets('silenciado diz até quando e permite alterar o prazo', (
    tester,
  ) async {
    final until = DateTime.now().add(const Duration(hours: 3)).toUtc();
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[
        _alert(
          1,
          status: 'silenced',
          data: <String, dynamic>{'silencedUntil': until.toIso8601String()},
        ),
      ],
    });
    await pumpCore(tester, coreContainer(api), const AlertsPage());
    expect(find.textContaining('Notificações suspensas até'), findsOneWidget);
    expect(find.text('Alterar silêncio'), findsOneWidget);
  });

  testWidgets('remover o silêncio volta a avisar e tira o prazo', (
    tester,
  ) async {
    final until = DateTime.now().add(const Duration(hours: 3)).toUtc();
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[
        _alert(
          1,
          status: 'silenced',
          data: <String, dynamic>{'silencedUntil': until.toIso8601String()},
        ),
      ],
      'DELETE /alerts/1/silence': (_) => <String, dynamic>{'event': _alert(1)},
    });
    await pumpCore(tester, coreContainer(api), const AlertsPage());
    await tester.tap(find.text('Alterar silêncio'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Voltar a avisar agora'));
    await tester.pumpAndSettle();
    expect(api.to('DELETE /alerts/1/silence'), hasLength(1));
    expect(find.textContaining('Notificações suspensas até'), findsNothing);
    expect(find.text('Silenciar'), findsOneWidget);
  });

  testWidgets('silenciar recusa duração inválida em vez de usar outra', (
    tester,
  ) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[_alert(1)],
      'POST /alerts/1/silence': (_) => <String, dynamic>{},
    });
    await pumpCore(tester, coreContainer(api), const AlertsPage());
    await tester.tap(find.text('Silenciar'));
    await tester.pumpAndSettle();
    final field = find.widgetWithText(
      TextField,
      'Duração personalizada (minutos)',
    );
    final submit = find.widgetWithText(FilledButton, 'Silenciar');
    await tester.enterText(field, '');
    await tester.tap(submit);
    await tester.pumpAndSettle();
    expect(api.to('POST /alerts/1/silence'), isEmpty);
    expect(find.textContaining('Informe os minutos'), findsOneWidget);
    expect(find.textContaining('voltam sozinhas'), findsOneWidget);
  });

  testWidgets('falha na correlação não vira "sem correlação"', (tester) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[_alert(1)],
      'GET /alerts/1/correlation': (_) => const FakeFailure('Consulta falhou'),
    });
    await pumpCore(tester, coreContainer(api), const AlertsPage());
    await tester.tap(find.text('Correlação'));
    await tester.pumpAndSettle();
    expect(find.text('Sem correlação disponível'), findsNothing);
    expect(find.textContaining('Consulta falhou'), findsOneWidget);
  });

  testWidgets('abrir direto no histórico carrega e traduz o status', (
    tester,
  ) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (call) => call.query['page'] == null
          ? <Object>[]
          : <String, dynamic>{
              'data': <Object>[
                _alert(1),
                _alert(2, status: 'recovering'),
                _alert(3, status: 'resolved'),
              ],
              'meta': <String, dynamic>{
                'total': 3,
                'perPage': 30,
                'currentPage': 1,
                'lastPage': 1,
              },
            },
    });
    await pumpCore(
      tester,
      coreContainer(api),
      const AlertsPage(initialTab: 'history'),
    );
    expect(find.text('Em alerta'), findsOneWidget);
    expect(find.text('Recuperando'), findsOneWidget);
    expect(find.text('Resolvido'), findsOneWidget);
    expect(find.text('Ativo'), findsNothing);
  });

  testWidgets('falha no histórico aparece com nova tentativa', (tester) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (call) => call.query['page'] == null
          ? <Object>[]
          : const FakeFailure('Histórico indisponível'),
    });
    await pumpCore(
      tester,
      coreContainer(api),
      const AlertsPage(initialTab: 'history'),
    );
    expect(find.text('Histórico vazio'), findsNothing);
    expect(find.textContaining('Histórico indisponível'), findsOneWidget);
  });

  testWidgets('a regra diz a condição e o escopo em português', (tester) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[],
      'GET /alert-rules': (_) => <Object>[_rule(1, monitorId: 5)],
      'GET /monitors': (_) => <Object>[
        <String, dynamic>{'id': 5, 'name': 'Servidor', 'type': 'ping'},
      ],
    });
    await pumpCore(
      tester,
      coreContainer(api),
      const AlertsPage(initialTab: 'rules'),
    );
    expect(find.textContaining('Uso de CPU maior que 80%'), findsOneWidget);
    expect(find.text('Global'), findsNothing);
    expect(find.textContaining('Monitor '), findsOneWidget);
  });

  testWidgets('desligar uma regra envia só a chave e avisa a falha', (
    tester,
  ) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[],
      'GET /alert-rules': (_) => <Object>[_logRule()],
      'PUT /alert-rules/9': (_) => const FakeFailure('Não deu'),
    });
    await pumpCore(
      tester,
      coreContainer(api),
      const AlertsPage(initialTab: 'rules'),
    );
    await tester.tap(find.byType(Switch));
    await tester.pumpAndSettle();
    final body = api.to('PUT /alert-rules/9').single.body! as Map;
    expect(body.containsKey('condition'), isFalse);
    expect(body['enabled'], isFalse);
    expect(find.textContaining('Não deu'), findsOneWidget);
  });

  testWidgets('trocar o dispositivo tira o limite do monitor antigo', (
    tester,
  ) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[],
      'GET /alert-rules': (_) => <Object>[_rule(3, monitorId: 5)],
      'GET /devices': (_) => <Object>[
        <String, dynamic>{'id': 8, 'name': 'Switch'},
      ],
      'PUT /alert-rules/3': (_) => _rule(3, deviceId: 8),
    });
    await pumpCore(
      tester,
      coreContainer(api),
      const AlertsPage(initialTab: 'rules'),
    );
    await tester.tap(find.text('Editar'));
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.text('Todos os dispositivos').last);
    await tester.tap(find.text('Todos os dispositivos').last);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Switch').last);
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.text('Salvar regra'));
    await tester.tap(find.text('Salvar regra'));
    await tester.pumpAndSettle();
    final body = api.to('PUT /alert-rules/3').single.body! as Map;
    expect(body['deviceId'], 8);
    expect(body['monitorId'], isNull);
  });

  testWidgets('desligar a regra diz que os alertas dela foram encerrados', (
    tester,
  ) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[
        <String, dynamic>{..._alert(1), 'alertRuleId': 3},
      ],
      'GET /alert-rules': (_) => <Object>[_rule(3)],
      'PUT /alert-rules/3': (_) => <String, dynamic>{
        ..._rule(3),
        'enabled': false,
      },
    });
    await pumpCore(
      tester,
      coreContainer(api),
      const AlertsPage(initialTab: 'rules'),
    );
    await tester.tap(find.byType(Switch));
    await tester.pumpAndSettle();
    expect(
      find.text('Regra desligada. 1 alerta aberto dela foi encerrado.'),
      findsOneWidget,
    );
  });

  testWidgets('regra de log sem expressão é denunciada', (tester) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[],
      'GET /alert-rules': (_) => <Object>[
        _rule(
          9,
          type: 'log_pattern',
          condition: <String, dynamic>{
            'field': 'logMatchCount',
            'operator': 'gte',
            'value': 5,
          },
        ),
      ],
    });
    await pumpCore(
      tester,
      coreContainer(api),
      const AlertsPage(initialTab: 'rules'),
    );
    expect(find.textContaining('não dispara'), findsOneWidget);
  });

  testWidgets('excluir a regra avisa que os alertas dela também saem', (
    tester,
  ) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[],
      'GET /alert-rules': (_) => <Object>[_rule(1)],
      'DELETE /alert-rules/1': (_) => const FakeFailure('Em uso'),
    });
    await pumpCore(
      tester,
      coreContainer(api),
      const AlertsPage(initialTab: 'rules'),
    );
    await tester.tap(find.text('Excluir'));
    await tester.pumpAndSettle();
    expect(find.textContaining('alertas registrados por ela'), findsOneWidget);
    await tester.tap(find.widgetWithText(FilledButton, 'Excluir'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Em uso'), findsOneWidget);
  });

  testWidgets('falha ao listar regras não convida a recriar tudo', (
    tester,
  ) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[],
      'GET /alert-rules': (_) => const FakeFailure('Sem conexão com o banco'),
    });
    await pumpCore(
      tester,
      coreContainer(api),
      const AlertsPage(initialTab: 'rules'),
    );
    expect(find.text('Nenhuma regra configurada'), findsNothing);
    expect(find.textContaining('Sem conexão com o banco'), findsOneWidget);
  });

  Future<void> openEditor(
    WidgetTester tester,
    FakeCoreApi api, {
    Size size = const Size(1280, 1800),
  }) async {
    await pumpCore(
      tester,
      coreContainer(api),
      const AlertsPage(initialTab: 'rules'),
      size: size,
    );
    await tester.tap(find.text('Editar'));
    await tester.pumpAndSettle();
  }

  testWidgets('editar só o nome não reenvia a condição e guarda o escopo', (
    tester,
  ) async {
    final rule = _logRule()..['deviceId'] = 77;
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[],
      'GET /alert-rules': (_) => <Object>[rule],
      'PUT /alert-rules/9': (call) => <String, dynamic>{
        ...rule,
        ...(call.body! as Map).cast<String, dynamic>(),
      },
    });
    await openEditor(tester, api);
    // O dispositivo não veio na lista: não pode aparecer como "Global".
    expect(find.textContaining('Dispositivo #77'), findsWidgets);
    await tester.enterText(
      find.widgetWithText(TextFormField, 'Nome da regra'),
      'Outro nome',
    );
    await tester.tap(find.text('Salvar regra'));
    await tester.pumpAndSettle();
    final body = api.to('PUT /alert-rules/9').single.body! as Map;
    expect(body['name'], 'Outro nome');
    expect(body.containsKey('condition'), isFalse);
    expect(body['deviceId'], 77);
  });

  testWidgets('limiar com vírgula vai como número e a prévia o mostra', (
    tester,
  ) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[],
      'GET /alert-rules': (_) => <Object>[_rule(1)],
      'PUT /alert-rules/1': (_) => _rule(1),
    });
    await openEditor(tester, api);
    final value = find.widgetWithText(TextFormField, 'Valor de referência');
    await tester.enterText(value, 'abc');
    await tester.tap(find.text('Salvar regra'));
    await tester.pumpAndSettle();
    expect(api.to('PUT /alert-rules/1'), isEmpty);
    await tester.enterText(value, '92,5');
    await tester.pumpAndSettle();
    expect(
      find.textContaining('Uso de CPU maior que 92,5% por 1 min'),
      findsOneWidget,
    );
    await tester.tap(find.text('Salvar regra'));
    await tester.pumpAndSettle();
    final body = api.to('PUT /alert-rules/1').single.body! as Map;
    expect((body['condition'] as Map)['value'], 92.5);
  });

  testWidgets('o estado "2" da porta continua texto ao editar', (tester) async {
    final rule = _rule(
      1,
      condition: <String, dynamic>{
        'field': 'ifOperStatus',
        'operator': 'eq',
        'value': '2',
      },
    );
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[],
      'GET /alert-rules': (_) => <Object>[rule],
      'PUT /alert-rules/1': (_) => rule,
    });
    await openEditor(tester, api);
    await tester.tap(find.text('igual a'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('diferente de').last);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Salvar regra'));
    await tester.pumpAndSettle();
    final body = api.to('PUT /alert-rules/1').single.body! as Map;
    expect((body['condition'] as Map)['value'], '2');
  });

  testWidgets('duração inválida é recusada em vez de virar 60 s', (
    tester,
  ) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[],
      'GET /alert-rules': (_) => <Object>[_rule(1)],
      'PUT /alert-rules/1': (_) => _rule(1),
    });
    await openEditor(tester, api);
    await tester.enterText(
      find.widgetWithText(TextFormField, 'Confirmar por'),
      '1,5',
    );
    await tester.tap(find.text('Salvar regra'));
    await tester.pumpAndSettle();
    expect(api.to('PUT /alert-rules/1'), isEmpty);
  });

  testWidgets('nova regra: trocar o tipo já traz a condição dele', (
    tester,
  ) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[],
      'POST /alert-rules': (_) => _rule(4),
    });
    await pumpCore(tester, coreContainer(api), const AlertsPage());
    await tester.tap(find.text('Nova regra'));
    await tester.pumpAndSettle();
    await tester.enterText(
      find.widgetWithText(TextFormField, 'Nome da regra'),
      'Lento',
    );
    await tester.tap(find.text('Dispositivo offline'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Latência alta').last);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Criar regra'));
    await tester.pumpAndSettle();
    final body = api.to('POST /alert-rules').single.body! as Map;
    expect(body['condition'], <String, dynamic>{
      'field': 'latencyMs',
      'operator': 'gt',
      'value': 200,
    });
  });

  Map<String, dynamic> template(String key, {bool applicable = true}) =>
      <String, dynamic>{
        'key': key,
        'name': 'Modelo $key',
        'description': 'd',
        'category': 'geral',
        'type': 'threshold',
        'condition': <String, dynamic>{
          'field': 'latencyMs',
          'operator': 'gt',
          'value': 200,
        },
        'severity': 'warning',
        'durationSeconds': 60,
        'applicable': applicable,
      };

  testWidgets('catálogo com falha diz o erro, não "nenhum template"', (
    tester,
  ) async {
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[],
      'GET /alert-rules/catalog': (_) => const FakeFailure('Catálogo caiu'),
    });
    await pumpCore(tester, coreContainer(api), const AlertsPage());
    await tester.tap(find.text('Catálogo'));
    await tester.pumpAndSettle();
    expect(find.text('Nenhum template disponível'), findsNothing);
    expect(find.textContaining('Catálogo caiu'), findsOneWidget);
  });

  testWidgets('catálogo: falha mantém a seleção e o que não se aplica trava', (
    tester,
  ) async {
    var fail = true;
    final api = _api(<String, Object? Function(FakeCall)>{
      'GET /alerts': (_) => <Object>[],
      'GET /alert-rules/catalog': (_) => <String, dynamic>{
        'templates': <Object>[template('a'), template('b', applicable: false)],
        'categories': <String, String>{'geral': 'Geral'},
      },
      'POST /alert-rules/catalog': (_) => fail
          ? const FakeFailure('Tente depois')
          : <String, dynamic>{
              'created': <Object>[],
              'skipped': <Object>['a'],
            },
    });
    await pumpCore(tester, coreContainer(api), const AlertsPage());
    await tester.tap(find.text('Catálogo'));
    await tester.pumpAndSettle();
    final boxes = tester
        .widgetList<CheckboxListTile>(find.byType(CheckboxListTile))
        .toList();
    expect(boxes[1].onChanged, isNull);
    await tester.tap(find.byType(CheckboxListTile).first);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Aplicar selecionadas (1)'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Tente depois'), findsOneWidget);
    expect(find.text('Aplicar selecionadas (1)'), findsOneWidget);

    fail = false;
    await tester.tap(find.text('Aplicar selecionadas (1)'));
    await tester.pumpAndSettle();
    expect(find.textContaining('já existia'), findsOneWidget);
  });

  for (final (name, size, dark) in const <(String, Size, bool)>[
    ('360 px claro', Size(360, 800), false),
    ('360 px escuro', Size(360, 800), true),
    ('desktop escuro', Size(1400, 900), true),
  ]) {
    testWidgets('a Central cabe em $name', (tester) async {
      final api = _api(<String, Object? Function(FakeCall)>{
        'GET /alerts': (_) => <Object>[
          _alert(1),
          _alert(2, status: 'silenced'),
        ],
        'GET /alert-rules': (_) => <Object>[_logRule()],
      });
      final container = coreContainer(api);
      await pumpCore(
        tester,
        container,
        const AlertsPage(initialTab: 'rules'),
        size: size,
        dark: dark,
      );
      await tester.tap(find.text('Editar'));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(container.read(alertsProvider).rulesLoaded, isTrue);
    });
  }
}
