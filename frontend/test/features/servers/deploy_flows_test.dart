import 'dart:async';

import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/pages/deploys_page.dart';
import 'package:netmonitor_app/features/servers/providers/databases_provider.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy_dialogs.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy_env_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy_run_dialog.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

const DeployAgentView _agent = DeployAgentView(
  id: 1,
  name: 'central',
  connected: true,
  allowsDeploy: true,
  allowsBuild: true,
);

const DeployGithubConnectionView _connection = DeployGithubConnectionView(
  id: 5,
  account: 'acme',
  appSlug: 'netmonitor',
  installed: true,
  canWrite: true,
  installUrl: '',
  settingsUrl: '',
  createdAt: '2026-12-01T12:00:00Z',
);

Map<String, dynamic> _runJson(int id, String status, {int applicationId = 1}) =>
    <String, dynamic>{
      'id': id,
      'applicationId': applicationId,
      'applicationName': 'Loja',
      'targetId': 7,
      'targetName': 'Produção',
      'commitSha': 'a' * 40,
      'shortSha': 'aaaaaa$id',
      'status': status,
      'createdAt': '2026-12-20T12:00:00Z',
    };

Map<String, dynamic> _overviewJson({
  List<Map<String, dynamic>> runs = const <Map<String, dynamic>>[],
  bool enabled = true,
}) => <String, dynamic>{
  'applications': <Map<String, dynamic>>[
    <String, dynamic>{
      'id': 1,
      'name': 'Loja',
      'slug': 'loja',
      'repository': 'acme/loja',
      'credentialId': 9,
      'githubConnectionId': 5,
      'composeFiles': <String>['docker-compose.yml'],
      'imageTagVariable': 'IMAGE_TAG',
      'images': <Map<String, dynamic>>[
        <String, dynamic>{
          'name': 'loja-api',
          'context': '.',
          'dockerfile': 'Dockerfile',
          'reference': 'ghcr.io/acme/loja-api',
        },
      ],
      'rollout': 'sequential',
      'builder': 'netmonitor',
      'testTarget': 'test',
      'buildArgs': <Map<String, dynamic>>[
        <String, dynamic>{'name': 'NODE_ENV', 'value': 'production'},
      ],
      'targets': <Map<String, dynamic>>[
        <String, dynamic>{
          'id': 7,
          'applicationId': 1,
          'name': 'Produção',
          'agent': <String, dynamic>{
            'id': 1,
            'name': 'central',
            'connected': true,
            'allowsDeploy': true,
            'allowsBuild': true,
          },
          'project': 'loja',
          'reference': 'main',
          'backupConnectionId': 4,
          'backupConnectionName': 'loja-postgres',
          'waitTimeoutSecs': 420,
          'autoRollback': false,
          'keepImages': 9,
          'enabled': enabled,
          'position': 2,
          'vulnerabilityPolicy': 'block_high',
          'requireProvenance': true,
        },
      ],
    },
  ],
  'recentRuns': runs,
  'githubConnections': <Map<String, dynamic>>[],
};

/// API com respostas por caminho; um `Completer` segura a resposta.
class _FakeApi extends ApiClient {
  _FakeApi()
    : super(
        baseUrlProvider: () => 'http://127.0.0.1:1/api',
        tokenProvider: () => null,
        onUnauthorized: () {},
      );

  final Map<String, Object> responses = <String, Object>{};

  @override
  Future<T> get<T>(
    String path, {
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    CancelToken? cancelToken,
  }) async {
    final response = responses[path];
    if (response == null) throw StateError('sem resposta para $path');
    if (response is Completer<Object>) return await response.future as T;
    return response as T;
  }
}

class _Auth extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 't',
    initialized: true,
    user: AuthUser(id: 1, email: 'a@b.c', role: UserRole.admin),
  );
}

class _Databases extends DatabasesNotifier {
  @override
  DatabasesState build() => const DatabasesState(loaded: true);

  @override
  Future<bool> fetchConnections() async => true;
}

typedef _Compose =
    Future<DeployComposeDiscovery> Function(
      String repository,
      String? reference,
    );

DeployComposeDiscovery _discovery(String image) => DeployComposeDiscovery(
  files: <String>['$image.yml'],
  suggestedFiles: <String>['$image.yml'],
  services: const <String>['api'],
  images: <DeployBuildImage>[
    DeployBuildImage(
      name: image,
      context: '.',
      dockerfile: 'Dockerfile',
      image: 'ghcr.io/acme/$image',
    ),
  ],
  imageTagVariable: 'IMAGE_TAG',
  notes: const <String>[],
);

class _Deploys extends DeploysNotifier {
  _Deploys({bool enabled = true})
    : _initial = DeploysState(
        overview: DeployOverview.fromJson(_overviewJson(enabled: enabled)),
        agents: const <DeployAgentView>[_agent],
      );

  _Deploys.withState(this._initial);

  final DeploysState _initial;
  final List<(int?, DeployTargetInput)> targets = <(int?, DeployTargetInput)>[];
  final List<(int?, DeployApplicationInput)> applications =
      <(int?, DeployApplicationInput)>[];
  final List<DeploySetupInput> setups = <DeploySetupInput>[];

  bool failing = false;
  String consoleStatus = 'succeeded';
  int buildFetches = 0;
  DeployReadinessView readiness = const DeployReadinessView(
    ready: true,
    checks: <DeployReadinessCheck>[],
  );
  DeployGithubStatusView github = const DeployGithubStatusView(
    workflow: 'missing',
  );
  List<DeployRunView> history = const <DeployRunView>[];
  _Compose compose = (_, _) async => _discovery('loja-api');

  T _orFail<T>(T value) => failing ? throw StateError('fora do ar') : value;

  @override
  DeploysState build() => _initial;

  @override
  Future<bool> fetchOverview() async => true;

  @override
  Future<void> fetchRecentBuilds() async => buildFetches++;

  @override
  Future<void> fetchAgents() async {}

  @override
  Future<Map<String, dynamic>> saveTarget(
    int applicationId,
    int? targetId,
    DeployTargetInput input,
  ) async {
    targets.add((targetId, input));
    return const <String, dynamic>{};
  }

  @override
  Future<Map<String, dynamic>> saveApplication(
    int? id,
    DeployApplicationInput input,
  ) async {
    applications.add((id, input));
    return const <String, dynamic>{};
  }

  @override
  Future<Map<String, dynamic>> setup(DeploySetupInput input) async {
    setups.add(input);
    return const <String, dynamic>{};
  }

  @override
  Future<DeployReadinessView> readinessFor(int probeId, String project) async =>
      readiness;

  @override
  Future<DeployReadinessView> targetReadiness(int targetId) async => readiness;

  @override
  Future<DeployRunView> approveRun(int runId, {required String when}) async =>
      throw const ApiException(message: 'O agente saiu do ar', statusCode: 409);

  @override
  Future<List<DeployRepositoryView>> githubRepositories({
    int? connectionId,
    int? credentialId,
  }) async => const <DeployRepositoryView>[
    DeployRepositoryView(
      fullName: 'acme/um',
      isPrivate: true,
      defaultBranch: 'main',
    ),
    DeployRepositoryView(
      fullName: 'acme/dois',
      isPrivate: true,
      defaultBranch: 'main',
    ),
  ];

  @override
  Future<DeployReferencesView> githubReferences({
    required String repository,
    int? connectionId,
    int? credentialId,
  }) async => const DeployReferencesView(
    defaultBranch: 'main',
    branches: <String>['main', 'staging'],
    tags: <String>[],
  );

  @override
  Future<DeployComposeDiscovery> githubCompose({
    required String repository,
    String? reference,
    int? connectionId,
    int? credentialId,
  }) => compose(repository, reference);

  @override
  Future<DeployEnvContentView> envCurrent(int targetId) async =>
      _orFail(const DeployEnvContentView(id: 1, content: 'CHAVE=valor\n'));

  @override
  Future<List<DeployEnvVersionView>> envVersions(int targetId) async =>
      const <DeployEnvVersionView>[];

  @override
  Future<void> openRunConsole(int runId) async {
    _orFail(null);
    applyRunPayload(_runJson(runId, consoleStatus));
  }

  @override
  Future<DeployChangesView> runChanges(int runId) async =>
      const DeployChangesView(commits: <DeployCommitView>[]);

  @override
  Future<List<DeployBackupView>> runBackups(int runId) async =>
      const <DeployBackupView>[];

  @override
  Future<List<DeployRunView>> targetHistory(int targetId) async =>
      _orFail(history);

  @override
  Future<DeployWorkflowView> workflow(int applicationId, String url) async =>
      const DeployWorkflowView(
        path: '.github/workflows/deploy.yml',
        yaml: 'on: push',
        urlVariable: '',
        hookPath: '',
        audience: '',
      );

  @override
  Future<DeployGithubStatusView> githubStatus(
    int applicationId,
    String url,
  ) async => github;

  @override
  Future<List<DeployBuildSecretView>> buildSecrets(
    int applicationId,
  ) async => const <DeployBuildSecretView>[
    DeployBuildSecretView(name: 'NPM_TOKEN', updatedAt: '2026-12-20T12:00:00Z'),
  ];

  @override
  Future<void> removeBuildSecret(int applicationId, String name) async =>
      throw StateError('fora do ar');
}

const Size _phone = Size(360, 900);

Future<void> _pump(
  WidgetTester tester,
  _Deploys deploys,
  Widget child, {
  Size size = const Size(1000, 1600),
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(
    ProviderScope(
      overrides: <Override>[
        authProvider.overrideWith(_Auth.new),
        deploysProvider.overrideWith(() => deploys),
        databasesProvider.overrideWith(_Databases.new),
      ],
      child: MaterialApp(
        theme: AppTheme.light(),
        home: Scaffold(body: child),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

Future<void> _open(
  WidgetTester tester,
  _Deploys deploys,
  void Function(BuildContext context) show, {
  Size size = const Size(1000, 1600),
}) async {
  await _pump(
    tester,
    deploys,
    Builder(
      builder: (context) => TextButton(
        onPressed: () => show(context),
        child: const Text('abrir'),
      ),
    ),
    size: size,
  );
  await tester.tap(find.text('abrir'));
  await tester.pumpAndSettle();
}

Future<void> _tap(WidgetTester tester, Finder finder) async {
  await tester.ensureVisible(finder);
  await tester.pumpAndSettle();
  await tester.tap(finder);
  await tester.pumpAndSettle();
}

Finder _field(String label) => find.widgetWithText(TextField, label);

DeployApplicationView _application() =>
    DeployOverview.fromJson(_overviewJson()).applications.single;

DeployTargetView _target({bool enabled = true}) => DeployOverview.fromJson(
  _overviewJson(enabled: enabled),
).applications.single.targets.single;

void main() {
  group('visão geral recarregada e eventos SSE', () {
    late _FakeApi api;
    late ProviderContainer container;
    late DeploysNotifier notifier;

    setUp(() {
      api = _FakeApi();
      container = ProviderContainer(
        overrides: <Override>[apiClientProvider.overrideWithValue(api)],
      );
      addTearDown(container.dispose);
      notifier = container.read(deploysProvider.notifier);
    });

    String? statusOf(int id) =>
        container.read(deploysProvider).runById(id)?.status;

    test('corrige o deploy cujo fim se perdeu numa queda do SSE', () async {
      notifier.applyRunPayload(_runJson(20, 'awaiting_approval'));
      api.responses['/deploys'] = _overviewJson(
        runs: <Map<String, dynamic>>[_runJson(20, 'succeeded')],
      );

      await notifier.fetchOverview();

      expect(statusOf(20), 'succeeded');
      expect(container.read(deploysProvider).awaitingApproval, isEmpty);
    });

    test('a resposta atrasada não apaga o evento mais novo', () async {
      final late = Completer<Object>();
      api.responses['/deploys'] = late;
      notifier.applyRunPayload(_runJson(20, 'queued'));
      final pending = notifier.fetchOverview();
      notifier.applyRunPayload(_runJson(20, 'running'));
      notifier.applyRunPayload(_runJson(21, 'awaiting_approval'));
      late.complete(
        _overviewJson(runs: <Map<String, dynamic>>[_runJson(20, 'queued')]),
      );
      await pending;

      expect(statusOf(20), 'running');
      expect(statusOf(21), 'awaiting_approval');
      expect(
        container.read(deploysProvider).targetById(7)?.pending?.id,
        21,
        reason: 'o alvo também recebe o evento que a resposta não tinha',
      );
    });

    test('um deploy terminado não volta a ficar em curso', () async {
      notifier.applyRunPayload(_runJson(20, 'succeeded'));
      api.responses['/deploys'] = _overviewJson(
        runs: <Map<String, dynamic>>[_runJson(20, 'running')],
      );
      await notifier.fetchOverview();
      expect(statusOf(20), 'succeeded');
    });

    test('some com o deploy de uma aplicação removida', () async {
      notifier.applyRunPayload(
        _runJson(30, 'awaiting_approval', applicationId: 2),
      );
      api.responses['/deploys'] = _overviewJson();
      await notifier.fetchOverview();
      expect(statusOf(30), isNull);
    });

    test('a recarga antiga não sobrescreve a mais nova', () async {
      final first = Completer<Object>();
      api.responses['/deploys'] = first;
      final old = notifier.fetchOverview();
      api.responses['/deploys'] = _overviewJson(enabled: false);
      await notifier.fetchOverview();
      first.complete(_overviewJson());
      await old;
      expect(container.read(deploysProvider).targetById(7)?.enabled, isFalse);
    });

    test('o console não perde linha repetida nem a mais nova', () async {
      final log = Completer<Object>();
      api.responses['/deploys/runs/20/log'] = log;
      api.responses['/deploys/runs/20'] = _runJson(20, 'running');
      final opening = notifier.openRunConsole(20);
      notifier.applyRunLinesPayload(<String, dynamic>{
        'runId': 20,
        'lines': <String>['espera', 'espera', 'subiu'],
      });
      log.complete(<String, dynamic>{'log': 'clone\nespera\n'});
      await opening;
      expect(container.read(deploysProvider).runConsoles[20], <String>[
        'clone',
        'espera',
        'espera',
        'subiu',
      ]);

      api.responses['/deploys/builds/3/log'] = <String, dynamic>{
        'log': 'a\nb\nc\n',
      };
      final building = notifier.openBuildConsole(3);
      notifier.applyBuildLinesPayload(<String, dynamic>{
        'buildId': 3,
        'lines': <String>['d'],
      });
      await building;
      expect(container.read(deploysProvider).buildConsoles[3], <String>[
        'a',
        'b',
        'c',
        'd',
      ]);
    });

    test('console fechado enquanto carrega não volta', () async {
      final log = Completer<Object>();
      api.responses['/deploys/runs/20/log'] = log;
      api.responses['/deploys/runs/20'] = _runJson(20, 'running');
      final opening = notifier.openRunConsole(20);
      notifier.closeRunConsole(20);
      log.complete(<String, dynamic>{'log': 'a'});
      await opening;
      expect(container.read(deploysProvider).runConsoles, isEmpty);
    });

    test('falha ao listar servidores e compilações fica visível', () async {
      await notifier.fetchAgents();
      await notifier.fetchRecentBuilds();
      final state = container.read(deploysProvider);
      expect(state.agentsError, isNotNull);
      expect(state.buildsError, isNotNull);
    });
  });

  group('editar alvo e aplicação', () {
    testWidgets('o alvo muda só o que foi editado e cabe em 360 px', (
      tester,
    ) async {
      final deploys = _Deploys(enabled: false);
      await _open(
        tester,
        deploys,
        (context) => showDeployTargetEditDialog(
          context,
          application: _application(),
          target: _target(enabled: false),
        ),
        size: _phone,
      );
      expect(find.text('loja-postgres'), findsOneWidget);

      await _tap(tester, find.text('Alvo ativo'));
      await tester.ensureVisible(_field('Branch ou tag'));
      await tester.enterText(_field('Branch ou tag'), 'release');
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      await _tap(tester, find.text('Salvar alterações'));

      final (id, input) = deploys.targets.single;
      expect(id, 7);
      expect(input.toJson(), <String, dynamic>{
        'name': 'Produção',
        'probeId': 1,
        'project': 'loja',
        'reference': 'release',
        'requiresApproval': false,
        'windowStart': null,
        'windowEnd': null,
        'backupConnectionId': 4,
        'waitTimeoutSecs': 420,
        'autoRollback': false,
        'keepImages': 9,
        'enabled': true,
        'position': 2,
        'vulnerabilityPolicy': 'block_high',
        'requireProvenance': true,
      });
      expect(find.text('Salvar alterações'), findsNothing);
    });

    testWidgets('a aplicação preserva o que a tela não edita', (tester) async {
      final deploys = _Deploys();
      await _open(
        tester,
        deploys,
        (context) => showDeployApplicationEditDialog(
          context,
          application: _application(),
        ),
        size: _phone,
      );
      await tester.enterText(_field('Nome da aplicação'), 'Loja nova');
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      await _tap(tester, find.text('Salvar alterações'));

      final json = deploys.applications.single.$2.toJson();
      expect(json['name'], 'Loja nova');
      expect(json['slug'], 'loja');
      expect(json['credentialId'], 9);
      expect(json['githubConnectionId'], 5);
      expect(json['testTarget'], 'test');
      expect(json['buildArgs'], hasLength(1));
      expect(json['images'], hasLength(1));
    });

    testWidgets('outro repositório pede a detecção antes de salvar', (
      tester,
    ) async {
      final deploys = _Deploys()..compose = (_, _) async => _discovery('nova');
      await _open(
        tester,
        deploys,
        (context) => showDeployApplicationEditDialog(
          context,
          application: _application(),
        ),
      );
      await tester.enterText(_field('Repositório (dono/repo)'), 'acme/nova');
      await tester.pumpAndSettle();
      await _tap(tester, find.text('Salvar alterações'));
      expect(deploys.applications, isEmpty);
      expect(find.textContaining('antes de salvar'), findsOneWidget);

      await _tap(tester, find.text('Detectar imagens'));
      await _tap(tester, find.text('Salvar alterações'));
      final input = deploys.applications.single.$2;
      expect(input.repository, 'acme/nova');
      expect(input.images.single.name, 'nova');
    });

    testWidgets('alvo desativado oferece Reativar na página em 360 px', (
      tester,
    ) async {
      final deploys = _Deploys(enabled: false);
      await _pump(tester, deploys, const DeploysPage(), size: _phone);
      expect(tester.takeException(), isNull);
      expect(find.text('Publicar'), findsNothing);

      await _tap(tester, find.text('Reativar'));
      final (id, input) = deploys.targets.single;
      expect(id, 7);
      expect(input.enabled, isTrue);
      expect(input.waitTimeoutSecs, 420);
      expect(find.byTooltip('Editar alvo'), findsOneWidget);
    });

    testWidgets('Atualizar recarrega também as compilações', (tester) async {
      final deploys = _Deploys();
      await _pump(tester, deploys, const DeploysPage());
      final before = deploys.buildFetches;
      await _tap(tester, find.text('Atualizar'));
      expect(deploys.buildFetches, before + 1);
    });
  });

  group('assistente', () {
    _Deploys wizardDeploys() => _Deploys.withState(
      DeploysState(
        overview: DeployOverview.fromJson(
          const <String, dynamic>{},
        ).withGithub(),
        agents: const <DeployAgentView>[_agent],
      ),
    );

    testWidgets('mantém o compose digitado quando a branch muda', (
      tester,
    ) async {
      final deploys = wizardDeploys();
      await _open(tester, deploys, showDeploySetupDialog);
      await _tap(tester, find.text('acme/um'));
      final compose = _field('Arquivos Compose (separados por vírgula)');
      await tester.enterText(compose, 'compose.prod.yml');
      await _tap(tester, find.text('Próximo'));
      await _tap(tester, find.text('staging'));
      await _tap(tester, find.text('Próximo'));
      await _tap(tester, find.text('Concluir configuração'));

      final input = deploys.setups.single;
      expect(input.application!.composeFiles, <String>['compose.prod.yml']);
      expect(input.target.reference, 'staging');
    });

    testWidgets('alvo de outra aplicação não leva o .env do repositório', (
      tester,
    ) async {
      final deploys =
          _Deploys.withState(
              DeploysState(
                overview: DeployOverview.fromJson(_overviewJson()).withGithub(),
                agents: const <DeployAgentView>[_agent],
              ),
            )
            ..compose = (_, _) async =>
                DeployComposeDiscovery.fromJson(const <String, dynamic>{
                  'envTemplates': <Map<String, dynamic>>[
                    <String, dynamic>{
                      'name': '.env.example',
                      'content': 'SENHA=de-outro\n',
                    },
                  ],
                });
      await _open(tester, deploys, showDeploySetupDialog);
      await _tap(tester, find.text('acme/um'));
      await _tap(tester, find.text('Criar nova aplicação'));
      await _tap(tester, find.text('Loja (acme/loja)').last);
      await _tap(tester, find.text('Próximo'));
      expect(find.widgetWithText(TextField, 'um'), findsNothing);
      await tester.enterText(_field('Projeto Docker Compose'), 'loja-hml');
      await _tap(tester, find.text('Próximo'));
      await _tap(tester, find.text('Concluir configuração'));
      final input = deploys.setups.single;
      expect(input.applicationId, 1);
      expect(input.env, isNull);
      expect(find.textContaining('Deploy configurado'), findsOneWidget);
    });

    testWidgets('"Adicionar alvo" abre já no servidor', (tester) async {
      final deploys = _Deploys();
      await _pump(tester, deploys, const DeploysPage(), size: _phone);
      await _tap(tester, find.byTooltip('Ações da aplicação'));
      await _tap(tester, find.text('Adicionar alvo'));
      expect(_field('Projeto Docker Compose'), findsOneWidget);
      expect(tester.takeException(), isNull);
    });

    testWidgets('a resposta do repositório anterior é descartada', (
      tester,
    ) async {
      final slow = Completer<DeployComposeDiscovery>();
      final deploys = wizardDeploys()
        ..compose = (repository, _) => repository == 'acme/um'
            ? slow.future
            : Future<DeployComposeDiscovery>.value(_discovery('dois'));
      await _open(tester, deploys, showDeploySetupDialog);
      await tester.tap(find.text('acme/um'));
      await tester.pump();
      await tester.tap(find.text('Trocar'));
      await tester.pump();
      await tester.enterText(_field('Repositório (dono/repo)'), 'acme/');
      await tester.pump();
      await _tap(tester, find.text('acme/dois'));
      slow.complete(_discovery('um'));
      await tester.pumpAndSettle();
      expect(find.text('dois.yml'), findsOneWidget);

      await _tap(tester, find.text('Próximo'));
      await _tap(tester, find.text('Próximo'));
      await _tap(tester, find.text('Concluir configuração'));
      final application = deploys.setups.single.application!;
      expect(application.repository, 'acme/dois');
      expect(application.images.single.name, 'dois');
    });

    testWidgets('a conferência diz como resolver, em 360 px', (tester) async {
      final deploys = wizardDeploys()
        ..readiness = DeployReadinessView.fromJson(const <String, dynamic>{
          'ready': false,
          'checks': <Map<String, dynamic>>[
            <String, dynamic>{
              'id': 'builder',
              'label': 'Builder (buildx)',
              'level': 'error',
              'detail': 'O plugin não está instalado',
              'fix': 'Instale docker-buildx-plugin',
            },
          ],
        });
      await _open(tester, deploys, showDeploySetupDialog, size: _phone);
      await _tap(tester, find.text('acme/um'));
      await _tap(tester, find.text('Próximo'));

      expect(find.text('Builder (buildx)'), findsOneWidget);
      expect(find.text('O plugin não está instalado'), findsOneWidget);
      expect(
        find.text('Como resolver: Instale docker-buildx-plugin'),
        findsOneWidget,
      );
      expect(tester.takeException(), isNull);
    });
  });

  group('erros que deixam tentar de novo', () {
    testWidgets('sem a visão geral não diz que não há aplicação', (
      tester,
    ) async {
      final deploys = _Deploys.withState(
        const DeploysState(error: 'A central não respondeu.'),
      );
      await _pump(tester, deploys, const DeploysPage());
      expect(find.text('A central não respondeu.'), findsOneWidget);
      expect(find.text('Tentar novamente'), findsOneWidget);
      expect(find.text('Nenhuma aplicação automatizada'), findsNothing);
    });

    testWidgets('a recusa da ação aparece por cima do diálogo', (tester) async {
      final deploys = _Deploys.withState(
        DeploysState(
          overview: DeployOverview.fromJson(
            _overviewJson(
              runs: <Map<String, dynamic>>[_runJson(20, 'awaiting_approval')],
            ),
          ),
        ),
      )..consoleStatus = 'awaiting_approval';
      await _open(
        tester,
        deploys,
        (context) => showDeployRunDialog(context, runId: 20, canAdmin: true),
      );
      await _tap(tester, find.text('Publicar agora'));
      expect(find.byType(SnackBar), findsNothing);
      expect(find.textContaining('O agente saiu do ar'), findsOneWidget);
      await _tap(tester, find.text('Entendi'));
      expect(find.text('Publicar agora'), findsOneWidget);
    });

    testWidgets('o .env não abre para edição sem ter carregado', (
      tester,
    ) async {
      final deploys = _Deploys()..failing = true;
      await _open(
        tester,
        deploys,
        (context) =>
            showDeployEnvDialog(context, target: _target(), canAdmin: true),
      );
      expect(find.text('Nova variável'), findsNothing);
      expect(find.text('Revisar mudanças'), findsNothing);

      deploys.failing = false;
      await _tap(tester, find.text('Tentar novamente'));
      expect(find.text('CHAVE'), findsOneWidget);
      expect(find.text('Revisar mudanças'), findsOneWidget);
    });

    testWidgets('o deploy que não carrega mostra o erro e se recupera', (
      tester,
    ) async {
      final deploys = _Deploys()..failing = true;
      await _open(
        tester,
        deploys,
        (context) => showDeployRunDialog(context, runId: 999, canAdmin: true),
      );
      expect(find.text('Tentar novamente'), findsOneWidget);

      deploys.failing = false;
      await _tap(tester, find.text('Tentar novamente'));
      expect(find.text('Loja -> Produção'), findsOneWidget);
      expect(find.textContaining('Terminou sem registrar'), findsOneWidget);
    });

    testWidgets('o histórico se recupera e acompanha o SSE', (tester) async {
      final deploys = _Deploys()
        ..failing = true
        ..history = <DeployRunView>[
          DeployRunView.fromJson(_runJson(40, 'running')),
        ];
      await _open(
        tester,
        deploys,
        (context) =>
            showDeployHistoryDialog(context, target: _target(), canAdmin: true),
      );
      deploys.failing = false;
      await _tap(tester, find.text('Tentar novamente'));
      expect(find.text('Publicando'), findsOneWidget);

      deploys
        ..applyRunPayload(_runJson(40, 'failed'))
        ..applyRunPayload(_runJson(41, 'queued'));
      await tester.pumpAndSettle();
      expect(find.text('Publicando'), findsNothing);
      expect(find.text('Falhou'), findsOneWidget);
      expect(find.textContaining('#41'), findsOneWidget);
    });

    testWidgets('a falha ao remover o segredo aparece', (tester) async {
      await _open(
        tester,
        _Deploys(),
        (context) =>
            showDeployBuildSecretsDialog(context, application: _application()),
      );
      await _tap(tester, find.byTooltip('Remover segredo'));
      await _tap(tester, find.text('Remover'));
      expect(tester.takeException(), isNull);
      expect(find.text('NPM_TOKEN'), findsWidgets);
      expect(
        tester
            .widget<IconButton>(
              find.ancestor(
                of: find.byIcon(Icons.delete_outline),
                matching: find.byType(IconButton),
              ),
            )
            .onPressed,
        isNotNull,
      );
    });
  });

  testWidgets('com PR aberto o workflow leva ao PR, não abre outro', (
    tester,
  ) async {
    final deploys = _Deploys()
      ..github = const DeployGithubStatusView(
        workflow: 'missing',
        canWrite: true,
        pullRequestNumber: 12,
        pullRequestUrl: 'https://github.com/acme/loja/pull/12',
      );
    await _open(
      tester,
      deploys,
      (context) =>
          showDeployWorkflowDialog(context, application: _application()),
      size: _phone,
    );
    expect(
      find.text('O workflow ainda não está no repositório.'),
      findsOneWidget,
    );
    expect(find.text('Ver PR #12'), findsOneWidget);
    expect(find.text('Abrir PR com workflow'), findsNothing);
    expect(tester.takeException(), isNull);
  });
}

extension on DeployOverview {
  DeployOverview withGithub() => DeployOverview(
    applications: applications,
    recentRuns: recentRuns,
    counts: counts,
    credentials: credentials,
    githubConnections: const <DeployGithubConnectionView>[_connection],
    hookPath: hookPath,
    oidcAudience: oidcAudience,
    guide: guide,
  );
}
