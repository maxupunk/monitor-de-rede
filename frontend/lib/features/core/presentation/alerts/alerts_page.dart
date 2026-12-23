import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/areas/area_contribution.dart';
import 'package:netmonitor_app/areas/composition_registries.dart';
import 'package:netmonitor_app/core/areas/areas_provider.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/alert_models.dart';
import 'package:netmonitor_app/features/core/presentation/alerts/alert_dialogs.dart';
import 'package:netmonitor_app/features/core/presentation/alerts/alert_presentation.dart';
import 'package:netmonitor_app/features/core/providers/alerts_provider.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Central de Alertas e Regras (paridade com `AlertsPage.vue`).
class AlertsPage extends ConsumerStatefulWidget {
  const AlertsPage({
    super.key,
    this.initialTab,
    this.deviceId,
    this.ruleId,
    this.catalogKey,
  });

  final String? initialTab;
  final int? deviceId;
  final int? ruleId;
  final String? catalogKey;

  @override
  ConsumerState<AlertsPage> createState() => _AlertsPageState();
}

class _AlertsPageState extends ConsumerState<AlertsPage>
    with SingleTickerProviderStateMixin {
  late final TabController _tabController;
  final TextEditingController _searchCtrl = TextEditingController();
  String _severityFilter = 'all';
  String _statusFilter = 'all';
  bool _catalogOpened = false;

  /// Alertas com "Verificar agora" em andamento: o botão mostra o progresso.
  final Set<int> _verifying = <int>{};
  bool _verifyingAll = false;

  /// Regras com a troca de ligada/desligada em andamento.
  final Set<int> _togglingRules = <int>{};

  static const List<String> _tabs = <String>[
    'active',
    'resolved',
    'rules',
    'history',
  ];

  @override
  void initState() {
    super.initState();
    final initialIndex = _tabs.indexOf(widget.initialTab ?? 'active');
    _tabController = TabController(
      length: _tabs.length,
      vsync: this,
      initialIndex: initialIndex >= 0 ? initialIndex : 0,
    );
    _tabController.addListener(() {
      if (!_tabController.indexIsChanging && _tabController.index == 3) {
        _loadHistory();
      }
      if (!_tabController.indexIsChanging && _tabController.index == 2) {
        _loadScopeNames();
      }
    });

    WidgetsBinding.instance.addPostFrameCallback((_) async {
      if (!mounted) return;
      if (_tabController.index == 3) _loadHistory();
      if (_tabController.index == 2) _loadScopeNames();
      await Future.wait<void>(<Future<void>>[
        ref.read(alertsProvider.notifier).fetchActiveAlerts(),
        ref
            .read(alertsProvider.notifier)
            .fetchAlertRules(deviceId: widget.deviceId),
        ref.read(alertsProvider.notifier).fetchRootCauseAnalysis(),
      ]);
      if (mounted &&
          widget.catalogKey != null &&
          widget.catalogKey!.isNotEmpty &&
          !_catalogOpened) {
        _catalogOpened = true;
        await showAlertRuleCatalogSheet(
          context: context,
          ref: ref,
          deviceId: widget.deviceId,
          preselectKey: widget.catalogKey,
        );
      }
    });
  }

  @override
  void didUpdateWidget(covariant AlertsPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.initialTab != widget.initialTab) {
      final rawTab = widget.initialTab;
      final target = (rawTab != null && rawTab.isNotEmpty)
          ? _tabs.indexOf(rawTab)
          : 0;
      if (target >= 0 && _tabController.index != target) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted && _tabController.index != target) {
            _tabController.animateTo(target);
          }
        });
      }
    }
    if (oldWidget.deviceId != widget.deviceId) {
      final nextDeviceId = widget.deviceId;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted) return;
        ref
            .read(alertsProvider.notifier)
            .fetchAlertRules(deviceId: nextDeviceId);
      });
    }
    if (oldWidget.catalogKey != widget.catalogKey &&
        widget.catalogKey != null &&
        widget.catalogKey!.isNotEmpty) {
      final nextCatalogKey = widget.catalogKey!;
      final nextDeviceId = widget.deviceId;
      WidgetsBinding.instance.addPostFrameCallback((_) async {
        if (!mounted) return;
        _catalogOpened = true;
        await showAlertRuleCatalogSheet(
          context: context,
          ref: ref,
          deviceId: nextDeviceId,
          preselectKey: nextCatalogKey,
        );
      });
    }
  }

  @override
  void dispose() {
    _tabController.dispose();
    _searchCtrl.dispose();
    super.dispose();
  }

  void _loadHistory() {
    final state = ref.read(alertsProvider);
    if (state.historyLoaded || state.historyLoading) return;
    ref.read(alertsProvider.notifier).fetchHistory();
  }

  /// Os nomes do escopo das regras (dispositivo, monitor e site).
  void _loadScopeNames() {
    final state = ref.read(monitorsProvider);
    final notifier = ref.read(monitorsProvider.notifier);
    if (!state.catalogsLoaded) notifier.fetchReferenceCatalogs();
    if (!state.loaded && !state.loading) notifier.fetchMonitors();
  }

  void _notify(String message) {
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(SnackBar(content: Text(message)));
  }

  void _clearFilters() {
    _searchCtrl.clear();
    setState(() {
      _severityFilter = 'all';
      _statusFilter = 'all';
    });
  }

  /// Os alertas desta tela: na aba de um equipamento, só os dele. A contagem
  /// das abas usa o mesmo recorte da lista.
  List<AlertEvent> _scoped(List<AlertEvent> list) => widget.deviceId == null
      ? list
      : list
            .where((a) => a.deviceId == widget.deviceId)
            .toList(growable: false);

  /// Algum filtro (status, severidade ou busca) está escondendo alertas.
  bool get _filtering =>
      _statusFilter != 'all' ||
      _severityFilter != 'all' ||
      _searchCtrl.text.trim().isNotEmpty;

  /// `byStatus: false` na aba Resolvidos: os chips de status são da aba
  /// Ativos e, aplicados aqui, esvaziariam a lista.
  List<AlertEvent> _filterEvents(
    List<AlertEvent> list, {
    bool byStatus = true,
  }) {
    final q = _searchCtrl.text.trim().toLowerCase();
    final now = DateTime.now();
    return list
        .where((a) {
          if (widget.deviceId != null && a.deviceId != widget.deviceId) {
            return false;
          }
          if (!a.matchesSeverity(_severityFilter)) return false;
          if (byStatus && !a.matchesStatusFilter(_statusFilter, now)) {
            return false;
          }
          if (q.isNotEmpty) {
            final match =
                a.title.toLowerCase().contains(q) ||
                a.message.toLowerCase().contains(q) ||
                a.originLabel.toLowerCase().contains(q) ||
                (a.monitorName?.toLowerCase().contains(q) ?? false);
            if (!match) return false;
          }
          return true;
        })
        .toList(growable: false);
  }

  Future<void> _verifyAll() async {
    if (_verifyingAll) return;
    setState(() => _verifyingAll = true);
    final res = await ref.read(alertsProvider.notifier).verifyAllAlerts();
    if (!mounted) return;
    setState(() => _verifyingAll = false);
    _notify(
      res.message ??
          'Verificação concluída: '
              '${countNoun(res.resolvedCount, 'alerta resolvido', 'alertas resolvidos')}.',
    );
  }

  Future<void> _toggleRule(AlertRule rule, bool enabled) async {
    setState(() => _togglingRules.add(rule.id));
    final open = ref
        .read(alertsProvider)
        .activeAlerts
        .where((a) => a.alertRuleId == rule.id)
        .length;
    // Só a chave: a central mantém o resto da regra como está.
    final ok = await ref.read(alertsProvider.notifier).updateAlertRule(
      rule.id,
      <String, dynamic>{'enabled': enabled, 'isEnabled': enabled},
    );
    if (!mounted) return;
    setState(() => _togglingRules.remove(rule.id));
    if (!ok) {
      _notify(
        ref.read(alertsProvider).error ?? 'Não foi possível alterar a regra.',
      );
    } else if (!enabled && open > 0) {
      _notify(
        'Regra desligada. ${countNoun(open, 'alerta aberto dela foi encerrado', 'alertas abertos dela foram encerrados')}.',
      );
    }
  }

  Future<void> _deleteRule(AlertRule rule) async {
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Excluir regra?',
      message:
          'A regra "${rule.name}" e os alertas registrados por ela, inclusive '
          'os do histórico, serão apagados. Para só parar de avisar, desligue '
          'a regra.',
      confirmLabel: 'Excluir',
    );
    if (!confirmed || !mounted) return;
    final notifier = ref.read(alertsProvider.notifier);
    final ok = await notifier.deleteAlertRule(rule.id);
    if (!mounted) return;
    _notify(
      ok
          ? 'Regra "${rule.name}" excluída.'
          : ref.read(alertsProvider).error ??
                'Não foi possível excluir a regra.',
    );
    if (ok) await notifier.refreshLoaded();
  }

  Widget _buildHeader(
    BuildContext context,
    AuthState auth, {
    required bool isCompact,
  }) {
    final scheme = context.colorScheme;
    final severityChips = <Widget>[
      for (final (v, label) in const <(String, String)>[
        ('all', 'Todas'),
        ('critical', 'Crítico'),
        ('warning', 'Aviso'),
        ('info', 'Informação'),
      ])
        FilterChip(
          selected: _severityFilter == v,
          label: Text(label),
          visualDensity: VisualDensity.compact,
          materialTapTargetSize: MaterialTapTargetSize.shrinkWrap,
          onSelected: (_) => setState(() => _severityFilter = v),
        ),
    ];

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (isCompact)
          Row(
            children: <Widget>[
              Expanded(
                child: Text(
                  'Alertas',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: context.textTheme.headlineSmall?.copyWith(
                    fontWeight: FontWeight.w800,
                    color: scheme.onSurface,
                  ),
                ),
              ),
              if (auth.canWrite)
                FilledButton.icon(
                  style: FilledButton.styleFrom(
                    visualDensity: VisualDensity.compact,
                    padding: const EdgeInsets.symmetric(
                      horizontal: 12,
                      vertical: 8,
                    ),
                  ),
                  onPressed: () => showAlertRuleFormSheet(
                    context: context,
                    ref: ref,
                    presetDeviceId: widget.deviceId,
                  ),
                  icon: const Icon(Icons.add, size: 18),
                  label: const Text('Nova regra'),
                ),
              PopupMenuButton<String>(
                tooltip: 'Mais ações',
                icon: const Icon(Icons.more_vert),
                onSelected: (action) {
                  switch (action) {
                    case 'verify':
                      _verifyAll();
                    case 'catalog':
                      showAlertRuleCatalogSheet(
                        context: context,
                        ref: ref,
                        deviceId: widget.deviceId,
                      );
                    case 'push':
                      context.go('/settings?tab=notificacoes');
                  }
                },
                itemBuilder: (_) => <PopupMenuEntry<String>>[
                  if (auth.canWrite) ...<PopupMenuEntry<String>>[
                    PopupMenuItem<String>(
                      value: 'verify',
                      enabled: !_verifyingAll,
                      child: const ListTile(
                        dense: true,
                        contentPadding: EdgeInsets.zero,
                        leading: Icon(Icons.fact_check_outlined, size: 18),
                        title: Text('Verificar todos'),
                      ),
                    ),
                    const PopupMenuItem<String>(
                      value: 'catalog',
                      child: ListTile(
                        dense: true,
                        contentPadding: EdgeInsets.zero,
                        leading: Icon(Icons.auto_awesome_motion, size: 18),
                        title: Text('Catálogo de regras'),
                      ),
                    ),
                    const PopupMenuDivider(),
                  ],
                  const PopupMenuItem<String>(
                    value: 'push',
                    child: ListTile(
                      dense: true,
                      contentPadding: EdgeInsets.zero,
                      leading: Icon(
                        Icons.notifications_active_outlined,
                        size: 18,
                      ),
                      title: Text('Configurar notificações Push'),
                    ),
                  ),
                ],
              ),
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
                    'Alertas',
                    style: context.textTheme.headlineSmall?.copyWith(
                      fontWeight: FontWeight.w800,
                      color: scheme.onSurface,
                    ),
                  ),
                  const SizedBox(height: 2),
                  Text(
                    'Incidentes em tempo real, análise de causa raiz e regras',
                    style: context.textTheme.bodyMedium?.copyWith(
                      color: scheme.onSurfaceVariant,
                    ),
                  ),
                ],
              ),
              Wrap(
                spacing: 8,
                runSpacing: 8,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  if (auth.canWrite) ...<Widget>[
                    OutlinedButton.icon(
                      onPressed: _verifyingAll ? null : _verifyAll,
                      icon: _verifyingAll
                          ? const SizedBox(
                              width: 16,
                              height: 16,
                              child: CircularProgressIndicator(strokeWidth: 2),
                            )
                          : const Icon(Icons.fact_check_outlined, size: 18),
                      label: Text(
                        _verifyingAll ? 'Verificando…' : 'Verificar todos',
                      ),
                    ),
                    OutlinedButton.icon(
                      onPressed: () => showAlertRuleCatalogSheet(
                        context: context,
                        ref: ref,
                        deviceId: widget.deviceId,
                      ),
                      icon: const Icon(Icons.auto_awesome_motion, size: 18),
                      label: const Text('Catálogo'),
                    ),
                    FilledButton.icon(
                      onPressed: () => showAlertRuleFormSheet(
                        context: context,
                        ref: ref,
                        presetDeviceId: widget.deviceId,
                      ),
                      icon: const Icon(Icons.add, size: 18),
                      label: const Text('Nova regra'),
                    ),
                  ],
                  IconButton(
                    tooltip: 'Configurar notificações Push',
                    icon: const Icon(Icons.notifications_active_outlined),
                    onPressed: () => context.go('/settings?tab=notificacoes'),
                  ),
                ],
              ),
            ],
          ),
        const SizedBox(height: 10),
        UnifiedFilterBar(
          searchController: _searchCtrl,
          searchHint: 'Filtrar por título, mensagem, dispositivo ou monitor...',
          onSearchChanged: (_) => setState(() {}),
          quickChips: severityChips,
        ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(alertsProvider);
    final auth = ref.watch(authProvider);

    return LayoutBuilder(
      builder: (context, constraints) {
        final isCompact = constraints.maxWidth < 680;

        return NestedScrollView(
          headerSliverBuilder: (context, innerBoxIsScrolled) => <Widget>[
            SliverToBoxAdapter(
              child: Padding(
                padding: const EdgeInsets.only(bottom: 8),
                child: _buildHeader(context, auth, isCompact: isCompact),
              ),
            ),
            AppTabBar.pinned(
              controller: _tabController,
              tabs: <AppTabItem>[
                AppTabItem(
                  label: 'Ativos',
                  icon: Icons.notifications_active_outlined,
                  count: _scoped(state.activeAlerts).length,
                  countTone: SemanticTone.error,
                ),
                AppTabItem(
                  label: 'Resolvidos',
                  icon: Icons.task_alt,
                  count: _scoped(state.resolvedAlerts).length,
                  countTone: SemanticTone.success,
                ),
                AppTabItem(
                  label: 'Regras',
                  icon: Icons.rule,
                  count: state.alertRules.length,
                ),
                const AppTabItem(label: 'Histórico', icon: Icons.history),
              ],
            ),
          ],
          body: TabBarView(
            controller: _tabController,
            children: <Widget>[
              _buildActiveTab(state, auth),
              _buildResolvedTab(state),
              _buildRulesTab(state, auth),
              _buildHistoryTab(state),
            ],
          ),
        );
      },
    );
  }

  Future<void> _verify(AlertEvent alert) async {
    setState(() => _verifying.add(alert.id));
    final res = await ref.read(alertsProvider.notifier).verifyAlert(alert.id);
    if (!mounted) return;
    setState(() => _verifying.remove(alert.id));
    final canClose = !res.checkable && ref.read(authProvider).canWrite;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        duration: Duration(seconds: res.checkable ? 4 : 10),
        content: Text(
          res.message ??
              (res.resolved
                  ? 'Alerta resolvido após verificação.'
                  : 'Condição ainda ativa.'),
        ),
        action: canClose
            ? SnackBarAction(
                label: 'Encerrar',
                onPressed: () => _confirmClose(alert),
              )
            : null,
      ),
    );
  }

  Future<void> _confirmClose(AlertEvent alert) async {
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Encerrar o alerta?',
      message:
          'Use quando a condição já passou e o alerta não fechou sozinho. '
          'Se o problema ainda existir, um alerta novo abre na próxima vez '
          'que ele for detectado.',
      confirmLabel: 'Encerrar alerta',
      tone: SemanticTone.warning,
      icon: Icons.task_alt,
    );
    if (!confirmed || !mounted) return;
    final res = await ref.read(alertsProvider.notifier).closeAlert(alert.id);
    if (!mounted) return;
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(SnackBar(content: Text(res.message ?? 'Alerta encerrado.')));
  }

  /// O alerta como as ações de outras features o recebem (ADR 017).
  AlertActionTarget _actionTarget(AlertEvent alert) => AlertActionTarget(
    alertId: alert.id,
    title: alert.title,
    status: alert.status,
    deviceId: alert.deviceId,
    monitorId: alert.monitorId,
    data: alert.data,
  );

  Widget _buildActiveTab(AlertsState state, AuthState auth) {
    final active = _filterEvents(state.activeAlerts);
    final extraActions = AlertActionRegistry.visible(
      ref.watch(visibleAreasProvider),
    );
    final actives = _scoped(state.activeAlerts);
    final hidden = actives.length - active.length;
    // A análise é do ambiente todo: no recorte de um equipamento, confundiria.
    final clusters = widget.deviceId != null
        ? const <IncidentCluster>[]
        : state.rcaSummary?.activeClusters ?? const <IncidentCluster>[];

    return RefreshIndicator(
      onRefresh: () async {
        await ref.read(alertsProvider.notifier).fetchActiveAlerts();
        await ref.read(alertsProvider.notifier).fetchRootCauseAnalysis();
      },
      child: ListView(
        padding: const EdgeInsets.only(top: 10, bottom: 24),
        physics: const AlwaysScrollableScrollPhysics(),
        children: <Widget>[
          SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            child: Row(
              children: <Widget>[
                for (final (i, item) in const <(String, String)>[
                  ('all', 'Todos status'),
                  ('active', 'Abertos'),
                  ('acknowledged', 'Reconhecidos'),
                  ('silenced', 'Silenciados'),
                ].indexed) ...<Widget>[
                  if (i > 0) const SizedBox(width: 6),
                  FilterChip(
                    visualDensity: VisualDensity.compact,
                    selected: _statusFilter == item.$1,
                    label: Text(item.$2),
                    onSelected: (_) => setState(() => _statusFilter = item.$1),
                  ),
                ],
              ],
            ),
          ),
          const SizedBox(height: 12),
          if (clusters.isNotEmpty) ...<Widget>[
            for (final c in clusters) ...<Widget>[
              NestedPanel(
                tone: SemanticTone.warning,
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Wrap(
                      spacing: 8,
                      runSpacing: 4,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      children: <Widget>[
                        const Icon(Icons.hub_outlined, size: 18),
                        Text(
                          'Causa raiz provável: ${c.rootCauseDeviceName ?? c.causalCategoryLabel}',
                          style: const TextStyle(fontWeight: FontWeight.w800),
                        ),
                        SemanticChip(
                          label:
                              '${c.totalAlertsCount} alertas · ${c.impactedDevicesCount} alvos',
                          tone: SemanticTone.warning,
                          compact: true,
                        ),
                      ],
                    ),
                    if (c.explanation.isNotEmpty) ...<Widget>[
                      const SizedBox(height: 6),
                      Text(c.explanation, style: context.textTheme.bodySmall),
                    ],
                  ],
                ),
              ),
              const SizedBox(height: 10),
            ],
          ],
          if (state.listError != null) ...<Widget>[
            InlineErrorPanel(
              message: state.loaded
                  ? 'A lista pode estar desatualizada: ${state.listError}'
                  : 'Não foi possível carregar os alertas: ${state.listError}',
              onRetry: ref.read(alertsProvider.notifier).fetchActiveAlerts,
            ),
            const SizedBox(height: 10),
          ],
          if (_filtering && hidden > 0) ...<Widget>[
            NestedPanel(
              tone: SemanticTone.info,
              child: Wrap(
                spacing: 8,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  Text(
                    '${countNoun(hidden, 'alerta fora do filtro', 'alertas fora do filtro')}.',
                  ),
                  TextButton(
                    onPressed: _clearFilters,
                    child: const Text('Limpar filtros'),
                  ),
                ],
              ),
            ),
            const SizedBox(height: 10),
          ],
          if (!state.loaded && state.listError == null && actives.isEmpty)
            const LoadingStateView(message: 'Carregando alertas...')
          else if (active.isEmpty && hidden > 0)
            const EmptyStateView(
              title: 'Nenhum alerta com estes filtros',
              icon: Icons.filter_alt_off_outlined,
              tone: SemanticTone.info,
            )
          else if (active.isEmpty && state.loaded)
            const EmptyStateView(
              title: 'Nenhum alerta ativo',
              description: 'Nenhuma regra detectou problema no momento.',
              icon: Icons.check_circle_outline,
              tone: SemanticTone.success,
            )
          else
            for (final alert in active) ...<Widget>[
              _AlertEventCard(
                alert: alert,
                key: ValueKey<int>(alert.id),
                tone: alertSeverityTone(alert.severity),
                canWrite: auth.canWrite,
                verifying: _verifying.contains(alert.id),
                onVerify: () => _verify(alert),
                onClose: () => _confirmClose(alert),
                onSilence: () => showAlertSilenceSheet(
                  context: context,
                  ref: ref,
                  alert: alert,
                ),
                onCorrelation: () => showAlertCorrelationSheet(
                  context: context,
                  ref: ref,
                  alert: alert,
                ),
                extraActions: extraActions,
                actionTarget: _actionTarget(alert),
                onExtraAction: (action, target) =>
                    action.onPressed(context, ref, target),
              ),
              const SizedBox(height: 10),
            ],
        ],
      ),
    );
  }

  Widget _buildResolvedTab(AlertsState state) {
    final resolved = _filterEvents(state.resolvedAlerts, byStatus: false);
    if (resolved.isEmpty) {
      final hidden = _scoped(state.resolvedAlerts).length;
      return ListView(
        padding: const EdgeInsets.only(top: 12),
        physics: const AlwaysScrollableScrollPhysics(),
        children: <Widget>[
          if (!state.loaded && state.listError != null)
            ErrorStateView(
              message: state.listError!,
              onRetry: ref.read(alertsProvider.notifier).fetchActiveAlerts,
            )
          else if (!state.loaded)
            const LoadingStateView(message: 'Carregando alertas...')
          else if (hidden > 0)
            EmptyStateView(
              title: 'Nenhum resolvido com estes filtros',
              icon: Icons.filter_alt_off_outlined,
              tone: SemanticTone.info,
              action: OutlinedButton(
                onPressed: _clearFilters,
                child: const Text('Limpar filtros'),
              ),
            )
          else
            const EmptyStateView(
              title: 'Nenhum alerta resolvido recentemente',
              description: 'Os mais antigos ficam na aba Histórico.',
              icon: Icons.history,
            ),
        ],
      );
    }
    return ListView.separated(
      padding: const EdgeInsets.only(top: 12, bottom: 24),
      itemCount: resolved.length,
      separatorBuilder: (_, _) => const SizedBox(height: 10),
      itemBuilder: (context, index) {
        final alert = resolved[index];
        return SectionCard(
          title: alert.title,
          subtitle:
              '${alert.originLabel} · Resolvido ${formatRelativeTime(alert.resolvedAt)} · Duração: ${formatTimeSpan(alert.startedAt ?? alert.createdAt, alert.resolvedAt)}',
          icon: Icons.check_circle_outline,
          iconTone: SemanticTone.success,
          child: Text(alert.message),
        );
      },
    );
  }

  Widget _buildRulesTab(AlertsState state, AuthState auth) {
    final refs = ref.watch(monitorsProvider);
    final rules = state.alertRules
        .where((r) {
          if (widget.ruleId != null && r.id != widget.ruleId) return false;
          final q = _searchCtrl.text.trim().toLowerCase();
          if (q.isNotEmpty && !r.name.toLowerCase().contains(q)) return false;
          return true;
        })
        .toList(growable: false);

    if (rules.isEmpty) {
      return ListView(
        padding: const EdgeInsets.only(top: 12),
        physics: const AlwaysScrollableScrollPhysics(),
        children: <Widget>[
          if (state.rulesError != null)
            ErrorStateView(
              message: state.rulesError!,
              onRetry: () => ref
                  .read(alertsProvider.notifier)
                  .fetchAlertRules(deviceId: widget.deviceId),
            )
          else if (!state.rulesLoaded)
            const LoadingStateView(message: 'Carregando regras...')
          else if (state.alertRules.isNotEmpty)
            EmptyStateView(
              title: widget.ruleId != null
                  ? 'Esta regra não existe mais'
                  : 'Nenhuma regra com esta busca',
              icon: Icons.filter_alt_off_outlined,
              tone: SemanticTone.info,
              action: OutlinedButton(
                onPressed: () {
                  _clearFilters();
                  if (widget.ruleId != null) context.go('/alerts?tab=rules');
                },
                child: const Text('Ver todas as regras'),
              ),
            )
          else
            EmptyStateView(
              title: 'Nenhuma regra configurada',
              description:
                  'Crie uma regra personalizada ou aplique regras prontas do catálogo.',
              icon: Icons.rule_outlined,
              action: auth.canWrite
                  ? FilledButton.icon(
                      onPressed: () => showAlertRuleCatalogSheet(
                        context: context,
                        ref: ref,
                        deviceId: widget.deviceId,
                      ),
                      icon: const Icon(Icons.auto_awesome_motion),
                      label: const Text('Abrir catálogo'),
                    )
                  : null,
            ),
        ],
      );
    }

    return ListView.separated(
      padding: const EdgeInsets.only(top: 12, bottom: 24),
      itemCount: rules.length,
      separatorBuilder: (_, _) => const SizedBox(height: 10),
      itemBuilder: (context, index) {
        final rule = rules[index];
        final wait = rule.durationSeconds > 0
            ? ' por ${formatDurationSeconds(rule.durationSeconds)}'
            : '';
        return SectionCard(
          title: rule.name,
          subtitle: '${describeAlertCondition(rule.condition)}$wait',
          icon: Icons.rule_outlined,
          iconTone: alertSeverityTone(rule.severity),
          trailing: auth.canWrite
              ? Switch(
                  value: rule.isEnabled,
                  onChanged: _togglingRules.contains(rule.id)
                      ? null
                      : (v) => _toggleRule(rule, v),
                )
              : SemanticChip(
                  label: rule.isEnabled ? 'Ativa' : 'Inativa',
                  tone: rule.isEnabled
                      ? SemanticTone.success
                      : SemanticTone.secondary,
                  compact: true,
                ),
          child: Wrap(
            spacing: 8,
            runSpacing: 8,
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              Wrap(
                spacing: 6,
                runSpacing: 6,
                children: <Widget>[
                  SemanticChip(
                    label: alertSeverityLabel(rule.severity),
                    tone: alertSeverityTone(rule.severity),
                    compact: true,
                  ),
                  SemanticChip(
                    label: describeRuleScope(refs, rule),
                    tone: SemanticTone.primary,
                    compact: true,
                  ),
                  if (isMuteLogRule(rule))
                    const SemanticChip(
                      label: 'Sem expressão de log: não dispara',
                      tone: SemanticTone.error,
                      compact: true,
                    ),
                ],
              ),
              if (auth.canWrite)
                Row(
                  mainAxisSize: MainAxisSize.min,
                  children: <Widget>[
                    TextButton.icon(
                      onPressed: () => showAlertRuleFormSheet(
                        context: context,
                        ref: ref,
                        existing: rule,
                      ),
                      icon: const Icon(Icons.edit_outlined, size: 18),
                      label: const Text('Editar'),
                    ),
                    TextButton.icon(
                      onPressed: () => _deleteRule(rule),
                      icon: Icon(
                        Icons.delete_outline,
                        size: 18,
                        color: context.colorScheme.error,
                      ),
                      label: Text(
                        'Excluir',
                        style: TextStyle(color: context.colorScheme.error),
                      ),
                    ),
                  ],
                ),
            ],
          ),
        );
      },
    );
  }

  Widget _buildHistoryTab(AlertsState state) {
    final now = DateTime.now();
    if (state.historyItems.isEmpty && state.historyError != null) {
      return ListView(
        padding: const EdgeInsets.only(top: 12),
        children: <Widget>[
          ErrorStateView(
            message: state.historyError!,
            onRetry: ref.read(alertsProvider.notifier).fetchHistory,
          ),
        ],
      );
    }
    if (!state.historyLoaded && state.historyItems.isEmpty) {
      return ListView(
        padding: const EdgeInsets.only(top: 12),
        physics: const AlwaysScrollableScrollPhysics(),
        children: const <Widget>[
          LoadingStateView(message: 'Carregando histórico...'),
        ],
      );
    }
    if (state.historyItems.isEmpty) {
      return ListView(
        padding: const EdgeInsets.only(top: 12),
        physics: const AlwaysScrollableScrollPhysics(),
        children: const <Widget>[
          EmptyStateView(
            title: 'Histórico vazio',
            description:
                'Os alertas abertos pelas regras ficam registrados aqui, '
                'inclusive depois de resolvidos.',
            icon: Icons.history,
          ),
        ],
      );
    }
    final list = ListView(
      padding: const EdgeInsets.only(top: 8, bottom: 24),
      physics: const AlwaysScrollableScrollPhysics(),
      children: <Widget>[
        for (final item in state.historyItems) ...<Widget>[
          ListTile(
            title: Text(
              item.title,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(fontWeight: FontWeight.w700),
            ),
            subtitle: Text(
              '${alertSeverityLabel(item.severity)} · ${item.originLabel} · '
              '${formatDateTime(item.startedAt ?? item.createdAt)} · ${item.message}',
              maxLines: 3,
              overflow: TextOverflow.ellipsis,
            ),
            trailing: Builder(
              builder: (_) {
                final (label, tone) = alertStatusPresentation(
                  item.effectiveStatus(now),
                );
                return SemanticChip(label: label, tone: tone, compact: true);
              },
            ),
          ),
          const Divider(height: 1),
        ],
        if (state.historyError != null)
          Padding(
            padding: const EdgeInsets.only(top: 12),
            child: InlineErrorPanel(
              message: state.historyError!,
              onRetry: () => ref
                  .read(alertsProvider.notifier)
                  .fetchHistory(
                    page: (state.historyMeta?.currentPage ?? 0) + 1,
                    append: true,
                  ),
            ),
          ),
        if (state.historyMeta?.hasNext == true)
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 12),
            child: OutlinedButton(
              onPressed: state.historyLoading
                  ? null
                  : () => ref
                        .read(alertsProvider.notifier)
                        .fetchHistory(
                          page: state.historyMeta!.currentPage + 1,
                          append: true,
                        ),
              child: Text(
                state.historyLoading ? 'Carregando…' : 'Carregar mais',
              ),
            ),
          ),
      ],
    );
    return RefreshIndicator(
      onRefresh: ref.read(alertsProvider.notifier).fetchHistory,
      child: list,
    );
  }
}

class _AlertEventCard extends StatelessWidget {
  const _AlertEventCard({
    super.key,
    required this.alert,
    required this.tone,
    required this.canWrite,
    required this.onVerify,
    required this.verifying,
    required this.onClose,
    required this.onSilence,
    required this.onCorrelation,
    required this.extraActions,
    required this.actionTarget,
    required this.onExtraAction,
  });

  final AlertEvent alert;
  final SemanticTone tone;
  final bool canWrite;
  final VoidCallback onVerify;
  final bool verifying;
  final VoidCallback onClose;
  final VoidCallback onSilence;
  final VoidCallback onCorrelation;
  final List<AlertActionContribution> extraActions;
  final AlertActionTarget actionTarget;
  final void Function(AlertActionContribution action, AlertActionTarget target)
  onExtraAction;

  @override
  Widget build(BuildContext context) {
    final aiSummary = alert.aiSummary;
    final now = DateTime.now();
    final status = alert.effectiveStatus(now);
    final (statusLabel, presentedTone) = alertStatusPresentation(status);
    // Em alerta, o selo tem a cor da severidade.
    final statusTone = status == 'active' ? tone : presentedTone;
    final mutedUntil = alert.mutedUntil(now);
    const compactBtnPadding = EdgeInsets.symmetric(
      horizontal: 10,
      vertical: 10,
    );

    return SectionCard(
      title: alert.title,
      subtitle:
          '${alert.originLabel} · ${formatRelativeTime(alert.startedAt ?? alert.createdAt)}',
      icon: Icons.notifications_active_outlined,
      iconTone: tone,
      trailing: SemanticChip(
        label: statusLabel,
        tone: statusTone,
        compact: true,
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          if (alert.message.isNotEmpty) Text(alert.message),
          if (mutedUntil != null) ...<Widget>[
            const SizedBox(height: 8),
            Row(
              children: <Widget>[
                Icon(
                  Icons.notifications_off_outlined,
                  size: 16,
                  color: context.semanticColors.warning,
                ),
                const SizedBox(width: 6),
                Expanded(
                  child: Text(
                    'Notificações suspensas até ${formatShortDateTime(mutedUntil)}',
                    style: context.textTheme.bodySmall,
                  ),
                ),
              ],
            ),
          ],
          if (alert.monitorId == null) ...<Widget>[
            const SizedBox(height: 8),
            Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Icon(
                  Icons.info_outline,
                  size: 16,
                  color: context.semanticColors.info,
                ),
                const SizedBox(width: 6),
                Expanded(
                  child: Text(
                    alert.closesWhen ??
                        'Alerta de evento: fecha sozinho quando o evento de volta '
                            'chega. Se a condição já passou, encerre-o.',
                    style: context.textTheme.bodySmall,
                  ),
                ),
              ],
            ),
          ],
          if (aiSummary != null) ...<Widget>[
            const SizedBox(height: 10),
            NestedPanel(
              tone: SemanticTone.ai,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  const Row(
                    children: <Widget>[
                      Icon(Icons.auto_awesome, size: 16),
                      SizedBox(width: 6),
                      Text(
                        'Resumo IA',
                        style: TextStyle(fontWeight: FontWeight.w700),
                      ),
                    ],
                  ),
                  const SizedBox(height: 4),
                  Text(
                    (aiSummary['summary'] ?? aiSummary['text'] ?? '')
                        .toString(),
                  ),
                ],
              ),
            ),
          ],
          const SizedBox(height: 10),
          SymmetricalActionBar(
            spacing: 8,
            runSpacing: 8,
            primaryFullWidthWhenOdd: true,
            children: <Widget>[
              if (canWrite && alert.canAcknowledge)
                AcknowledgeAlertButton(
                  alertId: alert.id,
                  style: FilledButton.styleFrom(padding: compactBtnPadding),
                ),
              if (canWrite) ...<Widget>[
                OutlinedButton.icon(
                  style: OutlinedButton.styleFrom(padding: compactBtnPadding),
                  onPressed: verifying ? null : onVerify,
                  icon: verifying
                      ? const SizedBox(
                          width: 14,
                          height: 14,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        )
                      : const Icon(Icons.fact_check_outlined, size: 16),
                  label: Text(
                    verifying ? 'Verificando…' : 'Verificar agora',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
                OutlinedButton.icon(
                  style: OutlinedButton.styleFrom(padding: compactBtnPadding),
                  onPressed: onClose,
                  icon: const Icon(Icons.task_alt, size: 16),
                  label: const Text(
                    'Encerrar',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
                OutlinedButton.icon(
                  style: OutlinedButton.styleFrom(padding: compactBtnPadding),
                  onPressed: onSilence,
                  icon: const Icon(Icons.notifications_off_outlined, size: 16),
                  label: Text(
                    mutedUntil == null ? 'Silenciar' : 'Alterar silêncio',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              ],
              OutlinedButton.icon(
                style: OutlinedButton.styleFrom(padding: compactBtnPadding),
                onPressed: onCorrelation,
                icon: const Icon(Icons.hub_outlined, size: 16),
                label: const Text(
                  'Correlação',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
              for (final action in extraActions)
                if (action.isAvailableFor(actionTarget))
                  _ExtraActionButton(
                    action: action,
                    label: action.label(actionTarget),
                    padding: compactBtnPadding,
                    onPressed: () => onExtraAction(action, actionTarget),
                  ),
            ],
          ),
        ],
      ),
    );
  }
}

class _ExtraActionButton extends StatelessWidget {
  const _ExtraActionButton({
    required this.action,
    required this.label,
    required this.padding,
    required this.onPressed,
  });

  final AlertActionContribution action;
  final String label;
  final EdgeInsets padding;
  final VoidCallback onPressed;

  @override
  Widget build(BuildContext context) {
    final color = context.semanticColors
        .resolve(action.tone, context.colorScheme)
        .foreground;
    return OutlinedButton.icon(
      style: OutlinedButton.styleFrom(padding: padding),
      onPressed: onPressed,
      icon: Icon(action.icon, size: 16, color: color),
      label: Text(
        label,
        maxLines: 1,
        overflow: TextOverflow.ellipsis,
        style: TextStyle(color: color),
      ),
    );
  }
}
