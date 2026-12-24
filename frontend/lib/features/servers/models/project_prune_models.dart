import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';

/// Uma entrada da prévia da limpeza (ADR 032), relativa à pasta do projeto.
@immutable
class PruneEntry {
  const PruneEntry({
    required this.path,
    required this.kind,
    required this.bytes,
    this.reason,
  });

  final String path;

  /// `file`, `dir` ou `link`.
  final String kind;
  final int bytes;

  /// Por que fica: `compose_file`, `env_file`, `bind_mount` ou
  /// `compose_reference`. Nulo no que sai.
  final String? reason;

  factory PruneEntry.fromJson(Map<String, dynamic> json) => PruneEntry(
    path: (json['path'] as String?) ?? '',
    kind: (json['kind'] as String?) ?? 'file',
    bytes: parseIntOrNull(json['bytes']) ?? 0,
    reason: json['reason'] as String?,
  );
}

/// A prévia da limpeza do resíduo de um projeto compose.
@immutable
class ProjectPrunePlan {
  const ProjectPrunePlan({
    required this.project,
    required this.workingDir,
    required this.kept,
    required this.removed,
    required this.keptBytes,
    required this.removedBytes,
    required this.blockers,
    required this.warnings,
    required this.token,
  });

  final String project;
  final String workingDir;
  final List<PruneEntry> kept;
  final List<PruneEntry> removed;
  final int keptBytes;
  final int removedBytes;
  final List<String> blockers;
  final List<String> warnings;
  final String token;

  /// Nada impede e há o que remover.
  bool get canPrune => blockers.isEmpty && removed.isNotEmpty;

  factory ProjectPrunePlan.fromJson(Map<String, dynamic> json) =>
      ProjectPrunePlan(
        project: (json['project'] as String?) ?? '',
        workingDir: (json['workingDir'] as String?) ?? '',
        kept: List<PruneEntry>.unmodifiable(
          asJsonList(json['kept'], PruneEntry.fromJson),
        ),
        removed: List<PruneEntry>.unmodifiable(
          asJsonList(json['removed'], PruneEntry.fromJson),
        ),
        keptBytes: parseIntOrNull(json['keptBytes']) ?? 0,
        removedBytes: parseIntOrNull(json['removedBytes']) ?? 0,
        blockers: List<String>.unmodifiable(asStringList(json['blockers'])),
        warnings: List<String>.unmodifiable(asStringList(json['warnings'])),
        token: (json['token'] as String?) ?? '',
      );
}

/// Uma limpeza de resíduo em segundo plano: o andamento e, no fim, o resultado.
@immutable
class ProjectPruneRun {
  const ProjectPruneRun({
    required this.runId,
    required this.hostKey,
    required this.project,
    required this.state,
    this.stage = 'preparing',
    this.removed = 0,
    this.freedBytes = 0,
    this.error,
    this.startedBy,
    this.startedAt,
    this.finishedAt,
  });

  final String runId;
  final String hostKey;
  final String project;

  /// `running`, `succeeded`, `failed` ou [lostState].
  final String state;

  /// `preparing` ou `removing`.
  final String stage;
  final int removed;
  final int freedBytes;
  final String? error;
  final String? startedBy;
  final String? startedAt;
  final String? finishedAt;

  /// A conexão caiu no meio: não se sabe como terminou.
  static const String lostState = 'lost';

  bool get isRunning => state == 'running';
  bool get succeeded => state == 'succeeded';
  bool get isLost => state == lostState;

  ProjectPruneRun asLost() => ProjectPruneRun(
    runId: runId,
    hostKey: hostKey,
    project: project,
    state: lostState,
    stage: stage,
    startedBy: startedBy,
    startedAt: startedAt,
  );

  /// Nulo sem o que a identifica.
  static ProjectPruneRun? tryFromJson(Map<String, dynamic> json) {
    final run = ProjectPruneRun.fromJson(json);
    return run.runId.isEmpty || run.hostKey.isEmpty || run.project.isEmpty
        ? null
        : run;
  }

  factory ProjectPruneRun.fromJson(Map<String, dynamic> json) =>
      ProjectPruneRun(
        runId: (json['runId'] as String?) ?? '',
        hostKey: (json['hostKey'] as String?) ?? '',
        project: (json['project'] as String?) ?? '',
        state: (json['state'] as String?) ?? 'running',
        stage: (json['stage'] as String?) ?? 'preparing',
        removed: parseIntOrNull(json['removed']) ?? 0,
        freedBytes: parseIntOrNull(json['freedBytes']) ?? 0,
        error: json['error'] as String?,
        startedBy: json['startedBy'] as String?,
        startedAt: json['startedAt'] as String?,
        finishedAt: json['finishedAt'] as String?,
      );
}
