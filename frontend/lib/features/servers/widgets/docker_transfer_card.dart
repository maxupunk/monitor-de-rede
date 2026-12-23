import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/docker_transfer_models.dart';
import 'package:netmonitor_app/features/servers/providers/docker_transfers_provider.dart';
import 'package:netmonitor_app/features/servers/utils/docker_transfer_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_action_feedback.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Uma migração entre servidores (ADR 026): de onde para onde, as etapas, o
/// console ao vivo e — depois do destino no ar — a decisão sobre a origem.
///
/// Cada estado tem um botão principal; os destrutivos só aparecem no estado
/// certo e pedem confirmação.
class DockerTransferCard extends ConsumerStatefulWidget {
  const DockerTransferCard({
    super.key,
    required this.transfer,
    this.canDecide = false,
    this.consoleOpen = false,
  });

  final DockerTransferView transfer;

  /// O usuário é administrador da área Servidores.
  final bool canDecide;

  /// Abre com o console à vista (o assistente, logo depois de começar).
  final bool consoleOpen;

  @override
  ConsumerState<DockerTransferCard> createState() => _DockerTransferCardState();
}

class _DockerTransferCardState extends ConsumerState<DockerTransferCard> {
  late bool _consoleOpen = widget.consoleOpen;

  @override
  void initState() {
    super.initState();
    if (_consoleOpen) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted) return;
        final consoles = ref.read(dockerTransfersProvider).consoles;
        if (!consoles.containsKey(widget.transfer.id)) {
          ref
              .read(dockerTransfersProvider.notifier)
              .openConsole(widget.transfer.id);
        }
      });
    }
  }

  DockerTransfersNotifier get _notifier =>
      ref.read(dockerTransfersProvider.notifier);

  Future<void> _run(Future<void> Function() action, String done) async {
    final messenger = ScaffoldMessenger.of(context);
    try {
      await action();
      if (!mounted) return;
      setState(() => _consoleOpen = true);
      messenger.showSnackBar(SnackBar(content: Text(done)));
    } catch (err) {
      if (!mounted) return;
      await showDockerActionError(context, describeError(err));
    }
  }

  Future<void> _retire() async {
    final transfer = widget.transfer;
    final choice = await showDialog<_Retention>(
      context: context,
      builder: (_) => _RetireDialog(transfer: transfer),
    );
    if (choice == null || !mounted) return;
    await _run(
      () => _notifier.retireSource(
        transfer.id,
        retainDays: choice.days,
        keepUntilCleared: choice.days == null,
      ),
      'Derrubando a origem…',
    );
  }

  Future<void> _keepBoth() async {
    final transfer = widget.transfer;
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Manter as duas no ar?',
      message: transfer.isMove
          ? 'A origem volta a rodar em ${transfer.sourceHostName}, ao lado do '
                'destino. Cuidado: as duas cópias passam a gravar dados '
                'separadamente.'
          : 'A origem e o destino continuam rodando. A migração é encerrada.',
      confirmLabel: 'Manter as duas',
      tone: SemanticTone.info,
      icon: Icons.copy_all_outlined,
    );
    if (!confirmed || !mounted) return;
    await _run(() => _notifier.keepBoth(transfer.id), 'Encerrando…');
  }

  Future<void> _cancel() async {
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Cancelar o agendamento?',
      message:
          'A migração não começa. Nada foi mexido na origem nem no destino.',
      confirmLabel: 'Cancelar agendamento',
      cancelLabel: 'Manter',
      tone: SemanticTone.warning,
      icon: Icons.event_busy_outlined,
    );
    if (!confirmed || !mounted) return;
    await _run(
      () => _notifier.cancel(widget.transfer.id),
      'Cancelando o agendamento…',
    );
  }

  Future<void> _undo() async {
    final transfer = widget.transfer;
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Desfazer a migração?',
      message:
          'O projeto ${transfer.targetProject} sai de ${transfer.targetHostName} '
          '(containers e os volumes copiados) e a origem volta a rodar em '
          '${transfer.sourceHostName}, com a política de reinício que tinha.',
      confirmLabel: 'Desfazer',
      tone: SemanticTone.warning,
      icon: Icons.undo,
    );
    if (!confirmed || !mounted) return;
    await _run(() => _notifier.undo(transfer.id), 'Desfazendo…');
  }

  Future<void> _remove() async {
    final transfer = widget.transfer;
    final choice = await showDialog<bool>(
      context: context,
      builder: (_) => _RemoveSourceDialog(transfer: transfer),
    );
    if (choice == null || !mounted) return;
    await _run(
      () => _notifier.removeSource(
        transfer.id,
        confirm: transfer.sourceRef,
        removeVolumes: choice,
      ),
      'Removendo a origem…',
    );
  }

  @override
  Widget build(BuildContext context) {
    final transfer = widget.transfer;
    final meta = dockerTransferMeta(transfer);
    final busy = ref.watch(
      dockerTransfersProvider.select((s) => s.busy.contains(transfer.id)),
    );
    final console = ref.watch(
      dockerTransfersProvider.select((s) => s.consoles[transfer.id]),
    );
    final title =
        '${dockerTransferModeLabel(transfer.mode)} '
        '${dockerTransferKindLabel(transfer.kind)} ${transfer.sourceRef}';

    return SectionCard(
      title: title,
      subtitle: dockerTransferRoute(transfer),
      icon: meta.icon,
      iconTone: meta.tone,
      stackTrailingOnCompact: true,
      trailing: SemanticChip(
        label: meta.label,
        tone: meta.tone,
        icon: meta.icon,
        compact: true,
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Text(
            '${dockerTransferSummary(transfer.spec)} · '
            '${transfer.startedAt == null ? 'pedida' : 'iniciada'} '
            '${formatRelativeTime(transfer.startedAt ?? transfer.createdAt)}'
            '${transfer.createdBy == null ? '' : ' por ${transfer.createdBy}'}',
            style: context.textTheme.bodySmall?.copyWith(
              color: context.colorScheme.onSurface,
            ),
          ),
          const SizedBox(height: 12),
          if (transfer.status == 'running' || transfer.status == 'failed') ...[
            DockerTransferSteps(transfer: transfer),
            const SizedBox(height: 12),
          ],
          if (transfer.status == 'scheduled') ...[
            NestedPanel(
              tone: SemanticTone.info,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  Text(
                    dockerTransferScheduleLabel(transfer),
                    style: context.textTheme.bodyMedium?.copyWith(
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  const SizedBox(height: 4),
                  const Text(
                    'No horário, a conferência roda de novo. Se algo bloquear, '
                    'ela tenta por até 30 minutos e avisa se não conseguir.',
                  ),
                ],
              ),
            ),
            const SizedBox(height: 12),
          ],
          if (transfer.error != null && transfer.error!.isNotEmpty) ...[
            NestedPanel(
              // Agendada: o motivo da espera, não uma falha.
              tone: transfer.status == 'scheduled'
                  ? SemanticTone.warning
                  : SemanticTone.error,
              child: Text(transfer.error!),
            ),
            const SizedBox(height: 12),
          ],
          ..._decision(context, transfer, busy),
          if (widget.canDecide &&
              const <String>{
                'awaiting_decision',
                'source_retired',
                'completed',
              }.contains(transfer.status))
            _FollowersPanel(transferId: transfer.id),
          Align(
            alignment: Alignment.centerLeft,
            child: TextButton.icon(
              onPressed: () {
                setState(() => _consoleOpen = !_consoleOpen);
                if (_consoleOpen && console == null) {
                  _notifier.openConsole(transfer.id);
                }
              },
              icon: Icon(
                _consoleOpen ? Icons.expand_less : Icons.terminal,
                size: 18,
              ),
              label: Text(_consoleOpen ? 'Ocultar console' : 'Ver console'),
            ),
          ),
          if (_consoleOpen)
            CodeViewer(
              code: (console ?? const <String>[]).join('\n'),
              maxHeight: 280,
              followTail: busy || transfer.status == 'running',
            ),
        ],
      ),
    );
  }

  List<Widget> _decision(
    BuildContext context,
    DockerTransferView transfer,
    bool busy,
  ) {
    if (!widget.canDecide) return const <Widget>[];
    if (busy) {
      return const <Widget>[
        NestedPanel(
          tone: SemanticTone.info,
          child: Row(
            children: <Widget>[
              SizedBox.square(
                dimension: 18,
                child: CircularProgressIndicator(strokeWidth: 2),
              ),
              SizedBox(width: 10),
              Expanded(
                child: Text(
                  'Executando a sua decisão nos servidores… Acompanhe no '
                  'console.',
                ),
              ),
            ],
          ),
        ),
        SizedBox(height: 8),
      ];
    }
    switch (transfer.status) {
      case 'awaiting_decision':
        return <Widget>[
          NestedPanel(
            tone: SemanticTone.warning,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Text(
                  '${transfer.targetProject} está no ar em '
                  '${transfer.targetHostName}. Confira o destino e decida o '
                  'que fazer com a origem.',
                  style: context.textTheme.bodyMedium?.copyWith(
                    fontWeight: FontWeight.w600,
                  ),
                ),
                const SizedBox(height: 4),
                Text(
                  transfer.isMove
                      ? 'A origem está parada e intacta: nada foi apagado.'
                      : 'A origem continua no ar.',
                ),
                const SizedBox(height: 4),
                Text(
                  'Lembre de apontar o DNS ou o proxy para o novo servidor.',
                  style: context.textTheme.bodySmall,
                ),
              ],
            ),
          ),
          const SizedBox(height: 12),
          SymmetricalActionBar(
            primaryFullWidthWhenOdd: true,
            children: <Widget>[
              _ToneButton(
                tone: SemanticTone.warning,
                icon: Icons.power_settings_new,
                label: 'Derrubar a origem',
                onPressed: _retire,
              ),
              OutlinedButton.icon(
                onPressed: _keepBoth,
                icon: const Icon(Icons.copy_all_outlined, size: 18),
                label: const Text('Manter as duas'),
              ),
              OutlinedButton.icon(
                onPressed: _undo,
                icon: const Icon(Icons.undo, size: 18),
                label: const Text('Desfazer'),
              ),
            ],
          ),
          const SizedBox(height: 8),
        ];
      case 'source_retired':
        final expired = dockerTransferRetentionExpired(transfer);
        return <Widget>[
          NestedPanel(
            tone: expired ? SemanticTone.warning : SemanticTone.caution,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Text(
                  'A origem em ${transfer.sourceHostName} está parada e não '
                  'religa sozinha. Containers e volumes continuam lá.',
                  style: context.textTheme.bodyMedium?.copyWith(
                    fontWeight: FontWeight.w600,
                  ),
                ),
                const SizedBox(height: 4),
                Text(
                  expired
                      ? 'O prazo venceu: remova a origem de vez ou religue-a.'
                      : dockerTransferRetention(transfer),
                ),
              ],
            ),
          ),
          const SizedBox(height: 12),
          SymmetricalActionBar(
            children: <Widget>[
              _ToneButton(
                tone: SemanticTone.error,
                icon: Icons.delete_forever_outlined,
                label: 'Remover a origem de vez',
                onPressed: _remove,
              ),
              OutlinedButton.icon(
                onPressed: _undo,
                icon: const Icon(Icons.undo, size: 18),
                label: const Text('Desfazer (religar a origem)'),
              ),
            ],
          ),
          const SizedBox(height: 8),
        ];
      case 'scheduled':
        return <Widget>[
          Align(
            alignment: Alignment.centerLeft,
            child: OutlinedButton.icon(
              onPressed: _cancel,
              icon: const Icon(Icons.event_busy_outlined, size: 18),
              label: const Text('Cancelar agendamento'),
            ),
          ),
          const SizedBox(height: 8),
        ];
      default:
        return const <Widget>[];
    }
  }
}

/// O que ainda aponta para a origem (monitores de container, alvo do deploy
/// contínuo), com o botão que os leva ao destino. Some quando não há nada.
class _FollowersPanel extends ConsumerStatefulWidget {
  const _FollowersPanel({required this.transferId});

  final int transferId;

  @override
  ConsumerState<_FollowersPanel> createState() => _FollowersPanelState();
}

class _FollowersPanelState extends ConsumerState<_FollowersPanel> {
  DockerTransferFollowers? _followers;
  bool _moving = false;

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    try {
      final followers = await ref
          .read(dockerTransfersProvider.notifier)
          .followers(widget.transferId);
      if (!mounted) return;
      setState(() => _followers = followers);
    } catch (_) {
      // Sem a consulta, o painel só não aparece: a migração segue igual.
    }
  }

  Future<void> _repoint() async {
    final messenger = ScaffoldMessenger.of(context);
    setState(() => _moving = true);
    try {
      await ref
          .read(dockerTransfersProvider.notifier)
          .repoint(widget.transferId);
      if (!mounted) return;
      setState(() {
        _moving = false;
        _followers = const DockerTransferFollowers();
      });
      messenger.showSnackBar(
        const SnackBar(
          content: Text('Monitores e deploy apontados ao destino'),
        ),
      );
    } catch (err) {
      if (!mounted) return;
      setState(() => _moving = false);
      await showDockerActionError(context, describeError(err));
    }
  }

  @override
  Widget build(BuildContext context) {
    final followers = _followers;
    if (followers == null || followers.isEmpty) return const SizedBox.shrink();
    final parts = <String>[
      if (followers.monitors.isNotEmpty)
        countNoun(
          followers.monitors.length,
          'monitor de container',
          'monitores de container',
        ),
      ...followers.deployTargets.map(
        (target) => 'o deploy contínuo ${target.application} (${target.name})',
      ),
    ];
    return Padding(
      padding: const EdgeInsets.only(bottom: 8),
      child: NestedPanel(
        tone: SemanticTone.info,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Text(
              'Ainda apontam para a origem: ${parts.join(' e ')}.',
              style: context.textTheme.bodyMedium?.copyWith(
                fontWeight: FontWeight.w600,
              ),
            ),
            for (final monitor in followers.monitors)
              Text(
                '${monitor.name}: ${monitor.container} → '
                '${monitor.targetContainer}',
                style: context.textTheme.bodySmall,
              ),
            const SizedBox(height: 8),
            Align(
              alignment: Alignment.centerLeft,
              child: _ToneButton(
                tone: SemanticTone.info,
                icon: Icons.alt_route,
                label: 'Apontar para o destino',
                onPressed: _moving ? null : _repoint,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// Botão cheio na cor semântica: ação principal do estado.
class _ToneButton extends StatelessWidget {
  const _ToneButton({
    required this.tone,
    required this.icon,
    required this.label,
    required this.onPressed,
  });

  final SemanticTone tone;
  final IconData icon;
  final String label;
  final VoidCallback? onPressed;

  @override
  Widget build(BuildContext context) {
    final colors = context.semanticColors.resolve(tone, context.colorScheme);
    return FilledButton.icon(
      style: FilledButton.styleFrom(
        backgroundColor: colors.foreground,
        foregroundColor: colors.onForeground,
      ),
      onPressed: onPressed,
      icon: Icon(icon, size: 18),
      label: Text(label),
    );
  }
}

/// As etapas, com a atual em destaque e a que falhou em vermelho.
class DockerTransferSteps extends StatelessWidget {
  const DockerTransferSteps({super.key, required this.transfer});

  final DockerTransferView transfer;

  @override
  Widget build(BuildContext context) {
    final steps = dockerTransferSteps(
      transfer.mode,
      copyMethod: transfer.copyMethod,
    );
    final current = dockerTransferStepIndex(transfer);
    final failed =
        transfer.status == 'failed' || isReturningTransferSource(transfer);
    return Wrap(
      spacing: 8,
      runSpacing: 8,
      children: <Widget>[
        for (var i = 0; i < steps.length; i++)
          SemanticChip(
            label: steps[i].label,
            compact: true,
            filled: i == current,
            icon: i < current
                ? Icons.check
                : (i == current
                      ? (failed ? Icons.close : Icons.autorenew)
                      : steps[i].icon),
            tone: i < current
                ? SemanticTone.success
                : (i == current
                      ? (failed ? SemanticTone.error : SemanticTone.info)
                      : SemanticTone.primary),
          ),
      ],
    );
  }
}

/// Por quanto tempo guardar a origem.
class _Retention {
  const _Retention(this.days);

  /// `null`: até o operador remover.
  final int? days;
}

class _RetireDialog extends StatefulWidget {
  const _RetireDialog({required this.transfer});

  final DockerTransferView transfer;

  @override
  State<_RetireDialog> createState() => _RetireDialogState();
}

class _RetireDialogState extends State<_RetireDialog> {
  late bool _untilCleared =
      widget.transfer.retainDays == null && widget.transfer.retainUntil == null;

  @override
  Widget build(BuildContext context) {
    final transfer = widget.transfer;
    final days = transfer.retainDays ?? 7;
    return AlertDialog(
      shape: RoundedRectangleBorder(borderRadius: AppTheme.borderRadius),
      title: const Text('Derrubar a origem'),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 440),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Text(
              '${transfer.sourceRef} para em ${transfer.sourceHostName} e não '
              'religa sozinha nem num reboot. Os containers e os volumes '
              'ficam guardados: dá para desfazer até você remover de vez.',
            ),
            const SizedBox(height: 16),
            ChoiceCard(
              title: 'Guardar por ${countNoun(days, 'dia')}',
              subtitle:
                  'Depois do prazo você recebe um aviso. Nada é '
                  'apagado sozinho.',
              icon: Icons.event_outlined,
              selected: !_untilCleared,
              onTap: () => setState(() => _untilCleared = false),
            ),
            const SizedBox(height: 8),
            ChoiceCard(
              title: 'Guardar até eu remover',
              subtitle: 'Sem prazo nem aviso.',
              icon: Icons.all_inclusive,
              selected: _untilCleared,
              onTap: () => setState(() => _untilCleared = true),
            ),
          ],
        ),
      ),
      actions: <Widget>[
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancelar'),
        ),
        _ToneButton(
          tone: SemanticTone.warning,
          icon: Icons.power_settings_new,
          label: 'Derrubar a origem',
          onPressed: () => Navigator.of(
            context,
          ).pop(_Retention(_untilCleared ? null : days)),
        ),
      ],
    );
  }
}

/// Remover de vez: o nome digitado confirma; os volumes, só se marcados.
class _RemoveSourceDialog extends StatefulWidget {
  const _RemoveSourceDialog({required this.transfer});

  final DockerTransferView transfer;

  @override
  State<_RemoveSourceDialog> createState() => _RemoveSourceDialogState();
}

class _RemoveSourceDialogState extends State<_RemoveSourceDialog> {
  final TextEditingController _name = TextEditingController();
  bool _removeVolumes = false;

  @override
  void dispose() {
    _name.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final transfer = widget.transfer;
    final matches = _name.text.trim() == transfer.sourceRef;
    final volumes = transfer.spec.volumes
        .where((volume) => volume.copied ?? false)
        .toList(growable: false);
    final kept = transfer.spec.volumes
        .where((volume) => !(volume.copied ?? false))
        .map((volume) => volume.source)
        .join(', ');
    return AlertDialog(
      shape: RoundedRectangleBorder(borderRadius: AppTheme.borderRadius),
      icon: Icon(
        Icons.delete_forever_outlined,
        color: context.colorScheme.error,
      ),
      title: const Text('Remover a origem de vez'),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 440),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Text(
              'Os containers de ${transfer.sourceRef} saem de '
              '${transfer.sourceHostName}. Depois disso, não há como '
              'desfazer a migração.',
            ),
            if (volumes.isNotEmpty) ...<Widget>[
              const SizedBox(height: 12),
              CheckboxListTile(
                contentPadding: EdgeInsets.zero,
                value: _removeVolumes,
                onChanged: (value) =>
                    setState(() => _removeVolumes = value ?? false),
                title: Text(
                  'Remover também ${countNoun(volumes.length, 'volume')}',
                ),
                subtitle: Text(
                  'Só os que foram copiados para o destino: '
                  '${volumes.map((volume) => volume.source).join(', ')}',
                ),
              ),
            ],
            if (kept.isNotEmpty) ...<Widget>[
              const SizedBox(height: 12),
              Text(
                'Ficam na origem, porque não há registro de cópia para o '
                'destino: $kept. Se não precisar deles, apague em Volumes.',
              ),
            ],
            const SizedBox(height: 12),
            TextField(
              controller: _name,
              autofocus: true,
              onChanged: (_) => setState(() {}),
              decoration: InputDecoration(
                labelText: 'Digite ${transfer.sourceRef} para confirmar',
                border: const OutlineInputBorder(),
              ),
            ),
          ],
        ),
      ),
      actions: <Widget>[
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancelar'),
        ),
        _ToneButton(
          tone: SemanticTone.error,
          icon: Icons.delete_forever_outlined,
          label: 'Remover de vez',
          onPressed: matches
              ? () => Navigator.of(context).pop(_removeVolumes)
              : null,
        ),
      ],
    );
  }
}
