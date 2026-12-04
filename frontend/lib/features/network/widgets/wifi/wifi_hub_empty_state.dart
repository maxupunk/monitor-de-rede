import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_hub_logic.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_inactive_sources_panel.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Seleciona qual provedor Wi-Fi usar quando há múltiplos provedores ativos.
Future<WifiHubSourceEntry?> showWifiSourcePickerSheet(
  BuildContext context,
  List<WifiHubSourceEntry> entries,
) {
  return showAdaptiveFormSheet<WifiHubSourceEntry>(
    context: context,
    title: 'Escolher provedor Wi-Fi',
    subtitle:
        'Selecione o provedor/plugin onde deseja vincular o roteador ou ponto de acesso.',
    maxWidth: 520,
    builder: (sheetCtx) => Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        for (var i = 0; i < entries.length; i++) ...<Widget>[
          if (i > 0) const SizedBox(height: 10),
          Builder(
            builder: (_) {
              final source = entries[i].source;
              final String candidateLabel;
              final SemanticTone candidateTone;
              if (!source.fleetLoaded) {
                candidateLabel = 'Candidatos ao abrir';
                candidateTone = SemanticTone.info;
              } else if (source.candidateCount > 0) {
                candidateLabel = countNoun(
                  source.candidateCount,
                  'candidato compatível',
                  'candidatos compatíveis',
                );
                candidateTone = SemanticTone.success;
              } else {
                candidateLabel = 'Nenhum candidato compatível';
                candidateTone = SemanticTone.warning;
              }
              return ChoiceCard(
                title: source.name,
                subtitle: source.description,
                icon: source.icon,
                tone: SemanticTone.plugin,
                badge: countNoun(source.memberCount, 'AP', 'APs'),
                badgeTone: SemanticTone.plugin,
                trailing: SemanticChip(
                  label: candidateLabel,
                  tone: candidateTone,
                  compact: true,
                ),
                onTap: () => Navigator.of(sheetCtx).pop(entries[i]),
              );
            },
          ),
        ],
      ],
    ),
  );
}

/// Abre o fluxo de adicionar roteador/AP diretamente a partir da Central Wi-Fi.
///
/// - Se houver 1 provedor de frota ativo, abre direto a folha dele.
/// - Se houver mais de 1, abre o seletor de provedores (`ChoiceCard`, ZERO slug fixo).
Future<bool> openAddWifiRouterFlow(
  BuildContext context,
  WidgetRef ref,
  List<WifiHubSourceEntry> fleetEntries, {
  VoidCallback? onAdded,
}) async {
  if (fleetEntries.isEmpty) return false;
  WifiHubSourceEntry? chosen;
  if (fleetEntries.length == 1) {
    chosen = fleetEntries.first;
  } else {
    chosen = await showWifiSourcePickerSheet(context, fleetEntries);
  }
  if (chosen == null || !context.mounted) return false;
  final opener = chosen.provider.openAddRouterSheet;
  if (opener == null) return false;
  final added = await opener(context, ref, chosen.source);
  if (added) {
    onAdded?.call();
  }
  return added;
}

/// Estado vazio inteligente e acionável da Central Wi-Fi (`/wifi`).
///
/// Diferencia falha ao carregar, falta de provedores, provedores desativados,
/// provedores apenas por equipamento, nenhum AP vinculado, APs aguardando
/// acesso/leitura, nenhum cliente conectado e lista filtrada.
/// Usa obrigatoriamente `SemanticTone.plugin` em tudo o que vem de plugins.
class WifiHubEmptyState extends ConsumerWidget {
  const WifiHubEmptyState({
    super.key,
    required this.scenario,
    required this.wifi,
    required this.sources,
    required this.onClearFilters,
    required this.onOpenFleetTab,
    required this.onRouterAdded,
    this.onRetrySources,
    this.isMapContext = false,
    this.scrollable = true,
  });

  final WifiHubEmptyScenario scenario;
  final WifiClientsState wifi;
  final WifiHubSourcesSummary sources;
  final VoidCallback onClearFilters;
  final VoidCallback onOpenFleetTab;
  final VoidCallback onRouterAdded;
  final VoidCallback? onRetrySources;
  final bool isMapContext;
  final bool scrollable;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final auth = ref.watch(authProvider);
    final canWrite = auth.canWrite;
    final canManagePlugins = auth.canManagePlugins;
    final semantics = context.semanticColors;
    final router = GoRouter.maybeOf(context);

    switch (scenario) {
      case WifiHubEmptyScenario.loadingSources:
        return const LoadingStateView(
          message: 'Consultando provedores Wi-Fi...',
        );

      case WifiHubEmptyScenario.loadFailed:
        return ErrorStateView(
          title: 'Não foi possível carregar os provedores Wi-Fi',
          message:
              sources.error ??
              'Falha ao consultar a biblioteca de plugins Wi-Fi.',
          retryLabel: 'Tentar de novo',
          onRetry: onRetrySources,
        );

      case WifiHubEmptyScenario.filteredOut:
        return EmptyStateView(
          title: 'Nenhum cliente corresponde aos filtros',
          description:
              'Ajuste a busca ou limpe os filtros para visualizar '
              '${countNoun(wifi.rows.length, 'estação conectada', 'estações conectadas')}.',
          icon: Icons.filter_alt_off_outlined,
          tone: SemanticTone.plugin,
          action: FilledButton.tonalIcon(
            style: FilledButton.styleFrom(
              backgroundColor: semantics.pluginContainer,
              foregroundColor: semantics.onPluginContainer,
            ),
            onPressed: onClearFilters,
            icon: const Icon(Icons.clear_all, size: 18),
            label: const Text('Limpar filtros'),
          ),
        );

      case WifiHubEmptyScenario.noApsConfigured:
        return _buildNoApsConfigured(
          context,
          ref,
          canManagePlugins: canManagePlugins,
          router: router,
        );

      case WifiHubEmptyScenario.deviceOnlySources:
        return _buildDeviceOnlySources(
          context,
          canManagePlugins: canManagePlugins,
          router: router,
        );

      case WifiHubEmptyScenario.providersInactive:
        return _buildProvidersInactive(
          context,
          canManagePlugins: canManagePlugins,
        );

      case WifiHubEmptyScenario.noProvidersAvailable:
        return EmptyStateView(
          title: 'Nenhum provedor Wi-Fi instalado',
          description:
              'A Central Wi-Fi usa plugins com capacidade Wi-Fi para ler sinais '
              'e gerenciar roteadores/redes. Instale ou ative um plugin compatível na biblioteca.',
          icon: Icons.extension_outlined,
          tone: SemanticTone.plugin,
          action: canManagePlugins && router != null
              ? FilledButton.icon(
                  style: FilledButton.styleFrom(
                    backgroundColor: semantics.plugin,
                    foregroundColor: semantics.onPlugin,
                  ),
                  onPressed: () => router.go('/plugins'),
                  icon: const Icon(Icons.extension_outlined, size: 18),
                  label: const Text('Biblioteca de Plugins'),
                )
              : !canManagePlugins
              ? const WifiAdminNoticePanel(
                  message:
                      'Peça a um administrador para instalar ou ativar um provedor Wi-Fi na Biblioteca de Plugins.',
                )
              : null,
        );

      case WifiHubEmptyScenario.apsMissingAccess:
        return _buildApsMissingAccess(context, canManagePlugins);

      case WifiHubEmptyScenario.apsAwaitingRead:
        return _buildApsAwaitingRead(context, ref, canWrite: canWrite);

      case WifiHubEmptyScenario.noClientsConnected:
        return _buildNoClientsConnected(context, ref, canWrite: canWrite);
    }
  }

  Widget _buildCenteredCard(Widget child) {
    final content = Center(
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 16),
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 620),
          child: child,
        ),
      ),
    );
    return scrollable ? SingleChildScrollView(child: content) : content;
  }

  Widget _buildNoApsConfigured(
    BuildContext context,
    WidgetRef ref, {
    required bool canManagePlugins,
    required GoRouter? router,
  }) {
    final semantics = context.semanticColors;
    final fleetEntries = sources.activeFleetEntries;
    final activeEntries = sources.activeEntries;
    final hasCandidates =
        !sources.anyFleetLoaded || sources.totalCandidates > 0;
    final singleAppRoute = fleetEntries.length == 1
        ? fleetEntries.first.source.appRoute
        : null;

    return _buildCenteredCard(
      SectionCard(
        title: 'Nenhum roteador ou AP Wi-Fi configurado',
        subtitle:
            'Conecte seus roteadores a um provedor Wi-Fi ativo para acompanhar '
            'clientes ao vivo, mapa radial de sinal e redes sem fio.',
        icon: Icons.wifi_tethering,
        iconTone: SemanticTone.plugin,
        trailing: const SemanticChip(
          label: 'Provedor via plugin',
          tone: SemanticTone.plugin,
          icon: Icons.extension_outlined,
          compact: true,
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Wrap(
              spacing: 8,
              runSpacing: 6,
              children: <Widget>[
                for (final entry in activeEntries)
                  SemanticChip(
                    label: entry.source.name,
                    tone: SemanticTone.plugin,
                    icon: entry.source.icon,
                    compact: true,
                  ),
              ],
            ),
            const SizedBox(height: 12),
            NestedPanel(
              tone: SemanticTone.plugin,
              child: Text(
                hasCandidates
                    ? 'Vincule equipamentos já cadastrados no NetMonitor sem sair '
                          'da Central Wi-Fi. Se o roteador ainda não estiver cadastrado, '
                          'adicione-o primeiro em Dispositivos.'
                    : 'Nenhum equipamento candidato disponível no momento. '
                          'Cadastre seu roteador ou ponto de acesso em Dispositivos e depois vincule-o aqui.',
                style: context.textTheme.bodySmall?.copyWith(height: 1.4),
              ),
            ),
            const SizedBox(height: 14),
            if (canManagePlugins)
              SymmetricalActionBar(
                children: <Widget>[
                  if (fleetEntries.isNotEmpty)
                    FilledButton.icon(
                      style: FilledButton.styleFrom(
                        backgroundColor: semantics.plugin,
                        foregroundColor: semantics.onPlugin,
                      ),
                      onPressed: () => openAddWifiRouterFlow(
                        context,
                        ref,
                        fleetEntries,
                        onAdded: onRouterAdded,
                      ),
                      icon: const Icon(Icons.add, size: 18),
                      label: const Text(
                        'Adicionar roteador/AP',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                  if (router != null)
                    OutlinedButton.icon(
                      style: OutlinedButton.styleFrom(
                        foregroundColor: semantics.plugin,
                        side: BorderSide(color: semantics.plugin),
                      ),
                      onPressed: () => router.go('/devices'),
                      icon: const Icon(Icons.devices_outlined, size: 18),
                      label: const Text(
                        'Cadastrar dispositivo',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                  if (singleAppRoute != null && router != null)
                    OutlinedButton.icon(
                      style: OutlinedButton.styleFrom(
                        foregroundColor: semantics.plugin,
                        side: BorderSide(color: semantics.plugin),
                      ),
                      onPressed: () => router.go(singleAppRoute),
                      icon: const Icon(Icons.open_in_new, size: 17),
                      label: const Text(
                        'Gerenciar no plugin',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    )
                  else if (fleetEntries.isNotEmpty)
                    OutlinedButton.icon(
                      style: OutlinedButton.styleFrom(
                        foregroundColor: semantics.plugin,
                        side: BorderSide(color: semantics.plugin),
                      ),
                      onPressed: onOpenFleetTab,
                      icon: const Icon(Icons.router_outlined, size: 17),
                      label: const Text(
                        'Abrir APs e Redes',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                ],
              )
            else
              const WifiAdminNoticePanel(
                message:
                    'Peça a um administrador para vincular roteadores Wi-Fi a um provedor ativo.',
              ),
          ],
        ),
      ),
    );
  }

  Widget _buildDeviceOnlySources(
    BuildContext context, {
    required bool canManagePlugins,
    required GoRouter? router,
  }) {
    final semantics = context.semanticColors;
    final deviceOnlyEntries = sources.activeDeviceOnlyEntries;

    return _buildCenteredCard(
      SectionCard(
        title: 'Provedor Wi-Fi ativo funciona por equipamento',
        subtitle:
            'Os plugins Wi-Fi ativos operam por dispositivo individual '
            '(sem gestão centralizada em frota).',
        icon: Icons.devices_other_outlined,
        iconTone: SemanticTone.plugin,
        trailing: const SemanticChip(
          label: 'Por equipamento',
          tone: SemanticTone.plugin,
          icon: Icons.extension_outlined,
          compact: true,
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Wrap(
              spacing: 8,
              runSpacing: 6,
              children: <Widget>[
                for (final entry in deviceOnlyEntries)
                  SemanticChip(
                    label: entry.source.name,
                    tone: SemanticTone.plugin,
                    icon: entry.source.icon,
                    compact: true,
                  ),
              ],
            ),
            const SizedBox(height: 12),
            NestedPanel(
              tone: SemanticTone.plugin,
              child: Text(
                'Abra o roteador ou ponto de acesso em Dispositivos e instale '
                'o plugin na aba Plugins do equipamento para enviar sinais e '
                'clientes Wi-Fi para esta Central.',
                style: context.textTheme.bodySmall?.copyWith(height: 1.4),
              ),
            ),
            const SizedBox(height: 14),
            if (canManagePlugins)
              SymmetricalActionBar(
                children: <Widget>[
                  if (router != null)
                    FilledButton.icon(
                      style: FilledButton.styleFrom(
                        backgroundColor: semantics.plugin,
                        foregroundColor: semantics.onPlugin,
                      ),
                      onPressed: () => router.go('/devices'),
                      icon: const Icon(Icons.devices_outlined, size: 18),
                      label: const Text(
                        'Abrir Dispositivos',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                  if (router != null)
                    OutlinedButton.icon(
                      style: OutlinedButton.styleFrom(
                        foregroundColor: semantics.plugin,
                        side: BorderSide(color: semantics.plugin),
                      ),
                      onPressed: () => router.go('/plugins'),
                      icon: const Icon(Icons.extension_outlined, size: 18),
                      label: const Text(
                        'Biblioteca de Plugins',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                ],
              )
            else
              const WifiAdminNoticePanel(
                message:
                    'Peça a um administrador para instalar o plugin Wi-Fi na aba Plugins de cada equipamento.',
              ),
          ],
        ),
      ),
    );
  }

  Widget _buildProvidersInactive(
    BuildContext context, {
    required bool canManagePlugins,
  }) {
    return _buildCenteredCard(
      SectionCard(
        title: 'Provedor Wi-Fi disponível está desativado',
        subtitle:
            'Ative um plugin com capacidade Wi-Fi para conectar roteadores, '
            'gerenciar redes (SSIDs) e receber sinais ao vivo.',
        icon: Icons.extension_off_outlined,
        iconTone: SemanticTone.plugin,
        trailing: const SemanticChip(
          label: 'Plugin inativo',
          tone: SemanticTone.plugin,
          compact: true,
        ),
        child: WifiInactiveSourcesPanel(
          entries: sources.inactiveEntries,
          canManagePlugins: canManagePlugins,
          showPrimaryActions: true,
        ),
      ),
    );
  }

  Widget _buildApsMissingAccess(BuildContext context, bool canManagePlugins) {
    final semantics = context.semanticColors;
    final total = sources.totalConfiguredAps;
    final missing = sources.totalMissingAccessAps;

    return _buildCenteredCard(
      SectionCard(
        title: 'APs configurados aguardando acesso',
        subtitle:
            '${countNoun(total, 'roteador vinculado', 'roteadores vinculados')}, '
            'porém ${countNoun(missing, 'precisa', 'precisam')} de credenciais de acesso '
            'para iniciar a leitura de sinais e clientes.',
        icon: Icons.vpn_key_outlined,
        iconTone: SemanticTone.plugin,
        trailing: SemanticChip(
          label: countNoun(missing, 'sem acesso', 'sem acesso'),
          tone: SemanticTone.warning,
          compact: true,
        ),
        child: SymmetricalActionBar(
          children: <Widget>[
            FilledButton.icon(
              style: FilledButton.styleFrom(
                backgroundColor: semantics.plugin,
                foregroundColor: semantics.onPlugin,
              ),
              onPressed: onOpenFleetTab,
              icon: const Icon(Icons.vpn_key_outlined, size: 18),
              label: Text(
                canManagePlugins
                    ? 'Configurar acesso dos APs'
                    : 'Ver APs e Redes',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
          ],
        ),
      ),
    );
  }

  Widget _buildApsAwaitingRead(
    BuildContext context,
    WidgetRef ref, {
    required bool canWrite,
  }) {
    final semantics = context.semanticColors;
    final failedDevices = wifi.devices
        .where((d) => d.status == 'failed' && d.error != null)
        .toList(growable: false);
    final configuredCount = sources.totalConfiguredAps > 0
        ? sources.totalConfiguredAps
        : wifi.devices.length;
    final missingAccess = sources.totalMissingAccessAps;

    return _buildCenteredCard(
      SectionCard(
        title: isMapContext
            ? 'APs configurados, aguardando snapshots ao vivo'
            : 'APs configurados, aguardando leitura',
        subtitle:
            '${countNoun(configuredCount, 'roteador configurado', 'roteadores configurados')}'
            '${missingAccess > 0 ? ' · ${countNoun(missingAccess, 'sem acesso', 'sem acesso')}' : ''}. '
            'As estações chegam automaticamente via SSE assim que a leitura concluir.',
        icon: isMapContext ? Icons.radar : Icons.wifi_tethering,
        iconTone: SemanticTone.plugin,
        trailing: SemanticChip(
          label: countNoun(configuredCount, 'AP', 'APs'),
          tone: SemanticTone.plugin,
          compact: true,
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            if (failedDevices.isNotEmpty) ...<Widget>[
              NestedPanel(
                tone: SemanticTone.warning,
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    for (final dev in failedDevices.take(3))
                      Text(
                        '${dev.deviceName}: ${dev.error}',
                        style: context.textTheme.bodySmall,
                      ),
                  ],
                ),
              ),
              const SizedBox(height: 12),
            ],
            SymmetricalActionBar(
              children: <Widget>[
                if (canWrite)
                  FilledButton.icon(
                    style: FilledButton.styleFrom(
                      backgroundColor: semantics.plugin,
                      foregroundColor: semantics.onPlugin,
                    ),
                    onPressed: wifi.requesting
                        ? null
                        : () =>
                              ref.read(wifiClientsProvider.notifier).refresh(),
                    icon: const Icon(Icons.refresh, size: 18),
                    label: const Text(
                      'Solicitar leitura agora',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                OutlinedButton.icon(
                  style: OutlinedButton.styleFrom(
                    foregroundColor: semantics.plugin,
                    side: BorderSide(color: semantics.plugin),
                  ),
                  onPressed: onOpenFleetTab,
                  icon: const Icon(Icons.router_outlined, size: 18),
                  label: const Text(
                    'Gerenciar APs e Redes',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              ],
            ),
          ],
        ),
      ),
    );
  }

  Widget _buildNoClientsConnected(
    BuildContext context,
    WidgetRef ref, {
    required bool canWrite,
  }) {
    final semantics = context.semanticColors;
    final devices = wifi.devices;
    final apNames = devices.map((d) => d.deviceName).take(4).join(', ');
    final extraCount = devices.length > 4 ? ' +${devices.length - 4}' : '';

    return _buildCenteredCard(
      SectionCard(
        title: 'Nenhum cliente conectado agora',
        subtitle:
            '${countNoun(devices.length, 'AP monitorado', 'APs monitorados')}'
            '${apNames.isNotEmpty ? ' ($apNames$extraCount)' : ''}. '
            'Novas associações aparecem automaticamente em tempo real via SSE.',
        icon: Icons.wifi_find,
        iconTone: SemanticTone.plugin,
        trailing: SemanticChip(
          label: countNoun(devices.length, 'AP online', 'APs online'),
          tone: SemanticTone.success,
          compact: true,
        ),
        child: SymmetricalActionBar(
          children: <Widget>[
            if (canWrite)
              FilledButton.icon(
                style: FilledButton.styleFrom(
                  backgroundColor: semantics.plugin,
                  foregroundColor: semantics.onPlugin,
                ),
                onPressed: wifi.requesting
                    ? null
                    : () => ref.read(wifiClientsProvider.notifier).refresh(),
                icon: const Icon(Icons.refresh, size: 18),
                label: const Text(
                  'Solicitar leitura agora',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            OutlinedButton.icon(
              style: OutlinedButton.styleFrom(
                foregroundColor: semantics.plugin,
                side: BorderSide(color: semantics.plugin),
              ),
              onPressed: onOpenFleetTab,
              icon: const Icon(Icons.router_outlined, size: 18),
              label: const Text(
                'Gerenciar APs e Redes',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
          ],
        ),
      ),
    );
  }
}
