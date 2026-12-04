import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_hub_empty_state.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_hub_logic.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_inactive_sources_panel.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Aba "APs e Redes" da Central Wi-Fi (`/wifi?tab=fleet`).
///
/// Consome qualquer provedor registrado em [WifiSourceRegistry] via contrato
/// genérico (ADR 017) — zero `if slug` hardcoded. Quando múltiplos provedores
/// Wi-Fi estão ativos, permite alternar entre eles com cor fixa `SemanticTone.plugin`.
class WifiHubFleetTab extends ConsumerStatefulWidget {
  const WifiHubFleetTab({
    super.key,
    required this.wifi,
    required this.sources,
    required this.onFleetChanged,
    required this.onRetrySources,
  });

  final WifiClientsState wifi;
  final WifiHubSourcesSummary sources;
  final VoidCallback onFleetChanged;
  final VoidCallback onRetrySources;

  @override
  ConsumerState<WifiHubFleetTab> createState() => _WifiHubFleetTabState();
}

class _WifiHubFleetTabState extends ConsumerState<WifiHubFleetTab> {
  String? _selectedSourceId;

  @override
  Widget build(BuildContext context) {
    final sources = widget.sources;
    final fleetEntries = sources.activeFleetEntries;
    final deviceOnlyEntries = sources.activeDeviceOnlyEntries;
    final inactiveEntries = sources.inactiveEntries;
    final canManagePlugins = ref.watch(authProvider).canManagePlugins;
    final semantics = context.semanticColors;
    final router = GoRouter.maybeOf(context);

    if (sources.loading && sources.entries.isEmpty) {
      return const LoadingStateView(message: 'Carregando provedores Wi-Fi...');
    }

    if (sources.error != null && sources.entries.isEmpty) {
      return WifiHubEmptyState(
        scenario: WifiHubEmptyScenario.loadFailed,
        wifi: widget.wifi,
        sources: sources,
        onClearFilters: () {},
        onOpenFleetTab: () {},
        onRouterAdded: widget.onFleetChanged,
        onRetrySources: widget.onRetrySources,
      );
    }

    if (fleetEntries.isEmpty && deviceOnlyEntries.isEmpty) {
      final scenario = inactiveEntries.isNotEmpty
          ? WifiHubEmptyScenario.providersInactive
          : WifiHubEmptyScenario.noProvidersAvailable;
      return WifiHubEmptyState(
        scenario: scenario,
        wifi: widget.wifi,
        sources: sources,
        onClearFilters: () {},
        onOpenFleetTab: () {},
        onRouterAdded: widget.onFleetChanged,
        onRetrySources: widget.onRetrySources,
      );
    }

    final selectedFleet = fleetEntries.isNotEmpty
        ? fleetEntries.firstWhere(
            (e) => e.source.id == _selectedSourceId,
            orElse: () => fleetEntries.first,
          )
        : null;

    return CustomScrollView(
      slivers: <Widget>[
        SliverPadding(
          padding: const EdgeInsets.only(top: 12, bottom: 20),
          sliver: SliverList.list(
            children: <Widget>[
              if (fleetEntries.length > 1) ...<Widget>[
                SingleChildScrollView(
                  scrollDirection: Axis.horizontal,
                  child: Row(
                    children: <Widget>[
                      for (var i = 0; i < fleetEntries.length; i++) ...<Widget>[
                        if (i > 0) const SizedBox(width: 8),
                        ChoiceChip(
                          avatar: Icon(
                            fleetEntries[i].source.icon,
                            size: 16,
                            color:
                                selectedFleet?.source.id ==
                                    fleetEntries[i].source.id
                                ? semantics.onPluginContainer
                                : semantics.plugin,
                          ),
                          label: Text(
                            '${fleetEntries[i].source.name} '
                            '(${fleetEntries[i].source.memberCount})',
                          ),
                          selected:
                              selectedFleet?.source.id ==
                              fleetEntries[i].source.id,
                          selectedColor: semantics.pluginContainer,
                          labelStyle: TextStyle(
                            fontWeight: FontWeight.w700,
                            color:
                                selectedFleet?.source.id ==
                                    fleetEntries[i].source.id
                                ? semantics.onPluginContainer
                                : context.colorScheme.onSurface,
                          ),
                          side: BorderSide(
                            color:
                                selectedFleet?.source.id ==
                                    fleetEntries[i].source.id
                                ? semantics.plugin
                                : context.colorScheme.outlineVariant,
                          ),
                          onSelected: (_) => setState(
                            () => _selectedSourceId = fleetEntries[i].source.id,
                          ),
                        ),
                      ],
                    ],
                  ),
                ),
                const SizedBox(height: 12),
              ],
              if (selectedFleet != null &&
                  selectedFleet.provider.managementBuilder != null)
                selectedFleet.provider.managementBuilder!(
                  context,
                  ref,
                  selectedFleet.source,
                  onFleetChanged: widget.onFleetChanged,
                ),
              if (deviceOnlyEntries.isNotEmpty) ...<Widget>[
                if (selectedFleet != null) const SizedBox(height: 14),
                SectionCard(
                  title: 'Provedores Wi-Fi por equipamento',
                  subtitle:
                      'Estes plugins fornecem telemetria Wi-Fi quando instalados '
                      'individualmente em um dispositivo.',
                  icon: Icons.extension_outlined,
                  iconTone: SemanticTone.plugin,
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
                      if (router != null) ...<Widget>[
                        const SizedBox(height: 12),
                        Align(
                          alignment: Alignment.centerLeft,
                          child: OutlinedButton.icon(
                            style: OutlinedButton.styleFrom(
                              foregroundColor: semantics.plugin,
                              side: BorderSide(color: semantics.plugin),
                            ),
                            onPressed: () => router.go('/devices'),
                            icon: const Icon(Icons.devices_outlined, size: 18),
                            label: const Text('Abrir Dispositivos'),
                          ),
                        ),
                      ],
                    ],
                  ),
                ),
              ],
              if (inactiveEntries.isNotEmpty) ...<Widget>[
                const SizedBox(height: 14),
                SectionCard(
                  title: 'Outros provedores Wi-Fi disponíveis',
                  subtitle:
                      '${countNoun(inactiveEntries.length, 'plugin Wi-Fi inativo', 'plugins Wi-Fi inativos')} '
                      'na biblioteca.',
                  icon: Icons.extension_off_outlined,
                  iconTone: SemanticTone.plugin,
                  child: WifiInactiveSourcesPanel(
                    entries: inactiveEntries,
                    canManagePlugins: canManagePlugins,
                    showPrimaryActions: false,
                  ),
                ),
              ],
            ],
          ),
        ),
      ],
    );
  }
}
