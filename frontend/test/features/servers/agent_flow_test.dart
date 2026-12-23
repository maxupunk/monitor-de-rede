import 'dart:async';

import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/servers/models/agent_models.dart';
import 'package:netmonitor_app/features/servers/pages/remote_servers_page.dart';
import 'package:netmonitor_app/features/servers/providers/agents_provider.dart';
import 'package:netmonitor_app/features/servers/utils/server_utils.dart';
import 'package:netmonitor_app/features/servers/widgets/agent_enrollment_dialog.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _AdminAuthNotifier extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 'test-token',
    initialized: true,
    user: AuthUser(
      id: 1,
      email: 'admin@netmonitor.local',
      fullName: 'Admin',
      role: UserRole.admin,
    ),
  );
}

typedef _Handler = FutureOr<dynamic> Function(String path, Object? data);

class _FakeApi extends ApiClient {
  _FakeApi(this._handle)
    : super(
        baseUrlProvider: () => 'http://127.0.0.1:1/api',
        tokenProvider: () => 'test-token',
        onUnauthorized: () {},
      );

  final _Handler _handle;
  final List<String> calls = <String>[];

  Future<T> _run<T>(String method, String path, Object? data) async {
    calls.add('$method $path');
    return await _handle('$method $path', data) as T;
  }

  @override
  Future<T> get<T>(
    String path, {
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    CancelToken? cancelToken,
  }) => _run<T>('GET', path, null);

  @override
  Future<T> post<T>(
    String path, {
    Object? data,
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    CancelToken? cancelToken,
  }) => _run<T>('POST', path, data);

  @override
  Future<T> put<T>(
    String path, {
    Object? data,
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    CancelToken? cancelToken,
  }) => _run<T>('PUT', path, data);
}

Map<String, dynamic> _agentJson({bool connected = true}) => <String, dynamic>{
  'id': 3,
  'name': 'srv-3',
  'hostKey': 'agent-3',
  'status': 'online',
  'connected': connected,
  'version': 'v1.0.17',
  'centralVersion': 'v1.0.17',
  'host': <String, dynamic>{
    'policy': <String>['read', 'monitor'],
    'docker': <String, dynamic>{'available': true},
    'compose': <String, dynamic>{'available': true},
  },
};

Map<String, dynamic> _batchJson({required bool running, String? status}) =>
    <String, dynamic>{
      'id': 'lote-1',
      'running': running,
      'cancelRequested': false,
      'items': <Map<String, dynamic>>[
        <String, dynamic>{
          'agentId': 3,
          'name': 'srv-3',
          'toVersion': 'v1.0.18',
          'status': status ?? 'updating',
        },
      ],
    };

Widget _app(_FakeApi api, Widget child) => ProviderScope(
  overrides: <Override>[
    apiClientProvider.overrideWithValue(api),
    authProvider.overrideWith(_AdminAuthNotifier.new),
  ],
  child: MaterialApp(
    theme: AppTheme.dark(),
    home: Scaffold(body: child),
  ),
);

AgentEnrollmentView _enrollment(String code) =>
    AgentEnrollmentView.fromJson(_enrollmentJson(code));

Map<String, dynamic> _commandsJson(String mark) => <String, dynamic>{
  'addressId': null,
  'serverUrl': 'http://10.0.0.1:3333',
  'dockerCommand': 'docker $mark',
  'systemdCommand': 'systemd $mark',
  'policy': <String, dynamic>{
    'allow': <String>['read', 'database'],
    'databaseTargets': '10.0.0.5:5432',
  },
};

Map<String, dynamic> _enrollmentJson(String code) => <String, dynamic>{
  'code': code,
  'expiresInSeconds': 900,
  'commands': _commandsJson(code),
};

Future<void> _openDialog(WidgetTester tester, _FakeApi api) async {
  tester.view.physicalSize = const Size(1200, 2400);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(
    _app(
      api,
      Builder(
        builder: (context) => TextButton(
          onPressed: () => showAgentEnrollmentDialog(
            context,
            agent: AgentView.fromJson(_agentJson(connected: false)),
            enrollment: _enrollment('nma_original'),
          ),
          child: const Text('abrir'),
        ),
      ),
    ),
  );
  await tester.tap(find.text('abrir'));
  await tester.pumpAndSettle();
}

String _shownCommand(WidgetTester tester) =>
    tester.widget<CodeViewer>(find.byType(CodeViewer)).code;

void main() {
  test('sem conexão o servidor não aparece como conectado', () {
    // Central recém-reiniciada: o banco ainda diz `online`, o hub não o tem.
    final agent = AgentView.fromJson(_agentJson(connected: false));
    expect(agentStatusVisual(agent).label, 'Desconectado');
    expect(agentOfflineMessage(agent), contains('journalctl'));
    expect(
      agentOfflineMessage(AgentView.fromJson(_agentJson())),
      isNull,
      reason: 'conectado não tem o que explicar',
    );
    expect(
      agentOfflineMessage(agent.copyWith(status: 'pending')),
      isNull,
      reason: 'instalação pendente já tem o próprio aviso',
    );
  });

  test(
    'a resposta do POST não desfaz o fim do lote que veio pelo SSE',
    () async {
      late ProviderContainer container;
      final api = _FakeApi((path, _) {
        // A falha foi imediata: o estado final chega antes da resposta.
        container
            .read(agentsProvider.notifier)
            .applyUpdateBatchPayload(
              _batchJson(running: false, status: 'failed'),
            );
        return _batchJson(running: true, status: 'pending');
      });
      container = ProviderContainer(
        overrides: <Override>[apiClientProvider.overrideWithValue(api)],
      );
      addTearDown(container.dispose);
      await container.read(agentsProvider.notifier).updateAgentBinary(3);
      expect(container.read(agentsProvider).updateBatch?.running, isFalse);
    },
  );

  test('agente cadastrado em outra aba entra na lista; sonda não', () async {
    final api = _FakeApi((_, _) => <dynamic>[_agentJson()]);
    final container = ProviderContainer(
      overrides: <Override>[apiClientProvider.overrideWithValue(api)],
    );
    addTearDown(container.dispose);
    final notifier = container.read(agentsProvider.notifier);
    notifier.state = const AgentsState(loaded: true);
    notifier.applyRealtimeStatus(<String, dynamic>{
      'id': 9,
      'status': 'online',
    });
    expect(api.calls, isEmpty);
    notifier.applyRealtimeStatus(<String, dynamic>{
      'id': 3,
      'status': 'online',
      'centralVersion': 'v1.0.17',
    });
    await Future<void>.delayed(Duration.zero);
    expect(api.calls, <String>['GET /agents']);
    expect(container.read(agentsProvider).byId(3), isNotNull);
  });

  testWidgets('ao reconectar o stream, relê a lista e larga o lote perdido', (
    tester,
  ) async {
    var connected = true;
    final api = _FakeApi(
      (path, _) => <dynamic>[_agentJson(connected: connected)],
    );
    await tester.pumpWidget(_app(api, const RemoteServersPage()));
    await tester.pumpAndSettle();
    final container = ProviderScope.containerOf(
      tester.element(find.byType(RemoteServersPage)),
    );
    container
        .read(agentsProvider.notifier)
        .applyUpdateBatchPayload(_batchJson(running: true));
    await tester.pump();
    expect(find.text('Atualização de agentes em andamento'), findsOneWidget);

    connected = false;
    container
        .read(sseServiceProvider.notifier)
        .dispatchForTest(
          const SseEvent(
            type: 'stream:connected',
            timestamp: '2026-12-23T10:00:00Z',
            data: <String, dynamic>{},
          ),
        );
    await tester.pumpAndSettle();
    expect(find.text('Atualização de agentes em andamento'), findsNothing);
    expect(find.text('Desconectado'), findsOneWidget);
    expect(find.textContaining('Ele se reconecta sozinho'), findsOneWidget);
  });

  testWidgets('erro ao salvar mantém o formulário aberto com o motivo', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(1200, 1600);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final api = _FakeApi((path, _) {
      if (path == 'GET /agents') return <dynamic>[_agentJson()];
      throw StateError('sem rede');
    });
    await tester.pumpWidget(_app(api, const RemoteServersPage()));
    await tester.pumpAndSettle();
    await tester.tap(find.byTooltip('Mais ações'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Editar'));
    await tester.pumpAndSettle();

    final name = find.widgetWithText(TextField, 'Nome do servidor');
    await tester.enterText(name, '  ');
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    expect(find.text('Informe o nome do servidor.'), findsOneWidget);
    expect(api.calls, <String>['GET /agents']);

    await tester.enterText(name, 'srv-novo');
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    expect(find.text('Salvar alterações'), findsOneWidget);
    expect(find.text('srv-novo'), findsOneWidget, reason: 'nada se perde');
  });

  group('diálogo de instalação', () {
    testWidgets('só vale o comando da última permissão marcada', (
      tester,
    ) async {
      final pending = <Completer<dynamic>>[];
      final api = _FakeApi((path, _) {
        if (path == 'POST /agents/install-commands') {
          pending.add(Completer<dynamic>());
          return pending.last.future;
        }
        return <dynamic>[];
      });
      await _openDialog(tester, api);
      await tester.tap(find.widgetWithText(FilterChip, 'Compose'));
      await tester.pump();
      await tester.tap(find.widgetWithText(FilterChip, 'Descoberta'));
      await tester.pump();
      expect(pending, hasLength(2));

      pending[1].complete(_commandsJson('segundo'));
      await tester.pump();
      pending[0].complete(_commandsJson('primeiro'));
      await tester.pumpAndSettle();
      expect(_shownCommand(tester), 'systemd segundo');
      for (final label in <String>['Compose', 'Descoberta']) {
        expect(
          tester
              .widget<FilterChip>(find.widgetWithText(FilterChip, label))
              .selected,
          isTrue,
          reason: label,
        );
      }
    });

    testWidgets('sem destino de banco não sobra comando antigo para copiar', (
      tester,
    ) async {
      final api = _FakeApi(
        (path, _) => path == 'POST /agents/install-commands'
            ? _commandsJson('novo')
            : <dynamic>[],
      );
      await _openDialog(tester, api);
      final targets = find.byWidgetPredicate(
        (w) => w is TextField && w.controller?.text == '10.0.0.5:5432',
      );
      await tester.enterText(targets, '');
      await tester.pump(const Duration(seconds: 1));
      await tester.pumpAndSettle();
      expect(find.byType(CodeViewer), findsNothing);
      expect(api.calls, isNot(contains('POST /agents/install-commands')));

      await tester.enterText(find.byType(TextField).last, '10.0.0.6:5432');
      await tester.pump(const Duration(seconds: 1));
      await tester.pumpAndSettle();
      expect(_shownCommand(tester), 'systemd novo');
    });

    testWidgets('código vencido oferece outro no mesmo lugar', (tester) async {
      final sentCodes = <Object?>[];
      final api = _FakeApi((path, data) {
        if (path == 'POST /agents/3/enrollment') {
          return _enrollmentJson('nma_renovado');
        }
        if (path == 'POST /agents/install-commands') {
          sentCodes.add((data! as Map<String, dynamic>)['code']);
          return _commandsJson('renovado');
        }
        return <dynamic>[];
      });
      await _openDialog(tester, api);
      expect(find.textContaining('válido por 15 min'), findsOneWidget);
      await tester.pump(const Duration(minutes: 15));
      await tester.pumpAndSettle();
      expect(find.textContaining('O código venceu'), findsOneWidget);

      await tester.tap(find.text('Gerar novo código'));
      await tester.pumpAndSettle();
      expect(find.textContaining('O código venceu'), findsNothing);
      expect(sentCodes, <Object?>['nma_renovado']);
      expect(_shownCommand(tester), 'systemd renovado');
    });
  });
}
