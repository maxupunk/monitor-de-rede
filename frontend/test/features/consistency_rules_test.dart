// Regras únicas de estado: o selo, o contador e o botão de cada tela leem o
// mesmo lugar, para nunca se contradizerem ("Atualizada" com "Atualizar",
// "No ar" com "Restaurar", "Desconectado" com "Parar"...).
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/features/core/models/alert_models.dart';
import 'package:netmonitor_app/features/core/models/operations_models.dart';
import 'package:netmonitor_app/features/servers/models/database_models.dart';
import 'package:netmonitor_app/features/servers/models/docker_models.dart';
import 'package:netmonitor_app/features/servers/models/image_update_models.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/features/servers/utils/database_presentation.dart';
import 'package:netmonitor_app/features/servers/utils/deploy_presentation.dart';
import 'package:netmonitor_app/features/servers/utils/image_update_presentation.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

AlertEvent _alert(String status, {String? silencedUntil}) => AlertEvent(
  id: 1,
  severity: 'warning',
  status: status,
  title: 'Ping alto',
  message: '',
  silencedUntil: silencedUntil,
  createdAt: '2026-12-08T10:00:00Z',
);

DockerState _docker({required bool online}) => DockerState(
  hostsLoaded: true,
  selectedHostKey: 'agent-9',
  hosts: <DockerHostView>[
    DockerHostView(
      key: 'agent-9',
      name: 'srv',
      kind: 'agent',
      online: online,
      agentId: 9,
      dockerAvailable: true,
      composeAvailable: true,
      policy: const <String>['read', 'lifecycle'],
    ),
  ],
);

ImageUpdateContainerView _check(
  String status, {
  bool actionable = false,
  String? blockedReason,
}) => ImageUpdateContainerView(
  name: 'db',
  containerId: 'c1',
  image: 'postgres:18-alpine',
  registry: 'docker.io',
  status: status,
  actionable: actionable,
  blockedReason: blockedReason,
);

void main() {
  final now = DateTime.utc(2026, 12, 8, 12);

  group('Alertas', () {
    test('silêncio vencido volta a ser alerta: selo, filtro e ações', () {
      final vencido = _alert('silenced', silencedUntil: '2026-12-08T11:00:00Z');
      expect(vencido.effectiveStatus(now), 'active');
      expect(vencido.canSilence(now), isTrue);
      expect(vencido.needsAttention(now), isTrue);
      expect(vencido.matchesStatusFilter('silenced', now), isFalse);

      final valendo = _alert('silenced', silencedUntil: '2026-12-08T13:00:00Z');
      expect(valendo.effectiveStatus(now), 'silenced');
      expect(valendo.canSilence(now), isFalse);
      expect(valendo.needsAttention(now), isFalse);
    });

    test('dashboard: crítico reconhecido não conta como pendente', () {
      final critico = AlertEvent(
        id: 2,
        severity: 'critical',
        status: 'acknowledged',
        title: 'Link caiu',
        message: '',
        createdAt: '2026-12-08T10:00:00Z',
      );
      final resumo = AlertsAttention.of(<AlertEvent>[critico], now);
      expect(resumo.critical, 0);
      expect(resumo.headline, 'Todos reconhecidos ou silenciados');
      expect(resumo.tone, SemanticTone.info);
      expect(
        AlertsAttention.of(const <AlertEvent>[], now).headline,
        'Operação estável',
      );
    });

    test('oscilando e recuperando são "Abertos" e podem ser reconhecidos', () {
      for (final status in <String>['active', 'flapping', 'recovering']) {
        final alert = _alert(status);
        expect(alert.matchesStatusFilter('active', now), isTrue);
        expect(alert.canAcknowledge, isTrue);
      }
      expect(_alert('acknowledged').canAcknowledge, isFalse);
      expect(_alert('resolved').canAcknowledge, isFalse);
    });
  });

  group('Atualização de imagem: selo e botão saem da mesma regra', () {
    test('"Atualizada" nunca oferece "Atualizar", mesmo com actionable', () {
      final atualizada = _check('up_to_date', actionable: true);
      expect(atualizada.canApply, isFalse);
      final plan = planImageUpdateRow(
        atualizada,
        canAdmin: true,
        runActive: false,
      );
      expect(plan.offers(ImageUpdateRowAction.update), isFalse);
      expect(plan.selectable, isFalse);
      expect(plan.blockedNote, isNull);
      expect(
        actionableImageUpdates(<ImageUpdateContainerView>[atualizada]),
        isEmpty,
      );
    });

    test('versão nova bloqueada mostra o motivo em vez de sumir', () {
      final offline = _check(
        'update_available',
        blockedReason: 'Servidor offline',
      );
      final plan = planImageUpdateRow(
        offline,
        canAdmin: true,
        runActive: false,
      );
      expect(plan.offers(ImageUpdateRowAction.update), isFalse);
      expect(plan.blockedNote, 'Servidor offline');
      expect(
        pendingBlockedSummary(<ImageUpdateContainerView>[
          offline,
          _check('up_to_date'),
        ]),
        'Servidor offline',
      );
      expect(
        buildImageUpdateBatchPreview(<ImageUpdateContainerView>[
          offline,
        ]).excluded.single.reason,
        'Servidor offline',
      );
    });

    test('versão nova liberada: botão, seleção e lote concordam', () {
      final pronta = _check('update_available', actionable: true);
      final plan = planImageUpdateRow(pronta, canAdmin: true, runActive: false);
      expect(plan.offers(ImageUpdateRowAction.update), isTrue);
      expect(plan.selectable, isTrue);
      expect(plan.blockedNote, isNull);
      expect(
        buildImageUpdateBatchPreview(<ImageUpdateContainerView>[
          pronta,
        ]).included,
        hasLength(1),
      );
      // Execução em andamento: sem segundo botão nem aviso de bloqueio.
      expect(
        planImageUpdateRow(
          pronta,
          canAdmin: true,
          runActive: true,
        ).offers(ImageUpdateRowAction.update),
        isFalse,
      );
      // Quem não é administrador não aplica.
      expect(
        planImageUpdateRow(
          pronta,
          canAdmin: false,
          runActive: false,
        ).offers(ImageUpdateRowAction.update),
        isFalse,
      );
    });
  });

  test('deploy: só a versão no ar é "No ar"; as outras são "Publicado"', () {
    expect(deployRunStatusMeta('succeeded', live: true).label, 'No ar');
    expect(deployRunStatusMeta('succeeded', live: false).label, 'Publicado');
  });

  test('Docker: servidor desconectado não oferece ação nenhuma', () {
    expect(_docker(online: true).can('lifecycle'), isTrue);
    expect(_docker(online: false).can('lifecycle'), isFalse);
    expect(_docker(online: false).allows('lifecycle'), isTrue);
    expect(_docker(online: true).can('update'), isFalse);
  });

  test('backup: o contador "Com falha" conta o mesmo que o filtro', () {
    final conn = DatabaseConnectionResponse.fromJson(<String, dynamic>{
      'id': 1,
      'name': 'erp',
      'lastBackupStatus': 'failed',
      'lastBackupAt': '2026-12-08T10:00:00Z',
    });
    const retrying = DatabaseJobSnapshot(
      id: 'j1',
      kind: 'backup',
      connectionId: 1,
      stage: 'dump',
      rows: 0,
      bytes: 0,
      databasesDone: 0,
      databasesTotal: 1,
      status: 'running',
      startedAt: '2026-12-08T11:00:00Z',
    );
    expect(needsBackupAttention(conn, null), isTrue);
    expect(needsBackupAttention(conn, retrying), isTrue);
  });

  test('tarefa de área desligada fica bloqueada', () {
    final task = ScheduledTask.fromJson(<String, dynamic>{
      'id': 1,
      'name': 'Backup',
      'tool': 'run_backup',
      'cron': '0 3 * * *',
      'blockedReason': 'A área Servidores está desligada',
    });
    expect(task.isBlocked, isTrue);
    expect(
      ScheduledTask.fromJson(<String, dynamic>{'id': 2}).isBlocked,
      isFalse,
    );
  });
}
