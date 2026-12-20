import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/features/servers/models/database_models.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Estado visual efetivo do card de uma conexão de banco de dados, combinando
/// o último resultado persistido com o job ao vivo vindo por SSE.
@immutable
class DatabaseBackupCardPresentation {
  const DatabaseBackupCardPresentation({
    required this.effectiveStatus,
    required this.effectiveError,
    required this.iconTone,
    required this.badgeLabel,
    required this.badgeTone,
    required this.showLastBackupError,
    required this.showBackupJobBanner,
  });

  /// `'running' | 'success' | 'failed'` ou `null` quando nunca executou.
  final String? effectiveStatus;

  /// Mensagem efetiva da última falha (job ao vivo atual ou `lastBackupError`).
  final String? effectiveError;
  final SemanticTone iconTone;
  final String badgeLabel;
  final SemanticTone badgeTone;

  /// Exibe o painel persistido de `conn.lastBackupError` somente quando ele
  /// ainda representa o estado atual e não está superado nem duplicado pelo
  /// banner ao vivo de `activeBackupJob`.
  final bool showLastBackupError;

  /// Exibe o banner ao vivo de `activeBackupJob` enquanto estiver rodando ou
  /// for pelo menos tão recente quanto `conn.lastBackupAt`.
  final bool showBackupJobBanner;

  bool get isFailed => effectiveStatus == 'failed';
  bool get isRunning => effectiveStatus == 'running';
}

/// Entra no filtro "Com falha": falhou, ou falhou e um novo backup já está
/// em andamento (o problema ainda não foi resolvido). Fonte única do filtro
/// e do contador do chip.
bool needsBackupAttention(
  DatabaseConnectionResponse conn,
  DatabaseJobSnapshot? activeBackupJob,
) {
  final pres = resolveDatabaseBackupCardPresentation(conn, activeBackupJob);
  return pres.isFailed || (conn.lastBackupStatus == 'failed' && pres.isRunning);
}

bool _isBackupJobCurrent(
  DatabaseConnectionResponse conn,
  DatabaseJobSnapshot job,
) {
  if (job.isRunning) return true;
  final lastAt = DateTime.tryParse(conn.lastBackupAt ?? '');
  final finishedAt = DateTime.tryParse(job.finishedAt ?? '');
  final jobAt = finishedAt ?? DateTime.tryParse(job.startedAt);
  if (job.status == 'failed' && jobAt != null) {
    final updatedAt = DateTime.tryParse(conn.updatedAt ?? '');
    if (updatedAt != null && updatedAt.isAfter(jobAt)) {
      return false;
    }
  }
  if (lastAt == null || jobAt == null) return true;
  if (finishedAt != null) {
    return !lastAt.isAfter(finishedAt);
  }
  return !lastAt.isAfter(jobAt.add(const Duration(seconds: 5)));
}

/// Calcula o estado visual coerente de uma conexão de banco de dados.
///
/// Quando um novo backup inicia (`running`), o erro anterior (`lastBackupError`)
/// e o selo `Último falhou` são substituídos imediatamente pelo estado
/// `Em andamento`. Quando o job falha na sessão atual, evita duplicar o mesmo
/// texto de erro no card e no banner do job.
DatabaseBackupCardPresentation resolveDatabaseBackupCardPresentation(
  DatabaseConnectionResponse conn,
  DatabaseJobSnapshot? activeBackupJob,
) {
  final jobIsCurrent =
      activeBackupJob != null && _isBackupJobCurrent(conn, activeBackupJob);
  final effectiveStatus = jobIsCurrent
      ? activeBackupJob.status
      : conn.lastBackupStatus;

  final iconTone = switch (effectiveStatus) {
    'success' => SemanticTone.success,
    'failed' => SemanticTone.error,
    'running' => SemanticTone.info,
    _ =>
      conn.storageDestinationId == null
          ? SemanticTone.warning
          : SemanticTone.secondary,
  };

  final (String badgeLabel, SemanticTone badgeTone) = switch (effectiveStatus) {
    'running' => ('Em andamento', SemanticTone.info),
    'failed' => ('Último falhou', SemanticTone.error),
    _ =>
      conn.backupEnabled
          ? ('A cada ${conn.backupIntervalHours}h', SemanticTone.success)
          : ('Manual', SemanticTone.secondary),
  };

  final hasPersistedError =
      conn.lastBackupError != null && conn.lastBackupError!.trim().isNotEmpty;
  final bannerCoversError =
      jobIsCurrent &&
      activeBackupJob.status == 'failed' &&
      (activeBackupJob.message?.trim().isNotEmpty ?? false);
  final effectiveError = bannerCoversError
      ? activeBackupJob.message
      : conn.lastBackupError;

  final showLastBackupError =
      hasPersistedError && effectiveStatus == 'failed' && !bannerCoversError;

  return DatabaseBackupCardPresentation(
    effectiveStatus: effectiveStatus,
    effectiveError: effectiveError,
    iconTone: iconTone,
    badgeLabel: badgeLabel,
    badgeTone: badgeTone,
    showLastBackupError: showLastBackupError,
    showBackupJobBanner: jobIsCurrent,
  );
}

/// O que o card sugere quando o backup não alcançou o banco.
enum DatabaseAddressAdvice {
  /// Nada a sugerir.
  none,

  /// Sem vínculo: vincular a um contêiner faz o endereço acompanhá-lo.
  linkContainer,

  /// Com vínculo: reencontrar o endereço agora, sem esperar o próximo backup.
  followContainer,

  /// O último backup falhou por rede, mas o endereço do contêiner já foi
  /// vinculado, atualizado ou confirmado acessível depois da falha.
  addressResolved,
}

final RegExp _ipv4PortPattern = RegExp(
  r'\b(\d{1,3}(?:\.\d{1,3}){3}):(\d{1,5})\b',
);

/// Indica se o vínculo/endereço do contêiner já foi atualizado ou confirmado
/// após a última falha de rede (seja por `updatedAt > lastBackupAt`, seja por
/// o erro citar explicitamente outro `IP:porta` diferente do atual).
bool isDatabaseAddressResolvedAfterFailure(
  DatabaseConnectionResponse conn,
  String? error,
) {
  if (conn.container == null) return false;
  final updatedAt = DateTime.tryParse(conn.updatedAt ?? '');
  final lastBackupAt = DateTime.tryParse(conn.lastBackupAt ?? '');
  if (updatedAt != null &&
      lastBackupAt != null &&
      updatedAt.isAfter(lastBackupAt)) {
    return true;
  }
  final text = error ?? '';
  final matches = _ipv4PortPattern.allMatches(text).toList(growable: false);
  if (matches.isEmpty) return false;
  final current = '${conn.host.trim()}:${conn.port}';
  return matches.every((m) => '${m.group(1)}:${m.group(2)}' != current);
}

/// Sugestão do card para uma falha de conexão. Só aparece quando a falha é de
/// rede — "Servidor inalcançável…" (`DatabaseError::Unreachable`) ou o
/// contêiner sem endereço que responda (`databases::follow`): senha errada ou
/// disco cheio não se resolvem trocando o endereço.
DatabaseAddressAdvice resolveDatabaseAddressAdvice(
  DatabaseConnectionResponse conn,
  DatabaseBackupCardPresentation presentation,
) {
  if (!presentation.isFailed) return DatabaseAddressAdvice.none;
  final rawError = presentation.effectiveError ?? '';
  final error = rawError.toLowerCase();
  // As frases de rede cobrem também as falhas gravadas antes da distinção.
  const networkHints = <String>[
    'inalcançável',
    'endereço do contêiner',
    'não tem endereço',
    'não conectou',
    'tempo esgotado',
    'connection refused',
    'recusou a conexão',
    'no route to host',
    'host is unreachable',
    'timed out',
    'failed to lookup address',
  ];
  final unreachable = networkHints.any(error.contains);
  if (!unreachable) return DatabaseAddressAdvice.none;
  if (conn.container == null) return DatabaseAddressAdvice.linkContainer;
  if (isDatabaseAddressResolvedAfterFailure(conn, rawError)) {
    return DatabaseAddressAdvice.addressResolved;
  }
  return DatabaseAddressAdvice.followContainer;
}

/// Contêineres que podem ser o banco de [conn], do mais provável ao menos:
/// mesmo protocolo; depois a mesma rota (mesmo agente), a mesma porta e os
/// que estão rodando. Contêiner já acompanhado por outra conexão fica de fora.
List<DatabaseContainer> rankContainersForConnection(
  DatabaseConnectionResponse conn,
  List<DatabaseContainer> containers,
) {
  String family(String engine) => engine == 'postgres' ? 'postgres' : 'mysql';
  int score(DatabaseContainer c) =>
      (c.probeId == conn.viaProbeId ? 4 : 0) +
      (c.port == conn.port ? 2 : 0) +
      (c.running ? 1 : 0);
  final candidates = containers
      .where(
        (c) =>
            family(c.engine) == conn.protocolFamily &&
            (c.existingConnectionId == null ||
                c.existingConnectionId == conn.id),
      )
      .toList();
  candidates.sort((a, b) {
    final byScore = score(b).compareTo(score(a));
    return byScore != 0
        ? byScore
        : a.containerName.toLowerCase().compareTo(
            b.containerName.toLowerCase(),
          );
  });
  return List<DatabaseContainer>.unmodifiable(candidates);
}
