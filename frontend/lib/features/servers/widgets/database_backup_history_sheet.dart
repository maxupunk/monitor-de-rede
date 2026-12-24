import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/file_download.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/database_models.dart';
import 'package:netmonitor_app/features/servers/providers/databases_provider.dart';
import 'package:netmonitor_app/features/servers/providers/storages_provider.dart';
import 'package:netmonitor_app/features/servers/utils/latest_request.dart';
import 'package:netmonitor_app/features/servers/widgets/database_restore_dialog.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Arquivo escolhido para "Importar cópia".
typedef PickedDatabaseBackupFile = ({String name, Uint8List bytes});

/// Quem escolhe o arquivo (o seletor do sistema; trocável nos testes).
typedef DatabaseBackupFilePicker = Future<PickedDatabaseBackupFile?> Function();

/// O seletor do sistema, restrito ao `.sql.gz` que o "Baixar" entrega.
Future<PickedDatabaseBackupFile?> pickDatabaseBackupFile() async {
  final file = await FilePicker.pickFile(
    type: FileType.custom,
    allowedExtensions: <String>['gz'],
  );
  if (file == null) return null;
  // Arquivo que não é cópia nem é lido: quem chama recusa pelo nome.
  if (!isDatabaseBackupFileName(file.name)) {
    return (name: file.name, bytes: Uint8List(0));
  }
  return (name: file.name, bytes: await file.readAsBytes());
}

/// As cópias baixadas do histórico são `.sql.gz`.
bool isDatabaseBackupFileName(String name) =>
    name.toLowerCase().endsWith('.gz');

/// Abre o histórico de cópias de uma conexão de banco de dados.
Future<void> showDatabaseBackupHistorySheet(
  BuildContext context, {
  required DatabaseConnectionResponse connection,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Histórico de cópias · ${connection.name}',
    subtitle:
        '${connection.engineLabel} · ${connection.host}:${connection.port}',
    maxWidth: 740,
    builder: (_) => DatabaseBackupHistoryBody(connection: connection),
  );
}

class DatabaseBackupHistoryBody extends ConsumerStatefulWidget {
  const DatabaseBackupHistoryBody({
    super.key,
    required this.connection,
    this.pickFile = pickDatabaseBackupFile,
  });
  final DatabaseConnectionResponse connection;
  final DatabaseBackupFilePicker pickFile;

  @override
  ConsumerState<DatabaseBackupHistoryBody> createState() =>
      _DatabaseBackupHistoryBodyState();
}

class _DatabaseBackupHistoryBodyState
    extends ConsumerState<DatabaseBackupHistoryBody> {
  List<DatabaseBackupResponse> _items = const <DatabaseBackupResponse>[];
  bool _loading = true;
  String? _error;
  String _statusFilter = 'all';
  final LatestRequest _historyRequest = LatestRequest();

  /// O servidor devolve todas as cópias guardadas; a tela as mostra aos poucos.
  static const int _pageSize = 30;
  int _visible = _pageSize;

  final Set<int> _downloadingIds = <int>{};
  String? _downloadError;

  // "Importar cópia": envio em curso, falha ou o resultado para restaurar.
  String? _importName;
  int _importSent = 0;
  int _importTotal = 0;
  String? _importError;
  DatabaseBackupImportResult? _imported;

  bool _picking = false;
  bool get _importing => _picking || _importName != null;
  bool get _hasStorage => widget.connection.storageDestinationId != null;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(_load);
  }

  Future<void> _load() async {
    final ticket = _historyRequest.begin();
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final list = await ref
          .read(databasesProvider.notifier)
          .history(widget.connection.id);
      if (!mounted || !_historyRequest.isCurrent(ticket)) return;
      setState(() {
        _items = list;
        _loading = false;
      });
    } catch (err) {
      if (!mounted || !_historyRequest.isCurrent(ticket)) return;
      setState(() {
        _error = describeError(
          err,
          fallback: 'Erro ao carregar histórico de cópias.',
        );
        _loading = false;
      });
    }
  }

  Future<void> _download(DatabaseBackupResponse item) async {
    if (item.storageDestinationId == null || item.objectKey == null) return;
    setState(() {
      _downloadingIds.add(item.id);
      _downloadError = null;
    });
    try {
      final res = await ref
          .read(storagesProvider.notifier)
          .downloadObject(item.storageDestinationId!, item.objectKey!);
      if (!mounted) return;
      final safeDb = sanitizeFileSlug(item.databaseName, fallback: 'backup');
      await saveOrShareBytes(
        context: context,
        bytes: res.bytes,
        filename: res.filename ?? '$safeDb-${item.id}.sql.gz',
        mimeType: 'application/gzip',
      );
    } catch (err) {
      if (!mounted) return;
      setState(
        () => _downloadError =
            'Não foi possível baixar a cópia: ${describeError(err)}',
      );
    } finally {
      if (mounted) setState(() => _downloadingIds.remove(item.id));
    }
  }

  Future<void> _import() async {
    setState(() {
      _picking = true;
      _importError = null;
    });
    final PickedDatabaseBackupFile? chosen;
    try {
      chosen = await widget.pickFile();
    } catch (err) {
      if (mounted) {
        setState(() {
          _picking = false;
          _importError = describeError(
            err,
            fallback: 'Não foi possível abrir o arquivo escolhido.',
          );
        });
      }
      return;
    }
    if (!mounted) return;
    setState(() => _picking = false);
    if (chosen == null) return;
    final picked = chosen;
    if (!isDatabaseBackupFileName(picked.name)) {
      setState(() {
        _imported = null;
        _importError =
            'Escolha o arquivo .sql.gz baixado do histórico de cópias.';
      });
      return;
    }
    setState(() {
      _importName = picked.name;
      _importSent = 0;
      _importTotal = picked.bytes.length;
      _importError = null;
      _imported = null;
    });
    try {
      final result = await ref
          .read(databasesProvider.notifier)
          .importBackup(
            widget.connection.id,
            picked.bytes,
            onSendProgress: (sent, total) {
              if (!mounted) return;
              setState(() {
                _importSent = sent;
                _importTotal = total > 0 ? total : picked.bytes.length;
              });
            },
          );
      if (!mounted) return;
      setState(() {
        _importName = null;
        _imported = result;
        _statusFilter = 'all';
      });
      await _load();
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _importName = null;
        _importError = describeError(
          err,
          fallback: 'Não foi possível importar a cópia.',
        );
      });
    }
  }

  Future<void> _restore(DatabaseBackupResponse item) =>
      showDatabaseRestoreDialog(
        context,
        backupId: item.id,
        sourceDatabaseName: item.databaseName,
        sourceConnectionId: widget.connection.id,
        sourceEngine: widget.connection.engine,
      );

  Widget _buildImportFeedback(BuildContext context) {
    if (_importName != null) {
      // Enviado não é importado: o servidor ainda confere o arquivo inteiro.
      final sent = _importTotal > 0 && _importSent >= _importTotal;
      final fraction = _importTotal > 0
          ? (_importSent / _importTotal).clamp(0.0, 1.0)
          : null;
      return NestedPanel(
        tone: SemanticTone.info,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Text(
              'Importando $_importName',
              style: const TextStyle(fontWeight: FontWeight.w700),
            ),
            const SizedBox(height: 8),
            LinearProgressIndicator(value: sent ? null : fraction),
            const SizedBox(height: 6),
            Text(
              sent
                  ? 'Enviado. Conferindo o arquivo no servidor...'
                  : 'Enviando: ${formatBytes(_importSent)} / ${formatBytes(_importTotal)}',
              style: context.textTheme.bodySmall,
            ),
          ],
        ),
      );
    }
    if (_importError != null) {
      return NestedPanel(
        tone: SemanticTone.error,
        child: Row(
          children: <Widget>[
            Expanded(child: Text(_importError!)),
            IconButton(
              tooltip: 'Fechar aviso',
              onPressed: () => setState(() => _importError = null),
              icon: const Icon(Icons.close, size: 18),
            ),
          ],
        ),
      );
    }
    final imported = _imported;
    if (imported == null) return const SizedBox.shrink();
    final backup = imported.backup;
    final origin = <String>[
      imported.engineLabel,
      if (imported.serverVersion != null) imported.serverVersion!,
    ].where((part) => part.isNotEmpty).join(' ');
    return NestedPanel(
      tone: SemanticTone.success,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Text(
            'Cópia de ${backup.databaseName} importada para o histórico',
            style: const TextStyle(fontWeight: FontWeight.w700),
          ),
          const SizedBox(height: 6),
          Text(
            <String>[
              if (origin.isNotEmpty) 'Origem: $origin',
              if (imported.generatedAt != null)
                'gerada em ${formatDateTime(imported.generatedAt)}',
              '${formatInteger(backup.tables)} tabelas',
              formatBytes(backup.sizeBytes),
            ].join(' · '),
            style: context.textTheme.bodySmall,
          ),
          const SizedBox(height: 6),
          Text(
            'Nada foi alterado no banco ainda. Ao restaurar, você escolhe '
            'entre criar um banco novo ou substituir o atual — a substituição '
            'pede o nome do banco digitado.',
            style: context.textTheme.bodySmall,
          ),
          const SizedBox(height: 10),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: <Widget>[
              FilledButton.icon(
                onPressed: () => _restore(backup),
                icon: const Icon(Icons.settings_backup_restore, size: 16),
                label: const Text('Restaurar agora'),
              ),
              TextButton(
                onPressed: () => setState(() => _imported = null),
                child: const Text('Restaurar depois'),
              ),
            ],
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    // Um backup que começa ou termina com o histórico aberto entra na lista; a
    // restauração também, pela cópia de segurança que ela faz.
    for (final kind in const <String>['backup', 'restore']) {
      ref.listen(
        databasesProvider.select((s) {
          final job = s.jobFor(kind, widget.connection.id);
          return (job?.id, job?.status);
        }),
        (_, next) {
          if (next.$1 != null) _load();
        },
      );
    }

    final filtered = _items
        .where((i) {
          if (_statusFilter == 'success') return i.status == 'success';
          if (_statusFilter == 'failed') return i.status == 'failed';
          return true;
        })
        .toList(growable: false);

    final okCount = _items.where((i) => i.status == 'success').length;
    final failCount = _items.where((i) => i.status == 'failed').length;
    final totalBytes = _items.fold<int>(0, (acc, i) => acc + i.sizeBytes);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Wrap(
          spacing: 8,
          runSpacing: 8,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: <Widget>[
            SemanticChip(
              label: countNoun(okCount, 'concluída'),
              tone: SemanticTone.success,
              compact: true,
            ),
            SemanticChip(
              label: formatBytes(totalBytes),
              tone: SemanticTone.info,
              compact: true,
            ),
            if (failCount > 0)
              SemanticChip(
                label: countNoun(failCount, 'falha'),
                tone: SemanticTone.error,
                compact: true,
              ),
            OutlinedButton.icon(
              onPressed: _loading ? null : _load,
              icon: const Icon(Icons.refresh, size: 16),
              label: const Text('Atualizar'),
            ),
            FilledButton.tonalIcon(
              onPressed: _importing || !_hasStorage ? null : _import,
              icon: const Icon(Icons.upload_file_outlined, size: 16),
              label: const Text('Importar cópia'),
            ),
          ],
        ),
        if (!_hasStorage) ...<Widget>[
          const SizedBox(height: 10),
          const NestedPanel(
            tone: SemanticTone.warning,
            child: Text(
              'Para importar uma cópia, escolha antes um destino de '
              'armazenamento em "Configurar backup" desta conexão — é lá que '
              'o arquivo fica guardado.',
            ),
          ),
        ],
        if (_importName != null ||
            _importError != null ||
            _imported != null) ...<Widget>[
          const SizedBox(height: 10),
          _buildImportFeedback(context),
        ],
        const SizedBox(height: 10),
        SegmentedButton<String>(
          showSelectedIcon: false,
          style: SegmentedButton.styleFrom(
            visualDensity: VisualDensity.compact,
            padding: const EdgeInsets.symmetric(horizontal: 8),
          ),
          segments: const <ButtonSegment<String>>[
            ButtonSegment<String>(
              value: 'all',
              label: Text('Todas', maxLines: 1, softWrap: false),
            ),
            ButtonSegment<String>(
              value: 'success',
              label: Text('Concluídas', maxLines: 1, softWrap: false),
            ),
            ButtonSegment<String>(
              value: 'failed',
              label: Text('Falhas', maxLines: 1, softWrap: false),
            ),
          ],
          selected: <String>{_statusFilter},
          onSelectionChanged: (set) => setState(() {
            _statusFilter = set.first;
            _visible = _pageSize;
          }),
        ),
        const SizedBox(height: 12),
        if (_downloadError != null) ...<Widget>[
          NestedPanel(tone: SemanticTone.error, child: Text(_downloadError!)),
          const SizedBox(height: 10),
        ],
        if (_error != null) ...<Widget>[
          InlineErrorPanel(message: _error!, onRetry: _load),
          const SizedBox(height: 10),
        ],
        if (_loading && _items.isEmpty)
          const LoadingStateView(message: 'Carregando histórico...')
        else if (_items.isEmpty && _error != null)
          const SizedBox.shrink()
        else if (_items.isNotEmpty && filtered.isEmpty)
          EmptyStateView(
            title: _statusFilter == 'failed'
                ? 'Nenhuma falha registrada'
                : 'Nenhuma cópia concluída',
            icon: _statusFilter == 'failed'
                ? Icons.check_circle_outline
                : Icons.inbox_outlined,
          )
        else if (filtered.isEmpty)
          EmptyStateView(
            title: 'Nenhuma cópia registrada',
            description: _hasStorage
                ? 'Tem um .sql.gz baixado antes? Use "Importar cópia" para '
                      'trazê-lo de volta e restaurar.'
                : null,
          )
        else ...<Widget>[
          for (final item in filtered.take(_visible))
            Padding(
              padding: const EdgeInsets.only(bottom: 8),
              child: _HistoryTile(
                item: item,
                downloading: _downloadingIds.contains(item.id),
                onDownload: () => _download(item),
                onRestore: () => _restore(item),
              ),
            ),
          if (filtered.length > _visible)
            OutlinedButton(
              onPressed: () => setState(() => _visible += _pageSize),
              child: Text(
                'Mostrar mais (${filtered.length - _visible} restantes)',
              ),
            ),
        ],
      ],
    );
  }
}

class _HistoryTile extends StatelessWidget {
  const _HistoryTile({
    required this.item,
    required this.downloading,
    required this.onDownload,
    required this.onRestore,
  });

  final DatabaseBackupResponse item;
  final bool downloading;
  final VoidCallback onDownload;
  final VoidCallback onRestore;

  @override
  Widget build(BuildContext context) {
    final (String statusLabel, SemanticTone statusTone) = switch (item.status) {
      'success' => ('Concluído', SemanticTone.success),
      'failed' => ('Falhou', SemanticTone.error),
      'cancelled' => ('Cancelado', SemanticTone.warning),
      _ => ('Em andamento', SemanticTone.info),
    };
    // Excluir o destino mantém a linha do histórico, mas o arquivo só se
    // alcança por ele.
    final reachable =
        item.storageDestinationId != null && item.objectKey != null;

    return NestedPanel(
      tone: item.status == 'failed' ? SemanticTone.error : null,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Row(
            children: <Widget>[
              Expanded(
                child: Text(
                  item.databaseName,
                  style: const TextStyle(fontWeight: FontWeight.w700),
                ),
              ),
              if (item.isImported) ...<Widget>[
                const SemanticChip(
                  label: 'Importada',
                  tone: SemanticTone.info,
                  compact: true,
                ),
                const SizedBox(width: 6),
              ],
              SemanticChip(label: statusLabel, tone: statusTone, compact: true),
            ],
          ),
          const SizedBox(height: 4),
          Text(
            <String>[
              item.isImported
                  ? 'Importada em ${formatDateTime(item.startedAt)}'
                  : formatDateTime(item.startedAt),
              if (item.trigger == 'scheduled') 'automática',
              if (item.trigger == 'pre_deploy') 'antes de um deploy',
              if (item.trigger == 'pre_restore') 'antes de uma restauração',
              if (item.status == 'success') ...<String>[
                formatBytes(item.sizeBytes),
                countNoun(item.tables, 'tabela'),
                if (!item.isImported) formatElapsedMs(item.durationMs),
              ],
            ].join(' · '),
            style: context.textTheme.bodySmall,
          ),
          if (item.error != null && item.error!.isNotEmpty) ...<Widget>[
            const SizedBox(height: 4),
            Text(
              item.error!,
              style: context.textTheme.bodySmall?.copyWith(
                color: item.status == 'cancelled'
                    ? context.colorScheme.onSurface
                    : context.semanticColors.error,
              ),
            ),
          ],
          if (item.warnings.isNotEmpty) ...<Widget>[
            const SizedBox(height: 8),
            NestedPanel(
              tone: SemanticTone.warning,
              padding: const EdgeInsets.all(10),
              child: Text(
                item.warnings.join('\n'),
                style: context.textTheme.bodySmall,
              ),
            ),
          ],
          if (item.status == 'success' && !reachable) ...<Widget>[
            const SizedBox(height: 4),
            Text(
              'O destino desta cópia foi excluído. Se ainda tiver o arquivo, '
              'use "Importar cópia" para restaurá-lo.',
              style: context.textTheme.bodySmall,
            ),
          ],
          if (item.status == 'success' && reachable) ...<Widget>[
            const SizedBox(height: 8),
            Wrap(
              spacing: 8,
              runSpacing: 8,
              children: <Widget>[
                OutlinedButton.icon(
                  onPressed: downloading ? null : onDownload,
                  icon: downloading
                      ? const SizedBox(
                          width: 16,
                          height: 16,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        )
                      : const Icon(Icons.download, size: 16),
                  label: Text(downloading ? 'Baixando...' : 'Baixar .sql.gz'),
                ),
                FilledButton.tonalIcon(
                  onPressed: onRestore,
                  icon: const Icon(Icons.settings_backup_restore, size: 16),
                  label: const Text('Restaurar'),
                ),
              ],
            ),
          ],
        ],
      ),
    );
  }
}
