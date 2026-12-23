import 'dart:async';
import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/file_download.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/docker_models.dart';
import 'package:netmonitor_app/features/servers/models/image_update_models.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/features/servers/providers/image_updates_provider.dart';
import 'package:netmonitor_app/features/servers/utils/image_update_presentation.dart';
import 'package:netmonitor_app/features/servers/utils/latest_request.dart';
import 'package:netmonitor_app/features/servers/utils/server_utils.dart';
import 'package:netmonitor_app/features/servers/utils/docker_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_action_feedback.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_history_widgets.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_transfer_wizard.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// A ação e o container **como ele está agora**: depois de atualizado, ele tem
/// outro id.
typedef DockerContainerActionCallback =
    Future<void> Function(
      DockerContainerSummary container,
      DockerContainerActionMeta action,
    );

/// Modal / bottom sheet de inspeção completa de container Docker (5 abas:
/// Consumo, Detalhes, Volumes, Redes e Logs ao vivo via SSE).
Future<void> showDockerContainerDetailSheet(
  BuildContext context, {
  required DockerContainerSummary container,
  required DockerContainerActionCallback onAction,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: containerDisplayName(container),
    subtitle: container.image,
    maxWidth: 860,
    builder: (_) =>
        _ContainerDetailBody(initialContainer: container, onAction: onAction),
  );
}

class _ContainerDetailBody extends ConsumerStatefulWidget {
  const _ContainerDetailBody({
    required this.initialContainer,
    required this.onAction,
  });

  final DockerContainerSummary initialContainer;
  final DockerContainerActionCallback onAction;

  @override
  ConsumerState<_ContainerDetailBody> createState() =>
      _ContainerDetailBodyState();
}

class _ContainerDetailBodyState extends ConsumerState<_ContainerDetailBody>
    with SingleTickerProviderStateMixin {
  late final TabController _tabController;
  DockerContainerDetail? _detail;
  bool _loadingDetail = true;
  String? _detailError;
  String? _detailId;
  final LatestRequest _detailRequest = LatestRequest();

  // Consumo histórico
  String _historyRange = '24h';
  ContainerHistoryResponse? _history;
  bool _loadingHistory = false;
  String? _historyError;
  final LatestRequest _historyRequest = LatestRequest();

  // Logs
  String _tail = '100';
  List<DockerLogEntry> _logs = const <DockerLogEntry>[];
  bool _loadingLogs = false;
  String? _logStreamId;
  bool _togglingLive = false;
  final LatestRequest _logsRequest = LatestRequest();
  String _logSearch = '';

  // Redes
  String? _selectedConnectNetworkId;
  DockerNotifier? _dockerNotifier;

  @override
  void initState() {
    super.initState();
    _dockerNotifier = ref.read(dockerProvider.notifier);
    _tabController = TabController(length: 5, vsync: this);
    _tabController.addListener(_onTabChanged);
    Future<void>.microtask(() {
      if (!mounted) return;
      _loadDetail();
      _loadHistory();
    });
  }

  /// O container na lista atual. Atualizar recria com o mesmo nome e outro id;
  /// `null` quando ele não existe mais neste servidor.
  DockerContainerSummary? _liveContainer(DockerState docker) {
    final containers = docker.current.containers;
    final name = containerDisplayName(widget.initialContainer);
    return containers
            .where((c) => c.id == widget.initialContainer.id)
            .firstOrNull ??
        containers.where((c) => containerDisplayName(c) == name).firstOrNull;
  }

  String get _containerId =>
      (_liveContainer(ref.read(dockerProvider)) ?? widget.initialContainer).id;

  /// Seguindo ao vivo: o servidor pode ter encerrado o acompanhamento.
  bool _isFollowing(DockerState docker) {
    final stream = docker.logStreams[_logStreamId];
    return stream != null && stream.ended == null;
  }

  /// Solta o acompanhamento e guarda as linhas dele na tela.
  Future<void> _detachLogStream() async {
    final id = _logStreamId;
    if (id == null) return;
    final entries = ref.read(dockerProvider).logStreams[id]?.entries;
    setState(() {
      if (entries != null && entries.isNotEmpty) _logs = entries;
      _logStreamId = null;
    });
    await ref.read(dockerProvider.notifier).stopLogStream(id);
  }

  void _onTabChanged() {
    if (_tabController.indexIsChanging) return;
    if (_tabController.index == 4 && _logs.isEmpty && _logStreamId == null) {
      _loadLogs();
    }
  }

  @override
  void dispose() {
    final streamId = _logStreamId;
    final notifier = _dockerNotifier;
    if (streamId != null && notifier != null) {
      Future<void>.microtask(() => notifier.stopLogStream(streamId));
    }
    _tabController.removeListener(_onTabChanged);
    _tabController.dispose();
    super.dispose();
  }

  Future<void> _loadDetail() async {
    final ticket = _detailRequest.begin();
    final id = _containerId;
    setState(() {
      _detailId = id;
      _loadingDetail = true;
      _detailError = null;
    });
    try {
      final detail = await ref
          .read(dockerProvider.notifier)
          .fetchContainerDetail(id);
      if (!mounted || !_detailRequest.isCurrent(ticket)) return;
      setState(() {
        _detail = detail;
        _loadingDetail = false;
      });
    } catch (err) {
      if (!mounted || !_detailRequest.isCurrent(ticket)) return;
      setState(() {
        _detailError = describeError(
          err,
          fallback: 'Erro ao inspecionar container.',
        );
        _loadingDetail = false;
      });
    }
  }

  Future<void> _loadHistory() async {
    final ticket = _historyRequest.begin();
    setState(() {
      _loadingHistory = true;
      _history = null;
      _historyError = null;
    });
    try {
      final resp = await ref
          .read(dockerProvider.notifier)
          .fetchContainerHistory(
            containerDisplayName(widget.initialContainer),
            _historyRange,
          );
      if (!mounted || !_historyRequest.isCurrent(ticket)) return;
      setState(() {
        _history = resp;
        _loadingHistory = false;
      });
    } catch (err) {
      if (!mounted || !_historyRequest.isCurrent(ticket)) return;
      setState(() {
        _historyError = describeError(
          err,
          fallback: 'Erro ao carregar histórico do container.',
        );
        _loadingHistory = false;
      });
    }
  }

  Future<void> _loadLogs() async {
    if (_logStreamId != null) unawaited(_detachLogStream());
    final ticket = _logsRequest.begin();
    setState(() => _loadingLogs = true);
    try {
      final entries = await ref
          .read(dockerProvider.notifier)
          .fetchContainerLogs(_containerId, tail: _tail, timestamps: true);
      if (!mounted || !_logsRequest.isCurrent(ticket)) return;
      setState(() {
        _logs = entries;
        _loadingLogs = false;
      });
    } catch (err) {
      if (!mounted || !_logsRequest.isCurrent(ticket)) return;
      setState(() => _loadingLogs = false);
      await showDockerActionError(
        context,
        'Erro ao carregar logs: ${describeError(err)}',
      );
    }
  }

  Future<void> _toggleLiveLogs() async {
    if (_togglingLive) return;
    final notifier = ref.read(dockerProvider.notifier);
    final wasFollowing = _isFollowing(ref.read(dockerProvider));
    setState(() => _togglingLive = true);
    try {
      await _detachLogStream();
      if (wasFollowing || !mounted) return;
      final streamId = await notifier.startLogStream(_containerId, tail: _tail);
      if (!mounted) {
        unawaited(notifier.stopLogStream(streamId));
        return;
      }
      _logsRequest.invalidate();
      setState(() {
        _logStreamId = streamId;
        _loadingLogs = false;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() => _togglingLive = false);
      await showDockerActionError(
        context,
        'Falha ao acompanhar logs ao vivo: ${describeError(err)}',
      );
    } finally {
      if (mounted) setState(() => _togglingLive = false);
    }
  }

  Future<void> _downloadLogs() async {
    try {
      final all = await ref
          .read(dockerProvider.notifier)
          .fetchContainerLogs(_containerId, tail: 'all', timestamps: true);
      if (!mounted) return;
      final name = sanitizeFileSlug(
        containerDisplayName(widget.initialContainer),
        fallback: 'container',
      );
      await saveOrShareText(
        context: context,
        content: all.map((e) => e.formattedLine).join('\n'),
        filename: '$name-logs.txt',
      );
    } catch (err) {
      if (!mounted) return;
      await showDockerActionError(
        context,
        'Erro ao baixar logs: ${describeError(err)}',
      );
    }
  }

  Future<void> _clearLogs() async {
    final ok = await showConfirmActionDialog(
      context: context,
      title: 'Limpar logs do container?',
      message:
          'Para limpar o arquivo de logs, o container pode ser brevemente parado e iniciado.',
      confirmLabel: 'Limpar logs',
      tone: SemanticTone.warning,
    );
    if (!ok || !mounted) return;
    final cleared = await runDockerAction(
      context,
      (docker) => docker.clearContainerLogs(_containerId),
      success: 'Logs limpos com sucesso.',
    );
    if (cleared && mounted) setState(() => _logs = const <DockerLogEntry>[]);
  }

  Future<void> _connectNetwork() async {
    if (_selectedConnectNetworkId == null) return;
    final netId = _selectedConnectNetworkId!;
    final ok = await runDockerAction(
      context,
      (docker) => docker.connectNetwork(netId, _containerId),
    );
    if (ok && mounted) {
      setState(() => _selectedConnectNetworkId = null);
      await _loadDetail();
    }
  }

  Future<void> _disconnectNetwork(DockerNetworkEndpoint ep) async {
    final docker = ref.read(dockerProvider);
    String? networkId = ep.networkId;
    if (networkId == null || networkId.isEmpty) {
      for (final n in docker.current.networks) {
        if (n.name == ep.networkName) {
          networkId = n.id;
          break;
        }
      }
    }
    if (networkId == null) return;
    final targetNetworkId = networkId;
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Desconectar de ${ep.networkName}?',
      message: 'O container perderá comunicação nesta rede Docker.',
      confirmLabel: 'Desconectar',
      tone: SemanticTone.warning,
    );
    if (!confirmed || !mounted) return;
    final ok = await runDockerAction(
      context,
      (docker) => docker.disconnectNetwork(targetNetworkId, _containerId),
    );
    if (ok && mounted) await _loadDetail();
  }

  @override
  Widget build(BuildContext context) {
    final docker = ref.watch(dockerProvider);
    final auth = ref.watch(authProvider);
    final isAdmin = auth.isAdmin;
    final canMove = auth.roleIn(ProductArea.servers) == UserRole.admin;
    // Recriado (atualização): o detalhe passa a ser o do container novo.
    ref.listen<String?>(dockerProvider.select((s) => _liveContainer(s)?.id), (
      _,
      id,
    ) {
      if (id != null && id != _detailId) _loadDetail();
    });
    final live = _liveContainer(docker);
    final gone = live == null && docker.current.available;
    final liveSummary = live ?? widget.initialContainer;
    final canLifecycle = !gone && isAdmin && docker.can('lifecycle');
    final metric = docker.current.metricFor(liveSummary.id);
    final stateMeta = containerStateMeta(liveSummary.state);
    final actions = allowedContainerActions(
      container: liveSummary,
      canLifecycle: canLifecycle,
      canUpdate: !gone && isAdmin && docker.can('update'),
      updateCheck: _watchUpdateCheck(liveSummary),
    );

    final activeStream = _logStreamId != null
        ? docker.logStreams[_logStreamId!]
        : null;
    final displayLogs = activeStream != null ? activeStream.entries : _logs;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        if (gone) ...<Widget>[
          const NestedPanel(
            tone: SemanticTone.warning,
            child: Text(
              'Este container não existe mais neste servidor. Se ele estiver '
              'sendo atualizado, volta aqui em instantes; se foi removido, '
              'pode fechar.',
            ),
          ),
          const SizedBox(height: 8),
        ],
        Wrap(
          spacing: 8,
          runSpacing: 8,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: <Widget>[
            if (!gone)
              SemanticChip(
                label: stateMeta.label,
                tone: stateMeta.tone,
                icon: stateMeta.icon,
                compact: true,
              ),
            if (liveSummary.isProtected)
              const Tooltip(
                message:
                    'Container protegido (com.netmonitor.protected=true): não pode ser parado, recriado ou removido.',
                child: SemanticChip(
                  label: 'Protegido',
                  tone: SemanticTone.info,
                  icon: Icons.shield,
                  compact: true,
                ),
              ),
            ...actions.map(
              (a) => OutlinedButton.icon(
                onPressed: docker.actionLoading
                    ? null
                    : () => widget.onAction(liveSummary, a),
                icon: Icon(a.icon, size: 16),
                label: Text(a.label),
              ),
            ),
            if (canMove &&
                !gone &&
                !liveSummary.isProtected &&
                (docker.selectedHost?.online ?? false))
              FilledButton.tonalIcon(
                onPressed: () => showDockerTransferWizard(
                  context,
                  kind: 'container',
                  sourceHost: docker.selectedHostKey,
                  sourceRef: containerDisplayName(liveSummary),
                  sourceHostName: docker.selectedHost?.name,
                  partOfProject: liveSummary.projectName,
                ),
                icon: const Icon(Icons.move_up, size: 16),
                label: const Text('Copiar para outro servidor'),
              ),
          ],
        ),
        if (canLifecycle &&
            !liveSummary.isProtected &&
            isContainerActive(liveSummary.state)) ...<Widget>[
          const SizedBox(height: 8),
          Text(
            'Para remover, pare o container antes.',
            style: context.textTheme.bodySmall?.copyWith(
              color: context.colorScheme.onSurface,
            ),
          ),
        ],
        const SizedBox(height: 12),

        AppTabBar(
          controller: _tabController,
          backgroundColor: context.colorScheme.surface,
          tabs: const <AppTabItem>[
            AppTabItem(label: 'Consumo', icon: Icons.speed),
            AppTabItem(label: 'Detalhes', icon: Icons.info_outline),
            AppTabItem(label: 'Volumes', icon: Icons.storage_outlined),
            AppTabItem(label: 'Redes', icon: Icons.hub_outlined),
            AppTabItem(label: 'Logs', icon: Icons.article_outlined),
          ],
        ),
        const SizedBox(height: 12),

        SizedBox(
          height: math.min(440.0, MediaQuery.sizeOf(context).height * 0.56),
          child: TabBarView(
            controller: _tabController,
            children: <Widget>[
              _buildUsageTab(metric),
              _buildOverviewTab(liveSummary),
              _buildMountsTab(),
              _buildNetworksTab(
                canLifecycle,
                docker.actionLoading,
                docker.current.networks,
              ),
              _buildLogsTab(
                isAdmin && !gone,
                canLifecycle,
                _isFollowing(docker),
                displayLogs,
                activeStream?.ended,
              ),
            ],
          ),
        ),
      ],
    );
  }

  Widget _buildUsageTab(DockerContainerMetrics? metric) {
    final points = _history?.points ?? const <ContainerHistoryPoint>[];
    return ListView(
      children: <Widget>[
        if (metric != null) ...<Widget>[
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: <Widget>[
              SemanticChip(
                label: 'CPU atual: ${formatPercent(metric.cpu.usagePercent)}',
                tone: SemanticTone.primary,
              ),
              SemanticChip(
                label:
                    'RAM atual: ${formatBinaryBytes(metric.memory.usageBytes)}',
                tone: SemanticTone.info,
              ),
              SemanticChip(
                label:
                    'Rede: RX ${formatDecimalBytes(metric.network.receivedBytes)} · TX ${formatDecimalBytes(metric.network.transmittedBytes)}',
                tone: SemanticTone.secondary,
              ),
            ],
          ),
          const SizedBox(height: 12),
        ],
        DockerHistoryRangeSelector(
          selectedRange: _historyRange,
          onChanged: (nextRange) {
            setState(() => _historyRange = nextRange);
            _loadHistory();
          },
        ),
        const SizedBox(height: 12),
        if (_loadingHistory)
          const LoadingStateView(message: 'Carregando histórico...')
        else if (_historyError != null)
          ErrorStateView(message: _historyError!, onRetry: _loadHistory)
        else
          ContainerHistoryCharts(
            points: points,
            showNetworkAndDisk: false,
            chartHeight: 150,
            useGrid: false,
          ),
      ],
    );
  }

  /// A verificação de imagem deste container: uma busca só para o resumo e
  /// para as ações (o botão "Atualizar" segue o `actionable` dela).
  ImageUpdateContainerView? _watchUpdateCheck(
    DockerContainerSummary container,
  ) {
    final hostKey = ref.watch(dockerProvider.select((s) => s.selectedHostKey));
    return ref
        .watch(imageUpdatesProvider.select((s) => s.hostFor(hostKey)))
        ?.findContainer(
          containerId: container.id,
          name: containerDisplayName(container),
        );
  }

  Widget _buildOverviewTab(DockerContainerSummary container) {
    if (_loadingDetail) {
      return const LoadingStateView(message: 'Inspecionando container...');
    }
    if (_detailError != null) {
      return ErrorStateView(message: _detailError!, onRetry: _loadDetail);
    }
    final d = _detail!;
    final hostKey = ref.watch(dockerProvider.select((s) => s.selectedHostKey));
    final updatesHost = ref.watch(
      imageUpdatesProvider.select((s) => s.hostFor(hostKey)),
    );
    final updateCheck = _watchUpdateCheck(container);
    final updateMeta = updateCheck != null
        ? imageUpdateStatusMeta(updateCheck.status)
        : null;
    return ListView(
      children: <Widget>[
        KeyValueRow(
          label: 'ID',
          value: shortDockerId(d.id),
          monospace: true,
          copyable: true,
        ),
        KeyValueRow(label: 'Imagem', value: d.image, monospace: true),
        if (updateCheck != null) ...<Widget>[
          KeyValueRow(label: 'Status da imagem', value: updateMeta!.label),
          if (updateCheck.localDigest != null &&
              updateCheck.localDigest!.isNotEmpty)
            KeyValueRow(
              label: 'Digest local',
              value: shortImageDigest(updateCheck.localDigest),
              monospace: true,
              copyable: true,
            ),
          if (updateCheck.remoteDigest != null &&
              updateCheck.remoteDigest!.isNotEmpty)
            KeyValueRow(
              label: 'Digest remoto',
              value: shortImageDigest(updateCheck.remoteDigest),
              monospace: true,
              copyable: true,
            ),
          if (updatesHost?.checkedAt != null &&
              updatesHost!.checkedAt!.isNotEmpty)
            KeyValueRow(
              label: 'Verificação da imagem',
              value: 'Verificado ${formatRelativeTime(updatesHost.checkedAt)}',
            ),
        ],
        KeyValueRow(label: 'Hostname', value: d.hostname ?? '—'),
        KeyValueRow(
          label: 'Usuário',
          value: d.user?.isNotEmpty == true ? d.user! : 'root (padrão)',
        ),
        KeyValueRow(
          label: 'Estado / PID',
          value: '${d.status} · PID ${d.pid ?? '—'}',
        ),
        KeyValueRow(label: 'Restart policy', value: d.restartPolicy ?? '—'),
        KeyValueRow(label: 'Modo de rede', value: d.networkMode ?? '—'),
        KeyValueRow(label: 'Criado em', value: formatDateTime(d.created)),
        if (d.command.isNotEmpty) ...<Widget>[
          const SizedBox(height: 10),
          CodeViewer(title: 'Comando', code: d.command.join(' ')),
        ],
        if (d.environment.isNotEmpty) ...<Widget>[
          const SizedBox(height: 10),
          CodeViewer(
            title: 'Variáveis de ambiente (segredos mascarados no servidor)',
            code: d.environment.join('\n'),
            maxHeight: 180,
          ),
        ],
      ],
    );
  }

  Widget _buildMountsTab() {
    if (_loadingDetail) {
      return const LoadingStateView(message: 'Carregando volumes...');
    }
    if (_detailError != null) {
      return ErrorStateView(message: _detailError!, onRetry: _loadDetail);
    }
    final mounts = _detail?.mounts ?? const <DockerMount>[];
    if (mounts.isEmpty) {
      return const EmptyStateView(
        title: 'Nenhum volume montado',
        icon: Icons.storage_outlined,
      );
    }
    return ListView.separated(
      itemCount: mounts.length,
      separatorBuilder: (_, _) => const SizedBox(height: 8),
      itemBuilder: (_, idx) {
        final m = mounts[idx];
        return NestedPanel(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Row(
                children: <Widget>[
                  SemanticChip(
                    label: m.mountType,
                    tone: SemanticTone.info,
                    compact: true,
                  ),
                  const SizedBox(width: 8),
                  SemanticChip(
                    label: m.rw ? 'RW' : 'RO',
                    tone: m.rw ? SemanticTone.success : SemanticTone.warning,
                    compact: true,
                  ),
                ],
              ),
              const SizedBox(height: 6),
              KeyValueRow(
                label: 'Origem',
                value: (m.name != null && m.name!.isNotEmpty)
                    ? m.name!
                    : m.source,
                monospace: true,
              ),
              KeyValueRow(
                label: 'Destino',
                value: m.destination,
                monospace: true,
              ),
            ],
          ),
        );
      },
    );
  }

  Widget _buildNetworksTab(
    bool canLifecycle,
    bool busy,
    List<DockerNetworkSummary> allNetworks,
  ) {
    if (_loadingDetail) {
      return const LoadingStateView(message: 'Carregando redes...');
    }
    if (_detailError != null) {
      return ErrorStateView(message: _detailError!, onRetry: _loadDetail);
    }
    final connected = _detail?.networks ?? const <DockerNetworkEndpoint>[];
    final connectedNames = connected.map((e) => e.networkName).toSet();
    final availableToConnect = allNetworks
        .where((n) => !connectedNames.contains(n.name))
        .toList(growable: false);

    return ListView(
      children: <Widget>[
        if (canLifecycle && availableToConnect.isNotEmpty) ...<Widget>[
          InlineFieldActionRow(
            field: AppDropdownFormField<String>(
              initialValue:
                  availableToConnect.any(
                    (n) => n.id == _selectedConnectNetworkId,
                  )
                  ? _selectedConnectNetworkId
                  : null,
              decoration: const InputDecoration(
                labelText: 'Conectar a uma rede',
                isDense: true,
              ),
              items: availableToConnect
                  .map(
                    (n) => DropdownMenuItem<String>(
                      value: n.id,
                      child: Text(n.name, overflow: TextOverflow.ellipsis),
                    ),
                  )
                  .toList(growable: false),
              onChanged: (v) => setState(() => _selectedConnectNetworkId = v),
            ),
            action: FilledButton(
              onPressed: _selectedConnectNetworkId == null || busy
                  ? null
                  : _connectNetwork,
              child: const Text('Adicionar'),
            ),
          ),
          const SizedBox(height: 12),
        ],
        if (connected.isEmpty)
          const EmptyStateView(
            title: 'Sem redes conectadas',
            icon: Icons.hub_outlined,
          )
        else
          ...connected.map(
            (ep) => Padding(
              padding: const EdgeInsets.only(bottom: 8),
              child: NestedPanel(
                child: Row(
                  children: <Widget>[
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: <Widget>[
                          Text(
                            ep.networkName,
                            style: context.textTheme.titleSmall?.copyWith(
                              fontWeight: FontWeight.w700,
                            ),
                          ),
                          const SizedBox(height: 4),
                          Text(
                            'IP: ${ep.ipAddress ?? '—'} · Gateway: ${ep.gateway ?? '—'}',
                            style: context.textTheme.bodySmall,
                          ),
                        ],
                      ),
                    ),
                    if (canLifecycle)
                      Tooltip(
                        message: connected.length <= 1
                            ? 'O container precisa permanecer em pelo menos uma rede.'
                            : 'Desconectar desta rede',
                        child: IconButton(
                          icon: const Icon(Icons.link_off),
                          onPressed: connected.length <= 1 || busy
                              ? null
                              : () => _disconnectNetwork(ep),
                        ),
                      ),
                  ],
                ),
              ),
            ),
          ),
      ],
    );
  }

  Widget _buildLogsTab(
    bool canFollow,
    bool canClear,
    bool following,
    List<DockerLogEntry> entries,
    String? endedReason,
  ) {
    final term = _logSearch.trim().toLowerCase();
    final visible = term.isEmpty
        ? entries
        : entries
              .where((e) => e.formattedLine.toLowerCase().contains(term))
              .toList(growable: false);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        LayoutBuilder(
          builder: (context, constraints) {
            final isCompact = constraints.maxWidth < 520;
            final linesField = SizedBox(
              width: 104,
              child: AppDropdownFormField<String>(
                initialValue: _tail,
                isDense: true,
                decoration: const InputDecoration(labelText: 'Linhas'),
                items: const <DropdownMenuItem<String>>[
                  DropdownMenuItem(value: '100', child: Text('100')),
                  DropdownMenuItem(value: '500', child: Text('500')),
                  DropdownMenuItem(value: '1000', child: Text('1000')),
                  DropdownMenuItem(value: '5000', child: Text('5000')),
                  DropdownMenuItem(value: 'all', child: Text('Todos')),
                ],
                onChanged: following
                    ? null
                    : (v) {
                        if (v != null) {
                          setState(() => _tail = v);
                          _loadLogs();
                        }
                      },
              ),
            );
            final liveBtn = FilledButton.tonalIcon(
              onPressed: _togglingLive ? null : _toggleLiveLogs,
              icon: Icon(following ? Icons.pause : Icons.play_arrow, size: 16),
              label: Text(following ? 'Pausar' : 'Ao vivo'),
            );

            if (isCompact) {
              return Row(
                children: <Widget>[
                  linesField,
                  const SizedBox(width: 8),
                  if (canFollow) Expanded(child: liveBtn) else const Spacer(),
                  PopupMenuButton<String>(
                    tooltip: 'Mais ações de log',
                    onSelected: (cmd) {
                      if (cmd == 'refresh' && !following && !_loadingLogs) {
                        _loadLogs();
                      } else if (cmd == 'download') {
                        _downloadLogs();
                      } else if (cmd == 'clear') {
                        _clearLogs();
                      }
                    },
                    itemBuilder: (_) => <PopupMenuEntry<String>>[
                      PopupMenuItem<String>(
                        value: 'refresh',
                        enabled: !following && !_loadingLogs,
                        child: const ListTile(
                          dense: true,
                          leading: Icon(Icons.refresh, size: 18),
                          title: Text('Atualizar'),
                        ),
                      ),
                      const PopupMenuItem<String>(
                        value: 'download',
                        child: ListTile(
                          dense: true,
                          leading: Icon(Icons.download, size: 18),
                          title: Text('Baixar'),
                        ),
                      ),
                      if (canClear)
                        const PopupMenuItem<String>(
                          value: 'clear',
                          child: ListTile(
                            dense: true,
                            leading: Icon(
                              Icons.delete_sweep_outlined,
                              size: 18,
                            ),
                            title: Text('Limpar'),
                          ),
                        ),
                    ],
                  ),
                ],
              );
            }

            return Wrap(
              spacing: 8,
              runSpacing: 8,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: <Widget>[
                linesField,
                OutlinedButton.icon(
                  onPressed: following || _loadingLogs ? null : _loadLogs,
                  icon: const Icon(Icons.refresh, size: 16),
                  label: const Text('Atualizar'),
                ),
                if (canFollow) liveBtn,
                OutlinedButton.icon(
                  onPressed: _downloadLogs,
                  icon: const Icon(Icons.download, size: 16),
                  label: const Text('Baixar'),
                ),
                if (canClear)
                  TextButton.icon(
                    onPressed: _clearLogs,
                    icon: const Icon(Icons.delete_sweep_outlined, size: 16),
                    label: const Text('Limpar'),
                  ),
              ],
            );
          },
        ),
        const SizedBox(height: 8),
        TextField(
          decoration: const InputDecoration(
            hintText: 'Filtrar linhas de log...',
            prefixIcon: Icon(Icons.search, size: 18),
            isDense: true,
          ),
          onChanged: (v) => setState(() => _logSearch = v),
        ),
        if (endedReason != null) ...<Widget>[
          const SizedBox(height: 8),
          NestedPanel(
            tone: SemanticTone.warning,
            child: Text('Acompanhamento encerrado: $endedReason'),
          ),
        ],
        const SizedBox(height: 8),
        Expanded(
          child: _loadingLogs
              ? const LoadingStateView(message: 'Lendo logs...')
              : CodeViewer(
                  title:
                      '${visible.length} linhas${following ? ' · ao vivo' : ''}',
                  code: visible.isEmpty
                      ? '(Nenhuma linha de log encontrada)'
                      : visible.map((e) => e.formattedLine).join('\n'),
                  followTail: true,
                  actions: <Widget>[
                    AiLogAnalysisButton(
                      source:
                          'Logs do container '
                          '${containerDisplayName(widget.initialContainer)}',
                      content: visible.map((e) => e.formattedLine).join('\n'),
                    ),
                  ],
                ),
        ),
      ],
    );
  }
}
