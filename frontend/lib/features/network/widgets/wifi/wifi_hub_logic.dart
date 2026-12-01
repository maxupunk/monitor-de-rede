import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/areas/area_contribution.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';

/// Cenários determinísticos de estado vazio da Central Wi-Fi.
enum WifiHubEmptyScenario {
  /// Existem estações conectadas, mas os filtros/busca atuais ocultaram todas.
  filteredOut,

  /// Ainda consultando os provedores Wi-Fi registrados.
  loadingSources,

  /// Falha ao consultar os provedores Wi-Fi na biblioteca.
  loadFailed,

  /// Nenhum provedor Wi-Fi (ex.: plugin `wifi: true`) instalado no sistema.
  noProvidersAvailable,

  /// Há provedor(es) Wi-Fi disponível(is), porém nenhum está ativo.
  providersInactive,

  /// Há provedor(es) Wi-Fi ativo(s), porém operam apenas por equipamento individual.
  deviceOnlySources,

  /// Há provedor(es) Wi-Fi ativo(s) com frota, porém nenhum roteador/AP vinculado ainda.
  noApsConfigured,

  /// Existem APs configurados, mas todos aguardam credenciais de acesso.
  apsMissingAccess,

  /// Existem APs configurados, porém ainda aguardando leitura ou com falha.
  apsAwaitingRead,

  /// APs configurados e lidos com sucesso, porém sem clientes conectados agora.
  noClientsConnected,
}

/// Par (provedor registrado + fonte Wi-Fi concreta descoberta por ele).
@immutable
class WifiHubSourceEntry {
  const WifiHubSourceEntry({required this.provider, required this.source});

  final WifiSourceProviderContribution provider;
  final WifiSourceInfo source;
}

/// Agregado reativo de todas as fontes Wi-Fi registradas na área Rede.
@immutable
class WifiHubSourcesSummary {
  const WifiHubSourcesSummary({
    this.entries = const <WifiHubSourceEntry>[],
    this.loading = false,
    this.error,
  });

  final List<WifiHubSourceEntry> entries;
  final bool loading;
  final String? error;

  List<WifiHubSourceEntry> get activeEntries =>
      entries.where((e) => e.source.isActive).toList(growable: false);

  List<WifiHubSourceEntry> get activeFleetEntries => entries
      .where((e) => e.source.isActive && e.source.supportsFleet)
      .toList(growable: false);

  List<WifiHubSourceEntry> get activeDeviceOnlyEntries => entries
      .where((e) => e.source.isActive && !e.source.supportsFleet)
      .toList(growable: false);

  List<WifiHubSourceEntry> get inactiveEntries =>
      entries.where((e) => !e.source.isActive).toList(growable: false);

  int get totalConfiguredAps =>
      activeEntries.fold<int>(0, (sum, e) => sum + e.source.memberCount);

  int get totalReadyAps =>
      activeEntries.fold<int>(0, (sum, e) => sum + e.source.readyMemberCount);

  int get totalMissingAccessAps => activeEntries.fold<int>(
    0,
    (sum, e) => sum + e.source.missingAccessMemberCount,
  );

  int get totalCandidates => activeFleetEntries.fold<int>(
    0,
    (sum, e) => sum + e.source.candidateCount,
  );

  bool get anyFleetLoaded =>
      activeFleetEntries.any((e) => e.source.fleetLoaded);

  /// Cria o resumo a partir de um único par `(provider, snapshot)`.
  factory WifiHubSourcesSummary.fromSnapshot(
    WifiSourceProviderContribution provider,
    WifiSourcesSnapshot snapshot,
  ) {
    return WifiHubSourcesSummary(
      entries: List<WifiHubSourceEntry>.unmodifiable(
        snapshot.sources.map(
          (source) => WifiHubSourceEntry(provider: provider, source: source),
        ),
      ),
      loading: snapshot.loading,
      error: snapshot.error,
    );
  }

  /// Agrega os snapshots reativos de todos os provedores Wi-Fi registrados.
  static WifiHubSourcesSummary watchAll(
    WidgetRef ref,
    List<WifiSourceProviderContribution> providers,
  ) {
    final entries = <WifiHubSourceEntry>[];
    var loading = false;
    String? error;

    for (final provider in providers) {
      final snap = provider.watchSources(ref);
      if (snap.loading) loading = true;
      error ??= snap.error;
      for (final source in snap.sources) {
        entries.add(WifiHubSourceEntry(provider: provider, source: source));
      }
    }

    return WifiHubSourcesSummary(
      entries: List<WifiHubSourceEntry>.unmodifiable(entries),
      loading: loading,
      error: error,
    );
  }
}

/// Resolve o índice inicial da aba de `/wifi` a partir do query param `tab`.
///
/// - `0` = Clientes (Lista)
/// - `1` = Mapa de Sinal (mantém compatibilidade com `?tab=map`)
/// - `2` = APs e Redes (`?tab=fleet`, `?tab=aps`, `?tab=routers`, `?tab=networks`)
int resolveWifiInitialTabIndex(String? initialTab) {
  switch (initialTab?.trim().toLowerCase()) {
    case 'map':
      return 1;
    case 'fleet':
    case 'aps':
    case 'routers':
    case 'networks':
      return 2;
    default:
      return 0;
  }
}

/// Classifica qual estado vazio deve ser apresentado na Central Wi-Fi.
WifiHubEmptyScenario classifyWifiHubEmptyScenario({
  required WifiClientsState wifi,
  required WifiHubSourcesSummary sources,
  required int filteredRowCount,
}) {
  if (wifi.rows.isNotEmpty && filteredRowCount == 0) {
    return WifiHubEmptyScenario.filteredOut;
  }

  if (wifi.devices.isNotEmpty) {
    final anyOk = wifi.devices.any((d) => d.status == 'ok');
    if (anyOk) {
      return WifiHubEmptyScenario.noClientsConnected;
    }
    return WifiHubEmptyScenario.apsAwaitingRead;
  }

  if (sources.loading && sources.entries.isEmpty) {
    return WifiHubEmptyScenario.loadingSources;
  }

  if (sources.error != null && sources.entries.isEmpty) {
    return WifiHubEmptyScenario.loadFailed;
  }

  if (sources.totalConfiguredAps > 0) {
    if (sources.totalMissingAccessAps > 0 && sources.totalReadyAps == 0) {
      return WifiHubEmptyScenario.apsMissingAccess;
    }
    return WifiHubEmptyScenario.apsAwaitingRead;
  }

  if (sources.activeFleetEntries.isNotEmpty) {
    return WifiHubEmptyScenario.noApsConfigured;
  }

  if (sources.activeEntries.isNotEmpty) {
    return WifiHubEmptyScenario.deviceOnlySources;
  }

  if (sources.inactiveEntries.isNotEmpty) {
    return WifiHubEmptyScenario.providersInactive;
  }

  return WifiHubEmptyScenario.noProvidersAvailable;
}
