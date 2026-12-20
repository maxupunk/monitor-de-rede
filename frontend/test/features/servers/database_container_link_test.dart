import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/features/servers/models/database_models.dart';
import 'package:netmonitor_app/features/servers/utils/database_presentation.dart';

DatabaseConnectionResponse _conn({
  String host = '172.18.0.5',
  int port = 5432,
  String? status,
  String? error,
  String? lastBackupAt = '2026-11-26T03:00:00Z',
  String? updatedAt = '2026-11-26T02:00:00Z',
  DatabaseContainerLink? container,
  int? viaProbeId,
}) {
  return DatabaseConnectionResponse(
    id: 1,
    name: 'ERP',
    engine: 'postgres',
    host: host,
    port: port,
    username: 'postgres',
    passwordSet: true,
    sslMode: 'prefer',
    databases: const <String>[],
    storageDestinationId: 1,
    viaProbeId: viaProbeId,
    backupEnabled: true,
    backupIntervalHours: 24,
    backupRetention: 7,
    lastBackupAt: lastBackupAt,
    lastBackupStatus: status,
    lastBackupError: error,
    container: container,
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

void main() {
  group('Conexão que acompanha o contêiner', () {
    test('o vínculo vem da API e volta no formulário', () {
      final conn = DatabaseConnectionResponse.fromJson(<String, dynamic>{
        'id': 3,
        'name': 'ERP',
        'container': <String, dynamic>{
          'hostKey': 'agent-1',
          'name': 'erp-db-1',
          'project': 'erp',
          'service': 'db',
        },
        'containerHostName': 'central',
      });
      expect(conn.container?.name, 'erp-db-1');
      expect(conn.container?.service, 'db');
      expect(conn.containerHostName, 'central');
      expect(
        DatabaseConnectionResponse.fromJson(<String, dynamic>{
          'id': 4,
        }).container,
        isNull,
      );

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
        container: conn.container,
      );
      expect(input.toJson()['container'], <String, dynamic>{
        'hostKey': 'agent-1',
        'name': 'erp-db-1',
        'project': 'erp',
        'service': 'db',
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

    test('falha de rede sugere vincular ou reencontrar; outras não', () {
      DatabaseAddressAdvice advice(DatabaseConnectionResponse conn) =>
          resolveDatabaseAddressAdvice(
            conn,
            resolveDatabaseBackupCardPresentation(conn, null),
          );
      const unreachable =
          'Servidor inalcançável — não foi possível conectar: Connection refused';

      expect(
        advice(_conn(status: 'failed', error: unreachable)),
        DatabaseAddressAdvice.linkContainer,
      );
      expect(
        advice(_conn(status: 'failed', error: unreachable, container: _link)),
        DatabaseAddressAdvice.followContainer,
      );
      // Senha errada não se resolve trocando o endereço — mesmo com o
      // "Não foi possível conectar" que o servidor recusando também produz.
      expect(
        advice(
          _conn(
            status: 'failed',
            error:
                'vendas: Não foi possível conectar: password authentication failed',
          ),
        ),
        DatabaseAddressAdvice.none,
      );
      expect(
        advice(
          _conn(
            status: 'failed',
            error: 'Nenhum endereço do contêiner erp-db-1 respondeu',
            container: _link,
          ),
        ),
        DatabaseAddressAdvice.followContainer,
      );
      // Falha gravada antes da distinção, com a recusa de rede.
      expect(
        advice(
          _conn(
            status: 'failed',
            error:
                'Não foi possível conectar: Connection refused (os error 111)',
          ),
        ),
        DatabaseAddressAdvice.linkContainer,
      );
      expect(advice(_conn(status: 'success')), DatabaseAddressAdvice.none);
    });

    test(
      'após vincular ou reencontrar endereço novo, troca aviso para addressResolved e oculta banner SSE antigo',
      () {
        const oldIpError =
            'Ponte pelo agente srv-hostinger: O agente não conectou em 172.19.0.7:5432: Connection refused (os error 111)';

        // 1. Mesmo sem updatedAt posterior, erro de outro IP com contêiner já no IP novo
        //    não deve pedir "Reencontrar endereço" novamente.
        final movedIp = _conn(
          host: '172.19.0.2',
          port: 5432,
          status: 'failed',
          error: oldIpError,
          container: _link,
          lastBackupAt: '2026-12-19T17:50:00Z',
          updatedAt: '2026-12-19T17:45:00Z',
        );
        expect(
          resolveDatabaseAddressAdvice(
            movedIp,
            resolveDatabaseBackupCardPresentation(movedIp, null),
          ),
          DatabaseAddressAdvice.addressResolved,
        );

        // 2. Quando o endereço foi confirmado/atualizado após a última falha
        //    (updatedAt > lastBackupAt), o snapshot SSE falho anterior deixa de ser atual.
        final confirmedAfterFail = _conn(
          host: '172.19.0.7',
          port: 5432,
          status: 'failed',
          error: oldIpError,
          container: _link,
          lastBackupAt: '2026-12-19T17:50:00Z',
          updatedAt: '2026-12-19T17:55:00Z',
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
          confirmedAfterFail,
          staleFailedJob,
        );
        expect(pres.showBackupJobBanner, isFalse);
        expect(
          resolveDatabaseAddressAdvice(confirmedAfterFail, pres),
          DatabaseAddressAdvice.addressResolved,
        );

        // 3. Mesmo IP no erro e sem atualização posterior -> mantém sugestão de reencontrar.
        final stillBroken = _conn(
          host: '172.19.0.7',
          port: 5432,
          status: 'failed',
          error: oldIpError,
          container: _link,
          lastBackupAt: '2026-12-19T17:50:00Z',
          updatedAt: '2026-12-19T17:40:00Z',
        );
        expect(
          resolveDatabaseAddressAdvice(
            stillBroken,
            resolveDatabaseBackupCardPresentation(stillBroken, null),
          ),
          DatabaseAddressAdvice.followContainer,
        );
      },
    );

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
}
