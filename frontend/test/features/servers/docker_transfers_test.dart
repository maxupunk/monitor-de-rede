import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/servers/models/docker_models.dart';
import 'package:netmonitor_app/features/servers/models/docker_transfer_models.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/features/servers/providers/docker_transfers_provider.dart';
import 'package:netmonitor_app/features/servers/utils/docker_transfer_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_transfer_card.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_transfer_wizard.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// API que registra cada chamada e recusa todas: o andamento de uma
/// migração tem de chegar só pelo SSE.
class _RecordingApi extends ApiClient {
  _RecordingApi()
    : super(
        baseUrlProvider: () => 'http://central.invalid/api',
        tokenProvider: () => null,
        onUnauthorized: () {},
      );

  final List<String> calls = <String>[];

  @override
  Future<T> get<T>(
    String path, {
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    dynamic cancelToken,
  }) {
    calls.add('GET $path');
    throw const NetworkException();
  }

  @override
  Future<T> post<T>(
    String path, {
    Object? data,
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    dynamic cancelToken,
  }) {
    calls.add('POST $path');
    throw const NetworkException();
  }
}

class _Hosts extends DockerNotifier {
  _Hosts(this.hosts);

  final List<DockerHostView> hosts;

  @override
  DockerState build() => DockerState(hosts: hosts, hostsLoaded: true);
}

DockerHostView _targetHost({bool online = true, bool docker = true}) =>
    DockerHostView(
      key: 'agent-2',
      name: 'vps-nova',
      kind: 'agent',
      online: online,
      agentId: 2,
      dockerAvailable: docker,
      composeAvailable: true,
      policy: const <String>[],
    );

class _AuthAs extends AuthNotifier {
  _AuthAs(this.role);

  final UserRole role;

  @override
  AuthState build() => AuthState(
    token: 'jwt',
    initialized: true,
    user: AuthUser(id: 1, email: 'u@netmonitor.local', role: role),
  );
}

Map<String, dynamic> _transferJson({
  int id = 7,
  String status = 'running',
  String? stage = 'copy_volumes',
  String mode = 'move',
  String? retainUntil,
  int? retainDays = 7,
}) => <String, dynamic>{
  'id': id,
  'kind': 'project',
  'mode': mode,
  'status': status,
  'stage': stage,
  'sourceHostKey': 'agent-1',
  'sourceHostName': 'vps-antiga',
  'sourceRef': 'sgc',
  'targetHostKey': 'agent-2',
  'targetHostName': 'vps-nova',
  'targetProject': 'sgc',
  'spec': <String, dynamic>{
    'services': <String>['api', 'db'],
    'containers': <dynamic>[],
    'volumes': <dynamic>[
      <String, dynamic>{
        'key': 'pgdata',
        'source': 'sgc_pgdata',
        'target': 'sgc_pgdata',
        'labels': <String, String>{},
        'services': <String>['db'],
      },
    ],
    'images': <dynamic>[
      <String, dynamic>{
        'reference': 'postgres:16',
        'pinned': 'postgres:16@sha256:1',
        'carry': false,
        'services': <String>['db'],
      },
    ],
    'networks': <dynamic>[],
  },
  'error': null,
  'retainDays': retainDays,
  'retainUntil': retainUntil,
  'createdAt': '2026-11-30T10:00:00Z',
  'startedAt': '2026-11-30T10:00:00Z',
};

Widget _host(
  Widget child, {
  required UserRole role,
  _RecordingApi? api,
  List<DockerHostView>? hosts,
}) => ProviderScope(
  overrides: <Override>[
    if (hosts != null) dockerProvider.overrideWith(() => _Hosts(hosts)),
    authProvider.overrideWith(() => _AuthAs(role)),
    if (api != null) apiClientProvider.overrideWithValue(api),
  ],
  child: MaterialApp(
    theme: AppTheme.light(),
    home: Scaffold(body: SingleChildScrollView(child: child)),
  ),
);

void main() {
  group('Estado das migrações pelo SSE', () {
    test('o snapshot e as linhas chegam sem consulta HTTP', () {
      final api = _RecordingApi();
      final container = ProviderContainer(
        overrides: <Override>[apiClientProvider.overrideWithValue(api)],
      );
      addTearDown(container.dispose);
      final notifier = container.read(dockerTransfersProvider.notifier);

      notifier.applyTransferPayload(_transferJson());
      var state = container.read(dockerTransfersProvider);
      expect(state.active.single.stage, 'copy_volumes');
      expect(state.active.single.spec.volumes.single.target, 'sgc_pgdata');

      // Console fechado: as linhas não se acumulam à toa.
      notifier.applyLinesPayload(<String, dynamic>{
        'transferId': 7,
        'lines': <String>['Copiando…'],
      });
      expect(container.read(dockerTransfersProvider).consoles, isEmpty);

      notifier.applyTransferPayload(
        _transferJson(status: 'awaiting_decision', stage: 'verify'),
      );
      state = container.read(dockerTransfersProvider);
      expect(state.active.single.status, 'awaiting_decision');

      notifier.applyTransferPayload(
        _transferJson(status: 'completed', stage: null),
      );
      state = container.read(dockerTransfersProvider);
      expect(state.active, isEmpty);
      expect(state.past.single.status, 'completed');
      expect(api.calls, isEmpty, reason: 'nenhuma releitura por HTTP');
    });

    test('payload sem id é ignorado', () {
      final container = ProviderContainer();
      addTearDown(container.dispose);
      container.read(dockerTransfersProvider.notifier).applyTransferPayload(
        <String, dynamic>{'status': 'running'},
      );
      expect(container.read(dockerTransfersProvider).items, isEmpty);
    });
  });

  group('Apresentação', () {
    test('Clonar não para a origem; Mover sim', () {
      expect(
        dockerTransferSteps('move').map((s) => s.id),
        contains('stop_source'),
      );
      expect(
        dockerTransferSteps('clone').map((s) => s.id),
        isNot(contains('stop_source')),
      );
      final running = DockerTransferView.fromJson(_transferJson());
      expect(dockerTransferStepIndex(running), 2);
    });

    test('com rsync, a cópia quente vem antes da parada', () {
      expect(
        dockerTransferSteps('move', copyMethod: 'rsync').map((s) => s.id),
        <String>[
          'prepare',
          'copy_volumes',
          'stop_source',
          'final_sync',
          'start_target',
          'verify',
        ],
      );
      final json = _transferJson(stage: 'final_sync')..['copyMethod'] = 'rsync';
      expect(dockerTransferStepIndex(DockerTransferView.fromJson(json)), 3);
    });

    test('o resumo traz o tamanho dos volumes medidos', () {
      final json = _transferJson();
      (json['spec']['volumes'] as List<dynamic>).first['sizeBytes'] = 2048;
      final spec = DockerTransferView.fromJson(json).spec;
      expect(spec.volumeBytes, 2048);
      expect(dockerTransferSummary(spec), contains('1 volume ('));
    });

    test('falha com a origem por religar não parece em andamento', () {
      final json = _transferJson();
      expect(
        dockerTransferMeta(DockerTransferView.fromJson(json)).label,
        'Em andamento',
      );
      json['finishedAt'] = '2026-11-30T10:05:00Z';
      json['error'] = 'O agente do destino caiu';
      final meta = dockerTransferMeta(DockerTransferView.fromJson(json));
      expect(meta.label, contains('religando a origem'));
      expect(meta.active, isTrue);
    });

    test('o que cancelar faz depende da etapa', () {
      String effect(String? stage, {String mode = 'move', String? copy}) =>
          dockerTransferCancelEffect(
            DockerTransferView.fromJson(
              _transferJson(stage: stage, mode: mode)
                ..['copyMethod'] = copy ?? 'direct',
            ),
          );
      expect(effect('prepare'), contains('continua no ar'));
      expect(effect('copy_volumes'), contains('volta a rodar'));
      expect(
        effect('copy_volumes', copy: 'rsync'),
        contains('continua no ar'),
        reason: 'na cópia quente a origem não parou',
      );
      expect(effect('copy_volumes', mode: 'clone'), contains('continua no ar'));
      expect(effect('start_target'), contains('espera ele responder'));

      final failing = _transferJson()..['finishedAt'] = '2026-11-30T10:05:00Z';
      expect(canCancelTransfer(DockerTransferView.fromJson(failing)), isFalse);
      failing['stage'] = 'cancelling';
      expect(
        dockerTransferMeta(DockerTransferView.fromJson(failing)).label,
        'Cancelada: religando a origem',
      );
    });

    test('encerrar sem limpar diz como cada lado fica', () {
      String effect(String pending) {
        final json = _transferJson();
        (json['spec'] as Map<String, dynamic>)['pending'] = pending;
        return dockerTransferDropEffect(DockerTransferView.fromJson(json));
      }

      expect(effect('target_cleanup'), contains('A origem está no ar'));
      expect(effect('target_cleanup'), isNot(contains('PARADO')));
      expect(effect('source_return'), contains('fica PARADO: religue-o à mão'));
      expect(effect('source_lost'), contains('resta fica PARADO'));
      expect(effect('source_lost'), contains('única cópia'));
    });

    test('a origem guardada diz até quando', () {
      final forever = DockerTransferView.fromJson(
        _transferJson(status: 'source_retired', retainDays: null),
      );
      expect(dockerTransferRetention(forever), 'Guardada até você remover');
      final expired = DockerTransferView.fromJson(
        _transferJson(
          status: 'source_retired',
          retainUntil: '2026-01-01T00:00:00Z',
        ),
      );
      expect(
        dockerTransferRetentionExpired(
          expired,
          now: DateTime.utc(2026, 11, 30),
        ),
        isTrue,
      );
    });

    test('nome do projeto do destino segue a regra do compose', () {
      expect(dockerProjectNameFrom('/Meu App'), 'meu-app');
      expect(dockerProjectNameFrom('__x'), 'x');
      expect(dockerProjectNameFrom('***'), 'app');
    });

    test('pedido não manda campo vazio', () {
      const request = DockerTransferRequest(
        kind: 'project',
        mode: 'move',
        sourceHost: 'agent-1',
        sourceRef: 'sgc',
        targetHost: 'agent-2',
        targetProject: '  ',
      );
      final json = request.toJson();
      expect(json['copyMethod'], 'direct');
      expect(json.containsKey('targetProject'), isFalse);
      expect(json.containsKey('compose'), isFalse);
      expect(request.copyWith(env: 'A=1').toJson()['env'], 'A=1');
    });
  });

  group('Cartão da migração', () {
    testWidgets('destino no ar: o administrador decide', (tester) async {
      tester.view.physicalSize = const Size(1100, 1400);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final api = _RecordingApi();
      final transfer = DockerTransferView.fromJson(
        _transferJson(status: 'awaiting_decision', stage: 'verify'),
      );
      await tester.pumpWidget(
        _host(
          DockerTransferCard(transfer: transfer, canDecide: true),
          role: UserRole.admin,
          api: api,
        ),
      );
      await tester.pumpAndSettle();

      expect(find.text('Derrubar a origem'), findsOneWidget);
      expect(find.text('Manter as duas'), findsOneWidget);
      expect(find.text('Desfazer'), findsOneWidget);
      expect(
        find.text('A origem está parada e intacta: nada foi apagado.'),
        findsOneWidget,
      );
      // Só a consulta sob demanda do que ainda aponta para a origem.
      expect(api.calls, <String>['GET /docker/transfers/7/followers']);
    });

    testWidgets('agendada: mostra o horário e o administrador cancela', (
      tester,
    ) async {
      tester.view.physicalSize = const Size(1100, 1400);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final json = _transferJson(status: 'scheduled', stage: null)
        ..['scheduledFor'] = DateTime.now()
            .add(const Duration(hours: 5))
            .toUtc()
            .toIso8601String()
        ..['error'] = 'Esperando para começar: vps-nova está fora do ar';
      await tester.pumpWidget(
        _host(
          DockerTransferCard(
            transfer: DockerTransferView.fromJson(json),
            canDecide: true,
          ),
          role: UserRole.admin,
          api: _RecordingApi(),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.textContaining('Começa '), findsOneWidget);
      expect(find.text('Cancelar agendamento'), findsOneWidget);
      expect(find.textContaining('Esperando para começar'), findsOneWidget);
      expect(find.text('Derrubar a origem'), findsNothing);
    });

    testWidgets('em andamento: cancelar pede confirmação e chama a central', (
      tester,
    ) async {
      tester.view.physicalSize = const Size(1100, 1400);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final api = _RecordingApi();
      await tester.pumpWidget(
        _host(
          DockerTransferCard(
            transfer: DockerTransferView.fromJson(_transferJson()),
            canDecide: true,
          ),
          role: UserRole.admin,
          api: api,
        ),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.text('Cancelar migração'));
      await tester.pumpAndSettle();
      expect(find.text('Cancelar a migração?'), findsOneWidget);
      expect(
        find.textContaining('A origem volta a rodar em vps-antiga'),
        findsOneWidget,
      );
      expect(api.calls, isEmpty, reason: 'nada sai antes de confirmar');
      await tester.tap(find.text('Cancelar migração').last);
      await tester.pumpAndSettle();
      expect(api.calls, contains('POST /docker/transfers/7/abort'));
    });

    testWidgets('cancelando: mostra o andamento e some o botão', (
      tester,
    ) async {
      tester.view.physicalSize = const Size(1100, 1400);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(
        _host(
          DockerTransferCard(
            transfer: DockerTransferView.fromJson(
              _transferJson(stage: 'cancelling'),
            ),
            canDecide: true,
          ),
          role: UserRole.admin,
          api: _RecordingApi(),
        ),
      );
      await tester.pump();
      expect(find.text('Cancelando'), findsOneWidget);
      expect(find.textContaining('devolve a origem'), findsOneWidget);
      expect(find.text('Cancelar migração'), findsNothing);
    });

    testWidgets('limpeza pendente avisa das duas cópias e deixa encerrar', (
      tester,
    ) async {
      tester.view.physicalSize = const Size(1100, 1400);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final json = _transferJson(stage: 'cancelling')
        ..['finishedAt'] = '2026-11-30T10:05:00Z';
      (json['spec'] as Map<String, dynamic>)['pending'] = 'target_cleanup';
      final api = _RecordingApi();
      await tester.pumpWidget(
        _host(
          DockerTransferCard(
            transfer: DockerTransferView.fromJson(json),
            canDecide: true,
          ),
          role: UserRole.admin,
          api: api,
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('Duas cópias podem estar no ar'), findsOneWidget);
      expect(find.text('Cancelar migração'), findsNothing);
      await tester.tap(find.text('Encerrar sem limpar o destino'));
      await tester.pumpAndSettle();
      expect(api.calls, isEmpty);
      await tester.tap(find.text('Encerrar sem limpar'));
      await tester.pumpAndSettle();
      expect(api.calls, contains('POST /docker/transfers/7/drop-cleanup'));
    });

    testWidgets('origem por voltar: religar assim mesmo exige o termo', (
      tester,
    ) async {
      tester.view.physicalSize = const Size(1100, 1600);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final json = _transferJson()..['finishedAt'] = '2026-11-30T10:05:00Z';
      (json['spec'] as Map<String, dynamic>)['pending'] = 'source_return';
      final api = _RecordingApi();
      await tester.pumpWidget(
        _host(
          DockerTransferCard(
            transfer: DockerTransferView.fromJson(json),
            canDecide: true,
          ),
          role: UserRole.admin,
          api: api,
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('Tentar agora'), findsOneWidget);
      expect(find.text('Ficar com o destino'), findsNothing);
      await tester.tap(find.text('Religar a origem assim mesmo'));
      await tester.pumpAndSettle();
      final confirm = find.widgetWithText(FilledButton, 'Religar a origem');
      expect(tester.widget<FilledButton>(confirm).onPressed, isNull);
      await tester.tap(find.byType(CheckboxListTile));
      await tester.pumpAndSettle();
      await tester.tap(confirm);
      await tester.pumpAndSettle();
      expect(api.calls, contains('POST /docker/transfers/7/force-source'));
    });

    testWidgets('parte da origem sumiu: dá para ficar com o destino', (
      tester,
    ) async {
      tester.view.physicalSize = const Size(1100, 1600);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final json = _transferJson()..['finishedAt'] = '2026-11-30T10:05:00Z';
      (json['spec'] as Map<String, dynamic>)['pending'] = 'source_lost';
      await tester.pumpWidget(
        _host(
          DockerTransferCard(
            transfer: DockerTransferView.fromJson(json),
            canDecide: true,
          ),
          role: UserRole.admin,
          api: _RecordingApi(),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('Parte da origem sumiu'), findsOneWidget);
      expect(find.text('Ficar com o destino'), findsOneWidget);
    });

    for (final (name, hosts, shown) in <(String, List<DockerHostView>, bool)>[
      ('desconectado', <DockerHostView>[_targetHost(online: false)], true),
      ('sem Docker', <DockerHostView>[_targetHost(docker: false)], true),
      ('removido da central', const <DockerHostView>[], true),
      ('respondendo', <DockerHostView>[_targetHost()], false),
    ]) {
      testWidgets('origem guardada, destino $name', (tester) async {
        tester.view.physicalSize = const Size(1100, 1600);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);
        final api = _RecordingApi();
        await tester.pumpWidget(
          _host(
            DockerTransferCard(
              transfer: DockerTransferView.fromJson(
                _transferJson(status: 'source_retired', stage: 'verify'),
              ),
              canDecide: true,
            ),
            role: UserRole.admin,
            api: api,
            hosts: hosts,
          ),
        );
        await tester.pumpAndSettle();
        final revive = find.text('Religar a origem');
        expect(revive, shown ? findsOneWidget : findsNothing);
        if (!shown) return;
        await tester.tap(revive);
        await tester.pumpAndSettle();
        await tester.tap(find.byType(CheckboxListTile));
        await tester.pumpAndSettle();
        await tester.tap(
          find.descendant(
            of: find.byType(AlertDialog),
            matching: find.text('Religar a origem'),
          ),
        );
        await tester.pumpAndSettle();
        expect(api.calls, contains('POST /docker/transfers/7/revive-source'));
      });
    }

    testWidgets('desfazer pela metade não oferece derrubar a origem', (
      tester,
    ) async {
      tester.view.physicalSize = const Size(1100, 1600);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final json = _transferJson(status: 'awaiting_decision', stage: 'verify');
      (json['spec'] as Map<String, dynamic>)['targetGone'] = true;
      final api = _RecordingApi();
      await tester.pumpWidget(
        _host(
          DockerTransferCard(
            transfer: DockerTransferView.fromJson(json),
            canDecide: true,
          ),
          role: UserRole.admin,
          api: api,
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('Desfazer pela metade'), findsOneWidget);
      expect(find.textContaining('já saiu do ar'), findsOneWidget);
      expect(find.textContaining('está no ar em'), findsNothing);
      expect(find.text('Desfazer de novo'), findsOneWidget);
      expect(find.text('Encerrar sem limpar o destino'), findsOneWidget);
      expect(find.text('Derrubar a origem'), findsNothing);
      expect(find.text('Manter as duas'), findsNothing);
      expect(api.calls, isEmpty);
    });

    testWidgets('quem só vê não recebe os botões de decisão', (tester) async {
      tester.view.physicalSize = const Size(1100, 1400);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final transfer = DockerTransferView.fromJson(
        _transferJson(status: 'awaiting_decision', stage: 'verify'),
      );
      await tester.pumpWidget(
        _host(DockerTransferCard(transfer: transfer), role: UserRole.viewer),
      );
      await tester.pumpAndSettle();
      expect(find.text('Derrubar a origem'), findsNothing);
    });

    testWidgets('origem guardada: remover de vez pede o nome digitado', (
      tester,
    ) async {
      tester.view.physicalSize = const Size(1100, 1400);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final api = _RecordingApi();
      final transfer = DockerTransferView.fromJson(
        _transferJson(status: 'source_retired', stage: 'verify'),
      );
      await tester.pumpWidget(
        _host(
          DockerTransferCard(transfer: transfer, canDecide: true),
          role: UserRole.admin,
          api: api,
        ),
      );
      await tester.pumpAndSettle();

      await tester.tap(find.text('Remover a origem de vez'));
      await tester.pumpAndSettle();
      final confirm = find.widgetWithText(FilledButton, 'Remover de vez');
      expect(tester.widget<FilledButton>(confirm).onPressed, isNull);

      await tester.enterText(find.byType(TextField), 'sgc');
      await tester.pumpAndSettle();
      expect(tester.widget<FilledButton>(confirm).onPressed, isNotNull);
      expect(
        api.calls.where((call) => call.startsWith('POST')),
        isEmpty,
        reason: 'nada sai antes de confirmar',
      );
    });

    testWidgets('remover a origem só oferece os volumes copiados', (
      tester,
    ) async {
      tester.view.physicalSize = const Size(1100, 1400);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final json = _transferJson(status: 'source_retired', stage: 'verify');
      Map<String, dynamic> volume(String source, {bool? copied}) =>
          <String, dynamic>{
            'key': source,
            'source': source,
            'target': source,
            'copied': ?copied,
          };
      (json['spec'] as Map<String, dynamic>)['volumes'] = <dynamic>[
        volume('sgc_pgdata', copied: true),
        volume('sgc_cache', copied: false),
        volume('sgc_antigo'),
      ];
      await tester.pumpWidget(
        _host(
          DockerTransferCard(
            transfer: DockerTransferView.fromJson(json),
            canDecide: true,
          ),
          role: UserRole.admin,
          api: _RecordingApi(),
        ),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.text('Remover a origem de vez'));
      await tester.pumpAndSettle();

      expect(find.text('Remover também 1 volume'), findsOneWidget);
      expect(find.textContaining('destino: sgc_pgdata'), findsOneWidget);
      expect(
        find.textContaining('destino: sgc_cache, sgc_antigo.'),
        findsOneWidget,
      );
    });
  });
}
