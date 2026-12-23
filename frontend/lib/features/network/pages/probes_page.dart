import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/network/models/site_network_models.dart';
import 'package:netmonitor_app/features/network/providers/sites_networks_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class ProbesPage extends ConsumerStatefulWidget {
  const ProbesPage({super.key});

  @override
  ConsumerState<ProbesPage> createState() => _ProbesPageState();
}

class _ProbesPageState extends ConsumerState<ProbesPage> {
  final TextEditingController _searchCtrl = TextEditingController();
  String _statusFilter = 'all';
  VoidCallback? _unsub;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(
      () => ref.read(probesProvider.notifier).fetchProbes(),
    );
    // O que mudou durante uma queda da conexão não chega por evento.
    _unsub = ref.read(sseServiceProvider.notifier).onEvent(
      <String>['stream:connected', 'probe:deleted'],
      (_, _) {
        if (mounted) ref.read(probesProvider.notifier).fetchProbes();
      },
    );
  }

  @override
  void dispose() {
    _unsub?.call();
    _searchCtrl.dispose();
    super.dispose();
  }

  void _notify(String message) => ScaffoldMessenger.of(
    context,
  ).showSnackBar(SnackBar(content: Text(message)));

  void _clearFilters() => setState(() {
    _statusFilter = 'all';
    _searchCtrl.clear();
  });

  Future<void> _testProbe(ProbeModel probe) async {
    final result = await ref.read(probesProvider.notifier).testProbe(probe.id);
    if (mounted) _notify(result.message);
  }

  Future<void> _revokeProbe(ProbeModel probe) async {
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Revogar sonda',
      message:
          'Revogar o token de acesso da sonda "${probe.name}"? Ela não poderá mais reportar medições até ser registrada novamente.',
      confirmLabel: 'Revogar',
    );
    if (!confirmed || !mounted) return;
    final failure = await ref
        .read(probesProvider.notifier)
        .revokeProbe(probe.id);
    if (!mounted) return;
    _notify(
      failure == null
          ? 'Sonda "${probe.name}" revogada.'
          : 'A sonda "${probe.name}" não foi revogada: $failure',
    );
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(probesProvider);
    final auth = ref.watch(authProvider);
    // `/api/probes` é do Núcleo, mesmo com a tela no menu Rede.
    final canWrite = auth.canWriteIn(ProductArea.core);
    final canOpenServers = auth.canRead(ProductArea.servers);
    final query = _searchCtrl.text.trim().toLowerCase();

    final filtered = state.items
        .where((p) {
          final matches = switch (_statusFilter) {
            'all' => true,
            'online' => p.isOnline,
            _ => p.status == _statusFilter,
          };
          if (!matches) return false;
          if (query.isEmpty) return true;
          return p.name.toLowerCase().contains(query);
        })
        .toList(growable: false);

    return LayoutBuilder(
      builder: (context, constraints) {
        final isCompact = constraints.maxWidth < 680;
        final statusOptions = <(String, String)>[
          ('all', 'Todas (${state.items.length})'),
          ('online', 'Online (${state.onlineCount})'),
          ('offline', 'Offline (${state.offlineCount})'),
          ('revoked', 'Revogadas (${state.revokedCount})'),
        ];

        return RefreshIndicator(
          onRefresh: () => ref.read(probesProvider.notifier).fetchProbes(),
          child: ListView(
            children: <Widget>[
              Row(
                crossAxisAlignment: CrossAxisAlignment.center,
                children: <Widget>[
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: <Widget>[
                        Text(
                          'Sondas de Rede',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style:
                              (isCompact
                                      ? context.textTheme.titleLarge
                                      : context.textTheme.headlineSmall)
                                  ?.copyWith(fontWeight: FontWeight.w800),
                        ),
                        if (!isCompact) ...<Widget>[
                          const SizedBox(height: 2),
                          Text(
                            'Quem mede a partir de outros pontos da rede e da VPN',
                            style: context.textTheme.bodySmall?.copyWith(
                              color: context.colorScheme.onSurfaceVariant,
                            ),
                          ),
                        ],
                      ],
                    ),
                  ),
                  if (isCompact)
                    PopupMenuButton<String>(
                      tooltip: 'Mais ações',
                      icon: const Icon(Icons.more_vert),
                      onSelected: (value) {
                        if (value == 'remote_servers') {
                          context.go('/remote-servers');
                        }
                      },
                      itemBuilder: (_) => const <PopupMenuEntry<String>>[
                        PopupMenuItem<String>(
                          value: 'remote_servers',
                          child: ListTile(
                            dense: true,
                            contentPadding: EdgeInsets.zero,
                            leading: Icon(Icons.dns_outlined),
                            title: Text('Servidores Remotos'),
                          ),
                        ),
                      ],
                    )
                  else
                    OutlinedButton.icon(
                      onPressed: () => context.go('/remote-servers'),
                      icon: const Icon(Icons.dns_outlined, size: 18),
                      label: const Text('Servidores Remotos'),
                    ),
                ],
              ),
              const SizedBox(height: 10),
              UnifiedFilterBar(
                searchController: _searchCtrl,
                searchHint: 'Buscar sonda por nome...',
                onSearchChanged: (_) => setState(() {}),
                quickChips: statusOptions
                    .map(
                      (opt) => ChoiceChip(
                        label: Text(opt.$2),
                        selected: _statusFilter == opt.$1,
                        onSelected: (_) =>
                            setState(() => _statusFilter = opt.$1),
                      ),
                    )
                    .toList(growable: false),
              ),
              if (!isCompact) ...<Widget>[
                const SizedBox(height: 14),
                ResponsiveGrid(
                  xs: 2,
                  sm: 2,
                  md: 4,
                  lg: 4,
                  xl: 4,
                  children: <Widget>[
                    KpiCard(
                      label: 'Total',
                      value: formatInteger(state.items.length),
                      icon: Icons.sensors,
                      tone: SemanticTone.primary,
                    ),
                    KpiCard(
                      label: 'Online',
                      value: formatInteger(state.onlineCount),
                      icon: Icons.check_circle_outline,
                      tone: SemanticTone.success,
                    ),
                    KpiCard(
                      label: 'Offline',
                      value: formatInteger(state.offlineCount),
                      icon: Icons.cloud_off_outlined,
                      tone: SemanticTone.warning,
                    ),
                    KpiCard(
                      label: 'Revogadas',
                      value: formatInteger(state.revokedCount),
                      icon: Icons.block_outlined,
                      tone: SemanticTone.error,
                    ),
                  ],
                ),
              ],
              const SizedBox(height: 10),
              NestedPanel(
                tone: SemanticTone.info,
                padding: EdgeInsets.symmetric(
                  horizontal: 12,
                  vertical: isCompact ? 8 : 12,
                ),
                child: Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    const Icon(Icons.info_outline, size: 18),
                    const SizedBox(width: 10),
                    Expanded(
                      child: Text(
                        'Na instalação padrão, a própria central mede os equipamentos da VPN. '
                        'A sonda vpn-probe só aparece aqui quando roda à parte (VPN_PROBE_EXTERNAL=true).',
                        style: context.textTheme.bodySmall,
                      ),
                    ),
                  ],
                ),
              ),
              const SizedBox(height: 14),
              if (state.error != null && state.items.isNotEmpty) ...<Widget>[
                InlineErrorPanel(
                  message: 'A lista pode estar desatualizada. ${state.error}',
                  onRetry: () =>
                      ref.read(probesProvider.notifier).fetchProbes(),
                ),
                const SizedBox(height: 10),
              ],
              if (state.items.isEmpty && !state.loaded && state.error == null)
                const LoadingStateView(message: 'Carregando sondas de rede...')
              else if (state.error != null && state.items.isEmpty)
                ErrorStateView(
                  message: state.error!,
                  onRetry: () =>
                      ref.read(probesProvider.notifier).fetchProbes(),
                )
              else if (filtered.isEmpty && state.items.isNotEmpty)
                EmptyStateView(
                  title: 'Nada encontrado',
                  description: 'Nenhuma sonda combina com o filtro.',
                  icon: Icons.filter_alt_off_outlined,
                  action: OutlinedButton(
                    onPressed: _clearFilters,
                    child: const Text('Limpar filtros'),
                  ),
                )
              else if (filtered.isEmpty)
                const EmptyStateView(
                  title: 'Nenhuma sonda registrada',
                  description:
                      'Registre uma sonda remota via CLI (backend-cli task vpn_probe_register) ou conecte um agente em Servidores Remotos.',
                  icon: Icons.sensors_off,
                )
              else
                ResponsiveGrid(
                  xs: 1,
                  sm: 1,
                  md: 2,
                  lg: 3,
                  xl: 3,
                  children: filtered
                      .map((probe) {
                        final testing = state.testingId == probe.id;
                        return SectionCard(
                          title: probe.name,
                          subtitle: probe.isVpnProbe
                              ? 'Mede pela VPN'
                              : 'Mede a partir do servidor onde está instalada',
                          icon: probe.isVpnProbe
                              ? Icons.vpn_lock_outlined
                              : Icons.sensors,
                          iconTone: probe.isOnline
                              ? SemanticTone.success
                              : probe.status == 'revoked'
                              ? SemanticTone.error
                              : SemanticTone.warning,
                          trailing: probe.status == 'revoked'
                              ? const StatusIndicator(
                                  label: 'Revogada',
                                  tone: SemanticTone.error,
                                  compact: true,
                                )
                              : probe.status == 'busy'
                              ? const StatusIndicator(
                                  label: 'Ocupada',
                                  tone: SemanticTone.success,
                                  compact: true,
                                )
                              : StatusIndicator.fromStatus(
                                  probe.status,
                                  compact: true,
                                ),
                          footer: canWrite
                              ? SymmetricalActionBar(
                                  children: <Widget>[
                                    OutlinedButton.icon(
                                      onPressed:
                                          testing || probe.status == 'revoked'
                                          ? null
                                          : () => _testProbe(probe),
                                      icon: testing
                                          ? const SizedBox(
                                              width: 14,
                                              height: 14,
                                              child: CircularProgressIndicator(
                                                strokeWidth: 2,
                                              ),
                                            )
                                          : const Icon(
                                              Icons.network_check,
                                              size: 16,
                                            ),
                                      label: const Text('Testar'),
                                    ),
                                    // O agente é do servidor: a API recusa
                                    // revogá-lo ou excluí-lo por aqui.
                                    if (probe.isAgent && canOpenServers)
                                      OutlinedButton.icon(
                                        onPressed: () =>
                                            context.go('/remote-servers'),
                                        icon: const Icon(
                                          Icons.dns_outlined,
                                          size: 16,
                                        ),
                                        label: const Text('Servidores remotos'),
                                      ),
                                    if (!probe.isAgent &&
                                        probe.status != 'revoked')
                                      OutlinedButton.icon(
                                        onPressed: () => _revokeProbe(probe),
                                        style: OutlinedButton.styleFrom(
                                          foregroundColor:
                                              context.colorScheme.error,
                                          side: BorderSide(
                                            color: context.colorScheme.error
                                                .withValues(alpha: 0.5),
                                          ),
                                        ),
                                        icon: Icon(
                                          Icons.block,
                                          size: 16,
                                          color: context.colorScheme.error,
                                        ),
                                        label: const Text('Revogar'),
                                      ),
                                  ],
                                )
                              : null,
                          child: Column(
                            crossAxisAlignment: CrossAxisAlignment.stretch,
                            children: <Widget>[
                              Wrap(
                                spacing: 6,
                                runSpacing: 6,
                                children: <Widget>[
                                  if (probe.isVpnProbe)
                                    const SemanticChip(
                                      label: 'vpn-probe',
                                      tone: SemanticTone.primary,
                                      compact: true,
                                    ),
                                  if (probe.version != null)
                                    SemanticChip(
                                      label: 'v${probe.version}',
                                      tone: SemanticTone.info,
                                      compact: true,
                                    ),
                                ],
                              ),
                              const SizedBox(height: 8),
                              KeyValueRow(
                                label: 'Último sinal de vida',
                                value: probe.lastHeartbeatAt == null
                                    ? 'Nunca se conectou'
                                    : formatRelativeTime(probe.lastHeartbeatAt),
                              ),
                            ],
                          ),
                        );
                      })
                      .toList(growable: false),
                ),
              const SizedBox(height: 24),
            ],
          ),
        );
      },
    );
  }
}
