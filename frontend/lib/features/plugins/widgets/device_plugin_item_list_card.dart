import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/mdi_icons.dart';
import 'package:netmonitor_app/core/utils/plugin_presentation.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/providers/plugins_provider.dart';
import 'package:netmonitor_app/features/plugins/utils/device_item_list_logic.dart';
import 'package:netmonitor_app/features/plugins/utils/fleet_items_logic.dart';
import 'package:netmonitor_app/features/plugins/widgets/device_plugin_installed_section.dart';
import 'package:netmonitor_app/shared/device_access/device_access.dart'
    hide CredentialView;
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Callback para abrir uma ação do plugin com valores iniciais pré-preenchidos.
typedef PluginActionWithParamsRunner =
    Future<void> Function(
      PluginSummary plugin,
      PluginAction action, {
      Map<String, dynamic>? initialValues,
      String? titleOverride,
    });

/// Interface interativa de lista declarativa para plugins de dispositivo
/// (ex.: DHCP e IPs fixos no OpenWrt, Gerenciador de pacotes).
///
/// Características:
/// - Leitura sob demanda na abertura + botão Atualizar (zero polling, AGENTS.md §9);
/// - Atualização automática via SSE ao concluir uma escrita do mesmo plugin;
/// - Busca instantânea, filtros rápidos, resumo de status e cópia de IP/MAC;
/// - Layout responsivo: tabela limpa em desktop e cards ricos em telas compactas;
/// - Cores e superfícies padronizadas com `SemanticTone.plugin` (AGENTS.md §12).
class DevicePluginItemListCard extends ConsumerStatefulWidget {
  const DevicePluginItemListCard({
    super.key,
    required this.deviceId,
    required this.plugin,
    required this.listSpec,
    required this.isAdmin,
    required this.onOpenAction,
    required this.onActiveRunChanged,
    required this.runPluginOp,
  });

  final int deviceId;
  final PluginSummary plugin;
  final PluginItemListSpec listSpec;
  final bool isAdmin;
  final PluginActionWithParamsRunner onOpenAction;
  final ValueChanged<int> onActiveRunChanged;
  final DevicePluginOpRunner runPluginOp;

  @override
  ConsumerState<DevicePluginItemListCard> createState() =>
      _DevicePluginItemListCardState();
}

class _DevicePluginItemListCardState
    extends ConsumerState<DevicePluginItemListCard> {
  final TextEditingController _searchController = TextEditingController();
  String _query = '';
  String _selectedFilter = 'all';
  bool _refreshing = false;
  int? _lastRefreshedAfterWriteRunId;

  String get _sourceActionName => widget.listSpec.sourceAction ?? '';

  PluginAction? get _sourceAction =>
      widget.plugin.actionByName(_sourceActionName);

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _ensureInitialLoad();
    });
  }

  @override
  void didUpdateWidget(covariant DevicePluginItemListCard oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.plugin.id != widget.plugin.id ||
        oldWidget.deviceId != widget.deviceId) {
      _searchController.clear();
      _query = '';
      _selectedFilter = 'all';
      _lastRefreshedAfterWriteRunId = null;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) _ensureInitialLoad();
      });
    }
  }

  @override
  void dispose() {
    _searchController.dispose();
    super.dispose();
  }

  void _ensureInitialLoad() {
    // Ler o equipamento é do administrador: aos outros, só o que já foi lido.
    if (!widget.isAdmin ||
        _sourceActionName.isEmpty ||
        widget.plugin.status != 'active') {
      return;
    }
    final view = ref.read(pluginsProvider).deviceViews[widget.deviceId];
    final runs = view?.runs ?? const <PluginRunView>[];
    final hasRunning =
        runningRunForAction(
          runs,
          pluginId: widget.plugin.id,
          actionName: _sourceActionName,
        ) !=
        null;
    final hasSucceeded =
        latestSucceededRunForAction(
          runs,
          pluginId: widget.plugin.id,
          actionName: _sourceActionName,
        ) !=
        null;
    if (!hasRunning && !hasSucceeded) {
      _refreshList();
    }
  }

  Future<void> _refreshList({bool sendServerQuery = false}) async {
    if (_refreshing || !widget.isAdmin || _sourceActionName.isEmpty) return;
    setState(() => _refreshing = true);
    try {
      final params = <String, dynamic>{};
      final searchParam = widget.listSpec.searchParam;
      if (sendServerQuery &&
          searchParam != null &&
          searchParam.isNotEmpty &&
          _query.trim().isNotEmpty) {
        params[searchParam] = _query.trim();
      }
      await widget.runPluginOp(() async {
        final runId = await withDeviceAccess<int>(
          context: context,
          ref: ref,
          actionLabel: _sourceAction?.title ?? widget.listSpec.title,
          action: () => ref
              .read(pluginsProvider.notifier)
              .runAction(
                deviceId: widget.deviceId,
                pluginId: widget.plugin.id,
                action: _sourceActionName,
                params: params,
              ),
        );
        if (runId != null && mounted) {
          widget.onActiveRunChanged(runId);
        }
      });
    } finally {
      if (mounted) setState(() => _refreshing = false);
    }
  }

  Future<void> _handleItemAction(
    PluginItemAction itemAction,
    Map<String, dynamic> item, {
    bool forceForm = false,
  }) async {
    final action = widget.plugin.actionByName(itemAction.action);
    if (action == null) return;
    final mapped = paramsFromItem(itemAction, item);
    final label = itemAction.title ?? action.title;

    if (forceForm ||
        shouldOpenFormForRowAction(
          spec: widget.listSpec,
          itemAction: itemAction,
          action: action,
          mappedParams: mapped,
        )) {
      await widget.onOpenAction(
        widget.plugin,
        action,
        initialValues: mapped,
        titleOverride: label,
      );
      return;
    }

    if (action.isWrite) {
      final itemDesc = describeDeviceListItem(item, widget.listSpec);
      final confirmed = await showConfirmActionDialog(
        context: context,
        title: label,
        message: 'Confirmar "$label" para $itemDesc?',
        confirmLabel: label,
      );
      if (!confirmed || !mounted) return;
    }

    await widget.runPluginOp(() async {
      final runId = await withDeviceAccess<int>(
        context: context,
        ref: ref,
        retryAuto: !action.isWrite,
        actionLabel: label,
        action: () => ref
            .read(pluginsProvider.notifier)
            .runAction(
              deviceId: widget.deviceId,
              pluginId: widget.plugin.id,
              action: action.name,
              params: mapped,
              confirmWrite: action.isWrite,
            ),
      );
      if (runId != null && mounted) {
        widget.onActiveRunChanged(runId);
      }
    });
  }

  Future<void> _copyText(String value, String label) async {
    await Clipboard.setData(ClipboardData(text: value));
    if (!mounted) return;
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(SnackBar(content: Text('$label copiado: $value')));
  }

  void _listenWriteCompletionForAutoRefresh() {
    ref.listen<PluginsState>(pluginsProvider, (prev, next) {
      if (_sourceActionName.isEmpty) return;
      final prevRuns =
          prev?.deviceViews[widget.deviceId]?.runs ?? const <PluginRunView>[];
      final nextRuns =
          next.deviceViews[widget.deviceId]?.runs ?? const <PluginRunView>[];
      if (nextRuns.isEmpty) return;

      final prevById = <int, String>{for (final r in prevRuns) r.id: r.status};
      for (final run in nextRuns) {
        if (run.pluginId != widget.plugin.id) continue;
        if (run.action == _sourceActionName) continue;
        if (run.status != 'succeeded') continue;
        final actionSpec = widget.plugin.actionByName(run.action);
        if (actionSpec == null || !actionSpec.isWrite) continue;
        final prevStatus = prevById[run.id];
        if (prevStatus == 'running' &&
            _lastRefreshedAfterWriteRunId != run.id) {
          _lastRefreshedAfterWriteRunId = run.id;
          _refreshList();
          break;
        }
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    _listenWriteCompletionForAutoRefresh();

    final state = ref.watch(pluginsProvider);
    final runs =
        state.deviceViews[widget.deviceId]?.runs ?? const <PluginRunView>[];
    final latestRun = latestSucceededRunForAction(
      runs,
      pluginId: widget.plugin.id,
      actionName: _sourceActionName,
    );
    final runningRun = runningRunForAction(
      runs,
      pluginId: widget.plugin.id,
      actionName: _sourceActionName,
    );
    final latestAnySourceRun = runs
        .where(
          (r) =>
              r.pluginId == widget.plugin.id && r.action == _sourceActionName,
        )
        .firstOrNull;
    final isLoading = _refreshing || runningRun != null;

    final allRows = latestRun != null
        ? deviceListItemsFromOutput(latestRun.output, widget.listSpec)
        : const <Map<String, dynamic>>[];
    final columns = resolveDeviceListColumns(
      widget.listSpec,
      allRows,
      labels: _sourceAction?.labels ?? const <String, String>{},
    );
    final quickFilters = extractQuickFilterOptions(_sourceAction);
    final summary = summarizeDeviceListItems(allRows);
    final visibleRows = filterDeviceListItems(
      allRows,
      query: _query,
      filter: _selectedFilter,
      columns: columns,
    );

    final addSpec = widget.listSpec.addAction;
    final addAction = addSpec != null
        ? widget.plugin.actionByName(addSpec.action)
        : null;
    final canAdd = addAction != null && widget.isAdmin;
    final addLabel =
        addSpec?.title ??
        (widget.listSpec.itemName != null
            ? 'Adicionar ${widget.listSpec.itemName}'
            : addAction?.title ?? 'Adicionar');

    final toolbarActions = widget.listSpec.toolbar
        .map(widget.plugin.actionByName)
        .whereType<PluginAction>()
        .where((_) => widget.isAdmin)
        .toList(growable: false);

    final pluginColors = context.semanticColors.resolve(
      SemanticTone.plugin,
      context.colorScheme,
    );

    final subtitle = latestRun != null
        ? 'Atualizado ${formatRelativeTime(latestRun.finishedAt ?? latestRun.createdAt)}'
        : (widget.plugin.description ?? 'Gerencie os itens deste equipamento');

    return SectionCard(
      title: widget.listSpec.title,
      subtitle: subtitle,
      icon: iconFromMdiName(
        widget.listSpec.icon,
        fallback: Icons.view_list_outlined,
      ),
      iconTone: SemanticTone.plugin,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          // Barra de ações principais (Adicionar, Toolbar, Atualizar)
          Wrap(
            spacing: 8,
            runSpacing: 8,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              if (canAdd)
                FilledButton.icon(
                  key: const ValueKey<String>('device-list-add-btn'),
                  style: FilledButton.styleFrom(
                    backgroundColor: pluginColors.foreground,
                    foregroundColor: context.semanticColors.onPlugin,
                  ),
                  onPressed: () => widget.onOpenAction(
                    widget.plugin,
                    addAction,
                    titleOverride: addLabel,
                  ),
                  icon: const Icon(Icons.add, size: 18),
                  label: Text(addLabel),
                ),
              for (final tool in toolbarActions)
                FilledButton.tonalIcon(
                  style: FilledButton.styleFrom(
                    backgroundColor: pluginColors.container,
                    foregroundColor: pluginColors.onContainer,
                  ),
                  onPressed: () => widget.onOpenAction(widget.plugin, tool),
                  icon: const Icon(Icons.analytics_outlined, size: 18),
                  label: Text(tool.title),
                ),
              if (widget.isAdmin)
                OutlinedButton.icon(
                  key: const ValueKey<String>('device-list-refresh-btn'),
                  onPressed: isLoading ? null : () => _refreshList(),
                  icon: isLoading
                      ? const SizedBox(
                          width: 15,
                          height: 15,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        )
                      : const Icon(Icons.refresh, size: 18),
                  label: Text(isLoading ? 'Atualizando...' : 'Atualizar'),
                ),
            ],
          ),
          const SizedBox(height: 12),

          // Faixa de resumo (KPI chips)
          if (latestRun != null) ...<Widget>[
            _SummaryStrip(summary: summary, itemName: widget.listSpec.itemName),
            const SizedBox(height: 12),
          ],

          // Erro da última leitura (se falhou)
          if (latestAnySourceRun != null &&
              latestAnySourceRun.status == 'failed' &&
              latestAnySourceRun.error != null) ...<Widget>[
            NestedPanel(
              tone: SemanticTone.error,
              child: Row(
                children: <Widget>[
                  const Icon(Icons.error_outline, size: 18),
                  const SizedBox(width: 8),
                  Expanded(child: Text(latestAnySourceRun.error!)),
                ],
              ),
            ),
            const SizedBox(height: 12),
          ],

          // Busca + Filtros rápidos
          if (latestRun != null ||
              widget.listSpec.searchParam != null) ...<Widget>[
            LayoutBuilder(
              builder: (context, constraints) {
                final searchField = TextField(
                  key: const ValueKey<String>('device-list-search-field'),
                  controller: _searchController,
                  onChanged: (value) => setState(() => _query = value),
                  onSubmitted: (_) {
                    if (widget.listSpec.searchParam != null &&
                        allRows.isEmpty) {
                      _refreshList(sendServerQuery: true);
                    }
                  },
                  decoration: InputDecoration(
                    hintText: 'Buscar por IP, nome ou MAC...',
                    prefixIcon: const Icon(Icons.search, size: 20),
                    isDense: true,
                    suffixIcon: _query.isEmpty
                        ? null
                        : IconButton(
                            tooltip: 'Limpar busca',
                            icon: const Icon(Icons.close, size: 18),
                            onPressed: () {
                              _searchController.clear();
                              setState(() => _query = '');
                            },
                          ),
                  ),
                );

                final chips = quickFilters.isEmpty
                    ? null
                    : Wrap(
                        spacing: 6,
                        runSpacing: 6,
                        children: quickFilters
                            .map((opt) {
                              final selected = _selectedFilter == opt.value;
                              return ChoiceChip(
                                selected: selected,
                                selectedColor: pluginColors.container,
                                side: BorderSide(
                                  color: selected
                                      ? pluginColors.foreground
                                      : pluginColors.border,
                                ),
                                label: Text(
                                  opt.label,
                                  style: TextStyle(
                                    color: selected
                                        ? pluginColors.onContainer
                                        : null,
                                    fontWeight: selected
                                        ? FontWeight.w700
                                        : FontWeight.w500,
                                  ),
                                ),
                                onSelected: (_) =>
                                    setState(() => _selectedFilter = opt.value),
                              );
                            })
                            .toList(growable: false),
                      );

                return Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    searchField,
                    if (chips != null) ...<Widget>[
                      const SizedBox(height: 10),
                      chips,
                    ],
                  ],
                );
              },
            ),
            const SizedBox(height: 12),
          ],

          // Conteúdo principal: carregamento inicial, vazio, ou tabela/cards
          if (latestRun == null && isLoading)
            const Padding(
              padding: EdgeInsets.symmetric(vertical: 20),
              child: LoadingStateView(
                message: 'Consultando informações do equipamento...',
              ),
            )
          else if (latestRun == null)
            EmptyStateView(
              title: 'Nenhuma leitura carregada ainda',
              description: widget.isAdmin
                  ? 'Toque em "Atualizar" para consultar os registros diretamente no equipamento.'
                  : 'Só um administrador lê o equipamento. Peça a ele para atualizar.',
              icon: Icons.sync_outlined,
              tone: SemanticTone.plugin,
              action: !widget.isAdmin
                  ? null
                  : FilledButton.icon(
                      style: FilledButton.styleFrom(
                        backgroundColor: pluginColors.foreground,
                        foregroundColor: context.semanticColors.onPlugin,
                      ),
                      onPressed: isLoading ? null : () => _refreshList(),
                      icon: const Icon(Icons.refresh, size: 18),
                      label: const Text('Carregar agora'),
                    ),
            )
          else if (allRows.isEmpty)
            EmptyStateView(
              title: 'Nenhum registro encontrado no equipamento',
              description: canAdd
                  ? 'Use "$addLabel" para criar o primeiro registro.'
                  : null,
              icon: Icons.inbox_outlined,
              tone: SemanticTone.plugin,
            )
          else if (visibleRows.isEmpty)
            EmptyStateView(
              title: 'Nenhum item corresponde ao filtro',
              description:
                  'Altere o termo de busca ou volte o filtro para "Todos".',
              icon: Icons.filter_list_off_outlined,
              tone: SemanticTone.plugin,
              action: OutlinedButton.icon(
                onPressed: () {
                  _searchController.clear();
                  setState(() {
                    _query = '';
                    _selectedFilter = 'all';
                  });
                },
                icon: const Icon(Icons.clear_all, size: 18),
                label: const Text('Limpar filtros'),
              ),
            )
          else
            LayoutBuilder(
              builder: (context, constraints) {
                if (constraints.maxWidth < 760) {
                  return _CompactItemsList(
                    rows: visibleRows,
                    columns: columns,
                    plugin: widget.plugin,
                    listSpec: widget.listSpec,
                    isAdmin: widget.isAdmin,
                    onCopy: _copyText,
                    onEdit: (item) => _handleItemAction(
                      widget.listSpec.editAction!,
                      item,
                      forceForm: true,
                    ),
                    onRowAction: (action, item) =>
                        _handleItemAction(action, item),
                  );
                }
                return _DesktopItemsTable(
                  rows: visibleRows,
                  columns: columns,
                  plugin: widget.plugin,
                  listSpec: widget.listSpec,
                  isAdmin: widget.isAdmin,
                  onCopy: _copyText,
                  onEdit: (item) => _handleItemAction(
                    widget.listSpec.editAction!,
                    item,
                    forceForm: true,
                  ),
                  onRowAction: (action, item) =>
                      _handleItemAction(action, item),
                );
              },
            ),
        ],
      ),
    );
  }
}

class _SummaryStrip extends StatelessWidget {
  const _SummaryStrip({required this.summary, this.itemName});

  final DeviceItemListSummary summary;
  final String? itemName;

  @override
  Widget build(BuildContext context) {
    return Wrap(
      spacing: 8,
      runSpacing: 6,
      children: <Widget>[
        SemanticChip(
          label: 'Total: ${summary.total}',
          tone: SemanticTone.secondary,
          icon: Icons.format_list_numbered,
          compact: true,
        ),
        if (summary.hasStateDimension)
          SemanticChip(
            label: 'Ativos: ${summary.activeCount}',
            tone: SemanticTone.success,
            icon: Icons.check_circle_outline,
            compact: true,
          ),
        if (summary.hasFixedDimension) ...<Widget>[
          SemanticChip(
            label: 'Fixos: ${summary.fixedCount}',
            tone: SemanticTone.plugin,
            icon: Icons.push_pin_outlined,
            compact: true,
          ),
          SemanticChip(
            label: 'Dinâmicos: ${summary.dynamicCount}',
            tone: SemanticTone.info,
            icon: Icons.autorenew,
            compact: true,
          ),
          if (summary.arpOnlyCount > 0)
            SemanticChip(
              label: 'Somente ARP: ${summary.arpOnlyCount}',
              tone: SemanticTone.warning,
              icon: Icons.hub_outlined,
              compact: true,
            ),
        ],
      ],
    );
  }
}

class _DesktopItemsTable extends StatelessWidget {
  const _DesktopItemsTable({
    required this.rows,
    required this.columns,
    required this.plugin,
    required this.listSpec,
    required this.isAdmin,
    required this.onCopy,
    required this.onEdit,
    required this.onRowAction,
  });

  final List<Map<String, dynamic>> rows;
  final List<DeviceListColumn> columns;
  final PluginSummary plugin;
  final PluginItemListSpec listSpec;
  final bool isAdmin;
  final Future<void> Function(String value, String label) onCopy;
  final ValueChanged<Map<String, dynamic>> onEdit;
  final void Function(PluginItemAction action, Map<String, dynamic> item)
  onRowAction;

  bool get _hasAnyRowControls =>
      listSpec.editAction != null || listSpec.rowActions.isNotEmpty;

  @override
  Widget build(BuildContext context) {
    final cs = context.colorScheme;
    return ClipRRect(
      borderRadius: BorderRadius.circular(10),
      child: Container(
        decoration: BoxDecoration(
          border: Border.all(color: cs.outlineVariant),
          borderRadius: BorderRadius.circular(10),
        ),
        child: LayoutBuilder(
          builder: (context, constraints) {
            return SingleChildScrollView(
              scrollDirection: Axis.horizontal,
              child: ConstrainedBox(
                constraints: BoxConstraints(minWidth: constraints.maxWidth),
                child: DataTable(
                  headingRowColor: WidgetStatePropertyAll<Color>(
                    cs.surfaceContainerHighest.withValues(alpha: 0.55),
                  ),
                  columnSpacing: 10,
                  horizontalMargin: 10,
                  dataRowMinHeight: 44,
                  dataRowMaxHeight: 54,
                  columns: <DataColumn>[
                    for (final col in columns)
                      DataColumn(
                        label: Text(
                          col.label,
                          style: context.textTheme.labelMedium?.copyWith(
                            fontWeight: FontWeight.w700,
                            color: cs.onSurface,
                          ),
                        ),
                      ),
                    if (_hasAnyRowControls)
                      DataColumn(
                        label: Text(
                          'Ações',
                          style: context.textTheme.labelMedium?.copyWith(
                            fontWeight: FontWeight.w700,
                            color: cs.onSurface,
                          ),
                        ),
                      ),
                  ],
                  rows: rows
                      .map((row) {
                        return DataRow(
                          cells: <DataCell>[
                            for (final col in columns)
                              DataCell(
                                _CellValue(
                                  columnKey: col.key,
                                  columnLabel: col.label,
                                  value: row[col.key],
                                  onCopy: onCopy,
                                ),
                              ),
                            if (_hasAnyRowControls)
                              DataCell(
                                _RowActionControls(
                                  plugin: plugin,
                                  listSpec: listSpec,
                                  item: row,
                                  isAdmin: isAdmin,
                                  compact: false,
                                  onEdit: () => onEdit(row),
                                  onRowAction: (action) =>
                                      onRowAction(action, row),
                                ),
                              ),
                          ],
                        );
                      })
                      .toList(growable: false),
                ),
              ),
            );
          },
        ),
      ),
    );
  }
}

class _CompactItemsList extends StatelessWidget {
  const _CompactItemsList({
    required this.rows,
    required this.columns,
    required this.plugin,
    required this.listSpec,
    required this.isAdmin,
    required this.onCopy,
    required this.onEdit,
    required this.onRowAction,
  });

  final List<Map<String, dynamic>> rows;
  final List<DeviceListColumn> columns;
  final PluginSummary plugin;
  final PluginItemListSpec listSpec;
  final bool isAdmin;
  final Future<void> Function(String value, String label) onCopy;
  final ValueChanged<Map<String, dynamic>> onEdit;
  final void Function(PluginItemAction action, Map<String, dynamic> item)
  onRowAction;

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        for (var i = 0; i < rows.length; i++) ...<Widget>[
          if (i > 0) const SizedBox(height: 10),
          _CompactItemCard(
            item: rows[i],
            columns: columns,
            plugin: plugin,
            listSpec: listSpec,
            isAdmin: isAdmin,
            onCopy: onCopy,
            onEdit: () => onEdit(rows[i]),
            onRowAction: (action) => onRowAction(action, rows[i]),
          ),
        ],
      ],
    );
  }
}

class _CompactItemCard extends StatelessWidget {
  const _CompactItemCard({
    required this.item,
    required this.columns,
    required this.plugin,
    required this.listSpec,
    required this.isAdmin,
    required this.onCopy,
    required this.onEdit,
    required this.onRowAction,
  });

  final Map<String, dynamic> item;
  final List<DeviceListColumn> columns;
  final PluginSummary plugin;
  final PluginItemListSpec listSpec;
  final bool isAdmin;
  final Future<void> Function(String value, String label) onCopy;
  final VoidCallback onEdit;
  final ValueChanged<PluginItemAction> onRowAction;

  @override
  Widget build(BuildContext context) {
    final ip = item['ip']?.toString().trim() ?? '';
    final name = item['name']?.toString().trim() ?? '';
    final mac = item['mac']?.toString().trim() ?? '';
    final hasNetworkShape = ip.isNotEmpty || mac.isNotEmpty;

    return NestedPanel(
      padding: const EdgeInsets.all(12),
      tone: item['fixed'] == true ? SemanticTone.plugin : null,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          if (hasNetworkShape) ...<Widget>[
            Row(
              children: <Widget>[
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: <Widget>[
                      Row(
                        children: <Widget>[
                          Flexible(
                            child: Text(
                              ip.isNotEmpty ? ip : name,
                              style: context.textTheme.titleSmall?.copyWith(
                                fontFamily: ip.isNotEmpty ? 'monospace' : null,
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                          ),
                          if (ip.isNotEmpty)
                            IconButton(
                              tooltip: 'Copiar IP',
                              visualDensity: VisualDensity.compact,
                              padding: EdgeInsets.zero,
                              constraints: const BoxConstraints(
                                minWidth: 28,
                                minHeight: 28,
                              ),
                              icon: const Icon(Icons.copy_outlined, size: 15),
                              onPressed: () => onCopy(ip, 'IP'),
                            ),
                        ],
                      ),
                      Text(
                        name.isNotEmpty ? name : 'Sem nome',
                        style: context.textTheme.bodyMedium?.copyWith(
                          fontWeight: name.isNotEmpty
                              ? FontWeight.w600
                              : FontWeight.w400,
                          color: name.isNotEmpty
                              ? context.colorScheme.onSurface
                              : context.colorScheme.onSurfaceVariant,
                        ),
                      ),
                    ],
                  ),
                ),
                if (item['state'] != null &&
                    item['state'].toString().isNotEmpty)
                  SemanticChip(
                    label: pluginStateLabel(item['state']),
                    tone: pluginStateTone(item['state']),
                    compact: true,
                  ),
              ],
            ),
            const SizedBox(height: 8),
            Wrap(
              spacing: 8,
              runSpacing: 6,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: <Widget>[
                if (item['kind'] != null && item['kind'].toString().isNotEmpty)
                  _KindChip(value: item['kind'].toString()),
                if (mac.isNotEmpty)
                  InkWell(
                    borderRadius: BorderRadius.circular(6),
                    onTap: () => onCopy(mac, 'MAC'),
                    child: Padding(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 4,
                        vertical: 2,
                      ),
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: <Widget>[
                          Text(
                            mac,
                            style: context.textTheme.bodySmall?.copyWith(
                              fontFamily: 'monospace',
                              color: context.colorScheme.onSurfaceVariant,
                            ),
                          ),
                          const SizedBox(width: 4),
                          Icon(
                            Icons.copy_outlined,
                            size: 13,
                            color: context.colorScheme.onSurfaceVariant,
                          ),
                        ],
                      ),
                    ),
                  ),
                if (item['lease_time'] != null &&
                    item['lease_time'].toString().isNotEmpty &&
                    item['lease_time'].toString() != '-')
                  SemanticChip(
                    label: 'Validade: ${item['lease_time']}',
                    tone: SemanticTone.secondary,
                    compact: true,
                  ),
              ],
            ),
          ] else ...<Widget>[
            for (final col in columns)
              Padding(
                padding: const EdgeInsets.only(bottom: 4),
                child: Row(
                  children: <Widget>[
                    SizedBox(
                      width: 110,
                      child: Text(
                        col.label,
                        style: context.textTheme.labelSmall?.copyWith(
                          color: context.colorScheme.onSurfaceVariant,
                        ),
                      ),
                    ),
                    Expanded(
                      child: _CellValue(
                        columnKey: col.key,
                        columnLabel: col.label,
                        value: item[col.key],
                        onCopy: onCopy,
                      ),
                    ),
                  ],
                ),
              ),
          ],
          const SizedBox(height: 10),
          _RowActionControls(
            plugin: plugin,
            listSpec: listSpec,
            item: item,
            isAdmin: isAdmin,
            compact: true,
            onEdit: onEdit,
            onRowAction: onRowAction,
          ),
        ],
      ),
    );
  }
}

class _CellValue extends StatelessWidget {
  const _CellValue({
    required this.columnKey,
    required this.columnLabel,
    required this.value,
    required this.onCopy,
  });

  final String columnKey;
  final String columnLabel;
  final Object? value;
  final Future<void> Function(String value, String label) onCopy;

  @override
  Widget build(BuildContext context) {
    final text = value?.toString().trim() ?? '';
    if (columnKey == 'state' || columnKey == 'status') {
      if (text.isEmpty) return const Text('—');
      return SemanticChip(
        label: pluginStateLabel(text),
        tone: pluginStateTone(text),
        compact: true,
      );
    }
    if (columnKey == 'kind') {
      if (text.isEmpty) return const Text('—');
      return _KindChip(value: text);
    }
    if (columnKey == 'ip' || columnKey == 'mac') {
      if (text.isEmpty) return const Text('—');
      return Row(
        mainAxisSize: MainAxisSize.min,
        children: <Widget>[
          SelectableText(
            text,
            style: context.textTheme.bodySmall?.copyWith(
              fontFamily: 'monospace',
              fontSize: 12.5,
              fontWeight: columnKey == 'ip' ? FontWeight.w700 : FontWeight.w500,
              color: context.colorScheme.onSurface,
            ),
          ),
          const SizedBox(width: 2),
          IconButton(
            tooltip: 'Copiar $columnLabel',
            visualDensity: VisualDensity.compact,
            padding: EdgeInsets.zero,
            constraints: const BoxConstraints(minWidth: 24, minHeight: 24),
            icon: Icon(
              Icons.copy_outlined,
              size: 13,
              color: context.colorScheme.onSurfaceVariant,
            ),
            onPressed: () => onCopy(text, columnLabel),
          ),
        ],
      );
    }
    if (columnKey == 'name') {
      return Text(
        text.isNotEmpty ? text : 'Sem nome',
        style: context.textTheme.bodyMedium?.copyWith(
          fontWeight: text.isNotEmpty ? FontWeight.w600 : FontWeight.w400,
          color: text.isNotEmpty
              ? context.colorScheme.onSurface
              : context.colorScheme.onSurfaceVariant,
        ),
      );
    }
    return Text(text.isNotEmpty ? text : '—');
  }
}

class _KindChip extends StatelessWidget {
  const _KindChip({required this.value});

  final String value;

  @override
  Widget build(BuildContext context) {
    final lower = value.toLowerCase();
    final (tone, icon, label) = switch (lower) {
      'fixo' => (SemanticTone.plugin, Icons.push_pin_outlined, 'Fixo'),
      'dinâmico' ||
      'dinamico' => (SemanticTone.info, Icons.autorenew, 'Dinâmico'),
      'arp' => (SemanticTone.warning, Icons.hub_outlined, 'ARP'),
      _ => (
        SemanticTone.secondary,
        Icons.label_outline,
        pluginStateLabel(value),
      ),
    };
    return SemanticChip(label: label, tone: tone, icon: icon, compact: true);
  }
}

class _RowActionControls extends StatelessWidget {
  const _RowActionControls({
    required this.plugin,
    required this.listSpec,
    required this.item,
    required this.isAdmin,
    required this.compact,
    required this.onEdit,
    required this.onRowAction,
  });

  final PluginSummary plugin;
  final PluginItemListSpec listSpec;
  final Map<String, dynamic> item;
  final bool isAdmin;
  final bool compact;
  final VoidCallback onEdit;
  final ValueChanged<PluginItemAction> onRowAction;

  @override
  Widget build(BuildContext context) {
    final pluginColors = context.semanticColors.resolve(
      SemanticTone.plugin,
      context.colorScheme,
    );
    final buttons = <Widget>[];

    if (editAppliesToItem(listSpec, item)) {
      final editSpec = listSpec.editAction!;
      final editAction = plugin.actionByName(editSpec.action);
      if (editAction != null && (!editAction.isWrite || isAdmin)) {
        final fullEditLabel = editSpec.title ?? 'Editar';
        buttons.add(
          Tooltip(
            message: fullEditLabel,
            child: OutlinedButton.icon(
              style: OutlinedButton.styleFrom(
                visualDensity: VisualDensity.compact,
                minimumSize: Size.zero,
                tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
              ),
              onPressed: onEdit,
              icon: Icon(
                iconFromMdiName(editSpec.icon, fallback: Icons.edit_outlined),
                size: 15,
              ),
              label: Text(compact ? fullEditLabel : 'Editar'),
            ),
          ),
        );
      }
    }

    for (final rowSpec in listSpec.rowActions) {
      if (!appliesTo(rowSpec, item)) continue;
      final action = plugin.actionByName(rowSpec.action);
      if (action == null) continue;
      if (action.isWrite && !isAdmin) continue;
      final label = rowSpec.title ?? action.title;
      final isDestructive =
          rowSpec.action.contains('unpin') ||
          rowSpec.action.contains('remove') ||
          rowSpec.action.contains('delete') ||
          rowSpec.effect == 'danger';

      if (isDestructive) {
        buttons.add(
          Tooltip(
            message: label,
            child: OutlinedButton.icon(
              style: OutlinedButton.styleFrom(
                foregroundColor: context.colorScheme.error,
                side: BorderSide(color: context.colorScheme.error),
                visualDensity: VisualDensity.compact,
                minimumSize: Size.zero,
                tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
              ),
              onPressed: () => onRowAction(rowSpec),
              icon: Icon(
                iconFromMdiName(rowSpec.icon, fallback: Icons.delete_outline),
                size: 15,
              ),
              label: Text(compact ? label : 'Remover'),
            ),
          ),
        );
      } else {
        buttons.add(
          Tooltip(
            message: label,
            child: FilledButton.tonalIcon(
              style: FilledButton.styleFrom(
                backgroundColor: pluginColors.container,
                foregroundColor: pluginColors.onContainer,
                visualDensity: VisualDensity.compact,
                minimumSize: Size.zero,
                tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
              ),
              onPressed: () => onRowAction(rowSpec),
              icon: Icon(
                iconFromMdiName(
                  rowSpec.icon,
                  fallback: Icons.play_arrow_outlined,
                ),
                size: 15,
              ),
              label: Text(label),
            ),
          ),
        );
      }
    }

    if (buttons.isEmpty) return const SizedBox.shrink();
    if (compact) {
      return SymmetricalActionBar(children: buttons);
    }
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        for (var i = 0; i < buttons.length; i++) ...<Widget>[
          if (i > 0) const SizedBox(width: 6),
          buttons[i],
        ],
      ],
    );
  }
}
