import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/servers/models/database_models.dart';
import 'package:netmonitor_app/features/servers/providers/databases_provider.dart';
import 'package:netmonitor_app/features/servers/widgets/database_backup_history_sheet.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

const _connection = DatabaseConnectionResponse(
  id: 7,
  name: 'ERP',
  engine: 'postgres',
  host: '10.0.0.20',
  port: 5432,
  username: 'postgres',
  passwordSet: true,
  sslMode: 'prefer',
  databases: <String>['vendas'],
  storageDestinationId: 3,
  storageDestinationName: 'Disco',
  backupEnabled: true,
  backupIntervalHours: 24,
  backupRetention: 7,
);

const _importedBackup = DatabaseBackupResponse(
  id: 41,
  connectionId: 7,
  databaseName: 'vendas',
  storageDestinationId: 3,
  objectKey:
      'database-backups/erp-7/vendas/vendas-20261204-100000-importado.sql.gz',
  sizeBytes: 2048,
  tables: 12,
  status: 'success',
  warnings: <String>[],
  trigger: 'imported',
  startedAt: '2026-12-04T10:00:00Z',
);

/// Histórico em memória: começa vazio e recebe a cópia importada.
class _ImportingDatabasesNotifier extends DatabasesNotifier {
  _ImportingDatabasesNotifier({this.failWith});

  final Object? failWith;
  final List<DatabaseBackupResponse> rows = <DatabaseBackupResponse>[];
  final List<({int connectionId, int size})> uploads =
      <({int connectionId, int size})>[];
  int historyCalls = 0;

  @override
  DatabasesState build() => const DatabasesState(
    loaded: true,
    connections: <DatabaseConnectionResponse>[_connection],
  );

  @override
  Future<bool> fetchConnections() async => true;

  @override
  Future<List<DatabaseBackupResponse>> history(int id) async {
    historyCalls++;
    return List<DatabaseBackupResponse>.unmodifiable(rows);
  }

  @override
  Future<DatabaseBackupImportResult> importBackup(
    int connectionId,
    Uint8List bytes, {
    void Function(int sent, int total)? onSendProgress,
  }) async {
    uploads.add((connectionId: connectionId, size: bytes.length));
    onSendProgress?.call(bytes.length, bytes.length);
    final failure = failWith;
    if (failure != null) throw failure;
    rows.insert(0, _importedBackup);
    return const DatabaseBackupImportResult(
      backup: _importedBackup,
      engineLabel: 'PostgreSQL',
      serverVersion: '16.2',
      generatedAt: '2026-10-07T03:00:09Z',
    );
  }
}

Future<void> _pump(
  WidgetTester tester,
  DatabasesNotifier notifier, {
  DatabaseConnectionResponse connection = _connection,
  required DatabaseBackupFilePicker pickFile,
}) async {
  await tester.pumpWidget(
    ProviderScope(
      overrides: <Override>[databasesProvider.overrideWith(() => notifier)],
      child: MaterialApp(
        theme: AppTheme.light(),
        home: Scaffold(
          body: SingleChildScrollView(
            child: DatabaseBackupHistoryBody(
              connection: connection,
              pickFile: pickFile,
            ),
          ),
        ),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

final Finder _importButton = find.ancestor(
  of: find.text('Importar cópia'),
  matching: find.bySubtype<FilledButton>(),
);

Future<PickedDatabaseBackupFile?> _pickDump() async =>
    (name: 'vendas-20261007-030009.sql.gz', bytes: Uint8List(2048));

void main() {
  group('Histórico de cópias · Importar cópia', () {
    testWidgets(
      'a cópia baixada volta ao histórico como importada e oferece restaurar',
      (tester) async {
        final notifier = _ImportingDatabasesNotifier();
        await _pump(tester, notifier, pickFile: _pickDump);

        expect(find.text('Nenhuma cópia registrada'), findsOneWidget);
        expect(find.textContaining('Importar cópia'), findsWidgets);

        await tester.tap(_importButton);
        await tester.pumpAndSettle();

        expect(notifier.uploads, hasLength(1));
        expect(notifier.uploads.single.connectionId, 7);
        expect(notifier.uploads.single.size, 2048);
        // Releu o histórico uma vez por causa da importação (sem polling).
        expect(notifier.historyCalls, 2);

        expect(
          find.text('Cópia de vendas importada para o histórico'),
          findsOneWidget,
        );
        expect(find.textContaining('Origem: PostgreSQL 16.2'), findsOneWidget);
        expect(
          find.textContaining('Nada foi alterado no banco'),
          findsOneWidget,
        );
        expect(find.text('Importada'), findsOneWidget);
        expect(find.textContaining('Importada em'), findsOneWidget);
        expect(find.text('Restaurar agora'), findsOneWidget);

        await tester.tap(find.text('Restaurar agora'));
        await tester.pumpAndSettle();
        expect(find.text('Restaurar banco vendas'), findsOneWidget);
      },
    );

    testWidgets('a recusa do servidor aparece sem gravar no histórico', (
      tester,
    ) async {
      final notifier = _ImportingDatabasesNotifier(
        failWith: Exception(
          'Este arquivo não é uma cópia de banco gerada pelo NetMonitor',
        ),
      );
      await _pump(tester, notifier, pickFile: _pickDump);

      await tester.tap(_importButton);
      await tester.pumpAndSettle();

      expect(find.textContaining('não é uma cópia de banco'), findsOneWidget);
      expect(find.text('Importada'), findsNothing);
      expect(notifier.historyCalls, 1);
    });

    testWidgets('arquivo que não é .gz é recusado antes do envio', (
      tester,
    ) async {
      final notifier = _ImportingDatabasesNotifier();
      await _pump(
        tester,
        notifier,
        pickFile: () async => (name: 'dump.sql', bytes: Uint8List(10)),
      );

      await tester.tap(_importButton);
      await tester.pumpAndSettle();

      expect(notifier.uploads, isEmpty);
      expect(find.textContaining('Escolha o arquivo .sql.gz'), findsOneWidget);
    });

    testWidgets('sem destino de armazenamento o botão explica o que falta', (
      tester,
    ) async {
      final notifier = _ImportingDatabasesNotifier();
      var picked = false;
      await _pump(
        tester,
        notifier,
        connection: const DatabaseConnectionResponse(
          id: 8,
          name: 'Sem destino',
          engine: 'mysql',
          host: '10.0.0.21',
          port: 3306,
          username: 'root',
          passwordSet: true,
          sslMode: 'prefer',
          databases: <String>[],
          backupEnabled: false,
          backupIntervalHours: 24,
          backupRetention: 7,
        ),
        pickFile: () async {
          picked = true;
          return null;
        },
      );

      final button = tester.widget<FilledButton>(_importButton);
      expect(button.onPressed, isNull);
      expect(
        find.textContaining('escolha antes um destino de armazenamento'),
        findsOneWidget,
      );
      expect(picked, isFalse);
    });
  });
}
