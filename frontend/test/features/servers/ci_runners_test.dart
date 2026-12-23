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
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_host_limits_card.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_host_limits_sheet.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_pool_card.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_pool_wizard_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_diagnostics_dialog.dart';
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

class _StubRunnersApiClient extends ApiClient {
  _StubRunnersApiClient(this.responseData)
    : super(
        baseUrlProvider: () => 'http://127.0.0.1:1/api',
        tokenProvider: () => null,
        onUnauthorized: () {},
      );

  final Map<String, dynamic> responseData;
  final List<String> getPaths = <String>[];

  @override
  Future<T> get<T>(
    String path, {
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    CancelToken? cancelToken,
  }) async {
    getPaths.add(path);
    return responseData as T;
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

class _DeploysOffline extends _FakeDeploysNotifier {
  _DeploysOffline() : super(const <DeployGithubConnectionView>[]);

  @override
  DeploysState build() => const DeploysState(error: 'A central não respondeu.');
}

class _FakeCiRunnersNotifier extends CiRunnersNotifier {
  _FakeCiRunnersNotifier({
    this.initialPools = const <RunnerPoolView>[],
    this.initialHosts = const <RunnerHostView>[],
    this.readinessResult,
    this.diagnosticsResult,
  });

  final List<RunnerPoolView> initialPools;
  final List<RunnerHostView> initialHosts;
  RunnerReadinessView? readinessResult;
  RunnerPoolDiagnostics? diagnosticsResult;
  final List<RunnerPoolInput> createdInputs = <RunnerPoolInput>[];
  final List<(int, RunnerPoolPatch)> updatedPools = <(int, RunnerPoolPatch)>[];
  final List<(int, RunnerHostLimitsInput)> updatedHostLimits =
      <(int, RunnerHostLimitsInput)>[];
  final List<int> fetchedDiagnosticsIds = <int>[];
  int readinessCalls = 0;
  bool readinessFails = false;
  final List<int> stopped = <int>[];
  final List<bool> readinessAcknowledged = <bool>[];

  @override
  CiRunnersState build() =>
      CiRunnersState(pools: initialPools, hosts: initialHosts, loaded: true);

  @override
  Future<void> fetchPools() async {}

  @override
  Future<RunnerPoolView> updatePool(int id, RunnerPoolPatch patch) async {
    updatedPools.add((id, patch));
    return state.pools.firstWhere((pool) => pool.id == id);
  }

  @override
  Future<RunnerHostView> updateHostLimits(
    int agentId,
    RunnerHostLimitsInput input,
  ) async {
    updatedHostLimits.add((agentId, input));
    final existing = state.hostFor(agentId);
    final updated = RunnerHostView(
      agentId: agentId,
      agentName: existing?.agentName ?? 'Servidor #$agentId',
      agentOnline: existing?.agentOnline ?? true,
      maxRunners: input.maxRunners,
      cpus: input.cpus,
      memory: input.memory,
      liveRunners: existing?.liveRunners ?? 0,
      desiredRunners: existing?.desiredRunners ?? 0,
    );
    state = state.copyWith(
      hosts: <RunnerHostView>[
        for (final h in state.hosts)
          if (h.agentId != agentId) h,
        updated,
      ],
    );
    return updated;
  }

  @override
  Future<RunnerReadinessView> checkReadiness(RunnerPoolInput input) async {
    readinessCalls++;
    if (readinessFails) throw const NetworkException();
    readinessAcknowledged.add(input.acknowledgePublic);
    final result = readinessResult;
    if (result != null) {
      // Como a central: repositório público só pode criar com o termo aceito.
      return RunnerReadinessView(
        canCreate:
            result.canCreate &&
            (!result.repositoryPublic || input.acknowledgePublic),
        repositoryPublic: result.repositoryPublic,
        checks: result.checks,
      );
    }
    return const RunnerReadinessView(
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
  Future<void> stopRunner(int poolId, int runnerId) async =>
      stopped.add(runnerId);

  @override
  Future<RunnerPoolView> createPool(RunnerPoolInput input) async {
    createdInputs.add(input);
    final created = RunnerPoolView.fromJson(
      _poolJson(id: 99, name: input.name, status: 'starting'),
    );
    state = state.copyWith(pools: <RunnerPoolView>[...state.pools, created]);
    return created;
  }

  @override
  Future<RunnerPoolDiagnostics> fetchDiagnostics(int poolId) async {
    fetchedDiagnosticsIds.add(poolId);
    return diagnosticsResult ??
        const RunnerPoolDiagnostics(
          repository: 'maxupunk/monitor-de-rede',
          poolName: 'monitor-de-rede-central',
          poolLabels: <String>['self-hosted', 'netmonitor', 'linux-x64'],
          recommendedRunsOn: 'runs-on: [self-hosted, netmonitor]',
          diagnosisSeverity: 'ok',
          diagnosisTitle: 'Tudo certo: jobs rodando neste runner',
          diagnosisDetail:
              'As execuções mais recentes já estão sendo atendidas pelo pool.',
        );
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

    test(
      'aplica payload SSE deploys:runner-host sem HTTP e fetchPools lê hosts ordenados',
      () async {
        final fakeApi = _CountingNoHttpApiClient();
        final sseContainer = ProviderContainer(
          overrides: <Override>[apiClientProvider.overrideWithValue(fakeApi)],
        );
        addTearDown(sseContainer.dispose);

        sseContainer.read(areaRealtimeCoordinatorProvider);
        final sse = sseContainer.read(sseServiceProvider.notifier);
        expect(sse.hasRoute('deploys:runner-host'), isTrue);

        sse.dispatchForTest(
          const SseEvent(
            type: 'deploys:runner-host',
            timestamp: '2026-12-18T17:00:00Z',
            data: <String, dynamic>{
              'agentId': 2,
              'agentName': 'zeta-node',
              'agentOnline': true,
              'maxRunners': 4,
              'cpus': 2.5,
              'memory': '4g',
              'liveRunners': 1,
              'desiredRunners': 2,
            },
          ),
        );
        sse.dispatchForTest(
          const SseEvent(
            type: 'deploys:runner-host',
            timestamp: '2026-12-18T17:01:00Z',
            data: <String, dynamic>{
              'agentId': 1,
              'agentName': 'Alpha-node',
              'agentOnline': true,
              'maxRunners': 6,
              'cpus': null,
              'memory': null,
              'liveRunners': 0,
              'desiredRunners': 3,
            },
          ),
        );

        final sseState = sseContainer.read(ciRunnersProvider);
        expect(sseState.hosts.map((h) => h.agentName).toList(), <String>[
          'Alpha-node',
          'zeta-node',
        ]);
        expect(sseState.hostFor(2)?.maxRunners, 4);
        expect(sseState.hostFor(2)?.cpus, 2.5);
        expect(fakeApi.calls, 0);

        final stubApi = _StubRunnersApiClient(<String, dynamic>{
          'pools': <Map<String, dynamic>>[_poolJson(id: 1)],
          'hosts': <Map<String, dynamic>>[
            <String, dynamic>{
              'agentId': 12,
              'agentName': 'central',
              'agentOnline': true,
              'maxRunners': 8,
              'cpus': 4.0,
              'memory': '8g',
              'liveRunners': 1,
              'desiredRunners': 1,
            },
          ],
        });
        final fetchContainer = ProviderContainer(
          overrides: <Override>[apiClientProvider.overrideWithValue(stubApi)],
        );
        addTearDown(fetchContainer.dispose);

        await fetchContainer.read(ciRunnersProvider.notifier).fetchPools();
        final loaded = fetchContainer.read(ciRunnersProvider);
        expect(loaded.pools, hasLength(1));
        expect(loaded.hosts, hasLength(1));
        expect(loaded.hostFor(12)?.maxRunners, 8);
        expect(loaded.hostFor(12)?.memory, '8g');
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

    testWidgets('sem a lista de conexões não manda conectar de novo', (
      tester,
    ) async {
      await pumpPage(
        tester,
        connections: const <DeployGithubConnectionView>[],
        deploysNotifier: _DeploysOffline(),
      );
      expect(find.text('A central não respondeu.'), findsOneWidget);
      expect(find.text('Tentar novamente'), findsOneWidget);
      expect(find.text('Conectar GitHub App'), findsNothing);
    });

    testWidgets('parar um runner com job pede confirmação', (tester) async {
      final runners = _FakeCiRunnersNotifier(
        initialPools: <RunnerPoolView>[
          RunnerPoolView.fromJson(_poolJson(busy: 1, idle: 0)),
        ],
      );
      await tester.pumpWidget(
        ProviderScope(
          overrides: <Override>[ciRunnersProvider.overrideWith(() => runners)],
          child: MaterialApp(
            theme: AppTheme.light(),
            home: Scaffold(
              body: SingleChildScrollView(
                child: RunnerPoolCard(
                  pool: runners.initialPools.single,
                  canAdmin: true,
                ),
              ),
            ),
          ),
        ),
      );
      await tester.ensureVisible(find.byTooltip('Parar runner'));
      await tester.tap(find.byTooltip('Parar runner'));
      await tester.pumpAndSettle();
      expect(runners.stopped, isEmpty);
      expect(find.textContaining('test-frontend'), findsWidgets);
      await tester.tap(find.text('Parar runner'));
      await tester.pumpAndSettle();
      expect(runners.stopped, <int>[7]);
    });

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
      bool readinessFails = false,
    }) async {
      tester.view.physicalSize = const Size(900, 1100);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);

      final runnersNotifier = _FakeCiRunnersNotifier(readinessResult: readiness)
        ..readinessFails = readinessFails;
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

    testWidgets('a conferência que falhou pode ser refeita ali mesmo', (
      tester,
    ) async {
      final notifier = await pumpWizard(
        tester,
        readiness: const RunnerReadinessView(
          canCreate: true,
          repositoryPublic: false,
          checks: <RunnerReadinessCheck>[],
        ),
        readinessFails: true,
      );
      expect(_findCreatePoolButton(tester).onPressed, isNull);
      notifier.readinessFails = false;
      await tester.tap(find.text('Conferir novamente'));
      await tester.pumpAndSettle();
      expect(_findCreatePoolButton(tester).onPressed, isNotNull);
    });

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
        expect(notifier.readinessAcknowledged, <bool>[false, true]);

        await tester.ensureVisible(find.text('Criar pool'));
        await tester.tap(find.text('Criar pool'));
        await tester.pumpAndSettle();

        expect(notifier.createdInputs, hasLength(1));
        expect(notifier.createdInputs.first.acknowledgePublic, isTrue);
        expect(notifier.createdInputs.first.toolCache, isFalse);
      },
    );

    testWidgets('o termo aceito não passa para outro servidor', (tester) async {
      final notifier = await pumpWizard(
        tester,
        agents: <AgentView>[
          _agent(id: 12, name: 'central'),
          _agent(id: 15, name: 'edge-01'),
        ],
        readiness: const RunnerReadinessView(
          canCreate: true,
          repositoryPublic: true,
          checks: <RunnerReadinessCheck>[],
        ),
      );
      await tester.ensureVisible(find.byType(Checkbox));
      await tester.tap(find.byType(Checkbox));
      await tester.pumpAndSettle();

      Future<void> tapText(String text) async {
        await tester.ensureVisible(find.text(text));
        await tester.tap(find.text(text));
        await tester.pumpAndSettle();
      }

      for (var i = 0; i < 3; i++) {
        await tapText('Voltar');
      }
      await tapText('edge-01');
      for (var i = 0; i < 3; i++) {
        await tapText('Continuar');
      }

      expect(tester.widget<Checkbox>(find.byType(Checkbox)).value, isFalse);
      expect(notifier.readinessAcknowledged.last, isFalse);
      expect(_findCreatePoolButton(tester).onPressed, isNull);
    });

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
    test('a linha recomendada leva os rótulos próprios, sem a arquitetura', () {
      expect(
        recommendedRunnerRunsOn(const <String>['linux-x64', 'rust']),
        'runs-on: [self-hosted, netmonitor, rust]',
      );
    });

    testWidgets('editar o pool não aceita apagar o limite em silêncio', (
      tester,
    ) async {
      tester.view.physicalSize = const Size(360, 900);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final pool = RunnerPoolView.fromJson(_poolJson());
      final notifier = _FakeCiRunnersNotifier(
        initialPools: <RunnerPoolView>[pool],
      );
      await tester.pumpWidget(
        ProviderScope(
          overrides: <Override>[ciRunnersProvider.overrideWith(() => notifier)],
          child: MaterialApp(
            theme: AppTheme.light(),
            home: Scaffold(
              body: SingleChildScrollView(
                child: RunnerPoolCard(pool: pool, canAdmin: true),
              ),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.byType(PopupMenuButton<String>));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Editar'));
      await tester.pumpAndSettle();
      await tester.enterText(
        find.widgetWithText(TextFormField, 'Limite de memória'),
        '',
      );
      await tester.ensureVisible(find.text('Salvar alterações'));
      await tester.tap(find.text('Salvar alterações'));
      await tester.pumpAndSettle();

      expect(notifier.updatedPools, isEmpty);
      expect(
        find.textContaining('vazio não remove o limite atual (4g)'),
        findsOneWidget,
      );
      expect(tester.takeException(), isNull);
    });

    testWidgets(
      'renderiza sem overflow em 360px, exibe aviso público e copia runs-on recomendado no diálogo de diagnóstico',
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
                  diagnosticsResult: const RunnerPoolDiagnostics(
                    repository: 'maxupunk/monitor-de-rede',
                    poolName: 'monitor-de-rede-central',
                    poolLabels: <String>[
                      'self-hosted',
                      'netmonitor',
                      'linux-x64',
                    ],
                    recommendedRunsOn: 'runs-on: [self-hosted, netmonitor]',
                    diagnosisSeverity: 'warning',
                    diagnosisTitle:
                        'Último workflow rodou apenas no GitHub-hosted',
                    diagnosisDetail:
                        'Os jobs pediram ubuntu-latest. Troque para runs-on: [self-hosted, netmonitor].',
                    recentRuns: <RunnerRecentRun>[
                      RunnerRecentRun(
                        id: 501,
                        workflowName: 'CI',
                        event: 'push',
                        status: 'completed',
                        conclusion: 'success',
                        headSha: '49d1c4a9988',
                        createdAt: '2026-12-19T10:00:00Z',
                        htmlUrl:
                            'https://github.com/maxupunk/monitor-de-rede/actions/runs/501',
                        jobsTotal: 3,
                        jobsOnSelfHosted: 0,
                        jobsOnGithubHosted: 3,
                        unmatchedLabels: <String>['ubuntu-latest'],
                      ),
                    ],
                    workflows: <RunnerWorkflowFile>[
                      RunnerWorkflowFile(
                        path: '.github/workflows/ci.yml',
                        jobs: <RunnerWorkflowJob>[
                          RunnerWorkflowJob(
                            jobId: 'flutter',
                            name: 'Flutter',
                            currentRunsOn: 'ubuntu-latest',
                            classification: 'ready_to_migrate',
                            reason: 'Job Linux pronto para o self-hosted.',
                          ),
                        ],
                      ),
                    ],
                  ),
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

        expect(
          find.text('Último workflow rodou apenas no GitHub-hosted'),
          findsOneWidget,
        );
        expect(find.text('runs-on: [self-hosted, netmonitor]'), findsOneWidget);

        await tester.ensureVisible(find.text('Copiar'));
        await tester.tap(find.text('Copiar'));
        await tester.pumpAndSettle();

        expect(copied, <String>['runs-on: [self-hosted, netmonitor]']);
        expect(tester.takeException(), isNull);
      },
    );

    testWidgets(
      'pool em status error exibe aviso de autorrecuperação, botão Tentar agora e mantém Pausar',
      (tester) async {
        final futureIso = DateTime.now()
            .toUtc()
            .add(const Duration(minutes: 8))
            .toIso8601String();
        final json = _poolJson(id: 5, status: 'error', idle: 0, busy: 0)
          ..['lastError'] = 'Falha transitória ao iniciar runner'
          ..['backoffUntil'] = futureIso;
        final pool = RunnerPoolView.fromJson(json);
        final notifier = _FakeCiRunnersNotifier(
          initialPools: <RunnerPoolView>[pool],
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              ciRunnersProvider.overrideWith(() => notifier),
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

        expect(find.text('Pausar'), findsOneWidget);
        expect(find.text('Retomar'), findsNothing);
        expect(
          find.textContaining('Nova tentativa automática prevista às'),
          findsOneWidget,
        );
        expect(find.text('Tentar agora'), findsOneWidget);
        await tester.tap(find.text('Tentar agora'));
        await tester.pumpAndSettle();

        expect(notifier.updatedPools, hasLength(1));
        expect(notifier.updatedPools.single.$1, 5);
        expect(notifier.updatedPools.single.$2.enabled, isTrue);

        // Helper puro: sem backoff futuro informa recuperação automática genérica.
        expect(
          formatRunnerAutoRetryHint(null),
          contains('recuperar o pool automaticamente'),
        );
      },
    );
  });

  group('RunnerHostLimitsSheet e RunnerHostLimitsCard', () {
    testWidgets(
      'RunnerHostLimitsBody recusa memória inválida e CPU <= 0, aceita vírgula e envia RunnerHostLimitsInput',
      (tester) async {
        tester.view.physicalSize = const Size(900, 900);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        const host = RunnerHostView(
          agentId: 12,
          agentName: 'central',
          agentOnline: true,
          maxRunners: 2,
          cpus: 2.0,
          memory: '4g',
          liveRunners: 1,
          desiredRunners: 1,
        );
        final notifier = _FakeCiRunnersNotifier(
          initialHosts: const <RunnerHostView>[host],
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              ciRunnersProvider.overrideWith(() => notifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: RunnerHostLimitsBody(host: host),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        final cpuField = find.widgetWithText(
          TextFormField,
          'Teto de CPU por runner (vCPUs)',
        );
        final memField = find.widgetWithText(
          TextFormField,
          'Teto de memória por runner',
        );

        // CPU <= 0 e memória inválida bloqueiam o envio
        await tester.enterText(cpuField, '0');
        await tester.enterText(memField, '4tb');
        await tester.pumpAndSettle();
        await tester.tap(find.text('Salvar limites'));
        await tester.pumpAndSettle();

        expect(notifier.updatedHostLimits, isEmpty);
        expect(find.text('Informe um número maior que 0.'), findsOneWidget);
        expect(
          find.text('Use número inteiro + b, k, m ou g (ex.: 512m, 4g).'),
          findsOneWidget,
        );

        // Aumenta maxRunners para 3, informa CPU com vírgula e memória válida
        await tester.tap(find.byTooltip('Aumentar limite'));
        await tester.enterText(cpuField, '1,5');
        await tester.enterText(memField, '2048m');
        await tester.pumpAndSettle();

        await tester.tap(find.text('Salvar limites'));
        await tester.pumpAndSettle();

        expect(notifier.updatedHostLimits, hasLength(1));
        final (agentId, sent) = notifier.updatedHostLimits.single;
        expect(agentId, 12);
        expect(sent.maxRunners, 3);
        expect(sent.cpus, 1.5);
        expect(sent.memory, '2048m');
      },
    );

    testWidgets(
      'RunnerHostLimitsCard exibe servidores elegíveis e aviso quando desiredRunners > maxRunners',
      (tester) async {
        tester.view.physicalSize = const Size(1000, 900);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final notifier = _FakeCiRunnersNotifier(
          initialHosts: const <RunnerHostView>[
            RunnerHostView(
              agentId: 12,
              agentName: 'central',
              agentOnline: true,
              maxRunners: 2,
              cpus: 2.0,
              memory: '4g',
              liveRunners: 2,
              desiredRunners: 5,
            ),
          ],
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(
                () => _FakeAuthNotifier(UserRole.admin),
              ),
              agentsProvider.overrideWith(
                () => _FakeAgentsNotifier(<AgentView>[
                  _agent(id: 12, name: 'central'),
                  _agent(
                    id: 15,
                    name: 'edge-sem-entrada',
                    policy: const <String>['read', 'runner'],
                  ),
                ]),
              ),
              ciRunnersProvider.overrideWith(() => notifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: RunnerHostLimitsCard(),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('Limites por servidor'), findsOneWidget);
        expect(find.text('central'), findsOneWidget);
        expect(find.text('2/2 em uso'), findsOneWidget);
        expect(find.text('até 2 vCPU · 4g por runner'), findsOneWidget);
        expect(find.text('Os pools pedem 5; o limite é 2.'), findsOneWidget);
        // Agente elegível sem entrada explícita em `hosts` cai no padrão 2
        expect(find.text('edge-sem-entrada'), findsOneWidget);
        expect(find.text('0/2 em uso'), findsOneWidget);
        expect(find.text('sem teto por runner'), findsOneWidget);
        expect(find.text('Ajustar'), findsNWidgets(2));
      },
    );

    testWidgets(
      'Wizard mostra servidor com maxRunners == 0 como inelegível e respeita teto no passo 3',
      (tester) async {
        tester.view.physicalSize = const Size(900, 1100);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final notifier = _FakeCiRunnersNotifier(
          initialHosts: const <RunnerHostView>[
            RunnerHostView(
              agentId: 12,
              agentName: 'central',
              agentOnline: true,
              maxRunners: 0,
            ),
          ],
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              agentsProvider.overrideWith(
                () => _FakeAgentsNotifier(<AgentView>[
                  _agent(id: 12, name: 'central'),
                ]),
              ),
              deploysProvider.overrideWith(
                () => _FakeDeploysNotifier(<DeployGithubConnectionView>[
                  _ghConn(),
                ]),
              ),
              ciRunnersProvider.overrideWith(() => notifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: RunnerPoolWizardBody(initialStep: 0),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('Limite zerado (0)'), findsOneWidget);
        expect(
          find.text(
            'Limite de runners zerado neste servidor (0). Ajuste em Limites por servidor.',
          ),
          findsOneWidget,
        );
      },
    );

    testWidgets(
      'Wizard passo 3 permite passar de 10 até host.maxRunners e valida CPU/memória contra o teto do servidor',
      (tester) async {
        tester.view.physicalSize = const Size(900, 1100);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final notifier = _FakeCiRunnersNotifier(
          initialHosts: const <RunnerHostView>[
            RunnerHostView(
              agentId: 12,
              agentName: 'central',
              agentOnline: true,
              maxRunners: 12,
              cpus: 1.5,
              memory: '2g',
            ),
          ],
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              agentsProvider.overrideWith(
                () => _FakeAgentsNotifier(<AgentView>[
                  _agent(id: 12, name: 'central'),
                ]),
              ),
              deploysProvider.overrideWith(
                () => _FakeDeploysNotifier(<DeployGithubConnectionView>[
                  _ghConn(),
                ]),
              ),
              ciRunnersProvider.overrideWith(() => notifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: RunnerPoolWizardBody(
                    presetAgentId: 12,
                    presetConnectionId: 3,
                    presetRepository: 'maxupunk/monitor-de-rede',
                    initialStep: 2,
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(
          find.text(
            'Limite do servidor: 12 runners · até 1,5 vCPU · 2g por runner',
          ),
          findsOneWidget,
        );
        // Pré-preenchido respeitando o teto (1,5 vCPU e 2g)
        final cpuField = find.widgetWithText(
          TextFormField,
          'Limite de CPU (vCPUs)',
        );
        final memField = find.widgetWithText(
          TextFormField,
          'Limite de memória',
        );
        expect(tester.widget<TextFormField>(cpuField).controller?.text, '1,5');
        expect(tester.widget<TextFormField>(memField).controller?.text, '2g');

        // Permite aumentar além de 10 até 12
        for (var i = 0; i < 10; i++) {
          await tester.tap(find.byTooltip('Aumentar'));
          await tester.pump();
        }
        await tester.pumpAndSettle();
        expect(find.text('11'), findsOneWidget);

        // Ultrapassar o teto do servidor mostra erro inline e bloqueia Continuar
        await tester.enterText(cpuField, '2');
        await tester.pumpAndSettle();
        expect(
          find.text('Não pode ultrapassar o teto do servidor (1,5 vCPU).'),
          findsOneWidget,
        );
        final continueBtn = tester.widget<FilledButton>(
          find.ancestor(
            of: find.text('Continuar'),
            matching: find.byWidgetPredicate((w) => w is FilledButton),
          ),
        );
        expect(continueBtn.onPressed, isNull);
      },
    );
  });

  group('RunnerDiagnostics — modelos, provider e painel somente leitura', () {
    test(
      'faz parsing de RunnerPoolDiagnostics e chama GET /deploys/runners/pools/{id}/diagnostics',
      () async {
        final diagnosticsJson = <String, dynamic>{
          'repository': 'maxupunk/PontoX-v3',
          'poolName': 'pontox-central',
          'poolLabels': <String>['self-hosted', 'netmonitor', 'linux-x64'],
          'recommendedRunsOn': 'runs-on: [self-hosted, netmonitor]',
          'diagnosisSeverity': 'warning',
          'diagnosisTitle': 'Pool ocioso: último run rodou no GitHub',
          'diagnosisDetail':
              'Os 5 jobs do último workflow pediram ubuntu-latest em vez de self-hosted.',
          'workflowsError': null,
          'runsError': null,
          'recentRuns': <Map<String, dynamic>>[
            <String, dynamic>{
              'id': 123,
              'workflowName': 'CI',
              'event': 'push',
              'status': 'completed',
              'conclusion': 'success',
              'headSha': '49d1c4a001122',
              'createdAt': '2026-12-19T12:00:00Z',
              'htmlUrl':
                  'https://github.com/maxupunk/PontoX-v3/actions/runs/123',
              'jobsTotal': 5,
              'jobsOnSelfHosted': 0,
              'jobsOnGithubHosted': 5,
              'unmatchedLabels': <String>['ubuntu-latest'],
            },
          ],
          'workflows': <Map<String, dynamic>>[
            <String, dynamic>{
              'path': '.github/workflows/ci.yml',
              'jobs': <Map<String, dynamic>>[
                <String, dynamic>{
                  'jobId': 'flutter',
                  'name': 'Flutter tests',
                  'currentRunsOn': 'ubuntu-latest',
                  'classification': 'ready_to_migrate',
                  'reason': 'Job Linux sem Docker pronto para migrar.',
                  'hint': 'Garanta xz-utils e dependências Linux no step.',
                },
                <String, dynamic>{
                  'jobId': 'lint',
                  'name': 'Lint',
                  'currentRunsOn': '[self-hosted, netmonitor]',
                  'classification': 'uses_runner',
                  'reason': 'Já usa os rótulos do pool.',
                  'hint': null,
                },
                <String, dynamic>{
                  'jobId': 'docker',
                  'name': 'Docker build',
                  'currentRunsOn': 'ubuntu-latest',
                  'classification': 'github_hosted_only',
                  'reason': 'Usa docker buildx (sem docker.sock no runner).',
                  'hint': null,
                },
              ],
            },
          ],
        };

        final parsed = RunnerPoolDiagnostics.fromJson(diagnosticsJson);
        expect(parsed.repository, 'maxupunk/PontoX-v3');
        expect(parsed.poolName, 'pontox-central');
        expect(parsed.poolLabels, <String>[
          'self-hosted',
          'netmonitor',
          'linux-x64',
        ]);
        expect(parsed.recommendedRunsOn, 'runs-on: [self-hosted, netmonitor]');
        expect(parsed.diagnosisSeverity, 'warning');
        expect(parsed.recentRuns, hasLength(1));
        expect(parsed.recentRuns.first.jobsTotal, 5);
        expect(parsed.recentRuns.first.jobsOnSelfHosted, 0);
        expect(parsed.recentRuns.first.jobsOnGithubHosted, 5);
        expect(parsed.recentRuns.first.unmatchedLabels, <String>[
          'ubuntu-latest',
        ]);
        expect(parsed.workflows, hasLength(1));
        expect(parsed.workflows.first.jobs, hasLength(3));
        expect(parsed.workflows.first.jobs[0].isReadyToMigrate, isTrue);
        expect(parsed.workflows.first.jobs[1].usesRunner, isTrue);
        expect(parsed.workflows.first.jobs[2].isGithubHostedOnly, isTrue);

        expect(runnerDiagnosisSeverityMeta('ok').tone, SemanticTone.success);
        expect(
          runnerDiagnosisSeverityMeta('warning').tone,
          SemanticTone.warning,
        );
        expect(runnerDiagnosisSeverityMeta('info').tone, SemanticTone.info);
        expect(
          runnerWorkflowJobClassificationMeta('uses_runner').label,
          'Usa o runner',
        );
        expect(
          runnerWorkflowJobClassificationMeta('ready_to_migrate').label,
          'Pronto para migrar',
        );
        expect(
          runnerWorkflowJobClassificationMeta('github_hosted_only').label,
          'Fica no GitHub',
        );
        expect(
          runnerRecentRunStatusMeta('completed', 'success').tone,
          SemanticTone.success,
        );
        expect(
          runnerRecentRunStatusMeta('completed', 'failure').tone,
          SemanticTone.error,
        );
        expect(
          runnerRecentRunStatusMeta('in_progress', null).label,
          'Em andamento',
        );

        final stubApi = _StubRunnersApiClient(diagnosticsJson);
        final container = ProviderContainer(
          overrides: <Override>[apiClientProvider.overrideWithValue(stubApi)],
        );
        addTearDown(container.dispose);

        final notifier = container.read(ciRunnersProvider.notifier);
        final diagnostics = await notifier.fetchDiagnostics(7);
        expect(diagnostics.repository, 'maxupunk/PontoX-v3');
        expect(stubApi.getPaths, <String>[
          '/deploys/runners/pools/7/diagnostics',
        ]);
      },
    );

    testWidgets(
      'renderiza banner, snippet copiável, execuções recentes e workflows somente leitura sem checkboxes nem PR',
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

        tester.view.physicalSize = const Size(900, 1200);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final pool = RunnerPoolView.fromJson(_poolJson(id: 10));
        final notifier = _FakeCiRunnersNotifier(
          initialPools: <RunnerPoolView>[pool],
          diagnosticsResult: const RunnerPoolDiagnostics(
            repository: 'maxupunk/monitor-de-rede',
            poolName: 'monitor-de-rede-central',
            poolLabels: <String>['self-hosted', 'netmonitor', 'linux-x64'],
            recommendedRunsOn: 'runs-on: [self-hosted, netmonitor]',
            diagnosisSeverity: 'warning',
            diagnosisTitle: 'Jobs recentes ainda pedem ubuntu-latest',
            diagnosisDetail:
                'Atualize os jobs Linux compatíveis para runs-on: [self-hosted, netmonitor].',
            recentRuns: <RunnerRecentRun>[
              RunnerRecentRun(
                id: 901,
                workflowName: 'CI Pipeline',
                event: 'push',
                status: 'completed',
                conclusion: 'success',
                headSha: '49d1c4aff001',
                createdAt: '2026-12-19T12:00:00Z',
                htmlUrl:
                    'https://github.com/maxupunk/monitor-de-rede/actions/runs/901',
                jobsTotal: 4,
                jobsOnSelfHosted: 1,
                jobsOnGithubHosted: 3,
                unmatchedLabels: <String>['ubuntu-latest'],
              ),
            ],
            workflows: <RunnerWorkflowFile>[
              RunnerWorkflowFile(
                path: '.github/workflows/ci.yml',
                jobs: <RunnerWorkflowJob>[
                  RunnerWorkflowJob(
                    jobId: 'lint',
                    name: 'Lint',
                    currentRunsOn: '[self-hosted, netmonitor]',
                    classification: 'uses_runner',
                    reason: 'Já usa o runner do NetMonitor.',
                  ),
                  RunnerWorkflowJob(
                    jobId: 'flutter',
                    name: 'Flutter checks',
                    currentRunsOn: 'ubuntu-latest',
                    classification: 'ready_to_migrate',
                    reason: 'Compatível com runner Linux.',
                    hint:
                        'Adicione xz-utils se usar Flutter no container minimal.',
                  ),
                  RunnerWorkflowJob(
                    jobId: 'docker',
                    name: 'Docker build',
                    currentRunsOn: 'ubuntu-latest',
                    classification: 'github_hosted_only',
                    reason: 'Usa Docker buildx; mantido no GitHub.',
                  ),
                ],
              ),
            ],
          ),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              ciRunnersProvider.overrideWith(() => notifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: Scaffold(
                body: SingleChildScrollView(
                  padding: const EdgeInsets.all(16),
                  child: RunnerDiagnosticsPanel(pool: pool),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // 1. Banner de diagnóstico
        expect(
          find.text('Jobs recentes ainda pedem ubuntu-latest'),
          findsOneWidget,
        );
        expect(
          find.text(
            'Atualize os jobs Linux compatíveis para runs-on: [self-hosted, netmonitor].',
          ),
          findsOneWidget,
        );

        // 2. Snippet copiável em 1 clique + rótulos completos do pool
        expect(
          find.widgetWithText(
            SelectableText,
            'runs-on: [self-hosted, netmonitor]',
          ),
          findsOneWidget,
        );
        expect(find.text('linux-x64'), findsOneWidget);
        await tester.tap(find.text('Copiar'));
        await tester.pumpAndSettle();
        expect(copied, <String>['runs-on: [self-hosted, netmonitor]']);

        // 3. Execuções recentes no GitHub Actions
        expect(find.text('CI Pipeline'), findsOneWidget);
        expect(find.text('1/4 no runner'), findsOneWidget);
        expect(find.text('3 GitHub-hosted'), findsOneWidget);
        expect(find.text('ubuntu-latest'), findsOneWidget);
        expect(find.text('Abrir no GitHub'), findsOneWidget);

        // 4. Workflows somente leitura: classificações + dica, sem checkboxes nem botão de PR
        expect(find.text('.github/workflows/ci.yml'), findsOneWidget);
        expect(find.text('Usa o runner'), findsOneWidget);
        expect(find.text('Pronto para migrar'), findsOneWidget);
        expect(find.text('Fica no GitHub'), findsOneWidget);
        expect(
          find.text('Adicione xz-utils se usar Flutter no container minimal.'),
          findsOneWidget,
        );
        expect(find.byType(Checkbox), findsNothing);
        expect(find.textContaining('Abrir PR'), findsNothing);
        expect(find.textContaining('NETMONITOR_RUNNER_LABELS'), findsNothing);

        // Recarregamento manual (sem polling)
        await tester.ensureVisible(find.text('Atualizar diagnóstico'));
        await tester.tap(find.text('Atualizar diagnóstico'));
        await tester.pumpAndSettle();
        expect(notifier.fetchedDiagnosticsIds, <int>[10, 10]);
      },
    );

    testWidgets(
      'renderiza sem overflow em 360px e exibe runsError sem quebrar workflows',
      (tester) async {
        tester.view.physicalSize = const Size(360, 900);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final pool = RunnerPoolView.fromJson(_poolJson(id: 11));
        final notifier = _FakeCiRunnersNotifier(
          initialPools: <RunnerPoolView>[pool],
          diagnosticsResult: const RunnerPoolDiagnostics(
            repository: 'maxupunk/monitor-de-rede',
            poolName: 'monitor-de-rede-central',
            poolLabels: <String>['self-hosted', 'netmonitor'],
            recommendedRunsOn: 'runs-on: [self-hosted, netmonitor]',
            diagnosisSeverity: 'info',
            diagnosisTitle: 'Diagnóstico parcial disponível',
            diagnosisDetail:
                'Os workflows foram lidos, mas o histórico de execuções retornou 403.',
            runsError: 'Sem permissão actions: read para listar execuções.',
            workflows: <RunnerWorkflowFile>[
              RunnerWorkflowFile(
                path: '.github/workflows/ci.yml',
                jobs: <RunnerWorkflowJob>[
                  RunnerWorkflowJob(
                    jobId: 'tests',
                    name: 'Tests',
                    currentRunsOn: 'ubuntu-latest',
                    classification: 'ready_to_migrate',
                    reason: 'Job Linux pronto para migrar.',
                  ),
                ],
              ),
            ],
          ),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              ciRunnersProvider.overrideWith(() => notifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: Scaffold(
                body: SingleChildScrollView(
                  padding: const EdgeInsets.all(12),
                  child: RunnerDiagnosticsPanel(pool: pool),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('Diagnóstico parcial disponível'), findsOneWidget);
        expect(
          find.text('Sem permissão actions: read para listar execuções.'),
          findsOneWidget,
        );
        expect(find.text('.github/workflows/ci.yml'), findsOneWidget);
        expect(find.text('Pronto para migrar'), findsOneWidget);
        expect(tester.takeException(), isNull);
      },
    );
  });
}
