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

/// A origem voltou, mas o destino pode estar rodando também: a central ainda
/// tenta limpá-lo.
bool isTransferCleanupPending(DockerTransferView transfer) =>
    transfer.status == 'running' && transfer.spec.pending == 'target_cleanup';

/// Parte da origem sumiu e o destino pode ser a única cópia: falta escolher.
bool isTransferSourceLost(DockerTransferView transfer) =>
    transfer.status == 'running' && transfer.spec.pending == 'source_lost';

/// Parou e ficou alguma dúvida: a central tenta sozinha, mas dá para agir.
bool isTransferPending(DockerTransferView transfer) =>
    transfer.status == 'running' && transfer.spec.pending != null;

/// O "Desfazer" parou no meio: o destino pode já ter saído do ar, e a origem
/// pode ser a única cópia.
bool isTransferHalfUndone(DockerTransferView transfer) =>
    const <String>{
      'awaiting_decision',
      'source_retired',
    }.contains(transfer.status) &&
    (transfer.spec.undoing || transfer.spec.targetGone);

/// O que "Encerrar sem limpar o destino" deixa para trás, conforme o que falta.
String dockerTransferDropEffect(DockerTransferView transfer) {
  final target = '${transfer.targetProject} em ${transfer.targetHostName}';
  final source = '${transfer.sourceRef} em ${transfer.sourceHostName}';
  if (isTransferHalfUndone(transfer)) {
    return 'A central para de tentar. O destino já saiu do ar, e os volumes '
        'copiados ficam em ${transfer.targetHostName}. Confira antes se $source '
        'está funcionando.';
  }
  return switch (transfer.spec.pending) {
    'target_cleanup' =>
      'A central para de tentar. A origem está no ar, e os containers de '
          '$target podem continuar rodando ao lado dela. Os volumes copiados '
          'ficam lá. Só faça isto se esse servidor não volta mais ou se você já '
          'o conferiu.',
    'source_lost' =>
      'A central para de tentar. Parte de $source não existe mais, e o que '
          'resta fica PARADO. Os containers de $target podem estar rodando e ser '
          'a única cópia: nada é apagado. Para seguir com eles, prefira "Ficar '
          'com o destino".',
    _ =>
      'A central para de tentar, e $source fica PARADO: religue-o à mão. Os '
          'containers de $target podem estar rodando. Nada mais é apagado.',
  };
}

/// O cancelamento foi pedido e a central ainda desfaz o que a migração fez.
bool isCancellingTransfer(DockerTransferView transfer) =>
    transfer.status == 'running' && transfer.stage == 'cancelling';

/// Dá para cancelar agora: em andamento, sem ter falhado nem sido cancelada.
bool canCancelTransfer(DockerTransferView transfer) =>
    transfer.status == 'running' &&
    !isCancellingTransfer(transfer) &&
    !isReturningTransferSource(transfer);

/// O que cancelar faz na etapa em que a migração está.
String dockerTransferCancelEffect(DockerTransferView transfer) {
  final source = transfer.sourceHostName;
  // Com `rsync`, a cópia quente vem antes de a origem parar.
  final sourceUp =
      !transfer.isMove ||
      transfer.stage == null ||
      transfer.stage == 'prepare' ||
      (transfer.stage == 'copy_volumes' && transfer.copyMethod == 'rsync');
  final what = switch (transfer.stage) {
    'start_target' || 'verify' =>
      'O destino está subindo: a central espera ele responder, o que pode levar '
          'alguns minutos, e o tira do ar.',
    'stop_source' => 'A central para de derrubar a origem.',
    'copy_volumes' || 'final_sync' => 'A cópia para onde estiver.',
    _ => 'A preparação do destino para.',
  };
  final origin = sourceUp
      ? 'A origem continua no ar em $source.'
      : 'A origem volta a rodar em $source como estava.';
  return '$what $origin Nenhum dado dela é apagado.\n\n'
      'No destino sai só o que esta migração criou. O que ficar aparece aqui.';
}

/// O estado como a pessoa deve ler, com a devolução da origem à parte.
DockerTransferStatusMeta dockerTransferMeta(DockerTransferView transfer) =>
    isTransferHalfUndone(transfer)
    ? const DockerTransferStatusMeta(
        label: 'Desfazer pela metade',
        tone: SemanticTone.error,
        icon: Icons.undo,
        active: true,
      )
    : isTransferCleanupPending(transfer)
    ? const DockerTransferStatusMeta(
        label: 'Duas cópias podem estar no ar',
        tone: SemanticTone.error,
        icon: Icons.warning_amber_rounded,
        active: true,
      )
    : isTransferSourceLost(transfer)
    ? const DockerTransferStatusMeta(
        label: 'Parte da origem sumiu',
        tone: SemanticTone.error,
        icon: Icons.help_outline,
        active: true,
      )
    : isCancellingTransfer(transfer)
    ? DockerTransferStatusMeta(
        label: transfer.finishedAt == null
            ? 'Cancelando'
            : 'Cancelada: religando a origem',
        tone: SemanticTone.warning,
        icon: Icons.settings_backup_restore,
        active: true,
      )
    : isReturningTransferSource(transfer)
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
