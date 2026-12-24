import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/project_prune_models.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Permissão do agente que libera a limpeza do resíduo (ADR 032).
const String projectPrunePermission = 'cleanup';

/// Por que uma entrada fica, em português.
String pruneKeepReasonLabel(String? reason) => switch (reason) {
  'compose_file' => 'Arquivo compose',
  'env_file' => 'Ambiente (.env)',
  'bind_mount' => 'Montado no container',
  'compose_reference' => 'Citado no compose',
  _ => 'Mantido',
};

/// Ícone do tipo de entrada.
IconData pruneEntryIcon(PruneEntry entry) => switch (entry.kind) {
  'dir' => Icons.folder_outlined,
  'link' => Icons.link,
  _ => Icons.description_outlined,
};

/// A confirmação digitada confere com o nome do projeto?
bool pruneConfirmationMatches(String typed, String project) =>
    typed.trim() == project && project.isNotEmpty;

/// O que a limpeza em andamento está fazendo.
String pruneStageLabel(ProjectPruneRun run) => run.stage == 'removing'
    ? 'Conferindo a pasta de novo e removendo o resíduo…'
    : 'Preparando o servidor para a limpeza…';

/// Como a limpeza terminou, numa frase.
String pruneResultText(ProjectPruneRun run) {
  if (run.succeeded) {
    return run.removed == 0
        ? 'A pasta já não tinha resíduo.'
        : '${countNoun(run.removed, 'item removido', 'itens removidos')}, '
              '${formatBinaryBytes(run.freedBytes)} liberados.';
  }
  if (run.isLost) {
    return 'A central parou de dar notícias desta limpeza. Gere a prévia de '
        'novo para ver o que sobrou.';
  }
  return run.error ?? 'A limpeza não foi concluída.';
}

SemanticTone pruneRunTone(ProjectPruneRun run) => run.isRunning
    ? SemanticTone.info
    : run.succeeded
    ? SemanticTone.success
    : run.isLost
    ? SemanticTone.warning
    : SemanticTone.error;
