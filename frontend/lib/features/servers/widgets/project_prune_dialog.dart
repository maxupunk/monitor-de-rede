import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/agent_permission_models.dart';
import 'package:netmonitor_app/features/servers/models/project_prune_models.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/features/servers/utils/project_prune_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/agent_allow_line.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// "Limpar resíduo do projeto" (ADR 032): prévia do que fica e do que sai,
/// nome digitado e a limpeza da prévia aprovada.
Future<void> showProjectPruneDialog(
  BuildContext context,
  WidgetRef ref, {
  required String project,
  required List<String> hostPolicy,
}) async {
  final notifier = ref.read(dockerProvider.notifier);
  final outcome = await showAdaptiveFormSheet<ProjectPruneOutcome>(
    context: context,
    title: 'Limpar resíduo de $project',
    subtitle:
        'Fica só o que o projeto usa para subir; código-fonte e o resto saem, sem cópia',
    maxWidth: 680,
    builder: (sheetCtx) => ProjectPruneDialogBody(
      project: project,
      hostPolicy: hostPolicy,
      loadPlan: () => notifier.fetchProjectPrunePlan(project),
      prune: (token, confirm) =>
          notifier.pruneProject(project, token: token, confirm: confirm),
      onClose: (result) => Navigator.of(sheetCtx).pop(result),
    ),
  );
  if (outcome != null && context.mounted) {
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          'Resíduo de $project removido: ${outcome.removed} item(ns), '
          '${formatBinaryBytes(outcome.freedBytes)} liberados.',
        ),
      ),
    );
  }
}

/// Corpo do diálogo (exposto para testes de widget): recebe as chamadas
/// prontas, sem depender do provider.
class ProjectPruneDialogBody extends StatefulWidget {
  const ProjectPruneDialogBody({
    super.key,
    required this.project,
    required this.hostPolicy,
    required this.loadPlan,
    required this.prune,
    required this.onClose,
  });

  final String project;
  final List<String> hostPolicy;
  final Future<ProjectPrunePlan> Function() loadPlan;
  final Future<ProjectPruneOutcome> Function(String token, String confirm)
  prune;
  final void Function(ProjectPruneOutcome? outcome) onClose;

  @override
  State<ProjectPruneDialogBody> createState() => _ProjectPruneDialogBodyState();
}

class _ProjectPruneDialogBodyState extends State<ProjectPruneDialogBody> {
  final TextEditingController _confirm = TextEditingController();
  ProjectPrunePlan? _plan;
  String? _loadError;
  String? _pruneError;
  bool _loading = false;
  bool _pruning = false;

  bool get _allowed => widget.hostPolicy.contains(projectPrunePermission);

  @override
  void initState() {
    super.initState();
    _confirm.addListener(() => setState(() {}));
    if (_allowed) _load();
  }

  @override
  void dispose() {
    _confirm.dispose();
    super.dispose();
  }

  Future<void> _load() async {
    setState(() {
      _loading = true;
      _loadError = null;
      _pruneError = null;
    });
    try {
      final plan = await widget.loadPlan();
      if (!mounted) return;
      setState(() {
        _plan = plan;
        _loading = false;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _loading = false;
        _loadError = describeError(
          err,
          fallback: 'Não foi possível montar a prévia da limpeza.',
        );
      });
    }
  }

  Future<void> _prune(ProjectPrunePlan plan) async {
    setState(() {
      _pruning = true;
      _pruneError = null;
    });
    try {
      final outcome = await widget.prune(plan.token, _confirm.text.trim());
      if (!mounted) return;
      widget.onClose(outcome);
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _pruning = false;
        _pruneError = describeActionError(
          err,
          fallback: 'A limpeza não foi concluída.',
        );
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    if (!_allowed) {
      return _MissingPermission(
        policy: widget.hostPolicy,
        onClose: () => widget.onClose(null),
      );
    }
    if (_loading) {
      return const LoadingStateView(
        message:
            'Lendo a pasta do projeto no servidor… Em pasta grande, leva '
            'alguns minutos.',
      );
    }
    if (_loadError != null) {
      return ErrorStateView(
        title: 'Prévia indisponível',
        message: _loadError!,
        onRetry: _load,
      );
    }
    final plan = _plan;
    if (plan == null) return const SizedBox.shrink();

    final matches = pruneConfirmationMatches(_confirm.text, widget.project);
    final error = context.colorScheme.error;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        KeyValueRow(
          label: 'Pasta no servidor',
          value: plan.workingDir,
          monospace: true,
          copyable: true,
        ),
        const SizedBox(height: 10),
        Wrap(
          spacing: 8,
          runSpacing: 6,
          children: <Widget>[
            SemanticChip(
              label:
                  'Sai: ${plan.removed.length} · ${formatBinaryBytes(plan.removedBytes)}',
              tone: SemanticTone.error,
              icon: Icons.delete_outline,
            ),
            SemanticChip(
              label:
                  'Fica: ${plan.kept.length} · ${formatBinaryBytes(plan.keptBytes)}',
              tone: SemanticTone.success,
              icon: Icons.check_circle_outline,
            ),
          ],
        ),
        for (final blocker in plan.blockers) ...<Widget>[
          const SizedBox(height: 10),
          _Notice(tone: SemanticTone.error, icon: Icons.block, text: blocker),
        ],
        for (final warning in plan.warnings) ...<Widget>[
          const SizedBox(height: 10),
          _Notice(
            tone: SemanticTone.warning,
            icon: Icons.warning_amber_outlined,
            text: warning,
          ),
        ],
        if (plan.blockers.isEmpty && plan.removed.isEmpty) ...<Widget>[
          const SizedBox(height: 10),
          const _Notice(
            tone: SemanticTone.success,
            icon: Icons.task_alt,
            text:
                'Nada a limpar: a pasta já só tem o que o projeto usa para subir.',
          ),
        ],
        const SizedBox(height: 14),
        _EntryList(
          title: 'O que sai (${plan.removed.length})',
          entries: plan.removed,
          tone: SemanticTone.error,
        ),
        const SizedBox(height: 12),
        _EntryList(
          title: 'O que fica (${plan.kept.length})',
          entries: plan.kept,
          tone: SemanticTone.success,
          showReason: true,
        ),
        if (plan.canPrune) ...<Widget>[
          const SizedBox(height: 16),
          TextField(
            controller: _confirm,
            enabled: !_pruning,
            decoration: InputDecoration(
              labelText: 'Digite ${widget.project} para confirmar',
              helperText: 'Os arquivos removidos não têm cópia.',
            ),
          ),
        ],
        if (_pruneError != null) ...<Widget>[
          const SizedBox(height: 10),
          _Notice(
            tone: SemanticTone.error,
            icon: Icons.error_outline,
            text: _pruneError!,
          ),
          // A pasta pode ter mudado desde a prévia: só uma nova destrava.
          Align(
            alignment: Alignment.centerRight,
            child: TextButton.icon(
              onPressed: _load,
              icon: const Icon(Icons.refresh, size: 18),
              label: const Text('Refazer a prévia'),
            ),
          ),
        ],
        const SizedBox(height: 16),
        SymmetricalActionBar(
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            OutlinedButton(
              onPressed: _pruning ? null : () => widget.onClose(null),
              child: const Text('Fechar'),
            ),
            if (plan.canPrune)
              FilledButton.icon(
                style: FilledButton.styleFrom(
                  backgroundColor: error,
                  foregroundColor: context.colorScheme.onError,
                ),
                onPressed: matches && !_pruning ? () => _prune(plan) : null,
                icon: _pruning
                    ? const SizedBox.square(
                        dimension: 16,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.cleaning_services_outlined, size: 18),
                label: Text(_pruning ? 'Limpando...' : 'Limpar resíduo'),
              ),
          ],
        ),
      ],
    );
  }
}

class _MissingPermission extends StatelessWidget {
  const _MissingPermission({required this.policy, required this.onClose});

  final List<String> policy;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        NestedPanel(
          tone: SemanticTone.warning,
          padding: const EdgeInsets.all(12),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              const Text(
                'A limpeza apaga arquivos do disco do servidor, então só roda '
                'com a permissão "cleanup" liberada no agente. Acrescente-a ao '
                'AGENT_ALLOW e reinicie o agente:',
              ),
              const SizedBox(height: 8),
              AgentAllowLine(
                line: buildAgentAllowLine(policy, projectPrunePermission),
              ),
            ],
          ),
        ),
        const SizedBox(height: 16),
        Align(
          alignment: Alignment.centerRight,
          child: OutlinedButton(
            onPressed: onClose,
            child: const Text('Fechar'),
          ),
        ),
      ],
    );
  }
}

class _Notice extends StatelessWidget {
  const _Notice({required this.tone, required this.icon, required this.text});

  final SemanticTone tone;
  final IconData icon;
  final String text;

  @override
  Widget build(BuildContext context) {
    final colors = context.semanticColors.resolve(tone, context.colorScheme);
    return NestedPanel(
      tone: tone,
      padding: const EdgeInsets.all(12),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Icon(icon, size: 18, color: colors.foreground),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              text,
              style: context.textTheme.bodySmall?.copyWith(
                color: colors.onContainer,
                fontWeight: FontWeight.w600,
              ),
            ),
          ),
        ],
      ),
    );
  }
}

class _EntryList extends StatelessWidget {
  const _EntryList({
    required this.title,
    required this.entries,
    required this.tone,
    this.showReason = false,
  });

  final String title;
  final List<PruneEntry> entries;
  final SemanticTone tone;
  final bool showReason;

  @override
  Widget build(BuildContext context) {
    final colors = context.semanticColors.resolve(tone, context.colorScheme);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Text(
          title,
          style: context.textTheme.titleSmall?.copyWith(
            fontWeight: FontWeight.w700,
          ),
        ),
        const SizedBox(height: 6),
        if (entries.isEmpty)
          Text('Nenhum item.', style: context.textTheme.bodySmall)
        else
          NestedPanel(
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: 220),
              child: ListView.builder(
                shrinkWrap: true,
                itemCount: entries.length,
                itemBuilder: (context, index) {
                  final entry = entries[index];
                  return Padding(
                    padding: const EdgeInsets.symmetric(vertical: 3),
                    child: Row(
                      children: <Widget>[
                        Icon(
                          pruneEntryIcon(entry),
                          size: 16,
                          color: colors.foreground,
                        ),
                        const SizedBox(width: 8),
                        Expanded(
                          child: Text(
                            entry.path,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: context.textTheme.bodySmall?.copyWith(
                              fontFamily: 'monospace',
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                        ),
                        if (showReason) ...<Widget>[
                          SemanticChip(
                            label: pruneKeepReasonLabel(entry.reason),
                            tone: SemanticTone.info,
                            compact: true,
                          ),
                          const SizedBox(width: 8),
                        ],
                        Text(
                          formatBinaryBytes(entry.bytes),
                          style: context.textTheme.bodySmall?.copyWith(
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                      ],
                    ),
                  );
                },
              ),
            ),
          ),
      ],
    );
  }
}
