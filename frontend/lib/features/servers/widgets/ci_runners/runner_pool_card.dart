import 'dart:math' as math;

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/form_validators.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/providers/ci_runners_provider.dart';
import 'package:netmonitor_app/features/servers/utils/ci_runner_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_diagnostics_dialog.dart';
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

  Future<void> _openEditDialog() async {
    await showAdaptiveFormSheet<void>(
      context: context,
      title: 'Editar pool · ${widget.pool.name}',
      subtitle: widget.pool.targetLabel,
      maxWidth: 560,
      builder: (_) => _EditRunnerPoolBody(pool: widget.pool),
    );
  }

  Future<void> _openHistoryDialog() async {
    await showAdaptiveFormSheet<void>(
      context: context,
      title: 'Histórico · ${widget.pool.name}',
      subtitle: 'Últimas execuções efêmeras deste pool',
      maxWidth: 680,
      builder: (_) => _RunnerHistoryBody(poolId: widget.pool.id),
    );
  }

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
              _RunnerInstanceRow(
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

class _RunnerInstanceRow extends StatelessWidget {
  const _RunnerInstanceRow({
    required this.runner,
    required this.canAdmin,
    required this.stopping,
    required this.onStop,
  });

  final RunnerView runner;
  final bool canAdmin;
  final bool stopping;
  final VoidCallback onStop;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final meta = runnerInstanceStatusMeta(runner.status);
    final timestamp =
        runner.jobStartedAt ?? runner.startedAt ?? runner.finishedAt;

    return NestedPanel(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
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
                spacing: 8,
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
                    runner.name,
                    style: context.textTheme.bodySmall?.copyWith(
                      fontFamily: 'monospace',
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ],
              ),
              Row(
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  if (timestamp != null && timestamp.isNotEmpty)
                    Text(
                      formatRelativeTime(timestamp),
                      style: context.textTheme.bodySmall?.copyWith(
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                  if (canAdmin && runner.isLive) ...<Widget>[
                    const SizedBox(width: 6),
                    IconButton(
                      tooltip: 'Parar runner',
                      visualDensity: VisualDensity.compact,
                      color: scheme.error,
                      onPressed: stopping ? null : onStop,
                      icon: stopping
                          ? const SizedBox(
                              width: 14,
                              height: 14,
                              child: CircularProgressIndicator(strokeWidth: 2),
                            )
                          : const Icon(Icons.stop_circle_outlined, size: 18),
                    ),
                  ],
                ],
              ),
            ],
          ),
          if (runner.jobName != null &&
              runner.jobName!.trim().isNotEmpty) ...<Widget>[
            const SizedBox(height: 4),
            Text(
              runner.jobResult != null && runner.jobResult!.isNotEmpty
                  ? 'Job: ${runner.jobName} (${runner.jobResult})'
                  : 'Job: ${runner.jobName}',
              style: context.textTheme.bodySmall?.copyWith(
                fontWeight: FontWeight.w600,
              ),
            ),
          ],
          if (runner.error != null &&
              runner.error!.trim().isNotEmpty) ...<Widget>[
            const SizedBox(height: 4),
            Text(
              runner.error!,
              style: context.textTheme.bodySmall?.copyWith(color: scheme.error),
            ),
          ],
        ],
      ),
    );
  }
}

class _EditRunnerPoolBody extends ConsumerStatefulWidget {
  const _EditRunnerPoolBody({required this.pool});

  final RunnerPoolView pool;

  @override
  ConsumerState<_EditRunnerPoolBody> createState() =>
      _EditRunnerPoolBodyState();
}

class _EditRunnerPoolBodyState extends ConsumerState<_EditRunnerPoolBody> {
  final GlobalKey<FormState> _formKey = GlobalKey<FormState>();
  late final TextEditingController _nameCtrl;
  late final TextEditingController _cpusCtrl;
  late final TextEditingController _memoryCtrl;
  final TextEditingController _labelCtrl = TextEditingController();
  late List<String> _labels;
  late String _scalingMode;
  late int _desired;
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    _nameCtrl = TextEditingController(text: widget.pool.name);
    _cpusCtrl = TextEditingController(
      text: widget.pool.cpus != null
          ? formatDecimal(widget.pool.cpus, maxDigits: 2)
          : '',
    );
    _memoryCtrl = TextEditingController(text: widget.pool.memory ?? '');
    _labels = List<String>.from(widget.pool.customLabels);
    _scalingMode = widget.pool.scalingMode;
    _desired = widget.pool.desiredRunners;
  }

  @override
  void dispose() {
    _nameCtrl.dispose();
    _cpusCtrl.dispose();
    _memoryCtrl.dispose();
    _labelCtrl.dispose();
    super.dispose();
  }

  void _addLabel() {
    final label = _labelCtrl.text.trim();
    if (!isValidRunnerLabel(label, native: widget.pool.isNative)) {
      setState(
        () => _error =
            'Use apenas letras, números, ".", "_" ou "-" (até 50 caracteres).',
      );
      return;
    }
    if (_labels.length >= 10) {
      setState(() => _error = 'Limite máximo de 10 rótulos customizados.');
      return;
    }
    if (_labels.any((l) => l.toLowerCase() == label.toLowerCase())) {
      _labelCtrl.clear();
      return;
    }
    setState(() {
      _labels.add(label);
      _labelCtrl.clear();
      _error = null;
    });
  }

  Future<void> _save() async {
    final name = _nameCtrl.text.trim();
    if (name.isEmpty) {
      setState(() => _error = 'Informe um nome para o pool.');
      return;
    }
    if (!(_formKey.currentState?.validate() ?? false)) return;
    final cpusText = _cpusCtrl.text.trim();
    final cpus = cpusText.isEmpty ? null : parseUserDecimal(cpusText);
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      await ref
          .read(ciRunnersProvider.notifier)
          .updatePool(
            widget.pool.id,
            RunnerPoolPatch(
              name: name,
              labels: _labels,
              desiredRunners: _desired,
              cpus: cpus,
              memory: _memoryCtrl.text.trim(),
              scalingMode: _scalingMode,
            ),
          );
      if (mounted) Navigator.of(context).pop();
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _error = describeError(err, fallback: 'Erro ao salvar alterações.');
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final hostLimits = ref
        .watch(ciRunnersProvider)
        .hostFor(widget.pool.agentId);
    final maxDesired = hostLimits?.maxRunners ?? kMaxRunnersPerHost;

    return Form(
      key: _formKey,
      autovalidateMode: AutovalidateMode.onUserInteraction,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          TextField(
            controller: _nameCtrl,
            decoration: const InputDecoration(labelText: 'Nome do pool'),
          ),
          const SizedBox(height: 12),
          Text(
            'Modo de escala',
            style: context.textTheme.labelLarge?.copyWith(
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 6),
          ChoiceCard(
            title: 'Sob demanda',
            subtitle:
                'Sobe runners a partir de 0 ao receber webhook workflow_job.',
            icon: Icons.bolt_outlined,
            tone: SemanticTone.success,
            selected: _scalingMode == 'on_demand',
            onTap: () => setState(() {
              _scalingMode = 'on_demand';
              if (_desired < 1 && maxDesired > 0) _desired = 1;
            }),
          ),
          const SizedBox(height: 8),
          ChoiceCard(
            title: 'Fixo (Sempre pronto)',
            subtitle: 'Mantém a quantidade desejada sempre conectada.',
            icon: Icons.layers_outlined,
            tone: SemanticTone.primary,
            selected: _scalingMode == 'fixed',
            onTap: () => setState(() => _scalingMode = 'fixed'),
          ),
          const SizedBox(height: 12),
          Row(
            children: <Widget>[
              Expanded(
                child: TextField(
                  controller: _labelCtrl,
                  decoration: InputDecoration(
                    labelText: 'Adicionar rótulo',
                    hintText: widget.pool.isNative ? 'flutter' : 'linux-x64',
                  ),
                  onSubmitted: (_) => _addLabel(),
                ),
              ),
              const SizedBox(width: 8),
              OutlinedButton(
                onPressed: _addLabel,
                child: const Text('Adicionar'),
              ),
            ],
          ),
          const SizedBox(height: 8),
          Wrap(
            spacing: 6,
            runSpacing: 6,
            children: <Widget>[
              const SemanticChip(
                label: 'self-hosted',
                tone: SemanticTone.secondary,
                compact: true,
              ),
              const SemanticChip(
                label: 'netmonitor',
                tone: SemanticTone.secondary,
                compact: true,
              ),
              if (widget.pool.isNative)
                const SemanticChip(
                  label: 'windows',
                  tone: SemanticTone.info,
                  icon: Icons.window_outlined,
                  compact: true,
                ),
              for (final label in _labels)
                InputChip(
                  label: Text(label),
                  onDeleted: () => setState(() => _labels.remove(label)),
                ),
            ],
          ),
          const SizedBox(height: 12),
          Row(
            children: <Widget>[
              Flexible(
                child: Text(
                  _scalingMode == 'on_demand'
                      ? 'Máximo de builds simultâneos:'
                      : 'Quantidade desejada:',
                ),
              ),
              const SizedBox(width: 8),
              IconButton(
                onPressed: _desired > (_scalingMode == 'on_demand' ? 1 : 0)
                    ? () => setState(() => _desired--)
                    : null,
                icon: const Icon(Icons.remove_circle_outline),
              ),
              Text(
                '$_desired',
                style: context.textTheme.titleMedium?.copyWith(
                  fontWeight: FontWeight.w800,
                ),
              ),
              IconButton(
                onPressed: _desired < maxDesired
                    ? () => setState(() => _desired++)
                    : null,
                icon: const Icon(Icons.add_circle_outline),
              ),
            ],
          ),
          const SizedBox(height: 10),
          ResponsiveFieldRow(
            breakpoint: 440,
            spacing: 10,
            runSpacing: 10,
            children: <Widget>[
              TextFormField(
                controller: _cpusCtrl,
                keyboardType: const TextInputType.numberWithOptions(
                  decimal: true,
                ),
                decoration: const InputDecoration(
                  labelText: 'Limite de CPU (vCPUs)',
                  hintText: '2',
                  errorMaxLines: 3,
                ),
                validator: FormValidators.compose(<FormFieldValidator<String>>[
                  if (widget.pool.cpus != null)
                    FormValidators.required(
                      'Informe um valor: vazio não remove o limite atual (${formatDecimal(widget.pool.cpus, maxDigits: 2)} vCPU).',
                    ),
                  FormValidators.positiveDecimal(
                    max: hostLimits?.cpus ?? 1024,
                    maxMessage: hostLimits?.cpus != null
                        ? 'Não pode ultrapassar o teto do servidor (${formatDecimal(hostLimits!.cpus, maxDigits: 2)} vCPU).'
                        : null,
                  ),
                ]),
              ),
              TextFormField(
                controller: _memoryCtrl,
                decoration: const InputDecoration(
                  labelText: 'Limite de memória',
                  hintText: '4g',
                  errorMaxLines: 3,
                ),
                validator: FormValidators.compose(<FormFieldValidator<String>>[
                  if (widget.pool.memory?.trim().isNotEmpty ?? false)
                    FormValidators.required(
                      'Informe um valor: vazio não remove o limite atual (${widget.pool.memory}).',
                    ),
                  FormValidators.dockerMemory(
                    maxBytes: FormValidators.parseDockerMemoryBytes(
                      hostLimits?.memory,
                    ),
                    maxMessage: hostLimits?.memory != null
                        ? 'Não pode ultrapassar o teto do servidor (${hostLimits!.memory}).'
                        : null,
                  ),
                ]),
              ),
            ],
          ),
          if (_error != null) ...<Widget>[
            const SizedBox(height: 10),
            NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
          ],
          const SizedBox(height: 16),
          Align(
            alignment: Alignment.centerRight,
            child: FilledButton.icon(
              onPressed: _saving ? null : _save,
              icon: const Icon(Icons.save_outlined, size: 18),
              label: Text(_saving ? 'Salvando…' : 'Salvar alterações'),
            ),
          ),
        ],
      ),
    );
  }
}

class _RunnerHistoryBody extends ConsumerStatefulWidget {
  const _RunnerHistoryBody({required this.poolId});

  final int poolId;

  @override
  ConsumerState<_RunnerHistoryBody> createState() => _RunnerHistoryBodyState();
}

class _RunnerHistoryBodyState extends ConsumerState<_RunnerHistoryBody> {
  RunnerHistoryPage? _page;
  int _currentPage = 1;
  bool _loading = true;
  String? _error;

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
          .read(ciRunnersProvider.notifier)
          .fetchHistory(widget.poolId, page: _currentPage, perPage: 20);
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
          fallback: 'Não foi possível carregar o histórico.',
        );
      });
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
    final items = _page?.items ?? const <RunnerView>[];
    if (items.isEmpty) {
      return const EmptyStateView(
        title: 'Nenhuma execução registrada ainda',
        description:
            'Cada runner efêmero aparece aqui após iniciar ou concluir.',
      );
    }
    final total = _page?.total ?? items.length;
    final hasNext = _currentPage * 20 < total;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        for (final runner in items) ...<Widget>[
          _RunnerInstanceRow(
            runner: runner,
            canAdmin: false,
            stopping: false,
            onStop: () {},
          ),
          const SizedBox(height: 6),
        ],
        const SizedBox(height: 8),
        Row(
          mainAxisAlignment: MainAxisAlignment.spaceBetween,
          children: <Widget>[
            Text(
              'Total: ${countNoun(total, 'registro')}',
              style: context.textTheme.bodySmall?.copyWith(
                color: context.colorScheme.onSurfaceVariant,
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
