import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/core/presentation/users/users_page.dart';
import 'package:netmonitor_app/features/core/providers/users_provider.dart';

import 'support/fake_core_api.dart';

Map<String, dynamic> _user(
  int id,
  String name, {
  String role = 'operator',
  bool active = true,
  Map<String, String> areaRoles = const <String, String>{},
  String? lastLoginAt,
}) => <String, dynamic>{
  'id': id,
  'email': '${name.toLowerCase()}@empresa.local',
  'fullName': name,
  'role': role,
  'areaRoles': areaRoles,
  'active': active,
  'lastLoginAt': ?lastLoginAt,
  'createdAt': '2026-12-01T10:00:00Z',
  'updatedAt': '2026-12-01T10:00:00Z',
};

Finder _inCard(String name, String label) => find.descendant(
  of: find.ancestor(of: find.text(name), matching: find.byType(Card)).first,
  matching: find.text(label),
);

VoidCallback? _onPressed(WidgetTester tester, String name, String label) =>
    tester
        .widget<ButtonStyleButton>(
          find
              .ancestor(
                of: _inCard(name, label),
                matching: find.byWidgetPredicate((w) => w is ButtonStyleButton),
              )
              .first,
        )
        .onPressed;

void main() {
  FakeCoreApi api({Object? Function(FakeCall call)? onDelete}) => FakeCoreApi({
    'GET /users': (_) => <Object>[
      _user(1, 'Ana', role: 'admin'),
      _user(2, 'Bruno', role: 'admin', active: false),
      _user(3, 'Carla'),
    ],
    'DELETE /users/3': onDelete ?? (_) => <String, dynamic>{},
  });

  testWidgets('recusa ao excluir aparece, em vez de sumir', (tester) async {
    final container = coreContainer(
      api(onDelete: (_) => const FakeFailure('Central ocupada.', status: 503)),
    );
    await pumpCore(tester, container, const UsersPage());

    await tester.tap(_inCard('Carla', 'Excluir'));
    await tester.pumpAndSettle();
    await tester.tap(find.widgetWithText(FilledButton, 'Excluir'));
    await tester.pumpAndSettle();
    expect(find.text('Central ocupada.'), findsOneWidget);
    expect(find.text('Carla'), findsOneWidget);
  });

  testWidgets(
    'administrador desativado pode ser excluído; o último ativo e eu, não',
    (tester) async {
      await pumpCore(tester, coreContainer(api()), const UsersPage());
      expect(_onPressed(tester, 'Ana', 'Excluir'), isNull);
      expect(_onPressed(tester, 'Bruno', 'Excluir'), isNotNull);
      expect(_inCard('Carla', 'Só o Núcleo'), findsOneWidget);
      expect(_inCard('Carla', 'Último login: sem registro'), findsOneWidget);
    },
  );

  testWidgets('busca sem resultado diz isso e volta com um toque', (
    tester,
  ) async {
    await pumpCore(tester, coreContainer(api()), const UsersPage());
    await tester.enterText(find.byType(TextField).first, 'zzz');
    await tester.pumpAndSettle();
    expect(find.text('Nenhum usuário encontrado'), findsOneWidget);
    await tester.tap(find.text('Limpar busca'));
    await tester.pumpAndSettle();
    expect(find.text('Carla'), findsOneWidget);
  });

  testWidgets('no próprio cadastro, papel e conta ativa ficam travados', (
    tester,
  ) async {
    await pumpCore(
      tester,
      coreContainer(api()),
      const UsersPage(),
      size: const Size(360, 1600),
    );
    await tester.tap(_inCard('Ana', 'Editar'));
    await tester.pumpAndSettle();
    final active = tester.widget<SwitchListTile>(find.byType(SwitchListTile));
    expect(active.onChanged, isNull);
    expect(find.textContaining('inclusive esta'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('um toque dá o papel global em todas as áreas', (tester) async {
    final fake = api();
    fake.routes['PUT /users/3'] = (_) => _user(3, 'Carla');
    await pumpCore(tester, coreContainer(fake), const UsersPage());
    await tester.tap(_inCard('Carla', 'Editar'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Sem nenhuma área'), findsOneWidget);

    await tester.tap(find.text('Operador em todas as áreas'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Sem nenhuma área'), findsNothing);
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    final body = fake.to('PUT /users/3').single.body! as Map<String, dynamic>;
    expect(body['areaRoles'], <String, String>{
      'network': 'operator',
      'servers': 'operator',
      'vpn': 'operator',
    });
  });

  test('a lista de usuários não sobra para quem entrar depois', () async {
    final container = coreContainer(api());
    container.read(sessionTokenProvider.notifier).state = 'jwt';
    await container.read(usersProvider.notifier).fetchUsers();
    expect(container.read(usersProvider).users, hasLength(3));
    container.read(sessionTokenProvider.notifier).state = null;
    expect(container.read(usersProvider).users, isEmpty);
  });
}
