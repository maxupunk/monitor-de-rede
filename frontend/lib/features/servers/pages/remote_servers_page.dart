import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/areas/area_contribution.dart';
import 'package:netmonitor_app/areas/composition_registries.dart';
import 'package:netmonitor_app/core/areas/areas_provider.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/agent_models.dart';
import 'package:netmonitor_app/features/servers/providers/agents_provider.dart';
import 'package:netmonitor_app/features/servers/providers/image_updates_provider.dart';
import 'package:netmonitor_app/features/servers/utils/server_utils.dart';
import 'package:netmonitor_app/features/servers/widgets/agent_enrollment_dialog.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Tela de Servidores Remotos / Agentes (`/remote-servers`, area `core` por ADR 017/019).
class RemoteServersPage extends ConsumerStatefulWidget {
  const RemoteServersPage({super.key});

  @override
  ConsumerState<RemoteServersPage> createState() => _RemoteServersPageState();
}

class _RemoteServersPageState extends ConsumerState<RemoteServersPage> {
  final TextEditingController _searchController = TextEditingController();
  String _search = '';
  VoidCallback? _unsub;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(
      () => ref.read(agentsProvider.notifier).fetchAgents(),
    );
    _unsub = ref.read(sseServiceProvider.notifier).onEvent(
      <String>['stream:connected', 'stream:resync', 'probe:deleted'],
      (_, event) {
        if (!mounted) return;
        final notifier = ref.read(agentsProvider.notifier);
        if (event.type == 'probe:deleted') {
          notifier.fetchAgents();
        } else {
          notifier.resyncAfterReconnect();
        }
      },
    );
  }

  @override
  void dispose() {
    _unsub?.call();
    _searchController.dispose();
    super.dispose();
  }

  Future<void> _openCreateWizard() async {
    final visibleAreas = ref.read(visibleAreasProvider);
    final paths = ServerConnectSlot.resolve(visibleAreas);
    if (paths.isEmpty) return;

    final result =
        await showAdaptiveFormSheet<
          ({String name, ServerConnectPathContribution path})
        >(
          context: context,
          title: 'Conectar servidor remoto',
          subtitle:
              'O agente só disca para fora — nenhuma porta é aberta no servidor.',
          maxWidth: 620,
          builder: (_) => _CreateRemoteServerWizardForm(paths: paths),
        );

    if (!mounted || result == null) return;

    // Caminho com diálogo próprio (ex.: VpnServerConnect da área VPN).
    if (result.path.dialogBuilder != null) {
      await showDialog<void>(
        context: context,
        builder: (dlgCtx) => result.path.dialogBuilder!(
          dlgCtx,
          serverName: result.name,
          agentId: null,
          onDone: () => ref.read(agentsProvider.notifier).fetchAgents(),
        ),
      );
      return;
    }

    final created = await ref
        .read(agentsProvider.notifier)
        .createAgent(AgentCreateInput(name: result.name));
    if (!mounted || created == null) return;
    await showAgentEnrollmentDialog(
      context,
      agent: created.agent,
      enrollment: created.enrollment,
      preferredKinds: result.path.addressKinds,
    );
  }

  Future<void> _openMovePath(
    AgentView agent,
    ServerConnectPathContribution path,
  ) async {
    if (path.dialogBuilder == null) return;
    await showDialog<void>(
      context: context,
      builder: (dlgCtx) => path.dialogBuilder!(
        dlgCtx,
        serverName: agent.name,
        agentId: agent.id,
        onDone: () => ref.read(agentsProvider.notifier).fetchAgents(),
      ),
    );
  }

  Future<void> _openEditAgent(AgentView agent) async {
    final saved = await showAdaptiveFormSheet<bool>(
      context: context,
      title: 'Editar ${agent.name}',
      builder: (_) => _EditRemoteServerForm(agent: agent),
    );
    if (saved == true && mounted) {
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(const SnackBar(content: Text('Servidor atualizado.')));
    }
  }

  Future<void> _reissueEnrollment(AgentView agent) async {
    final enrollment = await ref
        .read(agentsProvider.notifier)
        .reissueEnrollment(agent.id);
    if (!mounted || enrollment == null) return;
    await showAgentEnrollmentDialog(
      context,
      agent: agent,
      enrollment: enrollment,
    );
  }

  Future<void> _revokeAgent(AgentView agent) async {
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Revogar acesso de ${agent.name}?',
      message:
          'O token do agente deixa de valer agora e a conexão cai. '
          'Não há como desfazer: para reconectar este servidor, será preciso '
          'cadastrá-lo de novo. Só para reinstalar o agente, use '
          '"Código de instalação".',
      confirmLabel: 'Revogar acesso',
      tone: SemanticTone.warning,
    );
    if (!confirmed || !mounted) return;
    final ok = await ref.read(agentsProvider.notifier).revokeAgent(agent.id);
    if (ok && mounted) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text('Acesso de ${agent.name} revogado.')),
      );
    }
  }

  Future<void> _removeAgent(AgentView agent) async {
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Remover ${agent.name}?',
      message:
          'Apaga o cadastro, os monitores que medem por este servidor (com o histórico deles), '
          'as métricas do host e os runners configurados nele. Bancos que passam pela '
          'ponte dele voltam a ser acessados direto pela central, e os ambientes de deploy ficam sem '
          'servidor. O que está rodando no servidor não para.',
      confirmLabel: 'Remover servidor',
      tone: SemanticTone.error,
    );
    if (!confirmed || !mounted) return;
    final ok = await ref.read(agentsProvider.notifier).removeAgent(agent.id);
    if (ok && mounted) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text('Servidor ${agent.name} removido.')),
      );
    }
  }

  Future<void> _updateSingleAgent(AgentView agent) async {
    try {
      await ref.read(agentsProvider.notifier).updateAgentBinary(agent.id);
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text('Atualização de ${agent.name} iniciada.')),
      );
    } catch (err) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            describeError(
              err,
              fallback: 'Erro ao iniciar a atualização de ${agent.name}',
            ),
          ),
        ),
      );
    }
  }

  Future<void> _confirmAndUpdateAll(int outdatedCount) async {
    if (outdatedCount <= 0) return;
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Atualizar $outdatedCount agente(s)?',
      message:
          'A atualização ocorre um servidor por vez (remotos primeiro, agente local por último). '
          'O próximo só inicia quando o anterior voltar 100% na versão nova, '
          'e o lote para automaticamente na primeira falha.',
      confirmLabel: 'Atualizar todos',
      tone: SemanticTone.warning,
      icon: Icons.system_update_alt,
    );
    if (!confirmed || !mounted) return;
    try {
      await ref.read(agentsProvider.notifier).updateAllAgents();
    } catch (err) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            describeError(err, fallback: 'Erro ao iniciar atualização em lote'),
          ),
        ),
      );
    }
  }

  Future<void> _cancelUpdateBatch() async {
    try {
      await ref.read(agentsProvider.notifier).cancelAgentUpdates();
    } catch (err) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            describeError(err, fallback: 'Erro ao cancelar a atualização'),
          ),
        ),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final agentsState = ref.watch(agentsProvider);
    final isAdmin = ref.watch(authProvider).isAdmin;
    final visibleAreas = ref.watch(visibleAreasProvider);
    final connectPaths = ServerConnectSlot.resolve(visibleAreas);
    final movePaths = connectPaths
        .where((p) => p.moveExistingLabel != null && p.dialogBuilder != null)
        .toList(growable: false);

    final term = _search.trim().toLowerCase();
    final filtered = agentsState.agents
        .where((a) {
          if (term.isEmpty) return true;
          final hay =
              '${a.name} ${a.host.hostname ?? ''} ${a.host.os ?? ''} ${a.deviceIp ?? ''}'
                  .toLowerCase();
          return hay.contains(term);
        })
        .toList(growable: false);

    final connectedCount = agentsState.agents.where((a) => a.connected).length;
    final pendingCount = agentsState.agents
        .where((a) => a.status == 'pending')
        .length;
    final outdatedCount = agentsState.agents
        .where((a) => a.connected && a.updateAvailable)
        .length;
    final updateBatch = agentsState.updateBatch;
    final batchRunning = updateBatch?.running ?? false;
    final isCompact = MediaQuery.sizeOf(context).width < 680;

    return RefreshIndicator(
      onRefresh: () => ref.read(agentsProvider.notifier).fetchAgents(),
      child: ListView(
        padding: isCompact
            ? const EdgeInsets.only(bottom: 16)
            : const EdgeInsets.all(16),
        children: <Widget>[
          if (isCompact) ...<Widget>[
            Row(
              children: <Widget>[
                Expanded(
                  child: Text(
                    'Servidores remotos',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: context.textTheme.titleLarge?.copyWith(
                      fontWeight: FontWeight.w800,
                    ),
                  ),
                ),
                if (isAdmin) ...<Widget>[
                  const SizedBox(width: 8),
                  FilledButton.icon(
                    onPressed: _openCreateWizard,
                    icon: const Icon(Icons.add, size: 18),
                    label: const Text('Conectar'),
                  ),
                ],
                IconButton(
                  tooltip: 'Atualizar',
                  onPressed: agentsState.loading
                      ? null
                      : () => ref.read(agentsProvider.notifier).fetchAgents(),
                  icon: const Icon(Icons.refresh, size: 20),
                ),
              ],
            ),
            const SizedBox(height: 10),
            UnifiedFilterBar(
              searchController: _searchController,
              searchHint: 'Buscar por nome, hostname, OS ou IP...',
              onSearchChanged: (v) => setState(() => _search = v),
            ),
            const SizedBox(height: 10),
            Wrap(
              spacing: 8,
              runSpacing: 6,
              children: <Widget>[
                SemanticChip(
                  label: '${formatInteger(agentsState.agents.length)} total',
                  tone: SemanticTone.primary,
                  icon: Icons.dns_outlined,
                  compact: true,
                ),
                SemanticChip(
                  label: '${formatInteger(connectedCount)} conectados',
                  tone: SemanticTone.success,
                  icon: Icons.cloud_done_outlined,
                  compact: true,
                ),
                SemanticChip(
                  label: '${formatInteger(pendingCount)} pendentes',
                  tone: pendingCount > 0
                      ? SemanticTone.info
                      : SemanticTone.secondary,
                  icon: Icons.hourglass_top,
                  compact: true,
                ),
              ],
            ),
            if (isAdmin && outdatedCount > 0) ...<Widget>[
              const SizedBox(height: 10),
              Align(
                alignment: Alignment.centerLeft,
                child: FilledButton.tonalIcon(
                  onPressed: batchRunning
                      ? null
                      : () => _confirmAndUpdateAll(outdatedCount),
                  icon: const Icon(Icons.system_update_alt, size: 18),
                  label: Text('Atualizar todos ($outdatedCount)'),
                ),
              ),
            ],
            const SizedBox(height: 14),
          ] else ...<Widget>[
            SearchFilterHeader(
              title: 'Servidores remotos',
              subtitle:
                  'Agentes conectados à central para Docker, métricas, bancos e deploys.',
              searchController: _searchController,
              searchHint: 'Buscar por nome, hostname, OS ou IP...',
              onSearchChanged: (v) => setState(() => _search = v),
              actions: <Widget>[
                OutlinedButton.icon(
                  onPressed: agentsState.loading
                      ? null
                      : () => ref.read(agentsProvider.notifier).fetchAgents(),
                  icon: const Icon(Icons.refresh, size: 18),
                  label: const Text('Atualizar'),
                ),
                if (isAdmin && outdatedCount > 0)
                  FilledButton.tonalIcon(
                    onPressed: batchRunning
                        ? null
                        : () => _confirmAndUpdateAll(outdatedCount),
                    icon: const Icon(Icons.system_update_alt, size: 18),
                    label: Text('Atualizar todos ($outdatedCount)'),
                  ),
                if (isAdmin)
                  FilledButton.icon(
                    onPressed: _openCreateWizard,
                    icon: const Icon(Icons.add),
                    label: const Text('Conectar servidor'),
                  ),
              ],
            ),
            const SizedBox(height: 16),
            ResponsiveGrid(
              xs: 3,
              sm: 3,
              md: 3,
              lg: 3,
              xl: 3,
              children: <Widget>[
                KpiCard(
                  label: 'Servidores cadastrados',
                  value: formatInteger(agentsState.agents.length),
                  icon: Icons.dns_outlined,
                  tone: SemanticTone.primary,
                ),
                KpiCard(
                  label: 'Conectados agora',
                  value: formatInteger(connectedCount),
                  icon: Icons.cloud_done_outlined,
                  tone: SemanticTone.success,
                ),
                KpiCard(
                  label: 'Aguardando instalação',
                  value: formatInteger(pendingCount),
                  icon: Icons.hourglass_top,
                  tone: pendingCount > 0
                      ? SemanticTone.info
                      : SemanticTone.secondary,
                ),
              ],
            ),
            const SizedBox(height: 16),
          ],

          if (updateBatch != null) ...<Widget>[
            _AgentUpdateBatchPanel(
              batch: updateBatch,
              isAdmin: isAdmin,
              onCancel: _cancelUpdateBatch,
              onDismiss: () =>
                  ref.read(agentsProvider.notifier).clearUpdateBatch(),
            ),
            const SizedBox(height: 12),
          ],

          if (agentsState.error != null) ...<Widget>[
            NestedPanel(
              tone: SemanticTone.error,
              child: Text(agentsState.error!),
            ),
            const SizedBox(height: 12),
          ],

          if (agentsState.loading && !agentsState.loaded)
            const LoadingStateView(message: 'Carregando servidores remotos...')
          else if (filtered.isEmpty)
            EmptyStateView(
              title: agentsState.agents.isEmpty
                  ? 'Nenhum servidor remoto cadastrado'
                  : 'Nenhum servidor encontrado',
              description: agentsState.agents.isEmpty
                  ? 'Conecte servidores Linux, Windows ou hosts Docker para monitorar containers, métricas, bancos e runners.'
                  : 'Ajuste o termo da busca para ver outros servidores.',
              icon: Icons.dns_outlined,
              action: isAdmin && agentsState.agents.isEmpty
                  ? FilledButton.icon(
                      onPressed: _openCreateWizard,
                      icon: const Icon(Icons.add),
                      label: const Text('Conectar primeiro servidor'),
                    )
                  : null,
            )
          else
            ResponsiveGrid(
              xs: 1,
              sm: 1,
              md: 2,
              lg: 2,
              xl: 2,
              children: filtered
                  .map(
                    (agent) => _AgentCard(
                      agent: agent,
                      isAdmin: isAdmin,
                      pendingImageUpdates: ref.watch(
                        imageUpdatesProvider.select(
                          (s) => s.pendingCountFor(agent.hostKey),
                        ),
                      ),
                      batchItem: updateBatch?.itemFor(agent.id),
                      batchRunning: batchRunning,
                      movePaths: movePaths,
                      onEdit: () => _openEditAgent(agent),
                      onReissue: () => _reissueEnrollment(agent),
                      onRevoke: () => _revokeAgent(agent),
                      onRemove: () => _removeAgent(agent),
                      onUpdateBinary: () => _updateSingleAgent(agent),
                      onMove: (path) => _openMovePath(agent, path),
                    ),
                  )
                  .toList(growable: false),
            ),
        ],
      ),
    );
  }
}

class _CreateRemoteServerWizardForm extends StatefulWidget {
  const _CreateRemoteServerWizardForm({required this.paths});

  final List<ServerConnectPathContribution> paths;

  @override
  State<_CreateRemoteServerWizardForm> createState() =>
      _CreateRemoteServerWizardFormState();
}

class _CreateRemoteServerWizardFormState
    extends State<_CreateRemoteServerWizardForm> {
  final TextEditingController _nameController = TextEditingController();
  late ServerConnectPathContribution _selectedPath;

  @override
  void initState() {
    super.initState();
    _selectedPath = widget.paths.firstWhere(
      (p) => p.recommended,
      orElse: () => widget.paths.first,
    );
  }

  @override
  void dispose() {
    _nameController.dispose();
    super.dispose();
  }

  void _continue() {
    final name = _nameController.text.trim();
    if (name.isEmpty) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('Informe o nome do servidor.')),
      );
      return;
    }
    Navigator.of(context).pop((name: name, path: _selectedPath));
  }

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        TextField(
          controller: _nameController,
          autofocus: true,
          decoration: const InputDecoration(
            labelText: 'Nome do servidor',
            hintText: 'Ex.: srv-producao-01',
          ),
          onSubmitted: (_) => _continue(),
        ),
        const SizedBox(height: 16),
        Text(
          'Como este servidor chega à central?',
          style: context.textTheme.titleSmall?.copyWith(
            fontWeight: FontWeight.w700,
          ),
        ),
        const SizedBox(height: 10),
        ...widget.paths.map(
          (path) => Padding(
            padding: const EdgeInsets.only(bottom: 10),
            child: ChoiceCard(
              title: path.title,
              subtitle: path.description,
              icon: path.icon,
              selected: _selectedPath.id == path.id,
              badge: path.recommended ? 'Recomendado' : null,
              badgeTone: SemanticTone.success,
              tone: path.recommended
                  ? SemanticTone.success
                  : SemanticTone.primary,
              onTap: () => setState(() => _selectedPath = path),
            ),
          ),
        ),
        const SizedBox(height: 12),
        Align(
          alignment: Alignment.centerRight,
          child: FilledButton.icon(
            onPressed: _continue,
            icon: const Icon(Icons.arrow_forward),
            label: const Text('Continuar'),
          ),
        ),
      ],
    );
  }
}

class _EditRemoteServerForm extends ConsumerStatefulWidget {
  const _EditRemoteServerForm({required this.agent});

  final AgentView agent;

  @override
  ConsumerState<_EditRemoteServerForm> createState() =>
      _EditRemoteServerFormState();
}

class _EditRemoteServerFormState extends ConsumerState<_EditRemoteServerForm> {
  late final TextEditingController _nameController;
  late bool _enforceTunnelIp;
  bool _submitting = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    _nameController = TextEditingController(text: widget.agent.name);
    _enforceTunnelIp = widget.agent.enforceTunnelIp;
  }

  @override
  void dispose() {
    _nameController.dispose();
    super.dispose();
  }

  Future<void> _save() async {
    if (_submitting) return;
    final name = _nameController.text.trim();
    if (name.isEmpty) {
      setState(() => _error = 'Informe o nome do servidor.');
      return;
    }
    setState(() {
      _submitting = true;
      _error = null;
    });
    final ok = await ref
        .read(agentsProvider.notifier)
        .updateAgent(
          widget.agent.id,
          AgentUpdateInput(
            name: name,
            deviceId: widget.agent.deviceId,
            enforceTunnelIp: _enforceTunnelIp,
          ),
        );
    if (!mounted) return;
    if (ok) {
      Navigator.of(context).pop(true);
      return;
    }
    setState(() {
      _submitting = false;
      _error =
          ref.read(agentsProvider).error ??
          'Não foi possível salvar o servidor.';
    });
  }

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        TextField(
          controller: _nameController,
          decoration: const InputDecoration(labelText: 'Nome do servidor'),
        ),
        if (widget.agent.deviceId != null) ...<Widget>[
          const SizedBox(height: 12),
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            value: _enforceTunnelIp,
            title: const Text('Exigir conexão pelo túnel VPN'),
            subtitle: const Text(
              'Recusa conexões que não venham do IP do túnel associado.',
            ),
            onChanged: (v) => setState(() => _enforceTunnelIp = v),
          ),
        ],
        if (_error case final error?) ...<Widget>[
          const SizedBox(height: 12),
          NestedPanel(tone: SemanticTone.error, child: Text(error)),
        ],
        const SizedBox(height: 16),
        Align(
          alignment: Alignment.centerRight,
          child: FilledButton(
            onPressed: _submitting ? null : _save,
            child: const Text('Salvar alterações'),
          ),
        ),
      ],
    );
  }
}

class _AgentUpdateBatchPanel extends StatelessWidget {
  const _AgentUpdateBatchPanel({
    required this.batch,
    required this.isAdmin,
    required this.onCancel,
    required this.onDismiss,
  });

  final AgentUpdateBatchView batch;
  final bool isAdmin;
  final VoidCallback onCancel;
  final VoidCallback onDismiss;

  @override
  Widget build(BuildContext context) {
    final tone = batch.running
        ? SemanticTone.info
        : (batch.failedCount > 0 ? SemanticTone.error : SemanticTone.success);
    final title = batch.running
        ? (batch.cancelRequested
              ? 'Cancelamento solicitado — aguardando servidor atual…'
              : 'Atualização de agentes em andamento')
        : (batch.failedCount > 0
              ? 'Atualização de agentes interrompida com falha'
              : 'Atualização de agentes concluída');

    return NestedPanel(
      tone: tone,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Row(
            children: <Widget>[
              Icon(
                batch.running
                    ? Icons.sync
                    : (batch.failedCount > 0
                          ? Icons.error_outline
                          : Icons.check_circle_outline),
                size: 20,
              ),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  title,
                  style: context.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              if (isAdmin && batch.running && !batch.cancelRequested)
                OutlinedButton.icon(
                  onPressed: onCancel,
                  icon: const Icon(Icons.stop_circle_outlined, size: 18),
                  label: const Text('Cancelar restantes'),
                )
              else if (!batch.running)
                IconButton(
                  tooltip: 'Fechar',
                  onPressed: onDismiss,
                  icon: const Icon(Icons.close, size: 18),
                ),
            ],
          ),
          if (batch.items.isNotEmpty) ...<Widget>[
            const SizedBox(height: 10),
            for (final item in batch.items) ...<Widget>[
              _AgentUpdateBatchItemRow(item: item),
              if (item != batch.items.last) const SizedBox(height: 8),
            ],
          ],
        ],
      ),
    );
  }
}

class _AgentUpdateBatchItemRow extends StatelessWidget {
  const _AgentUpdateBatchItemRow({required this.item});

  final AgentUpdateItemView item;

  @override
  Widget build(BuildContext context) {
    final visual = agentUpdateItemStatusVisual(item.status);
    final fromLabel = item.fromVersion.trim().isEmpty
        ? '—'
        : formatAgentVersion(item.fromVersion);
    final toLabel = item.toVersion.trim().isEmpty
        ? '—'
        : formatAgentVersion(item.toVersion);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Row(
          children: <Widget>[
            Expanded(
              child: Text(
                '${item.name} · $fromLabel → $toLabel',
                style: context.textTheme.bodyMedium?.copyWith(
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
            const SizedBox(width: 8),
            SemanticChip(
              label: visual.label,
              tone: visual.tone,
              icon: visual.icon,
              compact: true,
            ),
          ],
        ),
        if (item.message != null &&
            item.message!.trim().isNotEmpty) ...<Widget>[
          const SizedBox(height: 2),
          Text(
            item.message!,
            style: context.textTheme.bodySmall?.copyWith(
              color: item.isFailed
                  ? context.colorScheme.error
                  : context.colorScheme.onSurfaceVariant,
            ),
          ),
        ],
      ],
    );
  }
}

class _AgentCard extends StatelessWidget {
  const _AgentCard({
    required this.agent,
    required this.isAdmin,
    this.pendingImageUpdates = 0,
    this.batchItem,
    this.batchRunning = false,
    required this.movePaths,
    required this.onEdit,
    required this.onReissue,
    required this.onRevoke,
    required this.onRemove,
    required this.onUpdateBinary,
    required this.onMove,
  });

  final AgentView agent;
  final bool isAdmin;
  final int pendingImageUpdates;
  final AgentUpdateItemView? batchItem;
  final bool batchRunning;
  final List<ServerConnectPathContribution> movePaths;
  final VoidCallback onEdit;
  final VoidCallback onReissue;
  final VoidCallback onRevoke;
  final VoidCallback onRemove;
  final VoidCallback onUpdateBinary;
  final ValueChanged<ServerConnectPathContribution> onMove;

  @override
  Widget build(BuildContext context) {
    final statusVisual = agentStatusVisual(agent);
    final osVisual = agentOsVisual(agent.host.os);
    final readyForWindowsRunners =
        agent.host.isWindows && agent.host.policy.contains('runner_native');
    final isInBatchProgress = batchItem != null && batchItem!.isActive;
    final showUpdateAvailable =
        agent.connected && agent.updateAvailable && !isInBatchProgress;
    final batchVisual = batchItem != null
        ? agentUpdateItemStatusVisual(batchItem!.status)
        : null;
    final hostSubtitle = <String>[
      if (agent.host.hostname != null && agent.host.hostname!.isNotEmpty)
        agent.host.hostname!,
      if (agent.host.os != null && agent.host.os!.isNotEmpty) agent.host.os!,
      if (agent.host.arch != null && agent.host.arch!.isNotEmpty)
        agent.host.arch!,
    ].join(' · ');

    final showOverflowMenu = isAdmin && !agent.local;
    final useRunnersPrimary =
        readyForWindowsRunners && !agent.host.docker.available;
    final primaryActions = <Widget>[
      if (useRunnersPrimary)
        FilledButton.tonalIcon(
          onPressed: () => context.go('/deploys/runners'),
          icon: const Icon(Icons.directions_run_outlined, size: 18),
          label: const Text('Runners'),
        )
      else
        FilledButton.tonalIcon(
          onPressed: () => context.go(
            '/docker?host=${Uri.encodeQueryComponent(agent.hostKey)}',
          ),
          icon: const Icon(Icons.view_in_ar_outlined, size: 18),
          label: const Text('Docker'),
        ),
      OutlinedButton.icon(
        onPressed: () => context.go(
          '/docker/history?host=${Uri.encodeQueryComponent(agent.hostKey)}',
        ),
        icon: const Icon(Icons.show_chart, size: 18),
        label: const Text('Histórico'),
      ),
      if (isAdmin && showUpdateAvailable)
        FilledButton.icon(
          onPressed: batchRunning ? null : onUpdateBinary,
          icon: const Icon(Icons.system_update_alt, size: 18),
          label: const Text('Atualizar agente'),
        ),
      if (isAdmin &&
          !agent.local &&
          agent.status != 'revoked' &&
          agent.deviceId == null)
        ...movePaths.map(
          (path) => OutlinedButton.icon(
            onPressed: () => onMove(path),
            icon: Icon(path.moveExistingIcon ?? path.icon, size: 18),
            label: Text(path.moveExistingLabel!),
          ),
        ),
    ];

    return SectionCard(
      title: agent.name,
      subtitle: hostSubtitle.isNotEmpty
          ? hostSubtitle
          : 'Ainda não se conectou',
      icon: agent.local ? Icons.hub_outlined : Icons.dns_outlined,
      iconTone: statusVisual.tone,
      trailing: SemanticChip(
        label: statusVisual.label,
        tone: statusVisual.tone,
        icon: statusVisual.icon,
        compact: true,
      ),
      footer: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Expanded(
            child: SymmetricalActionBar(
              spacing: 8,
              runSpacing: 8,
              primaryFullWidthWhenOdd: true,
              children: primaryActions,
            ),
          ),
          if (showOverflowMenu) ...<Widget>[
            const SizedBox(width: 4),
            PopupMenuButton<String>(
              tooltip: 'Mais ações',
              onSelected: (action) {
                switch (action) {
                  case 'edit':
                    onEdit();
                  case 'update':
                    onUpdateBinary();
                  case 'reissue':
                    onReissue();
                  case 'revoke':
                    onRevoke();
                  case 'remove':
                    onRemove();
                }
              },
              itemBuilder: (_) => <PopupMenuEntry<String>>[
                if (showUpdateAvailable)
                  PopupMenuItem<String>(
                    value: 'update',
                    enabled: !batchRunning,
                    child: const ListTile(
                      dense: true,
                      leading: Icon(Icons.system_update_alt),
                      title: Text('Atualizar agente'),
                    ),
                  ),
                const PopupMenuItem<String>(
                  value: 'edit',
                  child: ListTile(
                    dense: true,
                    leading: Icon(Icons.edit_outlined),
                    title: Text('Editar'),
                  ),
                ),
                if (agent.status != 'revoked')
                  const PopupMenuItem<String>(
                    value: 'reissue',
                    child: ListTile(
                      dense: true,
                      leading: Icon(Icons.key_outlined),
                      title: Text('Código de instalação'),
                    ),
                  ),
                if (agent.status != 'revoked')
                  const PopupMenuItem<String>(
                    value: 'revoke',
                    child: ListTile(
                      dense: true,
                      leading: Icon(Icons.block),
                      title: Text('Revogar acesso'),
                    ),
                  ),
                const PopupMenuDivider(),
                const PopupMenuItem<String>(
                  value: 'remove',
                  child: ListTile(
                    dense: true,
                    leading: Icon(Icons.delete_outline),
                    title: Text('Remover servidor'),
                  ),
                ),
              ],
            ),
          ],
        ],
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          if (agentRefusalMessage(agent) case final refusalMessage?) ...[
            NestedPanel(
              tone: SemanticTone.warning,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Text(refusalMessage),
                  if (isAdmin &&
                      !agent.local &&
                      (agent.refusal?.agentOlder ?? false)) ...<Widget>[
                    const SizedBox(height: 10),
                    FilledButton.tonalIcon(
                      onPressed: onReissue,
                      icon: const Icon(Icons.key_outlined, size: 18),
                      label: const Text('Código de instalação'),
                    ),
                  ],
                ],
              ),
            ),
            const SizedBox(height: 10),
          ],
          if (agentOfflineMessage(agent) case final offlineMessage?) ...[
            NestedPanel(
              tone: SemanticTone.warning,
              child: Text(offlineMessage),
            ),
            const SizedBox(height: 10),
          ],
          if (agent.local ||
              osVisual != null ||
              readyForWindowsRunners ||
              pendingImageUpdates > 0 ||
              showUpdateAvailable ||
              batchVisual != null) ...<Widget>[
            Wrap(
              spacing: 8,
              runSpacing: 6,
              children: <Widget>[
                if (osVisual != null)
                  SemanticChip(
                    label: osVisual.label,
                    tone: osVisual.tone,
                    icon: osVisual.icon,
                    compact: true,
                  ),
                if (readyForWindowsRunners)
                  const Tooltip(
                    message:
                        'Permissão runner_native ativa: executa runners nativos do GitHub Actions no Windows sem precisar de Docker.',
                    child: SemanticChip(
                      label: 'Runners Windows (sem Docker)',
                      tone: SemanticTone.success,
                      icon: Icons.directions_run_outlined,
                      compact: true,
                    ),
                  ),
                if (agent.local)
                  const Tooltip(
                    message:
                        'Agente local gerenciado pelo docker-compose.yml (netmonitor-agent — ADR 014).',
                    child: SemanticChip(
                      label: 'Esta central',
                      tone: SemanticTone.info,
                      icon: Icons.shield_outlined,
                      compact: true,
                    ),
                  ),
                if (showUpdateAvailable)
                  const SemanticChip(
                    label: 'Atualização disponível',
                    tone: SemanticTone.warning,
                    icon: Icons.system_update_alt,
                    compact: true,
                  ),
                if (batchVisual != null)
                  if (batchItem!.message != null &&
                      batchItem!.message!.trim().isNotEmpty)
                    Tooltip(
                      message: batchItem!.message!,
                      child: SemanticChip(
                        label: batchVisual.label,
                        tone: batchVisual.tone,
                        icon: batchVisual.icon,
                        compact: true,
                      ),
                    )
                  else
                    SemanticChip(
                      label: batchVisual.label,
                      tone: batchVisual.tone,
                      icon: batchVisual.icon,
                      compact: true,
                    ),
                if (pendingImageUpdates > 0)
                  InkWell(
                    borderRadius: BorderRadius.circular(10),
                    onTap: () => context.go(
                      '/docker/updates?host=${Uri.encodeQueryComponent(agent.hostKey)}',
                    ),
                    child: SemanticChip(
                      label: pendingImageUpdates == 1
                          ? '1 atualização pendente'
                          : '$pendingImageUpdates atualizações pendentes',
                      tone: SemanticTone.warning,
                      icon: Icons.system_update_alt,
                      compact: true,
                    ),
                  ),
              ],
            ),
            const SizedBox(height: 8),
          ],
          KeyValueRow(
            label: 'Docker Engine',
            value: agent.host.docker.available
                ? 'Disponível${agent.host.docker.version != null ? ' (v${agent.host.docker.version})' : ''}'
                : (readyForWindowsRunners
                      ? 'Não necessário (runners nativos Windows)'
                      : (agent.host.docker.reason ?? 'Indisponível')),
          ),
          if (!readyForWindowsRunners || agent.host.compose.available)
            KeyValueRow(
              label: 'Docker Compose',
              value: agent.host.compose.available
                  ? 'Disponível${agent.host.compose.version != null ? ' (${agent.host.compose.version})' : ''}'
                  : (agent.host.compose.reason ?? 'Indisponível'),
            ),
          if (!agent.local && agent.deviceName != null)
            KeyValueRow(
              label: 'Dispositivo VPN',
              value:
                  '${agent.deviceName} (${agent.deviceIp ?? '—'} · ${agent.enforceTunnelIp ? 'exigido pelo túnel' : 'qualquer origem'})',
            ),
          KeyValueRow(
            label: 'Última atividade',
            value:
                '${formatRelativeTime(agent.lastSeenAt)}'
                '${agent.version != null && agent.version!.trim().isNotEmpty ? ' · ${formatAgentVersion(agent.version!)}' : ''}',
          ),
          if (agent.host.policy.isNotEmpty) ...<Widget>[
            const SizedBox(height: 10),
            Text(
              'Política local (AGENT_ALLOW)',
              style: context.textTheme.labelMedium?.copyWith(
                color: context.colorScheme.onSurfaceVariant,
                fontWeight: FontWeight.w700,
              ),
            ),
            const SizedBox(height: 6),
            Wrap(
              spacing: 6,
              runSpacing: 6,
              children: agent.host.policy
                  .map(
                    (perm) => Tooltip(
                      message: '$perm: ${permissionMeta(perm).description}',
                      triggerMode: TooltipTriggerMode.tap,
                      child: SemanticChip(
                        label: permissionMeta(perm).label,
                        tone: permissionTone(perm),
                        compact: true,
                      ),
                    ),
                  )
                  .toList(growable: false),
            ),
            const SizedBox(height: 6),
            Text(
              agent.local
                  ? 'Quem decide é o servidor: mude LOCAL_AGENT_ALLOW no .env da central e recrie o container do agente.'
                  : 'Quem decide é o servidor: para mudar, gere um código de instalação, escolha as permissões e rode o comando lá.',
              style: context.textTheme.bodySmall,
            ),
          ],
        ],
      ),
    );
  }
}
