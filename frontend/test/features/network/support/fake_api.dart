import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Uma chamada que a tela fez à API.
class FakeCall {
  const FakeCall(this.method, this.path, this.query, this.body);

  final String method;
  final String path;
  final Map<String, dynamic> query;
  final Object? body;

  Map<String, dynamic> get json => Map<String, dynamic>.from(body! as Map);

  @override
  String toString() => '$method $path';
}

/// Falha HTTP a devolver no lugar da resposta.
class FakeFailure {
  const FakeFailure(this.status, this.body);

  final int status;
  final Object? body;
}

/// Queda de conexão a simular.
class FakeOffline {
  const FakeOffline();
}

typedef FakeHandler = FutureOr<Object?> Function(FakeCall call);

/// API de mentira: responde pela rota (`MÉTODO /caminho`) e guarda as chamadas.
/// Rota sem resposta devolve 404.
class FakeApi implements HttpClientAdapter {
  FakeApi(this.routes);

  final Map<String, FakeHandler> routes;
  final List<FakeCall> calls = <FakeCall>[];

  Iterable<FakeCall> callsTo(String route) =>
      calls.where((c) => c.toString() == route);

  @override
  Future<ResponseBody> fetch(
    RequestOptions options,
    Stream<Uint8List>? requestStream,
    Future<void>? cancelFuture,
  ) async {
    final path = options.uri.path.replaceFirst(RegExp('^/api'), '');
    final call = FakeCall(
      options.method,
      path,
      options.uri.queryParameters,
      options.data,
    );
    calls.add(call);
    final handler = routes[call.toString()];
    final result = handler == null
        ? const FakeFailure(404, <String, dynamic>{'message': 'Não encontrado'})
        : await handler(call);
    if (result is FakeOffline) {
      throw DioException.connectionError(
        requestOptions: options,
        reason: 'offline',
      );
    }
    final failure = result is FakeFailure ? result : null;
    final body = failure != null ? failure.body : result;
    return ResponseBody.fromString(
      jsonEncode(body),
      failure?.status ?? 200,
      headers: <String, List<String>>{
        Headers.contentTypeHeader: <String>[Headers.jsonContentType],
      },
    );
  }

  @override
  void close({bool force = false}) {}

  Override get apiOverride => apiClientProvider.overrideWithValue(
    ApiClient(
      baseUrlProvider: () => 'http://127.0.0.1:1',
      tokenProvider: () => 'jwt',
      onUnauthorized: () {},
      dio: Dio(BaseOptions(validateStatus: (_) => true))
        ..httpClientAdapter = this,
    ),
  );
}

class FakeAuthNotifier extends AuthNotifier {
  FakeAuthNotifier([this.role = UserRole.admin]);

  final UserRole role;

  @override
  AuthState build() => AuthState(
    token: 'jwt',
    user: AuthUser(id: 1, email: 'a@local', role: role),
  );
}

/// Monta [child] com a API de mentira, numa tela de [size].
Future<ProviderContainer> pumpWithApi(
  WidgetTester tester,
  FakeApi api,
  Widget child, {
  Size size = const Size(1280, 900),
  UserRole role = UserRole.admin,
  AuthNotifier Function()? auth,
  bool scroll = false,
  bool settle = true,
  List<Override> overrides = const <Override>[],
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final container = ProviderContainer(
    overrides: <Override>[
      api.apiOverride,
      authProvider.overrideWith(auth ?? () => FakeAuthNotifier(role)),
      ...overrides,
    ],
  );
  addTearDown(container.dispose);
  await tester.pumpWidget(
    UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: AppTheme.light(),
        home: Scaffold(
          body: scroll ? SingleChildScrollView(child: child) : child,
        ),
      ),
    ),
  );
  if (settle) await tester.pumpAndSettle();
  return container;
}

ProviderContainer containerWithApi(
  FakeApi api, {
  List<Override> overrides = const <Override>[],
}) {
  final container = ProviderContainer(
    overrides: <Override>[
      api.apiOverride,
      authProvider.overrideWith(FakeAuthNotifier.new),
      ...overrides,
    ],
  );
  addTearDown(container.dispose);
  return container;
}
