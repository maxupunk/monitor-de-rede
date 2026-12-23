import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/device_presentation.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/network/models/site_network_models.dart';
import 'package:netmonitor_app/features/network/providers/sites_networks_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Rótulo e cor da situação de uma varredura.
({String label, SemanticTone tone}) scanStatusPresentation(String raw) {
  return switch (raw.trim().toLowerCase()) {
    'running' || 'scanning' => (label: 'Varrendo', tone: SemanticTone.info),
    'pending' || 'queued' => (label: 'Na fila', tone: SemanticTone.info),
    'idle' => (label: 'Iniciando', tone: SemanticTone.info),
    'completed' => (label: 'Concluída', tone: SemanticTone.success),
    'failed' => (label: 'Falhou', tone: SemanticTone.error),
    'cancelled' ||
    'canceled' => (label: 'Cancelada', tone: SemanticTone.warning),
    _ => (label: 'Situação desconhecida', tone: SemanticTone.secondary),
  };
}

class DiscoveryTopBar extends StatelessWidget {
  const DiscoveryTopBar({
    super.key,
    required this.isCompact,
    required this.canWrite,
    required this.loadingConflicts,
    required this.showEnvBadge,
    required this.onShowEnvNotice,
    required this.onCheckConflicts,
    required this.onCleanup,
  });

  final bool isCompact;
  final bool canWrite;
  final bool loadingConflicts;
  final bool showEnvBadge;
  final VoidCallback onShowEnvNotice;
  final VoidCallback onCheckConflicts;
  final VoidCallback onCleanup;

  @override
  Widget build(BuildContext context) {
    final warningPair = context.semanticColors.resolve(
      SemanticTone.warning,
      context.colorScheme,
    );
    return Row(
      crossAxisAlignment: CrossAxisAlignment.center,
      children: <Widget>[
        Expanded(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Text(
                'Descoberta de Rede',
                style:
                    (isCompact
                            ? context.textTheme.titleLarge
                            : context.textTheme.headlineSmall)
                        ?.copyWith(fontWeight: FontWeight.w700),
              ),
              if (!isCompact) ...<Widget>[
                const SizedBox(height: 2),
                Text(
                  'Varredura ARP/ICMP/SNMP ao vivo via SSE e adoção para o inventário',
                  style: context.textTheme.bodySmall?.copyWith(
                    color: context.colorScheme.onSurfaceVariant,
                  ),
                ),
              ],
            ],
          ),
        ),
        if (showEnvBadge)
          IconButton(
            tooltip: 'Aviso de modo bridge do container',
            onPressed: onShowEnvNotice,
            icon: Icon(
              Icons.warning_amber_rounded,
              color: warningPair.foreground,
            ),
          ),
        if (canWrite && !isCompact) ...<Widget>[
          OutlinedButton.icon(
            onPressed: loadingConflicts ? null : onCheckConflicts,
            icon: const Icon(Icons.report_problem_outlined, size: 18),
            label: const Text('Conflitos'),
          ),
          const SizedBox(width: 8),
          OutlinedButton.icon(
            onPressed: onCleanup,
            icon: const Icon(Icons.cleaning_services_outlined, size: 18),
            label: const Text('Limpar (+7d)'),
          ),
        ],
        if (canWrite && isCompact)
          PopupMenuButton<String>(
            tooltip: 'Mais ações',
            icon: const Icon(Icons.more_vert),
            onSelected: (value) {
              if (value == 'conflicts') onCheckConflicts();
              if (value == 'cleanup') onCleanup();
            },
            itemBuilder: (context) => <PopupMenuEntry<String>>[
              PopupMenuItem<String>(
                value: 'conflicts',
                enabled: !loadingConflicts,
                child: const ListTile(
                  dense: true,
                  contentPadding: EdgeInsets.zero,
                  leading: Icon(Icons.report_problem_outlined),
                  title: Text('Verificar conflitos'),
                ),
              ),
              const PopupMenuItem<String>(
                value: 'cleanup',
                child: ListTile(
                  dense: true,
                  contentPadding: EdgeInsets.zero,
                  leading: Icon(Icons.cleaning_services_outlined),
                  title: Text('Limpar execuções (+7d)'),
                ),
              ),
            ],
          ),
      ],
    );
  }
}

class CompactEnvBanner extends StatelessWidget {
  const CompactEnvBanner({
    super.key,
    required this.onInfo,
    required this.onDismiss,
  });

  final VoidCallback onInfo;
  final VoidCallback onDismiss;

  @override
  Widget build(BuildContext context) {
    final pair = context.semanticColors.resolve(
      SemanticTone.warning,
      context.colorScheme,
    );
    return NestedPanel(
      tone: SemanticTone.warning,
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
      child: Row(
        children: <Widget>[
          Icon(Icons.warning_amber_rounded, size: 18, color: pair.onContainer),
          const SizedBox(width: 8),
          Expanded(
            child: InkWell(
              onTap: onInfo,
              child: Text(
                'Container fora do modo host: ARP/MAC limitado à bridge.',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: context.textTheme.bodySmall?.copyWith(
                  color: pair.onContainer,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
          ),
          IconButton(
            visualDensity: VisualDensity.compact,
            padding: EdgeInsets.zero,
            constraints: const BoxConstraints(minWidth: 32, minHeight: 32),
            tooltip: 'Ocultar aviso',
            icon: Icon(Icons.close, size: 16, color: pair.onContainer),
            onPressed: onDismiss,
          ),
        ],
      ),
    );
  }
}

class DiscoveryControlCard extends StatelessWidget {
  const DiscoveryControlCard({
    super.key,
    required this.isCompact,
    required this.canWrite,
    required this.networks,
    required this.selectedNetworkId,
    required this.discovery,
    required this.showStatusStrip,
    required this.onNetworkChanged,
    required this.onStartScan,
    required this.onCancelScan,
    required this.onDismissStatus,
  });

  final bool isCompact;
  final bool canWrite;
  final List<NetworkModel> networks;
  final int? selectedNetworkId;
  final DiscoveryState discovery;
  final bool showStatusStrip;
  final ValueChanged<int?> onNetworkChanged;
  final VoidCallback onStartScan;
  final VoidCallback onCancelScan;
  final VoidCallback onDismissStatus;

  @override
  Widget build(BuildContext context) {
    final scan = discovery.scan;
    // O snapshot da varredura nova ainda não chegou: o que está na memória é
    // da anterior.
    final starting = discovery.starting && !scan.isActive;
    final status = scanStatusPresentation(starting ? 'idle' : scan.status);
    final statusTone = status.tone;
    final scannedNetwork = networks
        .where((n) => n.id == scan.networkId)
        .firstOrNull
        ?.name;
    final statusPair = context.semanticColors.resolve(
      statusTone,
      context.colorScheme,
    );

    return Card(
      elevation: 2,
      child: Padding(
        padding: EdgeInsets.all(isCompact ? 10 : 12),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Row(
              crossAxisAlignment: CrossAxisAlignment.center,
              children: <Widget>[
                Expanded(
                  child: AppDropdownFormField<int>(
                    initialValue: selectedNetworkId,
                    decoration: const InputDecoration(
                      labelText: 'Rede alvo',
                      isDense: true,
                      contentPadding: EdgeInsets.symmetric(
                        horizontal: 12,
                        vertical: 10,
                      ),
                    ),
                    items: networks
                        .map(
                          (n) => DropdownMenuItem<int>(
                            value: n.id,
                            child: Text(
                              '${n.name} (${n.cidr})',
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                        )
                        .toList(growable: false),
                    onChanged: discovery.isScanning ? null : onNetworkChanged,
                  ),
                ),
                if (canWrite) ...<Widget>[
                  const SizedBox(width: 8),
                  if (discovery.isScanning)
                    FilledButton.tonalIcon(
                      onPressed: onCancelScan,
                      icon: const Icon(Icons.stop, size: 18),
                      label: Text(isCompact ? 'Parar' : 'Cancelar'),
                    )
                  else
                    FilledButton.icon(
                      onPressed: selectedNetworkId == null ? null : onStartScan,
                      icon: const Icon(Icons.radar, size: 18),
                      label: Text(isCompact ? 'Varrer' : 'Iniciar varredura'),
                    ),
                ],
              ],
            ),
            if (showStatusStrip) ...<Widget>[
              const SizedBox(height: 8),
              Container(
                padding: const EdgeInsets.symmetric(
                  horizontal: 10,
                  vertical: 6,
                ),
                decoration: BoxDecoration(
                  color: statusPair.container,
                  borderRadius: BorderRadius.circular(8),
                  border: Border.all(color: statusPair.border),
                ),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    Row(
                      children: <Widget>[
                        Icon(
                          scan.status == 'failed'
                              ? Icons.error_outline
                              : scan.status == 'completed'
                              ? Icons.check_circle_outline
                              : Icons.radar,
                          size: 16,
                          color: statusPair.onContainer,
                        ),
                        const SizedBox(width: 6),
                        Expanded(
                          child: Text(
                            <String>[
                              status.label,
                              if (!starting) ...<String>[
                                ?scannedNetwork,
                                discovery.isScanning
                                    ? scan.phaseLabel
                                    : countNoun(
                                        scan.hosts.length,
                                        'host',
                                        'hosts',
                                      ),
                              ],
                            ].join(' · '),
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: context.textTheme.labelMedium?.copyWith(
                              color: statusPair.onContainer,
                              fontWeight: FontWeight.w700,
                            ),
                          ),
                        ),
                        const SizedBox(width: 6),
                        if (!starting && scan.progressTotal > 0)
                          Text(
                            '${scan.progressCurrent}/${scan.progressTotal}',
                            style: context.textTheme.labelSmall?.copyWith(
                              color: statusPair.onContainer,
                              fontWeight: FontWeight.w700,
                              fontFamily: 'monospace',
                            ),
                          ),
                        if (!discovery.isScanning && scan.status != 'failed')
                          IconButton(
                            visualDensity: VisualDensity.compact,
                            padding: EdgeInsets.zero,
                            constraints: const BoxConstraints(
                              minWidth: 28,
                              minHeight: 28,
                            ),
                            tooltip: 'Ocultar resumo',
                            icon: Icon(
                              Icons.close,
                              size: 15,
                              color: statusPair.onContainer,
                            ),
                            onPressed: onDismissStatus,
                          ),
                      ],
                    ),
                    if (discovery.isScanning) ...<Widget>[
                      const SizedBox(height: 6),
                      ClipRRect(
                        borderRadius: BorderRadius.circular(4),
                        child: LinearProgressIndicator(
                          minHeight: 4,
                          value: !starting && scan.progressTotal > 0
                              ? (scan.progressPercent / 100.0).clamp(0.0, 1.0)
                              : null,
                        ),
                      ),
                    ],
                    if (!starting && scan.error != null) ...<Widget>[
                      const SizedBox(height: 4),
                      Text(
                        scan.error!,
                        style: context.textTheme.bodySmall?.copyWith(
                          color: statusPair.onContainer,
                        ),
                      ),
                    ],
                  ],
                ),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

class DiscoveryResultsTab extends StatelessWidget {
  const DiscoveryResultsTab({
    super.key,
    required this.hosts,
    required this.totalCount,
    required this.newCount,
    required this.managedCount,
    required this.managedIps,
    required this.canWrite,
    required this.hostFilter,
    required this.searchController,
    required this.onSearchChanged,
    required this.onFilterChanged,
    required this.onOpenBatchAdopt,
    required this.onAdoptSingle,
    required this.onOpenDetails,
    required this.onRefresh,
    this.adopting = false,
    this.inventoryError,
    this.onRetryInventory,
    this.onCreateNetwork,
  });

  final List<StreamedDiscoveryHost> hosts;
  final int totalCount;
  final int newCount;
  final int managedCount;
  final Set<String> managedIps;
  final bool canWrite;

  /// Uma adoção em lote está em curso.
  final bool adopting;

  /// A lista de dispositivos não carregou: "novo" e "gerenciado" não valem.
  final String? inventoryError;
  final VoidCallback? onRetryInventory;

  /// Presente quando não há rede cadastrada para varrer.
  final VoidCallback? onCreateNetwork;
  final String hostFilter;
  final TextEditingController searchController;
  final VoidCallback onSearchChanged;
  final ValueChanged<String> onFilterChanged;
  final VoidCallback onOpenBatchAdopt;
  final ValueChanged<StreamedDiscoveryHost> onAdoptSingle;
  final void Function(StreamedDiscoveryHost, bool isManaged, bool canWrite)
  onOpenDetails;
  final Future<void> Function() onRefresh;

  @override
  Widget build(BuildContext context) {
    return RefreshIndicator(
      onRefresh: onRefresh,
      child: CustomScrollView(
        slivers: <Widget>[
          SliverPadding(
            padding: const EdgeInsets.only(top: 10, bottom: 8),
            sliver: SliverToBoxAdapter(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  UnifiedFilterBar(
                    searchController: searchController,
                    searchHint: 'Filtrar IP, MAC, hostname ou fabricante...',
                    onSearchChanged: (_) => onSearchChanged(),
                    quickChips: <Widget>[
                      FilterChip(
                        label: Text('Todos ($totalCount)'),
                        selected: hostFilter == 'all',
                        onSelected: (_) => onFilterChanged('all'),
                      ),
                      FilterChip(
                        label: Text('Novos ($newCount)'),
                        selected: hostFilter == 'new',
                        onSelected: (_) => onFilterChanged('new'),
                      ),
                      FilterChip(
                        label: Text('Gerenciados ($managedCount)'),
                        selected: hostFilter == 'managed',
                        onSelected: (_) => onFilterChanged('managed'),
                      ),
                    ],
                  ),
                  if (inventoryError != null) ...<Widget>[
                    const SizedBox(height: 8),
                    InlineErrorPanel(
                      message:
                          'Não foi possível conferir quais equipamentos já '
                          'estão cadastrados: $inventoryError',
                      onRetry: onRetryInventory ?? () {},
                    ),
                  ],
                  if (canWrite && (newCount > 1 || adopting)) ...<Widget>[
                    const SizedBox(height: 8),
                    Align(
                      alignment: Alignment.centerRight,
                      child: OutlinedButton.icon(
                        style: OutlinedButton.styleFrom(
                          visualDensity: VisualDensity.compact,
                          minimumSize: const Size(0, 36),
                          padding: const EdgeInsets.symmetric(horizontal: 12),
                        ),
                        onPressed: adopting ? null : onOpenBatchAdopt,
                        icon: adopting
                            ? const SizedBox(
                                width: 16,
                                height: 16,
                                child: CircularProgressIndicator(
                                  strokeWidth: 2,
                                ),
                              )
                            : const Icon(
                                Icons.playlist_add_check_outlined,
                                size: 18,
                              ),
                        label: Text(
                          adopting
                              ? 'Adotando equipamentos...'
                              : 'Adotar em lote ($newCount)',
                        ),
                      ),
                    ),
                  ],
                ],
              ),
            ),
          ),
          if (hosts.isEmpty)
            SliverFillRemaining(
              hasScrollBody: false,
              child: onCreateNetwork != null
                  ? EmptyStateView(
                      title: 'Nenhuma rede para varrer',
                      description:
                          'Cadastre a faixa de endereços da sua rede para '
                          'procurar os equipamentos dela.',
                      icon: Icons.lan_outlined,
                      action: FilledButton.icon(
                        onPressed: onCreateNetwork,
                        icon: const Icon(Icons.add),
                        label: const Text('Cadastrar rede IP'),
                      ),
                    )
                  : EmptyStateView(
                      title: 'Nenhum host encontrado',
                      description: totalCount > 0
                          ? 'Nenhum equipamento corresponde aos filtros.'
                          : 'Escolha uma rede acima e inicie uma varredura.',
                      icon: Icons.radar,
                    ),
            )
          else
            SliverPadding(
              padding: const EdgeInsets.only(bottom: 16),
              sliver: SliverList.separated(
                itemCount: hosts.length,
                separatorBuilder: (context, index) => const SizedBox(height: 8),
                itemBuilder: (context, index) {
                  final host = hosts[index];
                  final managed = managedIps.contains(host.ipAddress);
                  return DiscoveryHostCard(
                    host: host,
                    managed: managed,
                    canWrite: canWrite,
                    onTap: () => onOpenDetails(host, managed, canWrite),
                    onAdopt: () => onAdoptSingle(host),
                  );
                },
              ),
            ),
        ],
      ),
    );
  }
}

class DiscoveryHostCard extends StatelessWidget {
  const DiscoveryHostCard({
    super.key,
    required this.host,
    required this.managed,
    required this.canWrite,
    required this.onTap,
    required this.onAdopt,
  });

  final StreamedDiscoveryHost host;
  final bool managed;
  final bool canWrite;
  final VoidCallback onTap;
  final VoidCallback onAdopt;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final addressLine = host.addressSubtitle;
    final systemLine = host.systemOrVendorLabel;
    final portsLine = host.openPortsSummary;

    return Card(
      elevation: 2,
      shape: RoundedRectangleBorder(borderRadius: AppTheme.borderRadius),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        borderRadius: AppTheme.borderRadius,
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 12),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Container(
                width: 38,
                height: 38,
                decoration: BoxDecoration(
                  color: scheme.primaryContainer,
                  borderRadius: BorderRadius.circular(10),
                ),
                child: Icon(
                  deviceTypeIcon(host.deviceType ?? 'other'),
                  size: 20,
                  color: scheme.onPrimaryContainer,
                ),
              ),
              const SizedBox(width: 10),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      host.bestName,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.textTheme.titleSmall?.copyWith(
                        fontWeight: FontWeight.w700,
                        color: scheme.onSurface,
                      ),
                    ),
                    if (addressLine != null) ...<Widget>[
                      const SizedBox(height: 3),
                      Text(
                        addressLine,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: context.textTheme.labelSmall?.copyWith(
                          fontFamily: 'monospace',
                          fontWeight: FontWeight.w600,
                          color: scheme.onSurfaceVariant,
                        ),
                      ),
                    ],
                    if (systemLine != null) ...<Widget>[
                      const SizedBox(height: 3),
                      Text(
                        systemLine,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: context.textTheme.bodySmall?.copyWith(
                          fontWeight: FontWeight.w600,
                          color: scheme.primary,
                        ),
                      ),
                    ],
                    if (portsLine != null) ...<Widget>[
                      const SizedBox(height: 3),
                      Text(
                        portsLine,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: context.textTheme.labelSmall?.copyWith(
                          color: scheme.onSurfaceVariant,
                        ),
                      ),
                    ],
                  ],
                ),
              ),
              const SizedBox(width: 8),
              if (managed)
                const SemanticChip(
                  label: 'Gerenciado',
                  tone: SemanticTone.success,
                  compact: true,
                )
              else if (canWrite)
                FilledButton.tonal(
                  style: FilledButton.styleFrom(
                    minimumSize: const Size(0, 36),
                    visualDensity: VisualDensity.compact,
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    padding: const EdgeInsets.symmetric(horizontal: 12),
                  ),
                  onPressed: onAdopt,
                  child: const Text('Adotar'),
                )
              else
                const SemanticChip(
                  label: 'Novo',
                  tone: SemanticTone.info,
                  compact: true,
                ),
            ],
          ),
        ),
      ),
    );
  }
}

class BatchAdoptSheetBody extends StatefulWidget {
  const BatchAdoptSheetBody({
    super.key,
    required this.hosts,
    required this.onCancel,
    required this.onConfirm,
  });

  final List<StreamedDiscoveryHost> hosts;
  final VoidCallback onCancel;
  final ValueChanged<Set<String>> onConfirm;

  @override
  State<BatchAdoptSheetBody> createState() => _BatchAdoptSheetBodyState();
}

class _BatchAdoptSheetBodyState extends State<BatchAdoptSheetBody> {
  final Set<String> _selectedIps = <String>{};

  void _selectAll() {
    setState(() {
      for (final host in widget.hosts) {
        _selectedIps.add(host.ipAddress);
      }
    });
  }

  void _clearSelection() {
    setState(_selectedIps.clear);
  }

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final allSelected = _selectedIps.length == widget.hosts.length;

    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Wrap(
          alignment: WrapAlignment.spaceBetween,
          crossAxisAlignment: WrapCrossAlignment.center,
          spacing: 8,
          runSpacing: 4,
          children: <Widget>[
            Text(
              countNoun(_selectedIps.length, 'selecionado', 'selecionados'),
              style: context.textTheme.labelLarge?.copyWith(
                fontWeight: FontWeight.w700,
                color: scheme.onSurface,
              ),
            ),
            Row(
              mainAxisSize: MainAxisSize.min,
              children: <Widget>[
                TextButton(
                  style: TextButton.styleFrom(
                    visualDensity: VisualDensity.compact,
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    padding: const EdgeInsets.symmetric(horizontal: 8),
                  ),
                  onPressed: allSelected ? null : _selectAll,
                  child: const Text('Selecionar todos'),
                ),
                const SizedBox(width: 4),
                TextButton(
                  style: TextButton.styleFrom(
                    visualDensity: VisualDensity.compact,
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    padding: const EdgeInsets.symmetric(horizontal: 8),
                  ),
                  onPressed: _selectedIps.isEmpty ? null : _clearSelection,
                  child: const Text('Limpar'),
                ),
              ],
            ),
          ],
        ),
        const SizedBox(height: 8),
        ConstrainedBox(
          constraints: BoxConstraints(
            maxHeight: MediaQuery.sizeOf(context).height * 0.45,
          ),
          child: NestedPanel(
            padding: EdgeInsets.zero,
            child: Material(
              type: MaterialType.transparency,
              clipBehavior: Clip.antiAlias,
              borderRadius: AppTheme.borderRadius,
              child: ListView.separated(
                shrinkWrap: true,
                itemCount: widget.hosts.length,
                separatorBuilder: (context, index) => const Divider(height: 1),
                itemBuilder: (context, index) {
                  final host = widget.hosts[index];
                  final selected = _selectedIps.contains(host.ipAddress);
                  final subtitleParts = <String>[
                    ?host.addressSubtitle,
                    ?host.systemOrVendorLabel,
                  ];
                  return CheckboxListTile(
                    dense: true,
                    controlAffinity: ListTileControlAffinity.leading,
                    value: selected,
                    onChanged: (checked) {
                      setState(() {
                        if (checked ?? false) {
                          _selectedIps.add(host.ipAddress);
                        } else {
                          _selectedIps.remove(host.ipAddress);
                        }
                      });
                    },
                    secondary: Icon(
                      deviceTypeIcon(host.deviceType ?? 'other'),
                      size: 20,
                      color: scheme.primary,
                    ),
                    title: Text(
                      host.bestName,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.textTheme.bodyMedium?.copyWith(
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    subtitle: subtitleParts.isNotEmpty
                        ? Text(
                            subtitleParts.join(' · '),
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: context.textTheme.labelSmall?.copyWith(
                              fontFamily: 'monospace',
                              color: scheme.onSurfaceVariant,
                            ),
                          )
                        : null,
                  );
                },
              ),
            ),
          ),
        ),
        const SizedBox(height: 16),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            TextButton(
              onPressed: widget.onCancel,
              child: const Text('Cancelar'),
            ),
            FilledButton.icon(
              onPressed: _selectedIps.isEmpty
                  ? null
                  : () => widget.onConfirm(Set<String>.from(_selectedIps)),
              icon: const Icon(Icons.playlist_add, size: 18),
              label: const Text('Adotar selecionados'),
            ),
          ],
        ),
      ],
    );
  }
}

class DiscoveryHistoryTab extends StatelessWidget {
  const DiscoveryHistoryTab({
    super.key,
    required this.runs,
    required this.onRefresh,
  });

  final List<DiscoveryRunModel> runs;
  final Future<void> Function() onRefresh;

  @override
  Widget build(BuildContext context) {
    return RefreshIndicator(
      onRefresh: onRefresh,
      child: runs.isEmpty
          ? ListView(
              children: const <Widget>[
                SizedBox(height: 32),
                EmptyStateView(
                  title: 'Nenhuma varredura registrada',
                  icon: Icons.history,
                ),
              ],
            )
          : ListView.separated(
              padding: const EdgeInsets.symmetric(vertical: 10),
              itemCount: runs.length,
              separatorBuilder: (context, index) => const SizedBox(height: 8),
              itemBuilder: (context, index) {
                final run = runs[index];
                return Card(
                  elevation: 2,
                  child: ListTile(
                    leading: StatusIndicator(
                      label: scanStatusPresentation(run.status).label,
                      tone: scanStatusPresentation(run.status).tone,
                      compact: true,
                    ),
                    title: Text(
                      '${run.networkName ?? 'Rede #${run.networkId}'}${run.cidr != null ? ' (${run.cidr})' : ''}',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(fontWeight: FontWeight.w700),
                    ),
                    subtitle: Text(
                      '${countNoun(run.devicesFound, 'host encontrado', 'hosts encontrados')} · '
                      'Iniciada: ${formatShortDateTime(run.startedAt)}'
                      '${run.error != null ? '\n${run.error}' : ''}',
                    ),
                    trailing: run.finishedAt != null
                        ? Text(formatTimeSpan(run.startedAt, run.finishedAt))
                        : null,
                  ),
                );
              },
            ),
    );
  }
}

class DiscoveryConflictsTab extends StatelessWidget {
  const DiscoveryConflictsTab({
    super.key,
    required this.conflicts,
    required this.onRefresh,
    this.error,
  });

  final List<NetworkConflictModel> conflicts;
  final String? error;
  final Future<void> Function() onRefresh;

  @override
  Widget build(BuildContext context) {
    return RefreshIndicator(
      onRefresh: onRefresh,
      child: error != null
          ? ListView(
              padding: const EdgeInsets.symmetric(vertical: 10),
              children: <Widget>[
                InlineErrorPanel(
                  message: 'Não foi possível verificar os conflitos: $error',
                  onRetry: onRefresh,
                ),
              ],
            )
          : conflicts.isEmpty
          ? ListView(
              children: const <Widget>[
                SizedBox(height: 32),
                EmptyStateView(
                  title: 'Nenhum conflito de IP ou MAC detectado',
                  icon: Icons.verified_user_outlined,
                  tone: SemanticTone.success,
                ),
              ],
            )
          : ListView.separated(
              padding: const EdgeInsets.symmetric(vertical: 10),
              itemCount: conflicts.length,
              separatorBuilder: (context, index) => const SizedBox(height: 8),
              itemBuilder: (context, index) {
                final c = conflicts[index];
                return Card(
                  elevation: 2,
                  child: ListTile(
                    leading: SemanticChip(
                      label: c.typeLabel,
                      tone: SemanticTone.error,
                      compact: true,
                    ),
                    title: Text(
                      c.ipAddress,
                      style: const TextStyle(
                        fontFamily: 'monospace',
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    subtitle: Text(
                      '${c.description}\nMACs: ${c.macAddresses.join(', ')}',
                    ),
                    isThreeLine: true,
                  ),
                );
              },
            ),
    );
  }
}
