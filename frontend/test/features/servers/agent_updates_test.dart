import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/areas/area_registry.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/servers/models/agent_models.dart';
import 'package:netmonitor_app/features/servers/pages/remote_servers_page.dart';
import 'package:netmonitor_app/features/servers/providers/agents_provider.dart';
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

class _FakeAgentsApiClient extends ApiClient {
  _FakeAgentsApiClient()
    : super(
        baseUrlProvider: () => 'http://127.0.0.1:1/api',
        tokenProvider: () => 'test-token',
        onUnauthorized: () {},
      );

  final List<String> getPaths = <String>[];
  final List<String> postPaths = <String>[];
  Map<String, dynamic> postResponse = const <String, dynamic>{};

  @override
  Future<T> get<T>(
    String path, {
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    CancelToken? cancelToken,
  }) async {
    getPaths.add(path);
    if (path == '/agents') {
      return <dynamic>[] as T;
    }
    throw StateError('GET inesperado: $path');
  }

  @override
  Future<T> post<T>(
    String path, {
    Object? data,
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    CancelToken? cancelToken,
  }) async {
    postPaths.add(path);
    return postResponse as T;
  }
}

class _SeededUpdateAgentsNotifier extends AgentsNotifier {
  _SeededUpdateAgentsNotifier(this._initialAgents);

  final List<AgentView> _initialAgents;

  @override
  AgentsState build() => AgentsState(agents: _initialAgents, loaded: true);

  @override
  Future<void> fetchAgents() async {}
}

void main() {
  group('AgentView e AgentUpdateBatchView modelos', () {
    test(
      'AgentView.fromJson usa defaults seguros para centralVersion e updateAvailable',
      () {
        final agent = AgentView.fromJson(<String, dynamic>{
          'id': 3,
          'name': 'srv-2-mini-dell',
          'status': 'online',
          'connected': true,
        });
        expect(agent.centralVersion, '');
        expect(agent.updateAvailable, isFalse);

        final outdated = AgentView.fromJson(<String, dynamic>{
          'id': 4,
          'name': 'srv-3',
          'status': 'online',
          'connected': true,
          'version': 'v1.0.10 (000111a)',
          'centralVersion': 'v1.0.17 (a1b2c3d)',
          'updateAvailable': true,
        });
        expect(outdated.centralVersion, 'v1.0.17 (a1b2c3d)');
        expect(outdated.updateAvailable, isTrue);
      },
    );

    test(
      'applyRealtimeStatus atualiza version, centralVersion e updateAvailable via SSE',
      () {
        final container = ProviderContainer();
        addTearDown(container.dispose);

        final notifier = container.read(agentsProvider.notifier);
        notifier.state = const AgentsState(
          loaded: true,
          agents: <AgentView>[
            AgentView(
              id: 3,
              name: 'srv-2-mini-dell',
              hostKey: 'agent-3',
              status: 'online',
              connected: true,
              version: '0.1.0',
              centralVersion: 'v1.0.17 (a1b2c3d)',
              updateAvailable: true,
            ),
          ],
        );

        notifier.applyRealtimeStatus(<String, dynamic>{
          'id': 3,
          'status': 'online',
          'version': 'v1.0.17 (a1b2c3d)',
          'centralVersion': 'v1.0.17 (a1b2c3d)',
          'updateAvailable': false,
        });

        final updated = container.read(agentsProvider).byId(3)!;
        expect(updated.version, 'v1.0.17 (a1b2c3d)');
        expect(updated.centralVersion, 'v1.0.17 (a1b2c3d)');
        expect(updated.updateAvailable, isFalse);
      },
    );
  });

  group('RemoteServersPage atualização de agentes', () {
    const outdatedAgent = AgentView(
      id: 3,
      name: 'srv-2-mini-dell',
      hostKey: 'agent-3',
      status: 'online',
      connected: true,
      version: 'v1.0.10 (abc1234)',
      centralVersion: 'v1.0.17 (def5678)',
      updateAvailable: true,
      host: AgentHostInfo(
        hostname: 'mini-dell',
        os: 'linux',
        arch: 'amd64',
        docker: AgentCapabilityView(available: true, version: '27.3.1'),
        compose: AgentCapabilityView(available: true, version: '2.29.0'),
      ),
    );

    testWidgets(
      'card com updateAvailable: true mostra chip "Atualização disponível", versão sem "vv" e botão "Atualizar agente"',
      (tester) async {
        final fakeApi = _FakeAgentsApiClient();
        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              apiClientProvider.overrideWithValue(fakeApi),
              authProvider.overrideWith(_AdminAuthNotifier.new),
              agentsProvider.overrideWith(
                () => _SeededUpdateAgentsNotifier(const <AgentView>[
                  outdatedAgent,
                ]),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(body: RemoteServersPage()),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('Atualização disponível'), findsOneWidget);
        expect(find.text('Atualizar agente'), findsOneWidget);
        expect(find.text('Atualizar todos (1)'), findsOneWidget);
        expect(find.textContaining('v1.0.10 (abc1234)'), findsOneWidget);
        expect(find.textContaining('vv1.0.10'), findsNothing);
      },
    );

    testWidgets(
      'applyUpdateBatchPayload atualiza o painel de progresso via SSE sem chamar HTTP',
      (tester) async {
        final fakeApi = _FakeAgentsApiClient();
        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              apiClientProvider.overrideWithValue(fakeApi),
              authProvider.overrideWith(_AdminAuthNotifier.new),
              agentsProvider.overrideWith(
                () => _SeededUpdateAgentsNotifier(const <AgentView>[
                  outdatedAgent,
                ]),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(body: RemoteServersPage()),
            ),
          ),
        );
        await tester.pumpAndSettle();

        final container = ProviderScope.containerOf(
          tester.element(find.byType(RemoteServersPage)),
        );
        container.read(areaRealtimeCoordinatorProvider);
        container
            .read(sseServiceProvider.notifier)
            .dispatchForTest(
              const SseEvent(
                type: 'agents:update',
                timestamp: '2026-12-18T21:15:00Z',
                data: <String, dynamic>{
                  'id': 'batch-uuid-1',
                  'running': true,
                  'cancelRequested': false,
                  'items': <Map<String, dynamic>>[
                    <String, dynamic>{
                      'agentId': 3,
                      'name': 'srv-2-mini-dell',
                      'fromVersion': '0.1.0',
                      'toVersion': 'v1.0.17 (a1b2c3d)',
                      'status': 'updating',
                      'message': null,
                    },
                  ],
                },
              ),
            );
        await tester.pump();

        expect(
          find.text('Atualização de agentes em andamento'),
          findsOneWidget,
        );
        expect(
          find.text('srv-2-mini-dell · v0.1.0 → v1.0.17 (a1b2c3d)'),
          findsOneWidget,
        );
        expect(find.text('Atualizando…'), findsNWidgets(2));
        expect(find.text('Cancelar restantes'), findsOneWidget);
        expect(fakeApi.getPaths, isEmpty);
        expect(fakeApi.postPaths, isEmpty);
      },
    );

    testWidgets(
      'clicar em "Atualizar todos" abre confirmação e ao confirmar chama POST /agents/update-all',
      (tester) async {
        final fakeApi = _FakeAgentsApiClient()
          ..postResponse = <String, dynamic>{
            'id': 'batch-uuid-2',
            'running': true,
            'cancelRequested': false,
            'items': <Map<String, dynamic>>[
              <String, dynamic>{
                'agentId': 3,
                'name': 'srv-2-mini-dell',
                'fromVersion': 'v1.0.10 (abc1234)',
                'toVersion': 'v1.0.17 (def5678)',
                'status': 'pending',
                'message': null,
              },
            ],
          };

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              apiClientProvider.overrideWithValue(fakeApi),
              authProvider.overrideWith(_AdminAuthNotifier.new),
              agentsProvider.overrideWith(
                () => _SeededUpdateAgentsNotifier(const <AgentView>[
                  outdatedAgent,
                ]),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(body: RemoteServersPage()),
            ),
          ),
        );
        await tester.pumpAndSettle();

        await tester.tap(find.text('Atualizar todos (1)'));
        await tester.pumpAndSettle();

        expect(find.text('Atualizar 1 agente(s)?'), findsOneWidget);
        expect(
          find.textContaining('remotos primeiro, agente local por último'),
          findsOneWidget,
        );
        expect(fakeApi.postPaths, isEmpty);

        await tester.tap(find.text('Atualizar todos'));
        await tester.pumpAndSettle();

        expect(fakeApi.postPaths, <String>['/agents/update-all']);
        expect(
          find.text('Atualização de agentes em andamento'),
          findsOneWidget,
        );
        expect(find.text('Pendente'), findsNWidgets(2));
      },
    );
  });
}
