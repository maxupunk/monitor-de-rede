import 'dart:convert';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/pages/plugins_page.dart';
import 'package:netmonitor_app/features/plugins/providers/plugins_provider.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _AdminAuth extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 't',
    initialized: true,
    user: AuthUser(
      id: 1,
      email: 'admin@netmonitor.local',
      fullName: 'Admin',
      role: UserRole.admin,
    ),
  );
}

const _mine = PluginSummary(
  id: 4,
  slug: 'meu',
  name: 'Meu plugin',
  version: '1.0.0',
  source: 'user',
  status: 'active',
  transports: <String>['ssh'],
  surfaces: <String>['device'],
);

class _FailingPlugins extends PluginsNotifier {
  final List<PluginPackage> created = <PluginPackage>[];
  final List<int> updated = <int>[];

  @override
  PluginsState build() => const PluginsState(library: <PluginSummary>[_mine]);

  @override
  Future<void> fetchLibrary() async {}

  Never _fail() => throw const ApiException(
    message: 'O servidor não respondeu.',
    statusCode: 503,
  );

  @override
  Future<PluginDetail> fetchDetail(int id) async => _fail();

  @override
  Future<void> deletePlugin(int id, {int? refreshDeviceId}) async => _fail();

  @override
  Future<PluginTestReport> runTests(int id, {int? refreshDeviceId}) async =>
      _fail();

  @override
  Future<PluginDetail> createPlugin(
    PluginPackage pkg, {
    int? deviceId,
    int? refreshDeviceId,
  }) async {
    created.add(pkg);
    return PluginDetail(summary: _mine, package: pkg);
  }

  @override
  Future<PluginDetail> updatePlugin(
    int id,
    PluginPackage pkg, {
    int? refreshDeviceId,
  }) async {
    updated.add(id);
    return PluginDetail(summary: _mine, package: pkg);
  }
}

Future<_FailingPlugins> _open(WidgetTester tester) async {
  tester.view.physicalSize = const Size(1280, 960);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final fake = _FailingPlugins();
  await tester.pumpWidget(
    ProviderScope(
      overrides: [
        authProvider.overrideWith(_AdminAuth.new),
        pluginsProvider.overrideWith(() => fake),
      ],
      child: MaterialApp(
        theme: AppTheme.light(),
        home: const Scaffold(body: PluginsPage()),
      ),
    ),
  );
  await tester.pumpAndSettle();
  return fake;
}

Future<void> _menu(WidgetTester tester, String item) async {
  await tester.tap(find.byType(PopupMenuButton<String>).first);
  await tester.pumpAndSettle();
  await tester.tap(find.text(item).last);
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('falha ao excluir o plugin é mostrada', (tester) async {
    await _open(tester);
    await _menu(tester, 'Excluir');
    await tester.tap(find.widgetWithText(FilledButton, 'Excluir'));
    await tester.pumpAndSettle();
    expect(find.textContaining('O servidor não respondeu.'), findsOneWidget);
  });

  testWidgets('falha ao abrir o código do plugin é mostrada', (tester) async {
    await _open(tester);
    await _menu(tester, 'Editar código');
    expect(find.textContaining('O servidor não respondeu.'), findsOneWidget);
  });

  testWidgets('modelo de plugin novo usa os campos que o servidor lê', (
    tester,
  ) async {
    final fake = await _open(tester);
    await tester.tap(find.text('Novo plugin'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Salvar'));
    await tester.pumpAndSettle();
    final sent = fake.created.single;
    final action = (sent.manifest['actions'] as List).single as Map;
    expect(action['title'], isA<String>(), reason: jsonEncode(action));
    expect(action['effect'], 'read');
    // `detect` não aceita parâmetros.
    expect(action.containsKey('params'), isFalse);
    expect(sent.usage, contains(action['title']));
    expect(sent.tests['unit'], hasLength(1));
    expect(sent.tests['functional'], hasLength(1));
  });

  testWidgets('fechar o editor com código digitado pergunta antes', (
    tester,
  ) async {
    await _open(tester);
    await tester.tap(find.text('Novo plugin'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextField).last, '{"slug": "novo"}');
    await tester.tapAt(const Offset(5, 5));
    await tester.pumpAndSettle();
    expect(find.text('Salvar e testar'), findsOneWidget);
    await tester.tap(find.text('Fechar'));
    await tester.pumpAndSettle();
    expect(find.text('Descartar as alterações?'), findsOneWidget);
    await tester.tap(find.text('Continuar editando'));
    await tester.pumpAndSettle();
    expect(find.text('Salvar e testar'), findsOneWidget);
    await tester.tap(find.text('Fechar'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Descartar'));
    await tester.pumpAndSettle();
    expect(find.text('Salvar e testar'), findsNothing);
  });

  testWidgets('sem mudança, o editor fecha direto', (tester) async {
    await _open(tester);
    await tester.tap(find.text('Novo plugin'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Fechar'));
    await tester.pumpAndSettle();
    expect(find.text('Salvar e testar'), findsNothing);
  });

  testWidgets('testes que falharam não fazem o plugin novo ser criado duas '
      'vezes', (tester) async {
    final fake = await _open(tester);
    await tester.tap(find.text('Novo plugin'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Salvar e testar'));
    await tester.pumpAndSettle();
    expect(find.textContaining('O servidor não respondeu.'), findsOneWidget);
    await tester.tap(find.text('Salvar'));
    await tester.pumpAndSettle();
    expect(fake.created, hasLength(1));
    expect(fake.updated, <int>[4]);
  });
}
