import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/database_models.dart';
import 'package:netmonitor_app/features/servers/providers/databases_provider.dart';
import 'package:netmonitor_app/features/servers/utils/database_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Widget reutilizável de progresso ao vivo (via SSE `database_jobs:updated`).
/// Enquanto dá para cancelar, traz o botão — e o aviso do que cancelar faz.
class DatabaseJobProgressBanner extends ConsumerStatefulWidget {
  const DatabaseJobProgressBanner({super.key, required this.job});

  final DatabaseJobSnapshot job;

  @override
  ConsumerState<DatabaseJobProgressBanner> createState() =>
      _DatabaseJobProgressBannerState();
}

class _DatabaseJobProgressBannerState
    extends ConsumerState<DatabaseJobProgressBanner> {
  bool _sending = false;

  Future<void> _cancel() async {
    if (_sending) return;
    // O efeito confirmado é o que estava na tela, mesmo que ele mude com o
    // diálogo aberto: aí o servidor recusa.
    final job = widget.job;
    final text = describeDatabaseJobCancel(job);
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: text.title,
      message: text.message,
      confirmLabel: text.confirmLabel,
      cancelLabel: text.keepLabel,
      tone: job.cancel == 'puts_back'
          ? SemanticTone.error
          : SemanticTone.warning,
    );
    if (!confirmed || !mounted) return;
    final messenger = ScaffoldMessenger.of(context);
    setState(() => _sending = true);
    try {
      await ref.read(databasesProvider.notifier).cancelJob(job);
    } catch (err) {
      messenger.showSnackBar(
        SnackBar(content: Text('Não cancelado: ${describeActionError(err)}')),
      );
    } finally {
      if (mounted) setState(() => _sending = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final job = widget.job;
    final cancelling = job.isRunning && job.cancelling;
    final tone = switch (job.status) {
      'success' => SemanticTone.success,
      'failed' => SemanticTone.error,
      'cancelled' => SemanticTone.warning,
      _ => cancelling ? SemanticTone.warning : SemanticTone.info,
    };
    final kindLabel = job.kind == 'restore' ? 'Restauração' : 'Backup';
    // Com um banco só, "0 de 1" pareceria parado até o fim.
    final progressValue = (job.databasesTotal > 1 && job.databasesDone > 0)
        ? (job.databasesDone / job.databasesTotal).clamp(0.0, 1.0)
        : null;

    return NestedPanel(
      tone: tone,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Row(
            children: <Widget>[
              if (job.isRunning)
                const SizedBox(
                  width: 16,
                  height: 16,
                  child: CircularProgressIndicator(strokeWidth: 2),
                )
              else
                Icon(switch (job.status) {
                  'success' => Icons.check_circle,
                  'cancelled' => Icons.cancel_outlined,
                  _ => Icons.error_outline,
                }, size: 18),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  '$kindLabel · ${job.database ?? job.stage}',
                  style: context.textTheme.labelLarge?.copyWith(
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              Text(
                switch (job.status) {
                  'running' => cancelling ? 'Cancelando...' : 'Em andamento',
                  'success' => 'Concluído',
                  'cancelled' => 'Cancelado',
                  _ => 'Falhou',
                },
                style: context.textTheme.labelSmall?.copyWith(
                  fontWeight: FontWeight.w700,
                ),
              ),
            ],
          ),
          if (job.isRunning) ...<Widget>[
            const SizedBox(height: 8),
            LinearProgressIndicator(value: progressValue),
          ],
          const SizedBox(height: 6),
          Text(
            job.message ??
                'Etapa: ${job.stage} · ${formatInteger(job.rows)} linhas · ${formatBytes(job.bytes)}'
                    '${job.databasesTotal > 1 ? ' · ${job.databasesDone}/${job.databasesTotal} bancos' : ''}',
            style: context.textTheme.bodySmall,
          ),
          if (job.canCancel) ...<Widget>[
            const SizedBox(height: 8),
            Align(
              alignment: Alignment.centerRight,
              child: OutlinedButton.icon(
                style: OutlinedButton.styleFrom(
                  foregroundColor: context.semanticColors.error,
                  side: BorderSide(color: context.semanticColors.error),
                ),
                onPressed: _sending ? null : _cancel,
                icon: const Icon(Icons.stop_circle_outlined, size: 18),
                label: Text(_sending ? 'Pedindo...' : 'Cancelar'),
              ),
            ),
          ],
        ],
      ),
    );
  }
}

/// Diálogo reutilizável de restauração de backup de banco de dados.
/// Usado em `DatabasesBackupTab` (BackupPage) E em `DeployRunDialog` (DeploysPage).
Future<void> showDatabaseRestoreDialog(
  BuildContext context, {
  required int backupId,
  required String sourceDatabaseName,
  required int sourceConnectionId,
  String? sourceEngine,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Restaurar banco $sourceDatabaseName',
    subtitle: 'Cópia #$backupId',
    maxWidth: 620,
    builder: (_) => _DatabaseRestoreBody(
      backupId: backupId,
      sourceDatabaseName: sourceDatabaseName,
      sourceConnectionId: sourceConnectionId,
      sourceEngine: sourceEngine,
    ),
  );
}

class _DatabaseRestoreBody extends ConsumerStatefulWidget {
  const _DatabaseRestoreBody({
    required this.backupId,
    required this.sourceDatabaseName,
    required this.sourceConnectionId,
    this.sourceEngine,
  });

  final int backupId;
  final String sourceDatabaseName;
  final int sourceConnectionId;
  final String? sourceEngine;

  @override
  ConsumerState<_DatabaseRestoreBody> createState() =>
      _DatabaseRestoreBodyState();
}

class _DatabaseRestoreBodyState extends ConsumerState<_DatabaseRestoreBody> {
  int? _targetConnectionId;
  String _mode = 'new_database'; // 'new_database' | 'replace'
  late final TextEditingController _targetDbController;
  final TextEditingController _confirmController = TextEditingController();
  bool _submitting = false;
  String? _error;
  bool _started = false;

  @override
  void initState() {
    super.initState();
    _targetDbController = TextEditingController(
      text: suggestRestoredDatabaseName(
        widget.sourceDatabaseName,
        DateTime.now(),
      ),
    );
    _targetConnectionId = widget.sourceConnectionId;
    Future<void>.microtask(() async {
      final state = ref.read(databasesProvider);
      if (!state.loaded) {
        await ref.read(databasesProvider.notifier).fetchConnections();
      }
    });
  }

  @override
  void dispose() {
    _targetDbController.dispose();
    _confirmController.dispose();
    super.dispose();
  }

  /// PostgreSQL ou MySQL/MariaDB; nulo quando não dá para saber.
  String? _family(List<DatabaseConnectionResponse> connections) {
    for (final c in connections) {
      if (c.id == widget.sourceConnectionId) return c.protocolFamily;
    }
    final engine = widget.sourceEngine;
    if (engine == null) return null;
    return engine == 'postgres' ? 'postgres' : 'mysql';
  }

  List<DatabaseConnectionResponse> _compatible(
    List<DatabaseConnectionResponse> connections,
  ) {
    final family = _family(connections);
    return connections
        .where((c) => family == null || c.protocolFamily == family)
        .toList(growable: false);
  }

  /// A conexão que vai receber os dados. Nunca escolhe outra no lugar da que
  /// sumiu da lista: substituir o banco do servidor errado não tem volta.
  DatabaseConnectionResponse? _target(
    List<DatabaseConnectionResponse> connections,
  ) {
    for (final c in _compatible(connections)) {
      if (c.id == _targetConnectionId) return c;
    }
    return null;
  }

  /// Motivo de o nome do banco novo não servir. O de origem sempre serve: o
  /// servidor já o aceitou, e é com ele que se recria um banco que sumiu.
  String? _newNameError() {
    final name = _targetDbController.text.trim();
    return name == widget.sourceDatabaseName
        ? null
        : validateDatabaseName(name);
  }

  Future<void> _submit() async {
    if (_submitting) return;
    final target = _target(ref.read(databasesProvider).connections);
    if (target == null) {
      setState(() => _error = 'Escolha a conexão de destino.');
      return;
    }
    final dbName = _mode == 'new_database'
        ? _targetDbController.text.trim()
        : widget.sourceDatabaseName;
    final nameError = _mode == 'new_database' ? _newNameError() : null;
    if (nameError != null) {
      setState(() => _error = nameError);
      return;
    }
    if (_mode == 'replace' && _confirmController.text.trim() != dbName) {
      setState(
        () => _error =
            'Digite exatamente "$dbName" para confirmar a substituição.',
      );
      return;
    }

    setState(() {
      _submitting = true;
      _error = null;
    });
    try {
      await ref
          .read(databasesProvider.notifier)
          .restore(
            widget.backupId,
            DatabaseRestoreInput(
              targetConnectionId: target.id,
              database: dbName,
              mode: _mode,
              confirmDatabase: _mode == 'replace'
                  ? _confirmController.text.trim()
                  : null,
            ),
          );
      if (!mounted) return;
      setState(() {
        _submitting = false;
        _started = true;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _submitting = false;
        _error = describeActionError(
          err,
          fallback: 'Falha ao iniciar a restauração do banco.',
        );
      });
    }
  }

  Widget _buildProgress(DatabaseJobSnapshot? job, {required bool rollsBack}) {
    final (SemanticTone tone, String hint) = switch (job?.status) {
      null => (
        SemanticTone.warning,
        'O servidor não informa mais esta restauração (pode ter reiniciado). '
            'Confira o banco antes de tentar de novo.',
      ),
      'success' => (
        SemanticTone.success,
        'O banco ${job!.database ?? ''} está pronto. Confira os dados antes de '
            'apontar o sistema para ele.',
      ),
      'failed' => (
        SemanticTone.warning,
        _mode == 'new_database'
            ? 'O banco atual não foi alterado. Corrija o motivo acima e tente '
                  'de novo.'
            : rollsBack
            ? 'O banco continua como estava. Corrija o motivo acima e tente '
                  'de novo.'
            : 'O motivo acima diz como o banco ficou. Se algo se perdeu, a '
                  'cópia feita antes da troca está no histórico da conexão.',
      ),
      'cancelled' => (
        SemanticTone.info,
        'A restauração foi interrompida a pedido; o texto acima diz como o '
            'servidor ficou. Para restaurar esta cópia, comece de novo.',
      ),
      _ => (
        SemanticTone.info,
        'Pode fechar esta janela: a restauração continua no servidor e o '
            'andamento aparece no card do banco.',
      ),
    };
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (job != null) ...<Widget>[
          DatabaseJobProgressBanner(job: job),
          const SizedBox(height: 10),
        ],
        NestedPanel(tone: tone, child: Text(hint)),
        const SizedBox(height: 16),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            if (job?.status == 'failed' || job?.status == 'cancelled')
              OutlinedButton.icon(
                onPressed: () => setState(() {
                  _started = false;
                  _confirmController.clear();
                }),
                icon: const Icon(Icons.refresh, size: 16),
                label: const Text('Tentar de novo'),
              ),
            FilledButton(
              onPressed: () => Navigator.of(context).pop(),
              child: const Text('Fechar'),
            ),
          ],
        ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    final dbState = ref.watch(databasesProvider);
    final compatible = _compatible(dbState.connections);
    final target = _target(dbState.connections);
    if (_started) {
      return _buildProgress(
        target == null ? null : dbState.jobFor('restore', target.id),
        rollsBack: target?.protocolFamily == 'postgres',
      );
    }

    if (dbState.connections.isEmpty) {
      return dbState.error != null
          ? InlineErrorPanel(
              message: dbState.error!,
              onRetry: () =>
                  ref.read(databasesProvider.notifier).fetchConnections(),
            )
          : dbState.loaded
          ? const NestedPanel(
              tone: SemanticTone.warning,
              child: Text(
                'Nenhuma conexão de banco cadastrada para receber esta cópia. '
                'Cadastre uma na aba Bancos de dados.',
              ),
            )
          : const LoadingStateView(message: 'Carregando conexões...');
    }

    final nameError = _newNameError();
    final canSubmit =
        !_submitting &&
        target != null &&
        (_mode == 'new_database'
            ? nameError == null
            : _confirmController.text.trim() == widget.sourceDatabaseName);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (compatible.isEmpty)
          const NestedPanel(
            tone: SemanticTone.warning,
            child: Text(
              'Nenhuma conexão do mesmo tipo de banco para receber esta cópia. '
              'Cadastre uma na aba Bancos de dados.',
            ),
          )
        else
          AppDropdownFormField<int>(
            key: ValueKey<int?>(target?.id),
            initialValue: target?.id,
            hint: const Text('Escolha onde restaurar'),
            decoration: const InputDecoration(
              labelText: 'Conexão de destino',
              helperText: 'Só aparecem conexões do mesmo tipo de banco.',
              helperMaxLines: 2,
            ),
            items: compatible
                .map(
                  (c) => DropdownMenuItem<int>(
                    value: c.id,
                    child: Text(
                      '${c.name} (${c.engineLabel} · ${c.host}:${c.port})',
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                )
                .toList(growable: false),
            // Outro alvo pede outra confirmação.
            onChanged: (v) => setState(() {
              _targetConnectionId = v;
              _confirmController.clear();
              _error = null;
            }),
          ),
        const SizedBox(height: 14),
        SegmentedButton<String>(
          showSelectedIcon: false,
          segments: const <ButtonSegment<String>>[
            ButtonSegment(
              value: 'new_database',
              label: Text(
                'Novo banco',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
              icon: Icon(Icons.add_circle_outline, size: 17),
            ),
            ButtonSegment(
              value: 'replace',
              label: Text(
                'Substituir atual',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
              icon: Icon(Icons.warning_amber_rounded, size: 17),
            ),
          ],
          selected: <String>{_mode},
          onSelectionChanged: (set) => setState(() {
            _mode = set.first;
            _confirmController.clear();
            _error = null;
          }),
        ),
        const SizedBox(height: 14),
        if (_mode == 'new_database') ...<Widget>[
          TextField(
            controller: _targetDbController,
            autocorrect: false,
            onChanged: (_) => setState(() => _error = null),
            decoration: InputDecoration(
              labelText: 'Nome do novo banco',
              helperText:
                  'O banco atual não é tocado. Se a restauração falhar, o novo é removido.',
              helperMaxLines: 2,
              errorText: nameError,
            ),
          ),
        ] else ...<Widget>[
          _ReplaceWarning(database: widget.sourceDatabaseName, target: target),
          const SizedBox(height: 12),
          TextField(
            controller: _confirmController,
            autocorrect: false,
            onChanged: (_) => setState(() {}),
            decoration: InputDecoration(
              labelText: 'Digite "${widget.sourceDatabaseName}" para confirmar',
            ),
          ),
        ],
        if (_error != null) ...<Widget>[
          const SizedBox(height: 12),
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
        ],
        const SizedBox(height: 16),
        Align(
          alignment: Alignment.centerRight,
          child: FilledButton.icon(
            onPressed: canSubmit ? _submit : null,
            icon: _submitting
                ? const SizedBox(
                    width: 16,
                    height: 16,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  )
                : const Icon(Icons.settings_backup_restore),
            label: Text(
              _submitting
                  ? 'Iniciando...'
                  : (_mode == 'replace'
                        ? 'Substituir banco'
                        : 'Restaurar agora'),
            ),
          ),
        ),
      ],
    );
  }
}

/// Em qual banco se grava, o que se perde e o que acontece se falhar no meio.
class _ReplaceWarning extends StatelessWidget {
  const _ReplaceWarning({required this.database, required this.target});

  final String database;
  final DatabaseConnectionResponse? target;

  @override
  Widget build(BuildContext context) {
    final conn = target;
    return NestedPanel(
      tone: SemanticTone.error,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Text(
            conn == null
                ? 'O banco $database será apagado e trocado pela cópia.'
                : 'O banco $database em ${conn.name} (${conn.host}:${conn.port}) '
                      'será apagado e trocado pela cópia.',
            style: const TextStyle(fontWeight: FontWeight.w700),
          ),
          const SizedBox(height: 6),
          const Text('Tudo o que mudou depois da cópia se perde.'),
          if (conn != null) ...<Widget>[
            const SizedBox(height: 6),
            Text(
              conn.protocolFamily == 'postgres'
                  ? 'O conteúdo atual não é guardado antes: se puder precisar '
                        'dele, feche e faça um backup primeiro. Se a '
                        'restauração falhar, o banco volta a ficar como estava.'
                  : 'Antes de apagar, o servidor guarda o conteúdo atual no '
                        'histórico da conexão e o devolve se a restauração '
                        'falhar. Sem conseguir guardar, nada é alterado.',
            ),
          ],
        ],
      ),
    );
  }
}
