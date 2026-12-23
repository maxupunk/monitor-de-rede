import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/docker_models.dart';
import 'package:netmonitor_app/features/servers/models/docker_transfer_models.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/features/servers/providers/docker_transfers_provider.dart';
import 'package:netmonitor_app/features/servers/utils/docker_transfer_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_action_feedback.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_transfer_card.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Prazo padrão da origem guardada (ADR 026 §5).
const int dockerTransferDefaultRetainDays = 7;

final RegExp _projectName = RegExp(r'^[a-z0-9][a-z0-9_-]{0,62}$');

/// O nome de projeto que o compose aceita, a partir de um nome qualquer
/// (`Meu App` → `meu-app`). Vazio vira `app`.
String dockerProjectNameFrom(String raw) {
  final mapped = raw
      .replaceFirst(RegExp(r'^/'), '')
      .toLowerCase()
      .replaceAll(RegExp(r'[^a-z0-9_-]'), '-')
      .replaceFirst(RegExp(r'^[-_]+'), '')
      .replaceFirst(RegExp(r'-+$'), '');
  final name = mapped.length > 63 ? mapped.substring(0, 63) : mapped;
  return name.isEmpty ? 'app' : name;
}

/// Abre o assistente de migração (ADR 026): destino e modo, conferência com o
/// compose e o `.env` editáveis, e o andamento ao vivo.
Future<void> showDockerTransferWizard(
  BuildContext context, {
  required String kind,
  required String sourceHost,
  required String sourceRef,
  String? sourceHostName,
  String? partOfProject,
}) {
  final what = kind == 'project' ? 'projeto' : 'container';
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Mover ou copiar o $what $sourceRef',
    subtitle: sourceHostName == null ? null : 'Origem: $sourceHostName',
    maxWidth: 820,
    isDismissible: false,
    builder: (_) => _TransferWizard(
      kind: kind,
      sourceHost: sourceHost,
      sourceRef: sourceRef,
      partOfProject: partOfProject,
    ),
  );
}

class _TransferWizard extends ConsumerStatefulWidget {
  const _TransferWizard({
    required this.kind,
    required this.sourceHost,
    required this.sourceRef,
    this.partOfProject,
  });

  final String kind;
  final String sourceHost;
  final String sourceRef;
  final String? partOfProject;

  @override
  ConsumerState<_TransferWizard> createState() => _TransferWizardState();
}

class _TransferWizardState extends ConsumerState<_TransferWizard> {
  int _step = 0;
  String? _targetHost;
  String _mode = 'move';
  String _copyMethod = 'direct';
  bool _untilCleared = false;

  /// `null`: começa ao confirmar; senão, o horário agendado (hora local).
  DateTime? _scheduledAt;
  late final TextEditingController _project = TextEditingController(
    text: dockerProjectNameFrom(widget.sourceRef),
  );
  final TextEditingController _compose = TextEditingController();
  final TextEditingController _env = TextEditingController();

  DockerTransferPlan? _plan;
  bool _planning = false;
  String? _planError;

  /// O compose ou o `.env` mudaram desde a última conferência.
  bool _edited = false;

  /// O operador mexeu nos arquivos: toda conferência os leva junto, até ele
  /// pedir para refazê-los.
  bool _customFiles = false;

  /// Destino e nome da última conferência: os arquivos foram feitos para eles.
  (String?, String)? _plannedFor;
  bool _starting = false;
  int? _startedId;

  @override
  void dispose() {
    _project.dispose();
    _compose.dispose();
    _env.dispose();
    super.dispose();
  }

  DockerTransfersNotifier get _transfers =>
      ref.read(dockerTransfersProvider.notifier);

  bool get _projectValid => _projectName.hasMatch(_project.text.trim());

  DockerTransferRequest _request({bool withFiles = false}) =>
      DockerTransferRequest(
        kind: widget.kind,
        mode: _mode,
        sourceHost: widget.sourceHost,
        sourceRef: widget.sourceRef,
        targetHost: _targetHost ?? '',
        targetProject: _project.text.trim(),
        compose: withFiles ? _compose.text : null,
        env: withFiles ? _env.text : null,
        copyMethod: _mode == 'move' ? _copyMethod : 'direct',
      );

  /// O horário mínimo aceito: dois minutos à frente (o servidor exige um).
  static DateTime _earliest() => DateTime.now().add(const Duration(minutes: 2));

  Future<void> _pickSchedule() async {
    final now = DateTime.now();
    final initial =
        _scheduledAt ?? DateTime(now.year, now.month, now.day + 1, 3);
    final date = await showDatePicker(
      context: context,
      initialDate: initial,
      firstDate: DateTime(now.year, now.month, now.day),
      lastDate: now.add(const Duration(days: 30)),
      helpText: 'Dia da migração',
    );
    if (date == null || !mounted) return;
    final time = await showTimePicker(
      context: context,
      initialTime: TimeOfDay.fromDateTime(initial),
      helpText: 'Horário da migração',
    );
    if (time == null || !mounted) return;
    final at = DateTime(
      date.year,
      date.month,
      date.day,
      time.hour,
      time.minute,
    );
    if (at.isBefore(_earliest())) {
      await showDockerActionError(
        context,
        'Escolha um horário pelo menos 2 minutos à frente.',
      );
      return;
    }
    setState(() => _scheduledAt = at);
  }

  /// Sai do assistente antes de começar; só pergunta se há edição a perder.
  Future<void> _cancel() async {
    if (_starting) return;
    if (_customFiles) {
      final leave = await showConfirmActionDialog(
        context: context,
        title: 'Sair sem migrar?',
        message:
            'Nada foi mexido nos servidores, mas as suas edições no compose e '
            'no .env serão perdidas.',
        confirmLabel: 'Sair',
        cancelLabel: 'Continuar aqui',
        tone: SemanticTone.warning,
      );
      if (!leave || !mounted) return;
    }
    Navigator.of(context).pop();
  }

  /// "Conferir" do primeiro passo. Com arquivos editados e outro destino,
  /// pergunta o que fazer com eles em vez de descartar em silêncio.
  Future<void> _checkDestination() async {
    final target = (_targetHost, _project.text.trim());
    if (_customFiles && _plannedFor != target) {
      final keep = await showDialog<bool>(
        context: context,
        builder: (dialogContext) => AlertDialog(
          shape: RoundedRectangleBorder(borderRadius: AppTheme.borderRadius),
          title: const Text('Manter o compose e o .env editados?'),
          content: const Text(
            'O destino mudou. Dá para levar os arquivos como você os deixou '
            'ou refazê-los a partir da origem, perdendo as edições.',
          ),
          actions: <Widget>[
            TextButton(
              onPressed: () => Navigator.of(dialogContext).pop(false),
              child: const Text('Refazer'),
            ),
            FilledButton(
              onPressed: () => Navigator.of(dialogContext).pop(true),
              child: const Text('Manter edições'),
            ),
          ],
        ),
      );
      if (keep == null || !mounted) return;
      _customFiles = keep;
    }
    await _check();
  }

  void _onFileEdited() => setState(() {
    _edited = true;
    _customFiles = true;
  });

  Future<void> _check() async {
    final withFiles = _customFiles;
    final target = (_targetHost, _project.text.trim());
    setState(() {
      _step = 1;
      _planning = true;
      _planError = null;
    });
    try {
      final plan = await _transfers.plan(_request(withFiles: withFiles));
      if (!mounted) return;
      setState(() {
        _plan = plan;
        _plannedFor = target;
        _planning = false;
        _edited = false;
        _compose.text = plan.compose;
        _env.text = plan.env;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _planning = false;
        _planError = describeError(
          err,
          fallback: 'Não foi possível conferir a migração',
        );
      });
    }
  }

  Future<void> _start() async {
    final scheduledAt = _scheduledAt;
    if (scheduledAt != null && scheduledAt.isBefore(_earliest())) {
      await showDockerActionError(
        context,
        'O horário escolhido já passou: escolha outro.',
      );
      return;
    }
    setState(() => _starting = true);
    try {
      final transfer = await _transfers.start(
        _request(withFiles: true),
        retainDays: _untilCleared ? null : dockerTransferDefaultRetainDays,
        keepUntilCleared: _untilCleared,
        scheduledFor: scheduledAt,
      );
      if (!mounted) return;
      setState(() {
        _starting = false;
        _startedId = transfer.id;
        _step = 2;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() => _starting = false);
      await showDockerActionError(context, describeError(err));
    }
  }

  @override
  Widget build(BuildContext context) {
    final started = _step > 1;
    // A folha não fecha por toque fora (perderia as edições): o "Voltar" do
    // Android passa pela mesma saída do botão Cancelar.
    return PopScope(
      canPop: false,
      onPopInvokedWithResult: (didPop, _) {
        if (didPop) return;
        if (started) {
          Navigator.of(context).pop();
        } else {
          _cancel();
        }
      },
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: <Widget>[
          Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Expanded(child: _StepHeader(step: _step)),
              if (!started) ...<Widget>[
                const SizedBox(width: 8),
                TextButton.icon(
                  onPressed: _starting ? null : _cancel,
                  icon: const Icon(Icons.close, size: 18),
                  label: const Text('Cancelar'),
                ),
              ],
            ],
          ),
          const SizedBox(height: 16),
          switch (_step) {
            0 => _destination(context),
            1 => _review(context),
            _ => _progress(context),
          },
        ],
      ),
    );
  }

  Widget _sectionTitle(BuildContext context, String text) => Padding(
    padding: const EdgeInsets.only(bottom: 8),
    child: Text(
      text,
      style: context.textTheme.titleSmall?.copyWith(
        fontWeight: FontWeight.w800,
      ),
    ),
  );

  Widget _destination(BuildContext context) {
    final hosts = ref.watch(dockerProvider.select((s) => s.hosts));
    final sameHost = _targetHost == widget.sourceHost;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (widget.partOfProject != null) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.info,
            child: Text(
              'Este container faz parte do projeto ${widget.partOfProject}. '
              'Para levar o projeto inteiro (volumes e serviços juntos), use '
              '"Mover para outro servidor" na aba Projetos.',
            ),
          ),
          const SizedBox(height: 12),
        ],
        _sectionTitle(context, 'Para onde?'),
        ...hosts.map((host) => _hostChoice(context, host)),
        const SizedBox(height: 12),
        TextField(
          controller: _project,
          onChanged: (_) => setState(() {}),
          decoration: InputDecoration(
            labelText: 'Nome do projeto no destino',
            helperText: sameHost
                ? 'No mesmo servidor, use outro nome para clonar ao lado.'
                : 'Pode renomear: minúsculas, números, "-" e "_".',
            errorText: _projectValid
                ? null
                : 'Use minúsculas, números, "-" e "_" (até 63).',
            border: const OutlineInputBorder(),
          ),
        ),
        const SizedBox(height: 16),
        _sectionTitle(context, 'Como?'),
        ChoiceCard(
          title: 'Mover (recomendado)',
          subtitle:
              'A origem para durante a cópia dos volumes: os dados chegam '
              'consistentes. Ela fica intacta até você decidir.',
          icon: Icons.local_shipping_outlined,
          selected: _mode == 'move',
          onTap: () => setState(() => _mode = 'move'),
        ),
        if (_mode == 'move') ...<Widget>[
          const SizedBox(height: 8),
          Padding(
            padding: const EdgeInsets.only(left: 12),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Wrap(
                  spacing: 8,
                  runSpacing: 8,
                  children: <Widget>[
                    ChoiceChip(
                      label: const Text('Cópia direta'),
                      selected: _copyMethod == 'direct',
                      onSelected: (_) => setState(() => _copyMethod = 'direct'),
                    ),
                    ChoiceChip(
                      label: const Text('Parada mínima (rsync)'),
                      selected: _copyMethod == 'rsync',
                      onSelected: (_) => setState(() => _copyMethod = 'rsync'),
                    ),
                  ],
                ),
                const SizedBox(height: 4),
                Text(
                  _copyMethod == 'rsync'
                      ? 'Copia tudo com a origem no ar e, depois de parar, só '
                            'a diferença: a parada vira segundos ou poucos '
                            'minutos, mesmo em volume grande.'
                      : 'Copia o volume inteiro com a origem parada. Simples e '
                            'conferido por SHA-256; a parada dura a cópia toda.',
                  style: context.textTheme.bodySmall,
                ),
              ],
            ),
          ),
        ],
        const SizedBox(height: 8),
        ChoiceCard(
          title: 'Clonar sem parar',
          subtitle:
              'A origem segue no ar. Para homologação ou um segundo '
              'ambiente; banco copiado no ar pode chegar inconsistente.',
          icon: Icons.copy_all_outlined,
          tone: SemanticTone.secondary,
          selected: _mode == 'clone',
          onTap: () => setState(() => _mode = 'clone'),
        ),
        const SizedBox(height: 16),
        _sectionTitle(context, 'Depois de derrubar a origem, guardá-la'),
        Wrap(
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            ChoiceChip(
              label: Text(
                'Por ${countNoun(dockerTransferDefaultRetainDays, 'dia')}',
              ),
              selected: !_untilCleared,
              onSelected: (_) => setState(() => _untilCleared = false),
            ),
            ChoiceChip(
              label: const Text('Até eu remover'),
              selected: _untilCleared,
              onSelected: (_) => setState(() => _untilCleared = true),
            ),
          ],
        ),
        const SizedBox(height: 20),
        Align(
          alignment: Alignment.centerRight,
          child: FilledButton.icon(
            onPressed: _targetHost != null && _projectValid
                ? _checkDestination
                : null,
            icon: const Icon(Icons.fact_check_outlined, size: 18),
            label: const Text('Conferir'),
          ),
        ),
      ],
    );
  }

  Widget _hostChoice(BuildContext context, DockerHostView host) {
    final ready = host.online && host.dockerAvailable && host.composeAvailable;
    final isSource = host.key == widget.sourceHost;
    final reason = !host.online
        ? 'fora do ar'
        : (!host.dockerAvailable
              ? 'Docker indisponível'
              : (!host.composeAvailable ? 'sem docker compose' : 'pronto'));
    return Padding(
      padding: const EdgeInsets.only(bottom: 8),
      child: ChoiceCard(
        title: host.name,
        subtitle: isSource ? 'origem · $reason' : reason,
        icon: host.kind == 'local' ? Icons.dns : Icons.cloud_outlined,
        tone: ready ? SemanticTone.primary : SemanticTone.warning,
        selected: _targetHost == host.key,
        enabled: ready,
        badge: isSource ? 'origem' : (host.kind == 'local' ? 'central' : null),
        badgeTone: isSource ? SemanticTone.info : SemanticTone.success,
        onTap: () => setState(() => _targetHost = host.key),
      ),
    );
  }

  Widget _review(BuildContext context) {
    if (_planning) {
      return const LoadingStateView(
        message: 'Conferindo os dois servidores e reconstruindo o projeto…',
      );
    }
    if (_planError != null) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          ErrorStateView(
            message: _planError!,
            title: 'A conferência não terminou',
            onRetry: _check,
          ),
          Wrap(
            spacing: 8,
            runSpacing: 4,
            children: <Widget>[
              TextButton.icon(
                onPressed: () => setState(() => _step = 0),
                icon: const Icon(Icons.arrow_back, size: 18),
                label: const Text('Voltar'),
              ),
              // Um arquivo editado com erro também para aqui.
              if (_customFiles && _plan != null)
                TextButton.icon(
                  onPressed: () => setState(() {
                    _planError = null;
                    _edited = true;
                  }),
                  icon: const Icon(Icons.edit_outlined, size: 18),
                  label: const Text('Corrigir os arquivos'),
                ),
            ],
          ),
        ],
      );
    }
    final plan = _plan;
    if (plan == null) return const SizedBox.shrink();
    final blocked = plan.blocked;
    final verb = _scheduledAt != null
        ? 'Agendar'
        : (_mode == 'move' ? 'Mover agora' : 'Clonar agora');
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        NestedPanel(
          tone: blocked ? SemanticTone.error : SemanticTone.success,
          child: Text(
            '${plan.sourceHostName} → ${plan.targetHostName} como '
            '${plan.targetProject}: ${dockerTransferSummary(plan.spec)}.'
            '${blocked ? ' Resolva os bloqueios para continuar.' : ''}',
            style: context.textTheme.bodyMedium?.copyWith(
              fontWeight: FontWeight.w600,
            ),
          ),
        ),
        const SizedBox(height: 12),
        ...plan.checks.map((check) => _CheckRow(check: check)),
        const SizedBox(height: 8),
        _FileEditor(
          title: 'Compose do destino',
          subtitle:
              'Reconstruído da Engine da origem. Troque portas, nomes ou '
              'pastas se precisar.',
          controller: _compose,
          onChanged: _onFileEdited,
        ),
        _FileEditor(
          title: '.env do destino',
          subtitle:
              'As variáveis dos serviços. Troque aqui o que precisa ser '
              'diferente no destino (senhas, URLs). Vai cifrado.',
          controller: _env,
          onChanged: _onFileEdited,
        ),
        const SizedBox(height: 8),
        _sectionTitle(context, 'Quando?'),
        Wrap(
          spacing: 8,
          runSpacing: 8,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: <Widget>[
            ChoiceChip(
              avatar: const Icon(Icons.bolt, size: 18),
              label: const Text('Agora'),
              selected: _scheduledAt == null,
              onSelected: (_) => setState(() => _scheduledAt = null),
            ),
            ChoiceChip(
              avatar: const Icon(Icons.schedule, size: 18),
              label: Text(
                _scheduledAt == null
                    ? 'Agendar…'
                    : 'Agendada: ${formatDateTime(_scheduledAt!.toUtc().toIso8601String())}',
              ),
              selected: _scheduledAt != null,
              onSelected: (_) => _pickSchedule(),
            ),
          ],
        ),
        if (_scheduledAt != null) ...<Widget>[
          const SizedBox(height: 6),
          Text(
            'No horário, a conferência roda de novo e a migração começa '
            'sozinha. Se algo bloquear, ela tenta por até 30 minutos e '
            'avisa. A decisão sobre a origem continua sendo sua.',
            style: context.textTheme.bodySmall,
          ),
        ],
        if (_edited) ...<Widget>[
          const SizedBox(height: 8),
          NestedPanel(
            tone: SemanticTone.info,
            child: Row(
              children: <Widget>[
                const Expanded(
                  child: Text(
                    'Você editou os arquivos: confira de novo antes de '
                    'começar.',
                  ),
                ),
                const SizedBox(width: 8),
                FilledButton.tonalIcon(
                  onPressed: _check,
                  icon: const Icon(Icons.refresh, size: 18),
                  label: const Text('Conferir de novo'),
                ),
              ],
            ),
          ),
        ],
        const SizedBox(height: 16),
        Row(
          children: <Widget>[
            TextButton.icon(
              onPressed: _starting ? null : () => setState(() => _step = 0),
              icon: const Icon(Icons.arrow_back, size: 18),
              label: const Text('Voltar'),
            ),
            const Spacer(),
            FilledButton.icon(
              onPressed: blocked || _edited || _starting ? null : _start,
              icon: _starting
                  ? const SizedBox(
                      width: 16,
                      height: 16,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : Icon(
                      _mode == 'move'
                          ? Icons.local_shipping_outlined
                          : Icons.copy_all_outlined,
                      size: 18,
                    ),
              label: Text(verb),
            ),
          ],
        ),
      ],
    );
  }

  Widget _progress(BuildContext context) {
    final id = _startedId;
    final transfer = id == null
        ? null
        : ref.watch(dockerTransfersProvider.select((s) => s.items[id]));
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (transfer != null)
          DockerTransferCard(
            key: ValueKey<int>(transfer.id),
            transfer: transfer,
            canDecide: true,
            consoleOpen: true,
          ),
        const SizedBox(height: 12),
        Text(
          'Pode fechar: a migração continua e o andamento fica em Docker → '
          'Migrações. Você recebe um aviso quando o destino estiver no ar.',
          style: context.textTheme.bodySmall,
        ),
        const SizedBox(height: 12),
        SymmetricalActionBar(
          children: <Widget>[
            FilledButton.tonalIcon(
              onPressed: () {
                // O assistente pode ter saído do detalhe de um container: ele
                // também fecha, ou ficaria por cima da aba Migrações.
                Navigator.of(
                  context,
                ).popUntil((route) => route is! PopupRoute<dynamic>);
                context.go('/docker/transfers?transfer=$id');
              },
              icon: const Icon(Icons.swap_horiz, size: 18),
              label: const Text('Ver em Migrações'),
            ),
            OutlinedButton.icon(
              onPressed: () => Navigator.of(context).pop(),
              icon: const Icon(Icons.close, size: 18),
              label: const Text('Fechar'),
            ),
          ],
        ),
      ],
    );
  }
}

class _StepHeader extends StatelessWidget {
  const _StepHeader({required this.step});

  final int step;

  @override
  Widget build(BuildContext context) {
    const labels = <String>['Destino', 'Conferência', 'Andamento'];
    return Wrap(
      spacing: 8,
      runSpacing: 8,
      children: <Widget>[
        for (var i = 0; i < labels.length; i++)
          SemanticChip(
            label: '${i + 1}  ${labels[i]}',
            tone: i < step
                ? SemanticTone.success
                : (i == step ? SemanticTone.primary : SemanticTone.secondary),
            icon: i < step ? Icons.check : null,
            filled: i == step,
            compact: true,
          ),
      ],
    );
  }
}

class _CheckRow extends StatelessWidget {
  const _CheckRow({required this.check});

  final DockerTransferCheck check;

  @override
  Widget build(BuildContext context) {
    final tone = dockerTransferCheckTone(check.level);
    final colors = context.semanticColors.resolve(tone, context.colorScheme);
    return Padding(
      padding: const EdgeInsets.only(bottom: 8),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Icon(
            dockerTransferCheckIcon(check.level),
            color: colors.foreground,
            size: 20,
          ),
          const SizedBox(width: 10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(
                  check.title,
                  style: context.textTheme.bodyMedium?.copyWith(
                    fontWeight: FontWeight.w700,
                  ),
                ),
                if (check.detail != null && check.detail!.isNotEmpty)
                  Text(check.detail!, style: context.textTheme.bodySmall),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

class _FileEditor extends StatelessWidget {
  const _FileEditor({
    required this.title,
    required this.subtitle,
    required this.controller,
    required this.onChanged,
  });

  final String title;
  final String subtitle;
  final TextEditingController controller;
  final VoidCallback onChanged;

  @override
  Widget build(BuildContext context) {
    return ExpansionTile(
      tilePadding: EdgeInsets.zero,
      title: Text(
        title,
        style: context.textTheme.titleSmall?.copyWith(
          fontWeight: FontWeight.w700,
        ),
      ),
      subtitle: Text(subtitle, style: context.textTheme.bodySmall),
      children: <Widget>[
        TextField(
          controller: controller,
          onChanged: (_) => onChanged(),
          minLines: 6,
          maxLines: 18,
          style: const TextStyle(fontFamily: 'monospace', fontSize: 12.5),
          decoration: const InputDecoration(border: OutlineInputBorder()),
        ),
        const SizedBox(height: 8),
      ],
    );
  }
}
