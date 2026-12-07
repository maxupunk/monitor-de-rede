import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/servers/models/project_prune_models.dart';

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
