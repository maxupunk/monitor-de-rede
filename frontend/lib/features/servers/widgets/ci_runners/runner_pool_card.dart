import 'dart:math' as math;

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/providers/ci_runners_provider.dart';
import 'package:netmonitor_app/features/servers/utils/ci_runner_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_diagnostics_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_instance_row.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_pool_edit_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_pool_history_dialog.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Card de um pool de self-hosted runners do GitHub (ADR 029).
class RunnerPoolCard extends ConsumerStatefulWidget {
  const RunnerPoolCard({super.key, required this.pool, required this.canAdmin});

  final RunnerPoolView pool;
  final bool canAdmin;

  @override
  ConsumerState<RunnerPoolCard> createState() => _RunnerPoolCardState();
}

class _RunnerPoolCardState extends ConsumerState<RunnerPoolCard> {
  bool _busy = false;
  final Set<int> _stoppingRunners = <int>{};

  void _showError(Object err, String fallback) {
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(content: Text(describeError(err, fallback: fallback))),
    );
  }

  Future<void> _changeDesired(int delta) async {
    final hostMax =
        ref.read(ciRunnersProvider).hostFor(widget.pool.agentId)?.maxRunners ??
        kMaxRunnersPerHost;
    final minDesired = widget.pool.isOnDemand ? 1 : 0;
    final upper = delta < 0
        ? math.max(widget.pool.desiredRunners, hostMax)
        : hostMax;
    final next = (widget.pool.desiredRunners + delta).clamp(minDesired, upper);
    if (next == widget.pool.desiredRunners || _busy) return;
    setState(() => _busy = true);
    try {
      await ref
          .read(ciRunnersProvider.notifier)
          .updatePool(widget.pool.id, RunnerPoolPatch(desiredRunners: next));
    } catch (err) {
      _showError(err, 'Erro ao ajustar a quantidade de runners.');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _toggleEnabled() async {
    if (_busy) return;
    final nextEnabled = !widget.pool.enabled;
    setState(() => _busy = true);
    try {
      await ref
          .read(ciRunnersProvider.notifier)
          .updatePool(widget.pool.id, RunnerPoolPatch(enabled: nextEnabled));
    } catch (err) {
      _showError(err, 'Erro ao pausar ou retomar o pool.');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _retryNow() async {
    if (_busy) return;
    setState(() => _busy = true);
    try {
      await ref
          .read(ciRunnersProvider.notifier)
          .updatePool(widget.pool.id, const RunnerPoolPatch(enabled: true));
    } catch (err) {
      _showError(err, 'Erro ao solicitar nova tentativa do pool.');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _confirmRemove() async {
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Remover o pool ${widget.pool.name}?',
      message:
          'Os runners em execução neste pool serão interrompidos e removidos do '
          'GitHub. Jobs que apontam para este pool ficarão aguardando outro '
          'runner disponível com os mesmos rótulos.',
      confirmLabel: 'Remover pool',
      tone: SemanticTone.error,
    );
    if (!confirmed || !mounted) return;
    setState(() => _busy = true);
    try {
      await ref.read(ciRunnersProvider.notifier).deletePool(widget.pool.id);
    } catch (err) {
      _showError(err, 'Erro ao remover o pool de runners.');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _stopRunner(RunnerView runner) async {
    if (_stoppingRunners.contains(runner.id)) return;
    if (runner.status == 'busy') {
      final job = runner.jobName?.trim() ?? '';
      final confirmed = await showConfirmActionDialog(
        context: context,
        title: 'Parar ${runner.name}?',
        message:
            'Ele está executando ${job.isEmpty ? 'um job' : 'o job "$job"'}: '
            'parar agora interrompe o job, que aparece como falho no GitHub.',
        confirmLabel: 'Parar runner',
        tone: SemanticTone.error,
      );
      if (!confirmed || !mounted) return;
    }
    setState(() => _stoppingRunners.add(runner.id));
    try {
      await ref
          .read(ciRunnersProvider.notifier)
          .stopRunner(widget.pool.id, runner.id);
    } catch (err) {
      _showError(err, 'Erro ao parar o runner.');
    } finally {
      if (mounted) setState(() => _stoppingRunners.remove(runner.id));
    }
  }

  Future<void> _openEditDialog() =>
      showEditRunnerPoolDialog(context, pool: widget.pool);

  Future<void> _openHistoryDialog() =>
      showRunnerHistoryDialog(context, pool: widget.pool);

  Future<void> _openDiagnosticsDialog() async {
    await showRunnerDiagnosticsDialog(context, pool: widget.pool);
  }

  @override
  Widget build(BuildContext context) {
    final pool = widget.pool;
    final hostMax =
        ref.watch(ciRunnersProvider).hostFor(pool.agentId)?.maxRunners ??
        kMaxRunnersPerHost;
    final scheme = context.colorScheme;
    final poolStatus = runnerPoolStatusMeta(pool.status);
    final runtimeMeta = runnerRuntimeMeta(pool.runtime, hostOs: pool.hostOs);
    final scalingMeta = runnerScalingModeMeta(pool.scalingMode);
    final warningColors = context.semanticColors.resolve(
      SemanticTone.warning,
      scheme,
    );
    final isRemoving = pool.status == 'removing';

    return SectionCard(
      title: pool.name,
      subtitle: formatRunnerCountsSummary(
        pool.counts,
        queuedJobs: pool.queuedJobs,
        isOnDemand: pool.isOnDemand,
      ),
      icon: pool.isNative
          ? Icons.window_outlined
          : Icons.directions_run_outlined,
      trailing: widget.canAdmin
          ? PopupMenuButton<String>(
              tooltip: 'Ações do pool',
              enabled: !_busy && !isRemoving,
              onSelected: (value) {
                switch (value) {
                  case 'edit':
                    _openEditDialog();
                  case 'history':
                    _openHistoryDialog();
                  case 'remove':
                    _confirmRemove();
                }
              },
              itemBuilder: (_) => <PopupMenuEntry<String>>[
                const PopupMenuItem<String>(
                  value: 'edit',
                  child: ListTile(
                    contentPadding: EdgeInsets.zero,
                    dense: true,
                    leading: Icon(Icons.edit_outlined),
                    title: Text('Editar'),
                  ),
                ),
                const PopupMenuItem<String>(
                  value: 'history',
                  child: ListTile(
                    contentPadding: EdgeInsets.zero,
                    dense: true,
                    leading: Icon(Icons.history),
                    title: Text('Histórico de jobs'),
                  ),
                ),
                const PopupMenuDivider(),
                PopupMenuItem<String>(
                  value: 'remove',
                  child: ListTile(
                    contentPadding: EdgeInsets.zero,
                    dense: true,
                    leading: Icon(Icons.delete_outline, color: scheme.error),
                    title: Text(
                      'Remover',
                      style: TextStyle(
                        color: scheme.error,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                  ),
                ),
              ],
            )
          : IconButton(
              tooltip: 'Histórico de jobs',
              icon: const Icon(Icons.history),
              onPressed: _openHistoryDialog,
            ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: <Widget>[
              SemanticChip(
                label: poolStatus.label,
                tone: poolStatus.tone,
                icon: poolStatus.icon,
                compact: true,
              ),
              SemanticChip(
                label: runtimeMeta.label,
                tone: runtimeMeta.tone,
                icon: runtimeMeta.icon,
                compact: true,
              ),
              SemanticChip(
                label: scalingMeta.label,
                tone: scalingMeta.tone,
                icon: scalingMeta.icon,
                compact: true,
              ),
              if (pool.queuedJobs > 0)
                SemanticChip(
                  label: '${pool.queuedJobs} na fila',
                  tone: SemanticTone.warning,
                  icon: Icons.queue_outlined,
                  compact: true,
                ),
              SemanticChip(
                label: pool.targetLabel,
                tone: SemanticTone.primary,
                icon: Icons.code_outlined,
                compact: true,
              ),
              SemanticChip(
                label: pool.agentName.isNotEmpty
                    ? pool.agentName
                    : 'Servidor #${pool.agentId}',
                tone: pool.agentOnline
                    ? SemanticTone.success
                    : SemanticTone.error,
                icon: pool.agentOnline
                    ? Icons.dns_outlined
                    : Icons.cloud_off_outlined,
                compact: true,
              ),
              if (pool.cpus != null ||
                  (pool.memory != null && pool.memory!.isNotEmpty))
                SemanticChip(
                  label: <String>[
                    if (pool.cpus != null)
                      '${formatDecimal(pool.cpus, maxDigits: 1)} vCPU',
                    if (pool.memory != null && pool.memory!.isNotEmpty)
                      pool.memory!,
                  ].join(' · '),
                  tone: SemanticTone.info,
                  icon: Icons.memory_outlined,
                  compact: true,
                ),
            ],
          ),
          if (pool.publicRepository) ...<Widget>[
            const SizedBox(height: 10),
            NestedPanel(
              tone: SemanticTone.warning,
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Icon(Icons.public, size: 18, color: warningColors.foreground),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      pool.publicAcknowledgedBy != null &&
                              pool.publicAcknowledgedBy!.isNotEmpty
                          ? 'Repositório público: workflows rodam em containers efêmeros e '
                                'isolados, com aprovação de PR de fork obrigatória '
                                '(termo aceito por ${pool.publicAcknowledgedBy}).'
                          : 'Repositório público: mantenha a aprovação de PR de fork '
                                'ativada no GitHub para todos os contribuidores externos.',
                      style: context.textTheme.bodySmall?.copyWith(
                        color: warningColors.onContainer,
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ],
          if (pool.status != 'healthy' &&
              ((pool.lastError != null && pool.lastError!.trim().isNotEmpty) ||
                  pool.status == 'error')) ...<Widget>[
            const SizedBox(height: 10),
            NestedPanel(
              tone: SemanticTone.error,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  Text(
                    pool.lastError != null && pool.lastError!.trim().isNotEmpty
                        ? pool.lastError!
                        : 'O pool entrou em erro.',
                  ),
                  if (pool.enabled &&
                      (pool.status == 'error' ||
                          pool.status == 'degraded')) ...<Widget>[
                    const SizedBox(height: 8),
                    Wrap(
                      spacing: 10,
                      runSpacing: 6,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      alignment: WrapAlignment.spaceBetween,
                      children: <Widget>[
                        Text(
                          formatRunnerAutoRetryHint(pool.backoffUntil),
                          style: context.textTheme.bodySmall?.copyWith(
                            color: scheme.onSurfaceVariant,
                          ),
                        ),
                        if (widget.canAdmin)
                          OutlinedButton.icon(
                            onPressed: _busy || isRemoving ? null : _retryNow,
                            icon: const Icon(Icons.refresh, size: 16),
                            label: const Text('Tentar agora'),
                          ),
                      ],
                    ),
                  ],
                ],
              ),
            ),
          ],
          if (widget.canAdmin) ...<Widget>[
            const SizedBox(height: 12),
            Wrap(
              spacing: 10,
              runSpacing: 8,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: <Widget>[
                Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 8,
                    vertical: 4,
                  ),
                  decoration: BoxDecoration(
                    color: scheme.surfaceContainerLow,
                    borderRadius: BorderRadius.circular(10),
                    border: Border.all(color: scheme.outlineVariant),
                  ),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: <Widget>[
                      Text(
                        pool.isOnDemand ? 'Máx. simultâneos:' : 'Quantidade:',
                        style: context.textTheme.labelMedium?.copyWith(
                          color: scheme.onSurfaceVariant,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                      IconButton(
                        tooltip: 'Diminuir quantidade',
                        visualDensity: VisualDensity.compact,
                        onPressed:
                            _busy ||
                                isRemoving ||
                                pool.desiredRunners <= (pool.isOnDemand ? 1 : 0)
                            ? null
                            : () => _changeDesired(-1),
                        icon: const Icon(Icons.remove, size: 18),
                      ),
                      Text(
                        '${pool.desiredRunners}',
                        style: context.textTheme.titleSmall?.copyWith(
                          fontWeight: FontWeight.w800,
                        ),
                      ),
                      IconButton(
                        tooltip: 'Aumentar quantidade',
                        visualDensity: VisualDensity.compact,
                        onPressed:
                            _busy ||
                                isRemoving ||
                                pool.desiredRunners >= hostMax
                            ? null
                            : () => _changeDesired(1),
                        icon: const Icon(Icons.add, size: 18),
                      ),
                    ],
                  ),
                ),
                OutlinedButton.icon(
                  onPressed: _busy || isRemoving ? null : _toggleEnabled,
                  icon: Icon(
                    pool.enabled
                        ? Icons.pause_circle_outline
                        : Icons.play_arrow,
                    size: 18,
                  ),
                  label: Text(pool.enabled ? 'Pausar' : 'Retomar'),
                ),
                TextButton.icon(
                  onPressed: isRemoving ? null : _openDiagnosticsDialog,
                  icon: const Icon(Icons.code, size: 18),
                  label: const Text('Usar no workflow'),
                ),
              ],
            ),
          ] else ...<Widget>[
            const SizedBox(height: 10),
            Align(
              alignment: Alignment.centerLeft,
              child: TextButton.icon(
                onPressed: isRemoving ? null : _openDiagnosticsDialog,
                icon: const Icon(Icons.code, size: 18),
                label: const Text('Usar no workflow'),
              ),
            ),
          ],
          const SizedBox(height: 12),
          Text(
            'Runners (${pool.runners.length})',
            style: context.textTheme.labelLarge?.copyWith(
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 6),
          if (pool.runners.isEmpty)
            NestedPanel(
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
              child: Text(
                !pool.enabled
                    ? 'Pool pausado — nenhum novo runner será iniciado.'
                    : (pool.isOnDemand
                          ? (pool.queuedJobs > 0
                                ? '${countNoun(pool.queuedJobs, 'job')} na fila aguardando vaga no servidor.'
                                : 'Modo sob demanda — nenhum runner ocioso; sobe automaticamente ao chegar um job via webhook.')
                          : 'Nenhum runner registrado neste momento.'),
                style: context.textTheme.bodySmall?.copyWith(
                  color: scheme.onSurfaceVariant,
                ),
              ),
            )
          else
            for (final runner in pool.runners) ...<Widget>[
              RunnerInstanceRow(
                runner: runner,
                canAdmin: widget.canAdmin,
                stopping: _stoppingRunners.contains(runner.id),
                onStop: () => _stopRunner(runner),
              ),
              const SizedBox(height: 6),
            ],
        ],
      ),
    );
  }
}
