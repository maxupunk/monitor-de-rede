import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart' show Size;
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/auth/auth_storage.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/auth/login_page.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../features/core/support/fake_core_api.dart';

/// Sessão do administrador aberta sobre a central de mentira.
ProviderContainer _session(
  Map<String, Object? Function(FakeCall call)> routes, {
  bool rememberMe = true,
}) {
  final container = coreContainer(FakeCoreApi(routes));
  container.read(sessionTokenProvider.notifier).state = 'jwt';
  final auth = container.read(authProvider.notifier);
  auth.state = auth.state.copyWith(rememberMe: rememberMe);
  return container;
}

void _expectSignedOut(ProviderContainer container) {
  expect(container.read(authProvider).isAuthenticated, isFalse);
  expect(container.read(authProvider).user, isNull);
  expect(container.read(sessionTokenProvider), isNull);
}

/// A limpeza da sessão gravada termina em microtarefas.
Future<void> _settle() =>
    Future<void>.delayed(const Duration(milliseconds: 50));

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUp(() => SharedPreferences.setMockInitialValues(<String, Object>{}));

  test(
    'resposta de /auth/me que chega depois do Sair não religa a sessão',
    () async {
      final me = Completer<Object?>();
      final container = _session({'GET /auth/me': (_) => me.future});

      final pending = container.read(authProvider.notifier).fetchMe();
      await container.read(authProvider.notifier).logout();
      me.complete(<String, dynamic>{
        'id': 1,
        'email': 'admin@local',
        'role': 'admin',
      });
      await pending;

      _expectSignedOut(container);
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString('netmonitor_auth_user'), isNull);
    },
  );

  test('401 em /auth/me explica o fim da sessão e guarda o destino', () async {
    final container = _session({
      'GET /auth/me': (_) => const FakeFailure('Não autenticado', status: 401),
    });
    await container.read(authProvider.notifier).fetchMe();

    _expectSignedOut(container);
    expect(
      container.read(authProvider).notice,
      contains('Sua sessão terminou'),
    );
    // Sem destino explícito, o roteador usa `?redirect=` com a tela de antes.
    expect(container.read(postLogoutLocationProvider), isNull);
  });

  test('conta desativada ou senha trocada sai na hora pelo SSE', () async {
    for (final (reason, text) in const <(String, String)>[
      ('disabled', 'desativado'),
      ('deleted', 'excluído'),
      ('password', 'senha nova'),
    ]) {
      final container = _session({});
      emitSse(container, 'user:access_updated', <String, dynamic>{
        'userId': 1,
        'role': 'revoked',
        'areaRoles': <String, dynamic>{},
        'reason': reason,
      });
      await _settle();
      _expectSignedOut(container);
      expect(container.read(authProvider).notice, contains(text));
    }
  });

  test('aviso de outro usuário não mexe nesta sessão', () async {
    final container = _session({});
    emitSse(container, 'user:access_updated', <String, dynamic>{
      'userId': 2,
      'role': 'revoked',
    });
    await _settle();
    expect(container.read(authProvider).isAuthenticated, isTrue);
  });

  test('Sair em outra aba encerra esta, menos a sessão só desta aba', () async {
    final gravada = _session({});
    gravada.read(authProvider.notifier).handleSignedOutElsewhere();
    await _settle();
    _expectSignedOut(gravada);
    expect(gravada.read(authProvider).notice, contains('outra aba'));

    final soDestaAba = _session({}, rememberMe: false);
    soDestaAba.read(authProvider.notifier).handleSignedOutElsewhere();
    await _settle();
    expect(soDestaAba.read(authProvider).isAuthenticated, isTrue);
  });

  test('sair de uma sessão só da aba não apaga a lembrada de outra', () async {
    const lembrada = 'token-da-outra-aba';
    SharedPreferences.setMockInitialValues(<String, Object>{
      'netmonitor_auth_token': lembrada,
      'netmonitor_auth_user': '{"id":9,"email":"outra@local"}',
    });
    final storage = AuthStorage();
    // Entrar e sair nesta aba, sem "Permanecer logado".
    await storage.save(
      token: 'so-desta-aba',
      user: <String, dynamic>{'id': 1, 'email': 'a@local'},
      rememberMe: false,
    );
    expect((await storage.load()).token, 'so-desta-aba');
    final container = _session({}, rememberMe: false);
    await container.read(authProvider.notifier).logout();

    final after = await storage.load();
    expect(after.token, lembrada);
    expect(after.rememberMe, isTrue);

    // Quem sai da sessão lembrada a apaga.
    await _session({}).read(authProvider.notifier).logout();
    expect((await storage.load()).token, isNull);
  });

  test('central que não responde não segura a pessoa na sessão', () async {
    final container = _session({
      'POST /auth/logout': (_) => Completer<Object?>().future,
    });
    await container
        .read(authProvider.notifier)
        .logout()
        .timeout(const Duration(seconds: 6));
    _expectSignedOut(container);
    // Quem pediu para sair não precisa de explicação.
    expect(container.read(authProvider).notice, isNull);
  });

  test(
    'instalação concluída por outra pessoa libera a tela de login',
    () async {
      final container = coreContainer(
        FakeCoreApi({
          'POST /auth/setup': (_) => const FakeFailure(
            'A instalação já foi concluída. Use a tela de login.',
            status: 409,
          ),
        }),
      );
      container.read(authProvider.notifier).state = const AuthState(
        needsSetup: true,
      );
      final ok = await container
          .read(authProvider.notifier)
          .completeSetup(
            name: 'Ana',
            email: 'ana@local',
            password: 'SenhaForte1',
            token: 'x',
          );
      expect(ok, isFalse);
      expect(container.read(authProvider).needsSetup, isFalse);
      expect(container.read(authProvider).error, contains('tela de login'));
    },
  );

  testWidgets('login explica o fim da sessão e o que fazer sem a senha', (
    tester,
  ) async {
    final container = coreContainer(FakeCoreApi({}));
    container.read(authProvider.notifier).state = const AuthState(
      notice: 'Sua sessão terminou.',
    );
    await pumpCore(
      tester,
      container,
      const LoginPage(restored: false),
      size: const Size(360, 800),
    );
    expect(find.text('Sua sessão terminou.'), findsOneWidget);

    await tester.ensureVisible(find.text('Esqueci minha senha'));
    await tester.tap(find.text('Esqueci minha senha'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Peça a um administrador'), findsOneWidget);
    expect(find.textContaining('task user:create'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });
}
