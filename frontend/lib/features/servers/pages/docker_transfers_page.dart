import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/docker_transfer_models.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/features/servers/providers/docker_transfers_provider.dart';
import 'package:netmonitor_app/features/servers/utils/docker_presentation.dart';
import 'package:netmonitor_app/features/servers/utils/docker_transfer_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_action_feedback.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_transfer_card.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_transfer_wizard.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Aba "Migrações" (`/docker/transfers`, ADR 026): as que pedem atenção no
/// topo (em andamento, esperando a decisão, origem guardada) e o histórico
/// embaixo. O andamento chega pelo SSE; a página só carrega o histórico.
class DockerTransfersPage extends ConsumerStatefulWidget {
  const DockerTransfersPage({super.key, this.focusId});

  /// A migração que o link (aviso, Web Push) quer mostrar.
  final int? focusId;

  @override
  ConsumerState<DockerTransfersPage> createState() =>
      _DockerTransfersPageState();
}

class _DockerTransfersPageState extends ConsumerState<DockerTransfersPage> {
  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      ref.read(dockerTransfersProvider.notifier).fetch();
    });
  }

  Future<void> _newTransfer() async {
    final docker = ref.read(dockerProvider);
    final host = docker.selectedHost;
    if (host == null) return;
    if (!host.online) {
      await showDockerActionError(
        context,
        'O servidor ${host.name} está desconectado. Espere ele voltar ou '
        'escolha outra origem em "Host Docker".',
      );
      return;
    }
    final projects = composeProjectsOf(docker.current.containers);
    final source = await showDialog<_SourceChoice>(
      context: context,
      builder: (_) => _SourcePickerDialog(
        hostName: host.name,
        projects: projects
            .where((project) => !project.protected)
            .map((project) => project.name)
            .toList(growable: false),
        containers: docker.current.containers
            .where((container) => !container.isProtected)
            .map(containerDisplayName)
            .toList(growable: false),
      ),
    );
    if (source == null || !mounted) return;
    await showDockerTransferWizard(
      context,
      kind: source.kind,
      sourceHost: host.key,
      sourceRef: source.name,
      sourceHostName: host.name,
    );
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(dockerTransfersProvider);
    final auth = ref.watch(authProvider);
    final canDecide = auth.roleIn(ProductArea.servers) == UserRole.admin;
    final active = state.active;
    final past = state.past;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Row(
          children: <Widget>[
            Expanded(
              child: Text(
                'Migrações entre servidores',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: context.textTheme.titleMedium?.copyWith(
                  fontWeight: FontWeight.w800,
                ),
              ),
            ),
            if (canDecide)
              FilledButton.icon(
                onPressed: _newTransfer,
                icon: const Icon(Icons.move_up, size: 18),
                label: const Text('Nova migração'),
              ),
          ],
        ),
        const SizedBox(height: 6),
        Text(
          'Leve um container ou um projeto inteiro para outro servidor. A '
          'origem só é derrubada quando você decidir, e fica guardada até '
          'você remover.',
          style: context.textTheme.bodySmall?.copyWith(
            color: context.colorScheme.onSurface,
          ),
        ),
        const SizedBox(height: 14),
        if (state.error != null && !state.loaded)
          ErrorStateView(
            message: state.error!,
            onRetry: () => ref.read(dockerTransfersProvider.notifier).fetch(),
          )
        else if (!state.loaded && state.loading)
          const LoadingStateView(message: 'Carregando as migrações…')
        else ...<Widget>[
          if (state.error != null) ...<Widget>[
            NestedPanel(
              tone: SemanticTone.warning,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  Text('A lista pode estar desatualizada: ${state.error!}'),
                  Align(
                    alignment: Alignment.centerLeft,
                    child: TextButton.icon(
                      onPressed: () =>
                          ref.read(dockerTransfersProvider.notifier).fetch(),
                      icon: const Icon(Icons.refresh, size: 18),
                      label: const Text('Tentar novamente'),
                    ),
                  ),
                ],
              ),
            ),
            const SizedBox(height: 12),
          ],
          if (active.isEmpty && past.isEmpty)
            EmptyStateView(
              title: 'Nenhuma migração ainda',
              description:
                  'Em Projetos, use "Mover para outro servidor"; no detalhe de '
                  'um container, "Copiar para outro servidor".',
              icon: Icons.move_up,
              action: canDecide
                  ? FilledButton.icon(
                      onPressed: _newTransfer,
                      icon: const Icon(Icons.move_up, size: 18),
                      label: const Text('Nova migração'),
                    )
                  : null,
            ),
          for (final transfer in active) ...<Widget>[
            DockerTransferCard(
              key: ValueKey<int>(transfer.id),
              transfer: transfer,
              canDecide: canDecide,
              consoleOpen: transfer.id == widget.focusId,
            ),
            const SizedBox(height: 12),
          ],
          if (past.isNotEmpty)
            SectionCard(
              title: 'Histórico',
              icon: Icons.history,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  for (final transfer in past)
                    _HistoryRow(
                      transfer: transfer,
                      canDecide: canDecide,
                      focused: transfer.id == widget.focusId,
                    ),
                  if (state.hasMore)
                    Align(
                      alignment: Alignment.center,
                      child: TextButton.icon(
                        onPressed: state.loading
                            ? null
                            : () => ref
                                  .read(dockerTransfersProvider.notifier)
                                  .fetch(more: true),
                        icon: const Icon(Icons.expand_more),
                        label: const Text('Carregar mais'),
                      ),
                    ),
                ],
              ),
            ),
        ],
      ],
    );
  }
}

class _HistoryRow extends StatelessWidget {
  const _HistoryRow({
    required this.transfer,
    required this.canDecide,
    required this.focused,
  });

  final DockerTransferView transfer;

  /// Concluída, ainda dá para apontar monitores e deploy ao destino.
  final bool canDecide;
  final bool focused;

  @override
  Widget build(BuildContext context) {
    final meta = dockerTransferMeta(transfer);
    return ExpansionTile(
      initiallyExpanded: focused,
      tilePadding: EdgeInsets.zero,
      leading: Icon(
        meta.icon,
        color: context.semanticColors
            .resolve(meta.tone, context.colorScheme)
            .foreground,
      ),
      title: Text(
        dockerTransferRoute(transfer),
        maxLines: 2,
        overflow: TextOverflow.ellipsis,
        style: context.textTheme.bodyMedium?.copyWith(
          fontWeight: FontWeight.w700,
        ),
      ),
      subtitle: Text(
        '${dockerTransferModeLabel(transfer.mode)} · '
        '${formatDateTime(transfer.createdAt)}',
        style: context.textTheme.bodySmall,
      ),
      trailing: SemanticChip(label: meta.label, tone: meta.tone, compact: true),
      children: <Widget>[
        DockerTransferCard(
          transfer: transfer,
          canDecide: canDecide,
          consoleOpen: focused,
        ),
        const SizedBox(height: 8),
      ],
    );
  }
}

/// O que mover, escolhido na aba Migrações.
class _SourceChoice {
  const _SourceChoice(this.kind, this.name);

  final String kind;
  final String name;
}

class _SourcePickerDialog extends StatefulWidget {
  const _SourcePickerDialog({
    required this.hostName,
    required this.projects,
    required this.containers,
  });

  final String hostName;
  final List<String> projects;
  final List<String> containers;

  @override
  State<_SourcePickerDialog> createState() => _SourcePickerDialogState();
}

class _SourcePickerDialogState extends State<_SourcePickerDialog> {
  late String _kind = widget.projects.isNotEmpty ? 'project' : 'container';
  String? _name;

  @override
  Widget build(BuildContext context) {
    final options = _kind == 'project' ? widget.projects : widget.containers;
    final selected = options.contains(_name) ? _name : null;
    return AlertDialog(
      shape: RoundedRectangleBorder(borderRadius: AppTheme.borderRadius),
      title: const Text('O que mover?'),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 440),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Text('Origem: ${widget.hostName} (o host selecionado acima).'),
            const SizedBox(height: 12),
            SegmentedButton<String>(
              segments: const <ButtonSegment<String>>[
                ButtonSegment<String>(
                  value: 'project',
                  label: Text('Projeto'),
                  icon: Icon(Icons.layers_outlined),
                ),
                ButtonSegment<String>(
                  value: 'container',
                  label: Text('Container'),
                  icon: Icon(Icons.view_in_ar_outlined),
                ),
              ],
              selected: <String>{_kind},
              onSelectionChanged: (value) => setState(() {
                _kind = value.first;
                _name = null;
              }),
            ),
            const SizedBox(height: 12),
            if (options.isEmpty)
              NestedPanel(
                tone: SemanticTone.info,
                child: Text(
                  _kind == 'project'
                      ? 'Nenhum projeto Compose neste host.'
                      : 'Nenhum container neste host.',
                ),
              )
            else
              AppDropdownFormField<String>(
                key: ValueKey<String>('$_kind-${selected ?? ''}'),
                initialValue: selected,
                decoration: InputDecoration(
                  labelText: _kind == 'project' ? 'Projeto' : 'Container',
                  border: const OutlineInputBorder(),
                ),
                items: options
                    .map(
                      (name) => DropdownMenuItem<String>(
                        value: name,
                        child: Text(name),
                      ),
                    )
                    .toList(growable: false),
                onChanged: (value) => setState(() => _name = value),
              ),
          ],
        ),
      ),
      actions: <Widget>[
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancelar'),
        ),
        FilledButton(
          onPressed: selected == null
              ? null
              : () => Navigator.of(context).pop(_SourceChoice(_kind, selected)),
          child: const Text('Continuar'),
        ),
      ],
    );
  }
}
