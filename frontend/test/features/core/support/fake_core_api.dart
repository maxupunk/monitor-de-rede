import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/areas/core_area.dart';
import 'package:netmonitor_app/core/areas/areas_provider.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Um pedido recebido pela central de mentira.
class FakeCall {
  const FakeCall(this.method, this.path, this.query, this.body);

  final String method;
  final String path;
  final Map<String, dynamic> query;
  final Object? body;
}

/// Resposta de erro da central, no envelope que o cliente traduz.
class FakeFailure {
  const FakeFailure(this.message, {this.status = 500});

  final String message;
  final int status;
}

/// Central de mentira para as telas do Núcleo: cada rota (`GET /alerts`)
/// responde com um valor, um [FakeFailure] ou o que a função devolver.
class FakeCoreApi {
  FakeCoreApi(this.routes);

  final Map<String, Object? Function(FakeCall call)> routes;
  final List<FakeCall> calls = <FakeCall>[];

  Iterable<FakeCall> to(String key) =>
      calls.where((c) => '${c.method} ${c.path}' == key);

  ApiClient client() {
    final dio = Dio()
      ..interceptors.add(
        InterceptorsWrapper(
          onRequest: (options, handler) async {
            final uri = Uri.parse(options.path);
            final path = uri.path.replaceFirst('/api', '');
            final call = FakeCall(
              options.method,
              path,
              options.queryParameters,
              options.data,
            );
            calls.add(call);
            final route = routes['${options.method} $path'];
            Object? data = route == null ? <Object>[] : route(call);
            if (data is Future) data = await data;
            if (data is FakeFailure) {
              handler.reject(
                DioException(
                  requestOptions: options,
                  type: DioExceptionType.badResponse,
                  response: Response<dynamic>(
                    requestOptions: options,
                    statusCode: data.status,
                    data: <String, dynamic>{'message': data.message},
                  ),
                ),
                true,
              );
              return;
            }
            handler.resolve(
              Response<dynamic>(
                requestOptions: options,
                statusCode: 200,
                data: data,
              ),
            );
          },
        ),
      );
    return ApiClient(
      baseUrlProvider: () => 'http://127.0.0.1/api',
      tokenProvider: () => 'jwt',
      onUnauthorized: () {},
      dio: dio,
    );
  }
}

/// Container com a API falsa, as rotas SSE do Núcleo e um administrador.
ProviderContainer coreContainer(FakeCoreApi api) {
  final container = ProviderContainer(
    overrides: <Override>[apiClientProvider.overrideWithValue(api.client())],
  );
  addTearDown(container.dispose);
  container.read(authProvider.notifier).state = const AuthState(
    token: 'jwt',
    user: AuthUser(id: 1, email: 'admin@local', role: UserRole.admin),
  );
  container.read(areasProvider.notifier).apply(<String, dynamic>{
    'areas': <Map<String, dynamic>>[
      <String, dynamic>{
        'area': 'core',
        'title': 'Núcleo',
        'summary': 'Base',
        'icon': '',
        'enabled': true,
        'optional': false,
      },
    ],
  });
  final unregister = container
      .read(sseServiceProvider.notifier)
      .registerRoutes(
        coreArea.sseBuilder!(container.read(Provider<Ref>((ref) => ref))),
      );
  addTearDown(unregister);
  return container;
}

void emitSse(
  ProviderContainer container,
  String type,
  Map<String, dynamic> data, {
  String timestamp = '2026-12-01T10:00:00Z',
}) {
  container
      .read(sseServiceProvider.notifier)
      .dispatchForTest(SseEvent(type: type, timestamp: timestamp, data: data));
}

/// Monta [child] numa rota `/`, com destinos que só dizem para onde se foi.
Future<void> pumpCore(
  WidgetTester tester,
  ProviderContainer container,
  Widget child, {
  Size size = const Size(1280, 1600),
  bool dark = false,
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final router = GoRouter(
    routes: <RouteBase>[
      GoRoute(
        path: '/',
        builder: (_, _) => Scaffold(body: child),
      ),
      GoRoute(
        path: '/:rest(.*)',
        builder: (_, state) => Scaffold(body: Text('rota ${state.uri}')),
      ),
    ],
  );
  addTearDown(router.dispose);
  await tester.pumpWidget(
    UncontrolledProviderScope(
      container: container,
      child: MaterialApp.router(
        theme: dark ? AppTheme.dark() : AppTheme.light(),
        routerConfig: router,
      ),
    ),
  );
  await tester.pumpAndSettle();
}
