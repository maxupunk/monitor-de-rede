import 'dart:async';

import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/servers/models/database_models.dart';
import 'package:netmonitor_app/features/servers/providers/databases_provider.dart';
import 'package:netmonitor_app/features/servers/providers/storages_provider.dart';
import 'package:netmonitor_app/features/servers/utils/database_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/databases_backup_tab.dart';
import 'package:netmonitor_app/shared/widgets/nested_panel.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

DatabaseConnectionResponse _conn({
  int id = 1,
  String host = '172.18.0.5',
  int port = 5432,
  String? status,
  String? error,
  String? lastBackupAt = '2026-11-26T03:00:00Z',
  String? updatedAt = '2026-11-26T02:00:00Z',
  String? addressVerifiedAt,
  String addressAdvice = 'none',
  DatabaseContainerLink? container,
  int? viaProbeId,
}) {
  return DatabaseConnectionResponse(
    id: id,
    name: 'ERP',
    engine: 'postgres',
    host: host,
    port: port,
    username: 'postgres',
    passwordSet: true,
    sslMode: 'prefer',
    databases: const <String>[],
    storageDestinationId: 1,
    storageDestinationName: 'backups-local',
    viaProbeId: viaProbeId,
    backupEnabled: true,
    backupIntervalHours: 24,
    backupRetention: 7,
    lastBackupAt: lastBackupAt,
    lastBackupStatus: status,
    lastBackupError: error,
    container: container,
    addressVerifiedAt: addressVerifiedAt,
    addressAdvice: addressAdvice,
    updatedAt: updatedAt,
  );
}

DatabaseContainer _container(
  String name, {
  String engine = 'postgres',
  int? probeId,
  int port = 5432,
  bool running = true,
  int? existing,
}) {
  return DatabaseContainer(
    hostKey: 'agent-1',
    hostName: 'central',
    probeId: probeId,
    containerId: '$name-id',
    containerName: name,
    image: '$engine:16',
    engine: engine,
    running: running,
    port: port,
    existingConnectionId: existing,
  );
}

const _link = DatabaseContainerLink(hostKey: 'agent-1', name: 'erp-db-1');

class _NoopStoragesNotifier extends StoragesNotifier {
  @override
  StoragesState build() => const StoragesState(loaded: true);

  @override
  Future<bool> fetchStorages() async => true;
}

class _FakeDatabasesNotifier extends DatabasesNotifier {
  _FakeDatabasesNotifier({required this.initialConnections, this.onFollow});

  final List<DatabaseConnectionResponse> initialConnections;
  final Future<DatabaseConnectionResponse> Function(int id)? onFollow;
  final List<int> backupCalls = <int>[];
  int followCalls = 0;

  @override
  DatabasesState build() =>
      DatabasesState(loaded: true, connections: initialConnections);

  @override
  Future<bool> fetchConnections() async => true;

  @override
  Future<DatabaseConnectionResponse> followContainer(int id) async {
    followCalls++;
    final saved = await onFollow!(id);
    state = state.copyWith(
      connections: <DatabaseConnectionResponse>[
        for (final c in state.connections)
          if (c.id == saved.id) saved else c,
      ],
    );
    return saved;
  }

  @override
  Future<DatabaseJobSnapshot?> runBackup(int id) async {
    backupCalls.add(id);
    return null;
  }
}

Widget _wrapTab(_FakeDatabasesNotifier notifier) {
  return ProviderScope(
    overrides: <Override>[
      databasesProvider.overrideWith(() => notifier),
      storagesProvider.overrideWith(_NoopStoragesNotifier.new),
    ],
    child: MaterialApp(
      theme: AppTheme.dark(),
      home: const Scaffold(body: DatabasesBackupTab()),
    ),
  );
}

Future<void> _pumpTab(
  WidgetTester tester,
  _FakeDatabasesNotifier notifier,
) async {
  tester.view.physicalSize = const Size(1280, 1024);
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(_wrapTab(notifier));
  await tester.pumpAndSettle();
}

void main() {
  group('Conexão que acompanha o contêiner', () {
    test('o vínculo, addressAdvice e addressVerifiedAt vêm da API', () {
      for (final advice in <String>[
        'none',
        'link_container',
        'follow_container',
        'verified',
      ]) {
        final parsed = DatabaseConnectionResponse.fromJson(<String, dynamic>{
          'id': 3,
          'name': 'ERP',
          'addressAdvice': advice,
          'addressVerifiedAt': '2026-12-21T10:45:00Z',
          'container': <String, dynamic>{
            'hostKey': 'agent-1',
            'name': 'erp-db-1',
            'project': 'erp',
            'service': 'db',
          },
          'containerHostName': 'central',
        });
        expect(parsed.addressAdvice, advice);
        expect(parsed.addressVerifiedAt, '2026-12-21T10:45:00Z');
        expect(parsed.container?.name, 'erp-db-1');
        expect(parsed.container?.service, 'db');
        expect(parsed.containerHostName, 'central');
      }

      final fallback = DatabaseConnectionResponse.fromJson(<String, dynamic>{
        'id': 4,
      });
      expect(fallback.container, isNull);
      expect(fallback.addressAdvice, 'none');
      expect(fallback.addressVerifiedAt, isNull);

      final input = DatabaseConnectionInput(
        name: 'ERP',
        engine: 'postgres',
        host: 'erp-db-1',
        port: 5432,
        username: 'postgres',
        sslMode: 'prefer',
        databases: const <String>[],
        backupEnabled: false,
        backupIntervalHours: 24,
        backupRetention: 7,
        container: _link,
      );
      expect(input.toJson()['container'], <String, dynamic>{
        'hostKey': 'agent-1',
        'name': 'erp-db-1',
        'project': null,
        'service': null,
      });
    });

    test('o contêiner já protegido é lido pelo campo que o backend manda', () {
      final container = DatabaseContainer.fromJson(<String, dynamic>{
        'hostKey': 'agent-1',
        'containerName': 'erp-db-1',
        'service': 'db',
        'port': 5432,
        'protectedConnectionId': 9,
        'protectedConnectionName': 'ERP',
      });
      expect(container.existingConnectionId, 9);
      expect(container.existingConnectionName, 'ERP');
      expect(container.service, 'db');
    });

    test(
      'resolveDatabaseAddressAdvice mapeia diretamente conn.addressAdvice',
      () {
        expect(
          resolveDatabaseAddressAdvice(_conn(addressAdvice: 'none')),
          DatabaseAddressAdvice.none,
        );
        expect(
          resolveDatabaseAddressAdvice(_conn(addressAdvice: 'link_container')),
          DatabaseAddressAdvice.linkContainer,
        );
        expect(
          resolveDatabaseAddressAdvice(
            _conn(addressAdvice: 'follow_container'),
          ),
          DatabaseAddressAdvice.followContainer,
        );
        expect(
          resolveDatabaseAddressAdvice(_conn(addressAdvice: 'verified')),
          DatabaseAddressAdvice.addressResolved,
        );
        expect(
          resolveDatabaseAddressAdvice(
            _conn(addressAdvice: 'unexpected_value'),
          ),
          DatabaseAddressAdvice.none,
        );
      },
    );

    test(
      'formatDatabaseVerifiedTime e mensagem de confirmação usam HH:MM local com fallback seguro',
      () {
        const verifiedIso = '2026-12-21T14:07:00Z';
        final local = DateTime.parse(verifiedIso).toLocal();
        final expectedHhMm =
            '${local.hour.toString().padLeft(2, '0')}:'
            '${local.minute.toString().padLeft(2, '0')}';

        expect(formatDatabaseVerifiedTime(verifiedIso), expectedHhMm);
        expect(formatDatabaseVerifiedTime(null), isNull);
        expect(formatDatabaseVerifiedTime(''), isNull);
        expect(formatDatabaseVerifiedTime('not-a-date'), isNull);

        expect(
          formatDatabaseAddressVerifiedMessage(
            _conn(
              host: '172.19.0.2',
              port: 5432,
              addressAdvice: 'verified',
              addressVerifiedAt: verifiedIso,
            ),
          ),
          'Endereço confirmado (172.19.0.2:5432) às $expectedHhMm. Faça um backup para confirmar.',
        );
        expect(
          formatDatabaseAddressVerifiedMessage(
            _conn(
              host: '172.19.0.2',
              port: 5432,
              addressAdvice: 'verified',
              addressVerifiedAt: null,
            ),
          ),
          'Endereço confirmado (172.19.0.2:5432). Faça um backup para confirmar.',
        );
      },
    );

    test('endereço verificado após falha oculta banner SSE de falha antiga', () {
      const oldIpError =
          'Ponte pelo agente srv-hostinger: O agente não conectou em 172.19.0.7:5432: Connection refused (os error 111)';
      final verifiedConn = _conn(
        host: '172.19.0.7',
        port: 5432,
        status: 'failed',
        error: oldIpError,
        container: _link,
        lastBackupAt: '2026-12-19T17:50:00Z',
        updatedAt: '2026-12-19T17:45:00Z',
        addressVerifiedAt: '2026-12-19T17:55:00Z',
        addressAdvice: 'verified',
      );
      const staleFailedJob = DatabaseJobSnapshot(
        id: 'job-old',
        kind: 'backup',
        connectionId: 1,
        stage: 'Falhou',
        rows: 0,
        bytes: 0,
        databasesDone: 0,
        databasesTotal: 1,
        status: 'failed',
        message: oldIpError,
        startedAt: '2026-12-19T17:50:00Z',
        finishedAt: '2026-12-19T17:50:02Z',
      );

      final pres = resolveDatabaseBackupCardPresentation(
        verifiedConn,
        staleFailedJob,
      );
      expect(pres.showBackupJobBanner, isFalse);
      expect(pres.showLastBackupError, isTrue);
      expect(
        resolveDatabaseAddressAdvice(verifiedConn),
        DatabaseAddressAdvice.addressResolved,
      );
    });

    test('os contêineres mais prováveis vêm primeiro, sem os já usados', () {
      final ranked =
          rankContainersForConnection(_conn(viaProbeId: 7), <DatabaseContainer>[
            _container('outro-agente'),
            _container('mysql', engine: 'mysql', probeId: 7),
            _container('mesma-rota', probeId: 7),
            _container('parado', probeId: 7, running: false),
            _container('de-outra-conexao', probeId: 7, existing: 2),
          ]);
      expect(ranked.map((c) => c.containerName), <String>[
        'mesma-rota',
        'parado',
        'outro-agente',
      ]);
    });
  });

  group('DatabasesBackupTab — endereço confirmado e proteção de clique duplo', () {
    testWidgets(
      'addressAdvice verified oculta "Reencontrar endereço", exibe painel verde e recolhe erro antigo',
      (tester) async {
        const verifiedIso = '2026-12-21T14:07:00Z';
        const oldError =
            'O agente não conectou em 172.19.0.7:5432: Connection refused';
        final expectedTime = formatDatabaseVerifiedTime(verifiedIso)!;

        final notifier = _FakeDatabasesNotifier(
          initialConnections: <DatabaseConnectionResponse>[
            _conn(
              host: '172.19.0.2',
              port: 5432,
              status: 'failed',
              error: oldError,
              container: _link,
              addressVerifiedAt: verifiedIso,
              addressAdvice: 'verified',
            ),
          ],
        );

        await _pumpTab(tester, notifier);

        expect(find.text('Reencontrar endereço'), findsNothing);

        final expectedMessage =
            'Endereço confirmado (172.19.0.2:5432) às $expectedTime. Faça um backup para confirmar.';
        expect(find.text(expectedMessage), findsOneWidget);

        // Painel de confirmação verde (SemanticTone.success) com botão "Backup agora".
        final successPanels = tester
            .widgetList<NestedPanel>(find.byType(NestedPanel))
            .where((p) => p.tone == SemanticTone.success)
            .toList();
        expect(successPanels, hasLength(1));

        // Não deve existir cartão vermelho chamativo para o erro antigo.
        final errorPanels = tester
            .widgetList<NestedPanel>(find.byType(NestedPanel))
            .where((p) => p.tone == SemanticTone.error)
            .toList();
        expect(errorPanels, isEmpty);

        // Erro anterior atenuado/recolhido sob título claro.
        expect(
          find.text('Última falha (antes da verificação)'),
          findsOneWidget,
        );
        expect(find.text(oldError), findsNothing);

        // Expandir permite inspecionar o erro antigo.
        await tester.ensureVisible(
          find.text('Última falha (antes da verificação)'),
        );
        await tester.pumpAndSettle();
        await tester.tap(find.text('Última falha (antes da verificação)'));
        await tester.pumpAndSettle();
        expect(find.text(oldError), findsOneWidget);

        // Botão "Backup agora" dentro do painel verde aciona o backup.
        final successPanelFinder = find.ancestor(
          of: find.text(expectedMessage),
          matching: find.byType(NestedPanel),
        );
        final backupInPanel = find.descendant(
          of: successPanelFinder,
          matching: find.text('Backup agora'),
        );
        expect(backupInPanel, findsOneWidget);
        await tester.ensureVisible(backupInPanel);
        await tester.pumpAndSettle();
        await tester.tap(backupInPanel);
        await tester.pumpAndSettle();
        expect(notifier.backupCalls, <int>[1]);
      },
    );

    testWidgets(
      'durante followContainer mostra progresso, evita clique duplo e alterna para painel verde ao concluir',
      (tester) async {
        const oldError =
            'O agente não conectou em 172.19.0.7:5432: Connection refused';
        const verifiedIso = '2026-12-21T15:30:00Z';
        final expectedTime = formatDatabaseVerifiedTime(verifiedIso)!;
        final completer = Completer<DatabaseConnectionResponse>();

        final notifier = _FakeDatabasesNotifier(
          initialConnections: <DatabaseConnectionResponse>[
            _conn(
              host: '172.19.0.7',
              port: 5432,
              status: 'failed',
              error: oldError,
              container: _link,
              addressAdvice: 'follow_container',
            ),
          ],
          onFollow: (_) => completer.future,
        );

        await _pumpTab(tester, notifier);

        // Antes da verificação, o alerta de erro normal (vermelho) está visível.
        expect(find.text(oldError), findsOneWidget);
        expect(find.text('Reencontrar endereço'), findsOneWidget);

        await tester.ensureVisible(find.text('Reencontrar endereço'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Reencontrar endereço'));
        await tester.pump();

        // Enquanto aguarda resposta: progresso visível, botão desabilitado, sem clique duplo.
        expect(find.byType(CircularProgressIndicator), findsOneWidget);
        expect(find.text('Reencontrando endereço...'), findsOneWidget);
        expect(notifier.followCalls, 1);

        await tester.tap(
          find.text('Reencontrando endereço...'),
          warnIfMissed: false,
        );
        await tester.pump();
        expect(notifier.followCalls, 1);

        // Conclui a verificação com o endereço atualizado e advice 'verified'.
        completer.complete(
          _conn(
            host: '172.19.0.9',
            port: 5432,
            status: 'failed',
            error: oldError,
            container: _link,
            addressVerifiedAt: verifiedIso,
            addressAdvice: 'verified',
          ),
        );
        await tester.pumpAndSettle();

        expect(find.byType(CircularProgressIndicator), findsNothing);
        expect(find.text('Reencontrar endereço'), findsNothing);
        expect(
          find.text(
            'Endereço confirmado (172.19.0.9:5432) às $expectedTime. Faça um backup para confirmar.',
          ),
          findsOneWidget,
        );
        expect(
          find.text('Última falha (antes da verificação)'),
          findsOneWidget,
        );
        expect(
          find.text('Endereço atualizado: 172.19.0.7:5432 → 172.19.0.9:5432.'),
          findsOneWidget,
        );
      },
    );

    testWidgets(
      'followContainer exibe snackbar amigável quando falha ou quando endereço já estava acessível',
      (tester) async {
        var shouldFail = true;
        final notifier = _FakeDatabasesNotifier(
          initialConnections: <DatabaseConnectionResponse>[
            _conn(
              host: '172.19.0.7',
              port: 5432,
              status: 'failed',
              error: 'Connection refused',
              container: _link,
              addressAdvice: 'follow_container',
            ),
          ],
          onFollow: (_) async {
            if (shouldFail) {
              throw const ApiException(
                message:
                    'O contêiner erp-db-1 está parado; inicie-o e tente novamente.',
                statusCode: 502,
              );
            }
            return _conn(
              host: '172.19.0.7',
              port: 5432,
              status: 'failed',
              error: 'Connection refused',
              container: _link,
              addressVerifiedAt: '2026-12-21T16:00:00Z',
              addressAdvice: 'verified',
            );
          },
        );

        await _pumpTab(tester, notifier);

        await tester.ensureVisible(find.text('Reencontrar endereço'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Reencontrar endereço'));
        await tester.pumpAndSettle();

        expect(
          find.text(
            'O contêiner erp-db-1 está parado; inicie-o e tente novamente.',
          ),
          findsOneWidget,
        );
        // Após erro no finally, o botão volta a ficar habilitado.
        expect(find.text('Reencontrar endereço'), findsOneWidget);

        shouldFail = false;
        ScaffoldMessenger.of(
          tester.element(find.byType(DatabasesBackupTab)),
        ).clearSnackBars();
        await tester.tap(find.text('Reencontrar endereço'));
        await tester.pumpAndSettle();

        expect(
          find.text('Endereço 172.19.0.7:5432 já confirmado e acessível.'),
          findsOneWidget,
        );
      },
    );
  });
}
