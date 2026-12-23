import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/features/core/presentation/maintenance/maintenance_windows_page.dart';
import 'package:netmonitor_app/features/core/providers/maintenance_windows_provider.dart';

import 'support/fake_core_api.dart';

Map<String, dynamic> _window(
  int id,
  String name, {
  required Duration start,
  required Duration end,
}) {
  final now = DateTime.now().toUtc();
  return <String, dynamic>{
    'id': id,
    'siteId': 4,
    'name': name,
    'startsAt': now.add(start).toIso8601String(),
    'endsAt': now.add(end).toIso8601String(),
  };
}

void main() {
  FakeCoreApi api({
    Object? Function(FakeCall)? list,
    Object? Function(FakeCall)? post,
  }) => FakeCoreApi(<String, Object? Function(FakeCall)>{
    'GET /sites': (_) => <Object>[
      <String, dynamic>{'id': 4, 'name': 'Matriz'},
    ],
    'GET /devices': (_) => <Object>[],
    'GET /probes': (_) => <Object>[],
    'GET /maintenance-windows':
        list ??
        (_) => <Object>[
          _window(
            1,
            'Troca do switch',
            start: const Duration(hours: -1),
            end: const Duration(hours: 1),
          ),
        ],
    'POST /maintenance-windows': post ?? (_) => <String, dynamic>{'id': 9},
    'DELETE /maintenance-windows/1': (_) => <String, dynamic>{},
  });

  testWidgets('escopo pelo nome e consequência de excluir a janela em curso', (
    tester,
  ) async {
    await pumpCore(
      tester,
      coreContainer(api()),
      const MaintenanceWindowsPage(),
    );
    expect(find.textContaining('Matriz'), findsOneWidget);
    await tester.tap(find.text('Excluir'));
    await tester.pumpAndSettle();
    expect(find.textContaining('voltam a ser enviados agora'), findsOneWidget);
  });

  testWidgets('filtro sem resultado não diz que não há janela', (tester) async {
    await pumpCore(
      tester,
      coreContainer(api()),
      const MaintenanceWindowsPage(),
    );
    await tester.tap(find.text('Encerradas'));
    await tester.pumpAndSettle();
    expect(find.text('Nenhuma janela de manutenção'), findsNothing);
    await tester.tap(find.text('Limpar filtros'));
    await tester.pumpAndSettle();
    expect(find.text('Troca do switch'), findsOneWidget);
  });

  testWidgets('releitura que falhou aparece com a lista antiga na tela', (
    tester,
  ) async {
    var fail = false;
    final container = coreContainer(
      api(
        list: (_) => fail
            ? const FakeFailure('Banco fora')
            : <Object>[
                _window(
                  1,
                  'Troca do switch',
                  start: const Duration(hours: -1),
                  end: const Duration(hours: 1),
                ),
              ],
      ),
    );
    await pumpCore(tester, container, const MaintenanceWindowsPage());
    fail = true;
    final reading = container
        .read(maintenanceWindowsProvider.notifier)
        .fetchWindows();
    await tester.pumpAndSettle(const Duration(seconds: 2));
    await reading;
    expect(find.textContaining('Banco fora'), findsOneWidget);
    expect(find.text('Troca do switch'), findsOneWidget);
  });

  testWidgets('mudar o início leva o término junto e mostra a duração', (
    tester,
  ) async {
    await pumpCore(
      tester,
      coreContainer(api()),
      const MaintenanceWindowsPage(),
    );
    await tester.tap(find.text('Nova janela'));
    await tester.pumpAndSettle();
    expect(find.textContaining('alertas continuam'), findsOneWidget);
    await tester.tap(find.text('Alterar').first);
    await tester.pumpAndSettle();
    await tester.tap(find.byTooltip('Next month'));
    await tester.pumpAndSettle();
    await tester.tap(find.byTooltip('Next month'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('15').last);
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Duração'), findsOneWidget);
    expect(find.textContaining('1 hora e 45 min'), findsOneWidget);
  });

  testWidgets('editar janela terminada avisa que ela não vale mais', (
    tester,
  ) async {
    final fake = api(
      list: (_) => <Object>[
        _window(
          1,
          'Passada',
          start: const Duration(hours: -3),
          end: const Duration(hours: -1),
        ),
      ],
    );
    await pumpCore(tester, coreContainer(fake), const MaintenanceWindowsPage());
    await tester.tap(find.text('Editar'));
    await tester.pumpAndSettle();
    expect(find.textContaining('já terminou'), findsOneWidget);
  });
}
