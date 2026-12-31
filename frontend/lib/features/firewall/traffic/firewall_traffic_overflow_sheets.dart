import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/traffic/firewall_traffic_filter.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Rodapé de `overflow` exibido quando há fluxos além dos Top-40 do SSE,
/// oferecendo consultas HTTP pontuais sob demanda (§9).
class FirewallTrafficOverflowBar extends StatelessWidget {
  const FirewallTrafficOverflowBar({
    super.key,
    required this.overflow,
    required this.onOpenConnections,
    required this.onOpenTopTalkers,
    required this.onOpenRuleHits,
  });

  final FirewallTrafficOverflow overflow;
  final VoidCallback onOpenConnections;
  final VoidCallback onOpenTopTalkers;
  final VoidCallback onOpenRuleHits;

  @override
  Widget build(BuildContext context) {
    final summary = overflow.hasOverflow
        ? '+${formatCompactCount(overflow.otherFlowsCount)} outros fluxos além dos Top 40 · '
              '${formatBps(overflow.otherAllowedBps, fractionDigits: 1)} aceitos · '
              '${formatPps(overflow.otherBlockedPps, fractionDigits: 1)} bloqueados'
        : 'Consultas detalhadas sob demanda (janela de 15 min e auditoria de 14 dias)';

    return NestedPanel(
      tone: overflow.hasOverflow ? SemanticTone.info : null,
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
      child: Wrap(
        spacing: 10,
        runSpacing: 8,
        alignment: WrapAlignment.spaceBetween,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: <Widget>[
          Row(
            mainAxisSize: MainAxisSize.min,
            children: <Widget>[
              Icon(
                overflow.hasOverflow
                    ? Icons.layers_outlined
                    : Icons.analytics_outlined,
                size: 18,
                color: overflow.hasOverflow
                    ? context.semanticColors.onInfoContainer
                    : context.colorScheme.onSurfaceVariant,
              ),
              const SizedBox(width: 8),
              Flexible(
                child: Text(
                  summary,
                  style: context.textTheme.bodySmall?.copyWith(
                    fontWeight: FontWeight.w700,
                    color: overflow.hasOverflow
                        ? context.semanticColors.onInfoContainer
                        : context.colorScheme.onSurface,
                  ),
                ),
              ),
            ],
          ),
          Wrap(
            spacing: 8,
            runSpacing: 6,
            children: <Widget>[
              OutlinedButton.icon(
                onPressed: onOpenConnections,
                style: OutlinedButton.styleFrom(
                  visualDensity: VisualDensity.compact,
                ),
                icon: const Icon(Icons.list_alt_outlined, size: 16),
                label: const Text('Ver conexões completas'),
              ),
              OutlinedButton.icon(
                onPressed: onOpenTopTalkers,
                style: OutlinedButton.styleFrom(
                  visualDensity: VisualDensity.compact,
                ),
                icon: const Icon(Icons.leaderboard_outlined, size: 16),
                label: const Text('Top Talkers (15 min)'),
              ),
              TextButton.icon(
                onPressed: onOpenRuleHits,
                style: TextButton.styleFrom(
                  visualDensity: VisualDensity.compact,
                ),
                icon: const Icon(Icons.rule_folder_outlined, size: 16),
                label: const Text('Acertos por regra'),
              ),
            ],
          ),
        ],
      ),
    );
  }
}

/// Abre o sheet paginado de conexões completas (`GET .../traffic/connections`).
Future<void> showFirewallConnectionsSheet({
  required BuildContext context,
  required int targetId,
  required String targetName,
  FirewallTrafficFilter initialFilter = FirewallTrafficFilter.empty,
  ValueChanged<FirewallTrafficFlow>? onSelectFlow,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Conexões completas · $targetName',
    subtitle: 'Consulta paginada sob demanda além dos Top 40 do mapa ao vivo',
    maxWidth: 760,
    builder: (_) => _ConnectionsSheetBody(
      targetId: targetId,
      initialFilter: initialFilter,
      onSelectFlow: onSelectFlow,
    ),
  );
}

class _ConnectionsSheetBody extends ConsumerStatefulWidget {
  const _ConnectionsSheetBody({
    required this.targetId,
    required this.initialFilter,
    this.onSelectFlow,
  });

  final int targetId;
  final FirewallTrafficFilter initialFilter;
  final ValueChanged<FirewallTrafficFlow>? onSelectFlow;

  @override
  ConsumerState<_ConnectionsSheetBody> createState() =>
      _ConnectionsSheetBodyState();
}

class _ConnectionsSheetBodyState extends ConsumerState<_ConnectionsSheetBody> {
  int _page = 1;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() => _loadPage(1));
  }

  Future<void> _loadPage(int page) async {
    if (!mounted) return;
    setState(() => _page = page);
    final f = widget.initialFilter;
    await ref
        .read(firewallTrafficProvider.notifier)
        .fetchConnections(
          widget.targetId,
          page: page,
          limit: 50,
          zone: f.zone == 'all' ? null : f.zone,
          verdict: f.verdict == 'all' ? null : f.verdict,
          ip: f.query.trim().isEmpty ? null : f.query.trim(),
        );
  }

  @override
  Widget build(BuildContext context) {
    final tState = ref.watch(
      firewallTrafficProvider.select((s) => s.forTarget(widget.targetId)),
    );
    final pageData = tState.connectionsPage;

    if (tState.loadingConnections && pageData == null) {
      return const LoadingStateView(message: 'Carregando conexões...');
    }
    if (tState.error != null && pageData == null) {
      return InlineErrorPanel(
        message: tState.error!,
        onRetry: () => _loadPage(_page),
      );
    }
    if (pageData == null || pageData.items.isEmpty) {
      return const EmptyStateView(
        title: 'Nenhuma conexão encontrada',
        description: 'Nenhuma conexão ativa corresponde aos filtros aplicados.',
        icon: Icons.lan_outlined,
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        Row(
          children: <Widget>[
            Expanded(
              child: Text(
                'Total: ${formatInteger(pageData.total)} · Página ${pageData.page}',
                style: context.textTheme.labelMedium?.copyWith(
                  fontWeight: FontWeight.w700,
                ),
              ),
            ),
            IconButton(
              tooltip: 'Atualizar',
              onPressed: tState.loadingConnections
                  ? null
                  : () => _loadPage(_page),
              icon: const Icon(Icons.refresh, size: 18),
            ),
          ],
        ),
        const Divider(height: 12),
        for (final flow in pageData.items)
          ListTile(
            dense: true,
            contentPadding: EdgeInsets.zero,
            leading: SemanticChip(
              label: verdictLabel(flow.verdict),
              tone: verdictTone(flow.verdict),
              compact: true,
            ),
            title: Text(
              '${flow.srcIp} → ${flow.dstIp}${flow.dstPort != null ? ':${flow.dstPort}' : ''}/${flow.proto.toUpperCase()}',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(
                fontFamily: 'monospace',
                fontSize: 12.5,
                fontWeight: FontWeight.w700,
              ),
            ),
            subtitle: Text(
              <String>[
                if (flow.natTarget != null && flow.natTarget!.isNotEmpty)
                  'NAT → ${flow.natTarget}',
                if (flow.country != null) flow.country!,
                if (flow.asnOrg != null && flow.asnOrg!.isNotEmpty)
                  flow.asnOrg!,
                formatBps(flow.bps, fractionDigits: 1),
                formatPps(flow.pps, fractionDigits: 1),
              ].join(' · '),
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            ),
            onTap: widget.onSelectFlow != null
                ? () {
                    Navigator.of(context).pop();
                    widget.onSelectFlow!(flow);
                  }
                : null,
          ),
        const SizedBox(height: 10),
        Row(
          mainAxisAlignment: MainAxisAlignment.end,
          children: <Widget>[
            OutlinedButton(
              onPressed: _page > 1 && !tState.loadingConnections
                  ? () => _loadPage(_page - 1)
                  : null,
              child: const Text('Anterior'),
            ),
            const SizedBox(width: 8),
            FilledButton.tonal(
              onPressed: pageData.hasMore && !tState.loadingConnections
                  ? () => _loadPage(_page + 1)
                  : null,
              child: const Text('Próxima'),
            ),
          ],
        ),
      ],
    );
  }
}

/// Abre o sheet de Top Talkers / Portas / Bloqueados / Regras (`GET .../traffic/top`).
Future<void> showFirewallTopTalkersSheet({
  required BuildContext context,
  required int targetId,
  required String targetName,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Top Talkers (15 min) · $targetName',
    subtitle: 'Ranking agregado em memória (sem gravação de 5-tuples no banco)',
    maxWidth: 680,
    builder: (_) => _TopTalkersSheetBody(targetId: targetId),
  );
}

class _TopTalkersSheetBody extends ConsumerStatefulWidget {
  const _TopTalkersSheetBody({required this.targetId});

  final int targetId;

  @override
  ConsumerState<_TopTalkersSheetBody> createState() =>
      _TopTalkersSheetBodyState();
}

class _TopTalkersSheetBodyState extends ConsumerState<_TopTalkersSheetBody> {
  static const List<(String, String)> _modes = <(String, String)>[
    ('talkers', 'Talkers'),
    ('ports', 'Portas'),
    ('blocked', 'Bloqueados'),
    ('rules', 'Regras'),
  ];

  int _tabIndex = 0;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() => _loadBy(_modes[_tabIndex].$1));
  }

  Future<void> _loadBy(String by) async {
    if (!mounted) return;
    await ref
        .read(firewallTrafficProvider.notifier)
        .fetchTop(widget.targetId, by: by);
  }

  @override
  Widget build(BuildContext context) {
    final tState = ref.watch(
      firewallTrafficProvider.select((s) => s.forTarget(widget.targetId)),
    );

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        AppTabBar(
          selectedIndex: _tabIndex,
          backgroundColor: context.colorScheme.surface,
          tabs: <AppTabItem>[
            for (final (_, label) in _modes) AppTabItem(label: label),
          ],
          onSelected: (idx) {
            setState(() => _tabIndex = idx);
            _loadBy(_modes[idx].$1);
          },
        ),
        const Divider(height: 1),
        const SizedBox(height: 10),
        if (tState.loadingTop)
          const LoadingStateView(message: 'Carregando ranking...')
        else if (tState.error != null && tState.topEntries.isEmpty)
          InlineErrorPanel(
            message: tState.error!,
            onRetry: () => _loadBy(_modes[_tabIndex].$1),
          )
        else if (tState.topEntries.isEmpty)
          const EmptyStateView(
            title: 'Sem dados nesta categoria',
            description: 'Nenhuma atividade registrada nos últimos 15 minutos.',
            icon: Icons.leaderboard_outlined,
          )
        else
          for (final entry in tState.topEntries)
            ListTile(
              dense: true,
              contentPadding: EdgeInsets.zero,
              title: Text(
                entry.label,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(
                  fontFamily: 'monospace',
                  fontWeight: FontWeight.w700,
                ),
              ),
              subtitle: Text(
                <String>[
                  if (entry.country != null) entry.country!,
                  if (entry.asn != null) 'AS${entry.asn}',
                  if (entry.asnOrg != null && entry.asnOrg!.isNotEmpty)
                    entry.asnOrg!,
                  '${formatCompactCount(entry.conns)} con.',
                  if (entry.blockedHits > 0)
                    '${formatCompactCount(entry.blockedHits)} bloq.',
                ].join(' · '),
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
              trailing: Text(
                entry.bps > 0
                    ? formatBps(entry.bps, fractionDigits: 1)
                    : formatBytes(entry.bytes, fractionDigits: 1),
                style: context.textTheme.labelLarge?.copyWith(
                  fontWeight: FontWeight.w800,
                  fontFeatures: const <FontFeature>[
                    FontFeature.tabularFigures(),
                  ],
                ),
              ),
            ),
      ],
    );
  }
}

/// Abre o sheet de acertos por regra (`GET .../traffic/rule-hits?days=14`).
Future<void> showFirewallRuleHitsSheet({
  required BuildContext context,
  required int targetId,
  required String targetName,
  required CanonicalRuleset? ruleset,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Acertos por regra (14 dias) · $targetName',
    subtitle: 'Auditoria de uso e identificação de regras sem acertos',
    maxWidth: 640,
    builder: (_) => _RuleHitsSheetBody(targetId: targetId, ruleset: ruleset),
  );
}

class _RuleHitsSheetBody extends ConsumerStatefulWidget {
  const _RuleHitsSheetBody({required this.targetId, required this.ruleset});

  final int targetId;
  final CanonicalRuleset? ruleset;

  @override
  ConsumerState<_RuleHitsSheetBody> createState() => _RuleHitsSheetBodyState();
}

class _RuleHitsSheetBodyState extends ConsumerState<_RuleHitsSheetBody> {
  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() {
      if (!mounted) return;
      ref
          .read(firewallTrafficProvider.notifier)
          .fetchRuleHits(widget.targetId, days: 14);
    });
  }

  @override
  Widget build(BuildContext context) {
    final tState = ref.watch(
      firewallTrafficProvider.select((s) => s.forTarget(widget.targetId)),
    );
    if (tState.loadingRuleHits) {
      return const LoadingStateView(message: 'Consultando acertos...');
    }
    if (tState.error != null && tState.ruleHits.isEmpty) {
      return InlineErrorPanel(
        message: tState.error!,
        onRetry: () => ref
            .read(firewallTrafficProvider.notifier)
            .fetchRuleHits(widget.targetId, days: 14),
      );
    }
    if (tState.ruleHits.isEmpty) {
      return const EmptyStateView(
        title: 'Sem contadores de regra',
        description:
            'Nenhum acerto consolidado encontrado nos últimos 14 dias.',
        icon: Icons.rule_outlined,
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        for (final hit in tState.ruleHits)
          ListTile(
            dense: true,
            contentPadding: EdgeInsets.zero,
            title: Text(
              resolveFirewallRuleName(hit.ruleId, widget.ruleset) ?? hit.ruleId,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(fontWeight: FontWeight.w700),
            ),
            subtitle: Text(
              hit.isUnused
                  ? 'Sem acertos nos últimos 14 dias'
                  : '${formatCompactCount(hit.packets)} pacotes · ${formatBytes(hit.bytes, fractionDigits: 1)}',
            ),
            trailing: SemanticChip(
              label: hit.isUnused ? 'Sem uso' : 'Ativa',
              tone: hit.isUnused ? SemanticTone.warning : SemanticTone.success,
              compact: true,
            ),
          ),
      ],
    );
  }
}
