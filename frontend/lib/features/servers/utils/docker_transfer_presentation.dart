import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/docker_transfer_models.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Como cada estado de uma migração aparece na tela.
@immutable
class DockerTransferStatusMeta {
  const DockerTransferStatusMeta({
    required this.label,
    required this.tone,
    required this.icon,
    required this.active,
  });

  final String label;
  final SemanticTone tone;
  final IconData icon;

  /// Ainda pede atenção (fica no topo da tela).
  final bool active;
}

DockerTransferStatusMeta dockerTransferStatusMeta(String status) =>
    switch (status) {
      'scheduled' => const DockerTransferStatusMeta(
        label: 'Agendada',
        tone: SemanticTone.info,
        icon: Icons.schedule,
        active: true,
      ),
      'cancelled' => const DockerTransferStatusMeta(
        label: 'Cancelada',
        tone: SemanticTone.secondary,
        icon: Icons.event_busy_outlined,
        active: false,
      ),
      'running' => const DockerTransferStatusMeta(
        label: 'Em andamento',
        tone: SemanticTone.info,
        icon: Icons.sync,
        active: true,
      ),
      'awaiting_decision' => const DockerTransferStatusMeta(
        label: 'Destino no ar',
        tone: SemanticTone.warning,
        icon: Icons.how_to_vote_outlined,
        active: true,
      ),
      'source_retired' => const DockerTransferStatusMeta(
        label: 'Origem guardada',
        tone: SemanticTone.caution,
        icon: Icons.inventory_outlined,
        active: true,
      ),
      'completed' => const DockerTransferStatusMeta(
        label: 'Concluída',
        tone: SemanticTone.success,
        icon: Icons.check_circle_outline,
        active: false,
      ),
      'undone' => const DockerTransferStatusMeta(
        label: 'Desfeita',
        tone: SemanticTone.secondary,
        icon: Icons.undo,
        active: false,
      ),
      _ => const DockerTransferStatusMeta(
        label: 'Falhou',
        tone: SemanticTone.error,
        icon: Icons.error_outline,
        active: false,
      ),
    };

/// Falhou e ainda tenta religar a origem: segue `running` no servidor, mas já
/// terminou para quem acompanha.
bool isReturningTransferSource(DockerTransferView transfer) =>
    transfer.status == 'running' && transfer.finishedAt != null;

/// O estado como a pessoa deve ler, com a devolução da origem à parte.
DockerTransferStatusMeta dockerTransferMeta(DockerTransferView transfer) =>
    isReturningTransferSource(transfer)
    ? const DockerTransferStatusMeta(
        label: 'Falhou: religando a origem',
        tone: SemanticTone.error,
        icon: Icons.settings_backup_restore,
        active: true,
      )
    : dockerTransferStatusMeta(transfer.status);

/// Uma etapa da barra de progresso.
@immutable
class DockerTransferStep {
  const DockerTransferStep(this.id, this.label, this.icon);

  final String id;
  final String label;
  final IconData icon;
}

const DockerTransferStep _prepare = DockerTransferStep(
  'prepare',
  'Preparar destino',
  Icons.download_for_offline_outlined,
);
const DockerTransferStep _stopSource = DockerTransferStep(
  'stop_source',
  'Parar a origem',
  Icons.pause_circle_outline,
);
const DockerTransferStep _copyVolumes = DockerTransferStep(
  'copy_volumes',
  'Copiar volumes',
  Icons.move_down,
);
const DockerTransferStep _hotCopy = DockerTransferStep(
  'copy_volumes',
  'Cópia quente',
  Icons.move_down,
);
const DockerTransferStep _finalSync = DockerTransferStep(
  'final_sync',
  'Só a diferença',
  Icons.difference_outlined,
);
const DockerTransferStep _startTarget = DockerTransferStep(
  'start_target',
  'Subir no destino',
  Icons.rocket_launch_outlined,
);
const DockerTransferStep _verify = DockerTransferStep(
  'verify',
  'Conferir',
  Icons.fact_check_outlined,
);

/// As etapas da migração, na ordem: o modo Clonar não para a origem; com
/// `rsync`, a cópia quente vem antes da parada e só a diferença depois.
List<DockerTransferStep> dockerTransferSteps(
  String mode, {
  String copyMethod = 'direct',
}) => mode == 'move' && copyMethod == 'rsync'
    ? const <DockerTransferStep>[
        _prepare,
        _hotCopy,
        _stopSource,
        _finalSync,
        _startTarget,
        _verify,
      ]
    : <DockerTransferStep>[
        _prepare,
        if (mode == 'move') _stopSource,
        _copyVolumes,
        _startTarget,
        _verify,
      ];

/// Índice da etapa em curso (ou concluída) nas etapas do modo; `-1` antes
/// de começar.
int dockerTransferStepIndex(DockerTransferView transfer) {
  final steps = dockerTransferSteps(
    transfer.mode,
    copyMethod: transfer.copyMethod,
  );
  if (transfer.status != 'running') {
    return transfer.status == 'failed'
        ? steps.indexWhere((step) => step.id == transfer.stage)
        : steps.length;
  }
  return steps.indexWhere((step) => step.id == transfer.stage);
}

/// Quando a agendada começa, em palavras.
String dockerTransferScheduleLabel(DockerTransferView transfer) {
  final at = transfer.scheduledFor;
  if (at == null) return 'Sem horário';
  return 'Começa ${formatDateTime(at)} (${formatTimeUntil(at)})';
}

String dockerTransferModeLabel(String mode) =>
    mode == 'move' ? 'Mover' : 'Clonar sem parar';

String dockerTransferKindLabel(String kind) =>
    kind == 'project' ? 'projeto' : 'container';

/// `sgc (vps-antiga) → sgc-novo (vps-nova)`.
String dockerTransferRoute(DockerTransferView transfer) =>
    '${transfer.sourceRef} (${transfer.sourceHostName}) → '
    '${transfer.targetProject} (${transfer.targetHostName})';

SemanticTone dockerTransferCheckTone(String level) => switch (level) {
  'blocker' => SemanticTone.error,
  'warning' => SemanticTone.warning,
  _ => SemanticTone.success,
};

IconData dockerTransferCheckIcon(String level) => switch (level) {
  'blocker' => Icons.block,
  'warning' => Icons.warning_amber_rounded,
  _ => Icons.check_circle_outline,
};

/// Até quando a origem fica guardada, em palavras.
String dockerTransferRetention(DockerTransferView transfer) {
  final until = transfer.retainUntil;
  if (until == null) {
    return transfer.status == 'source_retired'
        ? 'Guardada até você remover'
        : (transfer.retainDays == null
              ? 'Será guardada até você remover'
              : 'Será guardada por ${countNoun(transfer.retainDays!, 'dia')}');
  }
  final remaining = formatTimeUntil(until);
  return 'Guardada até ${formatDateTime(until)} ($remaining)';
}

/// O prazo da origem guardada já venceu?
bool dockerTransferRetentionExpired(
  DockerTransferView transfer, {
  DateTime? now,
}) {
  final until = DateTime.tryParse(transfer.retainUntil ?? '');
  return until != null && until.isBefore(now ?? DateTime.now());
}

/// O que a migração leva, numa linha: serviços, volumes, imagens.
String dockerTransferSummary(DockerTransferSpec spec) {
  final parts = <String>[
    countNoun(spec.services.length, 'serviço'),
    spec.volumeBytes == null
        ? countNoun(spec.volumes.length, 'volume')
        : '${countNoun(spec.volumes.length, 'volume')} '
              '(${formatBinaryBytes(spec.volumeBytes)})',
    countNoun(spec.images.length, 'imagem', 'imagens'),
  ];
  return parts.join(' · ');
}
