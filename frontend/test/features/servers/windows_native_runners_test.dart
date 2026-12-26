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
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_pool_edit_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_pool_wizard_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_readiness_panel.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_tools_wrap.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_workflow_snippet.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_repository_picker.dart';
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
  _FakeAgentsNotifier(this._agents, {this.onInstallCommands});

  final List<AgentView> _agents;
  final Future<AgentInstallCommands?> Function({
    required String code,
    String? addressId,
    InstallPolicyView? policy,
  })?
  onInstallCommands;

  @override
  AgentsState build() => AgentsState(agents: _agents, loaded: true);

  void replaceAgents(List<AgentView> next) {
    state = state.copyWith(agents: next);
  }

  @override
  Future<void> fetchAgents() async {}

  @override
  Future<void> fetchServerAddresses() async {}

  @override
  Future<AgentInstallCommands?> installCommands({
    required String code,
    String? addressId,
    InstallPolicyView? policy,
  }) async {
    if (onInstallCommands != null) {
      return onInstallCommands!(
        code: code,
        addressId: addressId,
        policy: policy,
      );
    }
    return super.installCommands(
      code: code,
      addressId: addressId,
      policy: policy,
    );
  }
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

  void replaceHosts(List<RunnerHostView> nextHosts) {
    state = state.copyWith(hosts: nextHosts);
  }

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

AgentView _linuxAgent({
  int id = 10,
  String name = 'linux-builder-01',
  bool connected = true,
  List<String> policy = const <String>['read', 'runner'],
}) {
  return AgentView(
    id: id,
    name: name,
    hostKey: 'agent-$id',
    status: connected ? 'online' : 'offline',
    connected: connected,
    host: AgentHostInfo(
      hostname: 'LINUX-BUILD-01',
      os: 'linux',
      arch: 'x86_64',
      policy: policy,
      docker: const AgentCapabilityView(available: true, version: '27.3.1'),
    ),
  );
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
        expect(find.text('Bloqueado (público)'), findsOneWidget);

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

  group('Regressões da auditoria UX/Fluxo/Bugs/SOLID (#57)', () {
    testWidgets(
      'aba Windows (PowerShell) oferece preset 1-clique (read, runner_native) e regenera comando',
      (tester) async {
        tester.view.physicalSize = const Size(1200, 1800);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        InstallPolicyView? sentPolicy;
        final agentsNotifier = _FakeAgentsNotifier(
          <AgentView>[
            _windowsAgent(connected: false, policy: const <String>['read']),
          ],
          onInstallCommands:
              ({
                required String code,
                String? addressId,
                InstallPolicyView? policy,
              }) async {
                sentPolicy = policy;
                return AgentInstallCommands(
                  addressId: addressId,
                  serverUrl: 'https://central.local',
                  dockerCommand: 'docker run netmonitor-agent',
                  systemdCommand: 'curl ... | sudo bash',
                  powershell:
                      r'$env:AGENT_ALLOW="read,runner_native"; irm https://central.local/api/agents/install.ps1 | iex',
                  policy:
                      policy ??
                      const InstallPolicyView(
                        allow: <String>['read', 'runner_native'],
                        databaseTargets: '',
                      ),
                );
              },
        );

        final enrollment = AgentEnrollmentView.fromJson(<String, dynamic>{
          'code': 'nma_win_preset',
          'expiresInSeconds': 900,
          'commands': <String, dynamic>{
            'addressId': null,
            'serverUrl': 'https://central.local',
            'dockerCommand': 'docker run netmonitor-agent',
            'systemdCommand': 'curl ... | sudo bash',
            'powershell':
                r'$env:AGENT_ALLOW="read,lifecycle"; irm https://central.local/api/agents/install.ps1 | iex',
            'policy': <String, dynamic>{
              'allow': <String>['read', 'lifecycle'],
              'databaseTargets': '',
            },
          },
        });

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthNotifier.new),
              agentsProvider.overrideWith(() => agentsNotifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: Scaffold(
                body: Builder(
                  builder: (context) => TextButton(
                    onPressed: () => showAgentEnrollmentDialog(
                      context,
                      agent: _windowsAgent(
                        connected: false,
                        policy: const <String>['read'],
                      ),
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
        await tester.tap(find.text('Windows (PowerShell)'));
        await tester.pumpAndSettle();

        expect(find.text('Permissão runner_native desativada'), findsOneWidget);
        expect(
          find.text('Aplicar preset Windows (read, runner_native)'),
          findsOneWidget,
        );

        await tester.tap(
          find.text('Aplicar preset Windows (read, runner_native)'),
        );
        await tester.pumpAndSettle();

        expect(sentPolicy?.allow, <String>['read', 'runner_native']);
        expect(find.text('Permissão runner_native desativada'), findsNothing);
        final viewer = tester.widget<CodeViewer>(find.byType(CodeViewer));
        expect(viewer.code, contains('read,runner_native'));
      },
    );

    testWidgets(
      'banner _connectedNow avisa falta de runner_native quando agente Windows conecta sem a permissão',
      (tester) async {
        tester.view.physicalSize = const Size(1200, 1800);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final agentsNotifier = _FakeAgentsNotifier(<AgentView>[
          _windowsAgent(connected: false, policy: const <String>['read']),
        ]);
        final enrollment = AgentEnrollmentView.fromJson(<String, dynamic>{
          'code': 'nma_win_conn',
          'expiresInSeconds': 900,
          'commands': <String, dynamic>{
            'serverUrl': 'https://central.local',
            'dockerCommand': 'docker run',
            'systemdCommand': 'curl ...',
            'powershell': 'irm ... | iex',
            'policy': <String, dynamic>{
              'allow': <String>['read'],
              'databaseTargets': '',
            },
          },
        });

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthNotifier.new),
              agentsProvider.overrideWith(() => agentsNotifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: Scaffold(
                body: Builder(
                  builder: (context) => TextButton(
                    onPressed: () => showAgentEnrollmentDialog(
                      context,
                      agent: _windowsAgent(
                        connected: false,
                        policy: const <String>['read'],
                      ),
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

        // Conecta agente Windows SEM runner_native
        agentsNotifier.replaceAgents(<AgentView>[
          _windowsAgent(connected: true, policy: const <String>['read']),
        ]);
        await tester.pumpAndSettle();

        expect(find.text('win-builder-01 conectado!'), findsOneWidget);
        expect(
          find.textContaining('permissão runner_native não está ativa'),
          findsOneWidget,
        );
        expect(find.text('Abrir Runners do GitHub'), findsNothing);

        // Quando recebe runner_native, libera o atalho de Runners
        agentsNotifier.replaceAgents(<AgentView>[
          _windowsAgent(
            connected: true,
            policy: const <String>['read', 'runner_native'],
          ),
        ]);
        await tester.pumpAndSettle();

        expect(
          find.textContaining('pronto para métricas e runners nativos'),
          findsOneWidget,
        );
        expect(find.text('Abrir Runners do GitHub'), findsOneWidget);
      },
    );

    testWidgets(
      'trocar Linux para Windows limpa repositório público bloqueado sem travar a lista privada',
      (tester) async {
        tester.view.physicalSize = const Size(960, 1400);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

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
                  _linuxAgent(id: 10, name: 'linux-builder-01'),
                  _windowsAgent(id: 20, name: 'win-builder-01'),
                ]),
              ),
              deploysProvider.overrideWith(() => deploysNotifier),
              ciRunnersProvider.overrideWith(_FakeCiRunnersNotifier.new),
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

        // Passo 1 (Linux já selecionado) -> Passo 2 -> seleciona repo público
        await tester.tap(find.text('Continuar'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('maxupunk/repo-publico'));
        await tester.pumpAndSettle();

        // Volta ao Passo 1 -> troca para Windows -> volta ao Passo 2
        await tester.tap(find.text('Voltar'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('win-builder-01'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Continuar'));
        await tester.pumpAndSettle();

        // Repo privado aparece imediatamente sem travar atrás da busca do repo público
        expect(find.text('maxupunk/app-privado'), findsOneWidget);
        expect(find.text('Ocultar'), findsNothing);
        expect(find.text('Bloqueado (público)'), findsOneWidget);
      },
    );

    testWidgets(
      'DeployRepositoryPicker em tela estreita (320px) não sofre overflow, remove Opacity e esconde Ocultar quando bloqueado',
      (tester) async {
        tester.view.physicalSize = const Size(320, 800);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.dark(),
            home: Scaffold(
              body: Padding(
                padding: const EdgeInsets.all(8),
                child: DeployRepositoryPicker(
                  repositories: const <DeployRepositoryView>[
                    DeployRepositoryView(
                      fullName:
                          'organizacao-muito-longa/repositorio-publico-extenso-mobile',
                      description:
                          'Descrição longa para validar ausência de overflow',
                      isPrivate: false,
                      defaultBranch: 'main',
                    ),
                    DeployRepositoryView(
                      fullName: 'organizacao-muito-longa/app-privado',
                      isPrivate: true,
                      defaultBranch: 'main',
                    ),
                  ],
                  query:
                      'organizacao-muito-longa/repositorio-publico-extenso-mobile',
                  selectedRepository:
                      'organizacao-muito-longa/repositorio-publico-extenso-mobile',
                  loading: false,
                  expanded: false,
                  accountLabel: 'organizacao-muito-longa',
                  connectionInstalled: true,
                  blockPublicRepositories: true,
                  onSelect: (_) {},
                  onRefresh: () {},
                  onToggleExpanded: () {},
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(find.text('Ocultar'), findsNothing);
        expect(find.text('Bloqueado (público)'), findsOneWidget);
        // Mesmo com a query preenchida com o repo público bloqueado, o privado continua visível
        expect(
          find.text('organizacao-muito-longa/app-privado'),
          findsOneWidget,
        );
        // Nenhum Opacity com opacity < 1 reduzindo contraste no item bloqueado
        final dimmedOpacities = tester
            .widgetList<Opacity>(find.byType(Opacity))
            .where((o) => o.opacity < 1.0);
        expect(dimmedOpacities, isEmpty);
      },
    );

    testWidgets(
      'Passo 3 em servidor Linux/Docker condiciona texto de Sob demanda sem citar VM Windows nem repetir badge',
      (tester) async {
        tester.view.physicalSize = const Size(900, 1200);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              agentsProvider.overrideWith(
                () => _FakeAgentsNotifier(<AgentView>[_linuxAgent()]),
              ),
              deploysProvider.overrideWith(
                () => _FakeDeploysNotifier(
                  connections: <DeployGithubConnectionView>[_ghConn()],
                ),
              ),
              ciRunnersProvider.overrideWith(_FakeCiRunnersNotifier.new),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: RunnerPoolWizardBody(
                    presetAgentId: 10,
                    presetConnectionId: 3,
                    presetRepository: 'maxupunk/app-privado',
                    initialStep: 2,
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('Sob demanda'), findsOneWidget);
        expect(find.textContaining('VM Windows'), findsNothing);
        expect(find.textContaining('containers ociosos'), findsOneWidget);
        expect(find.text('Padrão para Docker'), findsOneWidget);
      },
    );

    testWidgets(
      'Passo 3 mantém Continuar habilitado e usa valor clampado quando host.maxRunners cai via SSE',
      (tester) async {
        tester.view.physicalSize = const Size(900, 1200);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final runnersNotifier = _FakeCiRunnersNotifier(
          initialHosts: const <RunnerHostView>[
            RunnerHostView(
              agentId: 20,
              agentName: 'win-builder-01',
              agentOnline: true,
              maxRunners: 4,
              os: 'windows',
              supportsDocker: false,
              supportsNative: true,
            ),
          ],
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
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: RunnerPoolWizardBody(
                    presetAgentId: 20,
                    presetConnectionId: 3,
                    presetRepository: 'maxupunk/app-privado',
                    initialStep: 2,
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Sobe desiredRunners para 4
        for (var i = 0; i < 3; i++) {
          await tester.tap(find.byTooltip('Aumentar'));
          await tester.pump();
        }
        await tester.pumpAndSettle();
        expect(
          find.textContaining('limita até 4 builds simultâneos'),
          findsOneWidget,
        );

        // SSE reduz host.maxRunners para 2
        runnersNotifier.replaceHosts(const <RunnerHostView>[
          RunnerHostView(
            agentId: 20,
            agentName: 'win-builder-01',
            agentOnline: true,
            maxRunners: 2,
            os: 'windows',
            supportsDocker: false,
            supportsNative: true,
          ),
        ]);
        await tester.pumpAndSettle();

        expect(
          find.textContaining('limita até 2 builds simultâneos'),
          findsOneWidget,
        );
        final continueBtn = tester.widget<FilledButton>(
          find.ancestor(
            of: find.text('Continuar'),
            matching: find.byWidgetPredicate((w) => w is FilledButton),
          ),
        );
        expect(continueBtn.onPressed, isNotNull);

        await tester.ensureVisible(find.text('Continuar'));
        await tester.tap(find.text('Continuar'));
        await tester.pumpAndSettle();

        expect(runnersNotifier.checkedInputs, hasLength(1));
        expect(runnersNotifier.checkedInputs.single.desiredRunners, 2);
      },
    );

    testWidgets(
      'RemoteServersPage oferece ação primária Runners em agente Windows sem Docker',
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

        expect(find.text('Runners'), findsOneWidget);
        expect(find.text('Docker'), findsNothing);
      },
    );

    testWidgets(
      'EditRunnerPoolBody e validateRunnerLabel unificam erro de rótulo reservado',
      (tester) async {
        tester.view.physicalSize = const Size(900, 1200);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        expect(
          validateRunnerLabel('windows', native: true),
          contains('reservado'),
        );
        expect(validateRunnerLabel('windows', native: false), isNull);
        expect(validateRunnerLabel('self-hosted'), contains('reservado'));
        expect(validateRunnerLabel('netmonitor'), contains('reservado'));

        final pool = RunnerPoolView.fromJson(<String, dynamic>{
          'id': 88,
          'name': 'win-pool',
          'agentId': 20,
          'agentName': 'win-builder-01',
          'agentOnline': true,
          'connectionId': 3,
          'scope': 'repository',
          'repository': 'maxupunk/app-privado',
          'labels': <String>['self-hosted', 'windows', 'netmonitor'],
          'runtime': 'native',
          'scalingMode': 'on_demand',
          'desiredRunners': 1,
          'enabled': true,
          'status': 'healthy',
        });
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
                  padding: const EdgeInsets.all(16),
                  child: EditRunnerPoolBody(pool: pool),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        await tester.enterText(
          find.widgetWithText(TextField, 'Adicionar rótulo'),
          'windows',
        );
        await tester.tap(find.text('Adicionar'));
        await tester.pumpAndSettle();

        expect(
          find.textContaining('O rótulo "windows" é reservado'),
          findsOneWidget,
        );
      },
    );

    testWidgets(
      'RunnerToolsWrap aplica severidade error para git ausente e preserva tooltips de caminho',
      (tester) async {
        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.dark(),
            home: const Scaffold(
              body: Padding(
                padding: EdgeInsets.all(16),
                child: RunnerToolsWrap(
                  tools: <RunnerToolStatus>[
                    RunnerToolStatus(name: 'git', available: false),
                    RunnerToolStatus(name: 'cmake', available: false),
                    RunnerToolStatus(
                      name: 'flutter',
                      available: true,
                      version: '3.29.0',
                      path: r'C:\flutter\bin\flutter.bat',
                    ),
                  ],
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        final chips = tester
            .widgetList<SemanticChip>(find.byType(SemanticChip))
            .toList();
        expect(chips, hasLength(3));
        expect(chips[0].label, 'Git · ausente');
        expect(chips[0].tone, SemanticTone.error);
        expect(chips[1].label, 'CMake · ausente');
        expect(chips[1].tone, SemanticTone.warning);
        expect(chips[2].label, 'Flutter 3.29.0');
        expect(chips[2].tone, SemanticTone.success);

        final tooltips = tester
            .widgetList<Tooltip>(find.byType(Tooltip))
            .map((t) => t.message)
            .toList();
        expect(tooltips[0], contains('obrigatório para o runner'));
        expect(tooltips[2], contains(r'C:\flutter\bin\flutter.bat'));
      },
    );

    testWidgets(
      'Wizard usa 4 vCPUs e 8g no Windows nativo, respeita teto do host, alterna para 2/4g no Linux e preserva edição manual',
      (tester) async {
        tester.view.physicalSize = const Size(960, 1400);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final runnersNotifier = _FakeCiRunnersNotifier(
          initialHosts: const <RunnerHostView>[
            RunnerHostView(
              agentId: 22,
              agentName: 'win-capped-02',
              agentOnline: true,
              maxRunners: 2,
              cpus: 2.5,
              memory: '6g',
              os: 'windows',
              supportsDocker: false,
              supportsNative: true,
            ),
            RunnerHostView(
              agentId: 23,
              agentName: 'win-large-03',
              agentOnline: true,
              maxRunners: 2,
              cpus: 8.0,
              memory: '16g',
              os: 'windows',
              supportsDocker: false,
              supportsNative: true,
            ),
            RunnerHostView(
              agentId: 10,
              agentName: 'linux-builder-01',
              agentOnline: true,
              maxRunners: 4,
              cpus: 8.0,
              memory: '16g',
              os: 'linux',
              supportsDocker: true,
              supportsNative: false,
            ),
          ],
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              agentsProvider.overrideWith(
                () => _FakeAgentsNotifier(<AgentView>[
                  _windowsAgent(id: 20, name: 'win-builder-01'),
                  _windowsAgent(id: 22, name: 'win-capped-02'),
                  _windowsAgent(id: 23, name: 'win-large-03'),
                  _linuxAgent(id: 10, name: 'linux-builder-01'),
                ]),
              ),
              deploysProvider.overrideWith(
                () => _FakeDeploysNotifier(
                  connections: <DeployGithubConnectionView>[_ghConn()],
                  repositories: const <DeployRepositoryView>[
                    DeployRepositoryView(
                      fullName: 'maxupunk/app-privado',
                      isPrivate: true,
                      defaultBranch: 'main',
                    ),
                  ],
                ),
              ),
              ciRunnersProvider.overrideWith(() => runnersNotifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: RunnerPoolWizardBody(
                    presetConnectionId: 3,
                    presetRepository: 'maxupunk/app-privado',
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        Future<void> tapText(String label) async {
          final finder = find.text(label);
          await tester.ensureVisible(finder);
          await tester.tap(finder);
          await tester.pumpAndSettle();
        }

        final cpuField = find.widgetWithText(
          TextFormField,
          'Limite de CPU (vCPUs)',
        );
        final memField = find.widgetWithText(
          TextFormField,
          'Limite de memória',
        );

        String? cpuValue() =>
            tester.widget<TextFormField>(cpuField).controller?.text;
        String? memValue() =>
            tester.widget<TextFormField>(memField).controller?.text;

        // 1a. Windows nativo sem teto configurado -> 4 vCPUs e 8g
        await tapText('Continuar');
        await tapText('Continuar');
        expect(cpuValue(), '4');
        expect(memValue(), '8g');

        // 1b. Windows nativo com teto menor no host (2,5 vCPU / 6g) -> respeita o teto
        await tapText('Voltar');
        await tapText('Voltar');
        await tapText('win-capped-02');
        await tapText('Continuar');
        await tapText('Continuar');
        expect(cpuValue(), '2,5');
        expect(memValue(), '6g');

        // 1c. Windows nativo com teto maior no host (8 vCPU / 16g) -> sugere 4 vCPUs e 8g
        await tapText('Voltar');
        await tapText('Voltar');
        await tapText('win-large-03');
        await tapText('Continuar');
        await tapText('Continuar');
        expect(cpuValue(), '4');
        expect(memValue(), '8g');

        // 2a. Trocar para Linux Docker sem edição manual -> 2 vCPUs e 4g
        await tapText('Voltar');
        await tapText('Voltar');
        await tapText('linux-builder-01');
        await tapText('Continuar');
        await tapText('Continuar');
        expect(cpuValue(), '2');
        expect(memValue(), '4g');

        // 2b. Trocar de volta para Windows nativo sem edição manual -> volta para 4 vCPUs e 8g
        await tapText('Voltar');
        await tapText('Voltar');
        await tapText('win-builder-01');
        await tapText('Continuar');
        await tapText('Continuar');
        expect(cpuValue(), '4');
        expect(memValue(), '8g');

        // 3. Após edição manual, trocar de servidor respeita os valores editados
        await tester.enterText(cpuField, '6');
        await tester.enterText(memField, '12g');
        await tester.pumpAndSettle();

        await tapText('Voltar');
        await tapText('Voltar');
        await tapText('linux-builder-01');
        await tapText('Continuar');
        await tapText('Continuar');
        expect(cpuValue(), '6');
        expect(memValue(), '12g');

        await tapText('Continuar');
        expect(runnersNotifier.checkedInputs, hasLength(1));
        expect(runnersNotifier.checkedInputs.single.cpus, 6.0);
        expect(runnersNotifier.checkedInputs.single.memory, '12g');
      },
    );
  });
}
