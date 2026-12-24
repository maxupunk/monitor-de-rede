import 'dart:async';
import 'dart:typed_data';

import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/core/providers/backup_provider.dart';
import 'package:netmonitor_app/features/servers/models/database_models.dart';
import 'package:netmonitor_app/features/servers/models/storage_models.dart';
import 'package:netmonitor_app/features/servers/providers/databases_provider.dart';
import 'package:netmonitor_app/features/servers/providers/storages_provider.dart';
import 'package:netmonitor_app/features/servers/utils/database_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/database_restore_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/databases_backup_tab.dart';
import 'package:netmonitor_app/features/servers/widgets/storages_backup_tab.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

typedef _Reply = FutureOr<Object?> Function(RequestOptions options);

/// API falsa por `MÉTODO /caminho`; quem lança vira erro 500 com a mensagem.
class _FakeApi {
  _FakeApi(this.replies);

  final Map<String, _Reply> replies;
  final List<RequestOptions> requests = <RequestOptions>[];

  static String _path(RequestOptions r) =>
      Uri.parse(r.path).path.replaceFirst('/api', '');

  Map<String, dynamic> lastBody(String method) =>
      requests.lastWhere((r) => r.method == method).data
          as Map<String, dynamic>;

  int count(String route) =>
      requests.where((r) => '${r.method} ${_path(r)}' == route).length;

  late final ApiClient client = ApiClient(
    baseUrlProvider: () => 'http://127.0.0.1/api',
    tokenProvider: () => 'token',
    onUnauthorized: () {},
    dio: Dio(BaseOptions(validateStatus: (_) => true))
      ..interceptors.add(
        InterceptorsWrapper(
          onRequest: (options, handler) async {
            requests.add(options);
            final reply = replies['${options.method} ${_path(options)}'];
            Object? data;
            var status = 200;
            try {
              data = await reply?.call(options) ?? const <Object>[];
            } on StateError catch (error) {
              status = 500;
              data = <String, dynamic>{'error': error.message};
            }
            handler.resolve(
              Response<dynamic>(
                requestOptions: options,
                statusCode: status,
                data: data,
              ),
            );
          },
        ),
      ),
  );
}

Map<String, dynamic> _conn({
  int id = 1,
  String name = 'ERP',
  String engine = 'postgres',
  int? storageId = 3,
  int? viaProbeId,
  List<String> databases = const <String>[],
  String? lastBackupAt,
  String? status,
  String? nextBackupAt,
}) => <String, dynamic>{
  'id': id,
  'name': name,
  'engine': engine,
  'host': '10.0.0.$id',
  'port': 5432,
  'username': 'backup',
  'passwordSet': true,
  'sslMode': 'prefer',
  'databases': databases,
  'storageDestinationId': storageId,
  'storageDestinationName': storageId == null ? null : 'NAS do escritório',
  'viaProbeId': viaProbeId,
  'viaProbeName': viaProbeId == null ? null : 'filial',
  'backupEnabled': storageId != null,
  'backupIntervalHours': 24,
  'backupRetention': 7,
  'lastBackupAt': lastBackupAt,
  'lastBackupStatus': status,
  'nextBackupAt': nextBackupAt,
};

Map<String, dynamic> _job({
  String id = 'j1',
  String kind = 'backup',
  int connectionId = 1,
  String status = 'running',
  String startedAt = '2026-12-01T10:00:00Z',
  String? finishedAt,
  String? message,
  String cancel = 'clean',
  bool cancelling = false,
}) => <String, dynamic>{
  'cancel': cancel,
  'cancelling': cancelling,
  'id': id,
  'kind': kind,
  'connectionId': connectionId,
  'database': 'erp',
  'stage': 'dados',
  'rows': 0,
  'bytes': 0,
  'databasesDone': 0,
  'databasesTotal': 1,
  'status': status,
  'message': message,
  'startedAt': startedAt,
  'finishedAt': finishedAt,
};

Map<String, dynamic> _backup(int id, {int? storageId = 3}) => <String, dynamic>{
  'id': id,
  'connectionId': 1,
  'databaseName': 'erp$id',
  'storageDestinationId': storageId,
  'objectKey': 'k/$id.sql.gz',
  'sizeBytes': 10,
  'tables': 1,
  'status': 'success',
  'warnings': id == 1 ? <String>['A tabela x ficou de fora'] : <String>[],
  'trigger': 'scheduled',
  'startedAt': '2026-12-01T03:00:00Z',
};

ProviderContainer _container(_FakeApi api) {
  final container = ProviderContainer(
    overrides: <Override>[apiClientProvider.overrideWithValue(api.client)],
  );
  addTearDown(container.dispose);
  return container;
}

Future<void> _pump(
  WidgetTester tester,
  ProviderContainer container,
  Widget child, {
  Size size = const Size(360, 1600),
  bool scroll = true,
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(
    UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: AppTheme.dark(),
        home: Scaffold(
          body: scroll
              ? SingleChildScrollView(
                  padding: const EdgeInsets.all(12),
                  child: child,
                )
              : child,
        ),
      ),
    ),
  );
}

Finder _buttonWith(String label) => find.ancestor(
  of: find.text(label),
  matching: find.bySubtype<ButtonStyleButton>(),
);

bool _enabled(WidgetTester tester, String label) =>
    tester.widget<ButtonStyleButton>(_buttonWith(label)).onPressed != null;

Future<void> _tapText(WidgetTester tester, String label) async {
  await tester.ensureVisible(find.text(label));
  await tester.pump();
  await tester.tap(find.text(label));
}

void main() {
  group('Andamento dos jobs', () {
    test('a resposta HTTP atrasada não reabre um job já encerrado', () async {
      late ProviderContainer container;
      final api = _FakeApi(<String, _Reply>{
        'POST /databases/1/backups': (_) {
          // O SSE do fim chega antes da resposta que iniciou o job.
          container
              .read(databasesProvider.notifier)
              .applyJob(
                _job(status: 'success', finishedAt: '2026-12-01T10:00:01Z'),
              );
          return _job();
        },
      });
      container = _container(api);
      await container.read(databasesProvider.notifier).runBackup(1);
      expect(
        container.read(databasesProvider).jobFor('backup', 1)!.status,
        'success',
      );
    });

    test('reconectar descarta o job que o servidor não informa mais', () {
      final container = _container(_FakeApi(<String, _Reply>{}));
      container.read(databasesProvider.notifier).applyJob(_job());
      container
          .read(sseServiceProvider.notifier)
          .dispatchForTest(
            const SseEvent(
              type: 'stream:connected',
              data: <String, dynamic>{},
              timestamp: '2026-12-01T10:05:00Z',
            ),
          );
      expect(container.read(databasesProvider).jobFor('backup', 1), isNull);
    });

    test('reconectar relê conexões e destinos já abertos', () async {
      final api = _FakeApi(<String, _Reply>{
        'GET /databases': (_) => <Object>[_conn()],
        'GET /storages': (_) => const <Object>[],
      });
      final container = _container(api);
      await container.read(databasesProvider.notifier).fetchConnections();
      await container.read(storagesProvider.notifier).fetchStorages();
      for (final type in <String>['stream:connected', 'stream:resync']) {
        container
            .read(sseServiceProvider.notifier)
            .dispatchForTest(
              SseEvent(
                type: type,
                data: const <String, dynamic>{},
                timestamp: '2026-12-01T10:05:00Z',
              ),
            );
        await Future<void>.delayed(const Duration(milliseconds: 20));
      }
      expect(api.count('GET /databases'), 3);
      expect(api.count('GET /storages'), 3);
    });

    test('só a última leitura das conexões vale', () async {
      final first = Completer<Object?>();
      var calls = 0;
      final api = _FakeApi(<String, _Reply>{
        'GET /databases': (_) =>
            ++calls == 1 ? first.future : <Object>[_conn(name: 'novo')],
      });
      final container = _container(api);
      final notifier = container.read(databasesProvider.notifier);
      final slow = notifier.fetchConnections();
      await Future<void>.delayed(const Duration(milliseconds: 5));
      await notifier.fetchConnections();
      first.complete(<Object>[_conn(name: 'antigo')]);
      await slow;
      expect(container.read(databasesProvider).connections.single.name, 'novo');
    });

    testWidgets('job preso cede ao resultado mais novo da conexão', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /databases': (_) => <Object>[
          _conn(lastBackupAt: '2026-12-01T11:00:00Z', status: 'success'),
        ],
      });
      final container = _container(api);
      container.read(databasesProvider.notifier).applyJob(_job());
      await _pump(tester, container, const DatabasesBackupTab(), scroll: false);
      await tester.pumpAndSettle();
      expect(find.text('Em andamento'), findsNothing);
      expect(_enabled(tester, 'Backup agora'), isTrue);
    });
  });

  group('Aba Bancos de dados', () {
    testWidgets('falha ao carregar não diz que não há bancos', (tester) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /databases': (_) => throw StateError('fora do ar'),
      });
      await _pump(
        tester,
        _container(api),
        const DatabasesBackupTab(),
        scroll: false,
      );
      await tester.pumpAndSettle();
      expect(find.textContaining('fora do ar'), findsOneWidget);
      expect(find.text('Nenhum banco de dados cadastrado'), findsNothing);
      expect(find.text('Tentar novamente'), findsOneWidget);
    });

    testWidgets('dois toques em "Backup agora" iniciam um backup só', (
      tester,
    ) async {
      final answer = Completer<Object?>();
      final api = _FakeApi(<String, _Reply>{
        'GET /databases': (_) => <Object>[_conn()],
        'POST /databases/1/backups': (_) => answer.future,
      });
      await _pump(
        tester,
        _container(api),
        const DatabasesBackupTab(),
        scroll: false,
      );
      await tester.pumpAndSettle();
      await _tapText(tester, 'Backup agora');
      await tester.pump();
      expect(find.text('Iniciando...'), findsOneWidget);
      await tester.tap(find.text('Iniciando...'), warnIfMissed: false);
      await tester.pump();
      answer.complete(_job());
      await tester.pump(const Duration(milliseconds: 50));
      expect(api.count('POST /databases/1/backups'), 1);
    });

    testWidgets('restauração em andamento segura o backup do mesmo banco', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /databases': (_) => <Object>[_conn()],
      });
      final container = _container(api);
      container
          .read(databasesProvider.notifier)
          .applyJob(_job(kind: 'restore'));
      await _pump(tester, container, const DatabasesBackupTab(), scroll: false);
      await tester.pump(const Duration(milliseconds: 50));
      await tester.pump(const Duration(milliseconds: 50));
      expect(_enabled(tester, 'Backup agora'), isFalse);
    });

    testWidgets('cancelar confirma, manda uma vez e o resto vem pelo SSE', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /databases': (_) => <Object>[
          _conn(status: 'failed', lastBackupAt: '2026-11-30T10:00:00Z'),
        ],
        'POST /databases/jobs/j1/cancel': (_) => _job(),
      });
      final container = _container(api);
      final notifier = container.read(databasesProvider.notifier);
      notifier.applyJob(_job());
      await _pump(tester, container, const DatabasesBackupTab(), scroll: false);
      await tester.pump(const Duration(milliseconds: 50));
      await tester.pump(const Duration(milliseconds: 50));

      await _tapText(tester, 'Cancelar');
      await tester.pump(const Duration(milliseconds: 400));
      expect(find.textContaining('arquivo incompleto é apagado'), findsOne);
      await tester.tap(find.text('Continuar o backup'));
      await tester.pump(const Duration(milliseconds: 400));
      expect(api.count('POST /databases/jobs/j1/cancel'), 0);

      await _tapText(tester, 'Cancelar');
      await tester.pump(const Duration(milliseconds: 400));
      await tester.tap(find.text('Cancelar backup'));
      await tester.pump(const Duration(milliseconds: 400));
      expect(api.count('POST /databases/jobs/j1/cancel'), 1);
      expect(api.lastBody('POST')['window'], 'clean');

      notifier.applyJob(_job(cancelling: true));
      await tester.pump();
      expect(find.text('Cancelando...'), findsOne);
      expect(find.text('Cancelar'), findsNothing);

      notifier.applyJob(
        _job(
          status: 'cancelled',
          message: 'Cancelado por Ana',
          finishedAt: '2026-12-01T10:01:00Z',
        ),
      );
      await tester.pump();
      expect(find.text('Cancelado por Ana'), findsOne);
      // Cancelar não conserta a falha de antes, nem conta como outra.
      expect(find.text('Último falhou'), findsOne);
      expect(_enabled(tester, 'Backup agora'), isTrue);
    });

    test('a confirmação da restauração diz o efeito do momento', () {
      DatabaseJobSnapshot job(String cancel) => DatabaseJobSnapshot.tryFromJson(
        _job(kind: 'restore', cancel: cancel),
      )!;
      expect(
        describeDatabaseJobCancel(job('clean')).message,
        contains('Nenhum banco que já existia foi alterado'),
      );
      expect(
        describeDatabaseJobCancel(job('puts_back')).message,
        allOf(contains('devolve o que ele tinha antes'), contains('erp')),
      );
      expect(job('closed').canCancel, isFalse);
    });

    testWidgets('diz quando sai o próximo backup e o que falta sem destino', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /databases': (_) => <Object>[
          _conn(nextBackupAt: '2020-01-01T00:00:00Z'),
          _conn(id: 2, name: 'Loja', storageId: null),
        ],
      });
      await _pump(
        tester,
        _container(api),
        const DatabasesBackupTab(),
        size: const Size(360, 2600),
        scroll: false,
      );
      await tester.pumpAndSettle();
      expect(find.text('Nos próximos minutos'), findsOneWidget);
      expect(find.text('Escolher destino'), findsOneWidget);
      expect(tester.takeException(), isNull);
    });
  });

  group('Formulário do banco', () {
    DatabaseConnectionResponse existing(Map<String, dynamic> json) =>
        DatabaseConnectionResponse.fromJson(json);

    testWidgets(
      'editar sem a lista de destinos preserva destino, agenda e agente',
      (tester) async {
        final api = _FakeApi(<String, _Reply>{
          'GET /storages': (_) => throw StateError('sem resposta'),
          'GET /databases/agents': (_) => throw StateError('sem resposta'),
          'PUT /databases/1': (_) => _conn(),
        });
        await _pump(
          tester,
          _container(api),
          DatabaseConnectionFormBody(existing: existing(_conn(viaProbeId: 5))),
          size: const Size(360, 2400),
        );
        await tester.pumpAndSettle();
        expect(find.text('NAS do escritório'), findsOneWidget);
        expect(find.text('Agente filial'), findsOneWidget);

        await _tapText(tester, 'Salvar conexão');
        await tester.pumpAndSettle();
        final sent = api.lastBody('PUT');
        expect(sent['storageDestinationId'], 3);
        expect(sent['backupEnabled'], isTrue);
        expect(sent['viaProbeId'], 5);
        expect(tester.takeException(), isNull);
      },
    );

    testWidgets('nenhum banco marcado não vira "todos os bancos" em silêncio', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'PUT /databases/1': (_) => _conn(),
      });
      await _pump(
        tester,
        _container(api),
        DatabaseConnectionFormBody(
          existing: existing(_conn(databases: <String>['erp'])),
        ),
        size: const Size(360, 2400),
      );
      await tester.pumpAndSettle();
      await _tapText(tester, 'erp');
      await tester.pump();
      await _tapText(tester, 'Salvar conexão');
      await tester.pumpAndSettle();
      expect(find.textContaining('Escolha ao menos um banco'), findsOneWidget);
      expect(api.requests.where((r) => r.method == 'PUT'), isEmpty);
    });

    testWidgets('porta inválida é apontada e não vira a porta padrão', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'PUT /databases/1': (_) => _conn(),
      });
      await _pump(
        tester,
        _container(api),
        DatabaseConnectionFormBody(existing: existing(_conn())),
        size: const Size(360, 2400),
      );
      await tester.pumpAndSettle();
      await tester.enterText(find.widgetWithText(TextField, 'Porta'), '99999');
      await tester.pump();
      await _tapText(tester, 'Salvar conexão');
      await tester.pumpAndSettle();
      expect(find.text('De 1 a 65535'), findsOneWidget);
      expect(api.requests.where((r) => r.method == 'PUT'), isEmpty);
    });

    testWidgets('novo teste que falha tira o "Conectado" anterior', (
      tester,
    ) async {
      var ok = true;
      final api = _FakeApi(<String, _Reply>{
        'POST /databases/probe': (_) => ok
            ? <String, dynamic>{
                'latencyMs': 3,
                'version': '16',
                'databases': <String>['erp'],
              }
            : throw StateError('senha recusada'),
      });
      await _pump(
        tester,
        _container(api),
        DatabaseConnectionFormBody(existing: existing(_conn())),
        size: const Size(360, 2400),
      );
      await tester.pumpAndSettle();
      await _tapText(tester, 'Testar e listar bancos');
      await tester.pumpAndSettle();
      expect(find.textContaining('Conectado'), findsOneWidget);
      ok = false;
      await _tapText(tester, 'Testar e listar bancos');
      await tester.pumpAndSettle();
      expect(find.textContaining('senha recusada'), findsOneWidget);
      expect(find.textContaining('Conectado'), findsNothing);
    });
  });

  group('Restaurar banco', () {
    Future<ProviderContainer> open(
      WidgetTester tester,
      _FakeApi api, {
      int sourceConnectionId = 1,
      String sourceDatabaseName = 'erp',
    }) async {
      final container = _container(api);
      await _pump(
        tester,
        container,
        Builder(
          builder: (context) => TextButton(
            onPressed: () => showDatabaseRestoreDialog(
              context,
              backupId: 8,
              sourceDatabaseName: sourceDatabaseName,
              sourceConnectionId: sourceConnectionId,
              sourceEngine: 'postgres',
            ),
            child: const Text('abrir'),
          ),
        ),
      );
      await tester.tap(find.text('abrir'));
      await tester.pumpAndSettle();
      return container;
    }

    testWidgets('origem ausente: não escolhe outro servidor sozinho', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /databases': (_) => <Object>[_conn(id: 2, name: 'Outro servidor')],
      });
      await open(tester, api, sourceConnectionId: 99);
      await tester.tap(find.text('Substituir atual'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField).last, 'erp');
      await tester.pumpAndSettle();
      expect(_enabled(tester, 'Substituir banco'), isFalse);
    });

    testWidgets('substituir diz o servidor, a perda e que não há cópia', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /databases': (_) => <Object>[_conn()],
      });
      await open(tester, api);
      await tester.tap(find.text('Substituir atual'));
      await tester.pumpAndSettle();
      expect(find.textContaining('erp em ERP (10.0.0.1:5432)'), findsOneWidget);
      expect(find.textContaining('não é guardado antes'), findsOneWidget);
      expect(find.textContaining('volta a ficar como estava'), findsOneWidget);
      expect(tester.takeException(), isNull);
    });

    testWidgets('nome inválido é apontado antes de enviar', (tester) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /databases': (_) => <Object>[_conn()],
      });
      await open(tester, api);
      await tester.enterText(find.byType(TextField).last, '1 banco');
      await tester.pump();
      expect(find.textContaining('Comece com uma letra'), findsOneWidget);
      expect(_enabled(tester, 'Restaurar agora'), isFalse);
    });

    testWidgets(
      'o banco que sumiu volta com o nome que o servidor já aceitou',
      (tester) async {
        final api = _FakeApi(<String, _Reply>{
          'GET /databases': (_) => <Object>[_conn()],
        });
        await open(tester, api, sourceDatabaseName: 'erp.2026');
        final name = find.byType(TextField).last;
        await tester.enterText(name, 'outro.2026');
        await tester.pump();
        expect(_enabled(tester, 'Restaurar agora'), isFalse);
        await tester.enterText(name, 'erp.2026');
        await tester.pump();
        expect(_enabled(tester, 'Restaurar agora'), isTrue);
      },
    );

    testWidgets('cancelada com sobra no servidor não diz que está tudo certo', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /databases': (_) => <Object>[_conn()],
        'POST /databases/backups/8/restore': (_) => _job(kind: 'restore'),
      });
      final container = await open(tester, api);
      await _tapText(tester, 'Restaurar agora');
      await tester.pump(const Duration(milliseconds: 50));
      container
          .read(databasesProvider.notifier)
          .applyJob(
            _job(
              kind: 'restore',
              status: 'cancelled',
              message: 'Cancelado por Ana. Apague-o à mão',
              finishedAt: '2026-12-01T10:01:00Z',
            ),
          );
      await tester.pumpAndSettle();
      expect(find.textContaining('Apague-o à mão'), findsOneWidget);
      expect(find.textContaining('nada ficou pela metade'), findsNothing);
      expect(find.textContaining('diz como o servidor ficou'), findsOneWidget);
    });

    testWidgets('falha explica o próximo passo e deixa tentar de novo', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /databases': (_) => <Object>[_conn()],
        'POST /databases/backups/8/restore': (_) => _job(kind: 'restore'),
      });
      final container = await open(tester, api);
      await _tapText(tester, 'Restaurar agora');
      await tester.pump(const Duration(milliseconds: 50));
      await tester.pump(const Duration(milliseconds: 50));
      expect(find.textContaining('Pode fechar esta janela'), findsOneWidget);
      // Um banco só: barra sem fração, e não parada em 0%.
      expect(
        tester
            .widget<LinearProgressIndicator>(
              find.byType(LinearProgressIndicator),
            )
            .value,
        isNull,
      );

      container
          .read(databasesProvider.notifier)
          .applyJob(
            _job(
              kind: 'restore',
              status: 'failed',
              message: 'sem permissão para criar banco',
              finishedAt: '2026-12-01T10:01:00Z',
            ),
          );
      await tester.pumpAndSettle();
      expect(
        find.textContaining('O banco atual não foi alterado'),
        findsOneWidget,
      );
      await tester.tap(find.text('Tentar de novo'));
      await tester.pumpAndSettle();
      expect(find.text('Restaurar agora'), findsOneWidget);
    });
  });

  group('Histórico de cópias', () {
    final connection = DatabaseConnectionResponse.fromJson(_conn());

    testWidgets('com o seletor aberto não mostra envio', (tester) async {
      final api = _FakeApi(<String, _Reply>{});
      await _pump(
        tester,
        _container(api),
        DatabaseBackupHistoryBody(
          connection: connection,
          pickFile: () => Completer<({String name, Uint8List bytes})?>().future,
        ),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.text('Importar cópia'));
      await tester.pump();
      expect(find.textContaining('Importando'), findsNothing);
    });

    testWidgets('mostra avisos, destino excluído e carrega aos poucos', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /databases/1/backups': (_) => <Object>[
          _backup(1),
          _backup(2, storageId: null),
          for (var i = 3; i <= 40; i++) _backup(i),
        ],
      });
      await _pump(
        tester,
        _container(api),
        DatabaseBackupHistoryBody(connection: connection),
      );
      await tester.pumpAndSettle();
      expect(find.text('A tabela x ficou de fora'), findsOneWidget);
      expect(find.textContaining('destino desta cópia foi'), findsOneWidget);
      expect(find.text('Restaurar'), findsNWidgets(29));
      await _tapText(tester, 'Mostrar mais (10 restantes)');
      await tester.pumpAndSettle();
      expect(find.text('Restaurar'), findsNWidgets(39));
      expect(tester.takeException(), isNull);
    });

    testWidgets('backup que termina com o histórico aberto entra na lista', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{});
      final container = _container(api);
      await _pump(
        tester,
        container,
        DatabaseBackupHistoryBody(connection: connection),
      );
      await tester.pumpAndSettle();
      expect(api.count('GET /databases/1/backups'), 1);
      container
          .read(databasesProvider.notifier)
          .applyJob(
            _job(status: 'success', finishedAt: '2026-12-01T10:00:01Z'),
          );
      await tester.pumpAndSettle();
      expect(api.count('GET /databases/1/backups'), 2);
      // A restauração no MySQL guarda uma cópia do conteúdo de antes.
      container
          .read(databasesProvider.notifier)
          .applyJob(
            _job(
              id: 'r1',
              kind: 'restore',
              status: 'success',
              finishedAt: '2026-12-01T10:10:00Z',
            ),
          );
      await tester.pumpAndSettle();
      expect(api.count('GET /databases/1/backups'), 3);
    });
  });

  group('Destinos', () {
    StorageDestinationDetail detail(
      String provider,
      Map<String, dynamic> config,
      List<String> secrets,
    ) => StorageDestinationDetail(
      id: 4,
      name: 'Cofre',
      provider: provider,
      config: config,
      secretsSet: secrets,
    );

    testWidgets('teste recusado não troca a identidade SSH fixada', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'POST /storages/test': (_) => <String, dynamic>{
          'ok': false,
          'message': 'A identidade do servidor SFTP mudou',
          'hostKeyFingerprint': 'SHA256:intruso',
        },
        'PUT /storages/4': (_) => <String, dynamic>{'id': 4, 'name': 'Cofre'},
      });
      await _pump(
        tester,
        _container(api),
        StorageFormBody(
          existing: detail(
            'sftp',
            <String, dynamic>{
              'host': 'nas',
              'port': 22,
              'username': 'bkp',
              'hostKeyFingerprint': 'SHA256:conhecido',
            },
            <String>['password'],
          ),
        ),
      );
      await tester.pumpAndSettle();
      await _tapText(tester, 'Testar conexão');
      await tester.pumpAndSettle();
      expect(find.textContaining('SHA256:intruso'), findsNothing);
      await _tapText(tester, 'Salvar mesmo assim');
      await tester.pumpAndSettle();
      final config = api.lastBody('PUT')['config'] as Map<String, dynamic>;
      expect(config['hostKeyFingerprint'], 'SHA256:conhecido');
      expect(tester.takeException(), isNull);
    });

    testWidgets('trocar o servidor SFTP pede a senha de novo', (tester) async {
      final api = _FakeApi(<String, _Reply>{});
      await _pump(
        tester,
        _container(api),
        StorageFormBody(
          existing: detail(
            'sftp',
            <String, dynamic>{'host': 'nas', 'port': 22, 'username': 'bkp'},
            <String>['password'],
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(
        find.textContaining('deixe em branco para manter'),
        findsOneWidget,
      );
      await tester.enterText(
        find.widgetWithText(TextField, 'Host SFTP / SSH'),
        'outro',
      );
      await tester.pumpAndSettle();
      expect(find.textContaining('informe a senha dele'), findsOneWidget);
      expect(find.textContaining('deixe em branco para manter'), findsNothing);
    });

    testWidgets('editar mantém as opções que a tela não mostra', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'PUT /storages/4': (_) => <String, dynamic>{'id': 4, 'name': 'Cofre'},
      });
      await _pump(
        tester,
        _container(api),
        StorageFormBody(
          existing: detail(
            'minio',
            <String, dynamic>{
              'endpoint': 'https://minio.local',
              'bucket': 'b',
              'accessKeyId': 'k',
              'forcePathStyle': false,
            },
            <String>['secretAccessKey'],
          ),
        ),
      );
      await tester.pumpAndSettle();
      await _tapText(tester, 'Salvar destino');
      await tester.pumpAndSettle();
      final config = api.lastBody('PUT')['config'] as Map<String, dynamic>;
      expect(config['forcePathStyle'], isFalse);
      expect(config.containsKey('secretAccessKey'), isFalse);
    });

    testWidgets('campo obrigatório que falta é dito sem ir ao servidor', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{});
      await _pump(tester, _container(api), const StorageFormBody());
      await tester.pumpAndSettle();
      await tester.tap(find.text('SFTP'));
      await tester.pump();
      await _tapText(tester, 'Testar conexão');
      await tester.pump();
      expect(find.text('Informe o host do servidor SFTP.'), findsOneWidget);
      expect(api.requests.where((r) => r.method == 'POST'), isEmpty);
    });

    testWidgets('falha ao apagar arquivo aparece e a lista continua', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /storages/4/browse': (_) => <String, dynamic>{
          'path': '',
          'objects': <Object>[
            <String, dynamic>{
              'key': 'a.sql.gz',
              'name': 'a.sql.gz',
              'size': null,
              'isDirectory': false,
            },
          ],
        },
        'DELETE /storages/4/objects': (_) => throw StateError('só leitura'),
      });
      await _pump(
        tester,
        _container(api),
        const StorageExplorerBody(
          storage: StorageDestinationResponse(
            id: 4,
            name: 'Cofre',
            provider: 'sftp',
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.textContaining('0 B'), findsNothing);
      await tester.tap(find.byTooltip('Apagar'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Apagar'));
      await tester.pumpAndSettle();
      expect(find.textContaining('só leitura'), findsOneWidget);
      expect(find.text('a.sql.gz'), findsOneWidget);
    });

    testWidgets('falha ao carregar não diz que não há destinos', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /storages': (_) => throw StateError('fora do ar'),
      });
      await _pump(
        tester,
        _container(api),
        const StoragesBackupTab(),
        scroll: false,
      );
      await tester.pumpAndSettle();
      expect(find.textContaining('fora do ar'), findsOneWidget);
      expect(find.text('Nenhum destino configurado'), findsNothing);
    });

    testWidgets('o card diz que o backup do NetMonitor usa o destino', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /storages': (_) => <Object>[
          <String, dynamic>{
            'id': 4,
            'name': 'Cofre',
            'provider': 'local',
            'target': '/data/storage',
          },
        ],
        'GET /backup/system': (_) => <String, dynamic>{
          'storageDestinationId': 4,
          'storageDestinationName': 'Cofre',
          'backupEnabled': true,
          'backupIntervalHours': 24,
          'backupRetention': 14,
        },
      });
      final container = _container(api);
      // Sem `await`: aqui o relógio só anda com o `pump`.
      unawaited(container.read(backupProvider.notifier).fetchPlan());
      await _pump(tester, container, const StoragesBackupTab(), scroll: false);
      await tester.pumpAndSettle();
      expect(find.text('Em uso'), findsOneWidget);
      expect(find.text('NetMonitor'), findsOneWidget);
      await _tapText(tester, 'Excluir');
      await tester.pumpAndSettle();
      expect(
        find.textContaining('usa este destino e também para'),
        findsOneWidget,
      );
      expect(tester.takeException(), isNull);
    });

    testWidgets('excluir recusado diz o motivo', (tester) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /storages': (_) => <Object>[
          <String, dynamic>{
            'id': 4,
            'name': 'Cofre',
            'provider': 'local',
            'target': '/data/storage',
          },
        ],
        'DELETE /storages/4': (_) => throw StateError('em uso agora'),
      });
      await _pump(
        tester,
        _container(api),
        const StoragesBackupTab(),
        scroll: false,
      );
      await tester.pumpAndSettle();
      await _tapText(tester, 'Excluir');
      await tester.pumpAndSettle();
      expect(find.textContaining('backup do NetMonitor'), findsOneWidget);
      await tester.tap(find.text('Excluir destino'));
      await tester.pumpAndSettle();
      expect(find.textContaining('em uso agora'), findsOneWidget);
      expect(find.text('Cofre'), findsOneWidget);
    });
  });
}
