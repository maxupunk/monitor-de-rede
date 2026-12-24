import 'dart:async';
import 'dart:convert';

import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/auth/session_token.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/network/sse_transport.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/shared/widgets/change_password_sheet.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../features/core/support/fake_core_api.dart';

/// Um token legível da conta, emitido no instante [version] (`null`: de antes
/// do campo), da sessão [sid].
String _jwt(String pid, int? version, {String? sid, int? expiresAt}) {
  String part(Object value) =>
      base64Url.encode(utf8.encode(jsonEncode(value))).replaceAll('=', '');
  return '${part({'alg': 'HS512'})}.'
      '${part({'pid': pid, 'iat': ?version, 'sid': ?sid, 'exp': ?expiresAt})}.assinatura';
}

const String _tokenKey = 'netmonitor_auth_token';

ProviderContainer _session(
  Map<String, Object? Function(FakeCall call)> routes,
  String token,
) {
  final container = coreContainer(FakeCoreApi(routes));
  container.read(sessionTokenProvider.notifier).state = token;
  final auth = container.read(authProvider.notifier);
  auth.state = auth.state.copyWith(token: token);
  return container;
}

Future<void> _settle() =>
    Future<void>.delayed(const Duration(milliseconds: 50));

Future<String?> _stored() async =>
    (await SharedPreferences.getInstance()).getString(_tokenKey);

/// Cliente que responde sempre 200 com o token renovado no cabeçalho.
ApiClient _renewingClient({
  required String? Function() current,
  required void Function(String) onRenewed,
  Future<void> Function()? beforeAnswer,
}) {
  final dio = Dio()
    ..interceptors.add(
      InterceptorsWrapper(
        onRequest: (options, handler) async {
          await beforeAnswer?.call();
          handler.resolve(
            Response<dynamic>(
              requestOptions: options,
              statusCode: 200,
              data: <String, dynamic>{},
              headers: Headers.fromMap(<String, List<String>>{
                renewedTokenHeader: <String>['novo'],
              }),
            ),
          );
        },
      ),
    );
  return ApiClient(
    baseUrlProvider: () => 'http://127.0.0.1/api',
    tokenProvider: current,
    onUnauthorized: () {},
    onSessionRenewed: onRenewed,
    dio: dio,
  );
}

class _ManualTransport implements SseTransport {
  Map<String, String> headers = const <String, String>{};
  late void Function(Object error) fail;

  @override
  void connect({
    required Uri url,
    Map<String, String> headers = const <String, String>{},
    required VoidCallback onOpen,
    required void Function(String rawData) onMessage,
    required void Function(Object error) onError,
  }) {
    this.headers = headers;
    fail = onError;
  }

  @override
  void close() {}
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUp(() => SharedPreferences.setMockInitialValues(<String, Object>{}));

  test('só tokens da mesma conta são a mesma sessão', () {
    expect(isSameAccount(_jwt('a', 1), _jwt('a', 2)), isTrue);
    expect(isSameAccount(_jwt('a', 1), _jwt('b', 1)), isFalse);
    expect(isSameAccount('ilegível', 'outro'), isFalse);
    expect(isSameAccount(null, null), isFalse);
  });

  test('a resposta traz o token renovado à sessão que pediu', () async {
    final renewed = <String>[];
    String? token = 'antigo';
    await _renewingClient(
      current: () => token,
      onRenewed: renewed.add,
    ).get<dynamic>('/sites');
    expect(renewed, <String>['novo']);

    // Saiu enquanto a resposta vinha: o token não a traz de volta.
    await _renewingClient(
      current: () => token,
      onRenewed: renewed.add,
      beforeAnswer: () async => token = null,
    ).get<dynamic>('/sites');
    expect(renewed, hasLength(1));
  });

  test('token renovado substitui e grava o da sessão', () async {
    final container = _session({}, _jwt('a', 1));
    container.read(sessionTokenProvider.notifier).state = _jwt('a', 2);
    await _settle();
    expect(container.read(authProvider).token, _jwt('a', 2));
    expect(await _stored(), _jwt('a', 2));
  });

  test('a renovação de outra aba vale aqui; outra conta, não', () async {
    final container = _session({}, _jwt('a', 1));
    final auth = container.read(authProvider.notifier);
    auth.handlePersistedSessionChanged(_jwt('b', 1));
    expect(container.read(authProvider).token, _jwt('a', 1));
    auth.handlePersistedSessionChanged(_jwt('a', 2));
    await _settle();
    expect(container.read(authProvider).token, _jwt('a', 2));
    expect(container.read(sessionTokenProvider), _jwt('a', 2));
  });

  test('aba que cai não apaga a sessão que outra já renovou', () async {
    SharedPreferences.setMockInitialValues(<String, Object>{
      _tokenKey: _jwt('a', 2),
    });
    final container = _session({
      'GET /auth/me': (_) => const FakeFailure('Não autenticado', status: 401),
    }, _jwt('a', 1));
    await container.read(authProvider.notifier).fetchMe();
    expect(container.read(authProvider).isAuthenticated, isFalse);
    expect(await _stored(), _jwt('a', 2));
  });

  group('aba vizinha recusada (401)', () {
    ProviderContainer tab(String token, {bool rememberMe = true}) {
      final container = ProviderContainer(
        overrides: [
          authProvider.overrideWith(() => AuthNotifier(sharesSession: true)),
          apiClientProvider.overrideWithValue(FakeCoreApi({}).client()),
        ],
      );
      addTearDown(container.dispose);
      container.read(sessionTokenProvider.notifier).state = token;
      container.read(authProvider.notifier).state = AuthState(
        token: token,
        rememberMe: rememberMe,
        user: const AuthUser(id: 1, email: 'admin@local'),
      );
      return container;
    }

    void refuse(ProviderContainer container) =>
        expireSession(container.read(Provider<Ref>((ref) => ref)));

    test('adota o token novo que já está gravado', () async {
      SharedPreferences.setMockInitialValues(<String, Object>{
        _tokenKey: _jwt('a', 2),
      });
      final container = tab(_jwt('a', 1));
      refuse(container);
      await _settle();
      expect(container.read(authProvider).token, _jwt('a', 2));
      expect(container.read(sessionTokenProvider), _jwt('a', 2));
    });

    test('espera o que chega logo depois, sem soltar a sessão', () async {
      SharedPreferences.setMockInitialValues(<String, Object>{
        _tokenKey: _jwt('a', 1),
      });
      final container = tab(_jwt('a', 1));
      final seen = <String?>[];
      container.listen(sessionTokenProvider, (_, next) => seen.add(next));
      refuse(container);
      refuse(container);
      await _settle();
      expect(container.read(authProvider).isAuthenticated, isTrue);

      await (await SharedPreferences.getInstance()).setString(
        _tokenKey,
        _jwt('a', 2),
      );
      container
          .read(authProvider.notifier)
          .handlePersistedSessionChanged(_jwt('a', 2));
      await _settle();
      expect(container.read(authProvider).token, _jwt('a', 2));
      expect(seen, <String>[_jwt('a', 2)]);
      expect(await _stored(), _jwt('a', 2));
    });

    test('sai se nada chega, e na hora se o token venceu', () async {
      SharedPreferences.setMockInitialValues(<String, Object>{});
      final expired = tab(_jwt('a', 1, expiresAt: 1));
      refuse(expired);
      final ownTab = tab(_jwt('a', 1), rememberMe: false);
      refuse(ownTab);
      final waiting = tab(_jwt('a', 1));
      refuse(waiting);
      await _settle();
      expect(expired.read(authProvider).isAuthenticated, isFalse);
      expect(ownTab.read(authProvider).isAuthenticated, isFalse);
      expect(waiting.read(authProvider).isAuthenticated, isTrue);
      await Future<void>.delayed(const Duration(milliseconds: 3200));
      expect(waiting.read(authProvider).isAuthenticated, isFalse);
      expect(waiting.read(authProvider).notice, isNotNull);
    });
  });

  test('conexão que cai antes de o token novo chegar volta com ele', () async {
    // O 401 é o do token antigo, com a troca em curso (Android).
    final transports = <_ManualTransport>[];
    var token = 'antigo';
    var changing = true;
    var unauthorized = 0;
    final client = SseClient(
      transportFactory: () {
        final transport = _ManualTransport();
        transports.add(transport);
        return transport;
      },
      backoffCalculator: (_) => Duration.zero,
      onUnauthorized: () => unauthorized++,
      isCredentialChanging: () => changing,
    );
    addTearDown(client.dispose);
    client.connect(
      urlBuilder: () => Uri.parse('http://127.0.0.1/stream'),
      headersBuilder: () => <String, String>{'Authorization': token},
    );
    transports.last.fail(Exception('a central fechou'));
    await _settle();
    transports.last.fail(const SseHttpException(401));
    token = 'novo';
    changing = false;
    await _settle();
    expect(unauthorized, 0);
    expect(transports, hasLength(3));
    expect(transports.last.headers['Authorization'], 'novo');
  });

  test('trocar a senha mantém esta sessão, com o token novo', () async {
    final answer = Completer<Object?>();
    final container = _session({
      'PUT /auth/password': (_) => answer.future,
    }, _jwt('a', 1));
    final changing = container
        .read(authProvider.notifier)
        .changePassword(
          currentPassword: 'Atual-1234',
          newPassword: 'Nova-1234',
        );
    // A senha já mudou na central e a resposta ainda não chegou: o 401 de outra
    // requisição e a saída de outra aba não derrubam esta.
    expireSession(container.read(Provider<Ref>((ref) => ref)));
    container.read(authProvider.notifier).handlePersistedSessionChanged(null);
    expect(container.read(authProvider).isAuthenticated, isTrue);
    answer.complete(<String, dynamic>{
      'token': _jwt('a', 2),
      'user': <String, dynamic>{
        'id': 1,
        'email': 'admin@local',
        'role': 'admin',
      },
    });
    await changing;
    expect(container.read(authProvider).token, _jwt('a', 2));
    expect(container.read(sessionTokenProvider), _jwt('a', 2));
    expect(container.read(passwordChangingProvider), isFalse);
    expect(await _stored(), _jwt('a', 2));
  });

  group('outra aba', () {
    test('o token mais velho nunca substitui o mais novo', () async {
      expect(isOlderToken(_jwt('a', null), _jwt('a', 1)), isTrue);
      expect(isOlderToken(_jwt('a', 2), _jwt('a', 1)), isFalse);
      expect(isOlderToken('jwt', 'jwt'), isFalse);

      // A outra aba gravou o dela por cima: o desta volta ao lugar.
      SharedPreferences.setMockInitialValues(<String, Object>{
        _tokenKey: _jwt('a', 1),
      });
      final container = _session({}, _jwt('a', 5));
      container
          .read(authProvider.notifier)
          .handlePersistedSessionChanged(_jwt('a', 1));
      await _settle();
      expect(container.read(authProvider).token, _jwt('a', 5));
      expect(await _stored(), _jwt('a', 5));

      container.read(sessionTokenProvider.notifier).state = _jwt('a', 3);
      await _settle();
      expect(container.read(sessionTokenProvider), _jwt('a', 5));
      expect(await _stored(), _jwt('a', 5));
    });

    final saves = <String, Future<void> Function(ProviderContainer)>{
      'menu': (c) async =>
          c.read(authProvider.notifier).applyMenuPrefs(<String, dynamic>{
            'userId': 1,
            'pinned': <String>['/alerts'],
            'hidden': <String>[],
          }),
      'acesso': (c) async => c.read(authProvider.notifier).applyAccess(
        <String, dynamic>{'userId': 1, 'role': 'admin'},
      ),
      '/auth/me': (c) => c.read(authProvider.notifier).fetchMe(),
      'renovação': (c) async =>
          c.read(sessionTokenProvider.notifier).state = _jwt('a', 2),
    };
    for (final MapEntry(key: name, value: save) in saves.entries) {
      test('$name: a aba atrasada adota o token gravado', () async {
        SharedPreferences.setMockInitialValues(<String, Object>{
          _tokenKey: _jwt('a', 9),
        });
        final container = _session({
          'GET /auth/me': (_) => <String, dynamic>{
            'id': 1,
            'email': 'admin@local',
            'role': 'admin',
          },
        }, _jwt('a', 1));
        await save(container);
        await _settle();
        expect(await _stored(), _jwt('a', 9));
        expect(container.read(authProvider).token, _jwt('a', 9));
        expect(container.read(sessionTokenProvider), _jwt('a', 9));
      });
    }

    test('aviso de saída atrasado não derruba a sessão já gravada', () async {
      SharedPreferences.setMockInitialValues(<String, Object>{
        _tokenKey: _jwt('a', 2),
      });
      final container = _session({}, _jwt('a', 2));
      container.read(authProvider.notifier).handlePersistedSessionChanged(null);
      await _settle();
      expect(container.read(authProvider).isAuthenticated, isTrue);
    });
  });

  group('fim de sessão pela troca da senha', () {
    Map<String, dynamic> revoked(String? kept) => <String, dynamic>{
      'userId': 1,
      'role': 'revoked',
      'reason': 'password',
      'keptSession': kept,
    };

    test('poupa a sessão que trocou e encerra as outras', () async {
      for (final (kept, stays) in const <(String?, bool)>[
        ('s1', true),
        ('s2', false),
        (null, false),
      ]) {
        final container = _session({}, _jwt('a', 1, sid: 's1'));
        container.read(authProvider.notifier).applyAccess(revoked(kept));
        await _settle();
        expect(container.read(authProvider).isAuthenticated, stays);
      }
      // Sem `sid` no token desta tela, não há como ser a poupada.
      final old = _session({}, _jwt('a', null));
      old.read(authProvider.notifier).applyAccess(revoked(null));
      await _settle();
      expect(old.read(authProvider).isAuthenticated, isFalse);
    });

    for (final (kept, stays) in const <(String, bool)>[
      ('s1', true),
      ('s2', false),
    ]) {
      test('durante a troca espera a resposta ($kept)', () async {
        final answer = Completer<Object?>();
        // O token desta tela é de antes do `sid`; o da resposta o traz.
        final container = _session({
          'PUT /auth/password': (_) => answer.future,
        }, _jwt('a', null));
        final auth = container.read(authProvider.notifier);
        final changing = auth.changePassword(
          currentPassword: 'Atual-1234',
          newPassword: 'Nova-1234',
        );
        auth.applyAccess(revoked(kept));
        await _settle();
        expect(container.read(authProvider).isAuthenticated, isTrue);
        answer.complete(<String, dynamic>{'token': _jwt('a', 2, sid: 's1')});
        await changing;
        await _settle();
        expect(container.read(authProvider).isAuthenticated, stays);
      });
    }
  });

  test(
    'no navegador cada conexão pede um bilhete e nunca leva o token',
    () async {
      var issued = 0;
      final api = FakeCoreApi({
        'POST /auth/stream-ticket': (_) => <String, dynamic>{
          'ticket': 'bilhete-${++issued}',
          'expiresIn': 30,
        },
      });
      final container = ProviderContainer(
        overrides: [
          apiClientProvider.overrideWithValue(api.client()),
          sseServiceProvider.overrideWith(() => SseService(usesTicket: true)),
        ],
      );
      addTearDown(container.dispose);
      container.read(sessionTokenProvider.notifier).state = 'jwt-secreto';
      final service = container.read(sseServiceProvider.notifier);
      for (var i = 1; i <= 2; i++) {
        final url = await service.streamUriForTest('/logs/stream', {'q': 'x'});
        expect(url.queryParameters, <String, String>{
          'q': 'x',
          'ticket': 'bilhete-$i',
        });
        expect(url.toString(), isNot(contains('jwt-secreto')));
      }
    },
  );

  group('tela de troca de senha', () {
    setUp(() => FlutterSecureStorage.setMockInitialValues(<String, String>{}));

    Future<FakeCoreApi> pump(WidgetTester tester, Object answer) async {
      final api = FakeCoreApi({'PUT /auth/password': (_) => answer});
      await pumpCore(
        tester,
        coreContainer(api),
        Builder(
          builder: (context) => FilledButton(
            onPressed: () => showChangePasswordSheet(context),
            child: const Text('abrir'),
          ),
        ),
        size: const Size(360, 780),
      );
      await tester.tap(find.text('abrir'));
      await tester.pumpAndSettle();
      return api;
    }

    Future<void> fill(WidgetTester tester, List<String> values) async {
      final fields = find.byType(TextFormField);
      for (var i = 0; i < values.length; i++) {
        await tester.enterText(fields.at(i), values[i]);
      }
      await tester.ensureVisible(find.text('Trocar senha'));
      await tester.tap(find.text('Trocar senha'));
      await tester.pumpAndSettle();
    }

    testWidgets('confere os campos antes de enviar', (tester) async {
      final api = await pump(tester, <String, dynamic>{});
      await fill(tester, <String>['', 'curta', 'outra']);
      expect(find.text('Informe a sua senha atual.'), findsOneWidget);
      expect(find.textContaining('ao menos 8 caracteres.'), findsOneWidget);
      expect(find.text('As senhas não coincidem.'), findsOneWidget);
      expect(api.to('PUT /auth/password'), isEmpty);
    });

    testWidgets('troca e avisa', (tester) async {
      final api = await pump(tester, <String, dynamic>{
        'token': 'novo',
        'user': <String, dynamic>{'id': 1, 'email': 'admin@local'},
      });
      await fill(tester, <String>['Atual-1234', 'Nova-1234', 'Nova-1234']);
      expect(api.to('PUT /auth/password').single.body, <String, dynamic>{
        'currentPassword': 'Atual-1234',
        'newPassword': 'Nova-1234',
      });
      expect(find.text('Trocar minha senha'), findsNothing);
      expect(find.textContaining('Senha trocada'), findsOneWidget);
    });

    testWidgets('a recusa da central fica na tela', (tester) async {
      await pump(
        tester,
        const FakeFailure('A senha atual não confere.', status: 422),
      );
      await fill(tester, <String>['Errada-123', 'Nova-1234', 'Nova-1234']);
      expect(find.text('A senha atual não confere.'), findsOneWidget);
      expect(find.text('Trocar minha senha'), findsOneWidget);
    });
  });
}
