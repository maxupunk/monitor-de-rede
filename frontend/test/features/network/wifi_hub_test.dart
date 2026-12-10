import 'dart:async';

import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/areas/area_contribution.dart';
import 'package:netmonitor_app/areas/area_registry.dart';
import 'package:netmonitor_app/areas/composition_registries.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/areas/areas_provider.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/network/models/wifi_models.dart';
import 'package:netmonitor_app/features/network/pages/wifi_clients_page.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';
import 'package:netmonitor_app/features/network/widgets/network_settings_cards.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_hub_empty_state.dart';
import 'package:netmonitor_app/features/plugins/data/plugins_repository.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/pages/plugin_app_page.dart';
import 'package:netmonitor_app/features/plugins/providers/plugin_apps_provider.dart';
import 'package:netmonitor_app/features/plugins/providers/plugins_provider.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_app_tabs.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_fleet_embedded_view.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_wifi_source_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _AdminAuthStub extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 'test-token',
    initialized: true,
    currentArea: ProductArea.network,
    user: AuthUser(
      id: 1,
      email: 'admin@netmonitor.local',
      fullName: 'Admin',
      role: UserRole.admin,
    ),
  );
}

class _ViewerAuthStub extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 'viewer-token',
    initialized: true,
    currentArea: ProductArea.network,
    user: AuthUser(
      id: 2,
      email: 'viewer@netmonitor.local',
      fullName: 'Leitor',
      role: UserRole.viewer,
      areaRoles: <ProductArea, UserRole>{ProductArea.network: UserRole.viewer},
    ),
  );
}

class _TestPluginsRepository implements PluginsRepository {
  _TestPluginsRepository({
    this.libraryHandler,
    this.appsHandler,
    this.fleetHandler,
    this.runFleetActionHandler,
    this.lifecycleHandler,
  });

  Future<List<PluginSummary>> Function()? libraryHandler;
  Future<List<PluginApp>> Function()? appsHandler;
  Future<FleetView> Function(int pluginId)? fleetHandler;
  Future<int> Function(int pluginId, String action, List<int> deviceIds)?
  runFleetActionHandler;
  Future<PluginDetail> Function(int id, String step)? lifecycleHandler;

  int fetchLibraryCalls = 0;
  int fetchAppsCalls = 0;
  final List<int> fetchFleetCalls = <int>[];
  final List<(int, String, List<int>)> runFleetActionCalls =
      <(int, String, List<int>)>[];

  @override
  Future<List<PluginSummary>> fetchLibrary() async {
    fetchLibraryCalls++;
    if (libraryHandler != null) return libraryHandler!();
    return const <PluginSummary>[];
  }

  @override
  Future<List<PluginApp>> fetchApps() async {
    fetchAppsCalls++;
    if (appsHandler != null) return appsHandler!();
    return const <PluginApp>[];
  }

  @override
  Future<FleetView> fetchFleet(int pluginId) async {
    fetchFleetCalls.add(pluginId);
    if (fleetHandler != null) return fleetHandler!(pluginId);
    throw StateError('Fleet #$pluginId not configured');
  }

  @override
  Future<int> runFleetAction({
    required int pluginId,
    required String action,
    required List<int> deviceIds,
    required bool confirmWrite,
    Map<String, dynamic> params = const <String, dynamic>{},
    Map<int, Map<String, dynamic>>? deviceParams,
  }) async {
    runFleetActionCalls.add((pluginId, action, List<int>.from(deviceIds)));
    if (runFleetActionHandler != null) {
      return runFleetActionHandler!(pluginId, action, deviceIds);
    }
    return 100 + runFleetActionCalls.length;
  }

  @override
  Future<PluginDetail> lifecycle(int id, String step) async {
    if (lifecycleHandler != null) return lifecycleHandler!(id, step);
    throw StateError('lifecycle not configured');
  }

  @override
  Future<DevicePluginsView> installOnDevice(int deviceId, int pluginId) async =>
      DevicePluginsView(deviceId: deviceId, platform: 'openwrt');

  @override
  Future<DevicePluginsView> uninstallFromDevice(
    int deviceId,
    int pluginId,
  ) async => DevicePluginsView(deviceId: deviceId, platform: 'openwrt');

  @override
  Future<PluginDetail> fetchDetail(int id) async => const PluginDetail(
    summary: PluginSummary(
      id: 0,
      slug: 'stub',
      name: 'Stub',
      version: '1.0.0',
      status: 'active',
    ),
    package: PluginPackage(manifest: <String, dynamic>{}, script: ''),
  );

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _AllAreasStub extends AreasNotifier {
  @override
  AreasState build() => const AreasState();
}

class _StubSseService extends SseService {
  final List<String> acquired = <String>[];

  @override
  RealtimeState build() => const RealtimeState();

  @override
  VoidCallback acquireInterest(String interest) {
    acquired.add(interest);
    return () {};
  }
}

class _FakeWifiClientsNotifier extends WifiClientsNotifier {
  _FakeWifiClientsNotifier([this._initial = const WifiClientsState()]);

  final WifiClientsState _initial;
  int refreshCalls = 0;

  @override
  WifiClientsState build() => _initial;

  @override
  Future<bool> refresh({int? deviceId}) async {
    refreshCalls++;
    return true;
  }
}

class _FakeWifiSettingsNotifier extends WifiSettingsNotifier {
  @override
  WifiSettingsState build() =>
      const WifiSettingsState(settings: WifiSettingsModel());

  @override
  Future<void> fetch() async {}
}

class _FakePluginsNotifier extends PluginsNotifier {
  _FakePluginsNotifier(this._initial);

  final PluginsState _initial;
  final List<(int, String)> lifecycleCalls = <(int, String)>[];

  @override
  PluginsState build() => _initial;

  @override
  Future<void> fetchLibrary() async {}

  @override
  Future<PluginDetail> lifecycle(
    int id,
    String step, {
    int? refreshDeviceId,
  }) async {
    lifecycleCalls.add((id, step));
    final current = state.library.firstWhere((p) => p.id == id);
    final updated = PluginSummary(
      id: current.id,
      slug: current.slug,
      name: current.name,
      version: current.version,
      description: current.description,
      source: current.source,
      status: (step == 'enable' || step == 'promote') ? 'active' : 'disabled',
      surfaces: current.surfaces,
      fleet: current.fleet,
      wifi: current.wifi,
      actions: current.actions,
      transports: current.transports,
    );
    state = state.copyWith(
      library: state.library
          .map((p) => p.id == id ? updated : p)
          .toList(growable: false),
    );
    return PluginDetail(
      summary: updated,
      package: const PluginPackage(manifest: <String, dynamic>{}, script: ''),
    );
  }
}

class _FakePluginAppsNotifier extends PluginAppsNotifier {
  _FakePluginAppsNotifier(this._initial, {this.onLoadFleet});

  final PluginAppsState _initial;
  final FleetView? Function(int pluginId)? onLoadFleet;
  final List<(int, int)> addedMembers = <(int, int)>[];
  final List<int> loadedFleets = <int>[];

  @override
  PluginAppsState build() => _initial;

  @override
  Future<void> fetchApps() async {}

  @override
  Future<void> loadFleet(int pluginId) async {
    loadedFleets.add(pluginId);
    final resolved = onLoadFleet?.call(pluginId);
    if (resolved != null) {
      state = state.copyWith(
        fleets: <int, FleetView>{...state.fleets, pluginId: resolved},
      );
    }
  }

  @override
  Future<void> addMember(int pluginId, int deviceId) async {
    addedMembers.add((pluginId, deviceId));
    final fleet = state.fleets[pluginId];
    if (fleet == null) return;
    final cand = fleet.candidates
        .where((c) => c.deviceId == deviceId)
        .firstOrNull;
    final nextMembers = <FleetMember>[
      ...fleet.members,
      FleetMember(
        deviceId: deviceId,
        deviceName: cand?.deviceName ?? 'AP #$deviceId',
        ipAddress: cand?.ipAddress ?? '10.0.0.50',
        credentialsReady: true,
      ),
    ];
    final nextCandidates = fleet.candidates
        .where((c) => c.deviceId != deviceId)
        .toList(growable: false);
    state = state.copyWith(
      fleets: <int, FleetView>{
        ...state.fleets,
        pluginId: fleet.copyWith(
          members: nextMembers,
          candidates: nextCandidates,
        ),
      },
    );
  }

  @override
  Future<int> runAction({
    required int pluginId,
    required String action,
    required List<int> deviceIds,
    required bool confirmWrite,
    Map<String, dynamic> params = const <String, dynamic>{},
    Map<int, Map<String, dynamic>>? deviceParams,
  }) async => 1;
}

PluginSummary _fictionalWifiPlugin({
  required int id,
  required String slug,
  required String name,
  required String fleetTitle,
  String status = 'active',
  String source = 'builtin',
  bool withFleet = true,
}) {
  return PluginSummary(
    id: id,
    slug: slug,
    name: name,
    version: '1.0.0',
    description: 'Provedor Wi-Fi $name para testes sem slug fixo.',
    source: source,
    status: status,
    transports: const <String>['ssh'],
    surfaces: withFleet
        ? const <String>['device', 'fleet']
        : const <String>['device'],
    wifi: true,
    fleet: withFleet
        ? PluginFleetSpec(
            title: fleetTitle,
            statusAction: 'status',
            list: const PluginItemListSpec(
              title: 'Redes',
              itemsKey: 'networks',
              itemKey: 'ssid',
            ),
          )
        : null,
  );
}

Widget _wrapRouterApp({
  required Widget home,
  required List<Override> overrides,
  void Function(String location)? onNavigate,
}) {
  final router = GoRouter(
    initialLocation: '/wifi',
    routes: <RouteBase>[
      GoRoute(
        path: '/wifi',
        builder: (_, state) {
          onNavigate?.call(state.uri.toString());
          return Scaffold(body: home);
        },
      ),
      GoRoute(
        path: '/devices',
        builder: (_, state) {
          onNavigate?.call(state.uri.toString());
          return const Scaffold(body: Text('Rota Dispositivos'));
        },
      ),
      GoRoute(
        path: '/plugins',
        builder: (_, state) {
          onNavigate?.call(state.uri.toString());
          return const Scaffold(body: Text('Rota Plugins'));
        },
      ),
      GoRoute(
        path: '/settings',
        builder: (_, state) {
          onNavigate?.call(state.uri.toString());
          return const Scaffold(body: Text('Rota Configuracoes'));
        },
      ),
      GoRoute(
        path: '/apps/:id',
        builder: (_, state) {
          onNavigate?.call(state.uri.toString());
          return Scaffold(body: Text('App ${state.pathParameters['id']}'));
        },
      ),
    ],
  );
  return ProviderScope(
    key: UniqueKey(),
    overrides: overrides,
    child: MaterialApp.router(theme: AppTheme.light(), routerConfig: router),
  );
}

void main() {
  group('WifiHubLogic & WifiSourceRegistry (ADR 017 / Generic Contract)', () {
    test('resolveWifiInitialTabIndex maps query tabs accurately', () {
      expect(resolveWifiInitialTabIndex(null), 0);
      expect(resolveWifiInitialTabIndex('list'), 0);
      expect(resolveWifiInitialTabIndex('clients'), 0);
      expect(resolveWifiInitialTabIndex('map'), 1);
      expect(resolveWifiInitialTabIndex('fleet'), 2);
      expect(resolveWifiInitialTabIndex('aps'), 2);
      expect(resolveWifiInitialTabIndex('routers'), 2);
      expect(resolveWifiInitialTabIndex('networks'), 2);
    });

    test(
      'WifiSourceRegistry gates plugin Wi-Fi provider by ProductArea.network',
      () {
        final withNetwork = WifiSourceRegistry.resolve(const <ProductArea>{
          ProductArea.core,
          ProductArea.network,
        });
        expect(
          withNetwork.any((p) => p.id == pluginWifiSourceProvider.id),
          isTrue,
        );

        final withoutNetwork = WifiSourceRegistry.resolve(const <ProductArea>{
          ProductArea.core,
          ProductArea.vpn,
        });
        expect(
          withoutNetwork.any((p) => p.id == pluginWifiSourceProvider.id),
          isFalse,
        );
      },
    );

    test(
      'buildWifiSourcesSnapshotFromPlugins discovers arbitrary wifi:true plugins without slug hardcoding',
      () {
        final mtPlugin = _fictionalWifiPlugin(
          id: 41,
          slug: 'mikrotik-capsman',
          name: 'MikroTik CAPsMAN',
          fleetTitle: 'Rede CAPsMAN',
        );
        final nonWifiPlugin = const PluginSummary(
          id: 42,
          slug: 'linux-ssh-status',
          name: 'Linux SSH',
          version: '1.0.0',
          status: 'active',
          wifi: false,
        );
        final unifiDisabled = _fictionalWifiPlugin(
          id: 43,
          slug: 'unifi-controller',
          name: 'UniFi Controller',
          fleetTitle: 'Frota UniFi',
          status: 'disabled',
        );

        final snapshot = buildWifiSourcesSnapshotFromPlugins(
          PluginsState(
            library: <PluginSummary>[mtPlugin, nonWifiPlugin, unifiDisabled],
          ),
          PluginAppsState(
            fleets: <int, FleetView>{
              41: FleetView(
                plugin: mtPlugin,
                members: const <FleetMember>[
                  FleetMember(
                    deviceId: 10,
                    deviceName: 'CAP-01',
                    ipAddress: '10.0.0.10',
                    credentialsReady: true,
                  ),
                  FleetMember(
                    deviceId: 11,
                    deviceName: 'CAP-02',
                    ipAddress: '10.0.0.11',
                    credentialsReady: false,
                    missingTransport: 'ssh',
                  ),
                ],
                candidates: const <FleetCandidate>[
                  FleetCandidate(
                    deviceId: 12,
                    deviceName: 'CAP-03',
                    ipAddress: '10.0.0.12',
                    compatibility: 'likely',
                  ),
                  FleetCandidate(
                    deviceId: 13,
                    deviceName: 'Switch-Incompatible',
                    ipAddress: '10.0.0.13',
                    compatibility: 'incompatible',
                  ),
                ],
              ),
            },
          ),
        );
        final summary = WifiHubSourcesSummary.fromSnapshot(
          pluginWifiSourceProvider,
          snapshot,
        );

        expect(snapshot.sources.length, 2);
        expect(
          snapshot.sources.any((s) => s.id == wifiPluginSourceId(42)),
          isFalse,
        );
        expect(summary.activeFleetEntries.length, 1);
        expect(
          summary.activeFleetEntries.first.source.id,
          wifiPluginSourceId(41),
        );
        expect(summary.activeFleetEntries.first.source.name, 'Rede CAPsMAN');
        expect(summary.totalConfiguredAps, 2);
        expect(summary.totalReadyAps, 1);
        expect(summary.totalMissingAccessAps, 1);
        // Ignora candidatos incompatíveis na contagem de candidatos compatíveis.
        expect(summary.totalCandidates, 1);
        expect(summary.inactiveEntries.length, 1);
        expect(summary.inactiveEntries.first.source.id, wifiPluginSourceId(43));
        expect(summary.inactiveEntries.first.source.canEnableDirectly, isTrue);

        // Erro genérico de ação/dispositivo NÃO contamina `WifiSourcesSnapshot.error`
        // (somente `libraryError` representa falha ao carregar a biblioteca).
        final genericErrSnap = buildWifiSourcesSnapshotFromPlugins(
          const PluginsState(error: 'Falha ao carregar plugins do dispositivo'),
          const PluginAppsState(error: 'Falha em outro aplicativo'),
        );
        expect(genericErrSnap.error, isNull);
        final libErrSnap = buildWifiSourcesSnapshotFromPlugins(
          const PluginsState(libraryError: 'Biblioteca indisponível (503)'),
          const PluginAppsState(),
        );
        expect(libErrSnap.error, 'Biblioteca indisponível (503)');
      },
    );

    test('classifyWifiHubEmptyScenario distinguishes all empty scenarios', () {
      WifiHubSourceEntry mkEntry(WifiSourceInfo info) =>
          WifiHubSourceEntry(provider: pluginWifiSourceProvider, source: info);

      // 1) Filtered out
      final withStation = WifiClientsState(
        snapshots: <int, WifiDeviceSnapshotModel>{
          1: const WifiDeviceSnapshotModel(
            deviceId: 1,
            deviceName: 'AP-1',
            status: 'ok',
            stations: <WifiStationModel>[
              WifiStationModel(
                mac: 'aa:bb:cc:dd:ee:01',
                signalDbm: -55,
                signalGrade: 'excellent',
                health: 'healthy',
                linkScore: 0.9,
              ),
            ],
          ),
        },
      );
      expect(
        classifyWifiHubEmptyScenario(
          wifi: withStation,
          sources: const WifiHubSourcesSummary(),
          filteredRowCount: 0,
        ),
        WifiHubEmptyScenario.filteredOut,
      );

      // 2) Loading sources
      expect(
        classifyWifiHubEmptyScenario(
          wifi: const WifiClientsState(),
          sources: const WifiHubSourcesSummary(loading: true),
          filteredRowCount: 0,
        ),
        WifiHubEmptyScenario.loadingSources,
      );

      // 3) Load failed (erro na biblioteca sem fontes carregadas)
      expect(
        classifyWifiHubEmptyScenario(
          wifi: const WifiClientsState(),
          sources: const WifiHubSourcesSummary(error: 'Falha HTTP 503'),
          filteredRowCount: 0,
        ),
        WifiHubEmptyScenario.loadFailed,
      );

      // 4) No providers installed
      expect(
        classifyWifiHubEmptyScenario(
          wifi: const WifiClientsState(),
          sources: const WifiHubSourcesSummary(),
          filteredRowCount: 0,
        ),
        WifiHubEmptyScenario.noProvidersAvailable,
      );

      // 5) Providers available but inactive
      expect(
        classifyWifiHubEmptyScenario(
          wifi: const WifiClientsState(),
          sources: WifiHubSourcesSummary(
            entries: <WifiHubSourceEntry>[
              mkEntry(
                const WifiSourceInfo(
                  id: 'plugin:1',
                  name: 'CAPsMAN',
                  status: 'disabled',
                  supportsFleet: true,
                ),
              ),
            ],
          ),
          filteredRowCount: 0,
        ),
        WifiHubEmptyScenario.providersInactive,
      );

      // 6) Active provider operating only per-device (without fleet surface)
      expect(
        classifyWifiHubEmptyScenario(
          wifi: const WifiClientsState(),
          sources: WifiHubSourcesSummary(
            entries: <WifiHubSourceEntry>[
              mkEntry(
                const WifiSourceInfo(
                  id: 'plugin:2',
                  name: 'Wi-Fi Por Equipamento',
                  status: 'active',
                  supportsFleet: false,
                ),
              ),
            ],
          ),
          filteredRowCount: 0,
        ),
        WifiHubEmptyScenario.deviceOnlySources,
      );

      // 7) Active fleet provider with 0 APs
      expect(
        classifyWifiHubEmptyScenario(
          wifi: const WifiClientsState(),
          sources: WifiHubSourcesSummary(
            entries: <WifiHubSourceEntry>[
              mkEntry(
                const WifiSourceInfo(
                  id: 'plugin:1',
                  name: 'CAPsMAN',
                  status: 'active',
                  supportsFleet: true,
                  memberCount: 0,
                ),
              ),
            ],
          ),
          filteredRowCount: 0,
        ),
        WifiHubEmptyScenario.noApsConfigured,
      );

      // 8) APs configured but missing access credentials
      expect(
        classifyWifiHubEmptyScenario(
          wifi: const WifiClientsState(),
          sources: WifiHubSourcesSummary(
            entries: <WifiHubSourceEntry>[
              mkEntry(
                const WifiSourceInfo(
                  id: 'plugin:1',
                  name: 'CAPsMAN',
                  status: 'active',
                  supportsFleet: true,
                  memberCount: 2,
                  readyMemberCount: 0,
                  missingAccessMemberCount: 2,
                ),
              ),
            ],
          ),
          filteredRowCount: 0,
        ),
        WifiHubEmptyScenario.apsMissingAccess,
      );

      // 9) APs configured and ready, awaiting read
      expect(
        classifyWifiHubEmptyScenario(
          wifi: const WifiClientsState(),
          sources: WifiHubSourcesSummary(
            entries: <WifiHubSourceEntry>[
              mkEntry(
                const WifiSourceInfo(
                  id: 'plugin:1',
                  name: 'CAPsMAN',
                  status: 'active',
                  supportsFleet: true,
                  memberCount: 1,
                  readyMemberCount: 1,
                ),
              ),
            ],
          ),
          filteredRowCount: 0,
        ),
        WifiHubEmptyScenario.apsAwaitingRead,
      );

      // 10) AP online with ok snapshot and 0 stations
      expect(
        classifyWifiHubEmptyScenario(
          wifi: const WifiClientsState(
            snapshots: <int, WifiDeviceSnapshotModel>{
              1: WifiDeviceSnapshotModel(
                deviceId: 1,
                deviceName: 'AP-Sala',
                status: 'ok',
                stations: <WifiStationModel>[],
              ),
            },
          ),
          sources: const WifiHubSourcesSummary(),
          filteredRowCount: 0,
        ),
        WifiHubEmptyScenario.noClientsConnected,
      );
    });
  });

  group('Central Wi-Fi (/wifi) Widget & Contract Integration Tests', () {
    testWidgets(
      'Empty state with active fictional Wi-Fi plugin shows SemanticTone.plugin CTA and opens add-router sheet directly',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final capsman = _fictionalWifiPlugin(
          id: 77,
          slug: 'mikrotik-capsman',
          name: 'MikroTik CAPsMAN',
          fleetTitle: 'CAPsMAN Corporativo',
        );
        final fakeWifi = _FakeWifiClientsNotifier();
        final fakeApps = _FakePluginAppsNotifier(
          PluginAppsState(
            fleets: <int, FleetView>{
              77: FleetView(
                plugin: capsman,
                members: const <FleetMember>[],
                candidates: const <FleetCandidate>[
                  FleetCandidate(
                    deviceId: 201,
                    deviceName: 'RB-Matriz',
                    ipAddress: '10.10.0.1',
                    compatibility: 'likely',
                  ),
                ],
              ),
            },
          ),
        );

        await tester.pumpWidget(
          _wrapRouterApp(
            home: const WifiClientsPage(),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(() => fakeWifi),
              pluginsProvider.overrideWith(
                () => _FakePluginsNotifier(
                  PluginsState(library: <PluginSummary>[capsman]),
                ),
              ),
              pluginAppsProvider.overrideWith(() => fakeApps),
            ],
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('Central Wi-Fi'), findsOneWidget);
        expect(
          find.text('Nenhum roteador ou AP Wi-Fi configurado'),
          findsOneWidget,
        );
        expect(find.text('CAPsMAN Corporativo'), findsOneWidget);
        expect(find.text('Preferências RF'), findsOneWidget);

        // Verifica cor fixa de plugin (SemanticTone.plugin) no CTA principal.
        final addRouterBtn = find.widgetWithText(
          FilledButton,
          'Adicionar roteador/AP',
        );
        expect(addRouterBtn, findsOneWidget);
        final btnWidget = tester.widget<FilledButton>(addRouterBtn);
        expect(
          btnWidget.style?.backgroundColor?.resolve(const <WidgetState>{}),
          AppSemanticColors.light.plugin,
        );

        // Abre o fluxo de vínculo direto em /wifi (sem mandar para /settings?tab=wifi).
        await tester.tap(addRouterBtn);
        await tester.pumpAndSettle();

        expect(find.text('RB-Matriz'), findsOneWidget);
        await tester.tap(find.text('Adicionar à frota'));
        await tester.pumpAndSettle();

        expect(fakeApps.addedMembers, contains((77, 201)));
        expect(fakeWifi.refreshCalls, 1);
      },
    );

    testWidgets(
      'Empty state with disabled Wi-Fi plugin allows inline activation and transitions to add-router state',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final disabledPlugin = _fictionalWifiPlugin(
          id: 88,
          slug: 'vendor-wifi-mesh',
          name: 'Mesh Wi-Fi Lab',
          fleetTitle: 'Rede Mesh Lab',
          status: 'disabled',
          source: 'builtin',
        );
        final fakePlugins = _FakePluginsNotifier(
          PluginsState(library: <PluginSummary>[disabledPlugin]),
        );
        final fakeApps = _FakePluginAppsNotifier(
          const PluginAppsState(),
          onLoadFleet: (id) => FleetView(
            plugin: _fictionalWifiPlugin(
              id: id,
              slug: 'vendor-wifi-mesh',
              name: 'Mesh Wi-Fi Lab',
              fleetTitle: 'Rede Mesh Lab',
              status: 'active',
            ),
          ),
        );

        await tester.pumpWidget(
          _wrapRouterApp(
            home: const WifiClientsPage(),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(_FakeWifiClientsNotifier.new),
              pluginsProvider.overrideWith(() => fakePlugins),
              pluginAppsProvider.overrideWith(() => fakeApps),
            ],
          ),
        );
        await tester.pumpAndSettle();

        expect(
          find.text('Provedor Wi-Fi disponível está desativado'),
          findsOneWidget,
        );
        expect(find.text('Biblioteca de Plugins'), findsOneWidget);

        await tester.tap(find.text('Ativar Rede Mesh Lab'));
        await tester.pumpAndSettle();

        expect(fakePlugins.lifecycleCalls, contains((88, 'enable')));
        expect(fakeApps.loadedFleets, contains(88));
        expect(
          find.text('Nenhum roteador ou AP Wi-Fi configurado'),
          findsOneWidget,
        );
        expect(find.text('Adicionar roteador/AP'), findsOneWidget);
      },
    );

    testWidgets(
      'Differentiates APs missing access vs APs online with 0 clients vs SSE live stations without polling',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final plugin = _fictionalWifiPlugin(
          id: 51,
          slug: 'generic-ap-wifi',
          name: 'Generic AP Wi-Fi',
          fleetTitle: 'Frota AP Genérica',
        );
        final wifiNotifier = _FakeWifiClientsNotifier();

        await tester.pumpWidget(
          _wrapRouterApp(
            home: const WifiClientsPage(),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(() => wifiNotifier),
              pluginsProvider.overrideWith(
                () => _FakePluginsNotifier(
                  PluginsState(library: <PluginSummary>[plugin]),
                ),
              ),
              pluginAppsProvider.overrideWith(
                () => _FakePluginAppsNotifier(
                  PluginAppsState(
                    fleets: <int, FleetView>{
                      51: FleetView(
                        plugin: plugin,
                        members: const <FleetMember>[
                          FleetMember(
                            deviceId: 301,
                            deviceName: 'AP-Recepcao',
                            ipAddress: '10.20.0.10',
                            credentialsReady: false,
                            missingTransport: 'ssh',
                          ),
                        ],
                      ),
                    },
                  ),
                ),
              ),
            ],
          ),
        );
        await tester.pumpAndSettle();

        // 1) AP configurado mas sem credenciais -> pede para configurar acesso.
        expect(find.text('APs configurados aguardando acesso'), findsOneWidget);
        expect(find.text('Configurar acesso dos APs'), findsOneWidget);

        // 2) Snapshot SSE chega com AP online e 0 clientes -> muda sem polling HTTP!
        wifiNotifier.applySnapshot(const <String, dynamic>{
          'deviceId': 301,
          'deviceName': 'AP-Recepcao',
          'status': 'ok',
          'canPing': true,
          'stations': <Map<String, dynamic>>[],
        });
        await tester.pumpAndSettle();

        expect(find.text('Nenhum cliente conectado agora'), findsOneWidget);
        expect(find.textContaining('AP-Recepcao'), findsOneWidget);
        expect(wifiNotifier.refreshCalls, 0);

        // 3) Snapshot SSE chega com estação conectada -> lista atualiza ao vivo!
        wifiNotifier.applySnapshot(const <String, dynamic>{
          'deviceId': 301,
          'deviceName': 'AP-Recepcao',
          'status': 'ok',
          'canPing': true,
          'stations': <Map<String, dynamic>>[
            <String, dynamic>{
              'mac': 'aa:bb:cc:dd:ee:99',
              'hostname': 'Notebook-Dev',
              'ip': '10.20.0.88',
              'ssid': 'Corp-5G',
              'band': '5g',
              'signalDbm': -52,
              'signalGrade': 'excellent',
              'health': 'healthy',
              'linkScore': 0.95,
            },
          ],
        });
        await tester.pumpAndSettle();

        expect(find.text('Notebook-Dev'), findsOneWidget);
        expect(find.bySemanticsLabel('Clientes (1)'), findsOneWidget);
        expect(wifiNotifier.refreshCalls, 0);
      },
    );

    testWidgets(
      'Multi-provider APs e Redes tab switches between fictional Wi-Fi plugins and opens provider picker for adding AP',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final capsman = _fictionalWifiPlugin(
          id: 61,
          slug: 'mikrotik-capsman',
          name: 'MikroTik CAPsMAN',
          fleetTitle: 'CAPsMAN MikroTik',
        );
        final unifi = _fictionalWifiPlugin(
          id: 62,
          slug: 'unifi-controller',
          name: 'UniFi Controller',
          fleetTitle: 'Frota UniFi',
        );

        await tester.pumpWidget(
          _wrapRouterApp(
            home: const WifiClientsPage(initialTab: 'fleet'),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(_FakeWifiClientsNotifier.new),
              pluginsProvider.overrideWith(
                () => _FakePluginsNotifier(
                  PluginsState(library: <PluginSummary>[capsman, unifi]),
                ),
              ),
              pluginAppsProvider.overrideWith(
                () => _FakePluginAppsNotifier(
                  PluginAppsState(
                    fleets: <int, FleetView>{
                      61: FleetView(
                        plugin: capsman,
                        members: const <FleetMember>[
                          FleetMember(
                            deviceId: 1,
                            deviceName: 'CAP-Matriz',
                            ipAddress: '10.0.1.1',
                          ),
                        ],
                        candidates: const <FleetCandidate>[
                          FleetCandidate(
                            deviceId: 11,
                            deviceName: 'CAP-Filial-1',
                            ipAddress: '10.0.1.11',
                            compatibility: 'likely',
                          ),
                          FleetCandidate(
                            deviceId: 12,
                            deviceName: 'CAP-Filial-2',
                            ipAddress: '10.0.1.12',
                            compatibility: 'possible',
                          ),
                          FleetCandidate(
                            deviceId: 13,
                            deviceName: 'Switch-Outro',
                            ipAddress: '10.0.1.13',
                            compatibility: 'incompatible',
                          ),
                        ],
                      ),
                      62: FleetView(
                        plugin: unifi,
                        members: const <FleetMember>[
                          FleetMember(
                            deviceId: 2,
                            deviceName: 'U6-Pro-Sala',
                            ipAddress: '10.0.2.1',
                          ),
                          FleetMember(
                            deviceId: 3,
                            deviceName: 'U6-Lite-Copa',
                            ipAddress: '10.0.2.2',
                          ),
                        ],
                        batches: const <PluginBatchView>[
                          PluginBatchView(
                            id: 90,
                            pluginId: 62,
                            action: 'status',
                            title: 'Estado',
                            status: 'succeeded',
                            finishedAt: '2026-12-01T10:00:00Z',
                            devices: <BatchDevice>[
                              BatchDevice(
                                deviceId: 2,
                                deviceName: 'U6-Pro-Sala',
                                status: 'succeeded',
                                output: <String, dynamic>{
                                  'networks': <Map<String, dynamic>>[
                                    <String, dynamic>{
                                      'ssid': 'Corp-UniFi',
                                      'security': 'WPA3',
                                      'bands': '5 GHz',
                                    },
                                  ],
                                },
                              ),
                            ],
                          ),
                        ],
                      ),
                    },
                  ),
                ),
              ),
            ],
          ),
        );
        await tester.pumpAndSettle();

        expect(find.bySemanticsLabel('APs e Redes (3)'), findsOneWidget);
        expect(find.text('CAP-Matriz'), findsOneWidget);

        // Apenas UM botão de adicionar na aba APs e Redes (sem duplicação e texto padronizado).
        expect(find.text('Adicionar roteador/AP'), findsOneWidget);
        expect(find.text('Adicionar AP'), findsNothing);
        expect(find.textContaining('Adicionar equipamento'), findsNothing);

        // Verifica cor fixa de plugin (SemanticTone.plugin) no botão "Abrir aplicativo".
        final openAppBtn = find.widgetWithText(
          OutlinedButton,
          'Abrir aplicativo',
        );
        expect(openAppBtn, findsOneWidget);
        final openAppWidget = tester.widget<OutlinedButton>(openAppBtn);
        expect(
          openAppWidget.style?.foregroundColor?.resolve(const <WidgetState>{}),
          AppSemanticColors.light.plugin,
        );
        expect(
          openAppWidget.style?.side?.resolve(const <WidgetState>{})?.color,
          AppSemanticColors.light.plugin,
        );

        // Alterna para o segundo provedor Wi-Fi fictício.
        await tester.tap(find.text('Frota UniFi (2)'));
        await tester.pumpAndSettle();
        expect(find.text('U6-Pro-Sala'), findsOneWidget);

        // Abre a visão de Redes (SSIDs) reutilizada do plugin.
        await tester.tap(find.text('Redes'));
        await tester.pumpAndSettle();
        expect(find.text('Corp-UniFi'), findsOneWidget);

        // Botão único "Adicionar roteador/AP" abre o seletor exibindo candidateCount por provedor.
        await tester.tap(find.text('Adicionar roteador/AP'));
        await tester.pumpAndSettle();
        expect(find.text('Escolher provedor Wi-Fi'), findsOneWidget);
        expect(find.text('2 candidatos compatíveis'), findsOneWidget);
        expect(find.text('Nenhum candidato compatível'), findsOneWidget);
      },
    );

    testWidgets(
      'WifiSettingsCard directs operators to Central Wi-Fi (/wifi?tab=fleet) and renders cleanly at 360px',
      (tester) async {
        tester.view.physicalSize = const Size(360, 844);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        String? navigatedTo;
        final router = GoRouter(
          initialLocation: '/settings',
          routes: <RouteBase>[
            GoRoute(
              path: '/settings',
              builder: (_, _) => const Scaffold(
                body: SingleChildScrollView(child: WifiSettingsCard()),
              ),
            ),
            GoRoute(
              path: '/wifi',
              builder: (_, state) {
                navigatedTo = state.uri.toString();
                return const Scaffold(body: Text('Central Wi-Fi Destino'));
              },
            ),
          ],
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              wifiSettingsProvider.overrideWith(_FakeWifiSettingsNotifier.new),
            ],
            child: MaterialApp.router(
              theme: AppTheme.light(),
              routerConfig: router,
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(find.text('Abrir Central Wi-Fi'), findsOneWidget);

        await tester.tap(find.text('Abrir Central Wi-Fi'));
        await tester.pumpAndSettle();
        expect(navigatedTo, '/wifi?tab=fleet');
      },
    );

    testWidgets(
      'Central Wi-Fi renders cleanly at 360px mobile across all 3 tabs without overflow',
      (tester) async {
        tester.view.physicalSize = const Size(360, 800);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final plugin = _fictionalWifiPlugin(
          id: 95,
          slug: 'mobile-wifi-test',
          name: 'Wi-Fi Mobile Test',
          fleetTitle: 'Frota Mobile',
        );

        await tester.pumpWidget(
          _wrapRouterApp(
            home: const WifiClientsPage(),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(_FakeWifiClientsNotifier.new),
              pluginsProvider.overrideWith(
                () => _FakePluginsNotifier(
                  PluginsState(library: <PluginSummary>[plugin]),
                ),
              ),
              pluginAppsProvider.overrideWith(
                () => _FakePluginAppsNotifier(
                  PluginAppsState(
                    fleets: <int, FleetView>{95: FleetView(plugin: plugin)},
                  ),
                ),
              ),
            ],
          ),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        await tester.tap(find.text('Mapa de Sinal'));
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        final fleetTab = find.text('APs e Redes');
        await tester.ensureVisible(fleetTab);
        await tester.tap(fleetTab);
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(find.text('Frota Mobile'), findsOneWidget);
      },
    );
  });

  group('Central Wi-Fi & Plugins — Regression Tests for Review Fixes', () {
    testWidgets(
      '1. Non-admin (/wifi & PluginAppMembersTab) hides admin actions, uses high-contrast info notices, and renders quarantine in SemanticTone.error',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final activePlugin = _fictionalWifiPlugin(
          id: 111,
          slug: 'viewer-active-wifi',
          name: 'Active Wi-Fi',
          fleetTitle: 'Frota Ativa',
        );
        final quarantinedPlugin = _fictionalWifiPlugin(
          id: 112,
          slug: 'viewer-quarantine-wifi',
          name: 'Quarantined Wi-Fi',
          fleetTitle: 'Frota Quarentena',
          status: 'quarantine',
          source: 'imported',
        );

        // (a) Active fleet plugin with 0 APs -> viewer sees high-contrast notice, no admin buttons.
        await tester.pumpWidget(
          _wrapRouterApp(
            home: const WifiClientsPage(),
            overrides: <Override>[
              authProvider.overrideWith(_ViewerAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(_FakeWifiClientsNotifier.new),
              pluginsProvider.overrideWith(
                () => _FakePluginsNotifier(
                  PluginsState(
                    library: <PluginSummary>[activePlugin, quarantinedPlugin],
                  ),
                ),
              ),
              pluginAppsProvider.overrideWith(
                () => _FakePluginAppsNotifier(
                  PluginAppsState(
                    fleets: <int, FleetView>{
                      111: FleetView(plugin: activePlugin),
                    },
                  ),
                ),
              ),
            ],
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('Adicionar roteador/AP'), findsNothing);
        expect(find.text('Cadastrar dispositivo'), findsNothing);
        expect(find.text('Atualizar APs'), findsNothing);

        final noticeTextFinder = find.text(
          'Peça a um administrador para vincular roteadores Wi-Fi a um provedor ativo.',
        );
        expect(noticeTextFinder, findsOneWidget);
        final noticeText = tester.widget<Text>(noticeTextFinder);
        expect(noticeText.style?.color, AppTheme.light().colorScheme.onSurface);
        final noticePanel = tester.widget<NestedPanel>(
          find
              .ancestor(
                of: noticeTextFinder,
                matching: find.byType(NestedPanel),
              )
              .first,
        );
        expect(noticePanel.tone, SemanticTone.info);

        // (b) Tab APs e Redes: PluginAppMembersTab NÃO mostra "Cadastrar dispositivo" para não-admin,
        //     e o plugin em quarentena aparece no WifiInactiveSourcesPanel com SemanticTone.error.
        await tester.tap(find.text('APs e Redes'));
        await tester.pumpAndSettle();

        expect(find.text('Cadastrar dispositivo'), findsNothing);
        expect(find.text('Adicionar roteador/AP'), findsNothing);

        final quarantineChipFinder = find
            .ancestor(
              of: find.text('Quarentena'),
              matching: find.byType(SemanticChip),
            )
            .first;
        final quarantineChip = tester.widget<SemanticChip>(
          quarantineChipFinder,
        );
        expect(quarantineChip.tone, SemanticTone.error);

        // (c) Standalone PluginAppMembersTab (como em /apps/:id) também oculta "Cadastrar dispositivo" para não-admin.
        await tester.pumpWidget(
          _wrapRouterApp(
            home: PluginAppMembersTab(
              pluginId: 111,
              fleet: FleetView(plugin: activePlugin),
              appsState: const PluginAppsState(),
              isAdmin: false,
              runFleetOp: (op, {successMessage}) => op(),
            ),
            overrides: <Override>[
              authProvider.overrideWith(_ViewerAuthStub.new),
            ],
          ),
        );
        await tester.pumpAndSettle();
        expect(find.text('Cadastrar dispositivo'), findsNothing);
      },
    );

    testWidgets(
      '2. loadFailed shows ErrorStateView with retry on both list and fleet tabs, and per-plugin fleetErrors stay isolated',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        var failLibrary = true;
        final recoveredPlugin = _fictionalWifiPlugin(
          id: 121,
          slug: 'recovered-wifi',
          name: 'Wi-Fi Recuperado',
          fleetTitle: 'Frota Recuperada',
        );
        final repo = _TestPluginsRepository(
          libraryHandler: () async {
            if (failLibrary) {
              throw Exception('Falha HTTP 503 na biblioteca');
            }
            return <PluginSummary>[recoveredPlugin];
          },
          appsHandler: () async => <PluginApp>[
            const PluginApp(
              id: 121,
              slug: 'recovered-wifi',
              title: 'Frota Recuperada',
            ),
          ],
          fleetHandler: (id) async => FleetView(plugin: recoveredPlugin),
        );

        await tester.pumpWidget(
          _wrapRouterApp(
            home: const WifiClientsPage(),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(_FakeWifiClientsNotifier.new),
              pluginsRepositoryProvider.overrideWithValue(repo),
            ],
          ),
        );
        await tester.pumpAndSettle();

        // Mostra ErrorStateView e NUNCA "Nenhum provedor Wi-Fi instalado".
        expect(find.byType(ErrorStateView), findsOneWidget);
        expect(find.textContaining('Falha HTTP 503'), findsOneWidget);
        expect(find.text('Tentar de novo'), findsOneWidget);
        expect(find.text('Nenhum provedor Wi-Fi instalado'), findsNothing);

        // Na aba APs e Redes também mostra ErrorStateView (e não "Nenhum provedor Wi-Fi instalado").
        await tester.tap(find.text('APs e Redes'));
        await tester.pumpAndSettle();
        expect(find.byType(ErrorStateView), findsOneWidget);
        expect(find.text('Nenhum provedor Wi-Fi instalado'), findsNothing);

        // Clicar em "Tentar de novo" chama recarga forçada e recupera a tela.
        final callsBeforeRetry = repo.fetchLibraryCalls;
        failLibrary = false;
        await tester.tap(find.text('Tentar de novo'));
        await tester.pumpAndSettle();

        expect(repo.fetchLibraryCalls, greaterThan(callsBeforeRetry));
        expect(find.byType(ErrorStateView), findsNothing);
        expect(find.text('Frota Recuperada'), findsOneWidget);

        // Erro em plugin A NÃO contamina ErrorStateView do plugin B (PluginFleetEmbeddedView & PluginAppPage).
        final isolatedRepo = _TestPluginsRepository(
          fleetHandler: (id) async {
            if (id == 201) throw Exception('Timeout específico do Plugin A');
            throw Exception('Falha diferente do Plugin B');
          },
        );
        await tester.pumpWidget(
          _wrapRouterApp(
            home: const PluginFleetEmbeddedView(pluginId: 202),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              pluginsRepositoryProvider.overrideWithValue(isolatedRepo),
              pluginAppsProvider.overrideWith(
                () => _FakePluginAppsNotifier(
                  const PluginAppsState(
                    error: 'Erro global de outra operação',
                    fleetErrors: <int, String>{
                      201: 'Timeout específico do Plugin A',
                    },
                  ),
                ),
              ),
            ],
          ),
        );
        await tester.pumpAndSettle();
        expect(find.byType(ErrorStateView), findsOneWidget);
        expect(find.text('Timeout específico do Plugin A'), findsNothing);
        expect(find.text('Erro global de outra operação'), findsNothing);

        // PluginAppPage também isola erro por plugin.
        await tester.pumpWidget(
          _wrapRouterApp(
            home: const PluginAppPage(pluginId: 202),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              pluginsRepositoryProvider.overrideWithValue(isolatedRepo),
              pluginAppsProvider.overrideWith(
                () => _FakePluginAppsNotifier(
                  const PluginAppsState(
                    error: 'Erro global de outra operação',
                    fleetErrors: <int, String>{
                      201: 'Timeout específico do Plugin A',
                    },
                  ),
                ),
              ),
            ],
          ),
        );
        await tester.pumpAndSettle();
        expect(find.byType(ErrorStateView), findsOneWidget);
        expect(find.text('Timeout específico do Plugin A'), findsNothing);
        expect(find.text('Erro global de outra operação'), findsNothing);

        // PluginFleetAddSheet exibe ErrorStateView com retry quando loadFleet falha (nunca "Nenhum candidato").
        var failSheetFleet = true;
        final sheetRepo = _TestPluginsRepository(
          fleetHandler: (id) async {
            if (failSheetFleet) {
              throw Exception('API de frota indisponível');
            }
            return FleetView(
              plugin: recoveredPlugin,
              candidates: const <FleetCandidate>[
                FleetCandidate(
                  deviceId: 501,
                  deviceName: 'AP-Recuperado-Sheet',
                  ipAddress: '10.0.9.1',
                  compatibility: 'likely',
                ),
              ],
            );
          },
        );
        await tester.pumpWidget(
          _wrapRouterApp(
            home: const SingleChildScrollView(
              child: PluginFleetAddSheet(pluginId: 121),
            ),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              pluginsRepositoryProvider.overrideWithValue(sheetRepo),
            ],
          ),
        );
        await tester.pumpAndSettle();

        expect(find.byType(ErrorStateView), findsOneWidget);
        expect(
          find.textContaining('API de frota indisponível'),
          findsOneWidget,
        );
        expect(
          find.text('Nenhum equipamento candidato encontrado'),
          findsNothing,
        );

        failSheetFleet = false;
        await tester.tap(find.text('Tentar de novo'));
        await tester.pumpAndSettle();

        expect(find.byType(ErrorStateView), findsNothing);
        expect(find.text('AP-Recuperado-Sheet'), findsOneWidget);
      },
    );

    testWidgets(
      '3. Activating a plugin from WifiHubFleetTab empty state unmounts empty state mid-await without ref-after-await error and shows SnackBar',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final disabledPlugin = _fictionalWifiPlugin(
          id: 131,
          slug: 'async-activate-wifi',
          name: 'Mesh Async',
          fleetTitle: 'Frota Mesh Async',
          status: 'disabled',
          source: 'builtin',
        );
        final activePlugin = _fictionalWifiPlugin(
          id: 131,
          slug: 'async-activate-wifi',
          name: 'Mesh Async',
          fleetTitle: 'Frota Mesh Async',
          status: 'active',
          source: 'builtin',
        );

        final fleetLoadCompleter = Completer<FleetView>();
        final repo = _TestPluginsRepository(
          libraryHandler: () async => <PluginSummary>[disabledPlugin],
          appsHandler: () async => const <PluginApp>[],
          lifecycleHandler: (id, step) async {
            return PluginDetail(
              summary: activePlugin,
              package: const PluginPackage(
                manifest: <String, dynamic>{},
                script: '',
              ),
            );
          },
          fleetHandler: (id) => fleetLoadCompleter.future,
        );

        await tester.pumpWidget(
          _wrapRouterApp(
            home: const WifiClientsPage(initialTab: 'fleet'),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(_FakeWifiClientsNotifier.new),
              pluginsRepositoryProvider.overrideWithValue(repo),
            ],
          ),
        );
        await tester.pumpAndSettle();

        expect(
          find.text('Provedor Wi-Fi disponível está desativado'),
          findsOneWidget,
        );

        // Dispara ativação — lifecycle atualiza pluginsProvider para 'active',
        // o que desmonta WifiHubEmptyState na aba APs e Redes durante o await!
        await tester.tap(find.text('Ativar Frota Mesh Async'));
        await tester.pump();
        await tester.pump();

        // Confirma que WifiHubEmptyState já saiu da árvore enquanto loadFleet ainda roda.
        expect(find.byType(WifiHubEmptyState), findsNothing);
        expect(tester.takeException(), isNull);

        fleetLoadCompleter.complete(FleetView(plugin: activePlugin));
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(repo.fetchFleetCalls, contains(131));
        expect(
          find.text('Provedor "Frota Mesh Async" ativado.'),
          findsOneWidget,
        );
      },
    );

    testWidgets(
      '4. Returning to APs e Redes tab while status batch is running does not trigger a second runAction and dispose keeps running batch params',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final plugin = _fictionalWifiPlugin(
          id: 141,
          slug: 'running-batch-wifi',
          name: 'Running Batch Wi-Fi',
          fleetTitle: 'Frota Lote Ativo',
        );
        final readyMember = const FleetMember(
          deviceId: 401,
          deviceName: 'AP-Lobby',
          ipAddress: '10.0.4.1',
          credentialsReady: true,
        );

        // (a) Frota já chega com lote 'status' em andamento (finishedAt == null):
        //     NENHUM novo runAction deve ser disparado, mesmo saindo e voltando à aba!
        final repoAlreadyRunning = _TestPluginsRepository(
          libraryHandler: () async => <PluginSummary>[plugin],
          appsHandler: () async => const <PluginApp>[
            PluginApp(
              id: 141,
              slug: 'running-batch-wifi',
              title: 'Frota Lote Ativo',
              members: 1,
            ),
          ],
          fleetHandler: (id) async => FleetView(
            plugin: plugin,
            members: <FleetMember>[readyMember],
            batches: const <PluginBatchView>[
              PluginBatchView(
                id: 800,
                pluginId: 141,
                action: 'status',
                title: 'Estado',
                status: 'running',
                finishedAt: null,
              ),
            ],
          ),
        );

        await tester.pumpWidget(
          _wrapRouterApp(
            home: const WifiClientsPage(initialTab: 'fleet'),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(_FakeWifiClientsNotifier.new),
              pluginsRepositoryProvider.overrideWithValue(repoAlreadyRunning),
            ],
          ),
        );
        await tester.pumpAndSettle();
        expect(repoAlreadyRunning.runFleetActionCalls, isEmpty);

        // Troca para Clientes (desmonta PluginFleetEmbeddedView) e volta para APs e Redes.
        await tester.tap(find.bySemanticsLabel('Clientes (0)'));
        await tester.pumpAndSettle();
        await tester.tap(find.bySemanticsLabel('APs e Redes (1)'));
        await tester.pumpAndSettle();
        expect(repoAlreadyRunning.runFleetActionCalls, isEmpty);

        // (b) Sem lote anterior: auto-read dispara UMA única vez; sair/voltar à aba
        //     não dispara segunda chamada e dispose() NÃO esquece o lote em andamento!
        late PluginAppsNotifier appsNotifier;
        final repoAutoRead = _TestPluginsRepository(
          libraryHandler: () async => <PluginSummary>[plugin],
          appsHandler: () async => const <PluginApp>[
            PluginApp(
              id: 141,
              slug: 'running-batch-wifi',
              title: 'Frota Lote Ativo',
              members: 1,
            ),
          ],
          fleetHandler: (id) async =>
              FleetView(plugin: plugin, members: <FleetMember>[readyMember]),
          runFleetActionHandler: (pluginId, action, deviceIds) async => 901,
        );

        await tester.pumpWidget(
          _wrapRouterApp(
            home: Consumer(
              builder: (context, ref, _) {
                appsNotifier = ref.read(pluginAppsProvider.notifier);
                return const WifiClientsPage(initialTab: 'fleet');
              },
            ),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(_FakeWifiClientsNotifier.new),
              pluginsRepositoryProvider.overrideWithValue(repoAutoRead),
            ],
          ),
        );
        await tester.pumpAndSettle();

        expect(repoAutoRead.runFleetActionCalls.length, 1);
        expect(appsNotifier.canRerun(901, 401), isTrue);

        // Simula o lote 901 chegando via SSE ainda em andamento (finishedAt == null).
        appsNotifier.applyBatchUpdated(const <String, dynamic>{
          'batch': <String, dynamic>{
            'id': 901,
            'pluginId': 141,
            'action': 'status',
            'title': 'Estado',
            'status': 'running',
            'finishedAt': null,
            'devices': <Map<String, dynamic>>[],
          },
        });
        await tester.pumpAndSettle();

        // Sai da aba APs e Redes -> chama PluginFleetEmbeddedView.dispose() -> forgetLaunched(141).
        await tester.tap(find.bySemanticsLabel('Clientes (0)'));
        await tester.pumpAndSettle();

        // Parâmetros do lote em andamento DEVEM continuar preservados!
        expect(appsNotifier.canRerun(901, 401), isTrue);

        // Volta para APs e Redes -> NÃO dispara segunda leitura concorrente!
        await tester.tap(find.bySemanticsLabel('APs e Redes (1)'));
        await tester.pumpAndSettle();
        expect(repoAutoRead.runFleetActionCalls.length, 1);

        // Quando o lote termina e a aba é descartada, o forgetLaunched limpa o lote concluído.
        appsNotifier.applyBatchUpdated(const <String, dynamic>{
          'batch': <String, dynamic>{
            'id': 901,
            'pluginId': 141,
            'action': 'status',
            'title': 'Estado',
            'status': 'failed',
            'finishedAt': '2026-12-01T12:10:00Z',
            'devices': <Map<String, dynamic>>[],
          },
        });
        await tester.tap(find.bySemanticsLabel('Clientes (0)'));
        await tester.pumpAndSettle();
        expect(appsNotifier.canRerun(901, 401), isFalse);
      },
    );

    testWidgets(
      '5. Active device-only Wi-Fi plugin (no fleet surface) renders deviceOnlySources scenario and navigates to /devices',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final deviceOnlyPlugin = _fictionalWifiPlugin(
          id: 151,
          slug: 'device-only-wifi',
          name: 'Wi-Fi Por Equipamento',
          fleetTitle: 'Não usado',
          withFleet: false,
        );
        String? lastRoute;

        await tester.pumpWidget(
          _wrapRouterApp(
            home: const WifiClientsPage(),
            onNavigate: (loc) => lastRoute = loc,
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(_FakeWifiClientsNotifier.new),
              pluginsProvider.overrideWith(
                () => _FakePluginsNotifier(
                  PluginsState(library: <PluginSummary>[deviceOnlyPlugin]),
                ),
              ),
              pluginAppsProvider.overrideWith(
                () => _FakePluginAppsNotifier(const PluginAppsState()),
              ),
            ],
          ),
        );
        await tester.pumpAndSettle();

        expect(
          find.text('Provedor Wi-Fi ativo funciona por equipamento'),
          findsOneWidget,
        );
        expect(
          find.text('Nenhum roteador ou AP Wi-Fi configurado'),
          findsNothing,
        );
        expect(find.text('Adicionar roteador/AP'), findsNothing);
        expect(find.text('Wi-Fi Por Equipamento'), findsOneWidget);

        final openDevicesBtn = find.widgetWithText(
          FilledButton,
          'Abrir Dispositivos',
        );
        expect(openDevicesBtn, findsOneWidget);
        final btn = tester.widget<FilledButton>(openDevicesBtn);
        expect(
          btn.style?.backgroundColor?.resolve(const <WidgetState>{}),
          AppSemanticColors.light.plugin,
        );

        await tester.tap(openDevicesBtn);
        await tester.pumpAndSettle();
        expect(lastRoute, '/devices');
      },
    );

    testWidgets(
      '6. Full real SSE -> store path (zero polling): plugin:apps_changed reloads apps/library/fleets and wifi:* updates list and map',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final plugin = _fictionalWifiPlugin(
          id: 161,
          slug: 'sse-wifi-provider',
          name: 'SSE Wi-Fi Provider',
          fleetTitle: 'Frota SSE',
        );
        var membersOnServer = const <FleetMember>[];
        final repo = _TestPluginsRepository(
          libraryHandler: () async => <PluginSummary>[plugin],
          appsHandler: () async => <PluginApp>[
            PluginApp(
              id: 161,
              slug: 'sse-wifi-provider',
              title: 'Frota SSE',
              members: membersOnServer.length,
            ),
          ],
          fleetHandler: (id) async =>
              FleetView(plugin: plugin, members: membersOnServer),
        );
        final countingWifi = _FakeWifiClientsNotifier();
        late SseService sse;
        late ProviderContainer container;

        await tester.pumpWidget(
          _wrapRouterApp(
            home: Consumer(
              builder: (context, ref, _) {
                // Ativa o roteador SSE real de todas as áreas visíveis (networkArea + vpnArea).
                ref.watch(areaRealtimeCoordinatorProvider);
                sse = ref.read(sseServiceProvider.notifier);
                container = ProviderScope.containerOf(context);
                return const WifiClientsPage();
              },
            ),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              wifiClientsProvider.overrideWith(() => countingWifi),
              pluginsRepositoryProvider.overrideWithValue(repo),
            ],
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('APs e Redes'), findsOneWidget);
        final appsCallsBefore = repo.fetchAppsCalls;
        final libCallsBefore = repo.fetchLibraryCalls;
        final fleetCallsBefore = repo.fetchFleetCalls.length;

        // 1) Dispara evento SSE real `plugin:apps_changed`: recarrega apps, biblioteca e frotas carregadas!
        membersOnServer = const <FleetMember>[
          FleetMember(
            deviceId: 601,
            deviceName: 'AP-SSE-Novo',
            ipAddress: '10.60.0.1',
            credentialsReady: true,
          ),
        ];
        sse.dispatchForTest(
          const SseEvent(
            type: 'plugin:apps_changed',
            data: <String, dynamic>{},
            timestamp: '2026-12-01T12:20:00Z',
          ),
        );
        await tester.pumpAndSettle();

        expect(repo.fetchAppsCalls, greaterThan(appsCallsBefore));
        expect(repo.fetchLibraryCalls, greaterThan(libCallsBefore));
        expect(repo.fetchFleetCalls.length, greaterThan(fleetCallsBefore));
        expect(find.bySemanticsLabel('APs e Redes (1)'), findsOneWidget);

        // 2) Dispara `wifi:snapshot`, `wifi:watched` e `wifi:roamed` no barramento SSE real!
        // Grava contadores antes dos eventos `wifi:*` para provar ZERO chamadas HTTP adicionais (AGENTS.md §9).
        final libCallsBeforeWifi = repo.fetchLibraryCalls;
        final appsCallsBeforeWifi = repo.fetchAppsCalls;
        final fleetCallsBeforeWifi = repo.fetchFleetCalls.length;
        final refreshCallsBeforeWifi = countingWifi.refreshCalls;

        sse.dispatchForTest(
          const SseEvent(
            type: 'wifi:snapshot',
            data: <String, dynamic>{
              'deviceId': 601,
              'deviceName': 'AP-SSE-Novo',
              'status': 'ok',
              'canPing': true,
              'stations': <Map<String, dynamic>>[
                <String, dynamic>{
                  'mac': 'aa:11:22:33:44:55',
                  'hostname': 'Notebook-SSE',
                  'ip': '10.60.0.44',
                  'ssid': 'Corp-SSE',
                  'band': '5g',
                  'signalDbm': -54,
                  'signalGrade': 'excellent',
                  'health': 'healthy',
                  'linkScore': 0.94,
                },
              ],
            },
            timestamp: '2026-12-01T12:20:05Z',
          ),
        );
        sse.dispatchForTest(
          const SseEvent(
            type: 'wifi:watched',
            data: <String, dynamic>{
              'clients': <Map<String, dynamic>>[
                <String, dynamic>{
                  'id': 1,
                  'mac': 'aa:11:22:33:44:55',
                  'name': 'Notebook-Diretoria',
                  'state': 'connected',
                  'deviceId': 601,
                  'deviceName': 'AP-SSE-Novo',
                },
              ],
            },
            timestamp: '2026-12-01T12:20:06Z',
          ),
        );
        sse.dispatchForTest(
          const SseEvent(
            type: 'wifi:roamed',
            data: <String, dynamic>{
              'id': 77,
              'mac': 'aa:11:22:33:44:55',
              'hostname': 'Notebook-SSE',
              'fromDeviceId': 600,
              'fromDeviceName': 'AP-Antigo',
              'toDeviceId': 601,
              'toDeviceName': 'AP-SSE-Novo',
              'fromSignalDbm': -78,
              'toSignalDbm': -54,
              'at': '2026-12-01T12:20:07Z',
            },
            timestamp: '2026-12-01T12:20:07Z',
          ),
        );
        await tester.pumpAndSettle();

        expect(repo.fetchLibraryCalls, libCallsBeforeWifi);
        expect(repo.fetchAppsCalls, appsCallsBeforeWifi);
        expect(repo.fetchFleetCalls.length, fleetCallsBeforeWifi);
        expect(countingWifi.refreshCalls, refreshCallsBeforeWifi);

        expect(find.bySemanticsLabel('Clientes (1)'), findsOneWidget);
        expect(find.text('Notebook-Diretoria'), findsOneWidget);
        expect(find.text('Notebook-Diretoria · AP-SSE-Novo'), findsOneWidget);
        expect(container.read(wifiClientsProvider).roams.length, 1);
        expect(
          container.read(wifiClientsProvider).roams.first.toDeviceName,
          'AP-SSE-Novo',
        );

        // Abre o Mapa de Sinal e valida renderização sem polling HTTP.
        await tester.tap(find.text('Mapa de Sinal'));
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(repo.fetchLibraryCalls, libCallsBeforeWifi);
        expect(repo.fetchAppsCalls, appsCallsBeforeWifi);
        expect(repo.fetchFleetCalls.length, fleetCallsBeforeWifi);
        expect(countingWifi.refreshCalls, refreshCallsBeforeWifi);
      },
    );

    testWidgets(
      '7. Plugin navigation buttons use SemanticTone.plugin (never primary) and no duplicate add button appears in empty state',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final pluginA = _fictionalWifiPlugin(
          id: 171,
          slug: 'plugin-tone-a',
          name: 'Plugin A',
          fleetTitle: 'Frota Tone A',
        );
        final pluginB = _fictionalWifiPlugin(
          id: 172,
          slug: 'plugin-tone-b',
          name: 'Plugin B',
          fleetTitle: 'Frota Tone B',
        );

        // (a) 1 provedor ativo sem APs -> "Gerenciar no plugin" usa SemanticTone.plugin e só existe 1 botão "Adicionar roteador/AP".
        await tester.pumpWidget(
          _wrapRouterApp(
            home: const WifiClientsPage(),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(_FakeWifiClientsNotifier.new),
              pluginsProvider.overrideWith(
                () => _FakePluginsNotifier(
                  PluginsState(library: <PluginSummary>[pluginA]),
                ),
              ),
              pluginAppsProvider.overrideWith(
                () => _FakePluginAppsNotifier(
                  PluginAppsState(
                    fleets: <int, FleetView>{171: FleetView(plugin: pluginA)},
                  ),
                ),
              ),
            ],
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('Adicionar roteador/AP'), findsOneWidget);
        expect(find.text('Adicionar AP'), findsNothing);

        final manageBtnFinder = find.widgetWithText(
          OutlinedButton,
          'Gerenciar no plugin',
        );
        expect(manageBtnFinder, findsOneWidget);
        final manageBtn = tester.widget<OutlinedButton>(manageBtnFinder);
        expect(
          manageBtn.style?.foregroundColor?.resolve(const <WidgetState>{}),
          AppSemanticColors.light.plugin,
        );
        expect(
          manageBtn.style?.side?.resolve(const <WidgetState>{})?.color,
          AppSemanticColors.light.plugin,
        );

        // (b) 2 provedores ativos sem APs -> "Abrir APs e Redes" usa SemanticTone.plugin.
        await tester.pumpWidget(
          _wrapRouterApp(
            home: const WifiClientsPage(),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(_FakeWifiClientsNotifier.new),
              pluginsProvider.overrideWith(
                () => _FakePluginsNotifier(
                  PluginsState(library: <PluginSummary>[pluginA, pluginB]),
                ),
              ),
              pluginAppsProvider.overrideWith(
                () => _FakePluginAppsNotifier(
                  PluginAppsState(
                    fleets: <int, FleetView>{
                      171: FleetView(plugin: pluginA),
                      172: FleetView(plugin: pluginB),
                    },
                  ),
                ),
              ),
            ],
          ),
        );
        await tester.pumpAndSettle();

        final openFleetBtnFinder = find.widgetWithText(
          OutlinedButton,
          'Abrir APs e Redes',
        );
        expect(openFleetBtnFinder, findsOneWidget);
        final openFleetBtn = tester.widget<OutlinedButton>(openFleetBtnFinder);
        expect(
          openFleetBtn.style?.foregroundColor?.resolve(const <WidgetState>{}),
          AppSemanticColors.light.plugin,
        );
        expect(
          openFleetBtn.style?.side?.resolve(const <WidgetState>{})?.color,
          AppSemanticColors.light.plugin,
        );
      },
    );

    testWidgets(
      '8. Auto-read re-triggers after pluginFleetStaleThreshold on /wifi?tab=fleet and /apps/:id, but never within 10 min or while batch is running',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        var clock = DateTime.utc(2026, 12, 1, 12, 0, 0);
        final plugin = _fictionalWifiPlugin(
          id: 181,
          slug: 'stale-autoread-wifi',
          name: 'Stale AutoRead Wi-Fi',
          fleetTitle: 'Frota AutoRead',
        );
        const readyMember = FleetMember(
          deviceId: 801,
          deviceName: 'AP-AutoRead',
          ipAddress: '10.80.0.1',
          credentialsReady: true,
        );
        var serverBatches = const <PluginBatchView>[];
        var nextBatchId = 1000;
        final repo = _TestPluginsRepository(
          libraryHandler: () async => <PluginSummary>[plugin],
          appsHandler: () async => const <PluginApp>[
            PluginApp(
              id: 181,
              slug: 'stale-autoread-wifi',
              title: 'Frota AutoRead',
              members: 1,
            ),
          ],
          fleetHandler: (id) async => FleetView(
            plugin: plugin,
            members: const <FleetMember>[readyMember],
            batches: serverBatches,
          ),
          runFleetActionHandler: (pluginId, action, deviceIds) async =>
              ++nextBatchId,
        );

        late PluginAppsNotifier appsNotifier;
        final router = GoRouter(
          initialLocation: '/wifi?tab=fleet',
          routes: <RouteBase>[
            GoRoute(
              path: '/wifi',
              builder: (_, state) => Scaffold(
                body: Consumer(
                  builder: (context, ref, _) {
                    appsNotifier = ref.read(pluginAppsProvider.notifier);
                    return WifiClientsPage(
                      initialTab: state.uri.queryParameters['tab'],
                    );
                  },
                ),
              ),
            ),
            GoRoute(
              path: '/apps/:id',
              builder: (_, state) => Scaffold(
                body: PluginAppPage(
                  pluginId: int.parse(state.pathParameters['id']!),
                ),
              ),
            ),
            GoRoute(
              path: '/devices',
              builder: (_, _) =>
                  const Scaffold(body: Text('Rota Dispositivos')),
            ),
          ],
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(_FakeWifiClientsNotifier.new),
              pluginsRepositoryProvider.overrideWithValue(repo),
              pluginAppsClockProvider.overrideWithValue(() => clock),
            ],
            child: MaterialApp.router(
              theme: AppTheme.light(),
              routerConfig: router,
            ),
          ),
        );
        await tester.pumpAndSettle();

        // 1) Primeira visita a /wifi?tab=fleet dispara leitura automática #1.
        expect(repo.runFleetActionCalls.length, 1);
        expect(appsNotifier.hasAutoReadTriggered(181), isTrue);

        // 2) Dentro de 10 min (+5 min), sair e voltar para /wifi?tab=fleet NÃO dispara de novo.
        clock = clock.add(const Duration(minutes: 5));
        router.go('/devices');
        await tester.pumpAndSettle();
        router.go('/wifi?tab=fleet');
        await tester.pumpAndSettle();
        expect(repo.runFleetActionCalls.length, 1);

        // 3) Quando o lote de status conclui via SSE, `_autoReadTriggeredAt` é limpo
        //    e `latestBatch.finishedAt` assume o controle da janela de 10 min.
        final finishedBatch = const PluginBatchView(
          id: 1001,
          pluginId: 181,
          action: 'status',
          title: 'Estado',
          status: 'succeeded',
          finishedAt: '2026-12-01T12:00:30Z',
        );
        serverBatches = <PluginBatchView>[finishedBatch];
        appsNotifier.applyBatchUpdated(const <String, dynamic>{
          'batch': <String, dynamic>{
            'id': 1001,
            'pluginId': 181,
            'action': 'status',
            'title': 'Estado',
            'status': 'succeeded',
            'finishedAt': '2026-12-01T12:00:30Z',
            'devices': <Map<String, dynamic>>[],
          },
        });
        await tester.pumpAndSettle();
        expect(appsNotifier.hasAutoReadTriggered(181), isFalse);

        // Ainda dentro dos 10 min de finishedAt (12:05 vs 12:00:30): NÃO dispara!
        router.go('/devices');
        await tester.pumpAndSettle();
        router.go('/wifi?tab=fleet');
        await tester.pumpAndSettle();
        expect(repo.runFleetActionCalls.length, 1);

        // 4) Avança o relógio além de 10 min (12:12:00Z): revisitar /wifi?tab=fleet
        //    DEVE disparar leitura automática #2!
        clock = DateTime.utc(2026, 12, 1, 12, 12, 0);
        router.go('/devices');
        await tester.pumpAndSettle();
        router.go('/wifi?tab=fleet');
        await tester.pumpAndSettle();
        expect(repo.runFleetActionCalls.length, 2);

        // 5) Mesmo sem SSE de conclusão para o lote #2, dentro de 10 min (+5 min)
        //    visitar /apps/181 NÃO dispara leitura duplicada.
        clock = DateTime.utc(2026, 12, 1, 12, 17, 0);
        router.go('/apps/181');
        await tester.pumpAndSettle();
        expect(repo.runFleetActionCalls.length, 2);

        // 6) Avançando além de 10 min (12:25:00Z), a marca temporal expira e
        //    revisitar /apps/181 dispara leitura automática #3!
        clock = DateTime.utc(2026, 12, 1, 12, 25, 0);
        router.go('/devices');
        await tester.pumpAndSettle();
        router.go('/apps/181');
        await tester.pumpAndSettle();
        expect(repo.runFleetActionCalls.length, 3);

        // 7) Com lote em andamento (`finishedAt == null`), mesmo 1 hora depois
        //    NÃO dispara nova leitura em /wifi?tab=fleet nem em /apps/181.
        serverBatches = const <PluginBatchView>[
          PluginBatchView(
            id: 1003,
            pluginId: 181,
            action: 'status',
            title: 'Estado',
            status: 'running',
            finishedAt: null,
          ),
        ];
        appsNotifier.applyBatchUpdated(const <String, dynamic>{
          'batch': <String, dynamic>{
            'id': 1003,
            'pluginId': 181,
            'action': 'status',
            'title': 'Estado',
            'status': 'running',
            'finishedAt': null,
            'devices': <Map<String, dynamic>>[],
          },
        });
        clock = DateTime.utc(2026, 12, 1, 13, 30, 0);
        router.go('/wifi?tab=fleet');
        await tester.pumpAndSettle();
        router.go('/apps/181');
        await tester.pumpAndSettle();
        expect(repo.runFleetActionCalls.length, 3);
      },
    );

    testWidgets(
      '9. isFleetLoading(B) stays false while another plugin A is loading, keeping ErrorStateView for B',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        const state = PluginAppsState(
          loading: true,
          loadingFleets: <int>{201},
          fleetErrors: <int, String>{202: 'Falha exclusiva do Plugin B'},
        );
        expect(state.isFleetLoading(201), isTrue);
        expect(state.isFleetLoading(202), isFalse);

        final pluginA = _fictionalWifiPlugin(
          id: 201,
          slug: 'loading-plugin-a',
          name: 'Plugin A',
          fleetTitle: 'Frota A',
        );
        final loadingACompleter = Completer<FleetView>();
        final repo = _TestPluginsRepository(
          fleetHandler: (id) {
            if (id == 201) return loadingACompleter.future;
            return Future<FleetView>.error(
              Exception('Falha exclusiva do Plugin B'),
            );
          },
        );

        late PluginAppsNotifier appsNotifier;
        await tester.pumpWidget(
          _wrapRouterApp(
            home: Consumer(
              builder: (context, ref, _) {
                appsNotifier = ref.read(pluginAppsProvider.notifier);
                return const PluginFleetEmbeddedView(pluginId: 202);
              },
            ),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              pluginsRepositoryProvider.overrideWithValue(repo),
            ],
          ),
        );
        await tester.pumpAndSettle();

        // Inicia carregamento em andamento do Plugin A (deixa `loading: true`, `loadingFleets: {201}`).
        unawaited(appsNotifier.loadFleet(201));
        await tester.pump();

        expect(appsNotifier.state.loading, isTrue);
        expect(appsNotifier.state.isFleetLoading(201), isTrue);
        expect(appsNotifier.state.isFleetLoading(202), isFalse);
        expect(find.byType(ErrorStateView), findsOneWidget);
        expect(
          find.textContaining('Falha exclusiva do Plugin B'),
          findsOneWidget,
        );
        expect(find.byType(LoadingStateView), findsNothing);

        // O mesmo isolamento vale para PluginAppPage(pluginId: 202).
        await tester.pumpWidget(
          _wrapRouterApp(
            home: const PluginAppPage(pluginId: 202),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              pluginsRepositoryProvider.overrideWithValue(repo),
              pluginAppsProvider.overrideWith(
                () => _FakePluginAppsNotifier(state),
              ),
            ],
          ),
        );
        await tester.pumpAndSettle();

        expect(find.byType(ErrorStateView), findsOneWidget);
        expect(find.text('Falha exclusiva do Plugin B'), findsOneWidget);
        expect(find.byType(LoadingStateView), findsNothing);

        loadingACompleter.complete(FleetView(plugin: pluginA));
        await tester.pump();
      },
    );

    testWidgets(
      '10. Non-active activation result (quarantine) skips router.go(/plugins) when user left /wifi mid-await, and navigates when still mounted',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final testedPlugin = _fictionalWifiPlugin(
          id: 191,
          slug: 'quarantine-promote-wifi',
          name: 'Wi-Fi Revisão',
          fleetTitle: 'Frota Revisão',
          status: 'tested',
          source: 'imported',
        );
        final quarantineDetail = PluginDetail(
          summary: _fictionalWifiPlugin(
            id: 191,
            slug: 'quarantine-promote-wifi',
            name: 'Wi-Fi Revisão',
            fleetTitle: 'Frota Revisão',
            status: 'quarantine',
            source: 'imported',
          ),
          package: const PluginPackage(
            manifest: <String, dynamic>{},
            script: '',
          ),
        );

        // (a) Usuário sai de /wifi durante o await -> NÃO deve navegar para /plugins!
        final leftMidAwaitCompleter = Completer<PluginDetail>();
        final repoLeft = _TestPluginsRepository(
          libraryHandler: () async => <PluginSummary>[testedPlugin],
          appsHandler: () async => const <PluginApp>[],
          lifecycleHandler: (id, step) => leftMidAwaitCompleter.future,
        );
        final visitedLeft = <String>[];
        final routerLeft = GoRouter(
          initialLocation: '/wifi',
          routes: <RouteBase>[
            GoRoute(
              path: '/wifi',
              builder: (_, state) {
                visitedLeft.add(state.uri.toString());
                return const Scaffold(body: WifiClientsPage());
              },
            ),
            GoRoute(
              path: '/devices',
              builder: (_, state) {
                visitedLeft.add(state.uri.toString());
                return const Scaffold(body: Text('Rota Dispositivos'));
              },
            ),
            GoRoute(
              path: '/plugins',
              builder: (_, state) {
                visitedLeft.add(state.uri.toString());
                return const Scaffold(body: Text('Rota Plugins'));
              },
            ),
          ],
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(_FakeWifiClientsNotifier.new),
              pluginsRepositoryProvider.overrideWithValue(repoLeft),
            ],
            child: MaterialApp.router(
              theme: AppTheme.light(),
              routerConfig: routerLeft,
            ),
          ),
        );
        await tester.pumpAndSettle();

        await tester.tap(find.text('Ativar Frota Revisão'));
        await tester.pump();

        // Usuário sai de /wifi antes de `lifecycle` concluir.
        routerLeft.go('/devices');
        await tester.pumpAndSettle();
        expect(find.text('Rota Dispositivos'), findsOneWidget);

        leftMidAwaitCompleter.complete(quarantineDetail);
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(find.text('Rota Dispositivos'), findsOneWidget);
        expect(find.text('Rota Plugins'), findsNothing);
        expect(visitedLeft, isNot(contains('/plugins')));

        // (b) Usuário continua em /wifi quando `lifecycle` conclui com quarantine -> navega para /plugins!
        final stayedCompleter = Completer<PluginDetail>();
        final repoStayed = _TestPluginsRepository(
          libraryHandler: () async => <PluginSummary>[testedPlugin],
          appsHandler: () async => const <PluginApp>[],
          lifecycleHandler: (id, step) => stayedCompleter.future,
        );
        final visitedStayed = <String>[];
        final routerStayed = GoRouter(
          initialLocation: '/wifi',
          routes: <RouteBase>[
            GoRoute(
              path: '/wifi',
              builder: (_, state) {
                visitedStayed.add(state.uri.toString());
                return const Scaffold(body: WifiClientsPage());
              },
            ),
            GoRoute(
              path: '/plugins',
              builder: (_, state) {
                visitedStayed.add(state.uri.toString());
                return const Scaffold(body: Text('Rota Plugins'));
              },
            ),
          ],
        );

        await tester.pumpWidget(
          ProviderScope(
            key: UniqueKey(),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              sseServiceProvider.overrideWith(_StubSseService.new),
              wifiClientsProvider.overrideWith(_FakeWifiClientsNotifier.new),
              pluginsRepositoryProvider.overrideWithValue(repoStayed),
            ],
            child: MaterialApp.router(
              theme: AppTheme.light(),
              routerConfig: routerStayed,
            ),
          ),
        );
        await tester.pumpAndSettle();

        await tester.tap(find.text('Ativar Frota Revisão'));
        await tester.pump();

        stayedCompleter.complete(quarantineDetail);
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(find.text('Rota Plugins'), findsOneWidget);
        expect(visitedStayed.last, '/plugins');
      },
    );

    test(
      '11. forgetLaunched and _upsertBatch evict old batches outside the 15-batch window while keeping running and newly launched batches',
      () async {
        final plugin = _fictionalWifiPlugin(
          id: 211,
          slug: 'launched-pruning-wifi',
          name: 'Launched Pruning Wi-Fi',
          fleetTitle: 'Frota Pruning',
        );
        final queuedIds = <int>[50, 110, 115, 120, 40];
        var nextIdx = 0;

        // 15 lotes recentes (ids 115..101), sendo 115 em andamento e os demais concluídos.
        final fifteenBatches = List<PluginBatchView>.generate(15, (i) {
          final id = 115 - i;
          final running = id == 115;
          return PluginBatchView(
            id: id,
            pluginId: 211,
            action: 'status',
            title: 'Lote #$id',
            status: running ? 'running' : 'succeeded',
            finishedAt: running ? null : '2026-12-01T11:00:00Z',
          );
        });

        final repo = _TestPluginsRepository(
          fleetHandler: (id) async =>
              FleetView(plugin: plugin, batches: fifteenBatches),
          runFleetActionHandler: (pluginId, action, deviceIds) async =>
              queuedIds[nextIdx++],
        );

        final container = ProviderContainer(
          overrides: <Override>[
            pluginsRepositoryProvider.overrideWithValue(repo),
          ],
        );
        addTearDown(container.dispose);

        final notifier = container.read(pluginAppsProvider.notifier);
        await notifier.loadFleet(211);

        // Popula _launched com: lote antigo (50 < 101), lote concluído (110),
        // lote em andamento (115) e lote recém-lançado ainda sem SSE (120 > 101).
        for (var i = 0; i < 4; i++) {
          await notifier.runAction(
            pluginId: 211,
            action: 'status',
            deviceIds: const <int>[1],
            confirmWrite: false,
          );
        }
        expect(notifier.canRerun(50, 1), isTrue);
        expect(notifier.canRerun(110, 1), isTrue);
        expect(notifier.canRerun(115, 1), isTrue);
        expect(notifier.canRerun(120, 1), isTrue);

        notifier.forgetLaunched(211);

        expect(notifier.canRerun(50, 1), isFalse);
        expect(notifier.canRerun(110, 1), isFalse);
        expect(notifier.canRerun(115, 1), isTrue);
        expect(notifier.canRerun(120, 1), isTrue);

        // Verifica também que `_upsertBatch` poda entradas antigas (< oldestKeptId)
        // quando a lista de lotes atinge o limite de 15 itens.
        await notifier.runAction(
          pluginId: 211,
          action: 'status',
          deviceIds: const <int>[1],
          confirmWrite: false,
        );
        expect(notifier.canRerun(40, 1), isTrue);

        notifier.applyBatchUpdated(const <String, dynamic>{
          'batch': <String, dynamic>{
            'id': 120,
            'pluginId': 211,
            'action': 'status',
            'title': 'Lote #120',
            'status': 'running',
            'finishedAt': null,
            'devices': <Map<String, dynamic>>[],
          },
        });

        expect(notifier.canRerun(40, 1), isFalse);
        expect(notifier.canRerun(115, 1), isTrue);
        expect(notifier.canRerun(120, 1), isTrue);
      },
    );

    testWidgets(
      '12. SSE plugin:apps_changed sempre relê apps, biblioteca e todas as frotas — mesmo logo após uma mudança local (a de outro administrador nunca se perde)',
      (tester) async {
        var clock = DateTime.utc(2026, 12, 1, 14, 0, 0);
        final pluginA = _fictionalWifiPlugin(
          id: 221,
          slug: 'coalesce-a',
          name: 'Coalesce A',
          fleetTitle: 'Frota Coalesce A',
        );
        final pluginB = _fictionalWifiPlugin(
          id: 222,
          slug: 'coalesce-b',
          name: 'Coalesce B',
          fleetTitle: 'Frota Coalesce B',
        );
        final repo = _TestPluginsRepository(
          libraryHandler: () async => <PluginSummary>[pluginA, pluginB],
          appsHandler: () async => const <PluginApp>[
            PluginApp(id: 221, slug: 'coalesce-a', title: 'Frota Coalesce A'),
            PluginApp(id: 222, slug: 'coalesce-b', title: 'Frota Coalesce B'),
          ],
          fleetHandler: (id) async =>
              FleetView(plugin: id == 221 ? pluginA : pluginB),
        );

        late SseService sse;
        late PluginAppsNotifier appsNotifier;
        late PluginsNotifier pluginsNotifier;

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthStub.new),
              areasProvider.overrideWith(_AllAreasStub.new),
              pluginsRepositoryProvider.overrideWithValue(repo),
              pluginAppsClockProvider.overrideWithValue(() => clock),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: Consumer(
                builder: (context, ref, _) {
                  ref.watch(areaRealtimeCoordinatorProvider);
                  sse = ref.read(sseServiceProvider.notifier);
                  appsNotifier = ref.read(pluginAppsProvider.notifier);
                  pluginsNotifier = ref.read(pluginsProvider.notifier);
                  return const SizedBox.shrink();
                },
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Hidrata biblioteca, apps e ambas as frotas (221 e 222).
        await pluginsNotifier.fetchLibrary();
        await appsNotifier.fetchApps();
        await appsNotifier.loadFleet(221);
        await appsNotifier.loadFleet(222);

        int fleetCount(int id) =>
            repo.fetchFleetCalls.where((calledId) => calledId == id).length;

        // Logo após uma mudança local, o evento pode trazer também a mudança
        // de outro administrador: relê tudo, inclusive a frota que acabou de
        // ser relida.
        final fleet221Before = fleetCount(221);
        final fleet222Before = fleetCount(222);
        final appsBefore = repo.fetchAppsCalls;
        final libBefore = repo.fetchLibraryCalls;

        await appsNotifier.addMember(221, 701);
        final fleet221AfterAdd = fleetCount(221);
        final appsAfterAdd = repo.fetchAppsCalls;
        sse.dispatchForTest(
          const SseEvent(
            type: 'plugin:apps_changed',
            data: <String, dynamic>{},
            timestamp: '2026-12-01T14:00:00Z',
          ),
        );
        await tester.pumpAndSettle();

        expect(fleetCount(221) - fleet221AfterAdd, 1, reason: 'o SSE relê');
        expect(
          fleet221AfterAdd - fleet221Before,
          1,
          reason: 'o addMember relê',
        );
        expect(fleetCount(222) - fleet222Before, 1);
        expect(repo.fetchAppsCalls - appsAfterAdd, 1);
        expect(repo.fetchLibraryCalls - libBefore, 1);
        expect(repo.fetchAppsCalls - appsBefore, greaterThanOrEqualTo(1));

        // Sem mudança local nenhuma (outra aba): o mesmo.
        clock = clock.add(const Duration(seconds: 1));
        final fleet221BeforeRemote = fleetCount(221);
        final fleet222BeforeRemote = fleetCount(222);
        sse.dispatchForTest(
          const SseEvent(
            type: 'plugin:apps_changed',
            data: <String, dynamic>{},
            timestamp: '2026-12-01T14:00:01Z',
          ),
        );
        await tester.pumpAndSettle();
        expect(fleetCount(221) - fleet221BeforeRemote, 1);
        expect(fleetCount(222) - fleet222BeforeRemote, 1);
      },
    );
  });
}
