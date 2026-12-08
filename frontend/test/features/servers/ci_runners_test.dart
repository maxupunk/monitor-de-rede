import 'package:dio/dio.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/areas/area_registry.dart';
import 'package:netmonitor_app/areas/servers_area.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/core/models/agent_permission_models.dart';
import 'package:netmonitor_app/features/servers/models/agent_models.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/pages/ci_runners_page.dart';
import 'package:netmonitor_app/features/servers/providers/agents_provider.dart';
import 'package:netmonitor_app/features/servers/providers/ci_runners_provider.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/utils/ci_runner_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_pool_card.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_pool_wizard_dialog.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

Map<String, dynamic> _poolJson({
  int id = 1,
  String name = 'monitor-de-rede-central',
  String status = 'healthy',
  bool publicRepository = true,
  int idle = 1,
  int busy = 0,
}) {
  return <String, dynamic>{
    'id': id,
    'name': name,
    'agentId': 12,
    'agentName': 'central',
    'agentOnline': true,
    'connectionId': 3,
    'scope': 'repository',
    'repository': 'maxupunk/monitor-de-rede',
    'labels': <String>['self-hosted', 'netmonitor', 'linux-x64'],
    'runsOn': '[self-hosted, netmonitor, linux-x64]',
    'workflowSnippet': 'runs-on: [self-hosted, netmonitor, linux-x64]',
    'fallbackSnippet':
        "runs-on: \${{ vars.NETMONITOR_RUNNER_LABELS && fromJSON(vars.NETMONITOR_RUNNER_LABELS) || 'ubuntu-latest' }}",
    'desiredRunners': 1,
    'enabled': true,
    'cpus': 2.0,
    'memory': '4g',
    'toolCache': false,
    'publicRepository': publicRepository,
    'publicAcknowledgedBy': 'Max',
    'publicAcknowledgedAt': '2026-12-05T20:00:00Z',
    'status': status,
    'lastError': null,
    'counts': <String, dynamic>{'starting': 0, 'idle': idle, 'busy': busy},
    'runners': <Map<String, dynamic>>[
      <String, dynamic>{
        'id': 7,
        'name': 'netmonitor-central-1-3f9a1c',
        'status': busy > 0 ? 'busy' : 'idle',
        'jobName': busy > 0 ? 'test-frontend' : null,
        'jobResult': null,
        'startedAt': '2026-12-05T20:01:00Z',
        'jobStartedAt': busy > 0 ? '2026-12-05T20:02:00Z' : null,
        'finishedAt': null,
        'error': null,
      },
    ],
    'createdAt': '2026-12-05T20:00:00Z',
    'updatedAt': '2026-12-05T20:02:00Z',
  };
}

DeployGithubConnectionView _ghConn({
  int id = 3,
  bool installed = true,
  bool canManageRunners = true,
}) {
  return DeployGithubConnectionView(
    id: id,
    account: 'maxupunk',
    appSlug: 'netmonitor-ci',
    installed: installed,
    canWrite: true,
    canManageRunners: canManageRunners,
    installUrl: 'https://github.com/apps/netmonitor-ci/installations/new',
    settingsUrl: 'https://github.com/settings/apps/netmonitor-ci',
    permissionsUrl:
        'https://github.com/settings/apps/netmonitor-ci/permissions',
    createdAt: '2026-12-05T19:00:00Z',
  );
}

AgentView _agent({
  int id = 12,
  String name = 'central',
  bool connected = true,
  List<String> policy = const <String>['read', 'lifecycle', 'runner'],
  String arch = 'x86_64',
}) {
  return AgentView(
    id: id,
    name: name,
    hostKey: 'agent-$id',
    status: connected ? 'online' : 'offline',
    connected: connected,
    host: AgentHostInfo(
      arch: arch,
      policy: policy,
      docker: const AgentCapabilityView(available: true, version: '27.3.1'),
    ),
  );
}

class _CountingNoHttpApiClient extends ApiClient {
  _CountingNoHttpApiClient()
    : super(
        baseUrlProvider: () => 'http://127.0.0.1:1/api',
        tokenProvider: () => null,
        onUnauthorized: () {},
      );

  int calls = 0;

  @override
  Future<T> get<T>(
    String path, {
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    CancelToken? cancelToken,
  }) async {
    calls++;
    throw StateError('HTTP GET inesperado durante teste SSE: $path');
  }
}

class _FakeAuthNotifier extends AuthNotifier {
  _FakeAuthNotifier(this._role);

  final UserRole _role;

  @override
  AuthState build() => AuthState(
    token: 'jwt',
    initialized: true,
    user: AuthUser(id: 1, email: 'admin@netmonitor.local', role: _role),
  );
}

class _FakeAgentsNotifier extends AgentsNotifier {
  _FakeAgentsNotifier(this._agents);

  final List<AgentView> _agents;

  @override
  AgentsState build() => AgentsState(agents: _agents, loaded: true);

  @override
  Future<void> fetchAgents() async {}
}

class _FakeDeploysNotifier extends DeploysNotifier {
  _FakeDeploysNotifier(this._connections);

  final List<DeployGithubConnectionView> _connections;
  final List<int> refreshedIds = <int>[];

  @override
  DeploysState build() => DeploysState(
    overview: DeployOverview(
      applications: const <DeployApplicationView>[],
      recentRuns: const <DeployRunView>[],
      counts: const DeployCounts(
        applications: 0,
        targets: 0,
        succeeded24h: 0,
        failed24h: 0,
      ),
      credentials: const <DeployCredentialView>[],
      githubConnections: _connections,
      hookPath: '/api/deploy-hooks/github-app',
      oidcAudience: 'netmonitor',
      guide: const DeployGuideView(complete: true, steps: <DeployGuideStep>[]),
    ),
  );

  @override
  Future<bool> fetchOverview() async => true;

  @override
  Future<DeployGithubConnectionView> refreshGithub(int id) async {
    refreshedIds.add(id);
    return _connections.first;
  }

  @override
  Future<List<DeployRepositoryView>> githubRepositories({
    int? connectionId,
    int? credentialId,
  }) async {
    return const <DeployRepositoryView>[];
  }
}

class _FakeCiRunnersNotifier extends CiRunnersNotifier {
  _FakeCiRunnersNotifier({
    this.initialPools = const <RunnerPoolView>[],
    this.readinessResult,
  });

  final List<RunnerPoolView> initialPools;
  RunnerReadinessView? readinessResult;
  final List<RunnerPoolInput> createdInputs = <RunnerPoolInput>[];
  int readinessCalls = 0;

  @override
  CiRunnersState build() => CiRunnersState(pools: initialPools, loaded: true);

  @override
  Future<void> fetchPools() async {}

  @override
  Future<RunnerReadinessView> checkReadiness(RunnerPoolInput input) async {
    readinessCalls++;
    return readinessResult ??
        const RunnerReadinessView(
          canCreate: true,
          repositoryPublic: false,
          checks: <RunnerReadinessCheck>[
            RunnerReadinessCheck(
              key: 'agent_online',
              status: 'ok',
              title: 'Servidor conectado',
            ),
          ],
        );
  }

  @override
  Future<RunnerPoolView> createPool(RunnerPoolInput input) async {
    createdInputs.add(input);
    final created = RunnerPoolView.fromJson(
      _poolJson(id: 99, name: input.name, status: 'starting'),
    );
    state = state.copyWith(pools: <RunnerPoolView>[...state.pools, created]);
    return created;
  }
}

FilledButton _findCreatePoolButton(WidgetTester tester) =>
    tester.widget<FilledButton>(
      find.ancestor(
        of: find.text('Criar pool'),
        matching: find.byWidgetPredicate((w) => w is FilledButton),
      ),
    );

void main() {
  group('ADR 029 — Registro de área, catálogo e SSE sem polling', () {
    test(
      'registra permissão runner, rota /deploys/runners, menu e evento SSE',
      () {
        final runnerPerm = agentPermissionsCatalog.singleWhere(
          (p) => p.key == 'runner',
        );
        expect(runnerPerm.sensitive, isTrue);
        expect(runnerPerm.label, 'Runners do GitHub');

        expect(resolveRouteMeta('/deploys/runners')?.area, ProductArea.servers);

        final navEntry = serversArea.nav.singleWhere(
          (n) => n.item?.to == '/deploys/runners',
        );
        expect(navEntry.item?.title, 'Runners do GitHub');
        expect(navEntry.order, 15);
        expect(navEntry.item?.icon, Icons.directions_run_outlined);
      },
    );

    test(
      'aplica snapshot e remoção via SSE deploys:runner-pool sem chamar a API (AGENTS.md §9)',
      () {
        final fakeApi = _CountingNoHttpApiClient();
        final container = ProviderContainer(
          overrides: <Override>[apiClientProvider.overrideWithValue(fakeApi)],
        );
        addTearDown(container.dispose);

        container.read(areaRealtimeCoordinatorProvider);
        final sse = container.read(sseServiceProvider.notifier);
        expect(sse.hasRoute('deploys:runner-pool'), isTrue);

        // Snapshot inicial -> starting
        sse.dispatchForTest(
          SseEvent(
            type: 'deploys:runner-pool',
            timestamp: '2026-12-05T20:00:00Z',
            data: _poolJson(id: 1, status: 'starting', idle: 0),
          ),
        );
        expect(container.read(ciRunnersProvider).pools, hasLength(1));
        expect(container.read(ciRunnersProvider).byId(1)?.status, 'starting');
        expect(fakeApi.calls, 0);

        // Atualização ao vivo -> healthy + busy
        sse.dispatchForTest(
          SseEvent(
            type: 'deploys:runner-pool',
            timestamp: '2026-12-05T20:01:00Z',
            data: _poolJson(id: 1, status: 'healthy', idle: 0, busy: 1),
          ),
        );
        final updated = container.read(ciRunnersProvider).byId(1);
        expect(updated?.status, 'healthy');
        expect(updated?.counts.busy, 1);
        expect(updated?.runners.first.jobName, 'test-frontend');
        expect(fakeApi.calls, 0);

        // Remoção via SSE `{id, deleted: true}`
        sse.dispatchForTest(
          const SseEvent(
            type: 'deploys:runner-pool',
            timestamp: '2026-12-05T20:03:00Z',
            data: <String, dynamic>{'id': 1, 'deleted': true},
          ),
        );
        expect(container.read(ciRunnersProvider).pools, isEmpty);
        expect(fakeApi.calls, 0);
      },
    );
  });

  group('ci_runner_presentation', () {
    test('mapeia todos os status de pool e runner para tons semânticos', () {
      expect(runnerPoolStatusMeta('healthy').tone, SemanticTone.success);
      expect(runnerPoolStatusMeta('degraded').tone, SemanticTone.warning);
      expect(runnerPoolStatusMeta('starting').tone, SemanticTone.info);
      expect(runnerPoolStatusMeta('offline').tone, SemanticTone.error);
      expect(runnerPoolStatusMeta('disabled').tone, SemanticTone.secondary);
      expect(runnerPoolStatusMeta('error').tone, SemanticTone.error);
      expect(runnerPoolStatusMeta('removing').tone, SemanticTone.warning);

      expect(runnerInstanceStatusMeta('idle').tone, SemanticTone.success);
      expect(runnerInstanceStatusMeta('busy').tone, SemanticTone.primary);
      expect(runnerInstanceStatusMeta('failed').tone, SemanticTone.error);
      expect(runnerInstanceStatusMeta('lost').tone, SemanticTone.warning);

      expect(
        formatRunnerCountsSummary(const RunnerCounts(idle: 1, busy: 1)),
        '1 ocioso · 1 em job',
      );
      expect(
        formatRunnerCountsSummary(const RunnerCounts()),
        'Nenhum runner ativo',
      );
      expect(isValidRunnerLabel('linux-x64'), isTrue);
      expect(isValidRunnerLabel('self-hosted'), isFalse);
      expect(isValidRunnerLabel('netmonitor'), isFalse);
      expect(isValidRunnerLabel('com espaço'), isFalse);
      expect(suggestRunnerArchLabel('aarch64'), 'linux-arm64');
      expect(suggestRunnerArchLabel('x86_64'), 'linux-x64');
      expect(
        buildAgentAllowRunnerLine(const <String>['read', 'deploy']),
        'AGENT_ALLOW=read,deploy,runner',
      );
      expect(
        buildAgentAllowRunnerLine(const <String>['read'], local: true),
        'LOCAL_AGENT_ALLOW=read,runner',
      );
      expect(
        buildPreviewWorkflowSnippet(const <String>['linux-x64']),
        'runs-on: [self-hosted, netmonitor, linux-x64]',
      );
    });
  });

  group('CiRunnersPage — estados vazios em ordem', () {
    Future<void> pumpPage(
      WidgetTester tester, {
      required List<DeployGithubConnectionView> connections,
      List<RunnerPoolView> pools = const <RunnerPoolView>[],
      _FakeDeploysNotifier? deploysNotifier,
      Size size = const Size(1280, 900),
    }) async {
      tester.view.physicalSize = size;
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);

      final deploys = deploysNotifier ?? _FakeDeploysNotifier(connections);
      await tester.pumpWidget(
        ProviderScope(
          overrides: <Override>[
            authProvider.overrideWith(() => _FakeAuthNotifier(UserRole.admin)),
            agentsProvider.overrideWith(
              () => _FakeAgentsNotifier(<AgentView>[_agent()]),
            ),
            deploysProvider.overrideWith(() => deploys),
            ciRunnersProvider.overrideWith(
              () => _FakeCiRunnersNotifier(initialPools: pools),
            ),
          ],
          child: MaterialApp(
            theme: AppTheme.dark(),
            home: const Scaffold(
              body: Padding(
                padding: EdgeInsets.all(16),
                child: CiRunnersPage(),
              ),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
    }

    testWidgets('1) sem conexão GitHub mostra ChoiceCard Conectar GitHub App', (
      tester,
    ) async {
      await pumpPage(tester, connections: const <DeployGithubConnectionView>[]);

      expect(find.text('Conectar GitHub App'), findsOneWidget);
      expect(
        find.text('Conceder permissão Administration no GitHub'),
        findsNothing,
      );
    });

    testWidgets(
      '2) conexão sem canManageRunners mostra card warning e botão Já concedi, conferir',
      (tester) async {
        final deploys = _FakeDeploysNotifier(<DeployGithubConnectionView>[
          _ghConn(installed: true, canManageRunners: false),
        ]);
        await pumpPage(
          tester,
          connections: const <DeployGithubConnectionView>[],
          deploysNotifier: deploys,
        );

        expect(
          find.text('Conceder permissão Administration no GitHub'),
          findsOneWidget,
        );
        expect(find.text('Abrir permissões no GitHub'), findsOneWidget);
        expect(find.text('Já concedi, conferir'), findsOneWidget);

        await tester.tap(find.text('Já concedi, conferir'));
        await tester.pumpAndSettle();
        expect(deploys.refreshedIds, <int>[3]);
      },
    );

    testWidgets('3) conexão pronta sem pools mostra 3 passos e CTA', (
      tester,
    ) async {
      await pumpPage(
        tester,
        connections: <DeployGithubConnectionView>[
          _ghConn(installed: true, canManageRunners: true),
        ],
      );

      expect(find.text('Crie seu primeiro pool de runners'), findsOneWidget);
      expect(find.text('Criar primeiro pool'), findsOneWidget);
    });
  });

  group('RunnerPoolWizardBody', () {
    Future<_FakeCiRunnersNotifier> pumpWizard(
      WidgetTester tester, {
      required RunnerReadinessView readiness,
      int initialStep = 3,
      List<AgentView>? agents,
    }) async {
      tester.view.physicalSize = const Size(900, 1100);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);

      final runnersNotifier = _FakeCiRunnersNotifier(
        readinessResult: readiness,
      );
      await tester.pumpWidget(
        ProviderScope(
          overrides: <Override>[
            agentsProvider.overrideWith(
              () => _FakeAgentsNotifier(agents ?? <AgentView>[_agent()]),
            ),
            deploysProvider.overrideWith(
              () =>
                  _FakeDeploysNotifier(<DeployGithubConnectionView>[_ghConn()]),
            ),
            ciRunnersProvider.overrideWith(() => runnersNotifier),
          ],
          child: MaterialApp(
            theme: AppTheme.dark(),
            home: Scaffold(
              body: SingleChildScrollView(
                padding: const EdgeInsets.all(16),
                child: RunnerPoolWizardBody(
                  presetAgentId: 12,
                  presetConnectionId: 3,
                  presetRepository: 'maxupunk/monitor-de-rede',
                  initialStep: initialStep,
                ),
              ),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      return runnersNotifier;
    }

    testWidgets('desabilita Criar pool quando há erro na conferência', (
      tester,
    ) async {
      await pumpWizard(
        tester,
        readiness: const RunnerReadinessView(
          canCreate: false,
          repositoryPublic: false,
          checks: <RunnerReadinessCheck>[
            RunnerReadinessCheck(
              key: 'agent_permission',
              status: 'error',
              title: 'Permissão runner ausente',
              detail: 'Adicione runner em AGENT_ALLOW.',
              action: RunnerReadinessAction(
                kind: 'copy',
                label: 'Copiar AGENT_ALLOW',
                value: 'AGENT_ALLOW=read,runner',
              ),
            ),
          ],
        ),
      );

      expect(find.text('Permissão runner ausente'), findsOneWidget);
      expect(_findCreatePoolButton(tester).onPressed, isNull);
    });

    testWidgets(
      'exige termo obrigatório em repositório público antes de habilitar Criar pool',
      (tester) async {
        final notifier = await pumpWizard(
          tester,
          readiness: const RunnerReadinessView(
            canCreate: true,
            repositoryPublic: true,
            checks: <RunnerReadinessCheck>[
              RunnerReadinessCheck(
                key: 'repository_public',
                status: 'warning',
                title: 'Repositório público',
                detail: 'Exige confirmação do administrador.',
              ),
              RunnerReadinessCheck(
                key: 'fork_approval',
                status: 'ok',
                title: 'Aprovação de PR de fork ativa',
              ),
            ],
          ),
        );

        // Sem marcar o termo, Criar pool permanece desabilitado.
        expect(_findCreatePoolButton(tester).onPressed, isNull);
        expect(
          find.textContaining('workflows deste repositório público'),
          findsOneWidget,
        );

        // Marca o termo obrigatório -> Criar pool fica habilitado e envia input correto.
        await tester.ensureVisible(find.byType(Checkbox));
        await tester.tap(find.byType(Checkbox));
        await tester.pumpAndSettle();
        expect(_findCreatePoolButton(tester).onPressed, isNotNull);

        await tester.ensureVisible(find.text('Criar pool'));
        await tester.tap(find.text('Criar pool'));
        await tester.pumpAndSettle();

        expect(notifier.createdInputs, hasLength(1));
        expect(notifier.createdInputs.first.acknowledgePublic, isTrue);
        expect(notifier.createdInputs.first.toolCache, isFalse);
      },
    );

    testWidgets(
      'passo 1 mostra agente elegível selecionado e linha AGENT_ALLOW nos inelegíveis',
      (tester) async {
        await pumpWizard(
          tester,
          initialStep: 0,
          agents: <AgentView>[
            _agent(id: 12, name: 'central'),
            _agent(
              id: 15,
              name: 'edge-01',
              policy: const <String>['read', 'deploy'],
            ),
          ],
          readiness: const RunnerReadinessView(
            canCreate: true,
            repositoryPublic: false,
            checks: <RunnerReadinessCheck>[],
          ),
        );

        expect(find.text('central'), findsOneWidget);
        expect(find.text('edge-01'), findsOneWidget);
        expect(find.text('AGENT_ALLOW=read,deploy,runner'), findsOneWidget);
      },
    );
  });

  group('RunnerPoolCard e RunnerWorkflowSnippet', () {
    testWidgets(
      'renderiza sem overflow em 360px, exibe aviso público e copia ambos os snippets',
      (tester) async {
        final copied = <String>[];
        tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          SystemChannels.platform,
          (call) async {
            if (call.method == 'Clipboard.setData') {
              final text = (call.arguments as Map)['text'] as String?;
              if (text != null) copied.add(text);
            }
            return null;
          },
        );
        addTearDown(
          () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
            SystemChannels.platform,
            null,
          ),
        );

        tester.view.physicalSize = const Size(360, 900);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final pool = RunnerPoolView.fromJson(
          _poolJson(id: 1, publicRepository: true, idle: 1, busy: 0),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              ciRunnersProvider.overrideWith(
                () => _FakeCiRunnersNotifier(
                  initialPools: <RunnerPoolView>[pool],
                ),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: Scaffold(
                body: SingleChildScrollView(
                  padding: const EdgeInsets.all(12),
                  child: RunnerPoolCard(pool: pool, canAdmin: true),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('monitor-de-rede-central'), findsOneWidget);
        expect(find.text('Saudável'), findsOneWidget);
        expect(find.textContaining('Repositório público'), findsOneWidget);
        expect(find.text('netmonitor-central-1-3f9a1c'), findsOneWidget);

        await tester.ensureVisible(find.text('Usar no workflow'));
        await tester.tap(find.text('Usar no workflow'));
        await tester.pumpAndSettle();

        await tester.ensureVisible(find.text('Copiar direto'));
        await tester.tap(find.text('Copiar direto'));
        await tester.pumpAndSettle();

        await tester.ensureVisible(find.text('Copiar com fallback'));
        await tester.tap(find.text('Copiar com fallback'));
        await tester.pumpAndSettle();

        expect(copied, <String>[pool.workflowSnippet, pool.fallbackSnippet]);
        expect(tester.takeException(), isNull);
      },
    );
  });
}
