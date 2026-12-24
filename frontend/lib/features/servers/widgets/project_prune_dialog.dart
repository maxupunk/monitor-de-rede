import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/agent_permission_models.dart';
import 'package:netmonitor_app/features/servers/models/project_prune_models.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/features/servers/providers/project_prune_provider.dart';
import 'package:netmonitor_app/features/servers/utils/project_prune_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/agent_allow_line.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// "Limpar resíduo do projeto" (ADR 032): prévia do que fica e do que sai,
/// nome digitado e a limpeza da prévia aprovada, que segue em segundo plano —
/// reaberto no meio, o diálogo mostra o andamento.
Future<void> showProjectPruneDialog(
  BuildContext context,
  WidgetRef ref, {
  required String project,
  required List<String> hostPolicy,
}) async {
  final docker = ref.read(dockerProvider.notifier);
  final prunes = ref.read(projectPrunesProvider.notifier);
  final runKey = ProjectPrunesNotifier.keyOf(
    ref.read(dockerProvider).selectedHostKey,
    project,
  );
  await showAdaptiveFormSheet<void>(
    context: context,
    title: 'Limpar resíduo de $project',
    subtitle:
        'Fica só o que o projeto usa para subir; código-fonte e o resto saem, sem cópia',
    maxWidth: 680,
    builder: (sheetCtx) => Consumer(
      builder: (context, ref, _) => ProjectPruneDialogBody(
        project: project,
        hostPolicy: hostPolicy,
        run: ref.watch(projectPrunesProvider.select((runs) => runs[runKey])),
        loadPlan: () => docker.fetchProjectPrunePlan(project),
        prune: (token, confirm) async => prunes.accept(
          await docker.pruneProject(project, token: token, confirm: confirm),
        ),
        onClose: () => Navigator.of(sheetCtx).pop(),
      ),
    ),
  );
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
    this.run,
  });

  final String project;
  final List<String> hostPolicy;
  final Future<ProjectPrunePlan> Function() loadPlan;

  /// Pede a limpeza; volta quando a central a aceita.
  final Future<void> Function(String token, String confirm) prune;
  final VoidCallback onClose;

  /// A última limpeza deste projeto, em andamento ou terminada.
  final ProjectPruneRun? run;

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

  /// A limpeza que esta tela viu em andamento: o fim dela aparece aqui.
  String? _watched;

  bool get _allowed => widget.hostPolicy.contains(projectPrunePermission);

  @override
  void initState() {
    super.initState();
    _confirm.addListener(() => setState(() {}));
    _watch();
    if (_allowed && _watched == null) _load();
  }

  @override
  void didUpdateWidget(ProjectPruneDialogBody oldWidget) {
    super.didUpdateWidget(oldWidget);
    _watch();
  }

  void _watch() {
    final run = widget.run;
    if (run != null && run.isRunning) _watched = run.runId;
  }

  @override
  void dispose() {
    _confirm.dispose();
    super.dispose();
  }

  Future<void> _load() async {
    setState(() {
      _watched = null;
      _plan = null;
      _confirm.clear();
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
      await widget.prune(plan.token, _confirm.text.trim());
      if (!mounted) return;
      setState(() => _pruning = false);
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _pruning = false;
        _pruneError = describeActionError(
          err,
          fallback: 'A limpeza não começou.',
        );
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    if (!_allowed) {
      return _MissingPermission(
        policy: widget.hostPolicy,
        onClose: widget.onClose,
      );
    }
    final run = widget.run;
    if (run != null && run.isRunning) {
      return _Running(run: run, onClose: widget.onClose);
    }
    if (run != null && run.runId == _watched) {
      return _Result(run: run, onClose: widget.onClose, onReload: _load);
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
        if (run != null) ...<Widget>[
          _LastRun(run: run),
          const SizedBox(height: 10),
        ],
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
              onPressed: widget.onClose,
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
                label: Text(_pruning ? 'Pedindo…' : 'Limpar resíduo'),
              ),
          ],
        ),
      ],
    );
  }
}

class _Running extends StatelessWidget {
  const _Running({required this.run, required this.onClose});

  final ProjectPruneRun run;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        LoadingStateView(message: pruneStageLabel(run)),
        const SizedBox(height: 10),
        _Notice(
          tone: SemanticTone.info,
          icon: Icons.info_outline,
          text:
              'Pode fechar esta tela: a limpeza continua no servidor, e o '
              'resultado aparece aqui quando você voltar.'
              '${run.startedBy == null ? '' : ' Pedida por ${run.startedBy}.'}',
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

class _Result extends StatelessWidget {
  const _Result({
    required this.run,
    required this.onClose,
    required this.onReload,
  });

  final ProjectPruneRun run;
  final VoidCallback onClose;
  final VoidCallback onReload;

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        _Notice(
          tone: pruneRunTone(run),
          icon: run.succeeded ? Icons.task_alt : Icons.error_outline,
          text: pruneResultText(run),
        ),
        const SizedBox(height: 16),
        SymmetricalActionBar(
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            OutlinedButton(onPressed: onClose, child: const Text('Fechar')),
            if (!run.succeeded)
              FilledButton.icon(
                onPressed: onReload,
                icon: const Icon(Icons.refresh, size: 18),
                label: const Text('Refazer a prévia'),
              ),
          ],
        ),
      ],
    );
  }
}

/// A limpeza anterior, acima da prévia nova.
class _LastRun extends StatelessWidget {
  const _LastRun({required this.run});

  final ProjectPruneRun run;

  @override
  Widget build(BuildContext context) => _Notice(
    tone: pruneRunTone(run),
    icon: run.succeeded ? Icons.history : Icons.error_outline,
    text:
        'Última limpeza'
        '${run.finishedAt == null ? '' : ' (${formatRelativeTime(run.finishedAt)})'}'
        ': ${pruneResultText(run)}',
  );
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
