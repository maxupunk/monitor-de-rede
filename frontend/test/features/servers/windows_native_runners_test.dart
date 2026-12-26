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
import 'package:netmonitor_app/features/core/models/agent_permission_models.dart';
import 'package:netmonitor_app/features/servers/models/agent_models.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/pages/remote_servers_page.dart';
import 'package:netmonitor_app/features/servers/providers/agents_provider.dart';
import 'package:netmonitor_app/features/servers/providers/ci_runners_provider.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/utils/ci_runner_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/agent_enrollment_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_host_limits_card.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_pool_card.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_pool_wizard_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_readiness_panel.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_workflow_snippet.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _AdminAuthNotifier extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 'jwt',
    initialized: true,
    user: AuthUser(
      id: 1,
      email: 'admin@netmonitor.local',
      fullName: 'Admin',
      role: UserRole.admin,
    ),
  );
}

class _NoHttpApiClient extends ApiClient {
  _NoHttpApiClient()
    : super(
        baseUrlProvider: () => 'http://127.0.0.1:1/api',
        tokenProvider: () => 'jwt',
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
    if (path == '/server-addresses') return <dynamic>[] as T;
    if (path == '/agents') return <dynamic>[] as T;
    throw StateError('HTTP GET inesperado: $path');
  }
}

class _FakeAgentsNotifier extends AgentsNotifier {
  _FakeAgentsNotifier(this._agents);

  final List<AgentView> _agents;

  @override
  AgentsState build() => AgentsState(agents: _agents, loaded: true);

  @override
  Future<void> fetchAgents() async {}

  @override
  Future<void> fetchServerAddresses() async {}
}

class _FakeDeploysNotifier extends DeploysNotifier {
  _FakeDeploysNotifier({
    required this.connections,
    this.repositories = const <DeployRepositoryView>[],
  });

  final List<DeployGithubConnectionView> connections;
  final List<DeployRepositoryView> repositories;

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
      githubConnections: connections,
      hookPath: '/api/deploy-hooks/github-app',
      oidcAudience: 'netmonitor',
      guide: const DeployGuideView(complete: true, steps: <DeployGuideStep>[]),
    ),
  );

  @override
  Future<bool> fetchOverview() async => true;

  @override
  Future<List<DeployRepositoryView>> githubRepositories({
    int? connectionId,
    int? credentialId,
  }) async => repositories;
}

class _FakeCiRunnersNotifier extends CiRunnersNotifier {
  _FakeCiRunnersNotifier({
    this.initialPools = const <RunnerPoolView>[],
    this.initialHosts = const <RunnerHostView>[],
    this.readinessResult,
  });

  final List<RunnerPoolView> initialPools;
  final List<RunnerHostView> initialHosts;
  RunnerReadinessView? readinessResult;
  final List<RunnerPoolInput> checkedInputs = <RunnerPoolInput>[];
  final List<RunnerPoolInput> createdInputs = <RunnerPoolInput>[];
  final List<(int, RunnerPoolPatch)> updatedPools = <(int, RunnerPoolPatch)>[];

  @override
  CiRunnersState build() =>
      CiRunnersState(pools: initialPools, hosts: initialHosts, loaded: true);

  @override
  Future<void> fetchPools() async {}

  @override
  Future<RunnerReadinessView> checkReadiness(RunnerPoolInput input) async {
    checkedInputs.add(input);
    return readinessResult ??
        const RunnerReadinessView(
          canCreate: true,
          repositoryPublic: false,
          runtime: 'native',
          hostOs: 'windows',
          isElevated: true,
          webhookActive: false,
          webhookSettingsUrl:
              'https://github.com/settings/apps/netmonitor-ci/permissions',
          tools: <RunnerToolStatus>[
            RunnerToolStatus(
              name: 'git',
              available: true,
              version: '2.47.1',
              path: r'C:\Program Files\Git\cmd\git.exe',
            ),
            RunnerToolStatus(
              name: 'flutter',
              available: true,
              version: '3.29.0',
            ),
            RunnerToolStatus(
              name: 'vs_build_tools',
              available: true,
              version: '17.12',
            ),
            RunnerToolStatus(name: 'cmake', available: false),
            RunnerToolStatus(name: 'dotnet', available: true, version: '9.0.1'),
          ],
          checks: <RunnerReadinessCheck>[
            RunnerReadinessCheck(
              key: 'agent_online',
              status: 'ok',
              title: 'Agente Windows conectado',
            ),
          ],
        );
  }

  @override
  Future<RunnerPoolView> createPool(RunnerPoolInput input) async {
    createdInputs.add(input);
    return RunnerPoolView(
      id: 42,
      name: input.name,
      agentId: input.agentId,
      agentName: 'win-builder-01',
      agentOnline: true,
      connectionId: input.connectionId,
      scope: input.scope,
      repository: input.repository,
      labels: effectiveRunnerLabels(
        input.labels,
        native: input.runtime == 'native',
      ),
      fullLabels: effectiveRunnerLabels(
        input.labels,
        native: input.runtime == 'native',
      ),
      runsOn: '[self-hosted, windows, netmonitor]',
      workflowSnippet: 'runs-on: [self-hosted, windows, netmonitor]',
      fallbackSnippet: '',
      desiredRunners: input.desiredRunners,
      enabled: true,
      runtime: input.runtime,
      scalingMode: input.scalingMode,
      hostOs: 'windows',
      toolCache: input.toolCache,
      status: 'healthy',
    );
  }

  @override
  Future<RunnerPoolView> updatePool(int id, RunnerPoolPatch patch) async {
    updatedPools.add((id, patch));
    final current = state.pools.firstWhere((p) => p.id == id);
    final updated = current.copyWith(
      scalingMode: patch.scalingMode ?? current.scalingMode,
      desiredRunners: patch.desiredRunners ?? current.desiredRunners,
    );
    state = state.copyWith(
      pools: <RunnerPoolView>[
        for (final p in state.pools)
          if (p.id == id) updated else p,
      ],
    );
    return updated;
  }

  @override
  Future<RunnerPoolDiagnostics> fetchDiagnostics(int poolId) async {
    return const RunnerPoolDiagnostics(
      repository: 'maxupunk/app-privado',
      poolName: 'app-privado-win-builder-01',
      poolLabels: <String>['self-hosted', 'windows', 'netmonitor'],
      recommendedRunsOn: 'runs-on: [self-hosted, windows, netmonitor]',
      diagnosisSeverity: 'ok',
      diagnosisTitle: 'Pool Windows pronto',
      diagnosisDetail: 'Aponte os jobs Windows para este pool.',
    );
  }
}

AgentView _windowsAgent({
  int id = 20,
  String name = 'win-builder-01',
  bool connected = true,
  List<String> policy = const <String>['read', 'runner_native'],
}) {
  return AgentView(
    id: id,
    name: name,
    hostKey: 'agent-$id',
    status: connected ? 'online' : 'offline',
    connected: connected,
    host: AgentHostInfo(
      hostname: 'WIN-BUILD-01',
      os: 'windows',
      arch: 'x86_64',
      policy: policy,
      docker: const AgentCapabilityView(available: false, reason: 'Sem Docker'),
    ),
  );
}

DeployGithubConnectionView _ghConn() => const DeployGithubConnectionView(
  id: 3,
  account: 'maxupunk',
  appSlug: 'netmonitor-ci',
  installed: true,
  canWrite: true,
  canManageRunners: true,
  installUrl: 'https://github.com/apps/netmonitor-ci/installations/new',
  settingsUrl: 'https://github.com/settings/apps/netmonitor-ci',
  permissionsUrl: 'https://github.com/settings/apps/netmonitor-ci/permissions',
  createdAt: '2026-12-26T10:00:00Z',
);

void main() {
  group('ADR 034 — Contratos JSON, permissões e retrocompatibilidade', () {
    test('registra runner_native como permissão sensível fora do padrão', () {
      final meta = agentPermissionsCatalog.singleWhere(
        (p) => p.key == 'runner_native',
      );
      expect(meta.label, 'Runners nativos (Windows)');
      expect(meta.sensitive, isTrue);
      expect(defaultAgentPermissions.contains('runner_native'), isFalse);
      expect(allAgentPermissionKeys().contains('runner_native'), isTrue);
    });

    test('AgentInstallCommands lê powershell com fallback e default vazio', () {
      final modern = AgentInstallCommands.fromJson(<String, dynamic>{
        'serverUrl': 'https://central.local',
        'dockerCommand': 'docker run ...',
        'systemdCommand': 'curl ... | sudo bash',
        'powershell':
            r'$env:AGENT_SERVER_URL="https://central.local"; irm https://central.local/api/agents/install.ps1 | iex',
        'policy': <String, dynamic>{
          'allow': <String>['read', 'runner_native'],
          'databaseTargets': '',
        },
      });
      expect(modern.powershell, contains('install.ps1'));

      final legacy = AgentInstallCommands.fromJson(<String, dynamic>{
        'serverUrl': 'https://central.local',
        'dockerCommand': 'docker run ...',
        'systemdCommand': 'curl ... | sudo bash',
      });
      expect(legacy.powershell, isEmpty);
    });

    test(
      'RunnerPoolView, RunnerReadinessView, RunnerHostView e DTOs suportam ADR 034 e payloads antigos',
      () {
        final winPool = RunnerPoolView.fromJson(<String, dynamic>{
          'id': 7,
          'name': 'flutter-win',
          'agentId': 20,
          'agentName': 'win-builder-01',
          'agentOnline': true,
          'connectionId': 3,
          'scope': 'repository',
          'repository': 'maxupunk/app-privado',
          'labels': <String>['self-hosted', 'netmonitor', 'windows', 'flutter'],
          'fullLabels': <String>[
            'self-hosted',
            'windows',
            'netmonitor',
            'flutter',
          ],
          'runtime': 'native',
          'scalingMode': 'on_demand',
          'queuedJobs': 3,
          'hostOs': 'windows',
          'desiredRunners': 1,
          'enabled': true,
          'toolCache': true,
          'status': 'healthy',
        });
        expect(winPool.isNative, isTrue);
        expect(winPool.isOnDemand, isTrue);
        expect(winPool.queuedJobs, 3);
        expect(winPool.hostOs, 'windows');
        expect(winPool.fullLabels, contains('windows'));
        expect(winPool.customLabels, <String>['flutter']);

        final legacyPool = RunnerPoolView.fromJson(<String, dynamic>{
          'id': 8,
          'name': 'linux-old',
          'agentId': 1,
          'agentName': 'srv-1',
          'agentOnline': true,
          'connectionId': 3,
          'scope': 'repository',
          'labels': <String>['self-hosted', 'netmonitor'],
          'desiredRunners': 1,
          'status': 'healthy',
        });
        expect(legacyPool.runtime, 'docker');
        expect(legacyPool.scalingMode, 'fixed');
        expect(legacyPool.queuedJobs, 0);

        final readiness = RunnerReadinessView.fromJson(<String, dynamic>{
          'canCreate': true,
          'repositoryPublic': false,
          'runtime': 'native',
          'hostOs': 'windows',
          'isElevated': true,
          'webhookActive': true,
          'webhookSettingsUrl': 'https://github.com/settings/apps/ci',
          'tools': <Map<String, dynamic>>[
            <String, dynamic>{
              'name': 'flutter',
              'available': true,
              'version': '3.29.0',
              'path': r'C:\flutter\bin\flutter.bat',
            },
          ],
          'checks': <Map<String, dynamic>>[],
        });
        expect(readiness.isNative, isTrue);
        expect(readiness.isElevated, isTrue);
        expect(readiness.webhookActive, isTrue);
        expect(readiness.tools.single.name, 'flutter');
        expect(readiness.tools.single.version, '3.29.0');

        final host = RunnerHostView.fromJson(<String, dynamic>{
          'agentId': 20,
          'agentName': 'win-builder-01',
          'agentOnline': true,
          'os': 'windows',
          'supportsDocker': false,
          'supportsNative': true,
          'tools': <Map<String, dynamic>>[
            <String, dynamic>{
              'name': 'git',
              'available': true,
              'version': '2.47',
            },
          ],
        });
        expect(host.isWindows, isTrue);
        expect(host.supportsDocker, isFalse);
        expect(host.supportsNative, isTrue);
        expect(host.tools, hasLength(1));

        final inputJson = const RunnerPoolInput(
          name: 'flutter-win',
          agentId: 20,
          connectionId: 3,
          repository: 'maxupunk/app-privado',
          runtime: 'native',
          scalingMode: 'on_demand',
          toolCache: true,
        ).toJson();
        expect(inputJson['runtime'], 'native');
        expect(inputJson['scalingMode'], 'on_demand');

        final patchJson = const RunnerPoolPatch(
          scalingMode: 'on_demand',
        ).toJson();
        expect(patchJson['scalingMode'], 'on_demand');
      },
    );

    test(
      'SSE deploys:runner-pool atualiza queuedJobs e modo sob demanda sem polling HTTP',
      () {
        final fakeApi = _NoHttpApiClient();
        final container = ProviderContainer(
          overrides: <Override>[apiClientProvider.overrideWithValue(fakeApi)],
        );
        addTearDown(container.dispose);

        container.read(areaRealtimeCoordinatorProvider);
        final sse = container.read(sseServiceProvider.notifier);

        sse.dispatchForTest(
          const SseEvent(
            type: 'deploys:runner-pool',
            timestamp: '2026-12-26T12:00:00Z',
            data: <String, dynamic>{
              'id': 55,
              'name': 'win-on-demand',
              'agentId': 20,
              'agentName': 'win-builder-01',
              'agentOnline': true,
              'connectionId': 3,
              'scope': 'repository',
              'repository': 'maxupunk/app-privado',
              'labels': <String>['self-hosted', 'windows', 'netmonitor'],
              'runtime': 'native',
              'scalingMode': 'on_demand',
              'queuedJobs': 2,
              'hostOs': 'windows',
              'desiredRunners': 1,
              'enabled': true,
              'status': 'healthy',
            },
          ),
        );

        final pool = container.read(ciRunnersProvider).byId(55);
        expect(pool?.isNative, isTrue);
        expect(pool?.isOnDemand, isTrue);
        expect(pool?.queuedJobs, 2);
        expect(fakeApi.calls, 0);
      },
    );
  });

  group('ADR 034 — Wizard 4 passos para Windows nativo e bloqueio público', () {
    testWidgets(
      'fluxo completo: seleciona Windows nativo (sem Docker), bloqueia repo público, usa sob demanda e exibe ferramentas',
      (tester) async {
        tester.view.physicalSize = const Size(960, 1400);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final runnersNotifier = _FakeCiRunnersNotifier(
          initialHosts: const <RunnerHostView>[
            RunnerHostView(
              agentId: 20,
              agentName: 'win-builder-01',
              agentOnline: true,
              os: 'windows',
              supportsDocker: false,
              supportsNative: true,
              tools: <RunnerToolStatus>[
                RunnerToolStatus(
                  name: 'flutter',
                  available: true,
                  version: '3.29.0',
                ),
                RunnerToolStatus(name: 'cmake', available: false),
              ],
            ),
          ],
        );
        final deploysNotifier = _FakeDeploysNotifier(
          connections: <DeployGithubConnectionView>[_ghConn()],
          repositories: const <DeployRepositoryView>[
            DeployRepositoryView(
              fullName: 'maxupunk/repo-publico',
              isPrivate: false,
              defaultBranch: 'main',
            ),
            DeployRepositoryView(
              fullName: 'maxupunk/app-privado',
              isPrivate: true,
              defaultBranch: 'main',
            ),
          ],
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              agentsProvider.overrideWith(
                () => _FakeAgentsNotifier(<AgentView>[
                  _windowsAgent(
                    id: 20,
                    name: 'win-builder-01',
                    policy: const <String>['read', 'runner_native'],
                  ),
                  _windowsAgent(
                    id: 21,
                    name: 'win-sem-permissao',
                    policy: const <String>['read'],
                  ),
                ]),
              ),
              deploysProvider.overrideWith(() => deploysNotifier),
              ciRunnersProvider.overrideWith(() => runnersNotifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: RunnerPoolWizardBody(),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Passo 1: servidor Windows nativo elegível + chips de ferramentas + Windows sem permissão visível
        expect(find.text('win-builder-01'), findsOneWidget);
        expect(find.text('Windows · Nativo'), findsWidgets);
        expect(find.text('Flutter 3.29.0'), findsOneWidget);
        expect(find.text('CMake · ausente'), findsOneWidget);
        expect(find.text('win-sem-permissao'), findsOneWidget);
        expect(find.text('Sem permissão runner_native'), findsOneWidget);

        await tester.tap(find.text('Continuar'));
        await tester.pumpAndSettle();

        // Passo 2: aviso de privado apenas + bloqueio visual de repositório público
        expect(
          find.textContaining(
            'Runners nativos no Windows aceitam apenas repositórios privados',
          ),
          findsOneWidget,
        );
        expect(find.text('Público · bloqueado no modo nativo'), findsOneWidget);

        // Tentar tocar no público não seleciona
        await tester.tap(find.text('maxupunk/repo-publico'));
        await tester.pumpAndSettle();
        final continueBtnDisabled = tester.widget<FilledButton>(
          find.ancestor(
            of: find.text('Continuar'),
            matching: find.byWidgetPredicate((w) => w is FilledButton),
          ),
        );
        expect(continueBtnDisabled.onPressed, isNull);

        // Seleciona o repositório privado
        await tester.tap(find.text('maxupunk/app-privado'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Continuar'));
        await tester.pumpAndSettle();

        // Passo 3: defaults Windows nativo (Sob demanda, Máximo de builds simultâneos, chips rápidos, PUB_CACHE)
        expect(find.text('Sob demanda'), findsOneWidget);
        expect(find.text('Fixo (Sempre pronto)'), findsOneWidget);
        expect(find.text('Máximo de builds simultâneos:'), findsOneWidget);
        expect(find.text('windows'), findsOneWidget);
        expect(find.widgetWithText(FilterChip, 'flutter'), findsOneWidget);
        expect(find.widgetWithText(FilterChip, 'x64'), findsOneWidget);
        expect(find.widgetWithText(FilterChip, 'msvc'), findsOneWidget);
        expect(
          find.textContaining('Preserva PUB_CACHE e RUNNER_TOOL_CACHE'),
          findsOneWidget,
        );

        // Ativa chip rápido `flutter`
        await tester.tap(find.widgetWithText(FilterChip, 'flutter'));
        await tester.pumpAndSettle();

        await tester.ensureVisible(find.text('Continuar'));
        await tester.tap(find.text('Continuar'));
        await tester.pumpAndSettle();

        // Passo 4: ferramentas detectadas + aviso de elevação + webhook + snippet Windows
        expect(find.text('Ferramentas detectadas no Windows'), findsOneWidget);
        expect(find.text('Git 2.47.1'), findsOneWidget);
        expect(find.text('Flutter 3.29.0'), findsOneWidget);
        expect(find.text('VS Build Tools / MSVC 17.12'), findsOneWidget);
        expect(find.text('CMake · ausente'), findsOneWidget);
        expect(find.text('.NET 9.0.1'), findsOneWidget);
        expect(find.textContaining('privilégios elevados'), findsOneWidget);
        expect(find.text('Configurar webhook no GitHub App'), findsOneWidget);
        expect(
          find.widgetWithText(
            SelectableText,
            'runs-on: [self-hosted, windows, netmonitor, flutter]',
          ),
          findsOneWidget,
        );

        await tester.ensureVisible(find.text('Criar pool'));
        await tester.tap(find.text('Criar pool'));
        await tester.pumpAndSettle();

        expect(runnersNotifier.createdInputs, hasLength(1));
        final created = runnersNotifier.createdInputs.single;
        expect(created.runtime, 'native');
        expect(created.scalingMode, 'on_demand');
        expect(created.toolCache, isTrue);
        expect(created.labels, <String>['flutter']);
      },
    );

    testWidgets(
      'Passo 4 oculta checkbox de aceite público e bloqueia criação quando modo nativo recebe repo público',
      (tester) async {
        tester.view.physicalSize = const Size(900, 1100);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final runnersNotifier = _FakeCiRunnersNotifier(
          readinessResult: const RunnerReadinessView(
            canCreate: false,
            repositoryPublic: true,
            runtime: 'native',
            hostOs: 'windows',
            checks: <RunnerReadinessCheck>[
              RunnerReadinessCheck(
                key: 'public_repository',
                status: 'error',
                title: 'Repositório público bloqueado no modo nativo',
              ),
            ],
          ),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              agentsProvider.overrideWith(
                () => _FakeAgentsNotifier(<AgentView>[_windowsAgent()]),
              ),
              deploysProvider.overrideWith(
                () => _FakeDeploysNotifier(
                  connections: <DeployGithubConnectionView>[_ghConn()],
                ),
              ),
              ciRunnersProvider.overrideWith(() => runnersNotifier),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: RunnerPoolWizardBody(
                    presetAgentId: 20,
                    presetConnectionId: 3,
                    presetRepository: 'maxupunk/repo-publico',
                    initialStep: 3,
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.byType(CheckboxListTile), findsNothing);
        expect(
          find.textContaining('Repositório público bloqueado no modo nativo'),
          findsWidgets,
        );
        final createBtn = tester.widget<FilledButton>(
          find.ancestor(
            of: find.text('Criar pool'),
            matching: find.byWidgetPredicate((w) => w is FilledButton),
          ),
        );
        expect(createBtn.onPressed, isNull);
      },
    );
  });

  group('ADR 034 — RunnerPoolCard, Snippet, HostLimits e Windows PowerShell', () {
    testWidgets(
      'RunnerPoolCard exibe chips Windows · Nativo, Sob demanda, N na fila e edita modo de escala',
      (tester) async {
        tester.view.physicalSize = const Size(900, 1200);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final pool = RunnerPoolView.fromJson(<String, dynamic>{
          'id': 33,
          'name': 'flutter-windows-pool',
          'agentId': 20,
          'agentName': 'win-builder-01',
          'agentOnline': true,
          'connectionId': 3,
          'scope': 'repository',
          'repository': 'maxupunk/app-privado',
          'labels': <String>['self-hosted', 'windows', 'netmonitor'],
          'fullLabels': <String>['self-hosted', 'windows', 'netmonitor'],
          'runtime': 'native',
          'scalingMode': 'on_demand',
          'queuedJobs': 3,
          'hostOs': 'windows',
          'desiredRunners': 1,
          'enabled': true,
          'status': 'healthy',
        });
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
                  padding: const EdgeInsets.all(16),
                  child: RunnerPoolCard(pool: pool, canAdmin: true),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('Windows · Nativo'), findsOneWidget);
        expect(find.text('Sob demanda'), findsOneWidget);
        expect(find.text('3 na fila'), findsWidgets);
        expect(find.text('Máx. simultâneos:'), findsOneWidget);
        // Em modo sob demanda, o mínimo é 1 (botão de diminuir fica desabilitado em 1)
        final minusBtn = tester.widget<IconButton>(
          find.widgetWithIcon(IconButton, Icons.remove),
        );
        expect(minusBtn.onPressed, isNull);

        // Abre menu -> Editar -> alterna para Fixo e salva
        await tester.tap(find.byTooltip('Ações do pool'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Editar'));
        await tester.pumpAndSettle();

        await tester.tap(find.text('Fixo (Sempre pronto)'));
        await tester.pumpAndSettle();
        await tester.ensureVisible(find.text('Salvar alterações'));
        await tester.tap(find.text('Salvar alterações'));
        await tester.pumpAndSettle();

        expect(notifier.updatedPools, hasLength(1));
        expect(notifier.updatedPools.single.$2.scalingMode, 'fixed');
      },
    );

    testWidgets(
      'RunnerWorkflowSnippet e RunnerHostLimitsCard exibem informações Windows nativas',
      (tester) async {
        tester.view.physicalSize = const Size(900, 1000);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        const winHost = RunnerHostView(
          agentId: 20,
          agentName: 'win-builder-01',
          agentOnline: true,
          maxRunners: 2,
          os: 'windows',
          supportsDocker: false,
          supportsNative: true,
          tools: <RunnerToolStatus>[
            RunnerToolStatus(name: 'flutter', available: true, version: '3.29'),
          ],
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthNotifier.new),
              agentsProvider.overrideWith(
                () => _FakeAgentsNotifier(<AgentView>[_windowsAgent()]),
              ),
              ciRunnersProvider.overrideWith(
                () => _FakeCiRunnersNotifier(
                  initialHosts: const <RunnerHostView>[winHost],
                ),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: Column(
                    children: <Widget>[
                      RunnerWorkflowSnippet(
                        runtime: 'native',
                        labels: <String>['flutter'],
                      ),
                      SizedBox(height: 12),
                      RunnerHostLimitsCard(),
                    ],
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(
          find.widgetWithText(
            SelectableText,
            'runs-on: [self-hosted, windows, netmonitor]',
          ),
          findsOneWidget,
        );
        expect(find.textContaining('flutter build windows'), findsOneWidget);
        expect(find.text('Windows'), findsOneWidget);
        expect(find.text('Modo nativo'), findsOneWidget);
        expect(find.text('Flutter 3.29'), findsOneWidget);
      },
    );

    testWidgets(
      'AgentEnrollmentDialog exibe aba Windows (PowerShell) com comando copiável e instruções',
      (tester) async {
        tester.view.physicalSize = const Size(1200, 1600);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final api = _NoHttpApiClient();
        final enrollment = AgentEnrollmentView.fromJson(<String, dynamic>{
          'code': 'nma_win_123456',
          'expiresInSeconds': 900,
          'commands': <String, dynamic>{
            'addressId': null,
            'serverUrl': 'https://central.local',
            'dockerCommand': 'docker run netmonitor-agent',
            'systemdCommand':
                'curl -fsSL https://central.local/install.sh | sudo bash',
            'powershell':
                r'$env:AGENT_SERVER_URL="https://central.local"; $env:AGENT_ENROLL_CODE="nma_win_123456"; irm https://central.local/api/agents/install.ps1 | iex',
            'policy': <String, dynamic>{
              'allow': <String>['read', 'runner_native'],
              'databaseTargets': '',
            },
          },
        });

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              apiClientProvider.overrideWithValue(api),
              authProvider.overrideWith(_AdminAuthNotifier.new),
              agentsProvider.overrideWith(
                () => _FakeAgentsNotifier(<AgentView>[
                  _windowsAgent(connected: false),
                ]),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: Scaffold(
                body: Builder(
                  builder: (context) => TextButton(
                    onPressed: () => showAgentEnrollmentDialog(
                      context,
                      agent: _windowsAgent(connected: false),
                      enrollment: enrollment,
                    ),
                    child: const Text('abrir'),
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.tap(find.text('abrir'));
        await tester.pumpAndSettle();

        expect(find.text('Windows (PowerShell)'), findsOneWidget);
        await tester.tap(find.text('Windows (PowerShell)'));
        await tester.pumpAndSettle();

        final viewer = tester.widget<CodeViewer>(find.byType(CodeViewer));
        expect(viewer.code, contains('install.ps1'));
        expect(
          find.textContaining(r'$env:AGENT_MODE="console"'),
          findsOneWidget,
        );
        expect(find.textContaining('Windows Service'), findsWidgets);
      },
    );

    testWidgets(
      'RemoteServersPage exibe badge Windows e chip Runners Windows (sem Docker)',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 1000);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthNotifier.new),
              agentsProvider.overrideWith(
                () => _FakeAgentsNotifier(<AgentView>[_windowsAgent()]),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: const Scaffold(body: RemoteServersPage()),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('Windows'), findsOneWidget);
        expect(find.text('Runners Windows (sem Docker)'), findsOneWidget);
      },
    );

    test(
      'effectiveRunnerHostLimits não marca supportsDocker em Windows sem permissão runner',
      () {
        const winWithDockerDesktop = AgentView(
          id: 25,
          name: 'win-desktop',
          hostKey: 'agent-25',
          status: 'online',
          connected: true,
          host: AgentHostInfo(
            os: 'windows',
            policy: <String>['read', 'runner_native'],
            docker: AgentCapabilityView(available: true, version: '27.3'),
          ),
        );
        const backendHost = RunnerHostView(
          agentId: 25,
          agentName: 'win-desktop',
          agentOnline: true,
          os: 'windows',
          supportsDocker: false,
          supportsNative: true,
        );
        final resolved = effectiveRunnerHostLimits(
          25,
          hosts: const <RunnerHostView>[backendHost],
          agents: const <AgentView>[winWithDockerDesktop],
        );
        expect(resolved.supportsDocker, isFalse);
        expect(resolved.supportsNative, isTrue);
      },
    );

    testWidgets(
      'RunnerReadinessPanel omite aviso de webhook on_demand quando showWebhookHint é false (modo fixo)',
      (tester) async {
        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.dark(),
            home: const Scaffold(
              body: RunnerReadinessPanel(
                showWebhookHint: false,
                readiness: RunnerReadinessView(
                  canCreate: true,
                  repositoryPublic: false,
                  runtime: 'docker',
                  webhookActive: false,
                  webhookSettingsUrl: 'https://github.com/settings/apps/ci',
                  checks: <RunnerReadinessCheck>[
                    RunnerReadinessCheck(
                      key: 'agent_online',
                      status: 'ok',
                      title: 'Servidor conectado',
                    ),
                  ],
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('Configurar webhook no GitHub App'), findsNothing);
        expect(find.text('Servidor conectado'), findsOneWidget);
      },
    );
  });
}
