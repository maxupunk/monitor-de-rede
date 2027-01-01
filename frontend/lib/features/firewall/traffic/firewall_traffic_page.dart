import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/utils/clipboard_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_canvas.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_charts.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_detail_panel.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_filter.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_layout.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_overflow_sheets.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_table.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_quick_block_popover.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Modos de exibição da aba de Tráfego (`/firewall/traffic`).
enum FirewallTrafficViewMode { map, table }

/// Janelas temporais disponíveis: `live` (100% SSE) e histórico sob demanda.
enum FirewallTrafficWindow {
  live('live', 'Ao vivo', null, null),
  h6('6h', '6h', Duration(hours: 6), '1m'),
  h24('24h', '24h', Duration(hours: 24), '1m'),
  d7('7d', '7d', Duration(days: 7), '1h'),
  d30('30d', '30d', Duration(days: 30), '1h');

  const FirewallTrafficWindow(
    this.id,
    this.label,
    this.duration,
    this.granularity,
  );

  final String id;
  final String label;
  final Duration? duration;
  final String? granularity;

  bool get isLive => this == live;
}

/// Página de monitoramento de tráfego ao vivo e histórico (`/firewall/traffic`).
///
/// - Adquire interesse SSE `firewall_traffic` em `initState()` e solta no
///   `dispose()` (zero polling, sem refetch HTTP no modo Ao vivo — AGENTS.md §9).
/// - Abre por padrão em **Tabela** no mobile (`< 600 px`) e em **Mapa** no
///   desktop (`>= 600 px`), com alternador explícito `Mapa | Tabela`.
class FirewallTrafficPage extends ConsumerStatefulWidget {
  const FirewallTrafficPage({super.key, this.initialFilterIp});

  final String? initialFilterIp;

  @override
  ConsumerState<FirewallTrafficPage> createState() =>
      _FirewallTrafficPageState();
}

class _FirewallTrafficPageState extends ConsumerState<FirewallTrafficPage> {
  final TextEditingController _searchCtrl = TextEditingController();
  VoidCallback? _releaseInterest;

  FirewallTrafficViewMode? _userSelectedMode;
  FirewallTrafficWindow _window = FirewallTrafficWindow.live;
  FirewallTrafficFilter _filter = FirewallTrafficFilter.empty;
  FirewallTrafficSort _sort = FirewallTrafficSort.rateDesc;
  bool _manualReduceMotion = false;

  String? _selectedFlowId;
  TrafficPositionedNode? _selectedNode;
  int? _activeTargetId;
  int? _lastLoadedHistoryTargetId;

  @override
  void initState() {
    super.initState();
    // Captura o release handle em initState; nunca chamar ref.read em dispose().
    _releaseInterest = ref
        .read(sseServiceProvider.notifier)
        .acquireInterest('firewall_traffic');
    final initialIp = widget.initialFilterIp?.trim();
    if (initialIp != null && initialIp.isNotEmpty) {
      _searchCtrl.text = initialIp;
      _filter = _filter.copyWith(query: initialIp);
    }
  }

  @override
  void didUpdateWidget(covariant FirewallTrafficPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    final nextIp = widget.initialFilterIp?.trim();
    if (nextIp != oldWidget.initialFilterIp?.trim() &&
        nextIp != null &&
        nextIp.isNotEmpty) {
      _searchCtrl.text = nextIp;
      setState(() => _filter = _filter.copyWith(query: nextIp));
    }
  }

  @override
  void dispose() {
    _releaseInterest?.call();
    _searchCtrl.dispose();
    super.dispose();
  }

  FirewallTrafficViewMode _resolveViewMode(BuildContext context) {
    if (_userSelectedMode != null) return _userSelectedMode!;
    final isCompact = MediaQuery.sizeOf(context).width < 600;
    return isCompact
        ? FirewallTrafficViewMode.table
        : FirewallTrafficViewMode.map;
  }

  Future<void> _selectWindow(int targetId, FirewallTrafficWindow next) async {
    setState(() {
      _window = next;
      _selectedFlowId = null;
      _selectedNode = null;
    });
    if (next.isLive || next.duration == null || next.granularity == null) {
      return;
    }
    _lastLoadedHistoryTargetId = targetId;
    final now = DateTime.now().toUtc();
    final from = now.subtract(next.duration!);
    await Future.wait<void>(<Future<void>>[
      ref
          .read(firewallTrafficProvider.notifier)
          .fetchHistory(
            targetId,
            from: from.toIso8601String(),
            to: now.toIso8601String(),
            granularity: next.granularity!,
          ),
      ref.read(firewallTrafficProvider.notifier).fetchTop(targetId),
    ]);
  }

  void _applyIpFilter(String ip) {
    _searchCtrl.text = ip;
    setState(() {
      _filter = _filter.copyWith(query: ip);
      _selectedFlowId = null;
      _selectedNode = null;
    });
  }

  void _clearAllFilters() {
    _searchCtrl.clear();
    setState(() => _filter = FirewallTrafficFilter.empty);
  }

  Future<void> _openQuickBlock(
    FirewallTargetSummary target,
    FirewallTrafficFlow flow,
  ) async {
    final isEgress = isTrafficFlowEgress(flow);
    final targetIp = quickBlockTargetIpForFlow(flow);
    final threatsNotifier = ref.read(firewallThreatsProvider.notifier);
    final result = await showFirewallQuickBlockSheet(
      context: context,
      targetId: target.id,
      targetName: target.name,
      initialCidr: targetIp,
      initialDirection: isEgress ? 'egress' : 'ingress',
      initialReason:
          'Bloqueio via Mapa de Tráfego (${verdictLabel(flow.verdict)})',
    );
    if (!mounted || result == null || !result.ok) return;
    final blockId = result.createdBlock?.id;
    final blockedCidr = result.createdBlock?.cidr ?? targetIp;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text('IP $blockedCidr bloqueado em ${target.name}.'),
        action: blockId != null
            ? SnackBarAction(
                label: 'Desfazer',
                onPressed: () {
                  threatsNotifier.revokeQuickBlock(target.id, blockId);
                },
              )
            : null,
      ),
    );
  }

  void _openAllowPortWizard(
    FirewallTargetSummary target,
    FirewallTrafficFlow flow,
  ) {
    final router = GoRouter.maybeOf(context);
    final port = flow.dstPort;
    final query = port != null
        ? 'target=${target.id}&wizard=allow-port&port=$port&proto=${flow.proto}'
        : 'target=${target.id}&wizard=allow-port';
    router?.go('/firewall/rules?$query');
  }

  void _handleSelectFlow(
    BuildContext context,
    FirewallTargetSummary target,
    CanonicalRuleset? ruleset,
    bool canManageFirewall,
    FirewallTrafficFlow flow,
  ) {
    final isWide = MediaQuery.sizeOf(context).width >= 1100;
    if (isWide) {
      setState(() {
        _selectedFlowId = flow.id;
        _selectedNode = null;
      });
      return;
    }
    showAdaptiveFormSheet<void>(
      context: context,
      title: 'Detalhe do fluxo',
      subtitle: '${flow.srcIp} → ${flow.dstIp}',
      maxWidth: 560,
      builder: (sheetCtx) => FirewallTrafficDetailPanel(
        target: target,
        ruleset: ruleset,
        canManageFirewall: canManageFirewall,
        flow: flow,
        onFilterIp: (ip) {
          Navigator.of(sheetCtx).pop();
          _applyIpFilter(ip);
        },
        onQuickBlock: (f) {
          Navigator.of(sheetCtx).pop();
          _openQuickBlock(target, f);
        },
        onAllowPort: (f) {
          Navigator.of(sheetCtx).pop();
          _openAllowPortWizard(target, f);
        },
      ),
    );
  }

  void _handleSelectNode(
    BuildContext context,
    FirewallTargetSummary target,
    CanonicalRuleset? ruleset,
    bool canManageFirewall,
    TrafficPositionedNode node,
    List<FirewallTrafficFlow> allFlows,
  ) {
    final related = allFlows
        .where((f) => doesFlowMatchTrafficNode(f, node))
        .toList(growable: false);

    final isWide = MediaQuery.sizeOf(context).width >= 1100;
    if (isWide) {
      setState(() {
        _selectedNode = node;
        _selectedFlowId = null;
      });
      return;
    }
    showAdaptiveFormSheet<void>(
      context: context,
      title: node.label,
      subtitle: node.column.title,
      maxWidth: 560,
      builder: (sheetCtx) => FirewallTrafficDetailPanel(
        target: target,
        ruleset: ruleset,
        canManageFirewall: canManageFirewall,
        node: node,
        nodeFlows: related,
        onFilterIp: (ip) {
          Navigator.of(sheetCtx).pop();
          _applyIpFilter(ip);
        },
        onSelectFlow: (f) {
          Navigator.of(sheetCtx).pop();
          _handleSelectFlow(context, target, ruleset, canManageFirewall, f);
        },
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final targetsState = ref.watch(firewallTargetsProvider);
    final target = targetsState.resolveSingleTarget();
    final auth = ref.watch(authProvider);
    final canManageFirewall = auth.user?.role == UserRole.admin;
    final sseState = ref.watch(sseServiceProvider);

    if (target == null) {
      return EmptyStateView(
        title: 'Nenhum alvo de firewall disponível',
        description:
            'Adicione um servidor Linux (Debian), roteador OpenWrt ou '
            'MikroTik na Visão Geral para acompanhar o tráfego em tempo real.',
        icon: Icons.hub_outlined,
        action: FilledButton.icon(
          onPressed: () => GoRouter.maybeOf(context)?.go('/firewall'),
          icon: const Icon(Icons.dashboard_outlined, size: 18),
          label: const Text('Ir para Visão Geral'),
        ),
      );
    }

    // Limpa seleção de nó/fluxo ao trocar de alvo para não exibir detalhe do alvo anterior.
    final targetChanged =
        _activeTargetId != null && _activeTargetId != target.id;
    _activeTargetId = target.id;
    if (targetChanged && (_selectedFlowId != null || _selectedNode != null)) {
      _selectedFlowId = null;
      _selectedNode = null;
    }

    // Recarrega histórico se o alvo mudou enquanto o usuário estava em janela histórica.
    if (!_window.isLive && _lastLoadedHistoryTargetId != target.id) {
      _lastLoadedHistoryTargetId = target.id;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) _selectWindow(target.id, _window);
      });
    }

    final trafficState = ref.watch(
      firewallTrafficProvider.select((s) => s.forTarget(target.id)),
    );
    final ruleset = ref.watch(
      firewallRulesetProvider.select((s) => s.forTarget(target.id).effective),
    );
    final snapshot = trafficState.snapshot;
    final viewMode = _resolveViewMode(context);

    final filteredFlows = snapshot == null
        ? const <FirewallTrafficFlow>[]
        : filterTrafficFlows(snapshot.flows, _filter, ruleset: ruleset);
    final sortedFlows = sortTrafficFlows(filteredFlows, _sort);

    FirewallTrafficFlow? selectedFlow;
    if (_selectedFlowId != null && snapshot != null) {
      for (final f in snapshot.flows) {
        if (f.id == _selectedFlowId) {
          selectedFlow = f;
          break;
        }
      }
    }

    final zones = snapshot == null
        ? const <String>[]
        : extractTrafficZones(snapshot);

    final geoipAvailable = ref.watch(
      firewallThreatsProvider.select((s) => s.geoipStatus.available),
    );
    final showGeoIpAttribution =
        (snapshot != null && snapshot.capabilities.geoip) ||
        trafficState.topEntries.any(
          (e) =>
              (e.country != null && e.country!.isNotEmpty) ||
              e.asn != null ||
              (e.asnOrg != null && e.asnOrg!.isNotEmpty),
        ) ||
        geoipAvailable;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        _TrafficControlsBar(
          target: target,
          snapshot: snapshot,
          trafficState: trafficState,
          sseConnected: sseState.isConnected,
          viewMode: viewMode,
          window: _window,
          manualReduceMotion: _manualReduceMotion,
          onViewModeChanged: (m) => setState(() => _userSelectedMode = m),
          onWindowChanged: (w) => _selectWindow(target.id, w),
          onTogglePause: () =>
              ref.read(firewallTrafficProvider.notifier).togglePause(target.id),
          onToggleReduceMotion: () =>
              setState(() => _manualReduceMotion = !_manualReduceMotion),
        ),
        const SizedBox(height: 12),
        if (snapshot != null) ...<Widget>[
          _TrafficKpiStrip(snapshot: snapshot),
          const SizedBox(height: 12),
          ..._buildContextNotices(context, target, snapshot),
        ],
        if (_window.isLive) ...<Widget>[
          _buildLiveContent(
            context: context,
            target: target,
            snapshot: snapshot,
            trafficState: trafficState,
            ruleset: ruleset,
            canManageFirewall: canManageFirewall,
            viewMode: viewMode,
            filteredFlows: filteredFlows,
            sortedFlows: sortedFlows,
            selectedFlow: selectedFlow,
            zones: zones,
          ),
        ] else ...<Widget>[_buildHistoryContent(context, target, trafficState)],
        if (showGeoIpAttribution) ...<Widget>[
          const SizedBox(height: 12),
          const _DbIpAttributionFooter(),
        ],
      ],
    );
  }

  List<Widget> _buildContextNotices(
    BuildContext context,
    FirewallTargetSummary target,
    FirewallTrafficSnapshot snapshot,
  ) {
    final notices = <Widget>[];
    if (snapshot.totals.estimatedBytes) {
      notices.add(
        const NestedPanel(
          tone: SemanticTone.info,
          padding: EdgeInsets.symmetric(horizontal: 12, vertical: 8),
          child: Row(
            children: <Widget>[
              Icon(Icons.info_outline, size: 18),
              SizedBox(width: 8),
              Expanded(
                child: Text(
                  'Contadores de bytes do conntrack desativados neste host '
                  '(nf_conntrack_acct=0) — larguras e proporções baseadas em pacotes/s.',
                ),
              ),
            ],
          ),
        ),
      );
    }
    if (snapshot.capabilities.fasttrackActive) {
      final hint = snapshot.capabilities.trafficFlow
          ? 'Traffic Flow ativo compensa a contabilização.'
          : 'Ative o Traffic Flow (NetFlow/IPFIX) para contabilização completa.';
      notices.add(
        NestedPanel(
          tone: SemanticTone.warning,
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
          child: Row(
            children: <Widget>[
              const Icon(Icons.bolt_outlined, size: 18),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  'FastTrack ativo neste RouterOS: conexões aceleradas podem '
                  'não incrementar contadores de filtro. $hint',
                ),
              ),
            ],
          ),
        ),
      );
    }
    if (!snapshot.capabilities.syslogDrops && snapshot.totals.blockedPps == 0) {
      notices.add(
        const NestedPanel(
          tone: SemanticTone.info,
          padding: EdgeInsets.symmetric(horizontal: 12, vertical: 8),
          child: Row(
            children: <Widget>[
              Icon(Icons.article_outlined, size: 18),
              SizedBox(width: 8),
              Expanded(
                child: Text(
                  'Logs de bloqueio (syslog) ainda não detectados neste alvo — '
                  'habilite o registro de log nas regras de bloqueio para ver '
                  'drops em tempo real na barreira.',
                ),
              ),
            ],
          ),
        ),
      );
    }
    if (notices.isEmpty) return const <Widget>[];
    return <Widget>[
      for (var i = 0; i < notices.length; i++) ...<Widget>[
        if (i > 0) const SizedBox(height: 8),
        notices[i],
      ],
      const SizedBox(height: 12),
    ];
  }

  Widget _buildLiveContent({
    required BuildContext context,
    required FirewallTargetSummary target,
    required FirewallTrafficSnapshot? snapshot,
    required FirewallTrafficTargetState trafficState,
    required CanonicalRuleset? ruleset,
    required bool canManageFirewall,
    required FirewallTrafficViewMode viewMode,
    required List<FirewallTrafficFlow> filteredFlows,
    required List<FirewallTrafficFlow> sortedFlows,
    required FirewallTrafficFlow? selectedFlow,
    required List<String> zones,
  }) {
    if (snapshot == null) {
      return SectionCard(
        title: 'Tráfego ao vivo · ${target.name}',
        subtitle: 'Aguardando snapshot inicial pelo barramento SSE',
        icon: Icons.hub_outlined,
        child: const LoadingStateView(
          message: 'Aguardando primeiro snapshot SSE do firewall...',
        ),
      );
    }

    final allowCount = snapshot.flows.where((f) => f.verdict == 'allow').length;
    final natCount = snapshot.flows.where((f) => f.isNat).length;
    final blockedCount = snapshot.flows.where((f) => f.isBlocked).length;

    final activeChips = <ActiveFilterChipData>[
      if (_filter.zone != 'all')
        ActiveFilterChipData(
          label: 'Zona: ${_filter.zone.toUpperCase()}',
          icon: Icons.lan_outlined,
          onDeleted: () =>
              setState(() => _filter = _filter.copyWith(zone: 'all')),
        ),
      if (_filter.proto != 'all')
        ActiveFilterChipData(
          label: 'Proto: ${_filter.proto.toUpperCase()}',
          icon: Icons.code,
          onDeleted: () =>
              setState(() => _filter = _filter.copyWith(proto: 'all')),
        ),
    ];

    final filterBar = UnifiedFilterBar(
      searchController: _searchCtrl,
      searchHint: 'Buscar IP, porta, país, ASN ou regra...',
      onSearchChanged: (v) =>
          setState(() => _filter = _filter.copyWith(query: v)),
      activeFilterCount: _filter.secondaryFilterCount,
      filterSheetTitle: 'Filtros de tráfego',
      filterSheetSubtitle: 'Filtre por zona de rede ou protocolo',
      filterSheetBuilder: (sheetCtx, setSheetState) {
        final zoneValue = zones.contains(_filter.zone) ? _filter.zone : 'all';
        return Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          mainAxisSize: MainAxisSize.min,
          children: <Widget>[
            AppDropdownFormField<String>(
              key: ValueKey<String>('zone-$zoneValue-${zones.length}'),
              initialValue: zoneValue,
              decoration: const InputDecoration(labelText: 'Zona'),
              items: <DropdownMenuItem<String>>[
                const DropdownMenuItem<String>(
                  value: 'all',
                  child: Text('Todas as zonas'),
                ),
                for (final z in zones)
                  DropdownMenuItem<String>(
                    value: z,
                    child: Text(z.toUpperCase()),
                  ),
              ],
              onChanged: (next) {
                if (next == null) return;
                setState(() => _filter = _filter.copyWith(zone: next));
                setSheetState(() {});
              },
            ),
            const SizedBox(height: 12),
            AppDropdownFormField<String>(
              key: ValueKey<String>('proto-${_filter.proto}'),
              initialValue: _filter.proto,
              decoration: const InputDecoration(labelText: 'Protocolo'),
              items: const <DropdownMenuItem<String>>[
                DropdownMenuItem<String>(value: 'all', child: Text('Todos')),
                DropdownMenuItem<String>(value: 'tcp', child: Text('TCP')),
                DropdownMenuItem<String>(value: 'udp', child: Text('UDP')),
                DropdownMenuItem<String>(value: 'icmp', child: Text('ICMP')),
              ],
              onChanged: (next) {
                if (next == null) return;
                setState(() => _filter = _filter.copyWith(proto: next));
                setSheetState(() {});
              },
            ),
          ],
        );
      },
      onClearFilters: () =>
          setState(() => _filter = _filter.copyWith(zone: 'all', proto: 'all')),
      onClearAll: _clearAllFilters,
      sortOptions: viewMode == FirewallTrafficViewMode.table
          ? <FilterSortOption>[
              for (final s in FirewallTrafficSort.values)
                FilterSortOption(value: s.id, label: s.label),
            ]
          : const <FilterSortOption>[],
      activeSort: _sort.id,
      onSortChanged: (val) =>
          setState(() => _sort = FirewallTrafficSort.fromId(val)),
      quickChips: <Widget>[
        FilterChip(
          label: Text('Todos (${snapshot.flows.length})'),
          selected: _filter.verdict == 'all',
          onSelected: (_) =>
              setState(() => _filter = _filter.copyWith(verdict: 'all')),
        ),
        FilterChip(
          label: Text('Aceitos ($allowCount)'),
          selected: _filter.verdict == 'allow',
          onSelected: (_) =>
              setState(() => _filter = _filter.copyWith(verdict: 'allow')),
        ),
        FilterChip(
          label: Text('NAT ($natCount)'),
          selected: _filter.verdict == 'nat',
          onSelected: (_) =>
              setState(() => _filter = _filter.copyWith(verdict: 'nat')),
        ),
        FilterChip(
          label: Text('Bloqueados ($blockedCount)'),
          selected: _filter.verdict == 'blocked',
          onSelected: (_) =>
              setState(() => _filter = _filter.copyWith(verdict: 'blocked')),
        ),
      ],
      activeChips: activeChips,
    );

    final isWide = MediaQuery.sizeOf(context).width >= 1100;
    final hasSideDetail =
        isWide && (selectedFlow != null || _selectedNode != null);

    final mainVisual = filteredFlows.isEmpty
        ? EmptyStateView(
            title: _filter.isDefault
                ? 'Sem fluxos ativos nesta janela'
                : 'Nenhum fluxo corresponde aos filtros',
            description: _filter.isDefault
                ? 'Assim que novas conexões ou bloqueios chegarem pelo SSE, '
                      'eles aparecerão automaticamente aqui.'
                : 'Ajuste a busca ou remova filtros para voltar a ver os fluxos.',
            icon: Icons.filter_alt_off_outlined,
            action: _filter.isDefault
                ? null
                : FilledButton.tonalIcon(
                    onPressed: _clearAllFilters,
                    icon: const Icon(Icons.clear_all, size: 18),
                    label: const Text('Limpar filtros'),
                  ),
          )
        : viewMode == FirewallTrafficViewMode.map
        ? FirewallTrafficCanvas(
            snapshot: snapshot,
            visibleFlows: filteredFlows,
            recentThreats: trafficState.recentThreats,
            selectedFlowId: _selectedFlowId,
            selectedNodeId: _selectedNode?.id,
            paused: trafficState.paused,
            manualReduceMotion: _manualReduceMotion,
            onSelectFlow: (f) => _handleSelectFlow(
              context,
              target,
              ruleset,
              canManageFirewall,
              f,
            ),
            onSelectNode: (n) => _handleSelectNode(
              context,
              target,
              ruleset,
              canManageFirewall,
              n,
              filteredFlows,
            ),
            onClearSelection: () => setState(() {
              _selectedFlowId = null;
              _selectedNode = null;
            }),
            onTogglePause: () => ref
                .read(firewallTrafficProvider.notifier)
                .togglePause(target.id),
          )
        : FirewallTrafficTable(
            flows: sortedFlows,
            ruleset: ruleset,
            estimatedBytes: snapshot.totals.estimatedBytes,
            canBlock:
                canManageFirewall &&
                target.isOnline &&
                target.canApply &&
                target.capabilities.supportsDynamicQuickBlock,
            selectedFlowId: _selectedFlowId,
            onSelectFlow: (f) => _handleSelectFlow(
              context,
              target,
              ruleset,
              canManageFirewall,
              f,
            ),
            onQuickBlock: (f) => _openQuickBlock(target, f),
          );

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        SectionCard(
          title: viewMode == FirewallTrafficViewMode.map
              ? 'Fluxo de tráfego em 4 colunas'
              : 'Tabela de fluxos ao vivo',
          subtitle:
              'Origens → Borda (${target.name}) → Zonas → Destinos · Top ${snapshot.flows.length} fluxos',
          icon: viewMode == FirewallTrafficViewMode.map
              ? Icons.hub_outlined
              : Icons.table_rows_outlined,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            mainAxisSize: MainAxisSize.min,
            children: <Widget>[
              filterBar,
              const SizedBox(height: 12),
              if (hasSideDetail)
                Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Expanded(child: mainVisual),
                    const SizedBox(width: 12),
                    SizedBox(
                      width: 340,
                      child: FirewallTrafficDetailPanel(
                        target: target,
                        ruleset: ruleset,
                        canManageFirewall: canManageFirewall,
                        flow: selectedFlow,
                        node: _selectedNode,
                        nodeFlows: _selectedNode == null
                            ? const <FirewallTrafficFlow>[]
                            : filteredFlows
                                  .where(
                                    (f) => doesFlowMatchTrafficNode(
                                      f,
                                      _selectedNode!,
                                    ),
                                  )
                                  .toList(growable: false),
                        onClose: () => setState(() {
                          _selectedFlowId = null;
                          _selectedNode = null;
                        }),
                        onFilterIp: _applyIpFilter,
                        onQuickBlock: (f) => _openQuickBlock(target, f),
                        onAllowPort: (f) => _openAllowPortWizard(target, f),
                        onSelectFlow: (f) => setState(() {
                          _selectedFlowId = f.id;
                          _selectedNode = null;
                        }),
                      ),
                    ),
                  ],
                )
              else
                mainVisual,
              const SizedBox(height: 12),
              FirewallTrafficOverflowBar(
                overflow: snapshot.overflow,
                onOpenConnections: () => showFirewallConnectionsSheet(
                  context: context,
                  targetId: target.id,
                  targetName: target.name,
                  initialFilter: _filter,
                  onSelectFlow: (f) => _handleSelectFlow(
                    context,
                    target,
                    ruleset,
                    canManageFirewall,
                    f,
                  ),
                ),
                onOpenTopTalkers: () => showFirewallTopTalkersSheet(
                  context: context,
                  targetId: target.id,
                  targetName: target.name,
                ),
                onOpenRuleHits: () => showFirewallRuleHitsSheet(
                  context: context,
                  targetId: target.id,
                  targetName: target.name,
                  ruleset: ruleset,
                ),
              ),
            ],
          ),
        ),
        const SizedBox(height: 12),
        FirewallTrafficChartsRow(
          points: snapshot.series,
          windowLabel: 'Série ao vivo (últimos 60 s)',
        ),
      ],
    );
  }

  Widget _buildHistoryContent(
    BuildContext context,
    FirewallTargetSummary target,
    FirewallTrafficTargetState trafficState,
  ) {
    final points =
        trafficState.history?.points ?? const <FirewallTrafficPoint>[];
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        if (trafficState.error != null) ...<Widget>[
          InlineErrorPanel(
            message: trafficState.error!,
            onRetry: () => _selectWindow(target.id, _window),
          ),
          const SizedBox(height: 12),
        ],
        FirewallTrafficChartsRow(
          points: points,
          windowLabel: 'Histórico ${_window.label}',
          loading: trafficState.loadingHistory,
        ),
        const SizedBox(height: 12),
        SectionCard(
          title: 'Principais origens (15 min)',
          subtitle: 'Consulta sob demanda',
          icon: Icons.leaderboard_outlined,
          child: trafficState.loadingTop
              ? const LoadingStateView(message: 'Carregando ranking...')
              : trafficState.topEntries.isEmpty
              ? const EmptyStateView(
                  title: 'Sem dados no ranking recente',
                  icon: Icons.leaderboard_outlined,
                )
              : Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  mainAxisSize: MainAxisSize.min,
                  children: <Widget>[
                    for (final entry in trafficState.topEntries.take(10))
                      ListTile(
                        dense: true,
                        contentPadding: EdgeInsets.zero,
                        title: Text(
                          entry.label,
                          style: const TextStyle(
                            fontFamily: 'monospace',
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                        subtitle: Text(
                          <String>[
                            if (entry.country != null) entry.country!,
                            if (entry.asnOrg != null &&
                                entry.asnOrg!.isNotEmpty)
                              entry.asnOrg!,
                            '${formatCompactCount(entry.conns)} con.',
                          ].join(' · '),
                        ),
                        trailing: Text(
                          entry.bps > 0
                              ? formatBps(entry.bps, fractionDigits: 1)
                              : formatBytes(entry.bytes, fractionDigits: 1),
                          style: context.textTheme.labelLarge?.copyWith(
                            fontWeight: FontWeight.w800,
                          ),
                        ),
                      ),
                  ],
                ),
        ),
      ],
    );
  }
}

class _TrafficControlsBar extends StatelessWidget {
  const _TrafficControlsBar({
    required this.target,
    required this.snapshot,
    required this.trafficState,
    required this.sseConnected,
    required this.viewMode,
    required this.window,
    required this.manualReduceMotion,
    required this.onViewModeChanged,
    required this.onWindowChanged,
    required this.onTogglePause,
    required this.onToggleReduceMotion,
  });

  final FirewallTargetSummary target;
  final FirewallTrafficSnapshot? snapshot;
  final FirewallTrafficTargetState trafficState;
  final bool sseConnected;
  final FirewallTrafficViewMode viewMode;
  final FirewallTrafficWindow window;
  final bool manualReduceMotion;
  final ValueChanged<FirewallTrafficViewMode> onViewModeChanged;
  final ValueChanged<FirewallTrafficWindow> onWindowChanged;
  final VoidCallback onTogglePause;
  final VoidCallback onToggleReduceMotion;

  @override
  Widget build(BuildContext context) {
    final sourceChip = !target.isOnline
        ? SemanticChip(
            label:
                'Último dado${snapshot?.collectedAt != null ? ' · ${formatRelativeTime(DateTime.tryParse(snapshot!.collectedAt!))}' : ''}',
            tone: SemanticTone.warning,
            icon: Icons.history,
            compact: true,
          )
        : !sseConnected
        ? const SemanticChip(
            label: 'Reconectando SSE...',
            tone: SemanticTone.warning,
            icon: Icons.sync,
            compact: true,
          )
        : snapshot != null
        ? SemanticChip(
            label: describeTrafficSource(snapshot!),
            tone: SemanticTone.success,
            icon: Icons.sensors,
            compact: true,
          )
        : const SemanticChip(
            label: 'Conectado · aguardando frame',
            tone: SemanticTone.info,
            icon: Icons.sensors,
            compact: true,
          );

    return Wrap(
      spacing: 10,
      runSpacing: 8,
      alignment: WrapAlignment.spaceBetween,
      crossAxisAlignment: WrapCrossAlignment.center,
      children: <Widget>[
        Wrap(
          spacing: 8,
          runSpacing: 8,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: <Widget>[
            SegmentedButton<FirewallTrafficViewMode>(
              key: const ValueKey<String>('firewall-traffic-view-mode'),
              showSelectedIcon: false,
              selected: <FirewallTrafficViewMode>{viewMode},
              onSelectionChanged: (sel) => onViewModeChanged(sel.first),
              segments: const <ButtonSegment<FirewallTrafficViewMode>>[
                ButtonSegment<FirewallTrafficViewMode>(
                  value: FirewallTrafficViewMode.map,
                  icon: Icon(Icons.hub_outlined, size: 17),
                  label: Text('Mapa'),
                ),
                ButtonSegment<FirewallTrafficViewMode>(
                  value: FirewallTrafficViewMode.table,
                  icon: Icon(Icons.table_rows_outlined, size: 17),
                  label: Text('Tabela'),
                ),
              ],
            ),
            SegmentedButton<FirewallTrafficWindow>(
              showSelectedIcon: false,
              selected: <FirewallTrafficWindow>{window},
              onSelectionChanged: (sel) => onWindowChanged(sel.first),
              segments: <ButtonSegment<FirewallTrafficWindow>>[
                for (final w in FirewallTrafficWindow.values)
                  ButtonSegment<FirewallTrafficWindow>(
                    value: w,
                    label: Text(w.label),
                  ),
              ],
            ),
          ],
        ),
        Wrap(
          spacing: 8,
          runSpacing: 6,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: <Widget>[
            sourceChip,
            if (window.isLive)
              FilledButton.tonalIcon(
                key: const ValueKey<String>('firewall-traffic-pause-btn'),
                onPressed: onTogglePause,
                icon: Icon(
                  trafficState.paused ? Icons.play_arrow : Icons.pause,
                  size: 18,
                ),
                label: Text(
                  trafficState.paused
                      ? (trafficState.bufferedFramesCount > 0
                            ? 'Retomar (${trafficState.bufferedFramesCount} retidas)'
                            : 'Retomar')
                      : 'Pausar',
                ),
              ),
            if (window.isLive && viewMode == FirewallTrafficViewMode.map)
              IconButton.outlined(
                tooltip: manualReduceMotion
                    ? 'Ativar animação de partículas'
                    : 'Reduzir movimento das partículas',
                onPressed: onToggleReduceMotion,
                icon: Icon(
                  manualReduceMotion
                      ? Icons.motion_photos_on_outlined
                      : Icons.motion_photos_off_outlined,
                  size: 18,
                ),
              ),
          ],
        ),
      ],
    );
  }
}

class _TrafficKpiStrip extends StatelessWidget {
  const _TrafficKpiStrip({required this.snapshot});

  final FirewallTrafficSnapshot snapshot;

  @override
  Widget build(BuildContext context) {
    final t = snapshot.totals;
    return ResponsiveGrid(
      xs: 2,
      sm: 2,
      md: 4,
      lg: 4,
      xl: 4,
      children: <Widget>[
        KpiCard(
          label: 'Vazão aceita',
          value: t.estimatedBytes
              ? formatPps(t.allowedPps, fractionDigits: 1)
              : formatBps(t.allowedBps, fractionDigits: 1),
          subtitle: t.estimatedBytes
              ? 'Bytes estimados (pps)'
              : formatPps(t.allowedPps, fractionDigits: 0),
          icon: Icons.swap_horiz,
          tone: SemanticTone.success,
        ),
        KpiCard(
          label: 'Bloqueados',
          value: formatPps(t.blockedPps, fractionDigits: 1),
          subtitle: t.blockedPps > 0 ? 'Barrados na borda' : 'Sem bloqueios',
          icon: Icons.block,
          tone: t.blockedPps > 0 ? SemanticTone.error : SemanticTone.secondary,
        ),
        KpiCard(
          label: 'Conexões ativas',
          value: formatCompactCount(t.activeConns),
          subtitle: t.conntrackUsagePct != null
              ? 'Conntrack ${formatPercent(t.conntrackUsagePct)}'
              : 'Janela ${(snapshot.windowMs / 1000).round()} s',
          icon: Icons.hub_outlined,
          tone: SemanticTone.info,
        ),
        KpiCard(
          label: 'Fluxos visíveis',
          value: '${snapshot.flows.length}',
          subtitle: snapshot.overflow.hasOverflow
              ? '+${formatCompactCount(snapshot.overflow.otherFlowsCount)} em overflow'
              : 'Todos exibidos',
          icon: Icons.layers_outlined,
          tone: SemanticTone.primary,
        ),
      ],
    );
  }
}

/// Atribuição obrigatória da base DB-IP Lite (CC BY 4.0) quando GeoIP está ativo.
class _DbIpAttributionFooter extends StatelessWidget {
  const _DbIpAttributionFooter();

  static const String _attributionUrl = 'https://db-ip.com';

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    return Align(
      alignment: Alignment.centerRight,
      child: Wrap(
        spacing: 8,
        runSpacing: 4,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: <Widget>[
          Icon(Icons.public, size: 14, color: scheme.onSurfaceVariant),
          Text(
            'IP Geolocation by DB-IP (CC BY 4.0)',
            style: context.textTheme.labelSmall?.copyWith(
              color: scheme.onSurfaceVariant,
              fontWeight: FontWeight.w600,
            ),
          ),
          TextButton(
            onPressed: () => copyToClipboardWithFeedback(
              context,
              _attributionUrl,
              message: 'Link da atribuição DB-IP copiado ($_attributionUrl).',
            ),
            style: TextButton.styleFrom(
              visualDensity: VisualDensity.compact,
              padding: const EdgeInsets.symmetric(horizontal: 6),
              minimumSize: const Size(0, 28),
            ),
            child: const Text('db-ip.com'),
          ),
        ],
      ),
    );
  }
}
