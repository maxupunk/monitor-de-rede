import 'dart:convert';

import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/event_models.dart';
import 'package:netmonitor_app/features/core/providers/events_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Tela de Eventos em Tempo Real (SSE) + Histórico Paginado (paridade com `EventsPage.vue`).
class EventsPage extends ConsumerStatefulWidget {
  const EventsPage({super.key});

  @override
  ConsumerState<EventsPage> createState() => _EventsPageState();
}

class _EventsPageState extends ConsumerState<EventsPage>
    with SingleTickerProviderStateMixin {
  late final TabController _tabController;
  final TextEditingController _searchCtrl = TextEditingController();
  String _categoryFilter = 'Todos';
  bool _paused = false;
  List<SseEvent> _frozenSnapshot = const <SseEvent>[];

  /// O evento mais novo quando a tela foi limpa; ele e os anteriores somem.
  /// Pela posição, e não pela hora: o relógio deste aparelho pode não bater
  /// com o do servidor.
  SseEvent? _clearedAt;
  VoidCallback? _unsub;

  static const List<String> _baseCategories = <String>[
    'Todos',
    'Alertas',
    'Monitores',
    'Dispositivos',
    'Operação',
    'Sistema',
  ];

  @override
  void initState() {
    super.initState();
    _tabController = TabController(length: 2, vsync: this);
    _tabController.addListener(() {
      if (!_tabController.indexIsChanging && _tabController.index == 1) {
        _reloadHistory();
      }
    });
    final sse = ref.read(sseServiceProvider.notifier);
    _unsub = sse.onEvent(
      <String>[
        'alert:triggered',
        'alert:updated',
        'alert:resolved',
        'stream:connected',
      ],
      (_, _) => sse.scheduleRefresh('events-history', () {
        // Só quem está no topo: trocar a lista perderia a posição de quem já
        // carregou mais páginas.
        if (!mounted || _tabController.index != 1) return;
        if ((ref.read(eventsHistoryProvider).meta?.currentPage ?? 1) == 1) {
          _reloadHistory();
        }
      }),
    );
  }

  void _reloadHistory() =>
      ref.read(eventsHistoryProvider.notifier).fetchPage(page: 1);

  @override
  void dispose() {
    _unsub?.call();
    _tabController.dispose();
    _searchCtrl.dispose();
    super.dispose();
  }

  void _togglePause(List<SseEvent> recentEvents) {
    setState(() {
      if (_paused) {
        _paused = false;
      } else {
        _frozenSnapshot = List<SseEvent>.from(recentEvents);
        _paused = true;
      }
    });
  }

  void _clearScreen(List<SseEvent> events) {
    if (events.isEmpty) return;
    setState(() => _clearedAt = events.first);
  }

  /// Quantos eventos chegaram desde a pausa.
  int _arrivedWhilePaused(List<SseEvent> events) {
    if (!_paused) return 0;
    final last = _frozenSnapshot.firstOrNull;
    return events.takeWhile((e) => !identical(e, last)).length;
  }

  String _pauseLabel(List<SseEvent> events) {
    if (!_paused) return 'Pausar';
    final arrived = _arrivedWhilePaused(events);
    return arrived == 0 ? 'Retomar' : 'Retomar (${countNoun(arrived, 'novo')})';
  }

  bool get _filtering =>
      _categoryFilter != 'Todos' || _searchCtrl.text.trim().isNotEmpty;

  void _clearFilters() => setState(() {
    _categoryFilter = 'Todos';
    _searchCtrl.clear();
  });

  bool _matches(EventPresentation p, String type, [String? title]) {
    if (_categoryFilter != 'Todos' && p.category != _categoryFilter) {
      return false;
    }
    final q = _searchCtrl.text.trim().toLowerCase();
    return q.isEmpty ||
        <String>[
          type,
          p.label,
          p.summary,
          ?title,
        ].any((text) => text.toLowerCase().contains(q));
  }

  Future<void> _showEventDetail({
    required String type,
    required String timestamp,
    required Map<String, dynamic> data,
  }) async {
    final p = EventPresentation.describe(type, data);
    final links = EventPresentation.links(type, data);
    final prettyJson = const JsonEncoder.withIndent('  ').convert(data);

    await showAdaptiveFormSheet<void>(
      context: context,
      title: p.label,
      subtitle: formatDateTime(timestamp),
      maxWidth: 640,
      builder: (sheetContext) => Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: <Widget>[
              SemanticChip(label: p.category, tone: p.tone, icon: p.icon),
            ],
          ),
          const SizedBox(height: 12),
          KeyValueRow(label: 'Resumo', value: p.summary),
          KeyValueRow(label: 'Horário', value: formatDateTime(timestamp)),
          if (links.isNotEmpty) ...<Widget>[
            const SizedBox(height: 8),
            Wrap(
              spacing: 8,
              runSpacing: 8,
              children: <Widget>[
                for (final link in links)
                  FilledButton.tonal(
                    onPressed: () {
                      Navigator.of(sheetContext).pop();
                      context.go(link.route);
                    },
                    child: Text(link.label),
                  ),
              ],
            ),
          ],
          const SizedBox(height: 12),
          KeyValueRow(label: 'Tipo técnico', value: type, monospace: true),
          const SizedBox(height: 8),
          CodeViewer(title: 'Dados técnicos', code: prettyJson, maxHeight: 340),
        ],
      ),
    );
  }

  Widget _buildHeader(
    BuildContext context,
    RealtimeState realtime, {
    required bool isCompact,
  }) {
    final scheme = context.colorScheme;
    final sem = context.semanticColors;
    final dotColor = _paused
        ? sem.warning
        : (realtime.isConnected ? sem.success : sem.warning);

    // As das áreas só aparecem quando há evento delas.
    final categories = <String>{
      ..._baseCategories,
      for (final ev in realtime.recentEvents)
        EventPresentation.describe(ev.type, ev.data).category,
      _categoryFilter,
    };
    final categoryChips = <Widget>[
      for (final cat in categories)
        FilterChip(
          visualDensity: VisualDensity.compact,
          materialTapTargetSize: MaterialTapTargetSize.shrinkWrap,
          selected: _categoryFilter == cat,
          label: Text(cat),
          onSelected: (_) => setState(() => _categoryFilter = cat),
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
                  'Eventos',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: context.textTheme.headlineSmall?.copyWith(
                    fontWeight: FontWeight.w800,
                    color: scheme.onSurface,
                  ),
                ),
              ),
              FilledButton.tonal(
                style: FilledButton.styleFrom(
                  visualDensity: VisualDensity.compact,
                  padding: const EdgeInsets.symmetric(
                    horizontal: 12,
                    vertical: 8,
                  ),
                ),
                onPressed: () => _togglePause(realtime.recentEvents),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: <Widget>[
                    Container(
                      width: 8,
                      height: 8,
                      decoration: BoxDecoration(
                        color: dotColor,
                        shape: BoxShape.circle,
                      ),
                    ),
                    const SizedBox(width: 6),
                    Icon(_paused ? Icons.play_arrow : Icons.pause, size: 16),
                    const SizedBox(width: 4),
                    Text(_pauseLabel(realtime.recentEvents)),
                  ],
                ),
              ),
              IconButton(
                tooltip: 'Limpar tela',
                visualDensity: VisualDensity.compact,
                icon: const Icon(Icons.clear_all),
                onPressed: () => _clearScreen(
                  _paused ? _frozenSnapshot : realtime.recentEvents,
                ),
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
                    'Eventos',
                    style: context.textTheme.headlineSmall?.copyWith(
                      fontWeight: FontWeight.w800,
                      color: scheme.onSurface,
                    ),
                  ),
                  const SizedBox(height: 2),
                  Text(
                    'O que acontece agora e o histórico de alertas',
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
                  SemanticChip(
                    label: realtime.isConnected
                        ? 'Tempo real ligado'
                        : 'Reconectando...',
                    tone: realtime.isConnected
                        ? SemanticTone.success
                        : SemanticTone.warning,
                    icon: realtime.isConnected
                        ? Icons.radio_button_checked
                        : Icons.sync,
                  ),
                  OutlinedButton.icon(
                    onPressed: () => _togglePause(realtime.recentEvents),
                    icon: Icon(
                      _paused ? Icons.play_arrow : Icons.pause,
                      size: 18,
                    ),
                    label: Text(_pauseLabel(realtime.recentEvents)),
                  ),
                  TextButton.icon(
                    onPressed: () => _clearScreen(
                      _paused ? _frozenSnapshot : realtime.recentEvents,
                    ),
                    icon: const Icon(Icons.clear_all, size: 18),
                    label: const Text('Limpar tela'),
                  ),
                ],
              ),
            ],
          ),
        const SizedBox(height: 10),
        UnifiedFilterBar(
          searchController: _searchCtrl,
          searchHint: 'Buscar por nome ou mensagem...',
          onSearchChanged: (_) => setState(() {}),
          quickChips: categoryChips,
        ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    final realtime = ref.watch(sseServiceProvider);
    final history = ref.watch(eventsHistoryProvider);

    final rawLive = _paused ? _frozenSnapshot : realtime.recentEvents;
    final liveEvents = rawLive
        .takeWhile((ev) => !identical(ev, _clearedAt))
        .where(
          (ev) =>
              _matches(EventPresentation.describe(ev.type, ev.data), ev.type),
        )
        .toList(growable: false);
    final historyItems = history.items
        .where(
          (item) => _matches(
            EventPresentation.describe(item.type, item.data),
            item.type,
            item.title,
          ),
        )
        .toList(growable: false);

    return LayoutBuilder(
      builder: (context, constraints) {
        final isCompact = constraints.maxWidth < 680;

        return NestedScrollView(
          headerSliverBuilder: (context, innerBoxIsScrolled) => <Widget>[
            SliverToBoxAdapter(
              child: Padding(
                padding: const EdgeInsets.only(bottom: 8),
                child: _buildHeader(context, realtime, isCompact: isCompact),
              ),
            ),
            AppTabBar.pinned(
              controller: _tabController,
              tabs: <AppTabItem>[
                AppTabItem(
                  label: 'Tempo Real',
                  icon: Icons.sensors,
                  count: liveEvents.length,
                ),
                AppTabItem(
                  label: 'Histórico de alertas',
                  icon: Icons.history,
                  count: history.meta?.total ?? history.items.length,
                ),
              ],
            ),
          ],
          body: TabBarView(
            controller: _tabController,
            children: <Widget>[
              _buildLiveTab(liveEvents),
              _buildHistoryTab(history, historyItems),
            ],
          ),
        );
      },
    );
  }

  Widget _buildLiveTab(List<SseEvent> liveEvents) {
    if (liveEvents.isEmpty) {
      return ListView(
        padding: const EdgeInsets.only(top: 12),
        physics: const AlwaysScrollableScrollPhysics(),
        children: <Widget>[
          if (_filtering)
            _noMatch('Nenhum evento recente combina com o filtro.')
          else
            EmptyStateView(
              title: 'Nenhum evento em tempo real',
              description: _clearedAt == null
                  ? 'O que acontecer a partir de agora aparece aqui. O que já '
                        'passou está no histórico de alertas.'
                  : 'A tela foi limpa. Os próximos eventos aparecem aqui.',
              icon: Icons.bolt_outlined,
              action: _clearedAt == null
                  ? null
                  : OutlinedButton(
                      onPressed: () => setState(() => _clearedAt = null),
                      child: const Text('Mostrar de novo'),
                    ),
            ),
        ],
      );
    }

    return ListView.separated(
      padding: const EdgeInsets.only(top: 10, bottom: 24),
      itemCount: liveEvents.length,
      separatorBuilder: (_, _) => const SizedBox(height: 8),
      itemBuilder: (context, index) {
        final ev = liveEvents[index];
        final p = EventPresentation.describe(ev.type, ev.data);
        return _EventFeedCard(
          presentation: p,
          title: p.label,
          summary: p.summary,
          timestampLabel: formatClockTime(ev.timestamp),
          onTap: () => _showEventDetail(
            type: ev.type,
            timestamp: ev.timestamp,
            data: ev.data,
          ),
        );
      },
    );
  }

  Widget _noMatch(String description) => EmptyStateView(
    title: 'Nada encontrado',
    description: description,
    icon: Icons.filter_alt_off_outlined,
    action: OutlinedButton(
      onPressed: _clearFilters,
      child: const Text('Limpar filtros'),
    ),
  );

  Widget _buildHistoryTab(
    EventsHistoryState history,
    List<HistoricalEventRecord> items,
  ) {
    if (history.loading && history.items.isEmpty) {
      return ListView(
        padding: const EdgeInsets.only(top: 12),
        physics: const AlwaysScrollableScrollPhysics(),
        children: const <Widget>[
          LoadingStateView(message: 'Carregando histórico de eventos...'),
        ],
      );
    }
    if (history.error != null && history.items.isEmpty) {
      return ListView(
        padding: const EdgeInsets.only(top: 12),
        physics: const AlwaysScrollableScrollPhysics(),
        children: <Widget>[
          ErrorStateView(
            message: history.error!,
            onRetry: () =>
                ref.read(eventsHistoryProvider.notifier).fetchPage(page: 1),
          ),
        ],
      );
    }
    if (history.items.isEmpty) {
      return ListView(
        padding: const EdgeInsets.only(top: 12),
        physics: const AlwaysScrollableScrollPhysics(),
        children: const <Widget>[
          EmptyStateView(
            title: 'Nenhum alerta até agora',
            description: 'Cada alerta disparado fica guardado aqui.',
            icon: Icons.history,
          ),
        ],
      );
    }

    final hasNext = history.meta?.hasNext == true;
    void loadMore() => ref
        .read(eventsHistoryProvider.notifier)
        .fetchPage(page: history.meta!.currentPage + 1, append: true);
    final footer = <Widget>[
      if (items.isEmpty)
        _noMatch(
          hasNext
              ? 'O filtro vale para os alertas já carregados. Carregue mais '
                    'para procurar nos antigos.'
              : 'O histórico guarda só alertas; nenhum combina com o filtro.',
        ),
      if (history.error != null)
        InlineErrorPanel(
          message: history.error!,
          onRetry: hasNext ? loadMore : _reloadHistory,
        )
      else if (hasNext)
        Padding(
          padding: const EdgeInsets.symmetric(vertical: 12),
          child: OutlinedButton(
            onPressed: history.loading ? null : loadMore,
            child: Text(
              history.loading ? 'Carregando...' : 'Carregar mais eventos',
            ),
          ),
        ),
    ];
    return RefreshIndicator(
      onRefresh: () =>
          ref.read(eventsHistoryProvider.notifier).fetchPage(page: 1),
      child: ListView.separated(
        padding: const EdgeInsets.only(top: 10, bottom: 24),
        physics: const AlwaysScrollableScrollPhysics(),
        itemCount: items.length + footer.length,
        separatorBuilder: (_, _) => const SizedBox(height: 8),
        itemBuilder: (context, index) {
          if (index >= items.length) return footer[index - items.length];
          final item = items[index];
          final p = EventPresentation.describe(item.type, item.data);
          return _EventFeedCard(
            presentation: p,
            title: item.title ?? p.label,
            summary: '${p.label} · ${item.message ?? p.summary}',
            timestampLabel: formatShortDateTime(item.timestamp),
            onTap: () => _showEventDetail(
              type: item.type,
              timestamp: item.timestamp,
              data: item.data,
            ),
          );
        },
      ),
    );
  }
}

class _EventFeedCard extends StatelessWidget {
  const _EventFeedCard({
    required this.presentation,
    required this.title,
    required this.summary,
    required this.timestampLabel,
    required this.onTap,
  });

  final EventPresentation presentation;
  final String title;
  final String summary;
  final String timestampLabel;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final colors = context.semanticColors.resolve(presentation.tone, scheme);

    return Card(
      elevation: 1,
      shape: RoundedRectangleBorder(borderRadius: AppTheme.borderRadius),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Container(
                width: 38,
                height: 38,
                decoration: BoxDecoration(
                  color: colors.container,
                  borderRadius: BorderRadius.circular(10),
                  border: Border.all(color: colors.border),
                ),
                child: Icon(
                  presentation.icon,
                  size: 20,
                  color: colors.onContainer,
                ),
              ),
              const SizedBox(width: 12),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      title,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.textTheme.titleSmall?.copyWith(
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    const SizedBox(height: 4),
                    Text(
                      summary,
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                      style: context.textTheme.bodySmall?.copyWith(
                        color: scheme.onSurfaceVariant,
                        height: 1.35,
                      ),
                    ),
                  ],
                ),
              ),
              const SizedBox(width: 10),
              Column(
                crossAxisAlignment: CrossAxisAlignment.end,
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  SemanticChip(
                    label: presentation.category,
                    tone: presentation.tone,
                    compact: true,
                  ),
                  const SizedBox(height: 6),
                  Text(
                    timestampLabel,
                    style: context.textTheme.labelSmall?.copyWith(
                      fontFamily: 'monospace',
                      fontWeight: FontWeight.w600,
                      color: scheme.onSurfaceVariant,
                    ),
                  ),
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }
}
