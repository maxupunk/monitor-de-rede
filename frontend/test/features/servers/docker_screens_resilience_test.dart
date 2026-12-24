import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/servers/models/docker_models.dart';
import 'package:netmonitor_app/features/servers/models/image_update_models.dart';
import 'package:netmonitor_app/features/servers/pages/docker_compose_page.dart';
import 'package:netmonitor_app/features/servers/pages/docker_history_page.dart';
import 'package:netmonitor_app/features/servers/pages/docker_images_page.dart';
import 'package:netmonitor_app/features/servers/pages/docker_networks_page.dart';
import 'package:netmonitor_app/features/servers/pages/docker_transfers_page.dart';
import 'package:netmonitor_app/features/servers/pages/docker_updates_page.dart';
import 'package:netmonitor_app/features/servers/pages/docker_volumes_page.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/features/servers/providers/docker_transfers_provider.dart';
import 'package:netmonitor_app/features/servers/providers/image_updates_provider.dart';
import 'package:netmonitor_app/features/servers/utils/collection_helpers.dart';
import 'package:netmonitor_app/features/servers/utils/docker_project_usage.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_container_detail_sheet.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_transfer_wizard.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

const String _hostKey = 'agent-9';

/// API central: cada teste diz o que ela responde a cada caminho.
class _ScriptedApi extends ApiClient {
  _ScriptedApi(this.handler)
    : super(
        baseUrlProvider: () => 'http://central.invalid/api',
        tokenProvider: () => null,
        onUnauthorized: () {},
      );

  final FutureOr<Object?> Function(String call, Object? data) handler;
  final List<String> calls = <String>[];
  final Map<String, Duration?> timeouts = <String, Duration?>{};

  Future<T> _answer<T>(String call, Duration? timeout, [Object? data]) async {
    calls.add(call);
    timeouts[call] = timeout;
    return await handler(call, data) as T;
  }

  @override
  Future<T> get<T>(
    String path, {
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    dynamic cancelToken,
  }) => _answer<T>('GET $path', timeout);

  @override
  Future<T> post<T>(
    String path, {
    Object? data,
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    dynamic cancelToken,
  }) => _answer<T>('POST $path', timeout, data);

  @override
  Future<T> delete<T>(
    String path, {
    Object? data,
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    dynamic cancelToken,
  }) => _answer<T>('DELETE $path', timeout);
}

_ScriptedApi _refusingApi() =>
    _ScriptedApi((_, _) => throw const NetworkException());

class _HostApi extends DockerHostApi {
  _HostApi([this.key = _hostKey]) : super(_refusingApi(), key);

  final String key;
  final List<String> calls = <String>[];
  Object? actionError;
  final Map<String, Completer<HostHistoryResponse>> hostHistories =
      <String, Completer<HostHistoryResponse>>{};
  final Map<String, Completer<ContainerHistoryResponse>> containerHistories =
      <String, Completer<ContainerHistoryResponse>>{};
  Completer<String>? follow;

  /// As próximas inspeções que falham, antes de voltar a responder.
  int failingDetails = 0;

  T _detailOrFail<T>(T value) {
    if (failingDetails == 0) return value;
    failingDetails--;
    throw const NetworkException();
  }

  @override
  Future<DockerImageDetail> imageDetail(String id) async =>
      _detailOrFail(DockerImageDetail.fromJson(<String, dynamic>{'id': id}));

  @override
  Future<DockerVolumeDetail> volumeDetail(String name) async => _detailOrFail(
    DockerVolumeDetail.fromJson(<String, dynamic>{
      'name': name,
      'driver': 'local',
      'mountpoint': '/var/lib/docker/volumes/$name',
    }),
  );

  void _act(String call) {
    calls.add(call);
    final error = actionError;
    if (error != null) throw error;
  }

  @override
  Future<void> createNetwork(String name, {String driver = 'bridge'}) async =>
      _act('createNetwork $name');

  @override
  Future<void> clearLogs(String id) async => _act('clearLogs $id');

  @override
  Future<void> composeAction(
    String project,
    String action, {
    String? service,
  }) async => _act('compose $project $action');

  @override
  Future<DockerContainerDetail> containerDetail(String id) async {
    calls.add('detail $id');
    return _detailOrFail(
      DockerContainerDetail.fromJson(<String, dynamic>{
        'id': id,
        'name': 'web',
        'image': 'app:1',
        'status': 'running',
        'running': true,
      }),
    );
  }

  @override
  Future<List<DockerLogEntry>> containerLogs(
    String id, {
    String tail = '100',
    bool timestamps = false,
  }) async => const <DockerLogEntry>[
    DockerLogEntry(stream: 'stdout', message: 'linha antiga'),
  ];

  @override
  Future<String> followLogs(String id, {String tail = '100'}) {
    calls.add('follow $id');
    return (follow ??= Completer<String>()).future;
  }

  @override
  Future<HostHistoryResponse> hostHistory(String range) =>
      (hostHistories['$key/$range'] ??= Completer<HostHistoryResponse>())
          .future;

  @override
  Future<ContainerHistoryResponse> containerHistory(
    String containerName,
    String range,
  ) =>
      (containerHistories['$containerName/$range'] ??=
              Completer<ContainerHistoryResponse>())
          .future;
}

class _DockerNotifier extends DockerNotifier {
  _DockerNotifier(this.seed, this.apis);

  final DockerState seed;
  final Map<String, _HostApi> apis;

  @override
  DockerState build() => seed;

  @override
  DockerHostApi apiFor([String? hostKey]) =>
      apis[hostKey ?? state.selectedHostKey]!;

  void setContainers(List<DockerContainerSummary> containers) {
    state = state.copyWith(
      hostStates: <String, DockerHostState>{
        ...state.hostStates,
        state.selectedHostKey: state.current.copyWith(containers: containers),
      },
    );
  }

  @override
  Future<void> selectHost(String hostKey) async =>
      state = state.copyWith(selectedHostKey: hostKey);
}

class _AdminAuth extends AuthNotifier {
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

class _Sse extends SseService {
  @override
  RealtimeState build() =>
      const RealtimeState(connectionState: SseConnectionState.connected);

  @override
  VoidCallback acquireInterest(String name) => () {};

  void move(SseConnectionState next) =>
      state = state.copyWith(connectionState: next);
}

class _PoliciesFailOnce extends ImageUpdatesNotifier {
  int attempts = 0;

  @override
  ImageUpdatesState build() => const ImageUpdatesState(loaded: true);

  @override
  Future<void> fetchInitialIfNeeded() async {}

  @override
  Future<List<ImageUpdatePolicyView>> fetchPolicies() async {
    attempts++;
    if (attempts == 1) throw const NetworkException();
    state = state.copyWith(policiesLoaded: true);
    return const <ImageUpdatePolicyView>[];
  }
}

DockerContainerSummary _container(
  String id, {
  String name = 'web',
  String state = 'running',
  String? project,
}) => DockerContainerSummary.fromJson(<String, dynamic>{
  'id': id,
  'names': <String>['/$name'],
  'image': 'app:1',
  'imageId': 'sha256:$id',
  'state': state,
  'status': state,
  'labels': <String, String>{
    if (project != null) ...<String, String>{
      'com.docker.compose.project': project,
      'com.docker.compose.project.working_dir': '/stacks/$project',
      'com.docker.compose.project.config_files': 'compose.yml',
      'com.docker.compose.service': name,
    },
  },
  'ports': const <dynamic>[],
  'created': 1700000000,
  'projectName': project,
  'protected': false,
});

DockerHostView _hostView(
  String key, {
  bool online = true,
  bool compose = true,
}) => DockerHostView(
  key: key,
  name: 'servidor-$key',
  kind: 'agent',
  online: online,
  agentId: int.parse(key.split('-').last),
  dockerAvailable: true,
  composeAvailable: compose,
  policy: const <String>['read', 'lifecycle', 'compose', 'update', 'migrate'],
);

DockerState _state({
  List<DockerContainerSummary> containers = const <DockerContainerSummary>[],
  List<DockerImageSummary> images = const <DockerImageSummary>[],
  List<DockerVolumeSummary> volumes = const <DockerVolumeSummary>[],
  bool inventoryLoaded = true,
  bool online = true,
  bool compose = true,
}) => DockerState(
  hostsLoaded: true,
  selectedHostKey: _hostKey,
  hosts: <DockerHostView>[
    _hostView(_hostKey, online: online, compose: compose),
    _hostView('agent-10'),
  ],
  hostStates: <String, DockerHostState>{
    _hostKey: DockerHostState(
      status: const DockerStatusResponse(available: true),
      containers: containers,
      images: images,
      volumes: volumes,
      inventoryLoaded: inventoryLoaded,
    ),
  },
);

/// Monta [child] e devolve o que o teste manipula.
Future<_DockerNotifier> _pump(
  WidgetTester tester,
  Widget child, {
  DockerState? seed,
  _HostApi? api,
  Map<String, _HostApi>? apis,
  ApiClient? central,
  _Sse? sse,
  List<Override> overrides = const <Override>[],
  Size size = const Size(1200, 1600),
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final notifier = _DockerNotifier(
    seed ?? _state(),
    apis ?? <String, _HostApi>{_hostKey: api ?? _HostApi()},
  );
  await tester.pumpWidget(
    ProviderScope(
      overrides: <Override>[
        authProvider.overrideWith(_AdminAuth.new),
        dockerProvider.overrideWith(() => notifier),
        sseServiceProvider.overrideWith(() => sse ?? _Sse()),
        apiClientProvider.overrideWithValue(central ?? _refusingApi()),
        ...overrides,
      ],
      child: MaterialApp(
        theme: AppTheme.light(),
        home: Scaffold(body: SingleChildScrollView(child: child)),
      ),
    ),
  );
  await tester.pump();
  await tester.pump();
  return notifier;
}

/// Botão que abre um modal, como a tela faria.
Widget _opener(Future<void> Function(BuildContext context) open) => Builder(
  builder: (context) =>
      TextButton(onPressed: () => open(context), child: const Text('abrir')),
);

Map<String, dynamic> _transfer(int id, String status) => <String, dynamic>{
  'id': id,
  'kind': 'project',
  'mode': 'move',
  'status': status,
  'sourceHostKey': _hostKey,
  'sourceHostName': 'antigo',
  'sourceRef': 'app$id',
  'targetHostKey': 'agent-10',
  'targetHostName': 'novo',
  'targetProject': 'app$id',
  'spec': <String, dynamic>{},
  'createdAt': '2026-11-30T10:00:00Z',
};

Map<String, dynamic> _page(List<Map<String, dynamic>> items) =>
    <String, dynamic>{
      'data': items,
      'meta': <String, dynamic>{'lastPage': 1},
    };

void main() {
  group('Falha de ação', () {
    test('o snapshot limpa o erro de carga, não o da ação', () async {
      final api = _HostApi()
        ..actionError = const ApiException(
          statusCode: 409,
          message: 'recusado',
        );
      final container = ProviderContainer(
        overrides: <Override>[
          dockerProvider.overrideWith(
            () => _DockerNotifier(_state(), <String, _HostApi>{_hostKey: api}),
          ),
        ],
      );
      addTearDown(container.dispose);
      final notifier = container.read(dockerProvider.notifier);
      expect(await notifier.clearContainerLogs('a'), isFalse);
      notifier.applyLiveSnapshot(<String, dynamic>{
        'hostKey': _hostKey,
        'status': <String, dynamic>{'available': true},
        'containers': const <dynamic>[],
      });
      expect(container.read(dockerProvider).actionError, contains('recusado'));
      expect(container.read(dockerProvider).error, isNull);
    });

    testWidgets('criar rede recusado: mostra o motivo e guarda o formulário', (
      tester,
    ) async {
      final api = _HostApi()
        ..actionError = const ApiException(
          statusCode: 409,
          message: 'Já existe uma rede com esse nome.',
        );
      await _pump(tester, const DockerNetworksPage(), api: api);
      await tester.tap(find.text('Nova rede'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField).last, 'minha-rede');
      await tester.pump();
      await tester.tap(find.widgetWithText(FilledButton, 'Criar rede').last);
      await tester.pumpAndSettle();
      expect(find.textContaining('Já existe uma rede'), findsOneWidget);
      await tester.tap(find.text('Entendi'));
      await tester.pumpAndSettle();
      expect(find.text('minha-rede'), findsOneWidget);
    });

    testWidgets('projeto de deploy contínuo: o 409 aparece inteiro', (
      tester,
    ) async {
      final api = _HostApi()
        ..actionError = const ApiException(
          statusCode: 409,
          message: 'Este projeto é publicado pelo deploy: use a aba Deploys.',
        );
      await _pump(
        tester,
        const DockerComposePage(),
        api: api,
        seed: _state(
          containers: <DockerContainerSummary>[
            _container('a', project: 'portal'),
          ],
        ),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.byTooltip('Baixar imagem de web'));
      await tester.pumpAndSettle();
      await tester.tap(find.byType(FilledButton).last);
      await tester.pumpAndSettle();
      expect(api.calls, <String>['compose portal pull']);
      expect(find.textContaining('use a aba Deploys'), findsOneWidget);
    });
  });

  group('Assistente de migração', () {
    Future<Map<String, dynamic>> plan(Object? data) async {
      final sent = (data! as Map<String, dynamic>)['compose'] as String?;
      return <String, dynamic>{
        'kind': 'project',
        'mode': 'move',
        'sourceHostName': 'antigo',
        'targetHostName': 'novo',
        'targetProject': 'portal',
        'blocked': false,
        'compose': sent ?? 'services: {}',
        'env': 'A=1',
      };
    }

    Widget opener() => _opener(
      (context) => showDockerTransferWizard(
        context,
        kind: 'project',
        sourceHost: _hostKey,
        sourceRef: 'portal',
      ),
    );

    testWidgets('dá para sair antes de começar, inclusive em 360 px', (
      tester,
    ) async {
      await _pump(tester, opener(), size: const Size(360, 800));
      await tester.tap(find.text('abrir'));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      await tester.tap(find.text('Cancelar'));
      await tester.pumpAndSettle();
      expect(find.text('Para onde?'), findsNothing);

      // O "Voltar" do sistema faz o mesmo.
      await tester.tap(find.text('abrir'));
      await tester.pumpAndSettle();
      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();
      expect(find.text('Para onde?'), findsNothing);
    });

    testWidgets('voltar e conferir de novo mantém o compose editado', (
      tester,
    ) async {
      final sent = <String?>[];
      final central = _ScriptedApi((call, data) {
        sent.add((data! as Map<String, dynamic>)['compose'] as String?);
        return plan(data);
      });
      await _pump(tester, opener(), central: central);
      await tester.tap(find.text('abrir'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('servidor-agent-10'));
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.text('Conferir'));
      await tester.tap(find.text('Conferir'));
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.text('Compose do destino'));
      await tester.tap(find.text('Compose do destino'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField).first, 'services: {x: 1}');
      await tester.pumpAndSettle();

      await tester.ensureVisible(find.text('Voltar'));
      await tester.tap(find.text('Voltar'));
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.text('Conferir'));
      await tester.tap(find.text('Conferir'));
      await tester.pumpAndSettle();
      expect(sent, <String?>[null, 'services: {x: 1}']);

      // Outro nome no destino: pergunta antes de decidir pelas edições.
      await tester.ensureVisible(find.text('Voltar'));
      await tester.tap(find.text('Voltar'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField).first, 'portal2');
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.text('Conferir'));
      await tester.tap(find.text('Conferir'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Refazer'));
      await tester.pumpAndSettle();
      expect(sent.last, isNull);
    });
  });

  group('Migrações depois de uma queda do SSE', () {
    (ProviderContainer, _Sse) boot(_ScriptedApi api) {
      final sse = _Sse();
      final container = ProviderContainer(
        overrides: <Override>[
          apiClientProvider.overrideWithValue(api),
          sseServiceProvider.overrideWith(() => sse),
        ],
      );
      addTearDown(container.dispose);
      container.listen(dockerTransfersProvider, (_, _) {});
      return (container, sse);
    }

    test('reconectar busca uma vez e corrige a que terminou', () async {
      final api = _ScriptedApi(
        (call, _) => call == 'GET /docker/transfers'
            ? _page(<Map<String, dynamic>>[_transfer(7, 'completed')])
            : _transfer(3, 'completed'),
      );
      final (container, sse) = boot(api);
      final notifier = container.read(dockerTransfersProvider.notifier)
        ..applyTransferPayload(_transfer(7, 'running'))
        ..applyTransferPayload(_transfer(3, 'running'));
      expect(api.calls, isEmpty);
      expect(notifier, isNotNull);

      sse.move(SseConnectionState.reconnecting);
      await pumpEventQueue();
      expect(api.calls, isEmpty, reason: 'nada de consultar com ele caído');
      sse.move(SseConnectionState.connected);
      await pumpEventQueue();

      expect(api.calls, <String>[
        'GET /docker/transfers',
        'GET /docker/transfers/3',
      ]);
      final state = container.read(dockerTransfersProvider);
      expect(state.active, isEmpty);
      expect(state.items[3]!.status, 'completed');
    });

    test('o que chega pelo SSE durante a consulta vence a resposta', () async {
      final answer = Completer<Object?>();
      final (container, _) = boot(_ScriptedApi((_, _) => answer.future));
      final notifier = container.read(dockerTransfersProvider.notifier);
      final fetching = notifier.fetch();
      notifier.applyTransferPayload(_transfer(7, 'completed'));
      answer.complete(_page(<Map<String, dynamic>>[_transfer(7, 'running')]));
      await fetching;
      expect(
        container.read(dockerTransfersProvider).items[7]!.status,
        'completed',
      );
    });

    testWidgets('abrir a aba busca de novo e avisa se falhar', (tester) async {
      var fail = false;
      final central = _ScriptedApi((_, _) {
        if (fail) throw const NetworkException();
        return _page(<Map<String, dynamic>>[_transfer(7, 'completed')]);
      });
      await _pump(tester, const DockerTransfersPage(), central: central);
      await tester.pumpAndSettle();
      expect(central.calls, <String>['GET /docker/transfers']);

      fail = true;
      final scope = ProviderScope.containerOf(
        tester.element(find.byType(DockerTransfersPage)),
      );
      await scope.read(dockerTransfersProvider.notifier).fetch();
      await tester.pumpAndSettle();
      expect(find.textContaining('pode estar desatualizada'), findsOneWidget);
      expect(find.text('Tentar novamente'), findsOneWidget);
    });
  });

  group('Histórico', () {
    HostHistoryResponse history(String key, String range, String name) =>
        HostHistoryResponse(
          hostKey: key,
          range: range,
          stepMinutes: 5,
          host: const <HostHistoryPoint>[],
          containers: <ContainerUsageSummary>[
            ContainerUsageSummary(
              name: name,
              cpuAvg: 1,
              cpuMax: 2,
              memoryMax: 3,
              netRxBytes: 0,
              netTxBytes: 0,
            ),
          ],
        );

    testWidgets('trocar de servidor no meio da carga ignora a resposta velha', (
      tester,
    ) async {
      final first = _HostApi();
      final second = _HostApi('agent-10');
      final notifier = await _pump(
        tester,
        const DockerHistoryPage(),
        apis: <String, _HostApi>{_hostKey: first, 'agent-10': second},
      );
      await notifier.selectHost('agent-10');
      await tester.pump();
      await tester.pump();
      expect(second.hostHistories, hasLength(1), reason: 'não espera a antiga');

      second.hostHistories['agent-10/24h']!.complete(
        history('agent-10', '24h', 'novo-app'),
      );
      await tester.pump();
      first.hostHistories['$_hostKey/24h']!.complete(
        history(_hostKey, '24h', 'velho-app'),
      );
      await tester.pump();
      await tester.pump();
      expect(find.text('novo-app'), findsWidgets);
      expect(find.text('velho-app'), findsNothing);
    });

    testWidgets(
      'falha na série do container mostra o erro com nova tentativa',
      (tester) async {
        final api = _HostApi();
        await _pump(tester, const DockerHistoryPage(), api: api);
        api.hostHistories['$_hostKey/24h']!.complete(
          history(_hostKey, '24h', 'web'),
        );
        await tester.pump();
        await tester.pump();
        api.containerHistories['web/24h']!.completeError(
          const NetworkException(),
        );
        await tester.pumpAndSettle();
        expect(find.text('Tentar novamente'), findsOneWidget);
      },
    );
  });

  group('Detalhe do container', () {
    Future<_DockerNotifier> open(
      WidgetTester tester,
      _HostApi api, {
      List<String>? acted,
      Size size = const Size(1200, 1600),
    }) async {
      final container = _container('id-1');
      final notifier = await _pump(
        tester,
        _opener(
          (context) => showDockerContainerDetailSheet(
            context,
            container: container,
            onAction: (target, action) async =>
                acted?.add('${action.key.name} ${target.id}'),
          ),
        ),
        api: api,
        seed: _state(containers: <DockerContainerSummary>[container]),
        size: size,
      );
      await tester.tap(find.text('abrir'));
      await tester.pump();
      await tester.pump(const Duration(seconds: 1));
      return notifier;
    }

    testWidgets('ligado, ensina a parar antes de remover', (tester) async {
      await open(tester, _HostApi(), size: const Size(360, 800));
      expect(tester.takeException(), isNull);
      expect(find.text('Remover'), findsNothing);
      expect(find.textContaining('pare o container antes'), findsOneWidget);
    });

    testWidgets('some da lista: avisa; recriado: segue o id novo', (
      tester,
    ) async {
      final api = _HostApi();
      final acted = <String>[];
      final notifier = await open(tester, api, acted: acted);
      notifier.setContainers(const <DockerContainerSummary>[]);
      await tester.pump();
      expect(find.textContaining('não existe mais'), findsOneWidget);
      expect(find.text('Parar'), findsNothing);

      notifier.setContainers(<DockerContainerSummary>[_container('id-2')]);
      await tester.pump();
      await tester.pump();
      expect(find.textContaining('não existe mais'), findsNothing);
      expect(api.calls, containsAll(<String>['detail id-1', 'detail id-2']));
      await tester.tap(find.text('Parar'));
      expect(acted, <String>['stop id-2']);
    });

    testWidgets('logs ao vivo: sem clique duplo, e as linhas ficam na tela', (
      tester,
    ) async {
      final api = _HostApi();
      final notifier = await open(tester, api);
      await tester.tap(find.text('Logs'));
      await tester.pump();
      await tester.pump(const Duration(seconds: 1));
      await tester.tap(find.text('Ao vivo'));
      await tester.pump();
      await tester.tap(find.text('Ao vivo'));
      await tester.pump();
      expect(api.calls.where((c) => c.startsWith('follow')), hasLength(1));

      api.follow!.complete('s1');
      await tester.pump();
      await tester.pump();
      notifier.applyLogStreamEvent(<String, dynamic>{
        'streamId': 's1',
        'entries': <dynamic>[
          <String, dynamic>{'stream': 'stdout', 'message': 'linha nova'},
        ],
      });
      await tester.pump();
      expect(find.text('Pausar'), findsOneWidget);
      await tester.tap(find.text('Pausar'));
      await tester.pump();
      await tester.pump();
      expect(find.text('Ao vivo'), findsOneWidget);
      expect(find.textContaining('linha nova'), findsWidgets);
    });

    testWidgets('servidor encerra o acompanhamento: dá para retomar', (
      tester,
    ) async {
      final api = _HostApi()..follow = (Completer<String>()..complete('s1'));
      final notifier = await open(tester, api);
      await tester.tap(find.text('Logs'));
      await tester.pump();
      await tester.pump(const Duration(seconds: 1));
      await tester.tap(find.text('Ao vivo'));
      await tester.pump();
      await tester.pump();
      notifier.applyLogStreamEvent(<String, dynamic>{
        'streamId': 's1',
        'ended': 'o container parou',
      });
      await tester.pump();
      expect(find.textContaining('o container parou'), findsOneWidget);
      expect(find.text('Ao vivo'), findsOneWidget);
      final refresh = tester.widget<ButtonStyleButton>(
        find.ancestor(
          of: find.text('Atualizar'),
          matching: find.bySubtype<OutlinedButton>(),
        ),
      );
      expect(refresh.onPressed, isNotNull);
    });
  });

  testWidgets('derrubar o projeto diz que ele sai da lista', (tester) async {
    await _pump(
      tester,
      const DockerComposePage(),
      seed: _state(
        containers: <DockerContainerSummary>[
          _container('a', project: 'portal'),
        ],
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.text('Derrubar'));
    await tester.pumpAndSettle();
    expect(find.textContaining('sai desta lista'), findsOneWidget);
  });

  testWidgets('servidor desconectado não vira falta de plugin do Compose', (
    tester,
  ) async {
    await _pump(
      tester,
      const DockerComposePage(),
      seed: _state(online: false, compose: false),
    );
    expect(find.textContaining('plugin'), findsNothing);
  });

  test('container parado não soma o último consumo da janela', () {
    final usage = buildLiveProjectUsage(
      containers: <DockerContainerSummary>[
        _container('ligado', name: 'web'),
        _container('parado', name: 'jobs', state: 'exited'),
      ],
      history: const <DockerAggregateSample>[
        DockerAggregateSample(
          recordedAt: '2026-12-21T10:00:00Z',
          cpuPercent: 50,
          memoryPercent: 10,
          memoryUsageBytes: 300,
          networkReceivedBytes: 0,
          networkTransmittedBytes: 0,
          cpuByContainer: <String, double>{'ligado': 10, 'parado': 40},
          memoryByContainer: <String, int>{'ligado': 100, 'parado': 200},
          containerNames: <String, String>{'ligado': 'web', 'parado': 'jobs'},
        ),
      ],
      metricFor: (_) => null,
    );
    expect(usage.totalCpuCurrent, 10);
    expect(usage.totalMemoryCurrentBytes, 100);
  });

  testWidgets('políticas que não carregaram não abrem em branco', (
    tester,
  ) async {
    final updates = _PoliciesFailOnce();
    await _pump(
      tester,
      const DockerUpdatesPage(),
      overrides: <Override>[imageUpdatesProvider.overrideWith(() => updates)],
    );
    await tester.pumpAndSettle();
    ButtonStyleButton policy() => tester.widget<ButtonStyleButton>(
      find.ancestor(
        of: find.text('Política do servidor'),
        matching: find.bySubtype<OutlinedButton>(),
      ),
    );
    expect(policy().onPressed, isNull);
    await tester.tap(find.text('Tentar novamente'));
    await tester.pumpAndSettle();
    expect(updates.attempts, 2);
    expect(policy().onPressed, isNotNull);
    expect(find.text('Tentar novamente'), findsNothing);
  });

  testWidgets('imagem sem contagem não mostra "-1 containers"', (tester) async {
    DockerImageSummary image(String tag, int containers) => DockerImageSummary(
      id: 'sha256:$tag',
      repoTags: <String>['$tag:1'],
      repoDigests: const <String>[],
      created: 1700000000,
      size: 1000,
      labels: const <String, String>{},
      containers: containers,
    );
    await _pump(
      tester,
      const DockerImagesPage(),
      seed: _state(images: <DockerImageSummary>[image('a', -1), image('b', 2)]),
    );
    expect(find.textContaining('-1'), findsNothing);
    expect(find.textContaining('2 containers'), findsOneWidget);
  });

  group('Console: o log gravado e o ao vivo', () {
    List<String> merge(List<String> saved, List<String> live) =>
        mergeConsoleLines(saved, live, 100);

    test('linha repetida não some e o trecho em comum não duplica', () {
      expect(
        merge(
          <String>['a', 'espera', 'espera'],
          <String>['espera', 'espera', 'espera', 'b'],
        ),
        <String>['a', 'espera', 'espera', 'espera', 'b'],
      );
    });

    test('o ao vivo todo mais novo entra inteiro', () {
      expect(merge(<String>['a', ''], <String>['b', '', 'c']), <String>[
        'a',
        '',
        'b',
        '',
        'c',
      ]);
    });

    test('depois de uma queda, o gravado preenche o buraco', () {
      expect(
        merge(<String>['a', 'b', 'c', 'd'], <String>['a', 'b', 'd', 'e']),
        <String>['a', 'b', 'c', 'd', 'e'],
      );
      expect(merge(<String>['a', 'b', 'c'], <String>['a', 'b']), <String>[
        'a',
        'b',
        'c',
      ]);
    });
  });

  group('Docker depois de uma queda do SSE', () {
    (ProviderContainer, _Sse, _ScriptedApi) boot(
      FutureOr<Object?> Function(String call, Object? data) handler,
    ) {
      final sse = _Sse();
      final api = _ScriptedApi(handler);
      final container = ProviderContainer(
        overrides: <Override>[
          apiClientProvider.overrideWithValue(api),
          sseServiceProvider.overrideWith(() => sse),
        ],
      );
      addTearDown(container.dispose);
      container.listen(dockerProvider, (_, _) {});
      return (container, sse, api);
    }

    Map<String, dynamic> operation(String state, {String? line}) =>
        <String, dynamic>{
          'operationId': 'op',
          'hostKey': _hostKey,
          'kind': 'compose',
          'target': 'portal',
          'state': state,
          'line': ?line,
        };

    test('operação e log não ficam em andamento para sempre', () async {
      final (container, sse, api) = boot(
        (call, _) => call.endsWith('/logs/follow')
            ? <String, dynamic>{'streamId': 's1'}
            : <dynamic>[],
      );
      final notifier = container.read(dockerProvider.notifier)
        ..applyOperationEvent(operation('running', line: 'baixando'));
      await notifier.fetchHosts();
      await notifier.startLogStream('c1');

      sse.move(SseConnectionState.reconnecting);
      await pumpEventQueue();
      expect(container.read(dockerProvider).operations.single.isRunning, true);
      sse.move(SseConnectionState.connected);
      await pumpEventQueue();

      var state = container.read(dockerProvider);
      expect(state.operations.single.isRunning, isFalse);
      expect(state.operations.single.message, dockerOperationLostMessage);
      expect(state.logStreams['s1']!.ended, isNotNull);
      expect(api.calls, contains('DELETE /docker/log-streams/s1'));
      expect(api.calls.where((c) => c == 'GET /docker/hosts'), hasLength(2));

      // Ainda rodava: o andamento volta, sem o aviso.
      notifier.applyOperationEvent(operation('running', line: 'subindo'));
      state = container.read(dockerProvider);
      expect(state.operations.single.isRunning, isTrue);
      expect(state.operations.single.message, isNull);
    });

    test('as linhas que chegam antes da resposta não se perdem', () async {
      final answer = Completer<Object?>();
      final (container, _, _) = boot((_, _) => answer.future);
      final notifier = container.read(dockerProvider.notifier);
      final starting = notifier.startLogStream('c1');
      notifier.applyLogStreamEvent(<String, dynamic>{
        'streamId': 's1',
        'entries': <dynamic>[
          <String, dynamic>{'stream': 'stdout', 'message': 'primeira'},
        ],
      });
      answer.complete(<String, dynamic>{'streamId': 's1'});
      await starting;
      expect(
        container.read(dockerProvider).logStreams['s1']!.entries.single.message,
        'primeira',
      );
    });

    test('a tela espera o que a central espera do agente', () async {
      final (container, _, api) = boot((_, _) => <String, dynamic>{});
      final notifier = container.read(dockerProvider.notifier);
      await notifier.fetchProjectPrunePlan('portal');
      await notifier.pruneProject('portal', token: 't', confirm: 'portal');
      await notifier.pruneImages();
      await notifier.removeVolume('dados');
      await notifier.removeImage('sha');
      await notifier.clearContainerLogs('c1');
      final byEnd = <String, Duration?>{
        for (final entry in api.timeouts.entries)
          entry.key.split('/').skip(4).join('/'): entry.value,
      };
      expect(
        byEnd['compose/portal/prune/plan'],
        greaterThan(const Duration(minutes: 12)),
      );
      expect(
        byEnd['compose/portal/prune'],
        dockerQueryTimeout,
        reason: 'a limpeza roda em segundo plano',
      );
      for (final path in <String>[
        'images/prune',
        'volumes/dados',
        'images/sha',
        'containers/c1/logs',
      ]) {
        expect(byEnd[path], dockerLifecycleTimeout, reason: path);
      }
    });
  });

  group('Listas do Docker', () {
    const volume = DockerVolumeSummary(
      name: 'dados',
      driver: 'local',
      mountpoint: '/v',
      scope: 'local',
      labels: <String, String>{},
    );

    testWidgets('antes da primeira resposta não diz que não há volume', (
      tester,
    ) async {
      await _pump(
        tester,
        const DockerVolumesPage(),
        seed: _state(inventoryLoaded: false),
      );
      expect(find.text('Nenhum volume encontrado'), findsNothing);
      expect(find.textContaining('Aguardando os dados'), findsOneWidget);
    });

    testWidgets('desconectado e sem dados: diz isso, sem girar para sempre', (
      tester,
    ) async {
      await _pump(
        tester,
        const DockerVolumesPage(),
        seed: _state(inventoryLoaded: false, online: false),
      );
      expect(find.text('Sem dados deste servidor'), findsOneWidget);
    });

    testWidgets('a inspeção que falhou abre ao tentar de novo', (tester) async {
      final api = _HostApi()..failingDetails = 1;
      await _pump(
        tester,
        const DockerVolumesPage(),
        api: api,
        seed: _state(volumes: <DockerVolumeSummary>[volume]),
      );
      await tester.tap(find.text('dados'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Tentar novamente'));
      await tester.pumpAndSettle();
      expect(find.text('Tentar novamente'), findsNothing);
      expect(find.text('/var/lib/docker/volumes/dados'), findsOneWidget);
    });

    testWidgets('o mesmo para a imagem', (tester) async {
      final api = _HostApi()..failingDetails = 1;
      await _pump(
        tester,
        const DockerImagesPage(),
        api: api,
        seed: _state(
          images: const <DockerImageSummary>[
            DockerImageSummary(
              id: 'sha256:a',
              repoTags: <String>['app:1'],
              repoDigests: <String>[],
              created: 1700000000,
              size: 1000,
              labels: <String, String>{},
              containers: 0,
            ),
          ],
        ),
      );
      await tester.tap(find.text('app:1'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Tentar novamente'));
      await tester.pumpAndSettle();
      expect(find.text('Tentar novamente'), findsNothing);
      expect(find.text('Camadas'), findsOneWidget);
    });

    testWidgets('detalhe que não carregou não vira "sem volume"', (
      tester,
    ) async {
      final container = _container('id-1');
      await _pump(
        tester,
        _opener(
          (context) => showDockerContainerDetailSheet(
            context,
            container: container,
            onAction: (_, _) async {},
          ),
        ),
        api: _HostApi()..failingDetails = 1,
        seed: _state(containers: <DockerContainerSummary>[container]),
      );
      await tester.tap(find.text('abrir'));
      await tester.pump();
      await tester.pump(const Duration(seconds: 1));
      await tester.tap(find.text('Volumes'));
      await tester.pump();
      await tester.pump(const Duration(seconds: 1));
      expect(find.text('Nenhum volume montado'), findsNothing);
      expect(find.text('Tentar novamente'), findsWidgets);
    });
  });

  group('Decisão da migração', () {
    test('fica em execução até o desfecho chegar pelo SSE', () async {
      final sse = _Sse();
      final container = ProviderContainer(
        overrides: <Override>[
          apiClientProvider.overrideWithValue(
            _ScriptedApi(
              (call, _) => call.startsWith('POST')
                  ? _transfer(7, 'awaiting_decision')
                  : <String, dynamic>{'log': ''},
            ),
          ),
          sseServiceProvider.overrideWith(() => sse),
        ],
      );
      addTearDown(container.dispose);
      container.listen(dockerTransfersProvider, (_, _) {});
      final notifier = container.read(dockerTransfersProvider.notifier)
        ..applyTransferPayload(_transfer(7, 'awaiting_decision'));

      await notifier.retireSource(7, retainDays: 7);
      expect(container.read(dockerTransfersProvider).busy, <int>{7});

      notifier.applyTransferPayload(_transfer(7, 'source_retired'));
      expect(container.read(dockerTransfersProvider).busy, isEmpty);
    });

    testWidgets('concluída no histórico, ainda aponta quem segue a origem', (
      tester,
    ) async {
      final central = _ScriptedApi(
        (call, _) => call.endsWith('/followers')
            ? <String, dynamic>{
                'monitors': <dynamic>[
                  <String, dynamic>{
                    'id': 1,
                    'name': 'Site',
                    'container': 'a',
                    'targetContainer': 'b',
                  },
                ],
                'deployTargets': <dynamic>[],
              }
            : _page(<Map<String, dynamic>>[_transfer(7, 'completed')]),
      );
      await _pump(tester, const DockerTransfersPage(), central: central);
      await tester.pumpAndSettle();
      await tester.tap(find.byType(ExpansionTile));
      await tester.pumpAndSettle();
      expect(find.text('Apontar para o destino'), findsOneWidget);
    });

    testWidgets('"Ver em Migrações" fecha também o detalhe do container', (
      tester,
    ) async {
      tester.view.physicalSize = const Size(1200, 1600);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final router = GoRouter(
        initialLocation: '/docker/containers',
        routes: <RouteBase>[
          ShellRoute(
            builder: (_, _, child) => Scaffold(body: child),
            routes: <RouteBase>[
              GoRoute(
                path: '/docker/containers',
                builder: (_, _) => _opener(
                  (context) => showDialog<void>(
                    context: context,
                    builder: (_) => Dialog(
                      child: _opener(
                        (context) => showDockerTransferWizard(
                          context,
                          kind: 'project',
                          sourceHost: _hostKey,
                          sourceRef: 'portal',
                        ),
                      ),
                    ),
                  ),
                ),
              ),
              GoRoute(
                path: '/docker/transfers',
                builder: (_, _) => const Text('aba migrações'),
              ),
            ],
          ),
        ],
      );
      addTearDown(router.dispose);
      await tester.pumpWidget(
        ProviderScope(
          overrides: <Override>[
            authProvider.overrideWith(_AdminAuth.new),
            dockerProvider.overrideWith(
              () => _DockerNotifier(_state(), <String, _HostApi>{
                _hostKey: _HostApi(),
              }),
            ),
            sseServiceProvider.overrideWith(_Sse.new),
            apiClientProvider.overrideWithValue(
              _ScriptedApi(
                (call, _) => call.endsWith('/plan')
                    ? <String, dynamic>{
                        'spec': <String, dynamic>{},
                        'checks': <dynamic>[],
                        'blocked': false,
                        'targetProject': 'portal',
                        'compose': 'services: {}',
                        'env': '',
                      }
                    : _transfer(7, 'running'),
              ),
            ),
          ],
          child: MaterialApp.router(
            theme: AppTheme.light(),
            routerConfig: router,
          ),
        ),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.text('abrir'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('abrir').last);
      await tester.pumpAndSettle();
      await tester.tap(find.text('servidor-agent-10'));
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.text('Conferir'));
      await tester.tap(find.text('Conferir'));
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.text('Mover agora'));
      await tester.tap(find.text('Mover agora'));
      // Em andamento, o indicador não para: nada de pumpAndSettle.
      await tester.pump();
      await tester.pump(const Duration(seconds: 1));
      await tester.ensureVisible(find.text('Ver em Migrações'));
      await tester.tap(find.text('Ver em Migrações'));
      await tester.pump();
      await tester.pump(const Duration(seconds: 1));

      expect(find.text('aba migrações'), findsOneWidget);
      expect(find.byType(Dialog), findsNothing);
    });
  });
}
