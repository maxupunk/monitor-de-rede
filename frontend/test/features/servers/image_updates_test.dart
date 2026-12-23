import 'package:dio/dio.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/areas/area_registry.dart';
import 'package:netmonitor_app/areas/composition_registries.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/models/docker_models.dart';
import 'package:netmonitor_app/features/servers/models/image_update_models.dart';
import 'package:netmonitor_app/features/servers/pages/docker_updates_page.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/features/servers/providers/image_updates_provider.dart';
import 'package:netmonitor_app/features/servers/utils/image_update_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/image_updates/image_update_batch_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/image_updates/image_update_policy_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/image_updates/image_update_row.dart';
import 'package:netmonitor_app/features/servers/widgets/image_updates/image_update_settings_card.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

Map<String, dynamic> _hostUpdatesJson({
  String hostKey = 'agent-12',
  String hostName = 'srv-01',
  bool canUpdate = true,
  bool online = true,
  int updateAvailable = 2,
}) {
  return <String, dynamic>{
    'hostKey': hostKey,
    'hostName': hostName,
    'online': online,
    'canUpdate': canUpdate,
    'checkedAt': '2026-12-05T21:00:00Z',
    'nextCheckAt': '2026-12-06T03:00:00Z',
    'checking': false,
    'counts': <String, dynamic>{
      'updateAvailable': updateAvailable,
      'upToDate': 1,
      'attention': 0,
    },
    'containers': <Map<String, dynamic>>[
      <String, dynamic>{
        'name': 'web',
        'containerId': 'abc123456789',
        'project': 'portal',
        'service': 'web',
        'image': 'nginx:alpine',
        'registry': 'docker.io',
        'status': 'update_available',
        'localDigest': 'sha256:111111111111aaaa',
        'remoteDigest': 'sha256:222222222222bbbb',
        'remoteChangedAt': '2026-12-05T20:00:00Z',
        'error': null,
        'mode': 'notify',
        'modeSource': 'host',
        // Espelha `actionability` do backend.
        'actionable': online && canUpdate,
        'blockedReason': !online
            ? 'Servidor offline'
            : canUpdate
            ? null
            : 'O agente não tem a permissão update em AGENT_ALLOW',
        'previousImageId': 'sha256:0000000000000000',
      },
      <String, dynamic>{
        'name': 'worker',
        'containerId': 'def123456789',
        'project': 'portal',
        'service': 'worker',
        'image': 'ghcr.io/acme/worker:latest',
        'registry': 'ghcr.io',
        'status': 'protected',
        'localDigest': 'sha256:333333333333cccc',
        'remoteDigest': 'sha256:444444444444dddd',
        'remoteChangedAt': null,
        'error': null,
        'mode': 'notify',
        'modeSource': 'default',
        'actionable': false,
        'blockedReason': 'Container protegido (com.netmonitor.protected=true).',
        'previousImageId': null,
      },
      <String, dynamic>{
        'name': 'standalone-redis',
        'containerId': 'ghi123456789',
        'project': null,
        'service': null,
        'image': 'redis:7-alpine',
        'registry': 'docker.io',
        'status': 'up_to_date',
        'localDigest': 'sha256:555555555555eeee',
        'remoteDigest': 'sha256:555555555555eeee',
        'remoteChangedAt': null,
        'error': null,
        'mode': 'notify',
        'modeSource': 'default',
        'actionable': false,
        'blockedReason': null,
        'previousImageId': null,
      },
    ],
    'activeRuns': <Map<String, dynamic>>[
      <String, dynamic>{
        'id': 7,
        'hostKey': hostKey,
        'containerName': 'web',
        'project': 'portal',
        'image': 'nginx:alpine',
        'trigger': 'ci',
        'status': 'running',
        'batchId': 'batch-1',
        'position': 0,
        'fromDigest': 'sha256:111111111111aaaa',
        'toDigest': 'sha256:222222222222bbbb',
        'operationId': 'op-7',
        'requestedBy': 'github:acme/portal',
        'githubRepository': 'acme/portal',
        'commitSha': 'abcdef1234567890',
        'notBefore': null,
        'error': null,
        'startedAt': '2026-12-05T21:05:00Z',
        'finishedAt': null,
        'createdAt': '2026-12-05T21:05:00Z',
      },
    ],
  };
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
  @override
  AuthState build() => const AuthState(
    token: 'jwt',
    initialized: true,
    user: AuthUser(
      id: 1,
      email: 'admin@netmonitor.local',
      role: UserRole.admin,
    ),
  );
}

class _FakeDockerNotifier extends DockerNotifier {
  _FakeDockerNotifier({required this.policy, this.online = true});

  final List<String> policy;
  final bool online;

  @override
  DockerState build() => DockerState(
    hosts: <DockerHostView>[
      DockerHostView(
        key: 'agent-12',
        name: 'srv-01',
        kind: 'agent',
        online: online,
        agentId: 12,
        policy: policy,
        dockerAvailable: true,
        composeAvailable: true,
      ),
    ],
    hostsLoaded: true,
    selectedHostKey: 'agent-12',
  );
}

class _FakeDeploysNotifier extends DeploysNotifier {
  _FakeDeploysNotifier();

  @override
  DeploysState build() => const DeploysState(
    overview: DeployOverview(
      applications: <DeployApplicationView>[],
      recentRuns: <DeployRunView>[],
      counts: DeployCounts(
        applications: 0,
        targets: 0,
        succeeded24h: 0,
        failed24h: 0,
      ),
      credentials: <DeployCredentialView>[],
      githubConnections: <DeployGithubConnectionView>[],
      hookPath: '/api/deploy-hooks/github',
      oidcAudience: 'netmonitor-deploy',
      guide: DeployGuideView(complete: true, steps: <DeployGuideStep>[]),
    ),
  );

  @override
  Future<bool> fetchOverview() async => true;
}

class _FakeImageUpdatesNotifier extends ImageUpdatesNotifier {
  _FakeImageUpdatesNotifier(this._initial, {this.snippet = ''});

  final ImageUpdatesState _initial;
  final String snippet;

  @override
  ImageUpdatesState build() => _initial;

  @override
  Future<void> fetchInitial() async {}

  @override
  Future<void> fetchInitialIfNeeded() async {}

  @override
  Future<List<ImageUpdatePolicyView>> fetchPolicies() async => state.policies;

  @override
  Future<String> fetchWorkflowSnippet(String image) async => snippet;
}

void main() {
  group('ADR 030 — Registro de área e SSE sem polling (§9)', () {
    test('registra rota /docker/updates e card Configurações › Servidores', () {
      expect(resolveRouteMeta('/docker/updates')?.area, ProductArea.servers);

      final tabs = SettingsSectionRegistry.visibleTabs(const <ProductArea>{
        ProductArea.core,
        ProductArea.servers,
      });
      final servidoresTab = tabs.where((t) => t.tab.value == 'servidores');
      expect(servidoresTab, hasLength(1));
      expect(servidoresTab.first.cards, isNotEmpty);
    });

    test(
      'aplica snapshot e remoção via SSE docker:updates sem chamar a API (AGENTS.md §9)',
      () {
        final fakeApi = _CountingNoHttpApiClient();
        final container = ProviderContainer(
          overrides: <Override>[apiClientProvider.overrideWithValue(fakeApi)],
        );
        addTearDown(container.dispose);

        container.read(areaRealtimeCoordinatorProvider);
        final sse = container.read(sseServiceProvider.notifier);

        // Snapshot SSE do host agent-12
        sse.dispatchForTest(
          SseEvent(
            type: 'docker:updates',
            timestamp: '2026-12-05T21:05:00Z',
            data: _hostUpdatesJson(hostKey: 'agent-12', updateAvailable: 2),
          ),
        );

        final host = container.read(imageUpdatesProvider).hostFor('agent-12');
        expect(host, isNotNull);
        expect(host!.counts.updateAvailable, 2);
        expect(host.containers, hasLength(3));
        expect(host.activeRuns, hasLength(1));
        expect(fakeApi.calls, 0);

        // Remoção via SSE `{hostKey, deleted: true}`
        sse.dispatchForTest(
          const SseEvent(
            type: 'docker:updates',
            timestamp: '2026-12-05T21:06:00Z',
            data: <String, dynamic>{'hostKey': 'agent-12', 'deleted': true},
          ),
        );
        expect(
          container.read(imageUpdatesProvider).hostFor('agent-12'),
          isNull,
        );
        expect(fakeApi.calls, 0);
      },
    );
  });

  group('image_update_presentation', () {
    test('mapeia status, runs, gatilho, digests, grupos e prévia de lote', () {
      expect(
        imageUpdateStatusMeta('update_available').tone,
        SemanticTone.warning,
      );
      expect(imageUpdateStatusMeta('up_to_date').tone, SemanticTone.success);
      expect(imageUpdateStatusMeta('unauthorized').tone, SemanticTone.error);
      expect(imageUpdateStatusMeta('unreachable').tone, SemanticTone.error);
      expect(imageUpdateStatusMeta('protected').tone, SemanticTone.info);
      expect(
        imageUpdateStatusMeta('managed_by_deploy').tone,
        SemanticTone.info,
      );
      expect(imageUpdateStatusMeta('local_only').tone, SemanticTone.secondary);

      expect(imageUpdateRunStatusMeta('running').tone, SemanticTone.primary);
      expect(
        imageUpdateRunStatusMeta('rolled_back').tone,
        SemanticTone.warning,
      );
      expect(imageUpdateRunStatusMeta('succeeded').tone, SemanticTone.success);
      expect(imageUpdateRunStatusMeta('failed').tone, SemanticTone.error);

      final host = ImageUpdatesHostView.fromJson(_hostUpdatesJson());
      expect(
        imageUpdateTriggerLabel(host.activeRuns.first),
        'CI: acme/portal@abcdef1',
      );
      expect(shortImageDigest('sha256:111111111111aaaa'), '111111111111');
      expect(
        buildAgentAllowUpdateLine(const <String>['read', 'lifecycle']),
        'AGENT_ALLOW=read,lifecycle,update',
      );

      final groups = groupImageUpdateContainers(host.containers);
      expect(groups.map((g) => g.label), <String>[
        'portal',
        'Containers avulsos',
      ]);

      final preview = buildImageUpdateBatchPreview(host.containers);
      expect(preview.included.map((c) => c.name), <String>['web']);
      expect(preview.excluded.map((e) => e.container.name), <String>[
        'worker',
        'standalone-redis',
      ]);
      expect(preview.excluded.first.reason, contains('protegido'));
    });
  });

  group('ImageUpdateRow — posição do botão Atualizar', () {
    Future<void> pumpRow(WidgetTester tester, double width) async {
      final web = ImageUpdatesHostView.fromJson(
        _hostUpdatesJson(),
      ).containers.firstWhere((c) => c.name == 'web');
      expect(web.canApply, isTrue);
      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          home: Scaffold(
            body: Center(
              child: SizedBox(
                width: width,
                child: ImageUpdateRow(
                  container: web,
                  canAdmin: true,
                  hostCanUpdate: true,
                  selected: false,
                  onToggleSelected: (_) {},
                  onUpdate: () {},
                ),
              ),
            ),
          ),
        ),
      );
    }

    testWidgets('tela larga: na linha do nome, sem linha extra', (
      tester,
    ) async {
      await pumpRow(tester, 900);
      final button = tester.getRect(
        find.widgetWithText(FilledButton, 'Atualizar'),
      );
      final name = tester.getRect(find.text('web'));
      expect(button.top, lessThan(name.bottom));
      expect(tester.takeException(), isNull);
    });

    testWidgets('celular: desce para baixo do nome', (tester) async {
      await pumpRow(tester, 360);
      final button = tester.getRect(
        find.widgetWithText(FilledButton, 'Atualizar'),
      );
      final name = tester.getRect(find.text('web'));
      expect(button.top, greaterThan(name.bottom));
      expect(tester.takeException(), isNull);
    });
  });

  group('ImageUpdateBatchDialogBody', () {
    testWidgets(
      'mostra ordem de execução, aviso de 90 s e motivos dos excluídos',
      (tester) async {
        final host = ImageUpdatesHostView.fromJson(_hostUpdatesJson());
        final preview = buildImageUpdateBatchPreview(host.containers);
        var confirmed = false;

        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.dark(),
            home: Scaffold(
              body: SingleChildScrollView(
                padding: const EdgeInsets.all(16),
                child: ImageUpdateBatchDialogBody(
                  preview: preview,
                  onCancel: () {},
                  onConfirm: () => confirmed = true,
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.textContaining('saudável em 90 s'), findsOneWidget);
        expect(find.text('Ordem de execução (1)'), findsOneWidget);
        expect(find.text('web'), findsOneWidget);
        expect(find.text('Ficam de fora (2)'), findsOneWidget);
        expect(find.text('worker'), findsOneWidget);
        expect(find.textContaining('Container protegido'), findsOneWidget);

        await tester.tap(find.text('Atualizar 1 container'));
        await tester.pumpAndSettle();
        expect(confirmed, isTrue);
      },
    );
  });

  group('ImageUpdatePolicyDialogBody', () {
    testWidgets(
      'modo auto_ci exibe repositório, snippet OIDC copiável e valida dropdown de credencial',
      (tester) async {
        String? copied;
        tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          SystemChannels.platform,
          (call) async {
            if (call.method == 'Clipboard.setData') {
              copied = (call.arguments as Map)['text'] as String?;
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

        const customSnippet =
            '  netmonitor-update:\n    run: curl -X POST /api/deploy-hooks/github/images';

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              deploysProvider.overrideWith(() => _FakeDeploysNotifier()),
              imageUpdatesProvider.overrideWith(
                () => _FakeImageUpdatesNotifier(
                  const ImageUpdatesState(loaded: true),
                  snippet: customSnippet,
                ),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: ImageUpdatePolicyDialogBody(
                    agentId: 12,
                    scope: 'project',
                    target: 'portal',
                    sampleImage: 'ghcr.io/acme/portal:latest',
                    // credentialId ausente na lista: dropdown não pode falhar com AssertionError.
                    existing: ImageUpdatePolicyView(
                      id: 4,
                      agentId: 12,
                      scope: 'project',
                      target: 'portal',
                      mode: 'notify',
                      credentialId: 999,
                    ),
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        await tester.tap(find.text('Automático pelo CI (GitHub Actions)'));
        await tester.pumpAndSettle();

        expect(
          find.text('Repositório GitHub autorizado (dono/repo)'),
          findsOneWidget,
        );
        expect(find.text('Copiar workflow'), findsOneWidget);

        await tester.ensureVisible(find.text('Copiar workflow'));
        await tester.tap(find.text('Copiar workflow'));
        await tester.pumpAndSettle();

        expect(copied, customSnippet);
        expect(tester.takeException(), isNull);
      },
    );
  });

  group('DockerUpdatesPage — responsividade 360px', () {
    testWidgets(
      'renderiza grupos, banner sem permissão update e linha AGENT_ALLOW em 360px sem overflow',
      (tester) async {
        tester.view.physicalSize = const Size(360, 900);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final host = ImageUpdatesHostView.fromJson(
          _hostUpdatesJson(canUpdate: false, updateAvailable: 1),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_FakeAuthNotifier.new),
              dockerProvider.overrideWith(
                () => _FakeDockerNotifier(policy: const <String>['read']),
              ),
              imageUpdatesProvider.overrideWith(
                () => _FakeImageUpdatesNotifier(
                  ImageUpdatesState(
                    hosts: <String, ImageUpdatesHostView>{'agent-12': host},
                    loaded: true,
                    policiesLoaded: true,
                  ),
                ),
              ),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(12),
                  child: DockerUpdatesPage(),
                ),
              ),
            ),
          ),
        );
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 50));

        expect(find.text('Atualizações de imagens'), findsOneWidget);
        expect(find.text('AGENT_ALLOW=read,update'), findsOneWidget);
        expect(find.text('portal'), findsOneWidget);
        expect(find.text('Containers avulsos'), findsOneWidget);
        expect(find.text('web'), findsOneWidget);
        expect(tester.takeException(), isNull);
      },
    );
  });

  testWidgets(
    'servidor desconectado com "update" liberado não pede para liberar update',
    (tester) async {
      // O backend só marca canUpdate com o agente conectado: desconectado não
      // é falta de permissão, e a próxima verificação espera a reconexão.
      final host = ImageUpdatesHostView.fromJson(
        _hostUpdatesJson(canUpdate: false, online: false),
      );

      await tester.pumpWidget(
        ProviderScope(
          overrides: <Override>[
            authProvider.overrideWith(_FakeAuthNotifier.new),
            dockerProvider.overrideWith(
              () => _FakeDockerNotifier(
                policy: const <String>['read', 'update'],
                online: false,
              ),
            ),
            imageUpdatesProvider.overrideWith(
              () => _FakeImageUpdatesNotifier(
                ImageUpdatesState(
                  hosts: <String, ImageUpdatesHostView>{'agent-12': host},
                  loaded: true,
                  policiesLoaded: true,
                ),
              ),
            ),
          ],
          child: MaterialApp(
            theme: AppTheme.dark(),
            home: const Scaffold(
              body: SingleChildScrollView(child: DockerUpdatesPage()),
            ),
          ),
        ),
      );
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));

      expect(find.textContaining('só verifica'), findsNothing);
      expect(find.textContaining('AGENT_ALLOW='), findsNothing);
      expect(
        find.textContaining('próxima quando o servidor reconectar'),
        findsOneWidget,
      );
      expect(find.widgetWithText(FilledButton, 'Atualizar'), findsNothing);
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets('configurações que não carregaram não abrem com o padrão', (
    tester,
  ) async {
    final updates = _SettingsFailOnce();
    await tester.pumpWidget(
      ProviderScope(
        overrides: <Override>[
          authProvider.overrideWith(_FakeAuthNotifier.new),
          imageUpdatesProvider.overrideWith(() => updates),
        ],
        child: MaterialApp(
          theme: AppTheme.light(),
          home: const Scaffold(
            body: SingleChildScrollView(child: ImageUpdateSettingsCard()),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.text('Salvar'), findsNothing);

    await tester.tap(find.text('Tentar novamente'));
    await tester.pumpAndSettle();
    expect(find.text('Salvar'), findsOneWidget);
    expect(find.widgetWithText(TextField, '48'), findsOneWidget);
  });
}

class _SettingsFailOnce extends ImageUpdatesNotifier {
  int attempts = 0;

  @override
  ImageUpdatesState build() => const ImageUpdatesState(loaded: true);

  @override
  Future<ImageUpdateSettings> fetchSettings() async {
    attempts++;
    if (attempts == 1) throw const NetworkException();
    return const ImageUpdateSettings(intervalHours: 48);
  }
}
