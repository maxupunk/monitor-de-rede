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

/// O resultado da limpeza.
@immutable
class ProjectPruneOutcome {
  const ProjectPruneOutcome({required this.removed, required this.freedBytes});

  final int removed;
  final int freedBytes;

  factory ProjectPruneOutcome.fromJson(Map<String, dynamic> json) =>
      ProjectPruneOutcome(
        removed: parseIntOrNull(json['removed']) ?? 0,
        freedBytes: parseIntOrNull(json['freedBytes']) ?? 0,
      );
}
