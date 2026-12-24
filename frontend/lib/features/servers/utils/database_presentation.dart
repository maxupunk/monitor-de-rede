import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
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

  /// `'running' | 'success' | 'failed' | 'cancelled'` (automático cancelado) ou
  /// `null` quando nunca executou.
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
  final lastAt = DateTime.tryParse(conn.lastBackupAt ?? '');
  if (job.isRunning) {
    // `lastBackupAt` é gravado no fim: resultado mais novo que o começo deste
    // job quer dizer que ele já acabou e o aviso do fim se perdeu.
    final startedAt = DateTime.tryParse(job.startedAt);
    return lastAt == null || startedAt == null || !lastAt.isAfter(startedAt);
  }
  final finishedAt = DateTime.tryParse(job.finishedAt ?? '');
  final jobAt = finishedAt ?? DateTime.tryParse(job.startedAt);
  if (job.status == 'failed' && jobAt != null) {
    final verifiedAt = DateTime.tryParse(conn.addressVerifiedAt ?? '');
    if (verifiedAt != null && verifiedAt.isAfter(jobAt)) {
      return false;
    }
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
  // Cancelar não resolve nem cria problema: vale o último resultado de verdade.
  final effectiveStatus = jobIsCurrent && activeBackupJob.status != 'cancelled'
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

/// O que o cancelamento de [job] faz, para a pessoa confirmar sabendo.
({String title, String message, String confirmLabel, String keepLabel})
describeDatabaseJobCancel(DatabaseJobSnapshot job) {
  if (job.kind == 'backup') {
    return (
      title: 'Cancelar o backup?',
      message:
          'A cópia em andamento é interrompida e o arquivo incompleto é '
          'apagado. As cópias que já existem continuam guardadas.',
      confirmLabel: 'Cancelar backup',
      keepLabel: 'Continuar o backup',
    );
  }
  final database = job.database ?? 'de destino';
  return (
    title: 'Cancelar a restauração?',
    message: job.cancel == 'puts_back'
        ? 'O conteúdo do banco $database já foi apagado para ser trocado. '
              'Cancelar devolve o que ele tinha antes, pela cópia de segurança '
              'feita no começo. Isso pode demorar, e até terminar o banco '
              'fica incompleto.'
        : 'Nenhum banco que já existia foi alterado, e continua assim. Se um '
              'banco novo estava sendo criado, ele é apagado.',
    confirmLabel: 'Cancelar restauração',
    keepLabel: 'Continuar a restauração',
  );
}

/// Quando sai o próximo backup automático, ou por que não vai sair nenhum.
String describeNextDatabaseBackup(
  DatabaseConnectionResponse conn, {
  required DateTime now,
}) {
  if (conn.storageDestinationId == null) return 'Sem destino, não há backup';
  if (!conn.backupEnabled) return 'Só manual (automático desligado)';
  final next = DateTime.tryParse(conn.nextBackupAt ?? '');
  if (next == null) return 'A cada ${conn.backupIntervalHours} h';
  // Vencido conta como "agora": o próximo ciclo do servidor o pega.
  return next.isBefore(now.add(const Duration(minutes: 1)))
      ? 'Nos próximos minutos'
      : formatDateTime(conn.nextBackupAt);
}

/// O job terminou há pouco e ainda é novidade para quem olha o card.
bool isRecentDatabaseJob(DatabaseJobSnapshot job, {required DateTime now}) {
  if (job.isRunning) return true;
  final finishedAt = DateTime.tryParse(job.finishedAt ?? job.startedAt);
  return finishedAt == null ||
      now.difference(finishedAt) < const Duration(hours: 24);
}

/// Nome de banco que o servidor aceita na restauração (`validate_database_name`).
final RegExp _databaseNamePattern = RegExp(r'^[A-Za-z_][A-Za-z0-9_-]{0,62}$');

/// Motivo de o nome não servir, ou nulo quando serve.
String? validateDatabaseName(String raw) {
  final name = raw.trim();
  if (name.isEmpty) return 'Informe o nome do banco.';
  if (_databaseNamePattern.hasMatch(name)) return null;
  if (name.length > 63) return 'Use no máximo 63 caracteres.';
  return RegExp(r'^[A-Za-z_]').hasMatch(name)
      ? 'Use só letras sem acento, números, "_" e "-".'
      : 'Comece com uma letra ou "_".';
}

/// Sugestão de nome para restaurar ao lado do original: válida e com a data
/// inteira, mesmo quando o nome de origem é comprido.
String suggestRestoredDatabaseName(String source, DateTime today) {
  var base = sanitizeFileSlug(
    source,
    fallback: 'banco',
  ).replaceAll(RegExp(r'[^a-z0-9_]'), '_');
  if (!RegExp(r'^[a-z_]').hasMatch(base)) base = '_$base';
  final suffix = '_restaurado_${formatFileTimestamp(today).substring(0, 8)}';
  final room = 63 - suffix.length;
  if (base.length > room) base = base.substring(0, room);
  return '$base$suffix';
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

/// Mapeia diretamente `conn.addressAdvice` calculado pelo backend (fonte única
/// de verdade para sugestões de vínculo/verificação de endereço).
DatabaseAddressAdvice resolveDatabaseAddressAdvice(
  DatabaseConnectionResponse conn,
) {
  return switch (conn.addressAdvice) {
    'link_container' => DatabaseAddressAdvice.linkContainer,
    'follow_container' => DatabaseAddressAdvice.followContainer,
    'verified' => DatabaseAddressAdvice.addressResolved,
    _ => DatabaseAddressAdvice.none,
  };
}

/// Formata `addressVerifiedAt` (ISO 8601 / RFC 3339) no horário local `HH:MM`,
/// retornando `null` quando ausente ou inválido.
String? formatDatabaseVerifiedTime(String? isoTimestamp) {
  final local = parseDateOrNull(isoTimestamp);
  if (local == null) return null;
  final hh = local.hour.toString().padLeft(2, '0');
  final mm = local.minute.toString().padLeft(2, '0');
  return '$hh:$mm';
}

/// Mensagem do painel verde de confirmação quando o endereço foi verificado.
String formatDatabaseAddressVerifiedMessage(DatabaseConnectionResponse conn) {
  final addr = '${conn.host}:${conn.port}';
  final verifiedTime = formatDatabaseVerifiedTime(conn.addressVerifiedAt);
  if (verifiedTime == null) {
    return 'Endereço confirmado ($addr). Faça um backup para confirmar.';
  }
  return 'Endereço confirmado ($addr) às $verifiedTime. Faça um backup para confirmar.';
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
