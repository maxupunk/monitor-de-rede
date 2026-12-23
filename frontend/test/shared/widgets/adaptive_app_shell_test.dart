import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/shared/widgets/adaptive_app_shell.dart';
import 'package:netmonitor_app/theme/app_theme.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../../features/core/support/fake_core_api.dart';

class _OfflineSse extends SseService {
  @override
  RealtimeState build() => const RealtimeState();

  @override
  void connect() {}

  @override
  void disconnect({bool clearFeed = false}) {}

  @override
  void onAppResumed(DateTime now, {bool isWeb = false}) {}
}

Future<GoRouter> _pumpShell(
  WidgetTester tester, {
  Size size = const Size(360, 780),
  EdgeInsets padding = EdgeInsets.zero,
}) async {
  SharedPreferences.setMockInitialValues(<String, Object>{});
  tester.view
    ..devicePixelRatio = 1
    ..physicalSize = size
    ..padding = FakeViewPadding(
      left: padding.left,
      right: padding.right,
      bottom: padding.bottom,
    );
  addTearDown(tester.view.reset);

  final router = GoRouter(
    routes: <RouteBase>[
      ShellRoute(
        builder: (_, state, child) =>
            AdaptiveAppShell(location: state.uri.toString(), child: child),
        routes: <RouteBase>[
          for (final path in <String>[
            '/',
            '/devices',
            '/devices/:id',
            '/alerts',
          ])
            GoRoute(
              path: path,
              builder: (_, state) => SizedBox.expand(
                key: const Key('pagina'),
                child: Text('tela ${state.uri}'),
              ),
            ),
        ],
      ),
    ],
  );
  addTearDown(router.dispose);
  await tester.pumpWidget(
    ProviderScope(
      overrides: [
        apiClientProvider.overrideWithValue(
          FakeCoreApi(<String, Object? Function(FakeCall)>{}).client(),
        ),
        sseServiceProvider.overrideWith(_OfflineSse.new),
      ],
      child: MaterialApp.router(theme: AppTheme.dark(), routerConfig: router),
    ),
  );
  await tester.pump(const Duration(milliseconds: 400));
  return router;
}

Future<void> _go(WidgetTester tester, GoRouter router, String path) async {
  router.go(path);
  await _finishTransition(tester);
}

/// Deixa a troca de tela terminar: durante a animação as duas estão montadas.
Future<void> _finishTransition(WidgetTester tester) async {
  for (var i = 0; i < 10; i++) {
    await tester.pump(const Duration(milliseconds: 100));
  }
}

/// O botão (ou gesto) de voltar do Android.
Future<void> _systemBack(WidgetTester tester) async {
  await tester.binding.handlePopRoute();
  await _finishTransition(tester);
}

void main() {
  testWidgets('voltar do Android refaz o caminho em vez de fechar o app', (
    tester,
  ) async {
    final exits = <MethodCall>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      (call) async {
        if (call.method == 'SystemNavigator.pop') exits.add(call);
        return null;
      },
    );
    addTearDown(
      () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        null,
      ),
    );

    final router = await _pumpShell(tester);
    for (final path in <String>[
      '/devices',
      '/devices/7',
      '/devices/7?tab=portas',
      '/alerts',
    ]) {
      await _go(tester, router, path);
    }
    expect(find.text('tela /alerts'), findsOneWidget);

    await _systemBack(tester);
    expect(find.text('tela /devices/7?tab=portas'), findsOneWidget);
    await _systemBack(tester);
    expect(find.text('tela /devices'), findsOneWidget);
    await _systemBack(tester);
    expect(find.text('tela /'), findsOneWidget);
    expect(exits, isEmpty);

    await _systemBack(tester);
    expect(exits, hasLength(1), reason: 'no Dashboard, voltar sai do app');
  });

  testWidgets('aberto direto numa tela, voltar leva ao Dashboard', (
    tester,
  ) async {
    final router = await _pumpShell(tester);
    await _go(tester, router, '/devices/7');
    await _systemBack(tester);
    expect(find.text('tela /'), findsOneWidget);
  });

  testWidgets('com o menu aberto, voltar só fecha o menu', (tester) async {
    final router = await _pumpShell(tester);
    await _go(tester, router, '/alerts');
    await tester.tap(find.byTooltip('Abrir menu'));
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.text('Personalizar menu'), findsOneWidget);

    await _systemBack(tester);
    expect(find.text('Personalizar menu'), findsNothing);
    expect(find.text('tela /alerts'), findsOneWidget);
  });

  testWidgets(
    'celular deitado: a barra lateral cabe e o recorte é respeitado',
    (tester) async {
      await _pumpShell(
        tester,
        size: const Size(800, 360),
        padding: const EdgeInsets.only(right: 48, bottom: 16),
      );
      expect(tester.takeException(), isNull);
      expect(find.byType(NavigationRail), findsOneWidget);
      final page = tester.getRect(find.byKey(const Key('pagina')));
      expect(page.right, lessThanOrEqualTo(800 - 48));
      expect(page.bottom, lessThanOrEqualTo(360 - 16));
    },
  );

  testWidgets('360 px: a casca não estoura', (tester) async {
    await _pumpShell(tester);
    expect(tester.takeException(), isNull);
    expect(find.text('Conectando'), findsOneWidget);
  });
}
