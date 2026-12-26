import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/external_link.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/providers/ci_runners_provider.dart';
import 'package:netmonitor_app/features/servers/utils/ci_runner_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_workflow_snippet.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Abre o diálogo somente leitura de diagnóstico e instruções de workflow
/// para um pool de runners do GitHub (ADR 029).
Future<void> showRunnerDiagnosticsDialog(
  BuildContext context, {
  required RunnerPoolView pool,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Usar no workflow · ${pool.name}',
    subtitle: pool.targetLabel,
    maxWidth: 780,
    builder: (_) => RunnerDiagnosticsPanel(pool: pool),
  );
}

/// Painel modular 100% somente leitura de diagnóstico de um pool:
/// 1. Banner de diagnóstico consolidado (`ok` / `warning` / `info`).
/// 2. Como usar no workflow (`runs-on: [self-hosted, netmonitor]` em 1 clique).
/// 3. Execuções recentes no GitHub Actions.
/// 4. Workflows do repositório (`.github/workflows/*.yml`).
class RunnerDiagnosticsPanel extends ConsumerStatefulWidget {
  const RunnerDiagnosticsPanel({super.key, required this.pool});

  final RunnerPoolView pool;

  @override
  ConsumerState<RunnerDiagnosticsPanel> createState() =>
      _RunnerDiagnosticsPanelState();
}

class _RunnerDiagnosticsPanelState
    extends ConsumerState<RunnerDiagnosticsPanel> {
  RunnerPoolDiagnostics? _diagnostics;
  bool _loading = true;
  String? _loadError;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(_loadDiagnostics);
  }

  Future<void> _loadDiagnostics() async {
    setState(() {
      _loading = true;
      _loadError = null;
    });
    try {
      final result = await ref
          .read(ciRunnersProvider.notifier)
          .fetchDiagnostics(widget.pool.id);
      if (!mounted) return;
      setState(() {
        _diagnostics = result;
        _loading = false;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _loading = false;
        _loadError = describeError(
          err,
          fallback:
              'Não foi possível consultar o diagnóstico do repositório no GitHub.',
        );
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final pool = widget.pool;
    final diagnostics = _diagnostics;
    final runtimeMeta = runnerRuntimeMeta(pool.runtime, hostOs: pool.hostOs);
    final scalingMeta = runnerScalingModeMeta(pool.scalingMode);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Wrap(
          alignment: WrapAlignment.spaceBetween,
          crossAxisAlignment: WrapCrossAlignment.center,
          spacing: 8,
          runSpacing: 6,
          children: <Widget>[
            Wrap(
              spacing: 6,
              runSpacing: 6,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: <Widget>[
                SemanticChip(
                  compact: true,
                  tone: SemanticTone.primary,
                  icon: Icons.code_outlined,
                  label: diagnostics?.repository.isNotEmpty == true
                      ? diagnostics!.repository
                      : pool.targetLabel,
                ),
                SemanticChip(
                  compact: true,
                  tone: runtimeMeta.tone,
                  icon: runtimeMeta.icon,
                  label: runtimeMeta.label,
                ),
                SemanticChip(
                  compact: true,
                  tone: scalingMeta.tone,
                  icon: scalingMeta.icon,
                  label: scalingMeta.label,
                ),
              ],
            ),
            TextButton.icon(
              onPressed: _loading ? null : _loadDiagnostics,
              icon: _loading
                  ? const SizedBox(
                      width: 14,
                      height: 14,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Icon(Icons.refresh, size: 16),
              label: const Text('Atualizar diagnóstico'),
            ),
          ],
        ),
        const SizedBox(height: 12),
        if (_loading && diagnostics == null) ...<Widget>[
          RunnerWorkflowSnippet(
            runtime: pool.runtime,
            labels: pool.effectiveLabels,
            recommendedRunsOn: pool.workflowSnippet,
          ),
          const SizedBox(height: 12),
          const LoadingStateView(
            message:
                'Consultando execuções recentes e workflows do repositório…',
          ),
        ] else if (_loadError != null && diagnostics == null) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.error,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Text(_loadError!),
                const SizedBox(height: 8),
                Align(
                  alignment: Alignment.centerRight,
                  child: OutlinedButton.icon(
                    onPressed: _loadDiagnostics,
                    icon: const Icon(Icons.refresh, size: 16),
                    label: const Text('Tentar novamente'),
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 12),
          RunnerWorkflowSnippet(
            runtime: pool.runtime,
            labels: pool.effectiveLabels,
            recommendedRunsOn: pool.workflowSnippet,
          ),
        ] else if (diagnostics != null) ...<Widget>[
          if (_loadError != null) ...<Widget>[
            NestedPanel(tone: SemanticTone.error, child: Text(_loadError!)),
            const SizedBox(height: 12),
          ],
          _DiagnosisBanner(diagnostics: diagnostics),
          const SizedBox(height: 14),
          RunnerWorkflowSnippet(
            runtime: pool.runtime,
            labels: diagnostics.poolLabels.isNotEmpty
                ? diagnostics.poolLabels
                : pool.effectiveLabels,
            recommendedRunsOn: diagnostics.recommendedRunsOn,
          ),
          const SizedBox(height: 14),
          _RecentRunsSection(diagnostics: diagnostics),
          const SizedBox(height: 14),
          _WorkflowsReadonlySection(diagnostics: diagnostics),
        ],
      ],
    );
  }
}

class _DiagnosisBanner extends StatelessWidget {
  const _DiagnosisBanner({required this.diagnostics});

  final RunnerPoolDiagnostics diagnostics;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final meta = runnerDiagnosisSeverityMeta(diagnostics.diagnosisSeverity);
    final colors = context.semanticColors.resolve(meta.tone, scheme);

    return NestedPanel(
      tone: meta.tone,
      padding: const EdgeInsets.all(14),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Icon(meta.icon, size: 22, color: colors.foreground),
          const SizedBox(width: 10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(
                  diagnostics.diagnosisTitle.isNotEmpty
                      ? diagnostics.diagnosisTitle
                      : meta.label,
                  style: context.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w800,
                    color: colors.onContainer,
                  ),
                ),
                if (diagnostics.diagnosisDetail.trim().isNotEmpty) ...<Widget>[
                  const SizedBox(height: 4),
                  Text(
                    diagnostics.diagnosisDetail,
                    style: context.textTheme.bodySmall?.copyWith(
                      color: colors.onContainer,
                    ),
                  ),
                ],
              ],
            ),
          ),
        ],
      ),
    );
  }
}

class _RecentRunsSection extends StatelessWidget {
  const _RecentRunsSection({required this.diagnostics});

  final RunnerPoolDiagnostics diagnostics;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final runs = diagnostics.recentRuns;

    return NestedPanel(
      padding: const EdgeInsets.all(14),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            spacing: 8,
            runSpacing: 6,
            children: <Widget>[
              Row(
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  Icon(
                    Icons.history_toggle_off,
                    size: 18,
                    color: scheme.primary,
                  ),
                  const SizedBox(width: 8),
                  Flexible(
                    child: Text(
                      'Execuções recentes no GitHub Actions',
                      style: context.textTheme.titleSmall?.copyWith(
                        fontWeight: FontWeight.w800,
                      ),
                    ),
                  ),
                ],
              ),
              if (runs.isNotEmpty)
                SemanticChip(
                  compact: true,
                  tone: SemanticTone.secondary,
                  label: countNoun(runs.length, 'execução', 'execuções'),
                ),
            ],
          ),
          const SizedBox(height: 10),
          if (diagnostics.runsError != null)
            NestedPanel(
              tone: SemanticTone.warning,
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
              child: Text(diagnostics.runsError!),
            )
          else if (runs.isEmpty)
            const NestedPanel(
              tone: SemanticTone.info,
              padding: EdgeInsets.symmetric(horizontal: 12, vertical: 10),
              child: Text(
                'Nenhuma execução recente encontrada no GitHub Actions para este repositório.',
              ),
            )
          else
            for (final (index, run) in runs.indexed) ...<Widget>[
              if (index > 0) const SizedBox(height: 8),
              _RecentRunCard(run: run),
            ],
        ],
      ),
    );
  }
}

class _RecentRunCard extends StatelessWidget {
  const _RecentRunCard({required this.run});

  final RunnerRecentRun run;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final statusMeta = runnerRecentRunStatusMeta(run.status, run.conclusion);
    final shortSha = shortGitSha(run.headSha, fallback: run.headSha);

    return Container(
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: scheme.surfaceContainerLowest,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: scheme.outlineVariant),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            spacing: 8,
            runSpacing: 6,
            children: <Widget>[
              Wrap(
                spacing: 6,
                runSpacing: 4,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  SemanticChip(
                    compact: true,
                    tone: statusMeta.tone,
                    icon: statusMeta.icon,
                    label: statusMeta.label,
                  ),
                  Text(
                    run.workflowName.isNotEmpty
                        ? run.workflowName
                        : 'Run #${run.id}',
                    style: context.textTheme.bodyMedium?.copyWith(
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ],
              ),
              if (run.htmlUrl.isNotEmpty)
                TextButton.icon(
                  onPressed: () => openExternalUrl(run.htmlUrl),
                  icon: const Icon(Icons.open_in_new, size: 14),
                  label: const Text('Abrir no GitHub'),
                  style: TextButton.styleFrom(
                    visualDensity: VisualDensity.compact,
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    padding: const EdgeInsets.symmetric(horizontal: 8),
                  ),
                ),
            ],
          ),
          const SizedBox(height: 6),
          Wrap(
            spacing: 8,
            runSpacing: 6,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              if (run.jobsTotal > 0) ...<Widget>[
                SemanticChip(
                  compact: true,
                  tone: run.jobsOnSelfHosted > 0
                      ? SemanticTone.success
                      : SemanticTone.warning,
                  icon: Icons.directions_run_outlined,
                  label: '${run.jobsOnSelfHosted}/${run.jobsTotal} no runner',
                ),
                if (run.jobsOnGithubHosted > 0)
                  SemanticChip(
                    compact: true,
                    tone: SemanticTone.secondary,
                    icon: Icons.cloud_outlined,
                    label: '${run.jobsOnGithubHosted} GitHub-hosted',
                  ),
              ],
              if (run.event.isNotEmpty)
                Text(
                  run.event,
                  style: context.textTheme.bodySmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                  ),
                ),
              if (shortSha.isNotEmpty)
                Text(
                  shortSha,
                  style: context.textTheme.bodySmall?.copyWith(
                    fontFamily: 'monospace',
                    color: scheme.onSurfaceVariant,
                  ),
                ),
              if (run.createdAt.isNotEmpty)
                Text(
                  formatRelativeTime(run.createdAt),
                  style: context.textTheme.bodySmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                  ),
                ),
            ],
          ),
          if (run.unmatchedLabels.isNotEmpty) ...<Widget>[
            const SizedBox(height: 8),
            Wrap(
              spacing: 6,
              runSpacing: 4,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: <Widget>[
                Text(
                  'Labels não atendidos:',
                  style: context.textTheme.bodySmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                    fontWeight: FontWeight.w600,
                  ),
                ),
                for (final label in run.unmatchedLabels)
                  SemanticChip(
                    compact: true,
                    tone: SemanticTone.warning,
                    label: label,
                  ),
              ],
            ),
          ],
        ],
      ),
    );
  }
}

class _WorkflowsReadonlySection extends StatelessWidget {
  const _WorkflowsReadonlySection({required this.diagnostics});

  final RunnerPoolDiagnostics diagnostics;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final workflows = diagnostics.workflows;

    return NestedPanel(
      padding: const EdgeInsets.all(14),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            spacing: 8,
            runSpacing: 6,
            children: <Widget>[
              Row(
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  Icon(
                    Icons.description_outlined,
                    size: 18,
                    color: scheme.primary,
                  ),
                  const SizedBox(width: 8),
                  Flexible(
                    child: Text(
                      'Workflows do repositório (somente leitura)',
                      style: context.textTheme.titleSmall?.copyWith(
                        fontWeight: FontWeight.w800,
                      ),
                    ),
                  ),
                ],
              ),
              if (workflows.isNotEmpty)
                SemanticChip(
                  compact: true,
                  tone: SemanticTone.secondary,
                  label: countNoun(workflows.length, 'arquivo'),
                ),
            ],
          ),
          const SizedBox(height: 6),
          Text(
            'Leitura direta de .github/workflows/*.yml mostrando quais jobs já '
            'usam o runner, quais podem migrar e quais devem ficar no GitHub.',
            style: context.textTheme.bodySmall?.copyWith(
              color: scheme.onSurfaceVariant,
            ),
          ),
          const SizedBox(height: 10),
          if (diagnostics.workflowsError != null)
            NestedPanel(
              tone: SemanticTone.warning,
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
              child: Text(diagnostics.workflowsError!),
            )
          else if (workflows.isEmpty)
            const NestedPanel(
              tone: SemanticTone.info,
              padding: EdgeInsets.symmetric(horizontal: 12, vertical: 10),
              child: Text(
                'Nenhum workflow encontrado em .github/workflows/ neste repositório.',
              ),
            )
          else
            for (final (index, file) in workflows.indexed) ...<Widget>[
              if (index > 0) const SizedBox(height: 10),
              _WorkflowFileCard(file: file),
            ],
        ],
      ),
    );
  }
}

class _WorkflowFileCard extends StatelessWidget {
  const _WorkflowFileCard({required this.file});

  final RunnerWorkflowFile file;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    return Container(
      decoration: BoxDecoration(
        color: scheme.surfaceContainerLowest,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: scheme.outlineVariant),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Padding(
            padding: const EdgeInsets.fromLTRB(12, 10, 12, 8),
            child: Row(
              children: <Widget>[
                Icon(
                  Icons.description_outlined,
                  size: 16,
                  color: scheme.primary,
                ),
                const SizedBox(width: 6),
                Expanded(
                  child: Text(
                    file.path,
                    style: context.textTheme.labelLarge?.copyWith(
                      fontFamily: 'monospace',
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ),
                Text(
                  countNoun(file.jobs.length, 'job'),
                  style: context.textTheme.bodySmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                  ),
                ),
              ],
            ),
          ),
          const Divider(height: 1),
          if (file.jobs.isEmpty)
            Padding(
              padding: const EdgeInsets.all(12),
              child: Text(
                'Nenhum job identificado neste arquivo.',
                style: context.textTheme.bodySmall?.copyWith(
                  color: scheme.onSurfaceVariant,
                ),
              ),
            )
          else
            for (final (index, job) in file.jobs.indexed) ...<Widget>[
              if (index > 0) const Divider(height: 1),
              _WorkflowJobRow(job: job),
            ],
        ],
      ),
    );
  }
}

class _WorkflowJobRow extends StatelessWidget {
  const _WorkflowJobRow({required this.job});

  final RunnerWorkflowJob job;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final meta = runnerWorkflowJobClassificationMeta(job.classification);

    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            spacing: 8,
            runSpacing: 6,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              Text(
                job.name,
                style: context.textTheme.bodyMedium?.copyWith(
                  fontWeight: FontWeight.w700,
                ),
              ),
              if (job.name != job.jobId && job.jobId.isNotEmpty)
                Text(
                  '(${job.jobId})',
                  style: context.textTheme.bodySmall?.copyWith(
                    fontFamily: 'monospace',
                    color: scheme.onSurfaceVariant,
                  ),
                ),
              SemanticChip(
                compact: true,
                tone: meta.tone,
                icon: meta.icon,
                label: meta.label,
              ),
            ],
          ),
          if (job.currentRunsOn != null) ...<Widget>[
            const SizedBox(height: 4),
            SingleChildScrollView(
              scrollDirection: Axis.horizontal,
              child: Text(
                'runs-on: ${job.currentRunsOn}',
                style: context.textTheme.bodySmall?.copyWith(
                  fontFamily: 'monospace',
                  color: scheme.onSurfaceVariant,
                ),
              ),
            ),
          ],
          if (job.reason.trim().isNotEmpty) ...<Widget>[
            const SizedBox(height: 4),
            Text(
              job.reason,
              style: context.textTheme.bodySmall?.copyWith(
                color: scheme.onSurfaceVariant,
              ),
            ),
          ],
          if (job.hint != null) ...<Widget>[
            const SizedBox(height: 6),
            NestedPanel(
              tone: SemanticTone.info,
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Icon(
                    Icons.lightbulb_outline,
                    size: 16,
                    color: context.semanticColors
                        .resolve(SemanticTone.info, scheme)
                        .foreground,
                  ),
                  const SizedBox(width: 6),
                  Expanded(
                    child: Text(job.hint!, style: context.textTheme.bodySmall),
                  ),
                ],
              ),
            ),
          ],
        ],
      ),
    );
  }
}
