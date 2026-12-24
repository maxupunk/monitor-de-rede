import 'dart:async';
import 'dart:typed_data';

import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/core/models/admin_models.dart';
import 'package:netmonitor_app/features/core/presentation/backup/backup_copies_sheet.dart';
import 'package:netmonitor_app/features/core/presentation/backup/backup_page.dart';
import 'package:netmonitor_app/features/core/presentation/backup/backup_plan_sheet.dart';
import 'package:netmonitor_app/features/core/presentation/backup/backup_restore_confirm.dart';
import 'package:netmonitor_app/features/core/providers/backup_provider.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

typedef _Reply = FutureOr<Object?> Function(RequestOptions options);

/// API falsa por `MÉTODO /caminho`; quem lança vira erro 500 com a mensagem.
class _FakeApi {
  _FakeApi(this.replies);

  final Map<String, _Reply> replies;
  final List<RequestOptions> requests = <RequestOptions>[];

  int count(String route) =>
      requests.where((r) => '${r.method} ${_path(r)}' == route).length;

  static String _path(RequestOptions r) =>
      Uri.parse(r.path).path.replaceFirst('/api', '');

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
            try {
              handler.resolve(
                Response<dynamic>(
                  requestOptions: options,
                  statusCode: 200,
                  data: await reply?.call(options) ?? <String, dynamic>{},
                ),
              );
            } on StateError catch (error) {
              handler.resolve(
                Response<dynamic>(
                  requestOptions: options,
                  statusCode: 500,
                  data: <String, dynamic>{'error': error.message},
                ),
              );
            }
          },
        ),
      ),
  );
}

Map<String, dynamic> _plan({
  int? storageId = 7,
  bool enabled = true,
  bool running = false,
  String? status,
  String? error,
}) => <String, dynamic>{
  'storageDestinationId': storageId,
  'storageDestinationName': storageId == null ? null : 'NAS do escritório',
  'backupEnabled': enabled,
  'backupIntervalHours': 12,
  'backupRetention': 30,
  'lastBackupAt': status == null ? null : '2026-12-01T03:00:00Z',
  'lastBackupStatus': status,
  'lastBackupError': error,
  'running': running,
};

ProviderContainer _container(_FakeApi api) {
  final container = ProviderContainer(
    overrides: <Override>[apiClientProvider.overrideWithValue(api.client)],
  );
  container.read(authProvider.notifier).state = const AuthState(
    token: 'token',
    user: AuthUser(
      id: 1,
      email: 'admin@local',
      fullName: 'Admin',
      role: UserRole.admin,
    ),
  );
  addTearDown(container.dispose);
  return container;
}

Future<void> _pump(
  WidgetTester tester,
  ProviderContainer container,
  Widget child, {
  Size size = const Size(360, 900),
  bool scroll = true,
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(
    UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: AppTheme.light(),
        home: Scaffold(
          body: scroll ? SingleChildScrollView(child: child) : child,
        ),
      ),
    ),
  );
}

FilledButton _button(WidgetTester tester, String label) =>
    tester.widget<FilledButton>(
      find.ancestor(
        of: find.text(label),
        matching: find.bySubtype<FilledButton>(),
      ),
    );

void main() {
  group('Plano de backup', () {
    testWidgets(
      'destinos que não carregaram não apagam o destino nem desligam o backup',
      (tester) async {
        final api = _FakeApi(<String, _Reply>{
          'GET /backup/system': (_) => _plan(),
          'GET /storages': (_) => throw StateError('banco ocupado'),
          'PUT /backup/system': (o) => o.data,
        });
        final container = _container(api);
        await _pump(
          tester,
          container,
          BackupPlanSheetBody(plan: SystemBackupPlan.fromJson(_plan())),
        );
        await tester.pumpAndSettle();

        expect(find.textContaining('banco ocupado'), findsOneWidget);
        expect(find.text('NAS do escritório'), findsOneWidget);

        await tester.tap(find.text('Salvar plano'));
        await tester.pumpAndSettle();

        final sent =
            api.requests.lastWhere((r) => r.method == 'PUT').data
                as Map<String, dynamic>;
        expect(sent['storageDestinationId'], 7);
        expect(sent['backupEnabled'], isTrue);
        expect(sent['backupIntervalHours'], 12);
        expect(sent['backupRetention'], 30);
      },
    );

    testWidgets('destino criado em outra aba aparece ao abrir o plano', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /backup/system': (_) => _plan(storageId: null, enabled: false),
        'GET /storages': (_) => <Map<String, dynamic>>[
          <String, dynamic>{'id': 9, 'name': 'Novo NAS', 'provider': 'sftp'},
        ],
      });
      await _pump(
        tester,
        _container(api),
        BackupPlanSheetBody(
          plan: SystemBackupPlan.fromJson(
            _plan(storageId: null, enabled: false),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('Novo NAS (sftp)'), findsOneWidget);
    });

    testWidgets('intervalo inválido é apontado no campo e não vira padrão', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /backup/system': (_) => _plan(),
        'GET /storages': (_) => const <Object>[],
      });
      await _pump(
        tester,
        _container(api),
        BackupPlanSheetBody(plan: SystemBackupPlan.fromJson(_plan())),
      );
      await tester.pumpAndSettle();
      await tester.enterText(
        find.widgetWithText(TextField, 'Fazer a cada (horas)'),
        '900',
      );
      await tester.pump();
      expect(find.text('De 1 a 720 horas'), findsOneWidget);
      expect(_button(tester, 'Salvar plano').onPressed, isNull);
    });

    testWidgets('erro ao salvar aparece dentro do formulário', (tester) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /backup/system': (_) => _plan(),
        'GET /storages': (_) => const <Object>[],
        'PUT /backup/system': (_) => throw StateError('destino sumiu'),
      });
      await _pump(
        tester,
        _container(api),
        BackupPlanSheetBody(plan: SystemBackupPlan.fromJson(_plan())),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.text('Salvar plano'));
      await tester.pumpAndSettle();
      expect(
        find.descendant(
          of: find.byType(BackupPlanSheetBody),
          matching: find.textContaining('destino sumiu'),
        ),
        findsOneWidget,
      );
      expect(_button(tester, 'Salvar plano').onPressed, isNotNull);
    });
  });

  group('Aba do sistema', () {
    testWidgets(
      'backup agendado em andamento bloqueia o botão e esconde o erro antigo',
      (tester) async {
        final api = _FakeApi(<String, _Reply>{
          'GET /backup/system': (_) =>
              _plan(running: true, status: 'failed', error: 'disco cheio'),
          'GET /storages': (_) => const <Object>[],
        });
        await _pump(tester, _container(api), const BackupPage(), scroll: false);
        await tester.pump(const Duration(milliseconds: 100));
        await tester.pump(const Duration(milliseconds: 100));

        expect(find.text('Em andamento'), findsOneWidget);
        expect(find.textContaining('disco cheio'), findsNothing);
        expect(_button(tester, 'Fazendo backup...').onPressed, isNull);
      },
    );

    testWidgets('a cópia em andamento pode ser cancelada, até o agendado', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'GET /backup/system': (_) => _plan(status: 'success'),
        'GET /storages': (_) => const <Object>[],
      });
      final container = _container(api);
      Map<String, dynamic> run({bool running = true, bool stopping = false}) =>
          <String, dynamic>{
            'id': 'r1',
            'running': running,
            'cancellable': running,
            'cancelling': stopping,
          };
      await _pump(
        tester,
        container,
        const BackupPage(),
        size: const Size(1200, 1600),
        scroll: false,
      );
      await tester.pump(const Duration(milliseconds: 100));
      await tester.pump(const Duration(milliseconds: 100));
      expect(find.text('Cancelar backup'), findsNothing);

      final notifier = container.read(backupProvider.notifier);
      notifier.applyRun(run());
      await tester.pump();
      await tester.tap(find.text('Cancelar backup'));
      await tester.pump(const Duration(milliseconds: 400));
      await tester.tap(find.text('Cancelar backup').last);
      await tester.pump(const Duration(milliseconds: 400));
      expect(api.count('POST /backup/system/run/r1/cancel'), 1);

      notifier.applyRun(run(stopping: true));
      await tester.pump();
      expect(find.text('Cancelando...'), findsOneWidget);
      expect(find.text('Cancelar backup'), findsNothing);

      notifier.applyRun(run(running: false));
      await tester.pump();
      expect(_button(tester, 'Fazer backup agora').onPressed, isNotNull);
    });

    testWidgets(
      'plano que não carregou mostra o erro uma vez e não deixa configurar',
      (tester) async {
        final api = _FakeApi(<String, _Reply>{
          'GET /backup/system': (_) => throw StateError('sem conexão'),
        });
        await _pump(
          tester,
          _container(api),
          const BackupPage(),
          size: const Size(1200, 1600),
          scroll: false,
        );
        await tester.pumpAndSettle();

        expect(find.textContaining('sem conexão'), findsOneWidget);
        expect(find.text('Tentar novamente'), findsOneWidget);
        final configure = tester.widget<OutlinedButton>(
          find.ancestor(
            of: find.text('Configurar plano'),
            matching: find.bySubtype<OutlinedButton>(),
          ),
        );
        expect(configure.onPressed, isNull);
      },
    );
  });

  test('reconectar o SSE relê o plano que ficou em andamento', () async {
    var running = true;
    final api = _FakeApi(<String, _Reply>{
      'GET /backup/system': (_) => _plan(running: running, status: 'success'),
      'GET /storages': (_) => const <Object>[],
    });
    final container = _container(api);
    await container.read(backupProvider.notifier).fetchPlan();
    expect(container.read(backupProvider).backupRunning, isTrue);

    running = false;
    container
        .read(sseServiceProvider.notifier)
        .dispatchForTest(
          const SseEvent(
            type: 'stream:connected',
            data: <String, dynamic>{},
            timestamp: '2026-12-01T03:00:00Z',
          ),
        );
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(container.read(backupProvider).backupRunning, isFalse);
  });

  test(
    'backup, prévia e restauração esperam mais que os 15 s padrão',
    () async {
      final api = _FakeApi(<String, _Reply>{});
      final notifier = _container(api).read(backupProvider.notifier);
      await notifier.runNow();
      await notifier.previewCopy(1, 'k');
      await notifier.restoreCopy(1, 'k');
      for (final request in api.requests.where((r) => r.method == 'POST')) {
        expect(
          request.receiveTimeout,
          greaterThan(const Duration(minutes: 5)),
          reason: request.path,
        );
      }
    },
  );

  group('Restauração', () {
    Future<Future<bool>> openConfirm(
      WidgetTester tester,
      String scope, {
      bool safetyCopy = false,
    }) async {
      late Future<bool> result;
      await _pump(
        tester,
        _container(_FakeApi(<String, _Reply>{})),
        Builder(
          builder: (context) => TextButton(
            onPressed: () => result = confirmBackupRestore(
              context: context,
              counts: BackupCountsResponse(
                scope: scope,
                tables: const <BackupTableCount>[],
                totalRows: 10,
              ),
              source: 'copia.json.gz',
              safetyCopy: safetyCopy,
              warnings: const <String>['Feita por uma versão mais nova'],
            ),
            child: const Text('abrir'),
          ),
        ),
      );
      await tester.tap(find.text('abrir'));
      await tester.pumpAndSettle();
      return result;
    }

    testWidgets(
      'configurações: diz o que some, o que fica e que não há cópia',
      (tester) async {
        final result = await openConfirm(tester, 'config');
        expect(find.textContaining('histórico ligado a eles'), findsOneWidget);
        // Elas ficam: o servidor só as desliga se citarem outro equipamento.
        expect(find.textContaining('tarefas agendadas'), findsNothing);
        expect(find.textContaining('Usuários e senhas'), findsOneWidget);
        expect(find.textContaining('não é copiado antes'), findsOneWidget);
        expect(find.text('Feita por uma versão mais nova'), findsOneWidget);
        await tester.tap(find.text('Restaurar agora'));
        await tester.pumpAndSettle();
        expect(await result, isTrue);
        expect(tester.takeException(), isNull);
      },
    );

    testWidgets('banco completo só segue com a palavra digitada', (
      tester,
    ) async {
      await openConfirm(tester, 'full');
      expect(_button(tester, 'Restaurar agora').onPressed, isNull);
      await tester.enterText(find.byType(TextField), 'restaurar');
      await tester.pump();
      expect(_button(tester, 'Restaurar agora').onPressed, isNotNull);
      expect(tester.takeException(), isNull);
    });

    testWidgets('com destino no plano, diz por onde se volta atrás', (
      tester,
    ) async {
      await openConfirm(tester, 'config', safetyCopy: true);
      expect(find.textContaining('por ela que se volta atrás'), findsOneWidget);
      expect(find.textContaining('não é copiado antes'), findsNothing);
    });

    test('restaurar guarda onde ficou a cópia anterior e os avisos', () async {
      final api = _FakeApi(<String, _Reply>{
        'POST /backup/system/copies/restore': (_) => <String, dynamic>{
          'scope': 'config',
          'tables': const <Object>[],
          'totalRows': 1,
          'safetyCopy': 'netmonitor-backup-antes.json',
          'warnings': <String>['Tabela x não veio no arquivo'],
        },
      });
      final container = _container(api);
      await container.read(backupProvider.notifier).restoreCopy(7, 'k');
      final notes = container.read(backupProvider).restoreNotes;
      expect(notes.first, contains('netmonitor-backup-antes.json'));
      expect(notes.last, 'Tabela x não veio no arquivo');
    });

    testWidgets('falha ao listar cópias permite tentar de novo', (
      tester,
    ) async {
      var fail = true;
      final api = _FakeApi(<String, _Reply>{
        'GET /backup/system/copies': (_) => fail
            ? throw StateError('SFTP fora do ar')
            : <Map<String, dynamic>>[
                <String, dynamic>{
                  'key': 'netmonitor-backups/a.json.gz',
                  'name': 'a.json.gz',
                  'size': 1024,
                  'lastModified': '2026-12-01T03:00:00Z',
                  'sameInstallation': false,
                },
              ],
      });
      await _pump(
        tester,
        _container(api),
        const BackupCopiesSheetBody(storageId: 7),
      );
      await tester.pumpAndSettle();
      expect(find.textContaining('SFTP fora do ar'), findsOneWidget);

      fail = false;
      await tester.tap(find.text('Tentar novamente'));
      await tester.pumpAndSettle();
      expect(find.textContaining('a.json.gz'), findsOneWidget);
      expect(find.text('De outro NetMonitor'), findsOneWidget);
      expect(api.count('GET /backup/system/copies'), 2);
      expect(tester.takeException(), isNull);
    });

    testWidgets('a prévia do arquivo diz quando e por qual versão foi feito', (
      tester,
    ) async {
      final api = _FakeApi(<String, _Reply>{
        'POST /backup/preview': (_) => <String, dynamic>{
          'scope': 'config',
          'tables': const <Object>[],
          'totalRows': 3,
          'warnings': const <Object>[],
          'appVersion': 'v1.0.9',
          'generatedAt': '2026-12-01T12:00:00Z',
        },
      });
      final container = _container(api);
      await _pump(tester, container, BackupFileRestoreCard(onRestored: (_) {}));
      // Sem `await`: aqui o relógio só anda com o `pump`.
      final preview = container
          .read(backupProvider.notifier)
          .previewUploadedFile(Uint8List(2), 'a.json');
      await tester.pumpAndSettle();
      expect(await preview, isTrue);
      expect(find.textContaining('Feito em'), findsOneWidget);
      expect(find.textContaining('versão v1.0.9'), findsOneWidget);
      container.read(backupProvider.notifier).clearPendingFile();
      expect(container.read(backupProvider).pendingOrigin, isNull);
    });

    testWidgets(
      'arquivo enviado não parece concluído enquanto o servidor aplica',
      (tester) async {
        final api = _FakeApi(<String, _Reply>{
          'POST /backup/preview': (_) => Completer<Object?>().future,
        });
        final container = _container(api);
        await _pump(
          tester,
          container,
          BackupFileRestoreCard(onRestored: (_) {}),
        );
        container.read(backupProvider.notifier).state = const BackupState(
          upload: BackupUploadProgress(
            phase: 'restore',
            sentBytes: 100,
            totalBytes: 100,
          ),
        );
        await tester.pump();
        expect(find.textContaining('Restaurando no servidor'), findsOneWidget);
        expect(
          tester
              .widget<LinearProgressIndicator>(
                find.byType(LinearProgressIndicator),
              )
              .value,
          isNull,
        );
      },
    );
  });
}
