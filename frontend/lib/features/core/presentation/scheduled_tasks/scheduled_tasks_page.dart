import 'dart:convert';

import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/form_validators.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/core/models/event_models.dart';
import 'package:netmonitor_app/features/core/models/operations_models.dart';
import 'package:netmonitor_app/features/core/providers/scheduled_tasks_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

const List<(String, String)> _cronPresets = <(String, String)>[
  ('*/15 * * * *', 'A cada 15 min'),
  ('0 * * * *', 'A cada hora'),
  ('0 3 * * *', 'Todo dia às 03:00'),
  ('0 8 * * 1-5', 'Seg–Sex às 08:00'),
  ('0 4 * * 0', 'Domingos às 04:00'),
];

/// O desfecho de uma execução, igual no cartão da tarefa e no histórico.
class _RunStatusChip extends StatelessWidget {
  const _RunStatusChip(this.status);

  final String status;

  @override
  Widget build(BuildContext context) {
    final (label, tone) = switch (status) {
      'success' || 'succeeded' || 'ok' => ('Concluída', SemanticTone.success),
      'failed' || 'error' => ('Falhou', SemanticTone.error),
      'skipped' => ('Não rodou', SemanticTone.warning),
      'running' => ('Executando...', SemanticTone.info),
      _ => (status, SemanticTone.info),
    };
    return SemanticChip(label: label, tone: tone, compact: true);
  }
}

/// Tela de Tarefas Agendadas (paridade 100% com `ScheduledTasksPage.vue`).
class ScheduledTasksPage extends ConsumerStatefulWidget {
  const ScheduledTasksPage({super.key});

  @override
  ConsumerState<ScheduledTasksPage> createState() => _ScheduledTasksPageState();
}

class _ScheduledTasksPageState extends ConsumerState<ScheduledTasksPage> {
  final TextEditingController _searchCtrl = TextEditingController();
  VoidCallback? _unsubscribe;

  @override
  void initState() {
    super.initState();
    // O que mudou com o stream fora do ar não é reenviado; e ligar ou desligar
    // uma área muda o que cada tarefa pode rodar.
    final bus = ref.read(sseServiceProvider.notifier);
    _unsubscribe = bus.onEvent(
      <String>['stream:connected', 'stream:resync', 'areas:updated'],
      (_, _) => bus.scheduleRefresh('scheduled_tasks', () async {
        if (!mounted || !ref.read(scheduledTasksProvider).loaded) return;
        await ref.read(scheduledTasksProvider.notifier).fetchTasks(quiet: true);
      }),
    );
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      ref.read(scheduledTasksProvider.notifier).fetchTasks();
      ref.read(scheduledTasksProvider.notifier).fetchCatalog();
    });
  }

  @override
  void dispose() {
    _unsubscribe?.call();
    _searchCtrl.dispose();
    super.dispose();
  }

  Future<void> _openTaskForm({
    ScheduledTask? existing,
    String? presetName,
    String? presetTool,
    String? presetCron,
  }) async {
    await ref.read(scheduledTasksProvider.notifier).fetchCatalog(force: true);
    if (!mounted) return;
    final loaded = ref.read(scheduledTasksProvider);
    if (loaded.catalog.isEmpty) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            loaded.catalogError ??
                'Nenhuma ação disponível para agendar com as áreas ligadas.',
          ),
        ),
      );
      return;
    }

    await showAdaptiveFormSheet<void>(
      context: context,
      title: existing == null
          ? 'Nova tarefa agendada'
          : 'Editar tarefa agendada',
      subtitle: 'Escolha o que fazer, com quais parâmetros e quando rodar.',
      maxWidth: 660,
      builder: (_) => _ScheduledTaskFormSheetBody(
        existing: existing,
        presetName: presetName,
        presetTool: presetTool,
        presetCron: presetCron,
      ),
    );
  }

  Future<void> _openRunsSheet(ScheduledTask task) async {
    await showAdaptiveFormSheet<void>(
      context: context,
      title: 'Histórico de execuções',
      subtitle: task.name,
      maxWidth: 680,
      builder: (_) => _TaskRunsBody(task: task),
    );
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(scheduledTasksProvider);
    final auth = ref.watch(authProvider);
    final q = _searchCtrl.text.trim().toLowerCase();
    final filtered = state.tasks
        .where((t) {
          if (q.isEmpty) return true;
          return t.name.toLowerCase().contains(q) ||
              t.tool.toLowerCase().contains(q) ||
              t.scheduleLabel.toLowerCase().contains(q);
        })
        .toList(growable: false);

    return LayoutBuilder(
      builder: (context, constraints) {
        final isCompact = constraints.maxWidth < 680;
        final scheme = context.colorScheme;

        return RefreshIndicator(
          onRefresh: () =>
              ref.read(scheduledTasksProvider.notifier).fetchTasks(),
          child: ListView(
            children: <Widget>[
              if (isCompact)
                Row(
                  children: <Widget>[
                    Expanded(
                      child: Text(
                        'Tarefas Agendadas',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: context.textTheme.headlineSmall?.copyWith(
                          fontWeight: FontWeight.w800,
                          color: scheme.onSurface,
                        ),
                      ),
                    ),
                    if (auth.canWrite) ...<Widget>[
                      const SizedBox(width: 8),
                      FilledButton.icon(
                        style: FilledButton.styleFrom(
                          visualDensity: VisualDensity.compact,
                          padding: const EdgeInsets.symmetric(
                            horizontal: 12,
                            vertical: 8,
                          ),
                        ),
                        onPressed: () => _openTaskForm(),
                        icon: const Icon(Icons.add, size: 18),
                        label: const Text('Nova'),
                      ),
                    ],
                  ],
                )
              else
                Wrap(
                  spacing: 12,
                  runSpacing: 10,
                  alignment: WrapAlignment.spaceBetween,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: <Widget>[
                    Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: <Widget>[
                        Text(
                          'Tarefas Agendadas',
                          style: context.textTheme.headlineSmall?.copyWith(
                            fontWeight: FontWeight.w800,
                            color: scheme.onSurface,
                          ),
                        ),
                        const SizedBox(height: 2),
                        Text(
                          'Automação periódica com prévia de risco e histórico por execução',
                          style: context.textTheme.bodyMedium?.copyWith(
                            color: scheme.onSurfaceVariant,
                          ),
                        ),
                      ],
                    ),
                    if (auth.canWrite)
                      FilledButton.icon(
                        onPressed: () => _openTaskForm(),
                        icon: const Icon(Icons.add, size: 18),
                        label: const Text('Nova tarefa'),
                      ),
                  ],
                ),
              const SizedBox(height: 10),
              UnifiedFilterBar(
                searchController: _searchCtrl,
                searchHint: 'Buscar tarefa ou ferramenta...',
                onSearchChanged: (_) => setState(() {}),
                quickChips: auth.canWrite
                    ? <Widget>[
                        ActionChip(
                          visualDensity: VisualDensity.compact,
                          materialTapTargetSize:
                              MaterialTapTargetSize.shrinkWrap,
                          avatar: const Icon(Icons.radar, size: 16),
                          label: const Text('Modelo: Checagem diária'),
                          onPressed: () => _openTaskForm(
                            presetName: 'Checagem diária de rede',
                            presetCron: '0 7 * * *',
                          ),
                        ),
                        if (auth.isAdmin)
                          ActionChip(
                            visualDensity: VisualDensity.compact,
                            materialTapTargetSize:
                                MaterialTapTargetSize.shrinkWrap,
                            avatar: const Icon(
                              Icons.view_in_ar_outlined,
                              size: 16,
                            ),
                            label: const Text('Modelo: Rotina Docker (Admin)'),
                            onPressed: () => _openTaskForm(
                              presetName: 'Rotina programada de container',
                              presetCron: '0 4 * * 0',
                            ),
                          ),
                      ]
                    : const <Widget>[],
              ),
              const SizedBox(height: 14),
              if (state.loading && state.tasks.isEmpty)
                const LoadingStateView(
                  message: 'Carregando tarefas agendadas...',
                )
              else if (state.error != null && state.tasks.isEmpty)
                ErrorStateView(
                  message: state.error!,
                  onRetry: () =>
                      ref.read(scheduledTasksProvider.notifier).fetchTasks(),
                )
              else if (filtered.isEmpty && state.tasks.isNotEmpty)
                EmptyStateView(
                  title: 'Nenhuma tarefa encontrada',
                  description:
                      'Nada corresponde a "${_searchCtrl.text.trim()}".',
                  icon: Icons.search_off,
                  action: OutlinedButton(
                    onPressed: () => setState(_searchCtrl.clear),
                    child: const Text('Limpar busca'),
                  ),
                )
              else if (filtered.isEmpty)
                EmptyStateView(
                  title: 'Nenhuma tarefa agendada',
                  description:
                      'Crie automações recorrentes usando as ferramentas do catálogo.',
                  icon: Icons.event_repeat_outlined,
                  action: auth.canWrite
                      ? FilledButton.icon(
                          onPressed: () => _openTaskForm(),
                          icon: const Icon(Icons.add),
                          label: const Text('Nova tarefa'),
                        )
                      : null,
                )
              else
                for (final task in filtered) ...<Widget>[
                  SectionCard(
                    title: task.name,
                    subtitle: task.cron.trim().isNotEmpty
                        ? '${task.scheduleLabel} (${task.cron})'
                        : task.scheduleLabel,
                    icon: Icons.event_repeat_outlined,
                    iconTone: task.lastStatus == 'failed'
                        ? SemanticTone.error
                        : (task.enabled
                              ? SemanticTone.primary
                              : SemanticTone.secondary),
                    // Quem só pode parar a tarefa pausa, mas não retoma.
                    trailing:
                        auth.canWrite &&
                            (task.canRun || (task.canStop && task.enabled))
                        ? Switch(
                            value: task.enabled,
                            onChanged: (v) async {
                              try {
                                await ref
                                    .read(scheduledTasksProvider.notifier)
                                    .setEnabled(task.id, v);
                              } catch (err) {
                                if (!context.mounted) return;
                                ScaffoldMessenger.of(context).showSnackBar(
                                  SnackBar(content: Text(describeError(err))),
                                );
                              }
                            },
                          )
                        : SemanticChip(
                            label: task.enabled ? 'Ativa' : 'Pausada',
                            tone: task.enabled
                                ? SemanticTone.success
                                : SemanticTone.secondary,
                            compact: true,
                          ),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: <Widget>[
                        Wrap(
                          spacing: 6,
                          runSpacing: 6,
                          children: <Widget>[
                            if (task.tool.trim().isNotEmpty)
                              SemanticChip(
                                label: task.tool,
                                tone: SemanticTone.info,
                                compact: true,
                              ),
                            if (task.origin == 'ai')
                              const SemanticChip(
                                label: 'Criada pela IA',
                                tone: SemanticTone.ai,
                                compact: true,
                              ),
                            if (task.isBlocked)
                              Tooltip(
                                message: task.blockedReason!,
                                child: const SemanticChip(
                                  label: 'Área desligada',
                                  tone: SemanticTone.warning,
                                  icon: Icons.block,
                                  compact: true,
                                ),
                              ),
                            if (task.running)
                              const _RunStatusChip('running')
                            else if (task.lastStatus != null)
                              _RunStatusChip(task.lastStatus!),
                            if (task.ownerId == null)
                              const Tooltip(
                                message:
                                    'O usuário que assinava foi excluído, e a '
                                    'tarefa vai falhar. Edite e salve para '
                                    'assumi-la.',
                                child: SemanticChip(
                                  label: 'Sem responsável',
                                  tone: SemanticTone.warning,
                                  icon: Icons.person_off_outlined,
                                  compact: true,
                                ),
                              )
                            else if (task.ownerName != null)
                              SemanticChip(
                                label: 'Por ${task.ownerName!}',
                                tone: SemanticTone.secondary,
                                compact: true,
                              ),
                          ],
                        ),
                        const SizedBox(height: 8),
                        Text(
                          'Próxima: ${task.isBlocked
                              ? 'bloqueada'
                              : !task.enabled
                              ? 'pausada'
                              : formatShortDateTime(task.nextRunAt, fallback: '—')} · '
                          'Última: ${formatRelativeTime(task.lastRunAt)}',
                          style: context.textTheme.bodySmall?.copyWith(
                            color: context.colorScheme.onSurfaceVariant,
                          ),
                        ),
                        if (task.lastMessage != null &&
                            task.lastMessage!.isNotEmpty) ...<Widget>[
                          const SizedBox(height: 4),
                          Text(
                            task.lastMessage!,
                            style: context.textTheme.bodySmall,
                          ),
                        ],
                        if (auth.canWrite && !task.canRun) ...<Widget>[
                          const SizedBox(height: 8),
                          NestedPanel(
                            tone: SemanticTone.warning,
                            child: Text(task.accessReason!),
                          ),
                        ],
                        const SizedBox(height: 10),
                        SymmetricalActionBar(
                          spacing: 8,
                          runSpacing: 8,
                          children: <Widget>[
                            if (auth.canWrite && task.canRun)
                              FilledButton.tonalIcon(
                                onPressed: task.running || task.isBlocked
                                    ? null
                                    : () async {
                                        try {
                                          await ref
                                              .read(
                                                scheduledTasksProvider.notifier,
                                              )
                                              .runNow(task.id);
                                          if (!context.mounted) return;
                                          ScaffoldMessenger.of(
                                            context,
                                          ).showSnackBar(
                                            const SnackBar(
                                              content: Text(
                                                'Execução iniciada. O resultado aparece aqui quando terminar.',
                                              ),
                                            ),
                                          );
                                        } catch (err) {
                                          if (!context.mounted) return;
                                          ScaffoldMessenger.of(
                                            context,
                                          ).showSnackBar(
                                            SnackBar(
                                              content: Text(describeError(err)),
                                            ),
                                          );
                                        }
                                      },
                                icon: const Icon(Icons.play_arrow, size: 18),
                                label: const Text('Rodar agora'),
                              ),
                            if (task.canRead)
                              OutlinedButton.icon(
                                onPressed: () => _openRunsSheet(task),
                                icon: const Icon(Icons.history, size: 18),
                                label: const Text('Histórico'),
                              ),
                            if (auth.canWrite && task.canRun)
                              OutlinedButton.icon(
                                onPressed: () => _openTaskForm(existing: task),
                                icon: const Icon(Icons.edit_outlined, size: 18),
                                label: const Text('Editar'),
                              ),
                            if (auth.canWrite && task.canStop)
                              OutlinedButton.icon(
                                onPressed: () async {
                                  final ok = await showConfirmActionDialog(
                                    context: context,
                                    title: 'Excluir tarefa?',
                                    message:
                                        'A tarefa "${task.name}" e o histórico de execuções dela serão removidos de vez.',
                                    confirmLabel: 'Excluir',
                                  );
                                  if (ok) {
                                    try {
                                      await ref
                                          .read(scheduledTasksProvider.notifier)
                                          .remove(task.id);
                                    } catch (err) {
                                      if (!context.mounted) return;
                                      ScaffoldMessenger.of(
                                        context,
                                      ).showSnackBar(
                                        SnackBar(
                                          content: Text(describeError(err)),
                                        ),
                                      );
                                    }
                                  }
                                },
                                icon: Icon(
                                  Icons.delete_outline,
                                  size: 18,
                                  color: context.colorScheme.error,
                                ),
                                label: Text(
                                  'Excluir',
                                  style: TextStyle(
                                    color: context.colorScheme.error,
                                  ),
                                ),
                              ),
                          ],
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(height: 10),
                ],
            ],
          ),
        );
      },
    );
  }
}

class _ScheduledTaskFormSheetBody extends ConsumerStatefulWidget {
  const _ScheduledTaskFormSheetBody({
    this.existing,
    this.presetName,
    this.presetTool,
    this.presetCron,
  });

  final ScheduledTask? existing;
  final String? presetName;
  final String? presetTool;
  final String? presetCron;

  @override
  ConsumerState<_ScheduledTaskFormSheetBody> createState() =>
      _ScheduledTaskFormSheetBodyState();
}

class _ScheduledTaskFormSheetBodyState
    extends ConsumerState<_ScheduledTaskFormSheetBody> {
  final GlobalKey<FormState> _formKey = GlobalKey<FormState>();
  late final TextEditingController _nameCtrl;
  late final TextEditingController _descCtrl;
  late final TextEditingController _cronCtrl;
  late String _selectedTool;
  late final Map<String, dynamic> _args;
  late bool _enabled;
  ScheduledTaskPreview? _preview;
  bool _previewLoading = false;
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    final existing = widget.existing;
    final auth = ref.read(authProvider);
    final allTools = ref
        .read(scheduledTasksProvider)
        .catalog
        .where((t) => auth.isAdmin || !t.adminOnly)
        .toList(growable: false);

    _nameCtrl = TextEditingController(
      text: existing?.name ?? widget.presetName ?? '',
    );
    _descCtrl = TextEditingController(text: existing?.description ?? '');
    _cronCtrl = TextEditingController(
      text: existing?.cron ?? widget.presetCron ?? '0 3 * * *',
    );
    _selectedTool =
        existing?.tool ??
        (widget.presetTool != null &&
                allTools.any((t) => t.name == widget.presetTool)
            ? widget.presetTool!
            : (allTools.isNotEmpty ? allTools.first.name : ''));
    _args = Map<String, dynamic>.from(
      existing?.arguments ?? const <String, dynamic>{},
    );
    _enabled = existing?.enabled ?? true;
  }

  @override
  void dispose() {
    _nameCtrl.dispose();
    _descCtrl.dispose();
    _cronCtrl.dispose();
    super.dispose();
  }

  Future<void> _runPreview() async {
    if (_selectedTool.isEmpty || _cronCtrl.text.trim().isEmpty) return;
    setState(() {
      _previewLoading = true;
      _error = null;
    });
    try {
      final res = await ref
          .read(scheduledTasksProvider.notifier)
          .preview(
            tool: _selectedTool,
            arguments: _args,
            cron: _cronCtrl.text.trim(),
          );
      if (!mounted) return;
      setState(() {
        _preview = res;
        _previewLoading = false;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _error = describeError(err);
        _previewLoading = false;
      });
    }
  }

  Future<void> _save() async {
    if (!_formKey.currentState!.validate()) return;
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      final input = <String, dynamic>{
        'name': _nameCtrl.text.trim(),
        'description': _descCtrl.text.trim().isEmpty
            ? null
            : _descCtrl.text.trim(),
        'tool': _selectedTool,
        'arguments': _args,
        'cron': _cronCtrl.text.trim(),
        'enabled': _enabled,
      };
      final notifier = ref.read(scheduledTasksProvider.notifier);
      final existing = widget.existing;
      if (existing == null) {
        await notifier.create(input);
      } else {
        await notifier.update(existing.id, input);
      }
      if (mounted) {
        Navigator.of(context).pop();
      }
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _error = describeError(err);
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final auth = ref.watch(authProvider);
    final allTools = ref
        .watch(scheduledTasksProvider)
        .catalog
        .where((t) => auth.isAdmin || !t.adminOnly)
        .toList(growable: false);

    final toolObj = allTools.cast<SchedulableTool?>().firstWhere(
      (t) => t?.name == _selectedTool,
      orElse: () => null,
    );
    final props = asJsonMap(toolObj?.parameters['properties']);
    final required = asStringList(toolObj?.parameters['required']);

    return Form(
      key: _formKey,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          TextFormField(
            controller: _nameCtrl,
            decoration: const InputDecoration(labelText: 'Nome da tarefa'),
            validator: FormValidators.required('Informe um nome.'),
          ),
          const SizedBox(height: 12),
          TextFormField(
            controller: _descCtrl,
            decoration: const InputDecoration(
              labelText: 'Descrição (opcional)',
            ),
          ),
          const SizedBox(height: 12),
          if (allTools.isNotEmpty)
            AppDropdownFormField<String>(
              initialValue: _selectedTool,
              decoration: const InputDecoration(labelText: 'Ferramenta / Ação'),
              items: <DropdownMenuItem<String>>[
                // A da própria tarefa, quando a área dela está desligada:
                // mostrar outra no lugar esconderia o que será salvo.
                if (toolObj == null)
                  DropdownMenuItem<String>(
                    value: _selectedTool,
                    child: Text(
                      '$_selectedTool (indisponível)',
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                for (final t in allTools)
                  DropdownMenuItem<String>(
                    value: t.name,
                    child: Text(
                      '${t.groupLabel} · ${t.name}',
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
              ],
              onChanged: (v) {
                if (v != null) {
                  setState(() {
                    _selectedTool = v;
                    _args.clear();
                    _preview = null;
                  });
                }
              },
            ),
          if (toolObj != null && toolObj.description.isNotEmpty) ...<Widget>[
            const SizedBox(height: 6),
            Text(
              toolObj.description,
              style: context.textTheme.bodySmall?.copyWith(
                color: context.colorScheme.onSurfaceVariant,
              ),
            ),
          ],
          if (props.isNotEmpty) ...<Widget>[
            const SizedBox(height: 12),
            NestedPanel(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  Text(
                    'Parâmetros da ferramenta',
                    style: context.textTheme.labelLarge?.copyWith(
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                  const SizedBox(height: 8),
                  for (final entry in props.entries) ...<Widget>[
                    _SchemaFieldInput(
                      key: ValueKey<String>('$_selectedTool:${entry.key}'),
                      fieldName: entry.key,
                      schema: asJsonMap(entry.value),
                      isRequired: required.contains(entry.key),
                      value: _args[entry.key],
                      onChanged: (val) {
                        setState(() {
                          _preview = null;
                          if (val == null || (val is String && val.isEmpty)) {
                            _args.remove(entry.key);
                          } else {
                            _args[entry.key] = val;
                          }
                        });
                      },
                    ),
                    const SizedBox(height: 8),
                  ],
                ],
              ),
            ),
          ],
          const SizedBox(height: 12),
          Text(
            'Quando rodar',
            style: context.textTheme.labelLarge?.copyWith(
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 6),
          Wrap(
            spacing: 6,
            runSpacing: 6,
            children: <Widget>[
              for (final (expr, label) in _cronPresets)
                ChoiceChip(
                  selected: _cronCtrl.text.trim() == expr,
                  label: Text(label),
                  onSelected: (_) {
                    setState(() {
                      _cronCtrl.text = expr;
                      _preview = null;
                    });
                  },
                ),
            ],
          ),
          const SizedBox(height: 10),
          LayoutBuilder(
            builder: (context, constraints) {
              final cronField = TextFormField(
                controller: _cronCtrl,
                style: const TextStyle(fontFamily: 'monospace'),
                onChanged: (_) => setState(() => _preview = null),
                decoration: const InputDecoration(
                  labelText: 'Expressão Cron',
                  hintText: '0 3 * * *',
                  helperText:
                      'Minuto, hora, dia, mês e dia da semana, no horário do '
                      'servidor.',
                  helperMaxLines: 3,
                ),
                validator: FormValidators.required('Informe a expressão Cron.'),
              );
              final previewBtn = OutlinedButton.icon(
                onPressed: _previewLoading ? null : _runPreview,
                icon: _previewLoading
                    ? const SizedBox(
                        width: 16,
                        height: 16,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.preview_outlined, size: 18),
                label: const Text('Conferir'),
              );
              if (constraints.maxWidth < 440) {
                return Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    cronField,
                    const SizedBox(height: 8),
                    previewBtn,
                  ],
                );
              }
              return Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Expanded(child: cronField),
                  const SizedBox(width: 8),
                  previewBtn,
                ],
              );
            },
          ),
          if (_preview != null) ...<Widget>[
            const SizedBox(height: 12),
            NestedPanel(
              tone: _preview!.valid ? SemanticTone.success : SemanticTone.error,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Text(
                    _preview!.valid
                        ? (_preview!.scheduleLabel ?? 'Agenda válida')
                        : 'Existem pendências na configuração:',
                    style: const TextStyle(fontWeight: FontWeight.w700),
                  ),
                  if (_preview!.summary != null) ...<Widget>[
                    const SizedBox(height: 4),
                    Text(_preview!.summary!),
                  ],
                  if (_preview!.riskReason != null) ...<Widget>[
                    const SizedBox(height: 6),
                    SemanticChip(
                      label: 'Risco: ${_preview!.riskReason!}',
                      tone: SemanticTone.warning,
                      compact: true,
                    ),
                  ],
                  for (final errMsg in _preview!.errors)
                    Text(
                      '• $errMsg',
                      style: TextStyle(color: context.colorScheme.error),
                    ),
                  if (_preview!.nextRuns.isNotEmpty) ...<Widget>[
                    const SizedBox(height: 6),
                    Text(
                      'Próximas execuções, no horário deste aparelho: ${_preview!.nextRuns.take(3).map(formatShortDateTime).join(' · ')}',
                      style: context.textTheme.bodySmall,
                    ),
                  ],
                ],
              ),
            ),
          ],
          const SizedBox(height: 8),
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            value: _enabled,
            onChanged: (v) => setState(() => _enabled = v),
            title: const Text('Tarefa ativa'),
          ),
          // Junto do botão: no celular, o topo do formulário já rolou.
          if (_error != null) ...<Widget>[
            const SizedBox(height: 8),
            NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
          ],
          const SizedBox(height: 14),
          FilledButton.icon(
            onPressed: _saving ? null : _save,
            icon: _saving
                ? const SizedBox(
                    width: 18,
                    height: 18,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  )
                : const Icon(Icons.save_outlined),
            label: Text(
              widget.existing == null ? 'Criar tarefa' : 'Salvar alterações',
            ),
          ),
        ],
      ),
    );
  }
}

class _SchemaFieldInput extends StatelessWidget {
  const _SchemaFieldInput({
    super.key,
    required this.fieldName,
    required this.schema,
    required this.isRequired,
    required this.value,
    required this.onChanged,
  });

  final String fieldName;
  final Map<String, dynamic> schema;
  final bool isRequired;
  final Object? value;
  final ValueChanged<Object?> onChanged;

  static const Set<String> _scalarTypes = <String>{
    'string',
    'integer',
    'number',
  };

  /// O texto digitado no tipo que o esquema pede. O que não converte segue
  /// como texto: a central recusa dizendo qual campo está errado, em vez de a
  /// tela descartar o valor e a tarefa rodar sem ele.
  static Object? _parse(String type, String raw) {
    final text = raw.trim();
    if (text.isEmpty) return null;
    return switch (type) {
      'integer' => int.tryParse(text) ?? text,
      'number' => double.tryParse(text.replaceAll(',', '.')) ?? text,
      'string' => raw,
      _ => _tryDecode(text),
    };
  }

  static Object? _tryDecode(String text) {
    try {
      return jsonDecode(text);
    } on FormatException {
      return text;
    }
  }

  @override
  Widget build(BuildContext context) {
    final label = isRequired ? '$fieldName *' : fieldName;
    final type = (schema['type'] ?? 'string').toString();
    final desc = schema['description']?.toString();
    final enumValues = schema['enum'] is List ? schema['enum'] as List : null;

    if (type == 'boolean') {
      return SwitchListTile(
        contentPadding: EdgeInsets.zero,
        dense: true,
        value: value == true,
        onChanged: onChanged,
        title: Text(label),
        subtitle: desc != null ? Text(desc) : null,
      );
    }

    if (enumValues != null && enumValues.isNotEmpty) {
      return AppDropdownFormField<Object?>(
        initialValue: enumValues.contains(value) ? value : null,
        decoration: InputDecoration(
          labelText: label,
          helperText: desc,
          helperMaxLines: 4,
          isDense: true,
        ),
        items: <DropdownMenuItem<Object?>>[
          if (!isRequired)
            const DropdownMenuItem<Object?>(child: Text('Padrão')),
          for (final item in enumValues)
            DropdownMenuItem<Object?>(
              value: item,
              child: Text(item.toString(), overflow: TextOverflow.ellipsis),
            ),
        ],
        onChanged: onChanged,
      );
    }

    final itemType = asJsonMap(schema['items'])['type']?.toString();
    final isSimpleList = type == 'array' && _scalarTypes.contains(itemType);
    final isJson = !isSimpleList && !_scalarTypes.contains(type);
    final current = value;
    final hint = isSimpleList
        ? 'Separe por vírgula.'
        : isJson
        ? 'Em JSON.'
        : null;
    return TextFormField(
      initialValue: isSimpleList && current is List
          ? current.join(', ')
          : isJson && current != null && current is! String
          ? jsonEncode(current)
          : current?.toString() ?? '',
      keyboardType: isJson
          ? TextInputType.multiline
          : (type == 'integer' || type == 'number')
          ? TextInputType.number
          : TextInputType.text,
      minLines: isJson ? 3 : 1,
      maxLines: isJson ? 8 : 1,
      decoration: InputDecoration(
        labelText: label,
        helperText: <String>[?desc, ?hint].join(' '),
        helperMaxLines: 4,
        isDense: true,
      ),
      onChanged: (raw) {
        if (!isSimpleList) {
          onChanged(_parse(type, raw));
          return;
        }
        final items = <Object>[
          for (final part in raw.split(',')) ?_parse(itemType!, part.trim()),
        ];
        onChanged(items.isEmpty ? null : items);
      },
    );
  }
}

class _TaskRunsBody extends ConsumerStatefulWidget {
  const _TaskRunsBody({required this.task});

  final ScheduledTask task;

  @override
  ConsumerState<_TaskRunsBody> createState() => _TaskRunsBodyState();
}

class _TaskRunsBodyState extends ConsumerState<_TaskRunsBody> {
  List<ScheduledTaskRun> _runs = const <ScheduledTaskRun>[];
  PaginationMeta? _meta;
  bool _loading = true;
  String? _error;

  @override
  void initState() {
    super.initState();
    _load();
  }

  /// Junta uma página à lista, sem repetir: uma execução nova empurra as
  /// páginas, e a atualização ao vivo não recolhe o que já foi carregado. Uma
  /// resposta atrasada não devolve ao "Executando" o que já terminou.
  List<ScheduledTaskRun> _merge(List<ScheduledTaskRun> page) {
    final byId = <int, ScheduledTaskRun>{for (final run in _runs) run.id: run};
    for (final run in page) {
      final isStale =
          run.finishedAt == null && byId[run.id]?.finishedAt != null;
      if (!isStale) byId[run.id] = run;
    }
    return byId.values.toList(growable: false)
      ..sort((a, b) => b.id.compareTo(a.id));
  }

  Future<void> _load({int page = 1}) async {
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final res = await ref
          .read(scheduledTasksProvider.notifier)
          .fetchRuns(widget.task.id, page: page);
      if (!mounted) return;
      setState(() {
        _runs = _merge(res.runs);
        if (_meta == null || page >= _meta!.currentPage) _meta = res.meta;
        _loading = false;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _loading = false;
        _error = describeError(err);
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    ref.listen<ScheduledTasksState>(scheduledTasksProvider, (prev, next) {
      if (prev?.lastEventSeq != next.lastEventSeq &&
          next.lastEventTaskId == widget.task.id) {
        _load();
      }
    });

    if (_loading && _runs.isEmpty) {
      return const LoadingStateView(message: 'Carregando execuções...');
    }
    if (_error != null && _runs.isEmpty) {
      return ErrorStateView(message: _error!, onRetry: _load);
    }
    if (_runs.isEmpty) {
      return const EmptyStateView(
        title: 'Nenhuma execução registrada ainda',
        icon: Icons.history,
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        for (final run in _runs) ...<Widget>[
          ExpansionTile(
            key: ValueKey<int>(run.id),
            tilePadding: EdgeInsets.zero,
            title: Wrap(
              spacing: 8,
              runSpacing: 4,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: <Widget>[
                Text(formatDateTime(run.startedAt)),
                _RunStatusChip(run.status),
              ],
            ),
            subtitle: Text(
              '${run.trigger == 'manual' ? 'Rodada à mão' : 'Agendada'}'
              '${run.durationMs != null ? ' · ${formatElapsedMs(run.durationMs)}' : ''}'
              '${run.message != null ? ' · ${run.message}' : ''}',
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
            ),
            children: <Widget>[
              if (run.message != null)
                Padding(
                  padding: const EdgeInsets.only(bottom: 10),
                  child: Align(
                    alignment: Alignment.centerLeft,
                    child: SelectableText(run.message!),
                  ),
                ),
              if (run.result != null)
                Padding(
                  padding: const EdgeInsets.only(bottom: 10),
                  child: CodeViewer(
                    title: 'Resultado',
                    code: const JsonEncoder.withIndent(
                      '  ',
                    ).convert(run.result),
                    maxHeight: 220,
                  ),
                ),
            ],
          ),
          const Divider(height: 1),
        ],
        if (_error != null) ...<Widget>[
          const SizedBox(height: 10),
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
        ],
        if (_meta?.hasNext == true) ...<Widget>[
          const SizedBox(height: 10),
          OutlinedButton(
            onPressed: _loading
                ? null
                : () => _load(page: _meta!.currentPage + 1),
            child: const Text('Carregar mais'),
          ),
        ],
      ],
    );
  }
}
