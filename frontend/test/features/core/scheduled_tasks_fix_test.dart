import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/core/presentation/scheduled_tasks/scheduled_tasks_page.dart';
import 'package:netmonitor_app/features/core/providers/scheduled_tasks_provider.dart';

import 'support/fake_core_api.dart';

Map<String, dynamic> _task({
  bool running = false,
  String? lastStatus = 'success',
  int? ownerId = 1,
  String tool = 'scan_ports',
  Map<String, dynamic> arguments = const <String, dynamic>{},
  String? blockedReason,
}) => <String, dynamic>{
  'id': 1,
  'name': 'Portas do roteador',
  'tool': tool,
  'arguments': arguments,
  'cron': '0 3 * * *',
  'scheduleLabel': 'todo dia às 03:00',
  'enabled': true,
  'origin': 'user',
  'nextRunAt': '2026-12-24T06:00:00Z',
  'lastStatus': lastStatus,
  'ownerId': ownerId,
  'ownerName': ownerId == null ? null : 'Ana',
  'running': running,
  'blockedReason': blockedReason,
  'createdAt': '2026-12-01T10:00:00Z',
  'updatedAt': '2026-12-01T10:00:00Z',
};

final List<Object> _catalog = <Object>[
  <String, dynamic>{
    'name': 'scan_ports',
    'description': 'Testa portas',
    'group': 'diagnostics',
    'groupLabel': 'Diagnóstico',
    'kind': 'test',
    'adminOnly': false,
    'parameters': <String, dynamic>{
      'type': 'object',
      'properties': <String, dynamic>{
        'target': <String, dynamic>{'type': 'string'},
        'ports': <String, dynamic>{
          'type': 'array',
          'items': <String, dynamic>{'type': 'integer'},
          'description': 'Portas TCP.',
        },
      },
      'required': <String>['target'],
    },
  },
];

Map<String, dynamic> _run(int id, String status, {String? message}) =>
    <String, dynamic>{
      'id': id,
      'taskId': 1,
      'trigger': 'manual',
      'status': status,
      'startedAt': '2026-12-20T06:00:00Z',
      'finishedAt': status == 'running' ? null : '2026-12-20T06:00:01Z',
      'durationMs': 1000,
      'message': message,
    };

const Size _phone = Size(360, 1800);

void main() {
  test('resposta atrasada não deixa a tarefa presa em execução', () async {
    final pending = <Completer<Object?>>[];
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /scheduled-tasks': (_) {
        final next = Completer<Object?>();
        pending.add(next);
        return next.future;
      },
    });
    final container = coreContainer(api);
    final notifier = container.read(scheduledTasksProvider.notifier);
    final started = notifier.fetchTasks(quiet: true);
    final finished = notifier.fetchTasks(quiet: true);
    await pumpEventQueue();
    pending[1].complete(<Object>[_task()]);
    await finished;
    pending[0].complete(<Object>[_task(running: true, lastStatus: 'running')]);
    await started;
    expect(
      container.read(scheduledTasksProvider).tasks.single.running,
      isFalse,
    );
  });

  testWidgets('parâmetro de lista vai como lista, e volta ao editar', (
    tester,
  ) async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /scheduled-tasks': (_) => <Object>[
        _task(
          arguments: <String, dynamic>{
            'target': '10.0.0.1',
            'ports': <int>[22, 80],
          },
        ),
      ],
      'GET /scheduled-tasks/catalog': (_) => _catalog,
      'PUT /scheduled-tasks/1': (_) => _task(),
    });
    await pumpCore(
      tester,
      coreContainer(api),
      const ScheduledTasksPage(),
      size: _phone,
    );
    await tester.tap(find.text('Editar'));
    await tester.pumpAndSettle();
    expect(find.text('target *'), findsOneWidget);
    final ports = find.widgetWithText(TextFormField, 'ports');
    expect(find.text('22, 80'), findsOneWidget);
    await tester.enterText(ports, '22, 443, x');
    await tester.ensureVisible(find.text('Salvar alterações'));
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    final body =
        api.to('PUT /scheduled-tasks/1').single.body! as Map<String, dynamic>;
    expect(body['arguments'], <String, dynamic>{
      'target': '10.0.0.1',
      'ports': <Object>[22, 443, 'x'],
    }, reason: 'o que não é número segue para a central recusar com o motivo');
    expect(tester.takeException(), isNull);
  });

  testWidgets('conferência antiga some quando a agenda muda', (tester) async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /scheduled-tasks/catalog': (_) => _catalog,
      'POST /scheduled-tasks/preview': (_) => <String, dynamic>{
        'valid': true,
        'errors': <Object>[],
        'scheduleLabel': 'todo dia às 03:00',
        'nextRuns': <Object>[],
      },
    });
    await pumpCore(tester, coreContainer(api), const ScheduledTasksPage());
    await tester.tap(find.text('Nova tarefa').first);
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.text('Conferir'));
    await tester.tap(find.text('Conferir'));
    await tester.pumpAndSettle();
    expect(find.text('todo dia às 03:00'), findsOneWidget);
    await tester.enterText(
      find.widgetWithText(TextFormField, 'Expressão Cron'),
      '0 5 * * *',
    );
    await tester.pumpAndSettle();
    expect(find.text('todo dia às 03:00'), findsNothing);
  });

  testWidgets('ferramenta de área desligada aparece como é, não outra', (
    tester,
  ) async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /scheduled-tasks': (_) => <Object>[
        _task(
          tool: 'get_docker_hosts',
          blockedReason: 'A área Servidores está desligada',
        ),
      ],
      'GET /scheduled-tasks/catalog': (_) => _catalog,
    });
    await pumpCore(tester, coreContainer(api), const ScheduledTasksPage());
    await tester.tap(find.text('Editar'));
    await tester.pumpAndSettle();
    expect(find.text('get_docker_hosts (indisponível)'), findsOneWidget);
  });

  testWidgets('catálogo que não carregou avisa em vez de abrir vazio', (
    tester,
  ) async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /scheduled-tasks/catalog': (_) => const FakeFailure('Sem catálogo'),
    });
    await pumpCore(tester, coreContainer(api), const ScheduledTasksPage());
    expect(
      find.text('Nenhuma tarefa agendada'),
      findsOneWidget,
      reason: 'a falha do catálogo não é a da lista',
    );
    await tester.tap(find.text('Nova tarefa').first);
    await tester.pumpAndSettle();
    expect(find.text('Sem catálogo'), findsOneWidget);
    expect(find.text('Criar tarefa'), findsNothing);
  });

  testWidgets('histórico mostra a falha de leitura e o desfecho de cada uma', (
    tester,
  ) async {
    var fail = true;
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /scheduled-tasks': (_) => <Object>[_task(ownerId: null)],
      'GET /scheduled-tasks/1/runs': (_) => fail
          ? const FakeFailure('Banco fora do ar')
          : <String, dynamic>{
              'data': <Object>[
                _run(3, 'skipped', message: 'Não rodou às 03:00'),
                _run(2, 'failed', message: 'Alvo não respondeu'),
              ],
              'meta': <String, dynamic>{
                'total': 2,
                'perPage': 25,
                'currentPage': 1,
                'lastPage': 1,
              },
            },
    });
    await pumpCore(
      tester,
      coreContainer(api),
      const ScheduledTasksPage(),
      size: _phone,
    );
    expect(find.text('Sem responsável'), findsOneWidget);
    await tester.tap(find.text('Histórico'));
    await tester.pumpAndSettle();
    expect(find.text('Banco fora do ar'), findsOneWidget);
    expect(find.text('Nenhuma execução registrada ainda'), findsNothing);

    fail = false;
    await tester.tap(find.text('Tentar novamente'));
    await tester.pumpAndSettle();
    expect(find.text('Não rodou'), findsOneWidget);
    expect(find.text('Falhou'), findsOneWidget);
    expect(find.textContaining('Rodada à mão'), findsNWidgets(2));
    expect(tester.takeException(), isNull);
  });

  testWidgets('dono sem acesso à área vê o motivo e só pode parar a tarefa', (
    tester,
  ) async {
    Map<String, dynamic> task({required bool enabled}) => <String, dynamic>{
      ..._task(lastStatus: 'failed', tool: 'get_docker_containers'),
      'enabled': enabled,
      'accessReason': 'Você não tem acesso à área Servidores e Docker.',
      'canRead': false,
      'canStop': true,
    };
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /scheduled-tasks': (_) => <Object>[task(enabled: true)],
      'PUT /scheduled-tasks/1/enabled': (_) => task(enabled: false),
    });
    await pumpCore(
      tester,
      coreContainer(api),
      const ScheduledTasksPage(),
      size: _phone,
    );
    expect(
      find.text('Você não tem acesso à área Servidores e Docker.'),
      findsOneWidget,
    );
    for (final hidden in <String>['Rodar agora', 'Histórico', 'Editar']) {
      expect(find.text(hidden), findsNothing, reason: hidden);
    }
    expect(find.text('Excluir'), findsOneWidget);

    await tester.tap(find.byType(Switch));
    await tester.pumpAndSettle();
    expect(
      api.to('PUT /scheduled-tasks/1/enabled').single.body,
      <String, dynamic>{'enabled': false},
    );
    expect(find.byType(Switch), findsNothing, reason: 'retomar daria 403');
    expect(find.text('Pausada'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('volta do stream relê as tarefas uma vez', (tester) async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /scheduled-tasks': (_) => <Object>[_task()],
    });
    final container = coreContainer(api);
    await pumpCore(tester, container, const ScheduledTasksPage());
    final before = api.to('GET /scheduled-tasks').length;
    emitSse(container, 'stream:connected', <String, dynamic>{});
    emitSse(container, 'stream:resync', <String, dynamic>{});
    await tester.pump(const Duration(seconds: 2));
    await tester.pumpAndSettle();
    expect(api.to('GET /scheduled-tasks'), hasLength(before + 1));
  });

  testWidgets('busca sem resultado não diz que não há tarefas', (tester) async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /scheduled-tasks': (_) => <Object>[_task()],
    });
    await pumpCore(tester, coreContainer(api), const ScheduledTasksPage());
    await tester.enterText(find.byType(TextField).first, 'inexistente');
    await tester.pumpAndSettle();
    expect(find.text('Nenhuma tarefa encontrada'), findsOneWidget);
    await tester.tap(find.text('Limpar busca'));
    await tester.pumpAndSettle();
    expect(find.text('Portas do roteador'), findsOneWidget);
  });
}
