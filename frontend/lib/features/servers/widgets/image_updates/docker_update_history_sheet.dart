import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/image_update_models.dart';
import 'package:netmonitor_app/features/servers/providers/image_updates_provider.dart';
import 'package:netmonitor_app/features/servers/utils/image_update_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_action_feedback.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Folha de histórico paginado de atualizações de imagens (§7).
Future<void> showDockerUpdateHistorySheet(
  BuildContext context, {
  required String hostKey,
  String? containerName,
  bool canAdmin = false,
  bool hostCanUpdate = false,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: containerName != null
        ? 'Histórico · $containerName'
        : 'Histórico de atualizações',
    subtitle: 'De/para digest, gatilho, resultado e log de execução',
    maxWidth: 740,
    builder: (_) => _DockerUpdateHistoryBody(
      hostKey: hostKey,
      containerName: containerName,
      canAdmin: canAdmin,
      hostCanUpdate: hostCanUpdate,
    ),
  );
}

class _DockerUpdateHistoryBody extends ConsumerStatefulWidget {
  const _DockerUpdateHistoryBody({
    required this.hostKey,
    this.containerName,
    required this.canAdmin,
    required this.hostCanUpdate,
  });

  final String hostKey;
  final String? containerName;
  final bool canAdmin;
  final bool hostCanUpdate;

  @override
  ConsumerState<_DockerUpdateHistoryBody> createState() =>
      _DockerUpdateHistoryBodyState();
}

class _DockerUpdateHistoryBodyState
    extends ConsumerState<_DockerUpdateHistoryBody> {
  ImageUpdateHistoryPage? _page;
  int _currentPage = 1;
  bool _loading = true;
  String? _error;
  final Set<int> _expandedLogs = <int>{};
  final Set<int> _revertingIds = <int>{};

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(_load);
  }

  Future<void> _load() async {
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final result = await ref
          .read(imageUpdatesProvider.notifier)
          .fetchHistory(
            hostKey: widget.hostKey,
            container: widget.containerName,
            page: _currentPage,
            perPage: 20,
          );
      if (!mounted) return;
      setState(() {
        _page = result;
        _loading = false;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _loading = false;
        _error = describeError(
          err,
          fallback: 'Não foi possível carregar o histórico de atualizações.',
        );
      });
    }
  }

  Future<void> _revert(ImageUpdateRunView run) async {
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Voltar ${run.containerName} à versão anterior?',
      message:
          'O agente vai reetiquetar a imagem local anterior e recriar o '
          'container sem baixar da internet.',
      confirmLabel: 'Voltar à versão anterior',
      tone: SemanticTone.warning,
    );
    if (!confirmed || !mounted) return;
    setState(() => _revertingIds.add(run.id));
    try {
      await ref
          .read(imageUpdatesProvider.notifier)
          .revertRun(
            run.hostKey.isNotEmpty ? run.hostKey : widget.hostKey,
            run.id,
          );
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            'Reversão de ${run.containerName} iniciada (acompanhe pelo SSE).',
          ),
        ),
      );
      await _load();
    } catch (err) {
      if (!mounted) return;
      setState(() => _revertingIds.remove(run.id));
      await showDockerActionError(
        context,
        describeError(err, fallback: 'Não foi possível iniciar a reversão.'),
      );
    } finally {
      if (mounted) setState(() => _revertingIds.remove(run.id));
    }
  }

  @override
  Widget build(BuildContext context) {
    if (_loading && _page == null) {
      return const LoadingStateView(message: 'Carregando histórico...');
    }
    if (_error != null) {
      return ErrorStateView(message: _error!, onRetry: _load);
    }
    final items = _page?.items ?? const <ImageUpdateRunView>[];
    if (items.isEmpty) {
      return const EmptyStateView(
        title: 'Nenhuma atualização registrada ainda',
        description:
            'Atualizações manuais, pelo CI e agendadas ficam registradas aqui.',
        icon: Icons.history,
      );
    }

    final total = _page?.total ?? items.length;
    final hasNext = _currentPage * 20 < total;
    final scheme = context.colorScheme;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        for (final run in items) ...<Widget>[
          _HistoryRunTile(
            run: run,
            logExpanded: _expandedLogs.contains(run.id),
            reverting: _revertingIds.contains(run.id),
            canRevert:
                widget.canAdmin &&
                widget.hostCanUpdate &&
                run.status == 'succeeded',
            onToggleLog: () => setState(() {
              if (_expandedLogs.contains(run.id)) {
                _expandedLogs.remove(run.id);
              } else {
                _expandedLogs.add(run.id);
              }
            }),
            onRevert: () => _revert(run),
          ),
          const SizedBox(height: 8),
        ],
        const SizedBox(height: 6),
        Row(
          mainAxisAlignment: MainAxisAlignment.spaceBetween,
          children: <Widget>[
            Text(
              'Total: $total registro(s)',
              style: context.textTheme.bodySmall?.copyWith(
                color: scheme.onSurfaceVariant,
              ),
            ),
            Row(
              children: <Widget>[
                OutlinedButton(
                  onPressed: _currentPage > 1 && !_loading
                      ? () {
                          _currentPage--;
                          _load();
                        }
                      : null,
                  child: const Text('Anterior'),
                ),
                const SizedBox(width: 8),
                OutlinedButton(
                  onPressed: hasNext && !_loading
                      ? () {
                          _currentPage++;
                          _load();
                        }
                      : null,
                  child: const Text('Próxima'),
                ),
              ],
            ),
          ],
        ),
      ],
    );
  }
}

class _HistoryRunTile extends StatelessWidget {
  const _HistoryRunTile({
    required this.run,
    required this.logExpanded,
    required this.reverting,
    required this.canRevert,
    required this.onToggleLog,
    required this.onRevert,
  });

  final ImageUpdateRunView run;
  final bool logExpanded;
  final bool reverting;
  final bool canRevert;
  final VoidCallback onToggleLog;
  final VoidCallback onRevert;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final meta = imageUpdateRunStatusMeta(run.status);
    final hasLog = run.log != null && run.log!.trim().isNotEmpty;

    return NestedPanel(
      padding: const EdgeInsets.all(12),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            spacing: 8,
            runSpacing: 6,
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              Wrap(
                spacing: 6,
                runSpacing: 6,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  SemanticChip(
                    label: meta.label,
                    tone: meta.tone,
                    icon: meta.icon,
                    compact: true,
                  ),
                  Text(
                    run.containerName,
                    style: context.textTheme.titleSmall?.copyWith(
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ],
              ),
              Text(
                formatDateTime(
                  run.finishedAt ?? run.startedAt ?? run.createdAt,
                ),
                style: context.textTheme.bodySmall?.copyWith(
                  color: scheme.onSurfaceVariant,
                ),
              ),
            ],
          ),
          const SizedBox(height: 6),
          Text(
            '${run.image} · ${shortImageDigest(run.fromDigest)} → ${shortImageDigest(run.toDigest)}',
            style: context.textTheme.bodySmall?.copyWith(
              fontFamily: 'monospace',
              color: scheme.onSurfaceVariant,
            ),
          ),
          const SizedBox(height: 4),
          Text(
            'Gatilho: ${imageUpdateTriggerLabel(run)}',
            style: context.textTheme.bodySmall,
          ),
          if (run.error != null && run.error!.trim().isNotEmpty) ...<Widget>[
            const SizedBox(height: 6),
            Text(
              run.error!,
              style: context.textTheme.bodySmall?.copyWith(color: scheme.error),
            ),
          ],
          if (hasLog || canRevert) ...<Widget>[
            const SizedBox(height: 8),
            Wrap(
              spacing: 8,
              runSpacing: 6,
              alignment: WrapAlignment.end,
              children: <Widget>[
                if (hasLog)
                  TextButton.icon(
                    onPressed: onToggleLog,
                    icon: Icon(
                      logExpanded ? Icons.expand_less : Icons.terminal,
                      size: 16,
                    ),
                    label: Text(logExpanded ? 'Ocultar log' : 'Ver log'),
                  ),
                if (canRevert)
                  OutlinedButton.icon(
                    onPressed: reverting ? null : onRevert,
                    icon: const Icon(Icons.settings_backup_restore, size: 16),
                    label: const Text('Voltar à versão anterior'),
                  ),
              ],
            ),
          ],
          if (logExpanded && hasLog) ...<Widget>[
            const SizedBox(height: 8),
            CodeViewer(
              title: 'Log da execução',
              code: run.log!,
              maxHeight: 200,
            ),
          ],
        ],
      ),
    );
  }
}
